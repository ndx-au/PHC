//! Protocol-neutral request dispatch shared by the HTTP and FastCGI front-ends.

use crate::config::{AppConfig, ip_in};
use crate::engine::{Engine, PhpJob, PhpResult};
use crate::generation::ApplicationGeneration;
use crate::metrics::{Metrics, Snapshot};
use crate::pool::{PhpPool, PoolError};
use crate::request::{BodyLimits, RequestHead, Response, parse_body};
use crate::router::{Route, resolve_generation};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

pub struct App {
    pub cfg: Arc<AppConfig>,
    pub engine: Arc<Engine>,
    execution: Arc<Execution>,
    pub pool: PhpPool,
    pub metrics: Arc<Metrics>,
    pub(crate) draining: tokio::sync::watch::Sender<bool>,
    ingress: Arc<tokio::sync::Semaphore>,
    static_buffers: Arc<tokio::sync::Semaphore>,
    buffers: Arc<AtomicU64>,
    pub connections: Arc<tokio::sync::Semaphore>,
    rate_limit: crate::rate_limit::RateLimiter,
    static_fs: phc_vm::sapi::SandboxPolicy,
    _uploads: tempfile::TempDir,
}

enum Execution {
    Threads(Arc<Engine>),
    #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
    Supervised {
        workers: Vec<std::sync::Mutex<crate::supervised::Supervisor>>,
        worker_metrics: Vec<Arc<crate::supervised::WorkerMetrics>>,
        stopping: std::sync::atomic::AtomicBool,
    },
}

enum ExecutionError {
    #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
    Deadline,
    #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
    Unavailable,
    #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
    Worker,
    Thread(PoolError),
}

// Supervised pool threads only forward IPC. The child owns the PHP stack.
const SUPERVISED_PARENT_STACK_MB: usize = 2;

fn pool_stack_mb(server: &crate::config::RuntimeSection) -> usize {
    if server.backend == crate::config::Backend::Supervised {
        SUPERVISED_PARENT_STACK_MB
    } else {
        server.php_stack_mb
    }
}

impl Execution {
    fn new(engine: Arc<Engine>, count: usize) -> Result<Self, String> {
        #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
        if engine.cfg.is_supervised() {
            let mut workers = Vec::with_capacity(count);
            let mut worker_metrics = Vec::with_capacity(count);
            for index in 0..count {
                let worker = crate::supervised::Supervisor::new(
                    Arc::clone(&engine.cfg),
                    engine.generation(),
                )
                .map_err(|error| format!("cannot start supervised PHP worker {index}: {error}"))?;
                worker_metrics.push(Arc::clone(&worker.metrics));
                workers.push(std::sync::Mutex::new(worker));
            }
            return Ok(Self::Supervised {
                workers,
                worker_metrics,
                stopping: std::sync::atomic::AtomicBool::new(false),
            });
        }
        Ok(Self::Threads(engine))
    }

    fn run(
        &self,
        runtime: &mut crate::pool::WorkerRuntime,
        job: PhpJob,
        generation: Arc<ApplicationGeneration>,
    ) -> Result<PhpResult, ExecutionError> {
        match self {
            Self::Threads(engine) => Ok(engine.execute_cached(
                job,
                runtime.cache.get_or_insert_with(|| engine.cache.clone()),
                &generation,
                None,
            )),
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Self::Supervised {
                workers, stopping, ..
            } => {
                use crate::supervised::Failure;
                workers[runtime.index]
                    .lock()
                    .map_err(|_| ExecutionError::Worker)?
                    .execute(job, stopping, generation)
                    .map_err(|error| match error {
                        Failure::Deadline => ExecutionError::Deadline,
                        Failure::Unavailable => ExecutionError::Unavailable,
                        Failure::Worker => ExecutionError::Worker,
                    })
            }
        }
    }

    fn cached_scripts(&self) -> usize {
        match self {
            Self::Threads(engine) => engine.cache.len(),
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Self::Supervised { .. } => 0,
        }
    }
}

