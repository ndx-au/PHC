//! Process counters. Supervised workers drain fixed-size deltas into their result frames.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Counter {
    Script,
    Function,
    Hit,
    Miss,
    Evict,
    Stat,
    Open,
    CacheWaitNs,
    RootsWaitNs,
}
pub type Counts = [u64; 9];
static COUNTERS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

impl Counter {
    pub(crate) fn increment(self) {
        COUNTERS[self as usize].fetch_add(1, Relaxed);
    }
    pub(crate) fn timed<T>(self, lock: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let guard = lock();
        COUNTERS[self as usize].fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        guard
    }
    pub fn get(self) -> u64 {
        COUNTERS[self as usize].load(Relaxed)
    }
}

pub fn drain_worker() -> Counts {
    std::array::from_fn(|i| COUNTERS[i].swap(0, Relaxed))
}
pub fn merge_worker(delta: Counts) {
    for (counter, n) in COUNTERS.iter().zip(delta) {
        counter.fetch_add(n, Relaxed);
    }
}
