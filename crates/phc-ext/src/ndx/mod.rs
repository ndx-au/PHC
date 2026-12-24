//! Outbound C1/C2 operations over the Go broker v1 protocol.
#[cfg(feature = "ndx-ingress")]
pub mod peer;
#[cfg(feature = "ndx-ingress")]
pub mod pnx;
use crate::str_val;
use base64::{Engine, engine::general_purpose::STANDARD};
use phc_value::PhpValue;
use phc_vm::{ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Resolve directory aliases once, retaining the leaf for a no-follow check or bind.
pub fn socket_path(path: &std::path::Path, owner: u32) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let deny = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let parent = path
        .parent()
        .filter(|_| path.is_absolute())
        .ok_or_else(deny)?;
    let leaf = path.file_name().ok_or_else(deny)?;
    if parent.join(leaf).as_os_str() != path.as_os_str() {
        return Err(deny());
    }
    let dir = parent.canonicalize()?;
    for ancestor in dir.ancestors() {
        let m = ancestor.symlink_metadata()?;
        // A root-owned sticky temporary directory protects an already trusted
        // child from replacement. Never bind directly in a writable directory.
        let sticky = ancestor != dir && m.uid() == 0 && m.mode() & 0o1000 != 0;
        if !m.is_dir() || (m.uid() != 0 && m.uid() != owner) || (m.mode() & 0o022 != 0 && !sticky) {
            return Err(deny());
        }
    }
    Ok(dir.join(leaf))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub device_id: String,
    pub incarnation: [u8; 32],
    pub spki: [u8; 32],
    pub address: std::net::Ipv6Addr,
    pub generation: u64,
    pub peers: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub target_device_id: String,
    pub service_name: String,
    pub action: String,
    pub consequence: u8,
    pub method: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub status: u16,
    #[serde(deserialize_with = "headers")]
    pub headers: HashMap<String, Vec<String>>,
    pub body: String,
}

