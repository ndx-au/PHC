//! HTTP/1.1 + h2c front-end (Hyper) with graceful shutdown.

use crate::app::App;
use crate::request::{RequestHead, Response};
use bytes::Bytes;
use http_body_util::{BodyDataStream, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

pub fn head_from_parts(
    parts: &hyper::http::request::Parts,
    peer: SocketAddr,
    local: SocketAddr,
) -> RequestHead {
    let protocol = match parts.version {
        hyper::Version::HTTP_10 => "HTTP/1.0",
        hyper::Version::HTTP_2 => "HTTP/2.0",
        hyper::Version::HTTP_3 => "HTTP/3.0",
        _ => "HTTP/1.1",
    };
    let mut headers: Vec<(String, String)> = Vec::with_capacity(parts.headers.len() + 1);
    for (k, v) in &parts.headers {
        headers.push((
            k.as_str().to_string(),
            String::from_utf8_lossy(v.as_bytes()).into_owned(),
        ));
    }
    if !headers.iter().any(|(k, _)| k == "host")
        && let Some(auth) = parts.uri.authority()
    {
        headers.push(("host".into(), auth.to_string()));
    }
    RequestHead {
        method: parts.method.as_str().to_string(),
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or("").to_string(),
        protocol: protocol.to_string(),
        headers,
        origin: crate::request::RequestOrigin::Http { peer, local },
        https: false,
    }
}

pub fn to_hyper(resp: Response) -> hyper::Response<Full<Bytes>> {
    let mut builder = hyper::Response::builder().status(resp.status);
    for (k, v) in &resp.headers {
        let (Ok(name), Ok(value)) = (
            hyper::header::HeaderName::from_bytes(k.as_bytes()),
            hyper::header::HeaderValue::from_str(v),
        ) else {
            continue;
        };
        builder = builder.header(name, value);
    }
    builder.body(Full::new(resp.body)).unwrap_or_else(|_| {
        let mut r = hyper::Response::new(Full::new(Bytes::from_static(b"Internal Server Error\n")));
        *r.status_mut() = hyper::StatusCode::INTERNAL_SERVER_ERROR;
        r
    })
}

async fn handle(
    app: Arc<App>,
    req: hyper::Request<Incoming>,
    peer: SocketAddr,
    local: SocketAddr,
) -> hyper::Response<Full<Bytes>> {
    let (parts, body) = req.into_parts();
    let head = head_from_parts(&parts, peer, local);
    to_hyper(app.dispatch(head, BodyDataStream::new(body)).await)
}

pub async fn serve(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .header_read_timeout(Duration::from_secs(30))
        .timer(hyper_util::rt::TokioTimer::new());
    builder.http2().max_concurrent_streams(128);
    let mut tasks = tokio::task::JoinSet::new();
    let lifetime = Duration::from_secs(app.cfg.server.request_timeout_secs + 30);
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let local = listener.local_addr()?;
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, peer) = match accepted {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("phc: accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(connection_permit)=Arc::clone(&app.connections).try_acquire_owned() else {drop(stream); continue;};
                let _ = stream.set_nodelay(true);
                let app = Arc::clone(&app);
                let svc = service_fn(move |req| {
                    let app = Arc::clone(&app);
                    async move { Ok::<_, Infallible>(handle(app, req, peer, local).await) }
                });
                let conn = builder.serve_connection(TokioIo::new(stream), svc).into_owned();
                let conn = graceful.watch(conn);
                tasks.spawn(async move {
                    let _permit=connection_permit;
                    let _ = tokio::time::timeout(lifetime,conn).await;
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
        graceful.shutdown(),
    )
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "HTTP drain timed out"))?;
    tasks.shutdown().await;
    Ok(())
}
