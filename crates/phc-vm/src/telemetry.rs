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
    Unit,
    SourceStat,
}
pub type Counts = [u64; 11];
static COUNTERS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

impl Counter {
    pub(crate) fn increment(self) {
        #[cfg(test)]
        match self {
            Self::Unit => record_attempt(0),
            Self::Function => record_attempt(1),
            _ => {}
        }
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

// Per-thread witnesses keep concurrent unit tests independent of process metrics.
#[cfg(test)]
thread_local! {
    static ATTEMPTS: std::cell::Cell<[u64;3]> = const {std::cell::Cell::new([0;3])};
}
#[cfg(test)]
pub(crate) fn attempts() -> [u64; 3] {
    ATTEMPTS.get()
}
#[cfg(test)]
pub(crate) fn record_attempt(index: usize) {
    let mut counts = ATTEMPTS.get();
    counts[index] += 1;
    ATTEMPTS.set(counts);
}
