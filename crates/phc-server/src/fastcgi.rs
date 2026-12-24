//! FastCGI responder so PHC can sit behind nginx / Caddy `php_fastcgi` like PHP-FPM.
//!
//! The web server's `SCRIPT_FILENAME` is deliberately ignored: requests are routed through
//! PHC's own document-root resolver, so a misconfigured proxy cannot make PHC execute files
//! outside the root (the classic `cgi.fix_pathinfo` class of bugs). One request per
//! connection at a time (`FCGI_MPXS_CONNS=0`).

use crate::app::App;
use crate::request::{RequestHead, Response};
use bytes::Bytes;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

const BEGIN_REQUEST: u8 = 1;
const ABORT_REQUEST: u8 = 2;
const END_REQUEST: u8 = 3;
const PARAMS: u8 = 4;
const STDIN: u8 = 5;
const STDOUT: u8 = 6;
const GET_VALUES: u8 = 9;
const GET_VALUES_RESULT: u8 = 10;
const UNKNOWN_TYPE: u8 = 11;
const RESPONDER: u16 = 1;
const KEEP_CONN: u8 = 1;
const MAX_PARAMS: usize = 1 << 20;

struct Record {
    kind: u8,
    id: u16,
    content: Vec<u8>,
}

fn decode_record_header(h: [u8; 8]) -> std::io::Result<(u8, u16, usize, usize)> {
    if h[0] != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported FastCGI version",
        ));
    }
    let len = u16::from_be_bytes([h[4], h[5]]) as usize;
    let pad = h[6] as usize;
    Ok((h[1], u16::from_be_bytes([h[2], h[3]]), len, pad))
}

async fn read_record<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Option<Record>> {
    let mut h = [0u8; 8];
    match r.read_exact(&mut h).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let (kind, id, len, pad) = decode_record_header(h)?;
    let mut content = vec![0u8; len + pad];
    r.read_exact(&mut content).await?;
    content.truncate(len);
    Ok(Some(Record { kind, id, content }))
}

/// Framing + sequencing walk of a FastCGI byte stream without dispatching PHP.
///
/// Used by coverage-guided transport fuzzing and unit tests. Truncated trailing
/// bytes yield [`StreamInspect::Incomplete`]; multiplexed or out-of-order records
/// yield `InvalidData` the same way the live responder rejects them.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamInspect {
    Incomplete,
    ValuesQueried,
    Aborted,
    Complete { keep_conn: bool, stdin_len: usize },
}

fn read_record_slice(data: &[u8], pos: &mut usize) -> std::io::Result<Option<Record>> {
    if *pos >= data.len() {
        return Ok(None);
    }
    if data.len() - *pos < 8 {
        return Ok(None);
    }
    let mut h = [0u8; 8];
    h.copy_from_slice(&data[*pos..*pos + 8]);
    *pos += 8;
    let (kind, id, len, pad) = decode_record_header(h)?;
    let need = len + pad;
    if data.len() - *pos < need {
        return Ok(None);
    }
    let content = data[*pos..*pos + len].to_vec();
    *pos += need;
    Ok(Some(Record { kind, id, content }))
}

