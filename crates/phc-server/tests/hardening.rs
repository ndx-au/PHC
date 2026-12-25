use bytes::Bytes;
use phc_server::request::{RequestHead, Response};
use phc_server::{App, AppConfig};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn head(path: &str) -> RequestHead {
    RequestHead {
        method: "GET".into(),
        path: path.into(),
        query: String::new(),
        protocol: "HTTP/1.1".into(),
        headers: vec![],
        origin: phc_server::request::RequestOrigin::Http {
            peer: "127.0.0.1:5000".parse().unwrap(),
            local: "127.0.0.1:8080".parse().unwrap(),
        },
        https: false,
    }
}
fn app() -> (tempfile::TempDir, Arc<App>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app/public");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.php"), "<?php echo 'ok';").unwrap();
    std::fs::write(root.join("asset.txt"), "asset").unwrap();
    std::fs::write(root.join("upload.php"),"<?php $file=$_FILES['doc']['tmp_name']; file_put_contents(__DIR__.'/../started',$file); usleep(400000); file_put_contents(__DIR__.'/../finished','unexpected');").unwrap();
    let mut cfg = AppConfig::for_document_root(&root).unwrap();
    cfg.runtime.workers = 1.into();
    cfg.runtime.queue = 4.into();
    cfg.http.max_body_mb = 1;
    cfg.http.max_upload_mb = 1;
    cfg.http.max_static_mb = 1;
    cfg.http.buffer_budget_mb = 1;
    cfg.http.max_in_flight = 1.into();
    cfg.limits.request_timeout_secs = 2;
    cfg.http.upload_tmp_dir = Some(dir.path().join("uploads"));
    cfg.php.session.save_path = Some(dir.path().join("sessions"));
    (dir, App::new(cfg).unwrap())
}
async fn get(app: &Arc<App>, path: &str) -> Response {
    app.dispatch(
        head(path),
        futures_util::stream::empty::<Result<Bytes, std::io::Error>>(),
    )
    .await
}
async fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "bounded wait exceeded");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
fn upload() -> (RequestHead, Bytes) {
    let body=Bytes::from_static(b"--B\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"doc.txt\"\r\nContent-Type: text/plain\r\n\r\ncontent\r\n--B--\r\n");
    let mut request = head("/upload.php");
    request.method = "POST".into();
    request.headers = vec![
        (
            "content-type".into(),
            "multipart/form-data; boundary=B".into(),
        ),
        ("content-length".into(), body.len().to_string()),
    ];
    (request, body)
}

#[tokio::test]
async fn response_ownership_bounds_ingress_before_body_polling() {
    let (_dir, app) = app();
    let first = get(&app, "/asset.txt").await;
    assert_eq!(first.status, 200);
    let body = futures_util::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            panic!("overload must reject before parsing body")
        },
    );
    assert_eq!(app.dispatch(head("/index.php"), body).await.status, 503);
    assert_eq!(get(&app, "/_phc/health").await.status, 200);
    drop(first);
    assert_eq!(get(&app, "/index.php").await.body.as_ref(), b"ok");
}

#[tokio::test]
async fn cancelled_running_request_keeps_uploads_until_worker_stops() {
    let (dir, app) = app();
    let app2 = Arc::clone(&app);
    let (head, body) = upload();
    let task = tokio::spawn(async move {
        app2.dispatch(
            head,
            futures_util::stream::iter(vec![Ok::<_, std::io::Error>(body)]),
        )
        .await
    });
    let started = dir.path().join("app/started");
    wait_until(|| started.exists()).await;
    let upload = std::path::PathBuf::from(std::fs::read_to_string(&started).unwrap());
    assert!(upload.is_file());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(
        upload.is_file(),
        "dispatch cancellation must not own worker files"
    );
    assert_eq!(
        get(&app, "/index.php").await.status,
        503,
        "cancelled native work retains its admission"
    );
    wait_until(|| app.pool.busy() == 0).await;
    assert!(!upload.exists());
    assert!(!dir.path().join("app/finished").exists());
    assert_eq!(get(&app, "/index.php").await.status, 200);
}

