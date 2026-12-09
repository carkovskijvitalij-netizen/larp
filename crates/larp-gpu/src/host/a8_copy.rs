//! A8: last-writer partition for immutable fed-heap uploads in one send.
//! No gap writes, no reordering across sends, no changes to resource lifetime.
//! A non-heap copy keeps its original order and is checked for destination
//! independence. Ineligible or expanding plans keep the original planner.
use super::{CopyClass, CopyRef};
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::core::Interface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    index: usize,
    at: u64,
    len: u64,
}

#[derive(Default)]
struct Scratch {
    starts: Vec<(u64, u64, usize)>,
    active: BinaryHeap<(usize, u64)>,
    parts: Vec<Part>,
}

impl Scratch {
    fn plan(&mut self, spans: impl Iterator<Item = (u64, u64)>, n: usize) -> bool {
        self.starts.clear();
        self.active.clear();
        self.parts.clear();
        let mut original = 0u64;
        for (i, (at, len)) in spans.enumerate() {
            let Some(end) = at.checked_add(len) else { return false };
            if len == 0 { return false; }
            original = original.saturating_add(len);
            self.starts.push((at, end, i));
        }
        if self.starts.len() != n || n == 0 { return false; }
        self.starts.sort_unstable();
        let mut next = 0;
        let mut at = self.starts[0].0;
        let mut emitted = 0u64;
        loop {
            while next < n && self.starts[next].0 <= at {
                let (_, end, i) = self.starts[next];
                self.active.push((i, end));
                next += 1;
            }
            while self.active.peek().is_some_and(|&(_, end)| end <= at) {
                self.active.pop();
            }
            let Some(&(index, end)) = self.active.peek() else {
                if next == n { break; }
                at = self.starts[next].0;
                continue;
            };
            let until = self.starts.get(next).map_or(end, |x| end.min(x.0));
            let len = until - at;
            if let Some(p) = self.parts.last_mut().filter(|p| p.index == index && p.at + p.len == at) {
                p.len += len;
            } else {
                self.parts.push(Part { index, at, len });
            }
            if self.parts.len() > n { return false; }
            emitted = emitted.saturating_add(len);
            at = until;
        }
        // No benefit for a wholly disjoint batch. Never expand command count.
        emitted < original
    }
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
}
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(super) fn normalize<'a>(copies: &[CopyRef<'a>]) -> Option<Vec<CopyRef<'a>>> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| {
        let on = std::env::var("LARP_A8_FINAL_WRITES").ok().as_deref() != Some("0");
        tracing::info!(on, "local perf A8: exact final-write partition");
        on
    }) || copies.len() < 64 || copies.len() > 65536 {
        return None;
    }
    let first = copies.iter().position(|c| matches!(c.class, CopyClass::Heap))?;
    let heap = &copies[first..];
    if heap.len() < 64 { return None; }
    let dst = heap[0].to.as_raw();
    // Only the fed heap suffix of a unified send (or a pure heap send).
    // The source uploads are immutable and cannot be the fed heap.
    if heap.iter().any(|c| !matches!(c.class, CopyClass::Heap) ||
        c.to.as_raw() != dst || c.from.as_raw() == dst ||
        c.offset.checked_add(c.len).is_none()) ||
        copies[..first].iter().any(|c| c.to.as_raw() == dst || c.from.as_raw() == dst) {
        return None;
    }
    let started = std::time::Instant::now();
    COUNTS[0].fetch_add(1, Relaxed);
    let result = SCRATCH.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        if !s.plan(heap.iter().map(|c| (c.at, c.len)), heap.len()) { return None; }
        let mut result = Vec::with_capacity(first + s.parts.len());
        result.extend(copies[..first].iter().map(|c| CopyRef {
            class: c.class, to: c.to, from: c.from, offset: c.offset, at: c.at, len: c.len,
        }));
        let mut out_bytes = 0u64;
        for p in &s.parts {
            let c = &heap[p.index];
            result.push(CopyRef {
                class: c.class, to: c.to, from: c.from,
                offset: c.offset + (p.at - c.at), at: p.at, len: p.len,
            });
            out_bytes += p.len;
        }
        let in_bytes: u64 = heap.iter().map(|c| c.len).sum();
        COUNTS[1].fetch_add(1, Relaxed);
        COUNTS[2].fetch_add(heap.len() as u64, Relaxed);
        COUNTS[3].fetch_add(s.parts.len() as u64, Relaxed);
        COUNTS[4].fetch_add(in_bytes - out_bytes, Relaxed);
        Some(result)
    });
    COUNTS[5].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    result
}

pub(super) fn report(frames: f64) {
    let c = COUNTS.each_ref().map(|v| v.swap(0, Relaxed));
    if c[0] != 0 && crate::cardzones::times() {
        tracing::info!(attempts = c[0], accepted = c[1],
            original = c[2], final_parts = c[3], removed_bytes = c[4],
            planning_us_per_frame = c[5] as f64 / frames.max(1.0),
            "local perf A8: final-write partition");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_overlap_keeps_only_the_last_writer_per_byte() {
        let mut s = Scratch::default();
        let spans = [(0, 20), (5, 10), (0, 5)];
        assert!(s.plan(spans.into_iter(), spans.len()));
        assert_eq!(s.parts, [
            Part { index: 2, at: 0, len: 5 },
            Part { index: 1, at: 5, len: 10 },
            Part { index: 0, at: 15, len: 5 },
        ]);
    }
    #[test]
    fn rejects_gaps_as_merge_candidates_and_expanding_or_invalid_plans() {
        let mut s = Scratch::default();
        assert!(!s.plan([(0,4),(8,4)].into_iter(), 2));
        assert!(!s.plan([(0,20),(5,5)].into_iter(), 2));
        assert!(!s.plan([(u64::MAX,2)].into_iter(), 1));
        assert!(!s.plan([(0,0)].into_iter(), 1));
    }
    #[test]
    fn randomized_byte_oracle() {
        let mut seed = 123456789u64;
        let mut s = Scratch::default();
        let mut accepted = 0;
        for n in 2..128 {
            for _ in 0..20 {
                let spans: Vec<_> = (0..n).map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let at = (seed >> 32) % 220;
                    let len = 1 + (seed >> 16) % 32;
                    (at, len)
                }).collect();
                if !s.plan(spans.iter().copied(), n) { continue; }
                accepted += 1;
                let mut expected = [None; 256];
                let mut actual = [None; 256];
                for (i, &(at, len)) in spans.iter().enumerate() {
                    for j in 0..len { expected[(at+j) as usize] = Some((i,j)); }
                }
                for p in &s.parts {
                    for j in 0..p.len {
                        let dst = (p.at+j) as usize;
                        assert!(actual[dst].is_none());
                        actual[dst] = Some((p.index,p.at+j-spans[p.index].0));
                    }
                }
                assert_eq!(expected, actual);
                assert!(s.parts.len() <= n);
            }
        }
        assert!(accepted > 100);
    }
}
