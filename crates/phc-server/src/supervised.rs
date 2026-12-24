//! Worker processes and private bounded IPC for the supervised backend.

use crate::config::AppConfig;
use crate::engine::{Engine, PhpJob, PhpResult};
use crate::generation::ApplicationGeneration;
use crate::request::{FormField, MultipartData, RequestBody, RequestHead, UploadedFile};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

const MIB: usize = 1024 * 1024;
const METADATA_LIMIT: usize = 64 * MIB;
const CONFIG_LIMIT: usize = MIB;
const POLL: Duration = Duration::from_millis(20);
const READY: [u8; 4] = *b"PHC1";

pub(crate) struct Supervisor {
    cfg: Arc<AppConfig>,
    generation: Arc<ApplicationGeneration>,
    pub(crate) metrics: Arc<WorkerMetrics>,
    worker: Option<Worker>,
    retry_at: Instant,
}

pub(crate) struct WorkerMetrics {
    isolation: platform::Isolation,
    replacements: AtomicU64,
}

pub(crate) fn render_worker_metrics(output: &mut String, slots: &[Arc<WorkerMetrics>]) {
    for &(name, kind, read) in WORKER_METRICS {
        let _ = writeln!(output, "# TYPE {name} {kind}");
        for (index, slot) in slots.iter().enumerate() {
            if let Ok(value) = read(slot) {
                let _ = writeln!(output, "{name}{{slot=\"{index}\"}} {value}");
            }
        }
    }
}

type WorkerMetric = (
    &'static str,
    &'static str,
    fn(&WorkerMetrics) -> io::Result<u64>,
);

const WORKER_METRICS: &[WorkerMetric] = &[
    #[cfg(target_os = "linux")]
    ("phc_supervised_worker_memory_bytes", "gauge", |slot| {
        slot.isolation.read_number("memory.current")
    }),
    #[cfg(target_os = "linux")]
    ("phc_supervised_worker_memory_peak_bytes", "gauge", |slot| {
        slot.isolation.read_number("memory.peak")
    }),
    (
        "phc_supervised_worker_memory_limit_bytes",
        "gauge",
        |slot| slot.isolation.limit(),
    ),
    #[cfg(target_os = "linux")]
    ("phc_supervised_worker_oom_kills_total", "counter", |slot| {
        slot.isolation.count("memory.events", "oom_kill")
    }),
    #[cfg(target_os = "linux")]
    ("phc_supervised_worker_populated", "gauge", |slot| {
        slot.isolation.count("cgroup.events", "populated")
    }),
    (
        "phc_supervised_worker_replacements_total",
        "counter",
        |slot| Ok(slot.replacements.load(Ordering::Relaxed)),
    ),
];

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::fs;
    use std::path::Path;

    pub(super) struct Isolation {
        group: PathBuf,
    }

    impl Isolation {
        pub(super) fn new(cfg: &AppConfig) -> io::Result<Self> {
            let parent = cfg
                .server
                .supervised_cgroup
                .as_ref()
                .ok_or_else(|| io::Error::other("missing supervised_cgroup"))?;
            let parent = parent.canonicalize()?;
            if !parent.starts_with("/sys/fs/cgroup") || parent == Path::new("/sys/fs/cgroup") {
                return Err(io::Error::other("expected a delegated cgroup v2 subtree"));
            }
            let group = parent.join(format!("phc-worker-{:016x}", rand::random::<u64>()));
            fs::create_dir(&group)?;

            let isolation = Self { group };
            isolation.configure(cfg)?;
            Ok(isolation)
        }

        fn configure(&self, cfg: &AppConfig) -> io::Result<()> {
            fs::write(
                self.group.join("memory.max"),
                (cfg.server.supervised_memory_mb * MIB).to_string(),
            )?;
            fs::write(self.group.join("memory.swap.max"), "0")?;
            fs::write(self.group.join("memory.oom.group"), "1")?;
            // Verify kill permission while the leaf is empty.
            fs::write(self.group.join("cgroup.kill"), "1")?;

            Ok(())
        }

        pub(super) fn limit(&self) -> io::Result<u64> {
            self.read_number("memory.max")
        }

        pub(super) fn command(&self) -> Command {
            // Keep launching the running executable even after a deployment.
            Command::new("/proc/self/exe")
        }

        pub(super) fn place(&self, child: &Child) -> io::Result<()> {
            fs::write(self.group.join("cgroup.procs"), child.id().to_string())
        }

        pub(super) fn terminate(&self, child: &mut Child) {
            // If placement failed, the child may still belong to the service's frontend group.
            let _ = child.kill();
            if let Err(error) = fs::write(self.group.join("cgroup.kill"), "1") {
                eprintln!("phc: cannot kill worker cgroup: {error}");
            }
            loop {
                let reaped = matches!(child.try_wait(), Ok(Some(_)));
                let empty = matches!(self.count("cgroup.events", "populated"), Ok(0));
                if reaped && empty {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }

        pub(super) fn read_number(&self, file: &str) -> io::Result<u64> {
            fs::read_to_string(self.group.join(file))?
                .trim()
                .parse()
                .map_err(io::Error::other)
        }

        pub(super) fn count(&self, file: &str, key: &str) -> io::Result<u64> {
            fs::read_to_string(self.group.join(file))?
                .lines()
                .filter_map(|line| line.split_once(' '))
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value.parse().ok())
                .ok_or_else(|| io::Error::other("missing cgroup event counter"))
        }
    }

    pub(super) fn unusable(worker: &mut Worker) -> bool {
        !matches!(worker.child.try_wait(), Ok(None))
    }

    impl Drop for Isolation {
        fn drop(&mut self) {
            let _ = fs::remove_dir(&self.group);
        }
    }
}

