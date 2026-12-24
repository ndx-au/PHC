//! Single-exchange PNX1 framing. A live reader must continue watching for
//! cancellation or extra bytes after read_request returns.
#![forbid(unsafe_code)]

use super::peer::{Peer, Service, VerifiedNdxPeer};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, io};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const META: usize = 16 << 10;
const REQUEST: usize = 256 << 10;
const RESPONSE: usize = 1 << 20;
pub type Headers = BTreeMap<String, Vec<String>>;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid PNX1 frame")
}

fn headers<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Headers, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = Headers;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique PNX1 headers")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Headers, A::Error> {
            let mut result = Headers::new();
            while let Some((key, values)) = map.next_entry()? {
                if result.insert(key, values).is_some() {
                    return Err(serde::de::Error::custom("duplicate header"));
                }
            }
            Ok(result)
        }
    }
    d.deserialize_map(Unique)
}

pub fn response_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "etag"
            | "cache-control"
            | "retry-after"
            | "x-request-id"
            | "x-ndx-operation-id"
    )
}

fn valid_headers(h: &Headers, allowed: fn(&str) -> bool) -> bool {
    h.iter().all(|(k, values)| {
        allowed(k)
            && !values.is_empty()
            && values
                .iter()
                .all(|v| v.trim() == v && !v.bytes().any(|b| b < 32 || b == 127))
    })
}

