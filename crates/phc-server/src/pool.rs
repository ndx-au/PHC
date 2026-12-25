//! Dedicated PHP execution threads. The interpreter is a deep recursive tree walker, so it
//! runs on threads with a configurable stack instead of Tokio's blocking pool. Admission is
//! bounded: when every thread is busy and the queue is full, callers get [`PoolError::Busy`]
//! (HTTP 503) instead of unbounded memory growth.

use crossbeam_queue::ArrayQueue;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type Job = Box<dyn FnOnce(&mut WorkerRuntime) + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolError {
    Busy,
    Panicked,
    ShutDown,
}

const CLOSED: usize = 1 << (usize::BITS - 1);

struct Dispatch {
    jobs: ArrayQueue<Job>,
    // High bit closes admission. Low bits count producers still publishing.
    state: AtomicUsize,
    busy: AtomicUsize,
    sleeping: AtomicUsize,
    lock: Mutex<()>,
    ready: Condvar,
    direct: bool,
    outstanding: AtomicUsize,
}

impl Dispatch {
    fn wake(&self, all: bool) {
        // Pair the empty recheck with publication before sampling sleepers.
        std::sync::atomic::fence(Ordering::SeqCst);
        if self.sleeping.load(Ordering::SeqCst) > 0 {
            let _guard = self.lock.lock().unwrap();
            if all {
                self.ready.notify_all()
            } else {
                self.ready.notify_one()
            }
        }
    }
    fn close(&self) {
        self.state.fetch_or(CLOSED, Ordering::SeqCst);
        self.wake(true);
    }
    fn submit(&self, job: Job) -> Result<(), PoolError> {
        let mut state = self.state.load(Ordering::SeqCst);
        loop {
            if state >= CLOSED {
                return Err(PoolError::ShutDown);
            }
            match self.state.compare_exchange_weak(
                state,
                state + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(actual) => state = actual,
            }
        }
        let reserved = !self.direct || {
            let mut count = self.outstanding.load(Ordering::Acquire);
            loop {
                if count >= self.jobs.capacity() {
                    break false;
                }
                match self.outstanding.compare_exchange_weak(
                    count,
                    count + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break true,
                    Err(actual) => count = actual,
                }
            }
        };
        let accepted = reserved && self.jobs.push(job).is_ok();
        if self.direct && reserved && !accepted {
            self.outstanding.fetch_sub(1, Ordering::Release);
        }
        let last = self.state.fetch_sub(1, Ordering::SeqCst) == CLOSED + 1;
        if accepted || last {
            self.wake(last)
        }
        accepted.then_some(()).ok_or(PoolError::Busy)
    }
    fn worker(&self, index: usize) {
        let mut runtime = WorkerRuntime { index, cache: None };
        loop {
            if let Some(job) = self.jobs.pop() {
                self.busy.fetch_add(1, Ordering::Relaxed);
                job(&mut runtime);
                self.busy.fetch_sub(1, Ordering::Relaxed);
                if self.direct {
                    self.outstanding.fetch_sub(1, Ordering::Release);
                }
                continue;
            }
            let mut guard = self.lock.lock().unwrap();
            self.sleeping.fetch_add(1, Ordering::SeqCst);
            std::sync::atomic::fence(Ordering::SeqCst);
            while self.state.load(Ordering::SeqCst) != CLOSED && self.jobs.is_empty() {
                guard = self.ready.wait(guard).unwrap();
            }
            self.sleeping.fetch_sub(1, Ordering::SeqCst);
            if self.state.load(Ordering::SeqCst) == CLOSED && self.jobs.is_empty() {
                return;
            }
        }
    }
}

pub(crate) struct WorkerRuntime {
    pub index: usize,
    pub cache: Option<phc_vm::ScriptCache>,
}

pub struct PhpPool {
    dispatch: Arc<Dispatch>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    size: usize,
}

impl Drop for PhpPool {
    fn drop(&mut self) {
        self.dispatch.close()
    }
}

impl PhpPool {
    pub fn new(workers: usize, queue: usize, stack_mb: usize) -> std::io::Result<Self> {
        let size = workers.max(1);
        let pool = Self {
            dispatch: Arc::new(Dispatch {
                jobs: ArrayQueue::new(if queue == 0 { size } else { queue }),
                state: 0.into(),
                busy: 0.into(),
                sleeping: 0.into(),
                lock: Mutex::new(()),
                ready: Condvar::new(),
                direct: queue == 0,
                outstanding: 0.into(),
            }),
            threads: Mutex::new(Vec::with_capacity(size)),
            size,
        };
        for index in 0..size {
            let dispatch = pool.dispatch.clone();
            let handle = std::thread::Builder::new()
                .name(format!("phc-php-{index}"))
                .stack_size(stack_mb.max(2) * 1024 * 1024)
                .spawn(move || dispatch.worker(index))?;
            pool.threads.lock().unwrap().push(handle);
        }
        Ok(pool)
    }