pub(crate) struct Admission {
    _request: tokio::sync::OwnedSemaphorePermit,
    buffers: Arc<AtomicU64>,
    buffer: std::sync::Mutex<u64>,
    max_body: u64,
}
impl Drop for Admission {
    fn drop(&mut self) {
        self.buffers
            .fetch_add(*self.buffer.get_mut().unwrap(), Ordering::Relaxed);
    }
}
impl Admission {
    // FastCGI can pass the same bytes through dispatch again. Charge the
    // high-water mark once, including streams that understate their length.
    pub(crate) fn charge(&self, bytes: u64) -> Result<(), u16> {
        if bytes > self.max_body {
            return Err(413);
        }
        if bytes == 0 {
            return Ok(());
        }
        let mut held = self.buffer.lock().unwrap();
        let extra = bytes.saturating_sub(*held);
        if extra > 0 {
            let mut free = self.buffers.load(Ordering::Relaxed);
            loop {
                let remaining = free.checked_sub(extra).ok_or(503u16)?;
                match self.buffers.compare_exchange_weak(
                    free,
                    remaining,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => free = actual,
                }
            }
            *held = bytes;
        }
        Ok(())
    }
    pub(crate) fn declared(&self, head: &RequestHead) -> Result<(), u16> {
        match head.header("content-length") {
            Some(n) if !n.is_empty() => self.charge(n.trim().parse().map_err(|_| 413u16)?),
            _ => Ok(()),
        }
    }
    fn rejection(status: u16) -> Response {
        if status == 413 {
            Response::text(413, "Payload Too Large\n")
        } else {
            Response::text(503, "Service Unavailable: buffer capacity\n").header("Retry-After", "1")
        }
    }
}
struct LeasedBody {
    body: Bytes,
    _admission: Arc<Admission>,
}
impl AsRef<[u8]> for LeasedBody {
    fn as_ref(&self) -> &[u8] {
        &self.body
    }
}
struct CancelOnDrop {
    ignore_user_abort: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "ndx")]
    wake: Arc<tokio::sync::Notify>,
    flag: Arc<std::sync::atomic::AtomicBool>,
    metrics: Arc<Metrics>,
    completed: bool,
    timed_out: bool,
}
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.completed && !self.timed_out && self.ignore_user_abort.load(Ordering::Acquire) {
            return;
        }
        self.flag.store(true, Ordering::Relaxed);
        #[cfg(feature = "ndx")]
        self.wake.notify_one();
        if !self.completed {
            self.metrics.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct InFlight<'a>(&'a Metrics);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

fn new_request_id() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

impl App {
    pub fn new(mut cfg: AppConfig) -> Result<Arc<Self>, String> {
        let capacity = cfg.capacity();
        cfg.validate_capacity(capacity).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(cfg.upload_dir()).map_err(|e| format!("upload parent: {e}"))?;
        let uploads = tempfile::Builder::new()
            .prefix("phc-uploads-")
            .tempdir_in(cfg.upload_dir())
            .map_err(|e| format!("private upload staging: {e}"))?;
        cfg.http.upload_tmp_dir = Some(uploads.path().to_path_buf());
        let mut static_fs = phc_vm::sapi::SandboxPolicy::default();
        static_fs.allowed_roots = vec![cfg.http.document_root.clone()];
        static_fs
            .pin_roots()
            .map_err(|e| format!("static root: {e}"))?;
        crate::config::private_directory(&cfg.session_dir())
            .map_err(|e| format!("private session directory: {e}"))?;
        let cfg = Arc::new(cfg);
        std::fs::create_dir_all(cfg.upload_dir())
            .map_err(|e| format!("upload_tmp_dir {}: {e}", cfg.upload_dir().display()))?;
        let engine = Arc::new(Engine::build(Arc::clone(&cfg), !cfg.is_supervised())?);
        let execution = Arc::new(Execution::new(Arc::clone(&engine), capacity.workers)?);
        let pool = PhpPool::new(
            capacity.workers,
            capacity.queue,
            pool_stack_mb(&cfg.runtime),
        )
        .map_err(|e| format!("cannot start PHP threads: {e}"))?;
        let ingress = Arc::new(tokio::sync::Semaphore::new(capacity.max_in_flight));
        let buffers = Arc::new(AtomicU64::new(u64::from(cfg.http.buffer_budget_mb) << 20));
        let connections = Arc::new(tokio::sync::Semaphore::new(capacity.max_connections));
        let rate_limit = crate::rate_limit::RateLimiter::new(&cfg.http);
        Ok(Arc::new(Self {
            static_buffers: Arc::new(tokio::sync::Semaphore::new(
                cfg.http.buffer_budget_mb as usize,
            )),
            rate_limit,
            cfg,
            draining: tokio::sync::watch::channel(false).0,
            ingress,
            buffers,
            connections,
            engine,
            execution,
            pool,
            metrics: Arc::new(Metrics::default()),
            static_fs,
            _uploads: uploads,
        }))
    }

