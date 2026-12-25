#![forbid(unsafe_code)]

use indexmap::IndexMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct OutputBufferStack {
    limit: usize,
    pub exhausted: bool,
    top_level: Vec<u8>,
    stack: Vec<Vec<u8>>,
    buffered_capacity: usize,
}

impl Default for OutputBufferStack {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputBufferStack {
    pub fn new() -> Self {
        Self {
            top_level: Vec::new(),
            stack: Vec::new(),
            buffered_capacity: 0,
            limit: usize::MAX,
            exhausted: false,
        }
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        if self.total_len().saturating_add(bytes.len()) > self.limit {
            self.exhausted = true;
            return;
        }
        if let Some(active) = self.stack.last_mut() {
            let old = active.capacity();
            active.extend_from_slice(bytes);
            self.buffered_capacity += active.capacity() - old;
        } else {
            self.top_level.extend_from_slice(bytes);
        }
    }

    pub fn ob_start(&mut self) {
        if self.stack.len() >= 1024 {
            self.exhausted = true;
            return;
        }
        self.stack.push(Vec::new());
    }

    pub fn ob_get_contents(&self) -> Option<phc_value::PhpString> {
        self.stack
            .last()
            .map(|b| phc_value::PhpString::from_bytes(b))
    }

    pub fn ob_get_length(&self) -> Option<usize> {
        self.stack.last().map(Vec::len)
    }

    pub fn ob_clean(&mut self) -> bool {
        if let Some(active) = self.stack.last_mut() {
            active.clear();
            true
        } else {
            false
        }
    }

    fn pop_buffer(&mut self) -> Option<Vec<u8>> {
        let buf = self.stack.pop()?;
        self.buffered_capacity -= buf.capacity();
        Some(buf)
    }
    pub fn ob_end_clean(&mut self) -> bool {
        self.pop_buffer().is_some()
    }

    pub fn ob_get_clean(&mut self) -> Option<phc_value::PhpString> {
        self.pop_buffer().map(phc_value::PhpString::from_vec)
    }

    pub fn ob_end_flush(&mut self) -> bool {
        if let Some(buf) = self.pop_buffer() {
            self.write_bytes(&buf);
            true
        } else {
            false
        }
    }

    /// Bytes buffered across all levels (the response body is held until the request ends).
    pub fn total_len(&self) -> usize {
        self.top_level.capacity() + self.buffered_capacity + self.stack.capacity() * 24
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = if limit == 0 { usize::MAX } else { limit };
    }

    pub fn ob_get_level(&self) -> usize {
        self.stack.len()
    }

    /// Flush the current buffer into its parent without destroying the buffer.
    pub fn ob_flush(&mut self) -> bool {
        let Some(active) = self.pop_buffer() else {
            return false;
        };
        self.write_bytes(&active);
        self.stack.push(Vec::new());
        true
    }

    /// `(level, buffer_used)` for each active user buffer, bottom first.
    pub fn ob_levels(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.stack.iter().enumerate().map(|(i, b)| (i, b.len()))
    }

    pub fn finish_all(mut self) -> Vec<u8> {
        while let Some(buf) = self.stack.pop() {
            if let Some(parent) = self.stack.last_mut() {
                parent.extend_from_slice(&buf);
            } else {
                self.top_level.extend_from_slice(&buf);
            }
        }
        self.top_level
    }