#[tokio::test]
async fn cancelled_queued_request_cleans_up_without_executing_php() {
    let (dir, app) = app();
    let busy = Arc::clone(&app);
    let (release, gate) = std::sync::mpsc::channel();
    let blocker = tokio::spawn(async move {
        busy.pool
            .run(move || gate.recv_timeout(Duration::from_secs(2)).unwrap())
            .await
    });
    wait_until(|| app.pool.busy() == 1).await;
    let app2 = Arc::clone(&app);
    let (head, body) = upload();
    let queued = tokio::spawn(async move {
        app2.dispatch(
            head,
            futures_util::stream::iter(vec![Ok::<_, std::io::Error>(body)]),
        )
        .await
    });
    wait_until(|| app.pool.queued() > 0).await;
    let files: Vec<_> = std::fs::read_dir(app.cfg.upload_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(files.len(), 1);
    queued.abort();
    let _ = queued.await;
    assert!(files[0].is_file());
    release.send(()).unwrap();
    blocker.await.unwrap().unwrap();
    wait_until(|| app.pool.busy() == 0 && app.pool.queued() == 0).await;
    assert!(!files[0].exists());
    assert!(!dir.path().join("app/started").exists());
}

#[tokio::test]
async fn large_static_file_is_rejected_before_buffering() {
    let (dir, app) = app();
    let path = dir.path().join("app/public/large.txt");
    std::fs::File::create(path)
        .unwrap()
        .set_len(2 * 1024 * 1024)
        .unwrap();
    assert_eq!(get(&app, "/large.txt").await.status, 413);
    assert_eq!(get(&app, "/index.php").await.status, 200);
}

#[tokio::test]
async fn rate_limit_respects_proxy_trust_and_rejects_before_body_polling() {
    let (dir, old) = app();
    let mut cfg = (*old.cfg).clone();
    drop(old);
    cfg.http.upload_tmp_dir = Some(dir.path().join("uploads"));
    cfg.http.requests_per_second = 1;
    cfg.http.request_burst = 1;
    cfg.http.trusted_proxies.clear();
    let app = App::new(cfg.clone()).unwrap();
    assert_eq!(get(&app, "/asset.txt").await.status, 200);
    let mut request = head("/index.php");
    request
        .headers
        .push(("x-forwarded-for".into(), "192.0.2.2".into()));
    let body = futures_util::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            panic!("rate rejection must precede body consumption")
        },
    );
    let resp = app.dispatch(request.clone(), body).await;
    assert_eq!(resp.status, 429);
    assert!(
        resp.headers
            .iter()
            .any(|(k, v)| k == "Retry-After" && v == "1")
    );
    assert_eq!(get(&app, "/_phc/health").await.status, 200);
    cfg.http.trusted_proxies = vec!["127.0.0.1".into()];
    let trusted = App::new(cfg).unwrap();
    assert_eq!(get(&trusted, "/asset.txt").await.status, 200);
    assert_eq!(
        trusted
            .dispatch(
                request,
                futures_util::stream::empty::<Result<Bytes, std::io::Error>>()
            )
            .await
            .status,
        200
    );
}

#[test]
fn removed_mode_and_unauthorized_preloads_fail_closed() {
    let err = toml::from_str::<AppConfig>("[http]\nmode='worker'").unwrap_err();
    assert!(err.to_string().contains("unknown field"));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app/public");
    std::fs::create_dir_all(&root).unwrap();
    let outside = dir.path().join("outside.php");
    std::fs::write(&outside, "<?php echo 1;").unwrap();
    let mut cfg = AppConfig::for_document_root(&root).unwrap();
    cfg.code.preload.push(outside);
    assert!(phc_server::engine::Engine::new(Arc::new(cfg)).is_err());
}