    pub(crate) fn begin_drain(&self) {
        self.ingress.close();
        self.connections.close();
        self.draining.send_replace(true);
    }

    pub(crate) fn stop(&self) {
        match &*self.execution {
            Execution::Threads(engine) => engine.stop(),
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Execution::Supervised { stopping, .. } => stopping.store(true, Ordering::Relaxed),
        }
    }

    fn limits(&self) -> BodyLimits {
        let s = &self.cfg.http;
        BodyLimits {
            max_body: s.max_body_mb * 1024 * 1024,
            max_upload: s.max_upload_mb * 1024 * 1024,
            max_files: s.max_file_uploads,
            max_vars: s.max_input_vars,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            cached_scripts: self.execution.cached_scripts(),
            retained_bytes: match self.execution.as_ref() {
                Execution::Threads(engine) => engine.cache.retained_bytes(),
                #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
                Execution::Supervised { .. } => 0,
            },
            pool_size: self.pool.size(),
            pool_busy: self.pool.busy(),
            pool_queued: self.pool.queued(),
            pg_idle: phc_ext::pdo_driver::pool_idle_count(),
        }
    }

    pub(crate) fn reserve_ingress(self: &Arc<Self>) -> Option<Arc<Admission>> {
        let request = Arc::clone(&self.ingress).try_acquire_owned().ok()?;
        Some(Arc::new(Admission {
            _request: request,
            buffer: std::sync::Mutex::new(0),
            buffers: self.buffers.clone(),
            max_body: self.cfg.http.max_body_mb * (1 << 20),
        }))
    }

    pub(crate) fn check_rate(&self, head: &RequestHead) -> Option<Response> {
        if matches!(head.path.as_str(), "/_phc/health" | "/_phc/metrics") {
            return None;
        }
        use crate::rate_limit::RateLimitKey;
        let client = match &head.origin {
            #[cfg(feature = "ndx-ingress")]
            crate::request::RequestOrigin::Ndx { verified } => {
                let Some((network, device)) = verified.principal() else {
                    return Some(Response::text(403, "Forbidden"));
                };
                RateLimitKey::Ndx { network, device }
            }
            _ => {
                let Some(ip) = crate::engine::effective_client(&self.cfg, head).0 else {
                    return Some(Response::text(403, "Forbidden"));
                };
                RateLimitKey::Ip(ip)
            }
        };
        self.rate_limit
            .check(client, Instant::now())
            .err()
            .map(|retry| {
                self.metrics.rejected_rate.fetch_add(1, Ordering::Relaxed);
                Response::text(429, "Too Many Requests\n").header("Retry-After", &retry.to_string())
            })
    }

    pub async fn dispatch<S, E>(self: &Arc<Self>, head: RequestHead, body: S) -> Response
    where
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>> + std::fmt::Display + 'static,
    {
        self.dispatch_admitted(head, body, None, None, false).await
    }