#[cfg(any(target_os = "openbsd", target_os = "macos"))]
mod platform {
    use super::*;
    use rustix::process::{Pid, Signal, kill_process_group};
    #[cfg(target_os = "openbsd")]
    use rustix::process::{Resource, Rlimit, setrlimit};
    use std::os::unix::process::CommandExt;

    pub(super) struct Isolation {
        executable: PathBuf,
        limit: u64,
    }

    fn limit_bytes(cfg: &AppConfig) -> u64 {
        cfg.server.supervised_memory_mb as u64 * MIB as u64
    }

    impl Isolation {
        pub(super) fn new(cfg: &AppConfig) -> io::Result<Self> {
            Ok(Self {
                executable: std::env::current_exe()?.canonicalize()?,
                limit: limit_bytes(cfg),
            })
        }

        pub(super) fn limit(&self) -> io::Result<u64> {
            Ok(self.limit)
        }

        pub(super) fn command(&self) -> Command {
            let mut command = Command::new(&self.executable);
            command.process_group(0);
            command
        }

        pub(super) fn terminate(&self, child: &mut Child) {
            // Descendants may still be alive after a worker crash.
            if let Err(error) = kill_process_group(Pid::from_child(child), Signal::KILL)
                && error != rustix::io::Errno::SRCH
            {
                eprintln!("phc: cannot kill worker process group: {error}");
            }
            let _ = child.kill();
            if let Err(error) = child.wait() {
                eprintln!("phc: cannot reap worker: {error}");
            }
        }
    }

    pub(super) fn unusable(worker: &mut Worker) -> bool {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        // Never reap before signalling the group. Keeping the leader's PID
        // reserved prevents a new process group from reusing it. An idle
        // worker should have neither a reply nor EOF pending.
        let mut fds = [PollFd::new(&worker.stream, PollFlags::IN)];
        !matches!(poll(&mut fds, Some(&Timespec::default())), Ok(0))
    }

    #[cfg(target_os = "openbsd")]
    pub(super) fn limit_child(cfg: &AppConfig) -> io::Result<()> {
        let limit = Some(limit_bytes(cfg));
        setrlimit(
            Resource::Data,
            Rlimit {
                current: limit,
                maximum: limit,
            },
        )?;
        Ok(())
    }
}