#[cfg(feature = "ndx")]
mod ndx {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{UnixListener, UnixStream},
    };

    fn setup(
        script: &str,
        memory: usize,
        max: usize,
    ) -> (tempfile::TempDir, Arc<App>, UnixListener) {
        setup_workers(script, memory, max, 1)
    }

    fn setup_workers(
        script: &str,
        memory: usize,
        max: usize,
        workers: usize,
    ) -> (tempfile::TempDir, Arc<App>, UnixListener) {
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = dir.path().join("public");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("index.php"), script).unwrap();
        let socket = dir.path().join("broker");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut cfg = AppConfig::for_document_root(&root).unwrap();
        cfg.runtime.workers = workers.into();
        cfg.limits.request_timeout_secs = 2;
        cfg.limits.request_memory_mb = memory;
        cfg.ndx = toml::from_str::<AppConfig>(&format!(
            r#"
[ndx]
enabled=true
socket="{}"
expected_broker_uid={}
timeout_ms={timeout}
max_calls_per_request=1
max_response_bytes={max}
[ndx.operations.lookup]
target_device_id="ndi:{}a"
service="inventory"
action="read"
consequence=1
method="GET"
path="/v1/{{id}}"
[ndx.operations.change]
target_device_id="ndi:{2}a"
service="inventory"
action="update"
consequence=2
method="POST"
path="/v1/{{id}}"
max_request_bytes=16
"#,
            socket.display(),
            dir.path().metadata().unwrap().uid(),
            "b".repeat(51),
            timeout = if script.contains("phc_ndx_invoke") {
                500
            } else {
                10000
            }
        ))
        .unwrap()
        .ndx;
        (dir, App::new(cfg).unwrap(), listener)
    }
    async fn request(s: &mut BufReader<UnixStream>) -> Vec<u8> {
        read_request(s, None).await
    }
    async fn read_request(s: &mut BufReader<UnixStream>, nonce: Option<&str>) -> Vec<u8> {
        let mut length = 0;
        let mut received = None;
        loop {
            let mut line = String::new();
            assert_ne!(s.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.strip_prefix("ndx-request-id: ") {
                assert!(received.replace(value.trim().to_owned()).is_none());
            }
            if let Some(n) = line.strip_prefix("content-length: ") {
                length = n.trim().parse().unwrap();
            }
        }
        if nonce.is_some() {
            assert_eq!(received.as_deref(), nonce);
        }
        let mut bytes = vec![0; length];
        s.read_exact(&mut bytes).await.unwrap();
        bytes
    }
    async fn mock(l: UnixListener, body: String) {
        let mut s = BufReader::new(l.accept().await.unwrap().0);
        request(&mut s).await;
        let id = include_str!("../../phc-ext/src/ndx/fixtures/identity.json");
        s.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nNdx-Request-Id: abc\r\nContent-Length: {}\r\n\r\n{id}",
                id.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let call: serde_json::Value = serde_json::from_slice(&request(&mut s).await).unwrap();
        assert_eq!(call["path"], "/v1/ABC-123");
        let data =
            serde_json::json!({"status":200,"headers":{"ETag":["a"],"Cookie":["b"]},"body":body})
                .to_string();
        let _ = s
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                )
                .as_bytes(),
            )
            .await;
    }

    #[tokio::test]
    async fn fiber_named_strict_and_call_limit() {
        let (_d, app, l) = setup(
            r#"<?php
class Trick { function __toString(){echo 'coerced'; return 'lookup';} }
foreach ([[new Trick(),[]],['lookup',['id'=>new Trick()]],['lookup',[0=>'1']],['lookup',['1'=>'v']],['lookup',['id'=>1]],['lookup',['id'=>'../a']],['missing',[]]] as $a){
 try{phc_ndx_call($a[0],$a[1]);}catch(PhcNdxException $e){echo $e->getCategory(),(int)$e->isAmbiguous();}
}
$f=new Fiber(function(){echo json_encode(phc_ndx_call(params:['id'=>'ABC-123'],operation:'lookup'));});
$f->start();
try {phc_ndx_call('lookup',['id'=>'ABC-123']);}catch(PhcNdxException $e){echo $e->getCategory();}
"#,
            128,
            32,
        );
        let m = tokio::spawn(mock(l, "aGk=".into()));
        let r = get(&app, "/index.php").await;
        assert_eq!(
            String::from_utf8_lossy(r.body.as_ref()),
            format!(
                "{}{}",
                "policy0".repeat(7),
                r#"{"status":200,"headers":{"etag":"a"},"body":"hi"}policy"#
            )
        );
        m.await.unwrap();
    }

    const SCRIPT: &str = r#"<?php set_time_limit(3600); try { phc_ndx_call('lookup',['id'=>'ABC-123']);echo 'unexpected'; } catch(PhcNdxException $e){echo $e->getCategory();}"#;
    #[tokio::test]
    async fn memory_signal_vs_response_limit() {
        for (mem, max, expected) in [(128, 1, 200), (1, 1048576, 500)] {
            let (_d, app, l) = setup(SCRIPT, mem, max);
            let m = tokio::spawn(mock(
                l,
                if mem == 1 {
                    "AAAA".repeat(16000)
                } else {
                    "aGk=".into()
                },
            ));
            let r = get(&app, "/index.php").await;
            assert_eq!(r.status, expected, "{:?}", r.body);
            assert_eq!(
                r.body.as_ref(),
                if mem == 1 { "" } else { "response_limit" }.as_bytes()
            );
            m.await.unwrap();
        }
    }
    #[tokio::test]
    async fn host_deadline_and_dropped_dispatch_close_broker() {
        for drop_request in [true, false] {
            let (_d, app, l) = setup(SCRIPT, 128, 32);
            let task = tokio::spawn(async move { get(&app, "/index.php").await });
            let mut s = BufReader::new(
                tokio::time::timeout(Duration::from_secs(3), l.accept())
                    .await
                    .unwrap()
                    .unwrap()
                    .0,
            );
            request(&mut s).await;
            if drop_request {
                task.abort()
            } else {
                let r = tokio::time::timeout(Duration::from_secs(4), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(r.status, 504);
            }
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(750), s.read(&mut [0]))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        }
    }

    #[tokio::test]
    async fn invalid_writes_never_connect() {
        let (_d, app, l) = setup(
            r#"<?php
class Trick { function __toString(){echo 'coerced';return '123';} }
foreach ([['lookup','x','{}','1'],[1,'x','{}','1'],['untrusted','x','{}','1'],
 ['change',1,'{}','1'],['change','x',new Trick(),'1'],['change','x','{}',2],
 ['change','x','{}','a/b'],['change','','{}','1'],['change','bad/','{}','1'],
 ['change',str_repeat('x',129),'{}','1'],['change','x','','1'],['change','x','{','1'],
 ['change','x','"'.chr(255).'"','1'],['change','x','[123456789012345]','1'],
 ['change','x','{}{}','1']] as $a) {
 try {phc_ndx_invoke($a[0],$a[1],$a[2],['id'=>$a[3]]);}
 catch(PhcNdxException $e){echo $e->getCategory(),(int)$e->isAmbiguous();}
}
try {phc_ndx_call('change',['id'=>'1']);} catch(PhcNdxException $e){echo $e->getCategory(),(int)$e->isAmbiguous();}
"#,
            128,
            32,
        );
        let r = get(&app, "/index.php").await;
        assert_eq!(String::from_utf8_lossy(&r.body), "policy0".repeat(16));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), l.accept())
                .await
                .is_err()
        );
        let metrics = get(&app, "/_phc/metrics").await;
        assert!(!String::from_utf8_lossy(&metrics.body).contains("untrusted"));
    }

    const WRITE: &str = r#"<?php