    pub(crate) async fn dispatch_admitted<S, E>(
        self: &Arc<Self>,
        head: RequestHead,
        body: S,
        pre_admission: Option<Arc<Admission>>,
        pre_deadline: Option<Instant>,
        rate_checked: bool,
    ) -> Response
    where
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>> + std::fmt::Display + 'static,
    {
        let started = Instant::now();
        self.metrics.in_flight.fetch_add(1, Ordering::Relaxed);
        let _guard = InFlight(&self.metrics);
        let request_id =
            head.header("x-request-id")
                .filter(|id| {
                    valid_request_id(id)
                        && head.origin.endpoints().is_some_and(|(peer, _)| {
                            ip_in(&self.cfg.http.trusted_proxies, peer.ip())
                        })
                })
                .map(str::to_string)
                .unwrap_or_else(new_request_id);
        let is_head = head.method == "HEAD";
        let deadline = pre_deadline
            .unwrap_or(started + Duration::from_secs(self.cfg.limits.request_timeout_secs));
        if let Some(resp) = (!rate_checked).then(|| self.check_rate(&head)).flatten() {
            self.metrics.observe(resp.status, started);
            return resp;
        }
        let admission = if pre_admission.is_some() {
            pre_admission
        } else if matches!(head.path.as_str(), "/_phc/health" | "/_phc/metrics") {
            None
        } else {
            match self.reserve_ingress() {
                Some(lease) => Some(lease),
                None => {
                    self.metrics.rejected_busy.fetch_add(1, Ordering::Relaxed);
                    self.metrics.observe(503, started);
                    return Response::text(503, "Service Unavailable: ingress capacity\n")
                        .header("Retry-After", "1");
                }
            }
        };
        if let Some(lease) = &admission
            && let Err(status) = lease.declared(&head)
        {
            self.metrics.observe(status, started);
            return Admission::rejection(status);
        }
        let mut resp = self
            .route(head, body, &request_id, admission.clone(), deadline)
            .await;
        if is_head {
            resp.body = Bytes::new();
        }
        for (k, v) in &self.cfg.http.headers {
            if !resp.headers.iter().any(|(e, _)| e.eq_ignore_ascii_case(k)) {
                resp.headers.push((k.clone(), v.clone()));
            }
        }
        resp.headers.push(("X-Request-Id".into(), request_id));
        self.metrics.observe(resp.status, started);
        if self.cfg.http.request_log {
            eprintln!(
                "{}",
                serde_json::json!({"event":"request_complete", "request_id":resp.headers.iter().find(|(k,_)| k == "X-Request-Id").map(|(_,v)|v), "status":resp.status, "duration_us":started.elapsed().as_micros()})
            );
        }
        if let Some(admission) = admission {
            resp.body = Bytes::from_owner(LeasedBody {
                body: resp.body,
                _admission: admission,
            });
        }
        resp
    }

