#![forbid(unsafe_code)]
//! PHC application server: HTTP (and optional FastCGI) front-ends feeding a bounded pool of
//! PHP threads, each request running in its own share-nothing [`phc_vm::RequestIsolate`].

pub mod app;
pub mod config;
pub mod engine;
pub mod fastcgi;
mod generation;
mod guarantee;
pub use guarantee::SupervisionGuarantee;
pub mod http;
#[cfg(feature = "ndx-ingress")]
pub mod ingress;
pub mod metrics;
pub mod pool;
mod rate_limit;
pub mod request;
pub mod router;
pub mod static_files;
#[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
mod supervised;
#[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
pub use supervised::run_supervised_worker;

pub use app::App;
pub use config::AppConfig;

use std::sync::Arc;

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}

/// Binds the configured listeners and serves until SIGINT/SIGTERM, then drains in-flight
/// requests and joins the PHP threads.
pub async fn run(cfg: AppConfig) -> Result<(), String> {
    cfg.validate_listeners()?;
    #[cfg(feature = "ndx-ingress")]
    let ingress = ingress::bind(&cfg)?;
    let app = App::new(cfg)?;
    eprintln!(
        "{}",
        serde_json::json!({"event":"phc.runtime","supervision":app.cfg.guarantee(),"workers":app.pool.size()})
    );
    let listener = if app.cfg.http.enabled {
        let listener = tokio::net::TcpListener::bind(&app.cfg.http.listen)
            .await
            .map_err(|e| format!("cannot listen on {}: {e}", app.cfg.http.listen))?;
        eprintln!(
            "phc: serving {} on http://{} ({} PHP workers)",
            app.cfg.http.document_root.display(),
            listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default(),
            app.pool.size()
        );
        Some(listener)
    } else {
        None
    };
    let stop_rx = app.draining.subscribe();
    let wait = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };
    let mut tasks = tokio::task::JoinSet::new();
    if let Some(addr) = app.cfg.http.fastcgi_listen.clone() {
        let fl = tokio::net::TcpListener::bind(&addr)
            .await
            .map_err(|e| format!("cannot listen on {addr}: {e}"))?;
        eprintln!("phc: FastCGI responder on {addr}");
        tasks.spawn(fastcgi::serve(Arc::clone(&app), fl, wait(stop_rx.clone())));
    }
    #[cfg(feature = "ndx-ingress")]
    if let Some(socket) = ingress {
        tasks.spawn(ingress::serve(
            Arc::clone(&app),
            socket,
            wait(stop_rx.clone()),
        ));
    }
    if let Some(listener) = listener {
        tasks.spawn(http::serve(Arc::clone(&app), listener, wait(stop_rx)));
    }
    #[cfg(all(test, unix))]
    pool::tests::inject_failure(&app, &mut tasks);
    supervise(app, tasks).await
}

type ListenerResult = Result<std::io::Result<()>, tokio::task::JoinError>;

fn listener_result(result: ListenerResult) -> Result<(), String> {
    result
        .map_err(|err| format!("listener join failed: {err}"))?
        .map_err(|err| format!("listener failed: {err}"))
}

async fn supervise(
    app: Arc<App>,
    mut tasks: tokio::task::JoinSet<std::io::Result<()>>,
) -> Result<(), String> {
    let mut outcome = tokio::select! {
        biased;
        Some(result) = tasks.join_next() => listener_result(result).and(Err("listener exited unexpectedly".into())),
        _ = shutdown_signal() => Ok(()),
    };
    let grace = std::time::Duration::from_secs(app.cfg.http.shutdown_grace_secs);
    app.begin_drain();
    eprintln!("phc: shutting down, draining requests");
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            outcome = outcome.and(listener_result(result));
        }
        // A stuck PHP join must not hold Tokio's blocking pool open during runtime teardown.
        let worker_app = Arc::clone(&app);
        let (done, joined) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("phc-join".into())
            .spawn(move || {
                let _ = done.send(worker_app.pool.shutdown());
            })
            .map_err(|err| format!("cannot start PHP join: {err}"))?;
        outcome.and(joined.await.map_err(|_| "PHP pool join task failed")?)
    };
    match tokio::time::timeout(grace, drain).await {
        Ok(result) => result,
        Err(_) => {
            app.stop();
            Err(format!("server drain exceeded {}s", grace.as_secs()))
        }
    }
}
