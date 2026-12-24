//! One authenticated PNX1 exchange per Unix connection.
use crate::{
    App,
    config::AppConfig,
    request::{RequestHead, RequestOrigin},
};
use bytes::Bytes;
use phc_ext::ndx::pnx;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
    time::{Instant, timeout_at},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ingress {
    pub enabled: bool,
    pub socket: Option<PathBuf>,
    pub expected_adapter_uid: Option<u32>,
    #[serde(default)]
    pub services: BTreeMap<String, Binding>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub service: String,
    pub action: String,
    pub consequence: u8,
    pub method: String,
    pub path: String,
    pub handler: String,
}

fn allowed_path(path: &str) -> bool {
    pnx::valid_path(path) && path != "/_phc" && !path.starts_with("/_phc/")
}

impl Ingress {
    fn validate(&self, cfg: &AppConfig) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for (name, binding) in &self.services {
            if !allowed_path(&binding.path)
                || !phc_ext::ndx::peer::Service::valid_operation(
                    &binding.service,
                    &binding.action,
                    binding.consequence,
                    &binding.method,
                )
                || !seen.insert((&binding.service, &binding.action, &binding.path))
                || crate::router::fixed_handler(cfg, &binding.handler).is_none()
            {
                return Err(format!("invalid or duplicate ingress binding: {name}"));
            }
        }
        Ok(())
    }
}

// The URL never enters the filesystem router. Recheck the binding for every
// request and again in supervised children before installing peer authority.
pub(crate) fn handler(cfg: &AppConfig, head: &RequestHead) -> Option<(PathBuf, String)> {
    let RequestOrigin::Ndx { verified } = &head.origin else {
        return None;
    };
    if !verified.valid(&head.method) || !head.query.is_empty() || !allowed_path(&head.path) {
        return None;
    }
    let binding = cfg.ingress()?.services.values().find(|b| {
        b.service == verified.service.name
            && b.action == verified.service.action
            && b.consequence == verified.service.consequence
            && b.method == head.method
            && b.path == head.path
    })?;
    let script = crate::router::fixed_handler(cfg, &binding.handler)?;
    Some((script, format!("/{}", binding.handler)))
}

pub(crate) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
    uid: u32,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.identity) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn bind(cfg: &AppConfig) -> Result<Option<Listener>, String> {
    let Some(ingress) = cfg.ingress() else {
        return Ok(None);
    };
    let path = ingress
        .socket
        .as_ref()
        .ok_or("missing ndx.ingress.socket")?;
    let uid = ingress
        .expected_adapter_uid
        .ok_or("missing ndx.ingress.expected_adapter_uid")?;
    if ingress.services.is_empty() {
        return Err("missing ndx.ingress.services".into());
    }
    ingress.validate(cfg)?;
    let dir = path
        .parent()
        .filter(|_| path.is_absolute() && path.file_name().is_some())
        .ok_or("ndx.ingress.socket must be an absolute path")?;
    let meta = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir()
        || meta.mode() & 0o022 != 0
        || !(meta.uid() == 0 || meta.uid() == rustix::process::geteuid().as_raw())
        || dir.canonicalize().map_err(|e| e.to_string())?.as_os_str() != dir.as_os_str()
        || dir.join(path.file_name().unwrap()).as_os_str() != path.as_os_str()
    {
        return Err("untrusted ndx.ingress.socket directory".into());
    }
    // Never unlink an existing socket or silently take over another listener.
    let socket = UnixListener::bind(path).map_err(|e| format!("cannot bind ingress: {e}"))?;
    let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    Ok(Some(Listener {
        socket,
        path: path.clone(),
        identity: (m.dev(), m.ino()),
        uid,
    }))
}

fn reject(app: &App) {
    app.metrics
        .ingress_rejections
        .fetch_add(1, Ordering::Relaxed);
}

pub(crate) async fn serve(
    app: Arc<App>,
    listener: Listener,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            Some(result) = tasks.join_next(), if !tasks.is_empty() => result?,
            accepted = listener.socket.accept() => {
                let (stream, _) = accepted?;
                if !stream.peer_cred().is_ok_and(|cred| cred.uid() == listener.uid) {
                    reject(&app);
                    continue;
                }
                let Ok(permit) = Arc::clone(&app.connections).try_acquire_owned() else {
                    reject(&app);
                    continue;
                };
                let Some(admission) = app.reserve_ingress() else {
                    reject(&app);
                    continue;
                };
                let app = Arc::clone(&app);
                let start = Instant::now();
                tasks.spawn(async move {
                    let _permit = permit;
                    if exchange(&app, stream, admission, start).await.is_err() {
                        reject(&app);
                    }
                });
            }
        }
    }
    drop(listener);
    while let Some(result) = tasks.join_next().await {
        result?;
    }
    Ok(())
}

