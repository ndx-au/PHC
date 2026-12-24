#![forbid(unsafe_code)]

use phc_vm::{RequestIsolate, ScriptCache};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

fn run_php(code: &str, allow_network: bool) -> String {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.sandbox.allow_network = allow_network;
    let src = format!("<?php {code}");
    let _ = iso.execute_source(&src, None);
    String::from_utf8_lossy(&iso.take_output()).into_owned()
}

#[test]
fn curl_multi_concurrent_loopback_and_setopt_callbacks() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("GET /a") {
                    "alpha"
                } else {
                    "beta"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Test: yes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        }
    });

    let code = format!(
        r#"
$mh = curl_multi_init();
$ch1 = curl_init("http://{addr}/a");
$ch2 = curl_init("http://{addr}/b");
curl_setopt($ch1, CURLOPT_RETURNTRANSFER, true);
curl_setopt($ch2, CURLOPT_RETURNTRANSFER, true);
$hdrs = [];
curl_setopt($ch1, CURLOPT_HEADERFUNCTION, function($ch, $line) use (&$hdrs) {{
    $hdrs[] = trim($line);
    return strlen($line);
}});
curl_multi_add_handle($mh, $ch1);
curl_multi_add_handle($mh, $ch2);

$running = 0;
curl_multi_exec($mh, $running);
echo "running=$running\n";
echo "c1=" . curl_multi_getcontent($ch1) . "\n";
echo "c2=" . curl_multi_getcontent($ch2) . "\n";

$done = 0;
while ($info = curl_multi_info_read($mh)) {{
    if ($info['msg'] === CURLMSG_DONE && $info['result'] === CURLE_OK) {{
        $done++;
    }}
}}
echo "done=$done\n";
echo "hdr_seen=" . (count($hdrs) > 0 ? "1" : "0") . "\n";
curl_multi_remove_handle($mh, $ch1);
curl_multi_remove_handle($mh, $ch2);
curl_multi_close($mh);
"#
    );

    let out = run_php(&code, true);
    let _ = server.join();
    assert_eq!(out, "running=0\nc1=alpha\nc2=beta\ndone=2\nhdr_seen=1\n");
}

#[test]
fn curl_multi_fails_closed_under_default_sandbox() {
    // Known-bad control: default sandbox has allow_network = false
    let out = run_php(
        r#"
$mh = curl_multi_init();
$ch = curl_init("http://127.0.0.1:9/");
curl_setopt($ch, CURLOPT_RETURNTRANSFER, true);
curl_multi_add_handle($mh, $ch);
$running = 0;
curl_multi_exec($mh, $running);
$info = curl_multi_info_read($mh);
echo "result=" . $info['result'] . "|errno=" . curl_errno($ch) . "|err=" . (str_contains(curl_error($ch), 'sandbox') ? 'SANDBOX_DENIED' : 'OTHER');
curl_multi_close($mh);
"#,
        false,
    );
    assert_eq!(out, "result=7|errno=7|err=SANDBOX_DENIED");
}
