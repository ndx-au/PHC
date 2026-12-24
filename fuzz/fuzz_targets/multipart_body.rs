#![no_main]
#![forbid(unsafe_code)]
//! Multipart body parsing under upload limits; never evaluates fuzz bytes as PHP.
use bytes::Bytes;
use futures_util::stream;
use libfuzzer_sys::fuzz_target;
use phc_server::request::{BodyLimits, RequestHead, parse_body};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65536 {
        return;
    }
    let Ok(dir) = tempfile::tempdir() else {
        return;
    };
    let boundary = b"PHCBOUNDARY";
    let mut body = Vec::with_capacity(data.len() + 64);
    body.extend_from_slice(b"--PHCBOUNDARY\r\n");
    // Alternate field vs file shapes from the first byte; remaining bytes are opaque payload.
    if data.first().copied().unwrap_or(0) % 2 == 0 {
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"f\"\r\n\r\n");
        body.extend_from_slice(if data.is_empty() { b"" } else { &data[1..] });
    } else {
        body.extend_from_slice(
            b"Content-Disposition: form-data; name=\"u\"; filename=\"x.bin\"\r\n",
        );
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(if data.is_empty() { b"" } else { &data[1..] });
    }
    body.extend_from_slice(b"\r\n--PHCBOUNDARY--\r\n");
    let head = RequestHead {
        method: "POST".into(),
        path: "/".into(),
        query: String::new(),
        protocol: "HTTP/1.1".into(),
        headers: vec![
            (
                "content-type".into(),
                format!(
                    "multipart/form-data; boundary={}",
                    std::str::from_utf8(boundary).unwrap()
                ),
            ),
            ("content-length".into(), body.len().to_string()),
        ],
        origin: phc_server::request::RequestOrigin::Http {
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1),
            local: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 2),
        },
        https: false,
    };
    let limits = BodyLimits {
        max_body: 64 * 1024,
        max_upload: 32 * 1024,
        max_files: 4,
        max_vars: 32,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let _ = rt.block_on(async {
        let stream = stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(body))]);
        // Drop ParsedBody so UploadGuard unlinks any staged temps before the tempdir does.
        let _ = parse_body(&head, stream, limits, dir.path()).await;
    });
});