    async fn route<S, E>(
        self: &Arc<Self>,
        head: RequestHead,
        body: S,
        request_id: &str,
        admission: Option<Arc<Admission>>,
        deadline: Instant,
    ) -> Response
    where
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>> + std::fmt::Display + 'static,
    {
        let generation = self.engine.generation();
        // Only explicitly bound handlers may be reached from ingress.
        #[cfg(feature = "ndx-ingress")]
        if matches!(head.origin, crate::request::RequestOrigin::Ndx { .. }) {
            let Some((script, script_name)) =
                crate::ingress::handler(&self.cfg, &head, &generation)
            else {
                self.metrics
                    .ingress_rejections
                    .fetch_add(1, Ordering::Relaxed);
                return Response::text(404, "Not Found\n");
            };
            return self
                .run_php(
                    generation,
                    head,
                    body,
                    script,
                    script_name,
                    None,
                    request_id,
                    admission,
                    deadline,
                )
                .await;
        }
        match head.path.as_str() {
            "/_phc/health" => {
                let body = serde_json::json!({
                    "status": "ok",
                    "mode": "isolate", "validation": self.cfg.code.validation, "generation": generation.generation_id,
                    "uptime_secs": self.metrics.uptime_secs(),
                    "backend": if self.cfg.is_supervised() { "supervised" } else { "threads" },
                    "busy": self.pool.busy(),
                    "queued": self.pool.queued(),
                });
                return Response {
                    status: 200,
                    headers: vec![
                        ("Content-Type".into(), "application/json".into()),
                        ("Cache-Control".into(), "no-store".into()),
                    ],
                    body: Bytes::from(body.to_string()),
                };
            }
            "/_phc/metrics" => {
                if !head
                    .origin
                    .endpoints()
                    .is_some_and(|(peer, _)| ip_in(&self.cfg.http.ops_allow, peer.ip()))
                {
                    return Response::text(404, "Not Found\n");
                }
                let mut text = self.metrics.render(&self.snapshot());
                self.cfg.guarantee().render(&mut text);
                #[cfg(feature = "ndx")]
                let text = {
                    let mut text = text;
                    if let Some(policy) = self.cfg.outbound() {
                        policy.metrics().render(&mut text);
                    }
                    text
                };
                #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
                let text = if matches!(&*self.execution, Execution::Supervised { .. }) {
                    let execution = Arc::clone(&self.execution);
                    match tokio::task::spawn_blocking(move || {
                        let mut text = text;
                        if let Execution::Supervised { worker_metrics, .. } = &*execution {
                            crate::supervised::render_worker_metrics(&mut text, worker_metrics);
                        }
                        text
                    })
                    .await
                    {
                        Ok(text) => text,
                        Err(_) => return Response::text(500, "Could not collect metrics\n"),
                    }
                } else {
                    text
                };
                return Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "text/plain; version=0.0.4".into())],
                    body: Bytes::from(text),
                };
            }
            _ => {}
        }
        match resolve_generation(&self.cfg, &head.path, generation.routes()) {
            Route::BadRequest => Response::text(400, "Bad Request\n"),
            Route::Forbidden => Response::text(403, "Forbidden\n"),
            Route::NotFound => Response::text(404, "Not Found\n"),
            Route::Redirect(to) => {
                let to = if head.query.is_empty() {
                    to
                } else {
                    format!("{to}?{}", head.query)
                };
                Response::text(301, "Moved Permanently\n").header("Location", &to)
            }
            Route::Static(path) => {
                crate::static_files::serve_bounded(
                    Some(self.static_buffers.clone()),
                    &head,
                    &path,
                    &self.static_fs,
                    self.cfg.http.max_static_mb * 1024 * 1024,
                )
                .await
            }
            Route::Php {
                script,
                script_name,
                path_info,
            } => {
                self.run_php(
                    generation,
                    head,
                    body,
                    script,
                    script_name,
                    path_info,
                    request_id,
                    admission,
                    deadline,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // Validated route metadata plus request ownership/deadline.
    async fn run_php<S, E>(
        self: &Arc<Self>,
        generation: Arc<ApplicationGeneration>,
        head: RequestHead,
        body: S,
        script: std::path::PathBuf,
        script_name: String,
        path_info: Option<String>,
        request_id: &str,
        admission: Option<Arc<Admission>>,
        deadline: Instant,
    ) -> Response
    where
        S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>> + std::fmt::Display + 'static,
    {
        let received_at = SystemTime::now();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cancel = CancelOnDrop {
            ignore_user_abort: Default::default(),
            #[cfg(feature = "ndx")]
            wake: Default::default(),
            flag: Arc::clone(&cancelled),
            metrics: Arc::clone(&self.metrics),
            completed: false,
            timed_out: false,
        };
        let upload_dir = self.cfg.upload_dir();
        let body_timer = self.metrics.timer(0);
        let lease = admission.clone();
        let mut received = 0u64;
        let failure = Arc::new(std::sync::atomic::AtomicU16::new(0));
        let signal = failure.clone();
        let body = body.map(move |item| {
            let bytes = item.map_err(|e| std::io::Error::other(e.to_string()))?;
            received = received.saturating_add(bytes.len() as u64);
            if let Some(lease) = &lease
                && let Err(status) = lease.charge(received)
            {
                signal.store(status, Ordering::Relaxed);
                return Err(std::io::Error::other("request body limit"));
            }
            Ok(bytes)
        });
        let mut parsed = match tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            parse_body(&head, body, self.limits(), &upload_dir),
        )
        .await
        {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                cancel.completed = true;
                let status = failure.load(Ordering::Relaxed);
                if status != 0 {
                    return Admission::rejection(status);
                }
                return e.response();
            }
            Err(_) => {
                cancel.completed = true;
                return Response::text(408, "Request Timeout\n");
            }
        };
        drop(body_timer);
        // Only the parent owns unlink authority, including during IPC failure.
        let uploads = match &mut parsed {
            crate::request::RequestBody::Multipart(data) => std::mem::take(&mut data.uploads),
            _ => Default::default(),
        };
        let job = PhpJob {
            ignore_user_abort: Arc::clone(&cancel.ignore_user_abort),
            #[cfg(feature = "ndx")]
            wake: cancel.wake.clone(),
            script,
            script_name,
            path_info,
            head,
            body: parsed,
            uploads: uploads.paths(),
            request_id: request_id.to_string(),
            received_at,
            deadline,
            cancelled,
        };
        self.metrics.php_executions.fetch_add(1, Ordering::Relaxed);
        let execution = Arc::clone(&self.execution);
        let queued_at = Instant::now();
        let metrics = Arc::clone(&self.metrics);
        let result = match tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            self.pool.run_indexed(move |runtime| {
                let _uploads = uploads;
                let _admission = admission;
                metrics.observe_stage(1, queued_at);
                let result = execution.run(runtime, job, generation)?;
                metrics.record_us(2, result.materialize_us);
                metrics.record_us(3, result.execution_us);
                Ok(result)
            }),
        )
        .await
        {
            Ok(r) => r.map_err(ExecutionError::Thread).and_then(|result| result),
            Err(_) => {
                // A server deadline must always cancel the worker.
                cancel.timed_out = true;
                return Response::text(504, "Gateway Timeout\n");
            }
        };
        cancel.completed = true;
        match result {
            Ok(r) => {
                for d in &r.diagnostics {
                    eprintln!("[{request_id}] {d}");
                }
                if r.failed {
                    self.metrics.php_failures.fetch_add(1, Ordering::Relaxed);
                }
                Response {
                    status: r.status,
                    headers: r.headers,
                    body: r.body,
                }
            }
            Err(ExecutionError::Thread(PoolError::Busy)) => {
                self.metrics.rejected_busy.fetch_add(1, Ordering::Relaxed);
                Response::text(503, "Service Unavailable: server busy\n").header("Retry-After", "1")
            }
            Err(ExecutionError::Thread(PoolError::Panicked)) => {
                self.metrics.php_panics.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[{request_id}] PHC engine panic while executing request (isolated; server continues)"
                );
                Response::text(500, "Internal Server Error\n")
            }
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Err(ExecutionError::Deadline) => Response::text(504, "Gateway Timeout\n"),
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Err(ExecutionError::Unavailable) => {
                Response::text(503, "Service Unavailable: worker starting\n")
                    .header("Retry-After", "1")
            }
            #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
            Err(ExecutionError::Worker) => {
                self.metrics.php_failures.fetch_add(1, Ordering::Relaxed);
                Response::text(500, "Internal Server Error\n")
            }
            Err(ExecutionError::Thread(PoolError::ShutDown)) => {
                Response::text(503, "Service Unavailable: shutting down\n")
            }
        }
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    #[test]
    fn only_php_threads_reserve_the_configured_stack() {
        let mut server = crate::config::RuntimeSection {
            php_stack_mb: 48,
            ..Default::default()
        };
        assert_eq!(pool_stack_mb(&server), 48);
        server.backend = crate::config::Backend::Supervised;
        assert_eq!(pool_stack_mb(&server), 2);
    }

    #[test]
    fn held_ingress_leases_charge_exact_bytes_and_release_once() {
        let buffers = Arc::new(AtomicU64::new(64 << 20));
        let slots = Arc::new(tokio::sync::Semaphore::new(16));
        let reserve = || Admission {
            _request: slots.clone().try_acquire_owned().unwrap(),
            buffer: std::sync::Mutex::new(0),
            buffers: buffers.clone(),
            max_body: 32 << 20,
        };
        let held = (0..8).map(|_| reserve()).collect::<Vec<_>>();
        for lease in &held {
            lease.charge(0).unwrap();
        }
        assert_eq!(buffers.load(Ordering::Relaxed), 64 << 20);
        held[0].charge(1).unwrap();
        held[0].charge(256 << 10).unwrap();
        held[0].charge(256 << 10).unwrap();
        assert_eq!(buffers.load(Ordering::Relaxed), (64 << 20) - (256 << 10));
        // Reproduce the old two-request ceiling.
        held[0].charge(32 << 20).unwrap();
        held[1].charge(32 << 20).unwrap();
        assert_eq!(held[2].charge(32 << 20), Err(503));
        assert_eq!(held[2].charge(256 << 10), Err(503));
        assert_eq!(held[2].charge((32 << 20) + 1), Err(413));
        drop(held);
        assert_eq!(buffers.load(Ordering::Relaxed), 64 << 20);
    }
}

#[test]
fn client_disconnect_policy_cannot_suppress_server_deadlines() {
    for (ignore, timed_out, expected) in [
        (false, false, true),
        (true, false, false),
        (true, true, true),
    ] {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        drop(CancelOnDrop {
            #[cfg(feature = "ndx")]
            wake: Default::default(),
            ignore_user_abort: Arc::new(std::sync::atomic::AtomicBool::new(ignore)),
            flag: flag.clone(),
            metrics: Default::default(),
            completed: false,
            timed_out,
        });
        assert_eq!(flag.load(Ordering::Relaxed), expected);
    }
}
