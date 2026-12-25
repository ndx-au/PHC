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
    serve_with_header_timeout(app, listener, shutdown, Duration::from_secs(30)).await
}

async fn serve_with_header_timeout(
    app: Arc<App>,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    header_timeout: Duration,
) -> std::io::Result<()> {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .keep_alive(true)
        .header_read_timeout(header_timeout)
        .timer(hyper_util::rt::TokioTimer::new());
    builder
        .http2()
        .max_concurrent_streams(128)
        .keep_alive_interval(header_timeout)
        .keep_alive_timeout(header_timeout)
        .timer(hyper_util::rt::TokioTimer::new());
    let mut tasks = tokio::task::JoinSet::new();
    let request_timeout = Duration::from_secs(app.cfg.limits.request_timeout_secs);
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
                let activity = Arc::new(tokio::sync::Notify::new());
                let started = Arc::clone(&activity);
                let svc = service_fn(move |req| {
                    started.notify_one();
                    let app = Arc::clone(&app);
                    async move { Ok::<_, Infallible>(handle(app, req, peer, local).await) }
                });
                let conn = builder.serve_connection(TokioIo::new(stream), svc).into_owned();
                let conn = graceful.watch(conn);
                tasks.spawn(async move {
                    let _permit = connection_permit;
                    // Hyper's header timer starts after protocol detection and does
                    // not cover stalled response writes. Bound both, giving each
                    // dispatch its full body/execution budget plus write headroom.
                    let watchdog = async {
                        let mut wait = header_timeout;
                        while tokio::time::timeout(wait, activity.notified()).await.is_ok() {
                            wait = request_timeout + header_timeout;
                        }
                    };
                    tokio::select! {
                        _ = conn => {}
                        _ = watchdog => {}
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
        Duration::from_secs(app.cfg.http.shutdown_grace_secs),
        graceful.shutdown(),
    )
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "HTTP drain timed out"))?;
    tasks.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::timeout;

    async fn connect(header_timeout: Duration) -> (tempfile::TempDir, Arc<App>, TcpStream) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("public");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("asset.txt"), "ok").unwrap();
        let mut cfg = crate::AppConfig::for_document_root(&root).unwrap();
        cfg.runtime.workers = 1.into();
        cfg.http.max_connections = 1.into();
        cfg.http.max_in_flight = 1.into();
        cfg.limits.request_timeout_secs = 1;
        cfg.php.session.save_path = Some(dir.path().join("sessions"));
        let app = App::new(cfg).unwrap();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_with_header_timeout(
            Arc::clone(&app),
            listener,
            std::future::pending(),
            header_timeout,
        ));
        let stream = TcpStream::connect(addr).await.unwrap();
        (dir, app, stream)
    }

    #[tokio::test]
    async fn active_keep_alive_outlives_request_and_header_budgets() {
        use http_body_util::BodyExt;
        let (_dir, _app, stream) = connect(Duration::from_secs(1)).await;
        let (mut client, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        timeout(Duration::from_secs(6), async {
            for i in 0..12 {
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                let req = hyper::Request::get("/asset.txt")
                    .header("host", "localhost")
                    .body(Full::new(Bytes::new()))
                    .unwrap();
                let resp = client.send_request(req).await.unwrap();
                assert_eq!(resp.status(), 200);
                assert_eq!(resp.collect().await.unwrap().to_bytes(), "ok");
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn incomplete_header_times_out_and_releases_permit() {
        let (_dir, app, mut stream) = connect(Duration::from_millis(250)).await;
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: local")
            .await
            .unwrap();
        timeout(Duration::from_secs(1), async {
            while app.connections.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
            stream.read_to_end(&mut Vec::new()).await.unwrap();
            let _permit = app.connections.acquire().await.unwrap();
        })
        .await
        .unwrap();
    }
}