/// Validate FastCGI record framing and request sequencing on `data`.
///
/// Does not allocate ingress, parse bodies into PHP, or execute scripts. Caps
/// accumulated PARAMS at [`MAX_PARAMS`] and stdin at `max_body` the same way the
/// live loop does before dispatch.
pub fn inspect_record_stream(data: &[u8], max_body: u64) -> std::io::Result<StreamInspect> {
    let mut pos = 0usize;
    let mut req_id = None;
    let mut keep = false;
    let mut params = Vec::new();
    let mut params_done = false;
    let mut stdin_len = 0usize;
    let mut saw_values = false;
    loop {
        let Some(rec) = read_record_slice(data, &mut pos)? else {
            if saw_values && req_id.is_none() {
                return Ok(StreamInspect::ValuesQueried);
            }
            return Ok(StreamInspect::Incomplete);
        };
        match rec.kind {
            BEGIN_REQUEST => {
                if req_id.is_some() || rec.id == 0 || rec.content.len() != 8 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid or multiplexed FastCGI BEGIN_REQUEST",
                    ));
                }
                let role = u16::from_be_bytes([
                    rec.content.first().copied().unwrap_or(0),
                    rec.content.get(1).copied().unwrap_or(0),
                ]);
                if role != RESPONDER {
                    // Live path writes UNKNOWN_ROLE END_REQUEST and continues; treat as incomplete
                    // for the offline inspector (no I/O sink).
                    return Ok(StreamInspect::Incomplete);
                }
                req_id = Some(rec.id);
                keep = rec.content.get(2).is_some_and(|f| f & KEEP_CONN != 0);
            }
            GET_VALUES => {
                saw_values = true;
            }
            ABORT_REQUEST if Some(rec.id) == req_id => {
                return Ok(StreamInspect::Aborted);
            }
            PARAMS if Some(rec.id) == req_id => {
                if params_done {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "FastCGI PARAMS after terminator",
                    ));
                }
                if rec.content.is_empty() {
                    let _ = parse_params(&params)?;
                    params_done = true;
                } else if params.len() + rec.content.len() <= MAX_PARAMS {
                    params.extend_from_slice(&rec.content);
                } else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "FastCGI params too large",
                    ));
                }
            }
            STDIN if Some(rec.id) == req_id => {
                if !params_done {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "FastCGI STDIN before params",
                    ));
                }
                if rec.content.is_empty() {
                    return Ok(StreamInspect::Complete {
                        keep_conn: keep,
                        stdin_len,
                    });
                }
                let next = stdin_len as u64 + rec.content.len() as u64;
                if next <= max_body {
                    stdin_len = next as usize;
                }
            }
            _ => {}
        }
    }
}

async fn write_record<W: AsyncWrite + Unpin>(
    w: &mut W,
    kind: u8,
    id: u16,
    content: &[u8],
) -> std::io::Result<()> {
    let pad = (8 - content.len() % 8) % 8;
    let mut buf = Vec::with_capacity(8 + content.len() + pad);
    buf.extend_from_slice(&[1, kind]);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(&(content.len() as u16).to_be_bytes());
    buf.extend_from_slice(&[pad as u8, 0]);
    buf.extend_from_slice(content);
    buf.extend(std::iter::repeat_n(0u8, pad));
    w.write_all(&buf).await
}

fn read_len(data: &[u8], pos: &mut usize) -> Option<usize> {
    let b = *data.get(*pos)?;
    if b >> 7 == 0 {
        *pos += 1;
        return Some(b as usize);
    }
    let bytes = data.get(*pos..*pos + 4)?;
    *pos += 4;
    Some((u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) & 0x7fff_ffff) as usize)
}

