//! Sample submission stages without Tracy, GPU waits, or per-draw events.
//! One bounded channel; the consumer sleeps between reports. If the
//! writer is slow, telemetry is dropped rather than blocking rendering.
use std::cell::Cell;
use std::sync::{OnceLock,mpsc::{SyncSender,sync_channel,TrySendError}};
use std::sync::atomic::{AtomicU64,Ordering::Relaxed};
use std::time::Instant;
use super::Place;
const N:usize=Place::FrameWait as usize+1;
const EVERY:u64=32;
const NAMES:[&str;N]=["lock","plan","blocked","sweep","begin","ask_once","steps","preludes","flush","snapshots","pieces_send","texture_send","small_send","card_before","execute","after","sync","queue","join","most","land","release","present","signal","wait","frame_wait"];
static NS:[AtomicU64;N]=[const {AtomicU64::new(0)};N];
static COUNTS:[AtomicU64;N]=[const {AtomicU64::new(0)};N];
static MAX:[AtomicU64;N]=[const {AtomicU64::new(0)};N];
static SAMPLES:AtomicU64=AtomicU64::new(0);
static DROPPED:AtomicU64=AtomicU64::new(0);
static SEED:AtomicU64=AtomicU64::new(1);
#[derive(Clone,Copy)]
struct Stage {place:Place,at:Instant}
thread_local! {
    static ACTIVE:Cell<Option<Stage>>=const{Cell::new(None)};
    static RNG:Cell<u64>=const{Cell::new(0)};
}
fn enabled()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_A9_PROF").ok().as_deref()!=Some("0"))
}
fn record(s:Stage,now:Instant) {
    let i=s.place as usize;
    let ns=now.saturating_duration_since(s.at).as_nanos().min(u64::MAX as u128) as u64;
    NS[i].fetch_add(ns,Relaxed);
    COUNTS[i].fetch_add(1,Relaxed);
    MAX[i].fetch_max(ns,Relaxed);
}
pub(super) struct Scope {previous:Option<Stage>,enabled:bool}
impl Scope {
    pub(super) fn new(submission:bool)->Self {
        if !enabled(){return Self{previous:None,enabled:false}}
        let previous=ACTIVE.with(|s|s.take());
        if submission {
            let selected=RNG.with(|r|{
                let mut x=r.get();
                if x==0 {x=SEED.fetch_add(1,Relaxed).wrapping_mul(0x9e3779b97f4a7c15)|1;}
                x^=x<<13;x^=x>>7;x^=x<<17;r.set(x);x%EVERY==0
            });
            if selected {
                ACTIVE.with(|s|s.set(Some(Stage{place:Place::Lock,at:Instant::now()})));
                SAMPLES.fetch_add(1,Relaxed);
            }
        }
        Self{previous,enabled:true}
    }
}
impl Drop for Scope {
    fn drop(&mut self){
        if self.enabled {
            ACTIVE.with(|s|{
                if let Some(stage)=s.take(){record(stage,Instant::now());}
                s.set(self.previous);
            });
        }
    }
}
pub(super) fn to(place:Place){
    if !enabled(){return}
    ACTIVE.with(|s|{
        if let Some(stage)=s.get(){
            let now=Instant::now();record(stage,now);
            s.set(Some(Stage{place,at:now}));
        }
    });
}
struct Report {samples:u64,ns:[u64;N],counts:[u64;N],max:[u64;N]}
pub(super) fn report(){
    if !enabled(){return}
    let samples=SAMPLES.swap(0,Relaxed);
    let r=Report{samples,ns:NS.each_ref().map(|v|v.swap(0,Relaxed)),counts:COUNTS.each_ref().map(|v|v.swap(0,Relaxed)),max:MAX.each_ref().map(|v|v.swap(0,Relaxed))};
    if r.counts.iter().all(|&v|v==0){return}
    static TX:OnceLock<Option<SyncSender<Report>>>=OnceLock::new();
    let tx=TX.get_or_init(||{
        let(tx,rx)=sync_channel::<Report>(2);
        std::thread::Builder::new().name("a9-profile-report".into()).spawn(move||{
            while let Ok(r)=rx.recv(){
                let stages:Vec<_>=(0..N).filter(|&i|r.counts[i]!=0)
                    .map(|i|(NAMES[i],r.counts[i],r.ns[i]/1000,r.max[i]/1000)).collect();
                tracing::info!(samples=r.samples,sample_every=EVERY,dropped_reports=DROPPED.swap(0,Relaxed),
                    stages=?stages,"local perf A9: submit stage samples (name,count,total_us,max_us; inclusive wall times)");
            }
        }).ok().map(|_|tx)
    });
    if let Some(tx)=tx{
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_))=tx.try_send(r){DROPPED.fetch_add(1,Relaxed);}
    }
}
