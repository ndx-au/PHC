//! `phc.toml`. Relative paths are resolved against the directory containing the file.

use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {0}: {1}")]
    Read(PathBuf, std::io::Error),
    #[error("invalid config {0}: {1}")]
    Parse(PathBuf, toml::de::Error),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Validation {
    #[default]
    Checked,
    Immutable,
}

fn legacy_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
    match String::deserialize(d)?.as_str() {
        "isolate" => Ok(()),
        _ => Err(serde::de::Error::custom(
            "worker mode was removed. Use [code] preload and validation = \"immutable\"",
        )),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerSection {
    pub http_enabled: bool,
    pub listen: String,
    pub fastcgi_listen: Option<String>,
    pub document_root: PathBuf,
    /// Script that handles paths that are not files (`public/index.php` style routing).
    pub front_controller: Option<String>,
    pub index: Vec<String>,
    #[serde(rename = "mode", skip_serializing, deserialize_with = "legacy_mode")]
    pub legacy_mode: (),
    /// Concurrent PHP executions (dedicated threads).
    pub workers: usize,
    /// Requests allowed to wait for a PHP thread before the server answers 503.
    pub queue: usize,
    pub php_stack_mb: usize,
    /// Source bytes charged in MiB. Zero disables caching.
    pub script_cache_mb: usize,
    /// Maximum code staleness in milliseconds. Zero checks every access.
    pub script_revalidate_ms: u64,
    /// Enable process groups on OpenBSD or macOS. Darwin monitors RSS without a hard cap.
    pub supervised: bool,
    /// Absolute path to a delegated Linux cgroup v2 parent with memory enabled.
    pub supervised_cgroup: Option<PathBuf>,
    pub supervised_memory_mb: usize,
    pub max_body_mb: u64,
    pub max_in_flight: usize,
    /// Per-client token bucket; zero disables rate limiting.
    pub requests_per_second: u32,
    pub request_burst: u32,
    pub rate_limit_clients: usize,
    pub max_connections: usize,
    pub max_buffered_body_mb: u32,
    pub max_static_mb: usize,
    pub max_upload_mb: u64,
    pub max_file_uploads: usize,
    pub max_input_vars: usize,
    pub upload_tmp_dir: Option<PathBuf>,
    pub request_timeout_secs: u64,
    /// Combined budget for listener drain and PHP thread joins.
    pub shutdown_grace_secs: u64,
    pub trusted_proxies: Vec<String>,
    /// Peers allowed to read `/_phc/metrics` (CIDR or address).
    pub ops_allow: Vec<String>,
    /// Extra response headers (e.g. security headers) added to every response.
    pub headers: indexmap::IndexMap<String, String>,
    pub server_name: Option<String>,
    pub request_log: bool,
}

impl ServerSection {
    pub(crate) fn is_supervised(&self) -> bool {
        self.supervised || self.supervised_cgroup.is_some()
    }
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            http_enabled: true,
            listen: "127.0.0.1:8080".into(),
            fastcgi_listen: None,
            document_root: PathBuf::from("."),
            front_controller: None,
            index: vec!["index.php".into(), "index.html".into()],
            legacy_mode: (),
            workers: std::thread::available_parallelism()
                .map(|n| (n.get() * 2).min(32))
                .unwrap_or(8),
            queue: 256,
            php_stack_mb: 4,
            script_cache_mb: 64,
            script_revalidate_ms: 0,
            supervised: false,
            supervised_cgroup: None,
            supervised_memory_mb: 256,
            max_body_mb: 32,
            max_in_flight: 16,
            requests_per_second: 0,
            request_burst: 20,
            rate_limit_clients: 10000,
            max_connections: 128,
            max_buffered_body_mb: 64,
            max_static_mb: 8,
            max_upload_mb: 16,
            max_file_uploads: 20,
            max_input_vars: 1000,
            upload_tmp_dir: None,
            request_timeout_secs: 30,
            shutdown_grace_secs: 5,
            trusted_proxies: vec!["127.0.0.1".into(), "::1".into()],
            ops_allow: vec!["127.0.0.1".into(), "::1".into()],
            headers: Default::default(),
            server_name: None,
            request_log: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct CodeSection {
    pub validation: Validation,
    pub revalidate_ms: Option<u64>,
    pub preload: Vec<PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsSection {
    pub memory_mb: usize,
    pub max_ticks: u64,
    pub max_call_depth: usize,
}

impl Default for LimitsSection {
    fn default() -> Self {
        Self {
            memory_mb: 128,
            max_ticks: 200_000_000,
            // PHP itself has no fixed nesting cap (Xdebug's 512 is optional). Drupal
            // form processing for content-type add exceeds 512; keep stack_budget as
            // the hard safety via php_stack_mb.
            max_call_depth: 8192,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxSection {
    /// Filesystem roots PHP may touch. Empty means: the document root's parent (the app).
    pub allowed_roots: Vec<PathBuf>,
    pub allow_network: bool,
    pub allow_proc_open: bool,
    pub allow_file_databases: bool,
    /// Host environment variables visible to `getenv()`; `PREFIX_*` wildcards allowed.
    pub env_allowlist: Option<Vec<String>>,
    /// Variables injected for PHP only (not set in the host process).
    pub env: indexmap::IndexMap<String, String>,
    /// Load more injected variables from a dotenv-style file (KEY=VALUE lines).
    pub env_file: Option<PathBuf>,
}

impl Default for SandboxSection {
    fn default() -> Self {
        Self {
            allowed_roots: Vec::new(),
            allow_network: false,
            allow_proc_open: false,
            allow_file_databases: false,
            env_allowlist: Some(Vec::new()),
            env: Default::default(),
            env_file: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionSection {
    pub save_path: Option<PathBuf>,
    pub name: String,
    pub cookie_secure: Option<bool>,
    pub cookie_httponly: bool,
    pub cookie_samesite: String,
    pub cookie_lifetime: i64,
    pub gc_maxlifetime: u64,
}

impl Default for SessionSection {
    fn default() -> Self {
        Self {
            save_path: None,
            name: "PHPSESSID".into(),
            cookie_secure: None,
            cookie_httponly: true,
            cookie_samesite: "Lax".into(),
            cookie_lifetime: 0,
            gc_maxlifetime: 1440,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    #[cfg(feature = "ndx")]
    pub ndx: Option<NdxSection>,
    #[cfg(not(feature = "ndx"))]
    #[serde(skip_serializing, deserialize_with = "reject_ndx")]
    pub ndx: (),
    pub server: ServerSection,
    pub code: CodeSection,
    pub limits: LimitsSection,
    pub sandbox: SandboxSection,
    pub session: SessionSection,
    /// php.ini-style overrides (`display_errors`, `date.timezone`, `error_log`, ...).
    pub ini: indexmap::IndexMap<String, String>,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

#[cfg(feature = "ndx")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "NdxSettings")]
pub struct NdxSection {
    #[serde(flatten)]
    outbound: Option<std::sync::Arc<phc_ext::ndx::NdxPolicy>>,
    #[cfg(feature = "ndx-ingress")]
    #[serde(skip_serializing_if = "Option::is_none")]
    ingress: Option<crate::ingress::Ingress>,
}

// Keep the strict outbound policy parser even in an ingress-only binary.
// A flattened Option would silently ignore malformed outbound fields.
#[cfg(feature = "ndx")]
#[derive(Deserialize)]
struct NdxSettings {
    #[cfg(feature = "ndx-ingress")]
    ingress: Option<crate::ingress::Ingress>,
    #[serde(flatten)]
    outbound: serde_json::Map<String, serde_json::Value>,
}

#[cfg(feature = "ndx")]
impl TryFrom<NdxSettings> for NdxSection {
    type Error = String;
    fn try_from(raw: NdxSettings) -> Result<Self, String> {
        #[cfg(not(feature = "ndx-ingress"))]
        if raw.outbound.contains_key("ingress") {
            return Err("[ndx.ingress] requires --features ndx-ingress".into());
        }
        #[cfg(feature = "ndx-ingress")]
        if raw.ingress.is_some() && raw.outbound.is_empty() {
            return Ok(Self {
                outbound: None,
                ingress: raw.ingress,
            });
        }
        let policy = serde_json::from_value(serde_json::Value::Object(raw.outbound))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            outbound: Some(policy),
            #[cfg(feature = "ndx-ingress")]
            ingress: raw.ingress,
        })
    }
}

impl AppConfig {
    #[cfg(feature = "ndx")]
    pub fn outbound(&self) -> Option<&std::sync::Arc<phc_ext::ndx::NdxPolicy>> {
        self.ndx.as_ref()?.outbound.as_ref()
    }
    #[cfg(feature = "ndx-ingress")]
    pub fn ingress(&self) -> Option<&crate::ingress::Ingress> {
        self.ndx.as_ref()?.ingress.as_ref().filter(|i| i.enabled)
    }
    pub fn validate_listeners(&self) -> Result<(), String> {
        #[cfg(feature = "ndx-ingress")]
        if self.ingress().is_some() {
            return Ok(());
        }
        if !self.server.http_enabled && self.server.fastcgi_listen.is_none() {
            return Err("all listeners disabled; enable HTTP, FastCGI or NDX ingress".into());
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text =
            std::fs::read_to_string(path).map_err(|e| ConfigError::Read(path.to_path_buf(), e))?;
        let mut cfg: AppConfig =
            toml::from_str(&text).map_err(|e| ConfigError::Parse(path.to_path_buf(), e))?;
        let base = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        cfg.base_dir = base
            .canonicalize()
            .map_err(|e| ConfigError::Read(base.to_path_buf(), e))?;
        cfg.resolve()?;
        Ok(cfg)
    }

    /// Config for serving `root` directly (`phc serve <dir>` without a file).
    pub fn for_document_root(root: &Path) -> Result<Self, ConfigError> {
        let mut cfg = AppConfig {
            base_dir: std::env::current_dir()
                .map_err(|e| ConfigError::Read(PathBuf::from("."), e))?,
            server: ServerSection {
                document_root: root.to_path_buf(),
                ..Default::default()
            },
            ..Default::default()
        };
        cfg.resolve()?;
        Ok(cfg)
    }

    fn abs(&self, p: &Path) -> PathBuf {
        phc_vm::sapi::normalize_lexically(&self.base_dir.join(p))
    }

    fn resolve(&mut self) -> Result<(), ConfigError> {
        let root = self.abs(&self.server.document_root.clone());
        self.server.document_root = root
            .canonicalize()
            .map_err(|e| ConfigError::Invalid(format!("document_root {}: {e}", root.display())))?;
        if self.sandbox.allowed_roots.is_empty() {
            let app = self
                .server
                .document_root
                .parent()
                .unwrap_or(&self.server.document_root)
                .to_path_buf();
            self.sandbox.allowed_roots.push(app);
        } else {
            self.sandbox.allowed_roots = self
                .sandbox
                .allowed_roots
                .iter()
                .map(|p| self.abs(p))
                .collect();
        }
        self.sandbox.allowed_roots = self
            .sandbox
            .allowed_roots
            .iter()
            .map(|p| {
                p.canonicalize()
                    .map_err(|e| ConfigError::Invalid(format!("allowed root: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(p) = self.server.upload_tmp_dir.clone() {
            self.server.upload_tmp_dir = Some(self.abs(&p));
        }
        if let Some(p) = self.session.save_path.clone() {
            self.session.save_path = Some(self.abs(&p));
        }
        self.code.preload = self.code.preload.iter().map(|p| self.abs(p)).collect();
        if let Some(p) = self.sandbox.env_file.clone() {
            let p = self.abs(&p);
            let text = std::fs::read_to_string(&p).map_err(|e| ConfigError::Read(p.clone(), e))?;
            for (k, v) in parse_env_file(&text) {
                self.sandbox.env.entry(k).or_insert(v);
            }
        }
        self.validate_limits()?;
        if self.server.workers == 0 {
            return Err(ConfigError::Invalid(
                "server.workers must be at least 1".into(),
            ));
        }
        for list in [&self.server.trusted_proxies, &self.server.ops_allow] {
            for entry in list {
                if Cidr::parse(entry).is_none() {
                    return Err(ConfigError::Invalid(format!(
                        "invalid address or CIDR: {entry}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn validate_limits(&self) -> Result<(), ConfigError> {
        let s = &self.server;
        if let Some(path) = &s.supervised_cgroup
            && (!cfg!(target_os = "linux") || !path.is_absolute())
        {
            return Err(ConfigError::Invalid(
                "supervised_cgroup requires Linux and an absolute cgroup v2 path".into(),
            ));
        }
        if s.supervised
            && !cfg!(any(target_os = "openbsd", target_os = "macos"))
            && s.supervised_cgroup.is_none()
        {
            return Err(ConfigError::Invalid(
                "supervised = true requires OpenBSD, macOS or a supervised_cgroup on Linux".into(),
            ));
        }
        if s.is_supervised() && !(32..=4096).contains(&s.supervised_memory_mb) {
            return Err(ConfigError::Invalid(
                "supervised_memory_mb must be 32–4096 MiB per worker".into(),
            ));
        }
        // OpenBSD charges anonymous thread stacks against RLIMIT_DATA.
        // Leave room for the runtime, request buffers and allocator overhead.
        #[cfg(target_os = "openbsd")]
        if s.is_supervised() && s.supervised_memory_mb.saturating_sub(s.php_stack_mb) < 48 {
            return Err(ConfigError::Invalid("OpenBSD supervised_memory_mb must exceed php_stack_mb by at least 48 MiB; lower php_stack_mb or raise the worker limit".into()));
        }

        if !(1..=128).contains(&s.workers)
            || s.requests_per_second > 100000
            || !(1..=100000).contains(&s.request_burst)
            || !(1..=100000).contains(&s.rate_limit_clients)
            || s.queue > 4096
            || !(2..=256).contains(&s.php_stack_mb)
            || !(1..=256).contains(&s.max_body_mb)
            || s.max_upload_mb > s.max_body_mb
            || !(1..=256).contains(&s.max_in_flight)
            || !(1..=4096).contains(&s.max_connections)
            || !(1..=64).contains(&s.max_static_mb)
            || !(1..=1800).contains(&s.request_timeout_secs)
            || !(1..=1800).contains(&s.shutdown_grace_secs)
            || s.max_buffered_body_mb < (s.max_body_mb as u32).max(s.max_static_mb as u32)
            || s.max_buffered_body_mb > 4096
            || !(1..=4096).contains(&self.limits.memory_mb)
        {
            return Err(ConfigError::Invalid(
                "server resource limits are outside supported bounds".into(),
            ));
        }
        Ok(())
    }

    pub fn upload_dir(&self) -> PathBuf {
        self.server
            .upload_tmp_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
    }

    pub fn session_dir(&self) -> PathBuf {
        self.session.save_path.clone().unwrap_or_else(|| {
            use sha2::Digest;
            let identity = hex::encode(sha2::Sha256::digest(
                self.server.document_root.as_os_str().as_encoded_bytes(),
            ));
            std::env::temp_dir()
                .join(format!("phc-state-{}", rustix::process::geteuid().as_raw()))
                .join(identity)
                .join("sessions")
        })
    }
}

/// Private state is never adopted from a symlink or another user.
pub fn private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(std::io::Error::other(
            "state path must be a private directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(std::io::Error::other(
                "state directory must belong to server user with mode 0700",
            ));
        }
    }
    Ok(())
}

pub fn parse_env_file(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        let v = if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\'')))
        {
            &v[1..v.len() - 1]
        } else {
            v
        };
        out.push((k.trim().to_string(), v.to_string()));
    }
    out
}

/// An address range (`10.0.0.0/8`, `::1`, `192.168.0.0/16`).
#[derive(Debug, Clone, Copy)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Option<Self> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p.parse::<u8>().ok()?)),
            None => (s, None),
        };
        let addr: IpAddr = a.trim().parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = p.unwrap_or(max);
        (prefix <= max).then_some(Self { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(i)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                u32::from(n) & mask == u32::from(i) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(i)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.prefix)
                };
                u128::from(n) & mask == u128::from(i) & mask
            }
            _ => false,
        }
    }
}

pub fn ip_in(list: &[String], ip: IpAddr) -> bool {
    list.iter()
        .filter_map(|s| Cidr::parse(s))
        .any(|c| c.contains(ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_matching() {
        let c = Cidr::parse("10.0.0.0/8").unwrap();
        assert!(c.contains("10.0.0.21".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));
        assert!(Cidr::parse("::1").unwrap().contains("::1".parse().unwrap()));
        assert!(
            Cidr::parse("127.0.0.1")
                .unwrap()
                .contains("::ffff:127.0.0.1".parse().unwrap())
        );
        assert!(Cidr::parse("10.0.0.0/33").is_none());
    }

    #[test]
    fn env_file() {
        let v = parse_env_file("# c\nexport A=1\nB=\"two words\"\nC='x'\n\nbad\n");
        assert_eq!(
            v,
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "x".into())
            ]
        );
    }
}

#[cfg(not(feature = "ndx"))]
fn reject_ndx<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom("[ndx] requires --features ndx"))
}

#[cfg(all(test, not(feature = "ndx")))]
#[test]
fn compiled_out_ndx_is_rejected() {
    assert!(
        toml::from_str::<AppConfig>("[ndx]")
            .unwrap_err()
            .to_string()
            .contains("--features ndx")
    );
}

#[cfg(all(test, feature = "ndx"))]
#[test]
fn ndx_config_and_paths() {
    use std::collections::HashMap;
    let cfg = format!(
        r#"[ndx]
enabled=true
socket="/run/broker.sock"
expected_broker_uid=1000
timeout_ms=500
max_calls_per_request=3
max_response_bytes=4096
[ndx.operations.lookup]
target_device_id="ndi:{}a"
service="inventory"
action="read"
consequence=1
method="GET"
path="/v1/{{id}}"
[ndx.operations.lookup.params.id]
kind="decimal"
max_bytes=4
"#,
        "b".repeat(51)
    );
    for (key, bad) in [
        ("enabled", "unknown"),
        ("service=", "unknown="),
        ("kind=", "unknown="),
        ("/run", "run"),
        ("timeout_ms=500", "timeout_ms=0"),
        ("expected_broker_uid=1000", ""),
        ("consequence=1", "consequence=2"),
        ("GET", "POST"),
        ("read", "write"),
        ("max_bytes=4", "max_bytes=0"),
        ("decimal", "other"),
        ("v1/{id}", "v1/{id}/{id}"),
        ("v1/{id}", "v1/x-{id}"),
        ("v1/{id}", "v1/{ID}"),
        ("v1", "v1/"),
        ("v1", ".."),
        ("{id}\"", "{id}/\""),
        ("v1", "a/b/c/d/e/f/g/h"),
    ] {
        assert!(
            toml::from_str::<AppConfig>(&cfg.replace(key, bad)).is_err(),
            "{bad}"
        );
    }
    let write = cfg
        .replace("GET", "POST")
        .replace("read", "set-2")
        .replace("consequence=1", "consequence=2\nmax_request_bytes=262144");
    toml::from_str::<AppConfig>(&write).unwrap();
    for (field, invalid) in [
        ("POST", "GET"),
        ("set-2", "read"),
        ("set-2", "Bad"),
        ("set-2", "a-"),
        ("set-2", "-a"),
        ("set-2", "a_b"),
        ("262144", "262145"),
        ("262144", "0"),
        ("consequence=2", "consequence=1"),
        ("max_request_bytes=262144", ""),
    ] {
        assert!(
            toml::from_str::<AppConfig>(&write.replace(field, invalid)).is_err(),
            "{invalid}"
        );
    }
    for (kind, good, bad) in [
        ("segment", "sku-1", "/"),
        ("decimal", "123", "a"),
        ("hex", "ab12", "gx"),
        ("uuid", "12345678-1234-1234-1234-123456789abc", "123"),
    ] {
        let text = cfg
            .replace("decimal", kind)
            .replace("max_bytes=4", "max_bytes=255");
        let app = toml::from_str::<AppConfig>(&text).unwrap();
        let p = app.ndx.unwrap().outbound.unwrap();
        assert_eq!(
            p.render("lookup", &HashMap::from([("id", good)]))
                .unwrap()
                .path,
            format!("/v1/{good}")
        );
        for invalid in [
            bad,
            "../secret",
            ".",
            "..",
            "?x=1",
            "#frag",
            "%2f",
            "a/b",
            "",
            "é",
            &"x".repeat(253),
        ] {
            assert_eq!(
                p.render("lookup", &HashMap::from([("id", invalid)]))
                    .unwrap_err()
                    .category,
                "policy"
            );
        }
        for args in [
            HashMap::new(),
            HashMap::from([("id", good), ("extra", "1")]),
        ] {
            assert!(p.render("lookup", &args).is_err());
        }
    }
    let p = toml::from_str::<AppConfig>(&cfg)
        .unwrap()
        .ndx
        .unwrap()
        .outbound
        .unwrap();
    assert!(
        p.render("lookup", &HashMap::from([("id", "12345")]))
            .is_err()
    );
    assert!(p.render("unknown", &HashMap::new()).is_err());
}

#[test]
fn listener_set_after_overrides() {
    let mut cfg = AppConfig::default();
    assert!(cfg.server.http_enabled && cfg.validate_listeners().is_ok());
    cfg.server.http_enabled = false;
    assert!(cfg.validate_listeners().is_err());
    cfg.server.fastcgi_listen = Some("127.0.0.1:0".into());
    assert!(cfg.validate_listeners().is_ok());
    let parsed =
        toml::from_str::<AppConfig>("[server]\nhttp_enabled=false\n[ndx.ingress]\nenabled=false");
    #[cfg(not(feature = "ndx-ingress"))]
    assert!(parsed.unwrap_err().to_string().contains("--features ndx"));
    #[cfg(feature = "ndx-ingress")]
    assert!(parsed.unwrap().validate_listeners().is_err());
}

#[test]
fn supervision_requires_native_isolation() {
    let mut cfg = AppConfig::default();
    assert_eq!(cfg.server.php_stack_mb, 4);
    assert!(!cfg.server.is_supervised());
    cfg.server.supervised = true;
    assert_eq!(
        cfg.validate_limits().is_ok(),
        cfg!(any(target_os = "openbsd", target_os = "macos"))
    );
    cfg.server.supervised_cgroup = Some("relative".into());
    assert!(cfg.validate_limits().is_err());
    cfg.server.supervised_cgroup = Some("/sys/fs/cgroup/delegated".into());
    assert_eq!(cfg.validate_limits().is_ok(), cfg!(target_os = "linux"));
    cfg.server.supervised = false;
    assert!(cfg.server.is_supervised());
    assert_eq!(cfg.validate_limits().is_ok(), cfg!(target_os = "linux"));
    if cfg!(target_os = "openbsd") {
        cfg.server.supervised_cgroup = None;
        cfg.server.supervised = true;
        cfg.server.supervised_memory_mb = 51;
        assert!(cfg.validate_limits().is_err());
        cfg.server.supervised_memory_mb = 52;
        assert!(cfg.validate_limits().is_ok());
        for cap in [64, 96] {
            cfg.server.supervised_memory_mb = cap;
            cfg.server.php_stack_mb = 64;
            assert!(cfg.validate_limits().is_err());
            cfg.server.php_stack_mb = 8;
            assert!(cfg.validate_limits().is_ok());
        }
    }
    for limit in [0, 31, 4097] {
        cfg.server.supervised_memory_mb = limit;
        assert!(cfg.validate_limits().is_err());
    }
}