/// Decode the complete parameter stream or reject it without returning a valid prefix.
/// Ambiguous duplicate names and CGI control characters are rejected before dispatch.
pub fn parse_params(data: &[u8]) -> std::io::Result<Vec<(String, String)>> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid FastCGI parameters",
        )
    };
    if data.len() > MAX_PARAMS {
        return Err(invalid());
    }
    let mut out = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut pos = 0;
    while pos < data.len() {
        let nl = read_len(data, &mut pos).ok_or_else(invalid)?;
        let vl = read_len(data, &mut pos).ok_or_else(invalid)?;
        let name_end = pos.checked_add(nl).ok_or_else(invalid)?;
        let value_end = name_end.checked_add(vl).ok_or_else(invalid)?;
        let n = std::str::from_utf8(data.get(pos..name_end).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let v = std::str::from_utf8(data.get(name_end..value_end).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        if n.is_empty()
            || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || v.contains(['\0', '\r', '\n'])
            || !names.insert(n.to_owned())
        {
            return Err(invalid());
        }
        out.push((n.to_owned(), v.to_owned()));
        pos = value_end;
    }
    Ok(out)
}

pub fn encode_params(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    let len = |out: &mut Vec<u8>, n: usize| {
        if n < 128 {
            out.push(n as u8);
        } else {
            out.extend_from_slice(&((n as u32) | 0x8000_0000).to_be_bytes());
        }
    };
    for (k, v) in pairs {
        len(&mut out, k.len());
        len(&mut out, v.len());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(v.as_bytes());
    }
    out
}

fn head_from_params(
    params: &[(String, String)],
    peer: SocketAddr,
    local: SocketAddr,
) -> RequestHead {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let uri = get("REQUEST_URI").or(get("DOCUMENT_URI")).unwrap_or("/");
    let (path, query) = match uri.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (
            uri.to_string(),
            get("QUERY_STRING").unwrap_or("").to_string(),
        ),
    };
    let mut headers = Vec::new();
    for (k, v) in params {
        let name = match k.as_str() {
            "CONTENT_TYPE" => "content-type".to_string(),
            "CONTENT_LENGTH" => "content-length".to_string(),
            k => match k.strip_prefix("HTTP_") {
                Some(h) => h.to_ascii_lowercase().replace('_', "-"),
                None => continue,
            },
        };
        if !v.is_empty() || name.starts_with("content") {
            headers.push((name, v.clone()));
        }
    }
    let ip_port = |a: Option<&str>, p: Option<&str>, fallback: SocketAddr| -> SocketAddr {
        match (
            a.and_then(|a| a.parse().ok()),
            p.and_then(|p| p.parse::<u16>().ok()),
        ) {
            (Some(ip), Some(port)) => SocketAddr::new(ip, port),
            (Some(ip), None) => SocketAddr::new(ip, 0),
            _ => fallback,
        }
    };
    RequestHead {
        method: get("REQUEST_METHOD").unwrap_or("GET").to_string(),
        path,
        query,
        protocol: get("SERVER_PROTOCOL").unwrap_or("HTTP/1.1").to_string(),
        headers,
        // Only trusted web servers may connect (see `serve`), so their REMOTE_ADDR is the client.
        origin: crate::request::RequestOrigin::FastCgi {
            peer: ip_port(get("REMOTE_ADDR"), get("REMOTE_PORT"), peer),
            local: ip_port(get("SERVER_ADDR"), get("SERVER_PORT"), local),
        },
        https: get("HTTPS").is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("off")),
    }
}

pub fn encode_response(resp: &Response) -> Vec<u8> {
    let reason = hyper::StatusCode::from_u16(resp.status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    let mut out = format!("Status: {} {reason}\r\n", resp.status).into_bytes();
    for (k, v) in &resp.headers {
        if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
            continue;
        }
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&resp.body);
    out
}