// Darwin has no reliable address-space limit for these workers. Sample the
// leader even when idle, and fail closed if RSS becomes unreadable.
#[cfg(target_os = "macos")]
struct RssMonitor {
    stop: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "macos")]
impl RssMonitor {
    fn start(child: &Child, stream: &UnixStream, limit: u64) -> io::Result<Self> {
        use rustix::process::{Pid, Signal, kill_process_group};
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let group = Pid::from_child(child);
        let ipc = stream.try_clone()?;
        let pid = child.id().to_string();
        let (stop, rx) = channel();
        let thread = std::thread::Builder::new()
            .name("phc-rss".into())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(POLL) {
                    let rss = Command::new("/bin/ps")
                        .env_clear()
                        .args(["-p", &pid, "-o", "rss="])
                        .output()
                        .ok()
                        .filter(|out| out.status.success())
                        .and_then(|out| String::from_utf8(out.stdout).ok())
                        .and_then(|s| s.trim().parse::<u64>().ok());
                    match rss {
                        Some(kib) if kib <= limit / 1024 => continue,
                        Some(kib) => {
                            eprintln!("phc: worker {pid} RSS exceeded threshold ({kib} KiB)")
                        }
                        None => eprintln!("phc: worker {pid} RSS unavailable"),
                    }
                    // Wake the supervisor, which owns group termination and
                    // reaping. An idle worker must also stop immediately.
                    if let Err(e) = kill_process_group(group, Signal::KILL) {
                        eprintln!("phc: cannot kill monitored worker group: {e}");
                    }
                    let _ = ipc.shutdown(std::net::Shutdown::Both);
                    break;
                }
            })?;
        Ok(Self { stop, thread })
    }

    fn stop(self) {
        // Join before reaping the leader so the group ID cannot be reused.
        let _ = self.stop.send(());
        let _ = self.thread.join();
    }
}

struct Worker {
    #[cfg(target_os = "macos")]
    monitor: Option<RssMonitor>,
    child: Child,
    stream: UnixStream,
    #[cfg(target_os = "linux")]
    oom_kills: u64,
}

impl Worker {
    fn failure_cause(&self, _isolation: &platform::Isolation) -> &'static str {
        #[cfg(target_os = "linux")]
        if _isolation
            .count("memory.events", "oom_kill")
            .is_ok_and(|n| n > self.oom_kills)
        {
            return "cgroup OOM kill";
        }
        "worker or IPC failure"
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Failure {
    Deadline,
    Unavailable,
    Worker,
}

impl Supervisor {
    pub(crate) fn new(
        cfg: Arc<AppConfig>,
        generation: Arc<ApplicationGeneration>,
    ) -> io::Result<Self> {
        let isolation = platform::Isolation::new(&cfg)?;
        let mut supervisor = Self {
            generation,
            cfg,
            metrics: Arc::new(WorkerMetrics {
                isolation,
                replacements: AtomicU64::new(0),
            }),
            worker: None,
            retry_at: Instant::now(),
        };
        supervisor.start(Instant::now() + Duration::from_secs(30), &[], false)?;
        Ok(supervisor)
    }