    pub fn current_output_lossy(&self) -> String {
        String::from_utf8_lossy(&self.top_level).into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieSpec {
    pub name: String,
    pub value: String,
    pub expires: Option<i64>,
    pub path: String,
    pub domain: String,
    pub secure: bool,
    pub httponly: bool,
    pub samesite: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResponseMeta {
    pub status_code: u16,
    pub headers: Vec<(String, String)>,
    pub cookies: Vec<CookieSpec>,
    pub headers_sent: bool,
}

impl Default for ResponseMeta {
    fn default() -> Self {
        Self {
            status_code: 200,
            headers: Vec::new(),
            cookies: Vec::new(),
            headers_sent: false,
        }
    }
}

impl ResponseMeta {
    pub fn set_header(&mut self, raw_header: &str, replace: bool, response_code: Option<u16>) {
        if let Some(code) = response_code {
            self.status_code = code;
        }
        let trimmed = raw_header.trim();
        if trimmed.to_ascii_lowercase().starts_with("http/") {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 2
                && let Ok(code) = parts[1].parse::<u16>()
            {
                self.status_code = code;
            }
            return;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let name = k.trim().to_string();
            let val = v.trim().to_string();
            if name.eq_ignore_ascii_case("location") && self.status_code == 200 {
                self.status_code = 302;
            }
            if replace {
                self.headers
                    .retain(|(existing_k, _)| !existing_k.eq_ignore_ascii_case(&name));
            }
            self.headers.push((name, val));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Disabled = 0,
    None = 1,
    Active = 2,
}

#[derive(Debug, Clone)]
pub struct SessionCookieParams {
    pub lifetime: i64,
    pub path: String,
    pub domain: String,
    pub secure: bool,
    pub httponly: bool,
    pub samesite: String,
}

impl Default for SessionCookieParams {
    fn default() -> Self {
        Self {
            lifetime: 0,
            path: "/".to_string(),
            domain: String::new(),
            secure: false,
            httponly: true,
            samesite: "Lax".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionState {
    pub status: SessionStatus,
    pub name: String,
    pub id: Option<String>,
    pub save_path: PathBuf,
    pub cookie_params: SessionCookieParams,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            status: SessionStatus::None,
            name: "PHPSESSID".to_string(),
            id: None,
            save_path: std::env::temp_dir().join("phc-sessions"),
            cookie_params: SessionCookieParams::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub(crate) fs_roots: std::sync::OnceLock<std::sync::Arc<crate::filesystem::SandboxRoots>>,
    pub(crate) upload_reads:
        std::collections::HashMap<PathBuf, (std::sync::Arc<cap_std::fs::Dir>, std::ffi::OsString)>,
    pub allowed_roots: Vec<PathBuf>,
    pub env_allowlist: Option<Vec<String>>,
    pub env_overrides: IndexMap<String, String>,
    pub allow_network: bool,
    pub allow_proc_open: bool,
    /// Native SQLite opens by pathname; server use requires an explicit trusted-app opt-in.
    pub allow_file_databases: bool,
    /// Request-local creation mask. Never changes the multithreaded host's umask.
    pub creation_umask: u32,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            allowed_roots: Vec::new(),
            fs_roots: Default::default(),
            upload_reads: Default::default(),
            env_allowlist: None,
            env_overrides: IndexMap::new(),
            allow_network: true,
            allow_proc_open: false,
            allow_file_databases: true,
            creation_umask: initial_creation_umask(),
        }
    }
}

fn initial_creation_umask() -> u32 {
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix("Umask:")
                        .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
                })
            })
            .unwrap_or(0o022)
            & 0o777
    })
}

impl SandboxPolicy {
    /// Resolves `path` (symlinks included, for the part that exists) and checks it is inside
    /// an allowed root. Never trusts the raw path: `..` segments are normalized first.
    pub fn check_path(&self, path: &Path) -> Result<PathBuf, String> {
        let resolved = resolve_real_path(path);
        if self.allowed_roots.is_empty() {
            return Ok(resolved);
        }
        if self.cap_path(&resolved).is_ok() {
            return Ok(resolved);
        }
        Err(format!(
            "open_basedir restriction in effect. File({}) is not within the allowed path(s)",
            path.display()
        ))
    }
}

/// Lexically removes `.`/`..` components without touching the filesystem.
pub fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalizes the deepest existing ancestor of `path` and appends the (normalized) rest.
pub fn resolve_real_path(path: &Path) -> PathBuf {
    let normalized = normalize_lexically(path);
    let mut existing = normalized.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon) = existing.canonicalize() {
            let mut out = canon;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return normalize_lexically(&out);
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                existing = parent.to_path_buf();
            }
            _ => return normalized,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResourceLimits {
    /// Shared with the HTTP disconnect guard. Hard cancellation remains independent.
    pub ignore_user_abort: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub max_ticks: u64,
    pub current_ticks: u64,
    pub max_call_depth: usize,
    pub max_memory_bytes: usize,
    pub deadline: Option<Instant>,
    /// Native stack the interpreter may use below `stack_base` before PHP recursion is
    /// stopped with a fatal error. Must be smaller than the executing thread's stack.
    pub stack_budget_bytes: usize,
    /// Approximate stack address at request entry (set by the isolate).
    pub stack_base: usize,
}

/// Default budget fits Rust's 2 MiB spawned-thread stacks with headroom; hosts that run
/// isolates on larger stacks (server pool, CLI) raise it.
pub const DEFAULT_STACK_BUDGET: usize = 1024 * 1024;

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_ticks: 5_000_000,
            ignore_user_abort: Default::default(),
            cancelled: Default::default(),
            current_ticks: 0,
            max_call_depth: 256,
            max_memory_bytes: 64 * 1024 * 1024, // 64 MiB per isolate default
            deadline: None,
            stack_budget_bytes: DEFAULT_STACK_BUDGET,
            stack_base: 0,
        }
    }
}

/// Address of a local in the caller's frame; used only for distance arithmetic.
#[inline(never)]
pub fn approx_stack_pointer() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

impl ResourceLimits {
    /// Stack budget for a thread created with `thread_stack` bytes: keep a quarter (at least
    /// 512 KiB) in reserve for the work done between two checks.
    pub fn budget_for_thread_stack(thread_stack: usize) -> usize {
        let reserve = (thread_stack / 4).max(512 * 1024);
        thread_stack.saturating_sub(reserve).max(256 * 1024)
    }

    pub fn stack_exhausted(&self) -> bool {
        if self.stack_base == 0 || self.stack_budget_bytes == 0 {
            return false;
        }
        self.stack_base.abs_diff(approx_stack_pointer()) > self.stack_budget_bytes
    }
}

impl ResourceLimits {
    pub fn with_stack(mut self, thread_stack: usize) -> Self {
        self.stack_budget_bytes = Self::budget_for_thread_stack(thread_stack);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = Some(Instant::now() + timeout);
        self
    }
}