async fn connection<S: AsyncRead + AsyncWrite + Unpin>(
    app: Arc<App>,
    mut stream: S,
    peer: SocketAddr,
    local: SocketAddr,
) -> std::io::Result<()> {
    let max_body = app.cfg.server.max_body_mb * 1024 * 1024;
    let mut draining = app.draining.subscribe();
    loop {
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(app.cfg.server.request_timeout_secs);
        let mut admission = None;
        let mut req_id = None;
        let mut keep = false;
        let mut params = Vec::new();
        let mut params_done = false;
        let mut parsed_params = Vec::new();
        let mut rate_response = None;
        let mut stdin = Vec::new();
        let mut too_large = false;
        loop {
            if req_id.is_none() && *draining.borrow() {
                return Ok(());
            }
            let Some(rec) = tokio::select! {
                _ = draining.changed(), if req_id.is_none() => return Ok(()),
                record = tokio::time::timeout_at(deadline, read_record(&mut stream)) => record,
            }
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "FastCGI read timeout")
            })??
            else {
                return Ok(());
            };
            match rec.kind {
                BEGIN_REQUEST => {
                    if req_id.is_some() || rec.id == 0 || rec.content.len() != 8 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "invalid or multiplexed FastCGI BEGIN_REQUEST",
                        ));
                    }
                    let role = u16::from_be_bytes([
                        rec.content.first().copied().unwrap_or(0),
                        rec.content.get(1).copied().unwrap_or(0),
                    ]);
                    if role != RESPONDER {
                        // FCGI_UNKNOWN_ROLE
                        write_record(&mut stream, END_REQUEST, rec.id, &[0, 0, 0, 0, 3, 0, 0, 0])
                            .await?;
                        continue;
                    }
                    admission = app.reserve_ingress();
                    req_id = Some(rec.id);
                    keep = rec.content.get(2).is_some_and(|f| f & KEEP_CONN != 0);
                }
                GET_VALUES => {
                    let workers = app.cfg.server.workers.to_string();
                    let body = encode_params(&[
                        ("FCGI_MAX_CONNS", &workers),
                        ("FCGI_MAX_REQS", &workers),
                        ("FCGI_MPXS_CONNS", "0"),
                    ]);
                    write_record(&mut stream, GET_VALUES_RESULT, 0, &body).await?;
                }
                ABORT_REQUEST if Some(rec.id) == req_id => {
                    write_record(&mut stream, END_REQUEST, rec.id, &[0, 0, 0, 0, 0, 0, 0, 0])
                        .await?;
                    return Ok(());
                }
                PARAMS if Some(rec.id) == req_id => {
                    if params_done {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "FastCGI PARAMS after terminator",
                        ));
                    }
                    if rec.content.is_empty() {
                        parsed_params = parse_params(&params)?;
                        params_done = true;
                        let head = head_from_params(&parsed_params, peer, local);
                        rate_response = app.check_rate(&head);
                        if rate_response.is_none()
                            && let Some(lease) = &admission
                            && let Err(status) = lease.declared(&head)
                        {
                            if status == 413 {
                                too_large = true;
                            } else {
                                admission = None;
                            }
                        }
                    } else if params.len() + rec.content.len() <= MAX_PARAMS {
                        params.extend_from_slice(&rec.content);
                    } else {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "FastCGI params too large",
                        ));
                    }
                }
                STDIN if Some(rec.id) == req_id => {
                    if !params_done {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "FastCGI STDIN before params",
                        ));
                    }
                    if rec.content.is_empty() {
                        break;
                    }
                    if stdin.len() as u64 + rec.content.len() as u64 > max_body {
                        too_large = true;
                    } else if !too_large
                        && let Some(lease) = &admission
                        && rate_response.is_none()
                    {
                        if lease
                            .charge((stdin.len() + rec.content.len()) as u64)
                            .is_err()
                        {
                            admission = None;
                            stdin = Vec::new();
                        } else {
                            stdin.extend_from_slice(&rec.content);
                        }
                    }
                }
                k if k > UNKNOWN_TYPE || k == 0 => {
                    write_record(&mut stream, UNKNOWN_TYPE, 0, &[k, 0, 0, 0, 0, 0, 0, 0]).await?;
                }
                _ => {}
            }
        }
        let Some(id) = req_id.filter(|_| params_done) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "FastCGI STDIN before params",
            ));
        };
        let head = head_from_params(&parsed_params, peer, local);
        let resp = if let Some(resp) = rate_response {
            app.metrics.observe(
                resp.status,
                deadline.into_std() - Duration::from_secs(app.cfg.server.request_timeout_secs),
            );
            resp
        } else if admission.is_none() {
            Response::text(503, "Service Unavailable: ingress capacity\n")
        } else if too_large {
            Response::text(413, "Payload Too Large\n")
        } else {
            let body =
                futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(stdin))]);
            app.dispatch_admitted(head, body, admission, Some(deadline.into_std()), true)
                .await
        };
        let out = encode_response(&resp);
        tokio::time::timeout(Duration::from_secs(5), async {
            for chunk in out.chunks(65535) {
                write_record(&mut stream, STDOUT, id, chunk).await?;
            }
            write_record(&mut stream, STDOUT, id, &[]).await?;
            write_record(&mut stream, END_REQUEST, id, &[0, 0, 0, 0, 0, 0, 0, 0]).await?;
            stream.flush().await?;
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "FastCGI response write deadline",
            )
        })??;
        if !keep {
            return Ok(());
        }
    }
}

