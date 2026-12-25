use phc_server::config::Validation;
use phc_server::{App, AppConfig};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::Arc;

struct Server {
    app: Arc<App>,
    addr: SocketAddr,
    fcgi: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    rt: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        self.rt
            .block_on(async { tokio::time::sleep(std::time::Duration::from_millis(20)).await });
    }
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn start(preload: bool, tweak: impl FnOnce(&mut AppConfig)) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let app_root = dir.path().join("app");
    let public = app_root.join("public");
    write(
        &public,
        "index.php",
        "<?php echo 'home ', $_SERVER['REQUEST_METHOD'], ' ', $_GET['q'] ?? '-';",
    );
    write(
        &public,
        "info.php",
        r#"<?php
header('Content-Type: application/json');
echo json_encode([
  'script' => $_SERVER['SCRIPT_NAME'], 'path_info' => $_SERVER['PATH_INFO'] ?? null,
  'self' => $_SERVER['PHP_SELF'], 'uri' => $_SERVER['REQUEST_URI'], 'remote' => $_SERVER['REMOTE_ADDR'],
  'https' => $_SERVER['HTTPS'] ?? null, 'proxy' => $_SERVER['HTTP_PROXY'] ?? null,
  'post' => $_POST, 'cookie' => $_COOKIE, 'input' => file_get_contents('php://input'),
  'sapi' => PHP_SAPI, 'env' => getenv('APP_SECRET'), 'home' => getenv('HOME'),
]);"#,
    );
    write(
        &public,
        "upload.php",
        r#"<?php
$f = $_FILES['doc'];
$dest = __DIR__ . '/../storage/' . basename($f['name']);
$moved = move_uploaded_file($f['tmp_name'], $dest);
echo json_encode(['name' => $f['name'], 'size' => $f['size'], 'error' => $f['error'], 'moved' => $moved,
  'content' => file_get_contents($dest), 'other_left' => $_FILES['other']['tmp_name']]);"#,
    );
    write(
        &public,
        "counter.php",
        r#"<?php
session_start();
$_SESSION['n'] = ($_SESSION['n'] ?? 0) + 1;
if (!isset($_SESSION['csrf'])) { $_SESSION['csrf'] = bin2hex(random_bytes(16)); }
if ($_SERVER['REQUEST_METHOD'] === 'POST' && !hash_equals($_SESSION['csrf'], $_POST['csrf'] ?? '')) {
  http_response_code(419); echo 'csrf'; exit;
}
echo $_SESSION['n'], ':', $_SESSION['csrf'];"#,
    );
    write(
        &public,
        "fatal.php",
        "<?php echo 'partial'; undefined_function_xyz();",
    );
    write(&public, "loop.php", "<?php while (true) { $x = 1; }");
    write(
        &public,
        "exit.php",
        "<?php ob_start(); ?>Hello <?php echo 'world'; exit; ?> never",
    );
    write(
        &public,
        "warm.php",
        "<?php echo class_exists('App\\\\Greeter', false) ? (new App\\Greeter)->hi() : 'cold';",
    );
    write(
        &public,
        "warm-state.php",
        "<?php App\\Greeter::$counter++; $request_counter=($request_counter ?? 0)+1; header('X-State: fresh'); echo App\\Greeter::$counter, ':', $request_counter;",
    );
    write(&public, "style.css", "body{}");
    write(&public, ".env", "APP_SECRET=leak");
    write(&public, "secrets.inc", "<?php $pw='x';");
    write(
        &app_root,
        "src/Greeter.php",
        "<?php namespace App; function hello() {return 'warm';} class Greeter {public static int $counter=0; public function hi() { return hello(); } }",
    );
    std::fs::create_dir_all(app_root.join("storage")).unwrap();

    let mut cfg = AppConfig::for_document_root(&public).unwrap();
    cfg.http.listen = "127.0.0.1:0".into();
    cfg.runtime.workers = 2.into();

    cfg.limits.request_timeout_secs = 2;
    cfg.http.upload_tmp_dir = Some(dir.path().join("uploads"));
    cfg.php.session.save_path = Some(dir.path().join("sessions"));
    cfg.sandbox.env.insert("APP_SECRET".into(), "s3cret".into());
    if preload {
        cfg.code.preload = vec![app_root.join("src/Greeter.php")];
    }
    cfg.http
        .headers
        .insert("X-Content-Type-Options".into(), "nosniff".into());
    tweak(&mut cfg);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (app, addr, fcgi) = rt.block_on(async {
        let app = App::new(cfg).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (addr, fcgi) = (l.local_addr().unwrap(), fl.local_addr().unwrap());
        let (tx2, rx2) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(phc_server::http::serve(Arc::clone(&app), l, async move {
            let _ = stop_rx.await;
            let _ = tx2.send(());
        }));
        tokio::spawn(phc_server::fastcgi::serve(app.clone(), fl, async move {
            let _ = rx2.await;
        }));
        (app, addr, fcgi)
    });
    Server {
        app,
        addr,
        fcgi,
        stop: Some(stop_tx),
        rt,
        _dir: dir,
    }
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