    pub fn busy(&self) -> usize {
        self.dispatch.busy.load(Ordering::Relaxed)
    }

    pub fn queued(&self) -> usize {
        self.dispatch.jobs.len()
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub async fn run<T, F>(&self, f: F) -> Result<T, PoolError>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        self.run_indexed(move |_| f()).await
    }

    pub(crate) async fn run_indexed<T, F>(&self, f: F) -> Result<T, PoolError>
    where
        T: Send + 'static,
        F: FnOnce(&mut WorkerRuntime) -> T + Send + 'static,
    {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |index| {
            let result = catch_unwind(AssertUnwindSafe(|| f(index)));
            let _ = done_tx.send(result);
        });
        self.dispatch.submit(job)?;
        match done_rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) | Err(_) => Err(PoolError::Panicked),
        }
    }

    /// Stops accepting work and waits for queued and in-flight jobs to finish.
    pub fn shutdown(&self) -> Result<(), String> {
        self.dispatch.close();
        let threads = self
            .threads
            .lock()
            .map(|mut t| std::mem::take(&mut *t))
            .map_err(|_| "PHP thread lock poisoned")?;
        let mut result = Ok(());
        for t in threads {
            if t.join().is_err() {
                result = Err("PHP worker join failed".to_owned());
            }
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sixteen_workers_drain_every_accepted_job() {
        let pool = Arc::new(PhpPool::new(16, 256, 2).unwrap());
        let gate = Arc::new(std::sync::Barrier::new(17));
        let mut jobs = Vec::new();
        for id in 0..272 {
            let p = pool.clone();
            let gate = gate.clone();
            jobs.push(tokio::spawn(async move {
                p.run(move || {
                    if id < 16 {
                        gate.wait();
                    }
                    id
                })
                .await
            }));
            if id == 15 {
                while pool.busy() < 16 {
                    tokio::task::yield_now().await
                }
            }
        }
        while pool.queued() < 256 {
            tokio::task::yield_now().await
        }
        assert_eq!(pool.run(|| ()).await, Err(PoolError::Busy));
        let p = pool.clone();
        let drain = tokio::task::spawn_blocking(move || p.shutdown());
        while pool.dispatch.state.load(Ordering::Acquire) & CLOSED == 0 {
            tokio::task::yield_now().await
        }
        assert_eq!(pool.run(|| ()).await, Err(PoolError::ShutDown));
        gate.wait();
        drain.await.unwrap().unwrap();
        for (id, job) in jobs.into_iter().enumerate() {
            assert_eq!(job.await.unwrap(), Ok(id));
        }
        assert_eq!((pool.busy(), pool.queued()), (0, 0));
    }

    #[tokio::test]
    async fn bounded_queue_rejects_and_panics_are_contained() {
        let pool = Arc::new(PhpPool::new(1, 1, 2).unwrap());
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let p = Arc::clone(&pool);
        let r = Arc::clone(&release_rx);
        let first = tokio::spawn(async move { p.run(move || r.lock().unwrap().recv().ok()).await });
        while pool.busy() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let p = Arc::clone(&pool);
        let second = tokio::spawn(async move { p.run(|| 2).await });
        while pool.queued() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pool.run(|| 3).await, Err(PoolError::Busy));
        release_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Ok(Some(())));
        assert_eq!(second.await.unwrap(), Ok(2));
        assert_eq!(
            pool.run(|| -> i32 { panic!("boom") }).await,
            Err(PoolError::Panicked)
        );
        assert_eq!(pool.run(|| 4).await, Ok(4), "pool survives a panicking job");
        pool.shutdown().unwrap();
        assert_eq!(pool.run(|| 5).await, Err(PoolError::ShutDown));
    }

    // Faults are available only in the unit-test executable, never in the deployed CLI.
    #[cfg(unix)]
    pub(crate) fn inject_failure(
        app: &crate::App,
        tasks: &mut tokio::task::JoinSet<std::io::Result<()>>,
    ) {
        match std::env::var("PHC_LIFECYCLE_TEST").as_deref() {
            Ok("pool") => {
                app.pool
                    .threads
                    .lock()
                    .unwrap()
                    .push(std::thread::spawn(|| panic!("failed test worker")));
            }
            Ok("listener") => {
                tasks.spawn(async {
                    while !std::path::Path::new("exit-listener").exists() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Ok(())
                });
            }
            _ => {}
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn server_lifecycle() {
        if std::env::var_os("PHC_LIFECYCLE_TEST").is_some() {
            let cfg = crate::AppConfig::load(std::path::Path::new("phc.toml")).unwrap();
            if let Err(error) = crate::run(cfg).await {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
        let status = std::process::Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/test-lifecycle.py"
            ))
            .arg("--test-exe")
            .arg(std::env::current_exe().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    }
}