    fn start(
        &mut self,
        deadline: Instant,
        cancel: &[&AtomicBool],
        restarting: bool,
    ) -> io::Result<()> {
        let (stream, child_stream) = UnixStream::pair()?;
        stream.set_read_timeout(Some(POLL))?;
        stream.set_write_timeout(Some(POLL))?;
        #[cfg(target_os = "linux")]
        let oom_kills = self.metrics.isolation.count("memory.events", "oom_kill")?;
        let stdin = OwnedFd::from(child_stream.try_clone()?);
        let stdout = OwnedFd::from(child_stream);
        let child = self
            .metrics
            .isolation
            .command()
            .arg("supervised-worker")
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .spawn()?;
        self.worker = Some(Worker {
            #[cfg(target_os = "macos")]
            monitor: None,
            child,
            stream,
            #[cfg(target_os = "linux")]
            oom_kills,
        });
        let worker = self.worker.as_mut().expect("worker just spawned");
        // The child waits for its config before constructing the PHP engine.
        let setup = (|| {
            #[cfg(target_os = "linux")]
            self.metrics.isolation.place(&worker.child)?;
            #[cfg(target_os = "macos")]
            {
                worker.monitor = Some(RssMonitor::start(
                    &worker.child,
                    &worker.stream,
                    self.metrics.isolation.limit()?,
                )?);
            }
            let mut ipc = Transfer {
                stream: &mut worker.stream,
                deadline,
                cancel,
            };
            send_json(
                &mut ipc,
                &(
                    &*self.cfg,
                    &self.cfg.base_dir,
                    self.generation.sources.len(),
                ),
                CONFIG_LIMIT,
            )?;
            for (path, source) in &self.generation.sources {
                send_json(&mut ipc, path, CONFIG_LIMIT)?;
                send_frame(&mut ipc, source.as_bytes())?;
            }
            let mut ready = [0; READY.len()];
            ipc.read_exact(&mut ready)?;
            if ready != READY {
                return Err(io::Error::other("invalid worker handshake"));
            }
            Ok(())
        })();
        if let Err(error) = setup {
            self.retire();
            return Err(error);
        }
        if restarting {
            self.metrics.replacements.fetch_add(1, Ordering::Relaxed);
            eprintln!("phc: supervised PHP worker {} ready", worker.child.id());
        }
        Ok(())
    }

    pub(crate) fn execute(
        &mut self,
        job: PhpJob,
        stopping: &AtomicBool,
        generation: Arc<ApplicationGeneration>,
    ) -> Result<PhpResult, Failure> {
        let deadline = job.deadline;
        let cancelled = Arc::clone(&job.cancelled);
        let cancel = [&*cancelled, stopping];
        if stopped(deadline, &cancel) {
            return Err(Failure::Deadline);
        }
        if !Arc::ptr_eq(&generation, &self.generation) {
            self.retire();
            self.generation = generation;
        }
        if let Some(worker) = self.worker.as_mut()
            && platform::unusable(worker)
        {
            self.retire();
        }
        if self.worker.is_none() {
            if Instant::now() < self.retry_at {
                return Err(Failure::Unavailable);
            }
            if let Err(error) = self.start(deadline, &cancel, true) {
                self.retry_at = Instant::now() + Duration::from_millis(250);
                eprintln!("phc: cannot start supervised PHP worker: {error}");
                return Err(if stopped(deadline, &cancel) {
                    Failure::Deadline
                } else {
                    Failure::Unavailable
                });
            }
        }

        let worker = self.worker.as_mut().expect("supervised worker is ready");
        let response = (|| {
            let mut ipc = Transfer {
                stream: &mut worker.stream,
                deadline,
                cancel: &cancel,
            };
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .max(1) as u64;
            let (meta, body) = JobMeta::from_job(job, remaining);
            send_json(&mut ipc, &meta, METADATA_LIMIT)?;
            for frame in body {
                send_frame(&mut ipc, &frame)?;
            }
            drop(meta);
            let meta: ResultMeta = recv_json(&mut ipc, METADATA_LIMIT)?;
            meta.validate()?;
            phc_vm::telemetry::merge_worker(meta.counters);
            #[cfg(feature = "ndx")]
            if let Some(policy) = self.cfg.outbound() {
                policy.metrics().merge(meta.ndx, policy);
            }
            let body = recv_frame(&mut ipc, self.cfg.limits.memory_mb * MIB)?;
            if stopped(deadline, &cancel) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "worker deadline"));
            }
            Ok(PhpResult {
                materialize_us: meta.materialize_us,
                execution_us: meta.execution_us,
                status: meta.status,
                headers: meta.headers,
                diagnostics: meta.diagnostics,
                failed: meta.failed,
                body,
            })
        })();
        match response {
            Ok(response) => Ok(response),
            Err(error) => {
                let timeout = stopped(deadline, &cancel);
                let cause = if timeout {
                    "deadline or cancellation"
                } else {
                    worker.failure_cause(&self.metrics.isolation)
                };
                eprintln!(
                    "phc: retiring PHP worker {}: {cause}: {error}",
                    worker.child.id()
                );
                self.retire();
                Err(if timeout {
                    Failure::Deadline
                } else {
                    Failure::Worker
                })
            }
        }
    }

    fn retire(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            let _ = worker.stream.shutdown(std::net::Shutdown::Both);
            #[cfg(target_os = "macos")]
            if let Some(monitor) = worker.monitor.take() {
                monitor.stop();
            }
            self.metrics.isolation.terminate(&mut worker.child);
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.retire();
    }
}