async fn exchange(
    app: &Arc<App>,
    mut stream: UnixStream,
    admission: Arc<crate::app::Admission>,
    start: Instant,
) -> io::Result<()> {
    let server = &app.cfg.server;
    let host_deadline = start + Duration::from_secs(server.request_timeout_secs.min(30));
    let mut stop = app.draining.subscribe();
    let incoming = tokio::select! {
        biased;
        _ = stop.wait_for(|v| *v) => return Ok(()),
        request = timeout_at(host_deadline, pnx::read_request(&mut stream, server.max_body_mb as usize * 1024 * 1024)) => request??,
    };
    let deadline =
        host_deadline.min(start + Duration::from_millis(incoming.remaining_ms.min(30_000)));
    if Instant::now() >= deadline
        || incoming.verified.peer.expires_at
            <= SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
    {
        return Err(io::Error::other("expired ingress request"));
    }
    let mut headers: Vec<_> = incoming
        .headers
        .into_iter()
        .flat_map(|(k, values)| values.into_iter().map(move |v| (k.clone(), v)))
        .collect();
    headers.push(("content-length".into(), incoming.body.len().to_string()));
    let head = RequestHead {
        method: incoming.method,
        path: incoming.path,
        query: String::new(),
        protocol: "HTTP/2".into(),
        headers,
        origin: RequestOrigin::Ndx {
            verified: Box::new(incoming.verified),
        },
        https: true,
    };
    let body = futures_util::stream::iter([Ok::<Bytes, io::Error>(incoming.body.into())]);
    let mut extra = [0u8];
    // Poll the stream first, including on the first poll before dispatch.
    // Dropping dispatch runs CancelOnDrop in both worker implementations.
    // Let accepted work finish within the same grace window as supervise().
    let shutdown = async {
        let _ = stop.wait_for(|v| *v).await;
        tokio::time::sleep(Duration::from_secs(server.shutdown_grace_secs)).await;
    };
    let response = tokio::select! {
        biased;
        read = stream.read(&mut extra) => {
            if matches!(read, Ok(1)) { return Err(io::Error::other("trailing PNX1 bytes")); }
            app.metrics.ingress_disconnects.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        _ = shutdown => return Ok(()),
        _ = tokio::time::sleep_until(deadline) => return Err(io::Error::other("ingress timeout")),
        response = app.dispatch_admitted(head, body, Some(admission), Some(deadline.into_std()), false) => response,
    };
    let mut headers = pnx::Headers::new();
    for (name, value) in response.headers {
        let key = name.to_ascii_lowercase();
        if pnx::response_header(&key) {
            headers.entry(key).or_default().push(value);
        }
    }
    let meta = pnx::ResponseMeta {
        status: response.status,
        headers,
    };
    timeout_at(
        deadline,
        pnx::write_response(&mut stream, &meta, &response.body, 1 << 20),
    )
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn rejects_uid_and_capacity_before_read_and_drains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        fs::write(dir.path().join("index.php"), "<?php echo 'ok';").unwrap();
        let file = dir.path().join("phc.toml");
        for wrong in [true, false] {
            let uid = rustix::process::geteuid().as_raw() ^ u32::from(wrong);
            fs::write(
                &file,
                format!(
                    r#"[server]
http_enabled=false
workers=1
max_in_flight=1
[ndx.ingress]
enabled=true
socket="{}"
expected_adapter_uid={uid}
[ndx.ingress.services.read]
service="inventory"
action="read"
method="GET"
path="/inventory"
consequence=1
handler="index.php"
"#,
                    path.display()
                ),
            )
            .unwrap();
            let cfg = AppConfig::load(&file).unwrap();
            let listener = bind(&cfg).unwrap().unwrap();
            assert!(bind(&cfg).is_err());
            let app = App::new(cfg).unwrap();
            let (stop, wait) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(serve(app.clone(), listener, async { wait.await.unwrap() }));
            let held = if wrong { None } else { app.reserve_ingress() };
            let mut client = UnixStream::connect(&path).await.unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), client.read(&mut [0]))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
            drop(held);
            assert_eq!(app.metrics.php_executions.load(Ordering::Relaxed), 0);
            let metrics = app.metrics.render(&app.snapshot());
            assert!(metrics.contains("phc_ndx_ingress_rejections_total 1\n"));
            assert!(metrics.contains("phc_ndx_ingress_disconnects_total 0\n"));
            if !wrong {
                let mut slow = UnixStream::connect(&path).await.unwrap();
                slow.write_all(b"PNX").await.unwrap();
            }
            app.begin_drain();
            stop.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!path.exists());
        }
    }
}