pub async fn serve(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let local = listener.local_addr()?;
    let mut tasks = tokio::task::JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                if !crate::config::ip_in(&app.cfg.server.trusted_proxies, peer.ip()) {
                    // Only configured web servers may speak FastCGI to us.
                    drop(stream);
                    continue;
                }
                let Ok(connection_permit)=Arc::clone(&app.connections).try_acquire_owned() else {drop(stream);continue;};
                let app = Arc::clone(&app);
                tasks.spawn(async move {
                    let _permit=connection_permit;
                    if let Err(e) = connection(app, stream, peer, local).await {
                        eprintln!("phc fastcgi {peer}: {e}");
                    }
                });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            _ = &mut shutdown => break,
        }
    }
    drop(listener);
    app.begin_drain();
    tokio::time::timeout(
        Duration::from_secs(app.cfg.server.shutdown_grace_secs),
        async { while tasks.join_next().await.is_some() {} },
    )
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "FastCGI drain timed out"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_params_never_return_a_valid_prefix() {
        let valid = encode_params(&[("REQUEST_URI", "/index.php")]);
        for tail in [
            vec![1],
            vec![0x80, 0, 0],
            vec![1, 4, b'X', b'a'],
            vec![0xff, 0xff, 0xff, 0xff, 0x7f],
        ] {
            let mut bytes = valid.clone();
            bytes.extend(tail);
            assert!(parse_params(&bytes).is_err());
        }
        for pairs in [
            vec![("REQUEST_URI", "/a"), ("REQUEST_URI", "/b")],
            vec![("HTTP_X_TEST", "ok\r\nInjected: yes")],
            vec![("HTTP_X_TEST", "nul\0value")],
            vec![("", "empty")],
            vec![("HTTP_X-TEST", "invalid name")],
        ] {
            assert!(parse_params(&encode_params(&pairs)).is_err());
        }
        assert!(parse_params(&[1, 1, b'X', 0xff]).is_err());
        assert!(parse_params(&vec![0; MAX_PARAMS + 1]).is_err());
        assert!(parse_params(&[]).unwrap().is_empty());
    }

    fn encode_record_bytes(kind: u8, id: u16, content: &[u8]) -> Vec<u8> {
        let pad = (8 - content.len() % 8) % 8;
        let mut buf = Vec::with_capacity(8 + content.len() + pad);
        buf.extend_from_slice(&[1, kind]);
        buf.extend_from_slice(&id.to_be_bytes());
        buf.extend_from_slice(&(content.len() as u16).to_be_bytes());
        buf.extend_from_slice(&[pad as u8, 0]);
        buf.extend_from_slice(content);
        buf.extend(std::iter::repeat_n(0u8, pad));
        buf
    }

    #[test]
    fn inspect_record_stream_rejects_invalid_sequences() {
        let begin = encode_record_bytes(BEGIN_REQUEST, 1, &[0, 1, 0, 0, 0, 0, 0, 0]);
        let cases = [
            {
                let mut b = begin.clone();
                b.extend_from_slice(&begin);
                b
            },
            encode_record_bytes(BEGIN_REQUEST, 0, &[0, 1, 0, 0, 0, 0, 0, 0]),
            encode_record_bytes(BEGIN_REQUEST, 1, &[0, 1]),
            {
                let mut b = begin.clone();
                b.extend_from_slice(&encode_record_bytes(STDIN, 1, &[1]));
                b
            },
            {
                let mut b = begin.clone();
                b.extend_from_slice(&encode_record_bytes(PARAMS, 1, &[]));
                b.extend_from_slice(&encode_record_bytes(PARAMS, 1, &[1]));
                b
            },
            {
                let mut b = begin.clone();
                b.extend_from_slice(&encode_record_bytes(PARAMS, 1, &[1]));
                b.extend_from_slice(&encode_record_bytes(PARAMS, 1, &[]));
                b
            },
        ];
        for bytes in cases {
            let err = inspect_record_stream(&bytes, 1024).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn inspect_record_stream_accepts_complete_empty_body() {
        let mut bytes = encode_record_bytes(BEGIN_REQUEST, 1, &[0, 1, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(&encode_record_bytes(
            PARAMS,
            1,
            &encode_params(&[("REQUEST_METHOD", "GET"), ("REQUEST_URI", "/index.php")]),
        ));
        bytes.extend_from_slice(&encode_record_bytes(PARAMS, 1, &[]));
        bytes.extend_from_slice(&encode_record_bytes(STDIN, 1, &[]));
        assert_eq!(
            inspect_record_stream(&bytes, 1024).unwrap(),
            StreamInspect::Complete {
                keep_conn: false,
                stdin_len: 0
            }
        );
    }

    #[tokio::test]
    async fn invalid_request_sequences_are_rejected_before_php() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.php"), "<?php echo 'executed';").unwrap();
        let mut cfg = crate::AppConfig::for_document_root(dir.path()).unwrap();
        cfg.session.save_path = Some(dir.path().join("sessions"));
        cfg.server.workers = 1;
        let app = App::new(cfg).unwrap();
        // (record kind, request id, content): nested BEGIN, zero id, short BEGIN,
        // STDIN before PARAMS, PARAMS after terminator, and truncated parameter data.
        let begin = (BEGIN_REQUEST, 1, vec![0, 1, 0, 0, 0, 0, 0, 0]);
        let cases = vec![
            vec![begin.clone(), begin.clone()],
            vec![(BEGIN_REQUEST, 0, begin.2.clone())],
            vec![(BEGIN_REQUEST, 1, vec![0, 1])],
            vec![begin.clone(), (STDIN, 1, vec![1])],
            vec![begin.clone(), (PARAMS, 1, vec![]), (PARAMS, 1, vec![1])],
            vec![begin, (PARAMS, 1, vec![1]), (PARAMS, 1, vec![])],
        ];
        for records in cases {
            let (mut client, server) = tokio::io::duplex(4096);
            for (kind, id, data) in records {
                write_record(&mut client, kind, id, &data).await.unwrap();
            }
            client.shutdown().await.unwrap();
            let result = connection(
                Arc::clone(&app),
                server,
                "127.0.0.1:1".parse().unwrap(),
                "127.0.0.1:2".parse().unwrap(),
            )
            .await;
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            let mut response = Vec::new();
            client.read_to_end(&mut response).await.unwrap();
            assert!(response.is_empty(), "malformed input must not dispatch PHP");
        }
        app.pool.shutdown().unwrap();
    }

    #[test]
    fn params_round_trip_with_long_values() {
        let long = "x".repeat(300);
        let enc = encode_params(&[
            ("REQUEST_METHOD", "POST"),
            ("HTTP_X_LONG", &long),
            ("REQUEST_URI", "/a.php?q=1"),
        ]);
        let dec = parse_params(&enc).unwrap();
        assert_eq!(dec[1].1.len(), 300);
        let head = head_from_params(
            &dec,
            "127.0.0.1:1".parse().unwrap(),
            "127.0.0.1:2".parse().unwrap(),
        );
        assert_eq!(head.method, "POST");
        assert_eq!(head.path, "/a.php");
        assert_eq!(head.query, "q=1");
        assert_eq!(head.header("x-long").map(str::len), Some(300));
    }
}