try { $r=phc_ndx_invoke(params:['id'=>'dynamic'],jsonBody:'{}',operationId:'secret:1_A.-',operation:'change');echo $r['body']; }
catch (PhcNdxException $e) {echo json_encode([$e->getCategory(),$e->isAmbiguous(),$e->isRetryable()]);}"#;

    #[tokio::test]
    async fn write_memory_limit_is_uncatchable() {
        let script = WRITE
            .replace("dynamic", "ABC-123")
            .replace("PhcNdxException", "Throwable");
        let (_d, app, l) = setup(&script, 1, 1048576);
        let m = tokio::spawn(mock(l, "AAAA".repeat(16000)));
        let r = get(&app, "/index.php").await;
        assert_eq!(r.status, 500);
        assert!(r.body.is_empty());
        m.await.unwrap();
    }

    #[tokio::test]
    async fn revoked_target_denied_on_every_concurrent_call() {
        let script = r#"<?php
try { echo phc_ndx_call('lookup',['id'=>'ABC-123'])['body']; }
catch(PhcNdxException $e) { echo $e->getCategory(), $e->getWireCode(); }"#;
        let (_dir, app, listener) = setup_workers(script, 128, 32, 4);
        // Same target and operation throughout. Revoke before starting the next batch.
        for (allowed, count) in [(true, 1), (false, 4)] {
            let broker = async {
                for i in 0..count {
                    let mut s = BufReader::new(listener.accept().await.unwrap().0);
                    assert!(request(&mut s).await.is_empty());
                    let id = include_str!("../../phc-ext/src/ndx/fixtures/identity.json");
                    let nonce = format!("n{count}{i}");
                    s.write_all(format!("HTTP/1.1 200 OK\r\nNdx-Request-Id: {nonce}\r\nContent-Length: {}\r\n\r\n{id}", id.len()).as_bytes()).await.unwrap();
                    let call: serde_json::Value =
                        serde_json::from_slice(&read_request(&mut s, Some(&nonce)).await).unwrap();
                    assert_eq!(call["target_device_id"], format!("ndi:{}a", "b".repeat(51)));
                    assert_eq!(call["path"], "/v1/ABC-123");
                    let (status, body) = if allowed {
                        (200, r#"{"status":200,"headers":{},"body":"aGk="}"#)
                    } else {
                        (403, "REVOKED")
                    };
                    s.write_all(
                        format!(
                            "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                }
            };
            let calls = futures_util::future::join_all((0..count).map(|_| get(&app, "/index.php")));
            let (responses, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(calls, broker)
            })
            .await
            .unwrap();
            for r in responses {
                assert_eq!(
                    String::from_utf8_lossy(&r.body),
                    if allowed { "hi" } else { "auth_deniedREVOKED" }
                );
            }
        }
    }

    #[tokio::test]
    async fn write_delivery_and_metrics() {
        for (fault, category, ambiguous) in [
            ("ok", "", false),
            ("drop", "transport", true),
            ("stall", "timeout", true),
            ("DENIED", "auth_denied", true),
            ("overflow", "response_limit", true),
            ("LIMIT", "rate_limited", false),
            ("REPLAY", "replay", false),
        ] {
            let (_d, app, l) = setup(WRITE, 128, 2);
            let mut attempts = 0;
            let broker = async {
                let mut s = BufReader::new(l.accept().await.unwrap().0);
                attempts += 1;
                assert!(request(&mut s).await.is_empty());
                let id = include_str!("../../phc-ext/src/ndx/fixtures/identity.json");
                s.write_all(format!("HTTP/1.1 200 OK\r\nNdx-Request-Id: nonce\r\nContent-Length: {}\r\n\r\n{id}",id.len()).as_bytes()).await.unwrap();
                let c: serde_json::Value = serde_json::from_slice(&request(&mut s).await).unwrap();
                assert_eq!(c["operation_id"], "secret:1_A.-");
                assert_eq!(c["body"], "e30=");
                assert_eq!(c["content_type"], "application/json");
                assert_eq!(c["path"], "/v1/dynamic");
                let (status, data) = match fault {
                    "drop" => return,
                    "stall" => {
                        assert_eq!(s.read(&mut [0]).await.unwrap(), 0);
                        return;
                    }
                    "ok" => (200, r#"{"status":200,"headers":{},"body":"aGk="}"#),
                    "overflow" => (200, r#"{"status":200,"headers":{},"body":"YWJj"}"#),
                    "LIMIT" => (429, fault),
                    _ => (403, fault),
                };
                s.write_all(
                    format!(
                        "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\n\r\n{data}",
                        data.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            };
            let (r, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(get(&app, "/index.php"), broker)
            })
            .await
            .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&r.body),
                if category.is_empty() {
                    "hi".to_string()
                } else {
                    format!(r#"["{category}",{ambiguous},false]"#)
                },
                "{fault}"
            );
            // A retry would already be queued even if its identity GET timed out.
            if let Ok(accepted) = tokio::time::timeout(Duration::from_millis(20), l.accept()).await
            {
                drop(accepted.unwrap());
                attempts += 1;
            }
            assert_eq!(attempts, 1, "{fault}");
            let response = get(&app, "/_phc/metrics").await;
            let metrics = String::from_utf8_lossy(&response.body);
            if category.is_empty() {
                for line in metrics.lines().filter(|line| {
                    line.starts_with("phc_ndx_stage_seconds_sum")
                        || line.starts_with("phc_ndx_stage_seconds_count")
                }) {
                    println!("{line}");
                }
                for stage in ["connect", "identity", "call", "decode"] {
                    assert!(
                        metrics.contains(&format!(
                            r#"phc_ndx_stage_seconds_count{{stage="{stage}"}} 1"#
                        )),
                        "{metrics}"
                    );
                }
            }
            let labels = r#"operation="change",direction="outbound",class="C2""#;
            for (metric, value) in [
                ("calls_total", 1),
                ("call_duration_seconds_count", 1),
                ("ambiguous_writes_total", u8::from(ambiguous)),
            ] {
                assert!(
                    metrics.contains(&format!("phc_ndx_{metric}{{{labels}}} {value}\n")),
                    "{metrics}"
                );
            }
            if !category.is_empty() {
                assert!(metrics.contains(&format!(
                    "phc_ndx_call_failures_total{{{labels},category=\"{category}\"}} 1\n"
                )));
            }
            for secret in ["secret", "dynamic", "ndi:", "/v1/"] {
                assert!(!metrics.contains(secret));
            }
        }
    }
}

#[cfg(feature = "ndx-ingress")]
#[tokio::test]
async fn ingress_never_inherits_ip_privileges_or_resets_on_rotation() {
    use phc_ext::ndx::peer::{Peer, Service, VerifiedNdxPeer};
    use phc_server::request::RequestOrigin;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig::for_document_root(dir.path()).unwrap();
    cfg.runtime.workers = 1.into();
    cfg.http.requests_per_second = 1;
    cfg.http.request_burst = 1;
    let app = App::new(cfg).unwrap();
    let mut h = head("/_phc/metrics");
    h.headers = vec![
        ("x-forwarded-for".into(), "127.0.0.1".into()),
        ("x-forwarded-proto".into(), "http".into()),
    ];
    let dispatch = |h| {
        app.dispatch(
            h,
            futures_util::stream::empty::<Result<Bytes, std::io::Error>>(),
        )
    };
    for n in [1, 2] {
        let verified = VerifiedNdxPeer {
            peer: Peer {
                device_id: "ndi:aeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaq".into(),
                network_hex: "03".repeat(32),
                generation: n.to_string(),
                expires_at: 2_000_000_000,
                grant_hex: format!("{n:064x}"),
                capability_hex: format!("{n:064x}"),
                incarnation_hex: format!("{n:064x}"),
            },
            service: Service {
                name: "jobs".into(),
                action: "invoke".into(),
                consequence: 2,
                port: 443,
                protocol: 6,
            },
            operation_id: Some(n.to_string()),
        };
        assert_eq!(verified.principal(), Some(([3; 32], [1; 32])));
        h.method = "POST".into();
        h.origin = RequestOrigin::Ndx {
            verified: Box::new(verified),
        };
        h = serde_json::from_slice(&serde_json::to_vec(&h).unwrap()).unwrap();
        assert_eq!(
            phc_server::engine::effective_client(&app.cfg, &h),
            (None, true)
        );
        if n == 1 {
            assert_eq!(dispatch(h.clone()).await.status, 404);
            h.path = "/jobs".into();
        }
        assert_eq!(
            dispatch(h.clone()).await.status,
            if n == 1 { 404 } else { 429 }
        );
    }
}

#[tokio::test]
async fn body_leases_cover_declared_and_streamed_input() {
    let (_dir, old) = app();
    let mut cfg = (*old.cfg).clone();
    cfg.http.max_in_flight = 4.into();
    drop(old);
    let app = App::new(cfg).unwrap();
    let post = |len: &str| {
        let mut h = head("/index.php");
        h.method = "POST".into();
        h.headers.push(("content-length".into(), len.into()));
        h
    };
    let stream =
        |bytes| futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![0; bytes]))]);
    assert_eq!(app.dispatch(post("1048577"), stream(0)).await.status, 413);
    let first = app.dispatch(post("1048576"), stream(1 << 20)).await;
    assert_eq!(first.status, 200);
    assert_eq!(get(&app, "/index.php").await.status, 200);
    assert_eq!(app.dispatch(post("1"), stream(1)).await.status, 503);
    assert_eq!(
        app.dispatch(head("/index.php"), stream(1)).await.status,
        503
    );
    drop(first);
    assert_eq!(
        app.dispatch(head("/index.php"), stream(1)).await.status,
        200
    );
}
