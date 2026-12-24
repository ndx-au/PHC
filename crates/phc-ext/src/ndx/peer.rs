//! Verified peer metadata shared by the ingress adapter boundary and worker IPC.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub device_id: String,
    pub incarnation_hex: String,
    pub network_hex: String,
    pub capability_hex: String,
    pub grant_hex: String,
    pub generation: String,
    pub expires_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub action: String,
    pub consequence: u8,
    pub port: u16,
    pub protocol: u8,
}

impl Service {
    pub fn accepts(&self, method: &str) -> bool {
        self.port != 0
            && self.protocol == 6
            && Self::valid_operation(&self.name, &self.action, self.consequence, method)
    }
    pub fn valid_operation(name: &str, action: &str, consequence: u8, method: &str) -> bool {
        fn token(s: &str) -> bool {
            (1..=63).contains(&s.len())
                && s.as_bytes()[0].is_ascii_lowercase()
                && !s.ends_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }
        token(name)
            && token(action)
            && matches!(
                (consequence, method, action == "read"),
                (1, "GET", true) | (2, "POST", false)
            )
    }
}

/// PNX1 carries the authenticated device and network, but no overlay IP address.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedNdxPeer {
    pub peer: Peer,
    pub service: Service,
    pub operation_id: Option<String>,
}

impl VerifiedNdxPeer {
    pub fn valid(&self, method: &str) -> bool {
        let p = &self.peer;
        super::policy::device(&p.device_id)
            && [
                &p.incarnation_hex,
                &p.network_hex,
                &p.capability_hex,
                &p.grant_hex,
            ]
            .iter()
            .all(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
            && p.generation
                .parse::<u64>()
                .is_ok_and(|n| n.to_string() == p.generation)
            && p.expires_at != 0
            && self.service.accepts(method)
            && match (self.service.consequence, &self.operation_id) {
                (1, None) => true,
                (2, Some(id)) => {
                    (1..=128).contains(&id.len())
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                }
                _ => false,
            }
    }

    pub fn principal(&self) -> Option<([u8; 32], [u8; 32])> {
        let mut network = [0; 32];
        hex::decode_to_slice(&self.peer.network_hex, &mut network).ok()?;
        let id = &self.peer.device_id;
        if !super::policy::device(id) {
            return None;
        }
        // Unpadded lowercase base32, with canonical padding bits checked above.
        let mut device = [0; 32];
        let mut bits = 0;
        let mut buffer = 0u16;
        let mut out = device.iter_mut();
        for b in id.bytes().skip(4) {
            let digit = if b.is_ascii_lowercase() {
                b - b'a'
            } else {
                b - b'2' + 26
            };
            buffer = (buffer << 5) | u16::from(digit);
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                *out.next()? = (buffer >> bits) as u8;
            }
        }
        Some((network, device))
    }
}

impl VerifiedNdxPeer {
    /// Shared authoritative values. CGI projects strings; the PHP API keeps
    /// consequence numeric and generation lossless across the u64 range.
    pub fn fields(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let p = &self.peer;
        [
            ("device_id", p.device_id.as_str()),
            ("incarnation", &p.incarnation_hex),
            ("network", &p.network_hex),
            ("capability", &p.capability_hex),
            ("grant", &p.grant_hex),
            ("generation", &p.generation),
            ("service", &self.service.name),
            ("action", &self.service.action),
        ]
        .into_iter()
        .chain(self.operation_id.as_deref().map(|id| ("operation_id", id)))
    }
}

pub(super) fn peer(
    iso: &mut phc_vm::RequestIsolate,
    _: &mut phc_vm::CallContext,
) -> crate::NativeResult {
    use phc_value::{PhpArray, PhpValue};
    let Some(verified) = iso.service::<VerifiedNdxPeer>() else {
        return Ok(PhpValue::Null);
    };
    iso.reserve_native(4096)?;
    let mut fields = PhpArray::new();
    for (name, value) in verified.fields() {
        fields.insert(name, crate::str_val(value));
    }
    fields.insert(
        "consequence",
        PhpValue::Int(verified.service.consequence.into()),
    );
    fields.insert(
        "expires_at",
        crate::str_val(verified.peer.expires_at.to_string()),
    );
    Ok(crate::arr_val(fields))
}