fn parse_http(raw: &[u8]) -> Resp {
    let text = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Resp {
        status,
        headers,
        body: body.to_string(),
    }
}

fn req(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Resp {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut out = format!(
        "{method} {path} HTTP/1.1\r\nHost: test.local\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    s.write_all(out.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    parse_http(&raw)
}

fn get(addr: SocketAddr, path: &str) -> Resp {
    req(addr, "GET", path, &[], b"")
}

#[test]
fn routing_superglobals_and_security_defaults() {
    let srv = start(false, |_| {});
    let r = get(srv.addr, "/?q=hi%20there");
    assert_eq!((r.status, r.body.as_str()), (200, "home GET hi there"));
    assert_eq!(r.header("content-type"), Some("text/html; charset=UTF-8"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(r.header("x-request-id").is_some_and(|v| v.len() == 16));

    let r = req(
        srv.addr,
        "POST",
        "/info.php/a/b?x=1",
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Cookie", "k=v%21"),
            ("Proxy", "http://evil:1"),
            ("X-Forwarded-For", "9.9.9.9"),
        ],
        b"name=Ada&tags[]=x",
    );
    let j = r.json();
    assert_eq!(j["script"], "/info.php");
    assert_eq!(j["path_info"], "/a/b");
    assert_eq!(j["self"], "/info.php/a/b");
    assert_eq!(j["uri"], "/info.php/a/b?x=1");
    assert_eq!(j["post"]["name"], "Ada");
    assert_eq!(j["post"]["tags"][0], "x");
    assert_eq!(j["cookie"]["k"], "v!");
    assert_eq!(j["input"], "name=Ada&tags[]=x");
    assert_eq!(
        j["proxy"],
        serde_json::Value::Null,
        "httpoxy: Proxy header must not become HTTP_PROXY"
    );
    assert_eq!(
        j["remote"], "9.9.9.9",
        "loopback is a trusted proxy by default"
    );
    assert_eq!(j["sapi"], "phc");
    assert_eq!(j["env"], "s3cret");
    assert_eq!(
        j["home"], false,
        "host environment is not exposed by default"
    );

    for (path, want) in [
        ("/.env", 404),
        ("/secrets.inc", 404),
        ("/../app/src/Greeter.php", 403),
        ("/nope", 404),
        ("/info.php%00.css", 400),
    ] {
        assert_eq!(get(srv.addr, path).status, want, "{path}");
    }

    let r = get(srv.addr, "/style.css");
    assert_eq!((r.status, r.body.as_str()), (200, "body{}"));
    let etag = r.header("etag").unwrap().to_string();
    let r = req(
        srv.addr,
        "GET",
        "/style.css",
        &[("If-None-Match", &etag)],
        b"",
    );
    assert_eq!((r.status, r.body.as_str()), (304, ""));
    let r = req(srv.addr, "HEAD", "/", &[], b"");
    assert_eq!((r.status, r.body.as_str()), (200, ""));

    assert_eq!(get(srv.addr, "/_phc/health").json()["status"], "ok");
    let m = get(srv.addr, "/_phc/metrics");
    assert_eq!(m.status, 200);
    assert!(m.body.contains("phc_php_executions_total"), "{}", m.body);
    assert!(m.body.contains(&format!(
        "phc_supervision_info{{backend=\"threads\",platform=\"{}\",enforcement=\"none\"}} 1",
        std::env::consts::OS
    )));
    assert!(m.body.contains("phc_supervision_memory_limit_bytes 0\n"));
    assert!(m.body.contains("phc_runtime_php_stack_bytes 4194304\n"));
}

#[test]
fn failures_are_contained_per_request() {
    let srv = start(false, |_| {});
    let r = get(srv.addr, "/fatal.php");
    assert_eq!(r.status, 500);
    assert_eq!(r.body, "partial", "display_errors is off by default");
    let r = get(srv.addr, "/loop.php");
    assert_eq!(
        r.status, 504,
        "infinite loop is cut off by the request deadline"
    );
    let r = get(srv.addr, "/exit.php");
    assert_eq!(
        (r.status, r.body.as_str()),
        (200, "Hello world"),
        "exit flushes open output buffers"
    );
    assert_eq!(
        get(srv.addr, "/").status,
        200,
        "server keeps serving after failures"
    );
}

#[test]
fn uploads_are_moved_or_cleaned_up() {
    let srv = start(false, |_| {});
    let body = b"--B\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"../../evil.txt\"\r\nContent-Type: text/plain\r\n\r\nhello upload\r\n--B\r\nContent-Disposition: form-data; name=\"other\"; filename=\"b.bin\"\r\n\r\nzzz\r\n--B--\r\n";
    let r = req(
        srv.addr,
        "POST",
        "/upload.php",
        &[("Content-Type", "multipart/form-data; boundary=B")],
        body,
    );
    let j = r.json();
    assert_eq!(j["name"], "evil.txt", "client path components are stripped");
    assert_eq!(j["size"], 12);
    assert_eq!(j["moved"], true);
    assert_eq!(j["content"], "hello upload");
    let left = j["other_left"].as_str().unwrap().to_string();
    assert!(
        !Path::new(&left).exists(),
        "files PHP did not move are deleted after the request"
    );
    let uploads = srv._dir.path().join("uploads");
    for private_dir in std::fs::read_dir(&uploads).unwrap() {
        let private_dir = private_dir.unwrap();
        assert!(private_dir.file_type().unwrap().is_dir());
        assert_eq!(std::fs::read_dir(private_dir.path()).unwrap().count(), 0);
    }

    let big = vec![b'x'; 40 * 1024 * 1024];
    let mut s = TcpStream::connect(srv.addr).unwrap();
    s.write_all(format!("POST /upload.php HTTP/1.1\r\nHost: t\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: {}\r\n\r\n", big.len()).as_bytes()).unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    assert_eq!(parse_http(&raw).status, 413);
    for private_dir in std::fs::read_dir(&uploads).unwrap() {
        let private_dir = private_dir.unwrap();
        assert!(private_dir.file_type().unwrap().is_dir());
        assert_eq!(std::fs::read_dir(private_dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn concurrent_first_uploads_persist_and_release_staging_in_both_modes() {
    for mode in [false, true] {
        let srv = start(mode, |cfg| {
            // Reserve small bodies so all four clients fit the bounded ingress
            // budget; overload rejection has separate hardening coverage.
            cfg.http.max_body_mb = 1;
            cfg.http.max_upload_mb = 1;
            cfg.http.max_static_mb = 1;
        });
        let public = srv._dir.path().join("app/public");
        write(
            &public,
            "media.php",
            r#"<?php
$dir = __DIR__ . '/../storage/media/new';
if (!is_dir($dir) && !mkdir($dir, 0700, true) && !is_dir($dir)) {
    http_response_code(500); echo 'directory creation failed'; exit;
}
$f = $_FILES['doc'];
$dest = $dir . '/' . basename($f['name']);
$moved = move_uploaded_file($f['tmp_name'], $dest);
if (!$moved) { http_response_code(500); }
header('Content-Type: application/json');
echo json_encode(['moved' => $moved, 'error' => $f['error'],
    'content' => $moved ? file_get_contents($dest) : null,
    'temp' => $f['tmp_name'], 'unmoved' => $_FILES['other']['tmp_name']]);"#,
        );

        // The first batch races creation of a shared destination. The second
        // verifies new request isolates can reuse it without retaining state.
        let mut staging_paths = std::collections::HashSet::new();
        for batch in 0..2 {
            let barrier = Arc::new(std::sync::Barrier::new(4));
            let clients: Vec<_> = (0..4)
                .map(|client| {
                    let barrier = Arc::clone(&barrier);
                    let addr = srv.addr;
                    std::thread::spawn(move || {
                        let name = format!("{batch}-{client}.txt");
                        let payload = format!("content-{batch}-{client}");
                        let body = format!(
                            "--B\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\n{payload}\r\n--B\r\nContent-Disposition: form-data; name=\"other\"; filename=\"discard.txt\"\r\n\r\ndiscard\r\n--B--\r\n"
                        );
                        barrier.wait();
                        let response = req(
                            addr,
                            "POST",
                            "/media.php",
                            &[("Content-Type", "multipart/form-data; boundary=B")],
                            body.as_bytes(),
                        );
                        (name, payload, response)
                    })
                })
                .collect();
            for client in clients {
                let (name, payload, response) = client.join().unwrap();
                assert_eq!(response.status, 200, "{name}: {}", response.body);
                let result = response.json();
                assert_eq!(result["moved"], true, "{name}");
                assert_eq!(result["error"], 0, "{name}");
                assert_eq!(result["content"], payload, "{name}");
                assert_eq!(
                    std::fs::read_to_string(
                        srv._dir.path().join("app/storage/media/new").join(name)
                    )
                    .unwrap(),
                    payload
                );
                for field in ["temp", "unmoved"] {
                    let path = result[field].as_str().unwrap();
                    assert!(
                        staging_paths.insert(path.to_string()),
                        "reused staging path"
                    );
                    assert!(!Path::new(path).exists(), "staging file remains: {field}");
                }
            }
        }
        assert_eq!(staging_paths.len(), 16);
        for private_dir in std::fs::read_dir(srv._dir.path().join("uploads")).unwrap() {
            let private_dir = private_dir.unwrap();
            assert!(private_dir.file_type().unwrap().is_dir());
            assert_eq!(std::fs::read_dir(private_dir.path()).unwrap().count(), 0);
        }
        assert_eq!(get(srv.addr, "/").status, 200);
    }
}

#[test]
fn session_and_csrf_flow() {
    let srv = start(false, |_| {});
    let r = get(srv.addr, "/counter.php");
    let cookie = r.header("set-cookie").unwrap().to_string();
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"),
        "{cookie}"
    );
    let pair = cookie.split(';').next().unwrap().to_string();
    let (n, token) = r.body.split_once(':').unwrap();
    assert_eq!(n, "1");
    let r = req(srv.addr, "GET", "/counter.php", &[("Cookie", &pair)], b"");
    assert!(r.body.starts_with("2:"), "{}", r.body);
    let r = req(
        srv.addr,
        "POST",
        "/counter.php",
        &[
            ("Cookie", &pair),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        b"csrf=wrong",
    );
    assert_eq!(r.status, 419);
    let r = req(
        srv.addr,
        "POST",
        "/counter.php",
        &[
            ("Cookie", &pair),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        format!("csrf={token}").as_bytes(),
    );
    assert_eq!(r.status, 200);
    assert!(r.body.starts_with("4:"), "{}", r.body);
    let r = req(
        srv.addr,
        "GET",
        "/counter.php",
        &[("Cookie", "PHPSESSID=attacker-chosen-session-id-123456")],
        b"",
    );
    assert!(r.body.starts_with("1:"), "unknown ids are not adopted");
    assert!(!r.header("set-cookie").unwrap().contains("attacker"));
}

#[test]
fn preload_binds_classes_and_isolates_state() {
    let warm = start(true, |_| {});
    std::fs::remove_file(&warm.app.cfg.code.preload[0]).unwrap();
    assert_eq!(get(warm.addr, "/warm.php").body, "warm");
    for _ in 0..2 {
        let response = get(warm.addr, "/warm-state.php");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "1:1");
    }
    let cold = start(false, |_| {});
    assert_eq!(get(cold.addr, "/warm.php").body, "cold");
}

fn fcgi_record(kind: u8, id: u16, content: &[u8]) -> Vec<u8> {
    let mut v = vec![1, kind];
    v.extend_from_slice(&id.to_be_bytes());
    v.extend_from_slice(&(content.len() as u16).to_be_bytes());
    v.extend_from_slice(&[0, 0]);
    v.extend_from_slice(content);
    v
}

#[test]
fn fastcgi_routes_through_own_docroot() {
    let srv = start(false, |_| {});
    let text = fast_request(&srv, "/info.php?x=1");
    assert!(text.starts_with("Status: 200 OK\r\n"), "{text}");
    let body = text.split_once("\r\n\r\n").unwrap().1;
    let j: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(j["script"], "/info.php");
    assert_eq!(j["post"]["a"], "bcd");
    assert_eq!(j["remote"], "198.51.100.4");
}
fn fast_request(srv: &Server, uri: &str) -> String {
    let mut s = TcpStream::connect(srv.fcgi).unwrap();
    s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let params = phc_server::fastcgi::encode_params(&[
        ("REQUEST_METHOD", "POST"),
        ("REQUEST_URI", uri),
        ("SCRIPT_FILENAME", "/etc/passwd"),
        ("CONTENT_TYPE", "application/x-www-form-urlencoded"),
        ("CONTENT_LENGTH", "5"),
        ("REMOTE_ADDR", "198.51.100.4"),
        ("HTTP_HOST", "example.test"),
    ]);
    let mut out = fcgi_record(1, 1, &[0, 1, 0, 0, 0, 0, 0, 0]);
    out.extend(fcgi_record(4, 1, &params));
    out.extend(fcgi_record(4, 1, &[]));
    out.extend(fcgi_record(5, 1, b"a=bcd"));
    out.extend(fcgi_record(5, 1, &[]));
    s.write_all(&out).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let mut stdout = Vec::new();
    let mut pos = 0;
    let mut ended = false;
    while pos + 8 <= raw.len() {
        let len = u16::from_be_bytes([raw[pos + 4], raw[pos + 5]]) as usize;
        let pad = raw[pos + 6] as usize;
        match raw[pos + 1] {
            6 => stdout.extend_from_slice(&raw[pos + 8..pos + 8 + len]),
            3 => ended = true,
            _ => {}
        }
        pos += 8 + len + pad;
    }
    assert!(ended);
    String::from_utf8(stdout).unwrap()
}

#[test]
fn process_permission_cannot_be_granted_by_php() {
    let srv = start(false, |_| {});
    let marker = srv._dir.path().join("executed");
    write(
        &srv._dir.path().join("app/public"),
        "process.php",
        &format!(
            r#"<?php
    echo json_encode([ini_set('phc.allow_proc_open','1'),ini_get('phc.allow_proc_open'),
       @popen('echo hi','r'), @proc_open('touch {}', [], $pipes),
       function_exists('exec'), function_exists('shell_exec'), function_exists('system'), function_exists('passthru')]);"#,
            marker.display()
        ),
    );
    assert_eq!(
        get(srv.addr, "/process.php").body,
        "[false,false,false,false,false,false,false,false]"
    );
    assert!(!marker.exists());
}

#[cfg(feature = "ndx")]
#[test]
fn preload_does_not_execute_at_boot() {
    let srv = start(false, |cfg| {
        let root = cfg.http.document_root.parent().unwrap();
        write(
            root,
            "boot.php",
            "<?php file_put_contents(__DIR__.'/result','ran');",
        );
        cfg.code.preload.push(root.join("boot.php"));
    });
    let marker = srv._dir.path().join("app/result");
    assert!(!marker.exists());
    assert_eq!(get(srv.addr, "/index.php").status, 200);
    assert!(marker.exists());
}

#[test]
fn sixteen_bodyless_clients_on_both_transports() {
    let srv = start(false, |cfg| cfg.runtime.workers = 4.into());
    for fast in [false, true] {
        let barrier = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    barrier.wait();
                    if !fast {
                        assert_eq!(get(srv.addr, "/index.php").status, 200);
                        return;
                    }
                    let mut socket = TcpStream::connect(srv.fcgi).unwrap();
                    let params = phc_server::fastcgi::encode_params(&[
                        ("REQUEST_METHOD", "GET"),
                        ("REQUEST_URI", "/index.php"),
                    ]);
                    for record in [
                        fcgi_record(1, 1, &[0, 1, 0, 0, 0, 0, 0, 0]),
                        fcgi_record(4, 1, &params),
                        fcgi_record(4, 1, &[]),
                        fcgi_record(5, 1, &[]),
                    ] {
                        socket.write_all(&record).unwrap();
                    }
                    let mut raw = Vec::new();
                    socket.read_to_end(&mut raw).unwrap();
                    assert!(String::from_utf8_lossy(&raw).contains("Status: 200 OK"));
                });
            }
        });
    }
}

#[test]
fn transports_share_a_bounded_body_budget() {
    let srv = start(false, |cfg| {
        cfg.http.max_body_mb = 1;
        cfg.http.max_static_mb = 1;
        cfg.http.max_upload_mb = 1;
        cfg.http.buffer_budget_mb = 1;
        cfg.limits.request_timeout_secs = 10;
    });
    let post = |len: usize| {
        let mut socket = TcpStream::connect(srv.addr).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        write!(socket,"POST /index.php HTTP/1.1\r\nHost: test\r\nExpect: 100-continue\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").unwrap();
        let mut status = [0; 12];
        socket.read_exact(&mut status).unwrap();
        (socket, status)
    };
    let fast = |len: &str| {
        let mut socket = TcpStream::connect(srv.fcgi).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let params = phc_server::fastcgi::encode_params(&[
            ("REQUEST_METHOD", "POST"),
            ("REQUEST_URI", "/index.php"),
            ("CONTENT_LENGTH", len),
        ]);
        for record in [
            fcgi_record(1, 1, &[0, 1, 0, 0, 0, 0, 0, 0]),
            fcgi_record(4, 1, &params),
            fcgi_record(4, 1, &[]),
            fcgi_record(5, 1, &[]),
        ] {
            socket.write_all(&record).unwrap();
        }
        let mut raw = Vec::new();
        socket.read_to_end(&mut raw).unwrap();
        String::from_utf8_lossy(&raw).into_owned()
    };
    assert_eq!(&post(1048577).1, b"HTTP/1.1 413");
    assert!(fast("1048577").contains("Status: 413"));
    // Continue is sent when Hyper first polls the body, after admission.
    let (held, status) = post(1048576);
    assert_eq!(&status, b"HTTP/1.1 100");
    assert_eq!(&post(1048576).1, b"HTTP/1.1 503");
    assert!(fast("1048576").contains("Status: 503"));
    assert_eq!(get(srv.addr, "/index.php").status, 200);
    assert_eq!(req(srv.addr, "HEAD", "/index.php", &[], b"").status, 200);
    drop(held);
}

#[test]
fn immutable_membership_and_atomic_reload() {
    let srv = start(true, |cfg| {
        cfg.code.validation = Validation::Immutable;
        cfg.limits.request_timeout_secs = 10;
        cfg.http.front_controller = Some("index.php".into());
        let root = &cfg.http.document_root;
        write(
            root,
            "load.php",
            "<?php echo (int)include __DIR__.'/new.php';",
        );
        write(root, "need.php", "<?php require __DIR__.'/new.php';");
        write(root, "version.php", "<?php echo 'G1';");
        write(
            root,
            "hold.php",
            r#"<?php
            file_put_contents(__DIR__.'/entered','1');
            while(!file_exists(__DIR__.'/release')) { usleep(10000); }
            require __DIR__.'/version.php';"#,
        );
    });
    let root = &srv.app.cfg.http.document_root;
    let engine = &srv.app.engine;
    write(root, "new.php", "<?php echo 'unexpected';");
    assert_eq!(get(srv.addr, "/new.php").status, 404);
    assert!(fast_request(&srv, "/new.php").starts_with("Status: 404"));
    assert_eq!(get(srv.addr, "/load.php").body, "0");
    assert_eq!(get(srv.addr, "/need.php").status, 500);
    write(root, "version.php", "<?php echo 'G2';");
    assert_eq!(get(srv.addr, "/version.php").body, "G1");
    assert!(fast_request(&srv, "/version.php").ends_with("G1"));
    write(root, "bad.php", "<?php function (");
    assert!(engine.reload_generation().is_err());
    assert_eq!(get(srv.addr, "/version.php").body, "G1");
    std::fs::remove_file(root.join("bad.php")).unwrap();
    #[cfg(unix)]
    {
        let alias = root.join("alias.php");
        std::os::unix::fs::symlink(root.join("version.php"), &alias).unwrap();
        assert!(engine.reload_generation().is_err());
        assert_eq!(get(srv.addr, "/version.php").body, "G1");
        std::fs::remove_file(alias).unwrap();
    }
    let addr = srv.addr;
    let held = std::thread::spawn(move || get(addr, "/hold.php").body);
    let start = std::time::Instant::now();
    while !root.join("entered").exists() {
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(engine.reload_generation().unwrap(), 2);
    assert_eq!(get(addr, "/version.php").body, "G2");
    write(root, "release", "1");
    assert_eq!(held.join().unwrap(), "G1");
    std::fs::remove_file(root.join("version.php")).unwrap();
    assert_eq!(get(addr, "/version.php").body, "G2");
}
