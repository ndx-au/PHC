use super::{Call, Failure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    enabled: bool,
    socket: PathBuf,
    expected_broker_uid: u32,
    timeout_ms: u64,
    max_calls_per_request: usize,
    max_response_bytes: usize,
    operations: HashMap<String, Operation>,
    #[serde(skip)]
    metrics: std::sync::Arc<std::sync::Mutex<super::NdxMetrics>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    target_device_id: String,
    service: String,
    action: String,
    consequence: u8,
    method: String,
    max_request_bytes: Option<usize>,
    path: String,
    #[serde(default)]
    params: HashMap<String, Parameter>,
    #[serde(skip)]
    segments: Vec<PathSegment>,
}

#[derive(Debug, Clone)]
enum PathSegment {
    Literal(String),
    Parameter(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Segment,
    Decimal,
    Uuid,
    Hex,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameter {
    #[serde(default)]
    kind: Kind,
    #[serde(default = "max_param")]
    max_bytes: usize,
}
fn max_param() -> usize {
    255
}

fn segment(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}
fn identifier(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
pub(super) fn device(s: &str) -> bool {
    let Some(raw) = s.strip_prefix("ndi:") else {
        return false;
    };
    raw.len() == 52
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b'2'..=b'7'))
        && raw.ends_with(['a', 'q'])
        && raw.bytes().any(|b| b != b'a')
}
impl Parameter {
    fn accepts(&self, s: &str) -> bool {
        s.len() <= self.max_bytes
            && segment(s)
            && match self.kind {
                Kind::Segment => true,
                Kind::Decimal => s.bytes().all(|b| b.is_ascii_digit()),
                Kind::Hex => s.bytes().all(|b| b.is_ascii_hexdigit()),
                Kind::Uuid => {
                    s.len() == 36
                        && s.bytes().enumerate().all(|(i, b)| {
                            if matches!(i, 8 | 13 | 18 | 23) {
                                b == b'-'
                            } else {
                                b.is_ascii_hexdigit()
                            }
                        })
                }
            }
    }
}

impl Operation {
    fn compile(&mut self) -> Result<(), &'static str> {
        if !device(&self.target_device_id) || !segment(&self.service) || self.service.len() > 63 {
            return Err("invalid ndx target or service");
        }
        match (
            self.consequence,
            self.method.as_str(),
            self.action.as_str(),
            self.max_request_bytes,
        ) {
            (1, "GET", "read", None) => (),
            (2, "POST", action, Some(1..=262144))
                if action != "read"
                    && (1..=63).contains(&action.len())
                    && action.as_bytes()[0].is_ascii_lowercase()
                    && !action.ends_with('-')
                    && action
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') => {}
            _ => {
                return Err(
                    "ndx requires C1 GET read or C2 POST with non-read action and max_request_bytes in 1..=262144",
                );
            }
        }
        let mut names = std::collections::HashSet::new();
        let mut min_len = 0;
        for part in self
            .path
            .strip_prefix('/')
            .ok_or("ndx path must start with /")?
            .split('/')
        {
            if self.segments.len() == 8 {
                return Err("too many ndx path segments");
            }
            if let Some(name) = part.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                if !identifier(name) || !names.insert(name) {
                    return Err("invalid or duplicate ndx parameter");
                }
                self.segments.push(PathSegment::Parameter(name.into()));
                min_len += 2;
            } else {
                if !segment(part) {
                    return Err("invalid ndx path segment");
                }
                self.segments.push(PathSegment::Literal(part.into()));
                min_len += 1 + part.len();
            }
        }
        if min_len > 256
            || self.params.iter().any(|(name, p)| {
                !names.contains(name.as_str()) || !(1..=255).contains(&p.max_bytes)
            })
        {
            return Err("invalid ndx path length or parameter definition");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "Config")]
pub struct NdxPolicy(Config);

impl TryFrom<Config> for NdxPolicy {
    type Error = &'static str;
    fn try_from(mut c: Config) -> Result<Self, Self::Error> {
        if !c.socket.is_absolute()
            || c.socket.file_name().is_none()
            || c.socket
                .components()
                .any(|p| matches!(p, std::path::Component::ParentDir))
            || c.socket.as_os_str().as_encoded_bytes().contains(&0)
        {
            return Err("ndx.socket requires an absolute socket path");
        }
        if !(1..=300_000).contains(&c.timeout_ms)
            || !(1..=1024).contains(&c.max_calls_per_request)
            || !(1..=1 << 20).contains(&c.max_response_bytes)
            || c.operations.is_empty()
        {
            return Err("invalid ndx limits or missing operations");
        }
        for (name, op) in &mut c.operations {
            if !segment(name) || name.len() > 64 {
                return Err("invalid ndx operation name");
            }
            op.compile()?;
        }
        Ok(Self(c))
    }
}

impl NdxPolicy {
    pub fn enabled(&self) -> bool {
        self.0.enabled
    }
    pub fn socket(&self) -> PathBuf {
        self.0.socket.clone()
    }
    pub fn uid(&self) -> u32 {
        self.0.expected_broker_uid
    }
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.0.timeout_ms)
    }
    pub fn max_calls(&self) -> usize {
        self.0.max_calls_per_request
    }
    pub fn max_bytes(&self) -> usize {
        self.0.max_response_bytes
    }

    pub fn metrics(&self) -> std::sync::MutexGuard<'_, super::NdxMetrics> {
        self.0.metrics.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn configured(&self, name: &str) -> bool {
        name.len() <= 64 && self.0.operations.contains_key(name)
    }
    pub(super) fn request_limit(&self, name: &str) -> Option<usize> {
        self.0.operations.get(name)?.max_request_bytes
    }
    pub fn render(&self, name: &str, params: &HashMap<&str, &str>) -> Result<Call, Failure> {
        let deny = || Failure::new("policy");
        if !self.enabled() || name.len() > 64 {
            return Err(deny());
        }
        let op = self.0.operations.get(name).ok_or_else(deny)?;
        let mut path = String::new();
        let mut used = 0;
        for part in &op.segments {
            path.push('/');
            match part {
                PathSegment::Literal(s) => path.push_str(s),
                PathSegment::Parameter(key) => {
                    let val = params.get(key.as_str()).ok_or_else(deny)?;
                    if val.len() > 255
                        || !segment(val)
                        || op.params.get(key).is_some_and(|p| !p.accepts(val))
                    {
                        return Err(deny());
                    }
                    used += 1;
                    path.push_str(val);
                }
            }
            if path.len() > 256 {
                return Err(deny());
            }
        }
        if used != params.len() {
            return Err(deny());
        }
        Ok(Call {
            target_device_id: op.target_device_id.clone(),
            service_name: op.service.clone(),
            action: op.action.clone(),
            consequence: op.consequence,
            method: op.method.clone(),
            path,
            operation_id: None,
            content_type: None,
            body: None,
        })
    }
}
