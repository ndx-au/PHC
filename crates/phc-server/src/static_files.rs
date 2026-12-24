//! Static file responses with validators (ETag / Last-Modified) and conditional GET.

use crate::request::{RequestHead, Response};
use bytes::Bytes;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=UTF-8",
        "css" => "text/css; charset=UTF-8",
        "js" | "mjs" => "text/javascript; charset=UTF-8",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=UTF-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "wasm" => "application/wasm",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "csv" => "text/csv; charset=UTF-8",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

pub async fn serve(
    head: &RequestHead,
    path: &Path,
    fs: &phc_vm::sapi::SandboxPolicy,
    max_bytes: usize,
) -> Response {
    if !matches!(head.method.as_str(), "GET" | "HEAD") {
        return Response::text(405, "Method Not Allowed\n").header("Allow", "GET, HEAD");
    }
    let Ok(file) = fs.fs_open_read(path) else {
        return Response::text(404, "Not Found\n");
    };
    let Ok(meta) = file.metadata() else {
        return Response::text(404, "Not Found\n");
    };
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return Response::text(413, "Static asset exceeds configured limit\n");
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", mtime, meta.len());
    let last_modified = httpdate(mtime as i64);
    let validators = vec![
        ("ETag".to_string(), etag.clone()),
        ("Last-Modified".to_string(), last_modified.clone()),
        ("Content-Type".to_string(), mime_for(path).to_string()),
    ];
    let not_modified = match head.header("if-none-match") {
        Some(inm) => inm.split(',').any(|t| {
            let t = t.trim();
            t == "*" || t.trim_start_matches("W/") == etag
        }),
        None => head
            .header("if-modified-since")
            .is_some_and(|ims| ims.trim() == last_modified),
    };
    if not_modified {
        let mut r = Response {
            status: 304,
            headers: validators,
            body: Bytes::new(),
        };
        r.headers.retain(|(k, _)| k != "Content-Type");
        return r;
    }
    if head.method == "HEAD" {
        let mut r = Response {
            status: 200,
            headers: validators,
            body: Bytes::new(),
        };
        r.headers
            .push(("Content-Length".into(), meta.len().to_string()));
        return r;
    }
    let read = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut data = Vec::new();
        file.take(max_bytes as u64 + 1).read_to_end(&mut data)?;
        if data.len() > max_bytes {
            return Err(std::io::Error::other("static asset exceeds limit"));
        }
        Ok::<_, std::io::Error>(data)
    })
    .await;
    match read {
        Ok(Ok(data)) => Response {
            status: 200,
            headers: validators,
            body: Bytes::from(data),
        },
        _ => Response::text(404, "Not Found\n"),
    }
}

pub fn httpdate(ts: i64) -> String {
    phc_ext::date::format_date(r"D, d M Y H:i:s \G\M\T", ts, 0, phc_ext::date::Zone::UTC)
}
