//! Protocol-neutral request/response types and the request-body guard.
//!
//! Upload temp files are owned by [`UploadGuard`]; if the client disconnects, the body is
//! malformed, or a limit trips, the guard is dropped and every staged file is unlinked before
//! PHP ever runs. After the request, files PHP did not `move_uploaded_file()` are removed too.

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use phc_value::{PhpArray, PhpValue, string_from_bytes};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum RequestOrigin {
    Http {
        peer: SocketAddr,
        local: SocketAddr,
    },
    FastCgi {
        peer: SocketAddr,
        local: SocketAddr,
    },
    #[cfg(feature = "ndx-ingress")]
    Ndx {
        verified: Box<phc_ext::ndx::peer::VerifiedNdxPeer>,
    },
}

impl RequestOrigin {
    pub fn endpoints(&self) -> Option<(SocketAddr, SocketAddr)> {
        match self {
            Self::Http { peer, local } | Self::FastCgi { peer, local } => Some((*peer, *local)),
            #[cfg(feature = "ndx-ingress")]
            Self::Ndx { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestHead {
    pub method: String,
    /// Raw (still percent-encoded) path.
    pub path: String,
    pub query: String,
    pub protocol: String,
    pub headers: Vec<(String, String)>,
    pub origin: RequestOrigin,
    pub https: bool,
}

impl RequestHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn request_uri(&self) -> String {
        if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Response {
    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "text/plain; charset=UTF-8".into())],
            body: Bytes::from(body.into()),
        }
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
}

#[derive(Debug)]
pub enum BodyError {
    TooLarge,
    Malformed(String),
    Io(String),
}

impl BodyError {
    pub fn response(&self) -> Response {
        match self {
            BodyError::TooLarge => Response::text(413, "Payload Too Large\n"),
            BodyError::Malformed(m) => Response::text(400, format!("Bad Request: {m}\n")),
            BodyError::Io(_) => Response::text(400, "Bad Request: incomplete body\n"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BodyLimits {
    pub max_body: u64,
    pub max_upload: u64,
    pub max_files: usize,
    pub max_vars: usize,
}

/// Staged upload files. Dropping the guard unlinks every file still at its temp path.
#[derive(Default)]
pub struct UploadGuard {
    files: Vec<tempfile::TempPath>,
}

impl UploadGuard {
    pub fn paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(|p| p.to_path_buf()).collect()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

#[derive(Default)]
pub struct ParsedBody {
    pub post: PhpArray,
    pub files: PhpArray,
    pub raw: Vec<u8>,
    pub uploads: UploadGuard,
    pub notes: Vec<String>,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn collect<S, E>(mut stream: S, max: u64) -> Result<Vec<u8>, BodyError>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| BodyError::Io(e.to_string()))?;
        if out.len() as u64 + chunk.len() as u64 > max {
            return Err(BodyError::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Splits `a=1&b=2` at the `max`-th pair, matching PHP's `max_input_vars` truncation.
fn truncate_pairs(body: &[u8], max: usize) -> (&[u8], bool) {
    let mut seen = 0;
    for (i, &c) in body.iter().enumerate() {
        if c == b'&' {
            seen += 1;
            if seen >= max {
                return (&body[..i], true);
            }
        }
    }
    (body, false)
}

pub fn parse_urlencoded(out: &mut PhpArray, body: &[u8], max_vars: usize, notes: &mut Vec<String>) {
    let (kept, truncated) = truncate_pairs(body, max_vars);
    if truncated {
        notes.push(format!("PHP Warning:  Unknown: Input variables exceeded {max_vars}. To increase the limit change max_input_vars"));
    }
    phc_ext::http::parse_query_into(out, kept);
}

pub async fn parse_body<S, E>(
    head: &RequestHead,
    stream: S,
    limits: BodyLimits,
    upload_dir: &std::path::Path,
) -> Result<ParsedBody, BodyError>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: Into<BoxError> + std::fmt::Display + 'static,
{
    if let Some(len) = head
        .header("content-length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        && len > limits.max_body
    {
        return Err(BodyError::TooLarge);
    }
    let ctype = head.header("content-type").unwrap_or("").to_string();
    let lower = ctype.to_ascii_lowercase();
    let mut parsed = ParsedBody::default();
    let method_has_form = !matches!(head.method.as_str(), "GET" | "HEAD");
    if method_has_form && lower.starts_with("multipart/form-data") {
        let boundary =
            multer::parse_boundary(&ctype).map_err(|e| BodyError::Malformed(e.to_string()))?;
        parse_multipart(stream, boundary, limits, upload_dir, &mut parsed).await?;
        return Ok(parsed);
    }
    let raw = collect(stream, limits.max_body).await?;
    if method_has_form && lower.starts_with("application/x-www-form-urlencoded") {
        parse_urlencoded(&mut parsed.post, &raw, limits.max_vars, &mut parsed.notes);
    }
    parsed.raw = raw;
    Ok(parsed)
}

fn client_basename(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

fn add_file_entry(files: &mut PhpArray, field: &str, entry: [(&str, PhpValue); 6]) {
    let (base, rest) = match field.find('[') {
        Some(p) => (&field[..p], &field[p..]),
        None => (field, ""),
    };
    if base.is_empty() {
        return;
    }
    for (attr, value) in entry {
        phc_ext::http::insert_bracketed(files, &format!("{base}[{attr}]{rest}"), value);
    }
}

async fn parse_multipart<S, E>(
    stream: S,
    boundary: String,
    limits: BodyLimits,
    upload_dir: &std::path::Path,
    parsed: &mut ParsedBody,
) -> Result<(), BodyError>
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: Into<BoxError> + 'static,
{
    let constraints = multer::Constraints::new()
        .size_limit(multer::SizeLimit::new().whole_stream(limits.max_body));
    let mut mp = multer::Multipart::with_constraints(stream, boundary, constraints);
    let mut vars = 0usize;
    let mut file_count = 0usize;
    let map_err = |e: multer::Error| match e {
        multer::Error::StreamSizeExceeded { .. } => BodyError::TooLarge,
        multer::Error::StreamReadFailed(e) => BodyError::Io(e.to_string()),
        other => BodyError::Malformed(other.to_string()),
    };
    while let Some(mut field) = mp.next_field().await.map_err(map_err)? {
        let name = field.name().unwrap_or("").to_string();
        let filename = field.file_name().map(str::to_string);
        let ctype = field
            .content_type()
            .map(|m| m.to_string())
            .unwrap_or_default();
        let Some(filename) = filename else {
            let mut value = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(map_err)? {
                value.extend_from_slice(&chunk);
            }
            vars += 1;
            if vars > limits.max_vars {
                if vars == limits.max_vars + 1 {
                    parsed.notes.push(format!(
                        "PHP Warning:  Unknown: Input variables exceeded {}",
                        limits.max_vars
                    ));
                }
                continue;
            }
            phc_ext::http::insert_bracketed(
                &mut parsed.post,
                &name,
                PhpValue::from_string(string_from_bytes(&value)),
            );
            continue;
        };
        file_count += 1;
        if file_count > limits.max_files {
            while field.chunk().await.map_err(map_err)?.is_some() {}
            if file_count == limits.max_files + 1 {
                parsed.notes.push(format!(
                    "PHP Warning:  Maximum number of allowable file uploads has been exceeded ({})",
                    limits.max_files
                ));
            }
            continue;
        }
        let tmp = tempfile::Builder::new()
            .prefix("php")
            .tempfile_in(upload_dir)
            .map_err(|e| BodyError::Io(e.to_string()))?;
        let (file, path) = tmp.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let mut size: u64 = 0;
        let mut error = 0i64;
        while let Some(chunk) = field.chunk().await.map_err(map_err)? {
            size += chunk.len() as u64;
            if size > limits.max_upload {
                error = 1; // UPLOAD_ERR_INI_SIZE
                continue;
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| BodyError::Io(e.to_string()))?;
        }
        file.flush()
            .await
            .map_err(|e| BodyError::Io(e.to_string()))?;
        drop(file);
        if filename.is_empty() && size == 0 {
            error = 4; // UPLOAD_ERR_NO_FILE
        }
        let keep = error == 0;
        let tmp_name = if keep {
            path.to_string_lossy().into_owned()
        } else {
            String::new()
        };
        add_file_entry(
            &mut parsed.files,
            &name,
            [
                ("name", PhpValue::from_string(client_basename(&filename))),
                ("full_path", PhpValue::from_string(filename.clone())),
                (
                    "type",
                    PhpValue::from_string(if keep { ctype } else { String::new() }),
                ),
                ("tmp_name", PhpValue::from_string(tmp_name)),
                ("error", PhpValue::Int(error)),
                ("size", PhpValue::Int(if keep { size as i64 } else { 0 })),
            ],
        );
        if keep {
            parsed.uploads.files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(ctype: &str) -> RequestHead {
        RequestHead {
            method: "POST".into(),
            path: "/".into(),
            query: String::new(),
            protocol: "HTTP/1.1".into(),
            headers: vec![("Content-Type".into(), ctype.into())],
            origin: crate::request::RequestOrigin::Http {
                peer: "127.0.0.1:1".parse().unwrap(),
                local: "127.0.0.1:2".parse().unwrap(),
            },
            https: false,
        }
    }

    const LIMITS: BodyLimits = BodyLimits {
        max_body: 1 << 20,
        max_upload: 1 << 16,
        max_files: 2,
        max_vars: 1000,
    };

    fn multipart_body() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(
            b"--XX\r\nContent-Disposition: form-data; name=\"user[name]\"\r\n\r\nAda\r\n",
        );
        b.extend_from_slice(b"--XX\r\nContent-Disposition: form-data; name=\"docs[]\"; filename=\"C:\\\\tmp\\\\a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n");
        b.extend_from_slice(b"--XX\r\nContent-Disposition: form-data; name=\"docs[]\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n");
        b.extend_from_slice(b"--XX--\r\n");
        b
    }

    #[tokio::test]
    async fn multipart_builds_php_shapes_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let body = multipart_body();
        let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(body))]);
        let parsed = parse_body(
            &head("multipart/form-data; boundary=XX"),
            stream,
            LIMITS,
            dir.path(),
        )
        .await
        .unwrap();
        let json =
            serde_json::to_string(&PhpValue::from_array(parsed.files.clone()).to_json_value())
                .unwrap();
        assert!(json.contains("\"name\":[\"a.txt\",\"\"]"), "{json}");
        assert!(json.contains("\"error\":[0,4]"), "{json}");
        assert!(json.contains("\"size\":[5,0]"), "{json}");
        let post =
            serde_json::to_string(&PhpValue::from_array(parsed.post.clone()).to_json_value())
                .unwrap();
        assert_eq!(post, "{\"user\":{\"name\":\"Ada\"}}");
        let paths = parsed.uploads.paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "hello");
        drop(parsed);
        assert!(!paths[0].exists(), "upload guard must unlink staged files");
    }

    #[tokio::test]
    async fn aborted_multipart_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = multipart_body();
        body.truncate(body.len() - 40);
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from(body)),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "client went away",
            )),
        ];
        let r = parse_body(
            &head("multipart/form-data; boundary=XX"),
            futures_util::stream::iter(chunks),
            LIMITS,
            dir.path(),
        )
        .await;
        assert!(r.is_err());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "staged files must be removed on abort"
        );
    }

    #[tokio::test]
    async fn oversized_upload_reports_ini_size_and_body_limit_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Vec::new();
        b.extend_from_slice(
            b"--XX\r\nContent-Disposition: form-data; name=\"f\"; filename=\"big.bin\"\r\n\r\n",
        );
        b.extend(std::iter::repeat_n(b'x', (1 << 16) + 1));
        b.extend_from_slice(b"\r\n--XX--\r\n");
        let stream =
            futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(b.clone()))]);
        let parsed = parse_body(
            &head("multipart/form-data; boundary=XX"),
            stream,
            LIMITS,
            dir.path(),
        )
        .await
        .unwrap();
        let json =
            serde_json::to_string(&PhpValue::from_array(parsed.files.clone()).to_json_value())
                .unwrap();
        assert!(json.contains("\"error\":1"), "{json}");
        assert!(parsed.uploads.is_empty());
        let tiny = BodyLimits {
            max_body: 100,
            ..LIMITS
        };
        let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(b))]);
        assert!(matches!(
            parse_body(
                &head("multipart/form-data; boundary=XX"),
                stream,
                tiny,
                dir.path()
            )
            .await,
            Err(BodyError::TooLarge)
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn urlencoded_respects_max_input_vars() {
        let dir = tempfile::tempdir().unwrap();
        let limits = BodyLimits {
            max_vars: 2,
            ..LIMITS
        };
        let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from_static(
            b"a=1&b[]=2&c=3",
        ))]);
        let parsed = parse_body(
            &head("application/x-www-form-urlencoded"),
            stream,
            limits,
            dir.path(),
        )
        .await
        .unwrap();
        let post =
            serde_json::to_string(&PhpValue::from_array(parsed.post.clone()).to_json_value())
                .unwrap();
        assert_eq!(post, "{\"a\":\"1\",\"b\":[\"2\"]}");
        assert_eq!(parsed.raw, b"a=1&b[]=2&c=3");
        assert_eq!(parsed.notes.len(), 1);
    }
}