fn stopped(deadline: Instant, cancel: &[&AtomicBool]) -> bool {
    Instant::now() >= deadline || cancel.iter().any(|flag| flag.load(Ordering::Relaxed))
}

struct Transfer<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
    cancel: &'a [&'a AtomicBool],
}

impl Transfer<'_> {
    fn io<T>(&mut self, mut f: impl FnMut(&mut UnixStream) -> io::Result<T>) -> io::Result<T> {
        while !stopped(self.deadline, self.cancel) {
            match f(self.stream) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                result => return result,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "worker deadline or cancellation",
        ))
    }
}

impl Read for Transfer<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.io(|stream| stream.read(buf))
    }
}

impl Write for Transfer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.io(|stream| stream.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
enum BodyMeta {
    Empty,
    Raw,
    UrlEncoded,
    Multipart {
        count: usize,
        files: Vec<UploadedFile>,
        vars_exceeded: bool,
        files_exceeded: bool,
    },
}

impl BodyMeta {
    fn split(body: RequestBody) -> (Self, Vec<bytes::Bytes>) {
        match body {
            RequestBody::Empty => (Self::Empty, vec![]),
            RequestBody::Raw(b) => (Self::Raw, vec![b]),
            RequestBody::UrlEncoded(b) => (Self::UrlEncoded, vec![b]),
            RequestBody::Multipart(data) => {
                let meta = Self::Multipart {
                    count: data.fields.len(),
                    files: data.files,
                    vars_exceeded: data.vars_exceeded,
                    files_exceeded: data.files_exceeded,
                };
                (
                    meta,
                    data.fields
                        .into_iter()
                        .flat_map(|f| [f.name.into(), f.value.into()])
                        .collect(),
                )
            }
        }
    }

    fn read(
        self,
        input: &mut impl Read,
        mut remaining: usize,
        max_vars: usize,
        max_files: usize,
    ) -> io::Result<RequestBody> {
        Ok(match self {
            Self::Empty => RequestBody::Empty,
            Self::Raw => RequestBody::Raw(recv_frame(input, remaining)?.into()),
            Self::UrlEncoded => RequestBody::UrlEncoded(recv_frame(input, remaining)?.into()),
            Self::Multipart {
                count,
                files,
                vars_exceeded,
                files_exceeded,
            } => {
                if count > max_vars || files.len() > max_files {
                    return Err(io::Error::other("multipart count exceeds limit"));
                }
                let mut fields = Vec::new();
                let mut next = || -> io::Result<Vec<u8>> {
                    let bytes = recv_frame(input, remaining)?;
                    remaining -= bytes.len();
                    Ok(bytes)
                };
                for _ in 0..count {
                    fields.push(FormField {
                        name: next()?,
                        value: next()?,
                    });
                }
                RequestBody::Multipart(MultipartData {
                    fields,
                    files,
                    vars_exceeded,
                    files_exceeded,
                    uploads: Default::default(),
                })
            }
        })
    }
}

#[derive(Serialize, Deserialize)]
struct JobMeta {
    script: PathBuf,
    script_name: String,
    path_info: Option<String>,
    head: RequestHead,
    body: BodyMeta,
    uploads: Vec<PathBuf>,
    request_id: String,
    received_at: SystemTime,
    remaining_ms: u64,
}

impl JobMeta {
    fn from_job(job: PhpJob, remaining_ms: u64) -> (Self, Vec<bytes::Bytes>) {
        let (body, frames) = BodyMeta::split(job.body);
        (
            Self {
                script: job.script,
                script_name: job.script_name,
                path_info: job.path_info,
                head: job.head,
                body,
                uploads: job.uploads,
                request_id: job.request_id,
                received_at: job.received_at,
                remaining_ms,
            },
            frames,
        )
    }

    fn into_job(
        self,
        input: &mut impl Read,
        cfg: &AppConfig,
        frame_started: Instant,
    ) -> io::Result<PhpJob> {
        #[cfg(feature = "ndx-ingress")]
        if let crate::request::RequestOrigin::Ndx { verified } = &self.head.origin
            && (!verified.valid(&self.head.method)
                || !self.head.query.is_empty()
                || self.path_info.is_some())
        {
            return Err(io::Error::other("invalid ingress job"));
        }
        Ok(PhpJob {
            #[cfg(feature = "ndx")]
            wake: Default::default(),
            script: self.script,
            script_name: self.script_name,
            path_info: self.path_info,
            head: self.head,
            body: self.body.read(
                input,
                cfg.server.max_body_mb as usize * MIB,
                cfg.server.max_input_vars,
                cfg.server.max_file_uploads,
            )?,
            uploads: self.uploads,
            request_id: self.request_id,
            received_at: self.received_at,
            deadline: frame_started + Duration::from_millis(self.remaining_ms.min(1_800_000)),
            cancelled: Default::default(),
        })
    }
}

#[derive(Serialize, Deserialize)]
struct ResultMeta {
    materialize_us: u64,
    execution_us: u64,
    counters: phc_vm::telemetry::Counts,
    #[cfg(feature = "ndx")]
    ndx: phc_ext::ndx::NdxMetrics,
    status: u16,
    headers: Vec<(String, String)>,
    diagnostics: Vec<String>,
    failed: bool,
}

impl ResultMeta {
    fn validate(&self) -> io::Result<()> {
        if !(100..=599).contains(&self.status)
            || self.headers.iter().any(|(name, value)| {
                hyper::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                    || hyper::header::HeaderValue::from_bytes(value.as_bytes()).is_err()
            })
        {
            return Err(io::Error::other(
                "invalid worker status or response headers",
            ));
        }
        Ok(())
    }
}

struct BoundedBuffer(Vec<u8>, usize);

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.1 - self.0.len() {
            return Err(io::Error::other("worker metadata exceeds frame limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn send_json(io: &mut impl Write, value: &impl Serialize, max: usize) -> io::Result<()> {
    let mut buffer = BoundedBuffer(Vec::new(), max);
    serde_json::to_writer(&mut buffer, value).map_err(io::Error::other)?;
    send_frame(io, &buffer.0)
}

fn recv_json<T: DeserializeOwned>(io: &mut impl Read, max: usize) -> io::Result<T> {
    serde_json::from_slice(&recv_frame(io, max)?).map_err(io::Error::other)
}

fn read_length(io: &mut impl Read, max: usize) -> io::Result<usize> {
    let mut bytes = [0; 4];
    io.read_exact(&mut bytes)?;
    let size = u32::from_be_bytes(bytes) as usize;
    if size > max {
        return Err(io::Error::other("worker frame exceeds limit"));
    }
    Ok(size)
}

fn recv_frame(io: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let size = read_length(io, max)?;
    let mut body = vec![0; size];
    io.read_exact(&mut body)?;
    Ok(body)
}

fn send_frame(io: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    io.write_all(&size.to_be_bytes())?;
    io.write_all(bytes)
}

/// Internal child entry point. Only the parent owns listeners.
pub fn run_supervised_worker() -> io::Result<()> {
    let (mut cfg, base_dir, count): (AppConfig, PathBuf, usize) =
        recv_json(&mut io::stdin().lock(), CONFIG_LIMIT)?;
    cfg.base_dir = base_dir;
    cfg.validate_limits().map_err(io::Error::other)?;
    if !cfg.server.is_supervised() {
        return Err(io::Error::other("missing supervised worker configuration"));
    }
    #[cfg(target_os = "openbsd")]
    platform::limit_child(&cfg)?;
    std::thread::Builder::new()
        .name("phc-supervised-php".into())
        .stack_size(cfg.server.php_stack_mb * MIB)
        .spawn(move || worker_loop(cfg, count))?
        .join()
        .map_err(|_| io::Error::other("supervised PHP thread panicked"))?
}

fn worker_loop(cfg: AppConfig, count: usize) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut files = Vec::new();
    for _ in 0..count {
        let path = recv_json(&mut input, CONFIG_LIMIT)?;
        let source = String::from_utf8(recv_frame(&mut input, phc_syntax::MAX_SOURCE_BYTES)?)
            .map_err(io::Error::other)?;
        files.push((path, source));
    }
    let engine = Engine::boot(Arc::new(cfg), true, Some(files)).map_err(io::Error::other)?;
    let mut output = io::BufWriter::new(io::stdout().lock());
    output.write_all(&READY)?;
    output.flush()?;
    loop {
        let mut first = [0];
        if input.read(&mut first)? == 0 {
            return Ok(());
        }
        let frame_started = Instant::now();
        let input = &mut first.as_slice().chain(&mut input);
        let meta: JobMeta = recv_json(input, METADATA_LIMIT)?;
        let job = meta.into_job(input, &engine.cfg, frame_started)?;
        #[cfg(feature = "ndx-ingress")]
        if let crate::request::RequestOrigin::Ndx { verified } = &job.head.origin {
            let (script, name) =
                crate::ingress::handler(&engine.cfg, &job.head, &engine.generation())
                    .ok_or_else(|| io::Error::other("unbound ingress job"))?;
            let len = match &job.body {
                RequestBody::Empty => 0,
                RequestBody::Raw(b) | RequestBody::UrlEncoded(b) => b.len(),
                RequestBody::Multipart(_) => {
                    return Err(io::Error::other("invalid ingress multipart"));
                }
            };
            if script != job.script
                || name != job.script_name
                || len > 256 << 10
                || (verified.service.consequence == 1 && len != 0)
            {
                return Err(io::Error::other("invalid ingress script or body"));
            }
        }
        let result = engine.execute(job);
        let meta = ResultMeta {
            materialize_us: result.materialize_us,
            execution_us: result.execution_us,
            counters: phc_vm::telemetry::drain_worker(),
            #[cfg(feature = "ndx")]
            ndx: engine
                .cfg
                .outbound()
                .map(|p| std::mem::take(&mut *p.metrics()))
                .unwrap_or_default(),
            status: result.status,
            headers: result.headers,
            diagnostics: result.diagnostics,
            failed: result.failed,
        };
        send_json(&mut output, &meta, METADATA_LIMIT)?;
        send_frame(&mut output, &result.body)?;
        output.flush()?;
    }
}

#[cfg(test)]
mod frame_tests {
    use super::*;
    #[test]
    fn form_payloads_stay_out_of_metadata() {
        let raw = bytes::Bytes::from_static(b"v[]=first&v[]=second");
        let (meta, frames) = BodyMeta::split(RequestBody::UrlEncoded(raw.clone()));
        assert_eq!(frames, [raw]);
        assert_eq!(serde_json::to_string(&meta).unwrap(), r#""UrlEncoded""#);

        let (meta, frames) = BodyMeta::split(RequestBody::Multipart(MultipartData {
            fields: vec![FormField {
                name: b"v[]".to_vec(),
                value: vec![255; 1 << 20],
            }],
            ..Default::default()
        }));
        assert!(serde_json::to_vec(&meta).unwrap().len() < 128);
        let mut wire = Vec::new();
        for frame in frames {
            send_frame(&mut wire, &frame).unwrap();
        }
        assert!(meta.read(&mut wire.as_slice(), 1 << 20, 1, 0).is_err());
    }

    #[test]
    fn checked_frame_reads() {
        let mut data = Vec::new();
        send_frame(&mut data, b"abc").unwrap();
        let mut input = data.as_slice();
        assert!(recv_frame(&mut input, 2).is_err());
        assert_eq!(input, b"abc");
        assert_eq!(
            recv_frame(&mut &data[..6], 3).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(recv_frame(&mut data.as_slice(), 3).unwrap(), b"abc");
    }
}
