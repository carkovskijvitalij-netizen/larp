//! Exact overlap queries for a submission's immutable step descriptions.
//! Returned step indices are in original command order. This indexes
//! possible dependencies; it does not remove or weaken any dependency.
#[derive(Default)]
pub(super) struct Index {
    ranges: Vec<(usize, usize, usize, usize)>,
}
impl Index {
    pub(super) fn new(ranges: impl Iterator<Item=(usize,usize,usize)>) -> Self {
        let mut ranges: Vec<_> = ranges.map(|(a,b,i)| (a,b,i,0)).collect();
        ranges.sort_unstable_by_key(|r| (r.0,r.1,r.2));
        let mut end=0;
        for r in &mut ranges {
            end=end.max(r.1);
            r.3=end;
        }
        Self {ranges}
    }
    pub(super) fn query(&self, from:usize, to:usize, out:&mut Vec<usize>) {
        out.clear();
        let end=self.ranges.partition_point(|r| r.0 < to);
        let start=self.ranges[..end].partition_point(|r| r.3 <= from);
        out.extend(self.ranges[start..end].iter().filter(|r| from < r.1).map(|r| r.2));
        out.sort_unstable();
        out.dedup();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_order_and_duplicate_sources() {
        let ranges=[(20,30,0),(0,10,1),(8,25,1),(22,22,2),(30,40,3)];
        let index=Index::new(ranges.into_iter());
        let mut got=Vec::new();
        for a in 0..41 {
            for b in a..42 {
                index.query(a,b,&mut got);
                let mut expected:Vec<_>=ranges.iter().filter(|r| r.0<b && a<r.1).map(|r|r.2).collect();
                expected.sort_unstable();expected.dedup();
                assert_eq!(got,expected);
            }
        }
    }
    #[test]
    fn random_overlap_oracle() {
        let mut seed=0x4567_8912u64;
        let mut next=|| {seed=seed.wrapping_mul(6364136223846793005).wrapping_add(1); (seed>>32) as usize};
        let ranges:Vec<_>=(0..3000).map(|i| {let a=next()%10000;(a,a+next()%500,i/2)}).collect();
        let index=Index::new(ranges.iter().copied());
        let mut got=Vec::new();
        for _ in 0..1000 {
            let a=next()%10000;let b=a+next()%200;
            index.query(a,b,&mut got);
            let mut expected:Vec<_>=ranges.iter().filter(|r|r.0<b&&a<r.1).map(|r|r.2).collect();
            expected.sort_unstable();expected.dedup();
            assert_eq!(got,expected);
        }
    }
}