pub fn valid_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    path.len() <= 256
        && rest.split('/').count() <= 8
        && rest.split('/').all(|s| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    method: String,
    path: String,
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_id: Option<String>,
    #[serde(deserialize_with = "headers")]
    headers: Headers,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestMeta {
    peer: Peer,
    service: Service,
    request: Request,
    remaining_ms: u64,
}

pub struct Incoming {
    pub verified: VerifiedNdxPeer,
    pub method: String,
    pub path: String,
    pub headers: Headers,
    pub remaining_ms: u64,
    pub body: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseMeta {
    pub status: u16,
    #[serde(deserialize_with = "headers")]
    pub headers: Headers,
}

trait Meta: Serialize + DeserializeOwned {
    fn limit(&self) -> io::Result<usize>;
    fn budget_ms(&self) -> u64 {
        30_000
    }
}
impl Meta for RequestMeta {
    fn budget_ms(&self) -> u64 {
        self.remaining_ms.min(30_000)
    }
    fn limit(&self) -> io::Result<usize> {
        let r = &self.request;
        let verified = VerifiedNdxPeer {
            peer: self.peer.clone(),
            service: self.service.clone(),
            operation_id: r.operation_id.clone(),
        };
        if !verified.valid(&r.method)
            || self.remaining_ms == 0
            || !r.query.is_empty()
            || !valid_path(&r.path)
            || !valid_headers(&r.headers, |k| {
                matches!(
                    k,
                    "accept" | "content-type" | "if-none-match" | "if-match" | "x-request-id"
                )
            })
        {
            return Err(invalid());
        }
        Ok(if self.service.consequence == 1 {
            0
        } else {
            REQUEST
        })
    }
}
impl Meta for ResponseMeta {
    fn limit(&self) -> io::Result<usize> {
        if !matches!(self.status, 200..=299 | 400..=599)
            || !valid_headers(&self.headers, response_header)
        {
            return Err(invalid());
        }
        Ok(if matches!(self.status, 204 | 205) {
            0
        } else {
            RESPONSE
        })
    }
}

async fn read<M: Meta>(
    src: &mut (impl AsyncRead + Unpin),
    cap: usize,
    admit: impl FnOnce(usize) -> io::Result<()>,
) -> io::Result<(M, Vec<u8>)> {
    let started = tokio::time::Instant::now();
    if src.read_u32().await? != u32::from_be_bytes(*b"PNX1") {
        return Err(invalid());
    }
    let len = usize::try_from(src.read_u32().await?).map_err(|_| invalid())?;
    if !(1..=META).contains(&len) {
        return Err(invalid());
    }
    let mut raw = vec![0; len];
    src.read_exact(&mut raw).await?;
    let meta: M = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    // Serde also accepts positional structs and optional nulls. Require the
    // exact named shape after typed decoding, independent of object order.
    if serde_json::from_slice::<serde_json::Value>(&raw)? != serde_json::to_value(&meta)? {
        return Err(invalid());
    }
    let limit = cap.min(meta.limit()?);
    let deadline = started + std::time::Duration::from_millis(meta.budget_ms());
    tokio::time::timeout_at(deadline, async {
        let size = usize::try_from(src.read_u64().await?).map_err(|_| invalid())?;
        if size > limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        admit(size)?;
        let mut body = vec![0; size];
        src.read_exact(&mut body).await?;
        Ok((meta, body))
    })
    .await?
}

pub async fn read_request(
    src: &mut (impl AsyncRead + Unpin),
    cap: usize,
    admit: impl FnOnce(usize) -> io::Result<()>,
) -> io::Result<Incoming> {
    let (m, body) = read::<RequestMeta>(src, cap, admit).await?;
    Ok(Incoming {
        verified: VerifiedNdxPeer {
            peer: m.peer,
            service: m.service,
            operation_id: m.request.operation_id,
        },
        method: m.request.method,
        path: m.request.path,
        headers: m.request.headers,
        remaining_ms: m.remaining_ms,
        body,
    })
}

fn prefix(meta: &impl Meta, size: usize, cap: usize) -> io::Result<Vec<u8>> {
    if size > cap.min(meta.limit()?) {
        return Err(invalid());
    }
    // Serialize into fixed storage so an oversized PHP header cannot cause
    // an unbounded allocation before rejection.
    let mut storage = vec![0; META + 16];
    let mut dst = &mut storage[8..8 + META];
    serde_json::to_writer(&mut dst, meta).map_err(|_| invalid())?;
    let len = META - dst.len();
    storage[..4].copy_from_slice(b"PNX1");
    storage[4..8].copy_from_slice(&(len as u32).to_be_bytes());
    storage[8 + len..16 + len].copy_from_slice(&(size as u64).to_be_bytes());
    storage.truncate(16 + len);
    Ok(storage)
}

pub async fn write_response(
    dst: &mut (impl AsyncWrite + Unpin),
    meta: &ResponseMeta,
    body: &[u8],
    cap: usize,
) -> io::Result<()> {
    dst.write_all(&prefix(meta, body.len(), cap)?).await?;
    dst.write_all(body).await?;
    dst.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    async fn captured<M: Meta>(frame: &[u8]) -> io::Result<(M, Vec<u8>)> {
        let mut src = frame;
        let pair = read(&mut src, usize::MAX, |_| Ok(())).await?;
        if !src.is_empty() {
            return Err(invalid());
        }
        Ok(pair)
    }

    #[tokio::test]
    async fn go_frames() {
        #[derive(Deserialize)]
        struct Vector {
            name: String,
            direction: String,
            valid: bool,
            frame_base64: String,
        }
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("fixtures/frames.json")).unwrap();
        for v in vectors {
            let frame = STANDARD.decode(v.frame_base64).unwrap();
            if v.valid && v.direction == "request" {
                let mut held = Vec::new();
                for _ in 0..8 {
                    let mut charged = None;
                    let request = read_request(&mut frame.as_slice(), 32 << 20, |n| {
                        charged = Some(n);
                        Ok(())
                    })
                    .await
                    .unwrap();
                    assert_eq!(charged, Some(request.body.len()));
                    held.push(request);
                }
                let len = held[0].body.len();
                let mut header = frame[..frame.len() - len].to_vec();
                let start = header.len() - 8;
                header[start..].copy_from_slice(&((REQUEST + 1) as u64).to_be_bytes());
                assert!(
                    read_request(&mut header.as_slice(), 32 << 20, |_| panic!())
                        .await
                        .is_err()
                );
                if len > 0 {
                    let mut src = frame.as_slice();
                    assert!(
                        read_request(
                            &mut src,
                            32 << 20,
                            |_| Err(io::ErrorKind::WouldBlock.into())
                        )
                        .await
                        .is_err()
                    );
                    assert_eq!(src.len(), len);
                }
            }
            let ok = match v.direction.as_str() {
                "request" => captured::<RequestMeta>(&frame).await.map(|(m, b)| {
                    assert_eq!(m.peer.generation, u64::MAX.to_string());
                    assert_eq!([prefix(&m, b.len(), REQUEST).unwrap(), b].concat(), frame);
                }),
                "response" => captured::<ResponseMeta>(&frame).await.map(|(m, b)| {
                    assert_eq!([prefix(&m, b.len(), RESPONSE).unwrap(), b].concat(), frame);
                }),
                _ => panic!("bad direction"),
            };
            println!("{}: {ok:?}", v.name);
            assert_eq!(ok.is_ok(), v.valid, "{}", v.name);
        }
    }

    #[tokio::test]
    async fn strict_headers_and_configured_caps() {
        for json in [
            r#"{"status":200,"headers":{"etag":["x"],"etag":["y"]}}"#,
            r#"{"status":200,"headers":{"etag":[]}}"#,
            r#"[200,{}]"#,
        ] {
            let mut frame = b"PNX1".to_vec();
            frame.extend((json.len() as u32).to_be_bytes());
            frame.extend(json.as_bytes());
            frame.extend(0u64.to_be_bytes());
            assert!(captured::<ResponseMeta>(&frame).await.is_err());
        }
        let mut m = ResponseMeta {
            status: 200,
            headers: Headers::new(),
        };
        assert!(prefix(&m, RESPONSE, RESPONSE).is_ok());
        assert!(prefix(&m, RESPONSE + 1, usize::MAX).is_err());
        assert!(prefix(&m, 2, 1).is_err());
        m.headers.insert("etag".into(), vec!["a".repeat(META)]);
        assert!(prefix(&m, 0, RESPONSE).is_err());
    }
}
