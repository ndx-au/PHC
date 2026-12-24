//! Dedicated PHP execution threads. The interpreter is a deep recursive tree walker, so it
//! runs on threads with a configurable stack instead of Tokio's blocking pool. Admission is
//! bounded: when every thread is busy and the queue is full, callers get [`PoolError::Busy`]
//! (HTTP 503) instead of unbounded memory growth.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};

type Job = Box<dyn FnOnce(usize) + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolError {
    Busy,
    Panicked,
    ShutDown,
}

pub struct PhpPool {
    tx: Mutex<Option<SyncSender<Job>>>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    busy: Arc<AtomicUsize>,
    queued: Arc<AtomicUsize>,
    size: usize,
}

impl PhpPool {
    pub fn new(workers: usize, queue: usize, stack_mb: usize) -> std::io::Result<Self> {
        let (tx, rx) = sync_channel::<Job>(queue);
        let rx = Arc::new(Mutex::new(rx));
        let busy = Arc::new(AtomicUsize::new(0));
        let queued = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::with_capacity(workers);
        for i in 0..workers.max(1) {
            let rx = Arc::clone(&rx);
            let busy = Arc::clone(&busy);
            let queued = Arc::clone(&queued);
            let handle = std::thread::Builder::new()
                .name(format!("phc-php-{i}"))
                .stack_size(stack_mb.max(2) * 1024 * 1024)
                .spawn(move || {
                    loop {
                        let job = {
                            let Ok(guard) = rx.lock() else { return };
                            match guard.recv() {
                                Ok(job) => job,
                                Err(_) => return,
                            }
                        };
                        queued.fetch_sub(1, Ordering::Relaxed);
                        busy.fetch_add(1, Ordering::Relaxed);
                        job(i);
                        busy.fetch_sub(1, Ordering::Relaxed);
                    }
                })?;
            threads.push(handle);
        }
        Ok(Self {
            tx: Mutex::new(Some(tx)),
            threads: Mutex::new(threads),
            busy,
            queued,
            size: workers.max(1),
        })
    }

    pub fn busy(&self) -> usize {
        self.busy.load(Ordering::Relaxed)
    }

    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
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
        F: FnOnce(usize) -> T + Send + 'static,
    {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |index| {
            let result = catch_unwind(AssertUnwindSafe(|| f(index)));
            let _ = done_tx.send(result);
        });
        {
            let guard = self.tx.lock().map_err(|_| PoolError::ShutDown)?;
            let Some(tx) = guard.as_ref() else {
                return Err(PoolError::ShutDown);
            };
            self.queued.fetch_add(1, Ordering::Relaxed);
            match tx.try_send(job) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.queued.fetch_sub(1, Ordering::Relaxed);
                    return Err(PoolError::Busy);
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.queued.fetch_sub(1, Ordering::Relaxed);
                    return Err(PoolError::ShutDown);
                }
            }
        }
        match done_rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) | Err(_) => Err(PoolError::Panicked),
        }
    }

    /// Stops accepting work and waits for queued and in-flight jobs to finish.
    pub fn shutdown(&self) -> Result<(), String> {
        self.tx
            .lock()
            .map_err(|_| "PHP queue lock poisoned")?
            .take();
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