// Preserve repeated fields, including differently cased or duplicate JSON keys.
fn headers<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<HashMap<String, Vec<String>>, D::Error> {
    use serde::de::{Error, MapAccess, Visitor};
    // Bound per-value overhead even for a malicious array of empty strings.
    struct Values(Vec<String>);
    impl<'de> Deserialize<'de> for Values {
        fn deserialize<T: serde::Deserializer<'de>>(d: T) -> Result<Self, T::Error> {
            struct List;
            impl<'de> Visitor<'de> for List {
                type Value = Values;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("bounded header values")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Values, A::Error> {
                    let mut values = Vec::new();
                    while let Some(value) = seq.next_element::<String>()? {
                        if values.len() >= 128
                            || value.len() > 4096
                            || value.chars().any(char::is_control)
                        {
                            return Err(A::Error::custom("invalid header value"));
                        }
                        values.push(value);
                    }
                    Ok(Values(values))
                }
            }
            d.deserialize_seq(List)
        }
    }
    struct Headers;
    impl<'de> Visitor<'de> for Headers {
        type Value = HashMap<String, Vec<String>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("HTTP headers")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = HashMap::new();
            let mut size = 0;
            while let Some((name, Values(values))) = map.next_entry::<String, Values>()? {
                if result.len() >= 128 {
                    return Err(A::Error::custom("too many header names"));
                }
                if hyper::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                    || values.is_empty()
                {
                    return Err(A::Error::custom("invalid header"));
                }
                for v in &values {
                    size += name.len() + v.len() + 4;
                    if size > 16384 {
                        return Err(A::Error::custom("invalid header value"));
                    }
                }
                result
                    .entry(name.to_ascii_lowercase())
                    .or_insert_with(Vec::new)
                    .extend(values);
            }
            Ok(result)
        }
    }
    d.deserialize_map(Headers)
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub fn decode(data: &[u8], limit: usize) -> Result<Reply, Failure> {
    let bad = Failure::new("protocol");
    let r: Response = serde_json::from_slice(data).map_err(|_| bad.clone())?;
    if !(200..=599).contains(&r.status) || (300..400).contains(&r.status) {
        return Err(bad);
    }
    let mut safe = BTreeMap::new();
    for (name, mut values) in r.headers {
        let value = match name.as_str() {
            "content-encoding" => {
                if values.iter().any(|v| !v.eq_ignore_ascii_case("identity")) {
                    return Err(bad);
                }
                continue;
            }
            "cache-control" => values.join(", "),
            "content-type" | "etag" | "retry-after" | "x-request-id" | "x-ndx-operation-id" => {
                if values.iter().any(|v| v != &values[0]) {
                    return Err(bad);
                }
                values.remove(0)
            }
            _ => continue,
        };
        safe.insert(name, value);
    }
    if r.body.len() > limit.div_ceil(3) * 4 {
        return Err(Failure::new("response_limit"));
    }
    let body = STANDARD.decode(r.body).map_err(|_| bad)?;
    if body.len() > limit {
        return Err(Failure::new("response_limit"));
    }
    Ok(Reply {
        status: r.status,
        headers: safe,
        body,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    NotSubmitted,
    RejectedBeforeDispatch,
    PossiblyDelivered,
    ResponseReceived,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub category: &'static str,
    pub wire: Option<String>,
    pub delivery: DeliveryState,
}
impl Failure {
    pub fn new(category: &'static str) -> Self {
        Self {
            category,
            wire: None,
            delivery: DeliveryState::NotSubmitted,
        }
    }
    pub fn ambiguous(&self) -> bool {
        self.delivery == DeliveryState::PossiblyDelivered
    }
    pub fn throw(self, iso: &mut RequestIsolate) -> VmSignal {
        let id = iso.create_exception("PhcNdxException", self.category, 0);
        iso.set_prop(id, "category", str_val(self.category));
        iso.set_prop(id, "ambiguous", PhpValue::Bool(self.ambiguous()));
        iso.set_prop(
            id,
            "retryable",
            PhpValue::Bool(
                !self.ambiguous()
                    && matches!(self.category, "transport" | "timeout" | "unavailable"),
            ),
        );
        iso.set_prop(
            id,
            "wireCode",
            self.wire.map(str_val).unwrap_or(PhpValue::Null),
        );
        VmSignal::Throw(id)
    }
}
pub(crate) fn register(reg: &mut ExtensionRegistry) {
    #[cfg(feature = "ndx-ingress")]
    reg.register_function("phc_ndx_peer", peer::peer);
    reg.register_function("phc_ndx_call", runtime::call);
    reg.register_function("phc_ndx_invoke", runtime::invoke);
    let mut class = ClassDef::new("PhcNdxException").with_parent("RuntimeException");
    class.add_native_method("getCategory", |iso, id, _| {
        Ok(iso.get_prop(id.unwrap(), "category"))
    });
    class.add_native_method("getWireCode", |iso, id, _| {
        Ok(iso.get_prop(id.unwrap(), "wireCode"))
    });
    class.add_native_method("isRetryable", |iso, id, _| {
        Ok(iso.get_prop(id.unwrap(), "retryable"))
    });
    class.add_native_method("isAmbiguous", |iso, id, _| {
        Ok(iso.get_prop(id.unwrap(), "ambiguous"))
    });
    reg.register_class(class);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_v1_fixtures() {
        serde_json::from_slice::<Summary>(include_bytes!("fixtures/identity.json")).unwrap();
        let c: Call = serde_json::from_slice(include_bytes!("fixtures/call.json")).unwrap();
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            include_str!("fixtures/call.json").trim()
        );
        let write = include_str!("fixtures/write.json").trim();
        let c: Call = serde_json::from_str(write).unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), write);
        let data = include_bytes!("fixtures/response.json");
        let r = decode(data, 3).unwrap();
        assert_eq!(r.body, b"hi\0");
        assert_eq!(r.headers.len(), 2);
        assert_eq!(r.headers["cache-control"], "private, no-store");
        assert_eq!(decode(data, 2).unwrap_err().category, "response_limit");
        for invalid in include_str!("fixtures/malformed.jsonl").lines() {
            assert_eq!(
                decode(invalid.as_bytes(), 32).unwrap_err().category,
                "protocol"
            );
        }
    }
}

#[test]
fn header_limits_and_delivery_state() {
    for vals in [vec!["x".repeat(4097)], vec!["x".repeat(4096); 4]] {
        let json = serde_json::json!({"headers":{"etag":vals},"body":"","status":200});
        assert_eq!(
            decode(json.to_string().as_bytes(), 1).unwrap_err().category,
            "protocol"
        );
    }
    let mut f = Failure::new("transport");
    assert!(!f.ambiguous());
    f.delivery = DeliveryState::PossiblyDelivered;
    assert!(f.ambiguous());
}

mod client;
pub use client::{BrokerClient, BrokerExecutor};
mod policy;
pub use policy::NdxPolicy;
mod runtime;
pub use runtime::NdxRequestContext;

mod metrics;
pub use metrics::NdxMetrics;
