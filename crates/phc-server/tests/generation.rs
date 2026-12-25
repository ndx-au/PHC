//! A separate test process keeps the VM counters independent of other requests.
use phc_server::{
    App, AppConfig,
    config::Validation,
    request::{RequestHead, RequestOrigin},
};
use phc_vm::telemetry::Counter;

#[tokio::test]
async fn immutable_dispatch_does_no_source_io_or_compilation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("public");
    std::fs::create_dir(&root).unwrap();
    let pre = dir.path().join("pre.php");
    std::fs::write(
        &pre,
        "<?php class C {public static $n=0;} function hit(){return ++C::$n;}",
    )
    .unwrap();
    std::fs::write(
        root.join("index.php"),
        "<?php require_once __DIR__.'/../pre.php'; require 'echo.php';",
    )
    .unwrap();
    std::fs::write(root.join("echo.php"), "<?php echo hit();").unwrap();
    let mut cfg = AppConfig::for_document_root(&root).unwrap();
    cfg.runtime.workers = 1.into();
    cfg.http.upload_tmp_dir = Some(dir.path().join("uploads"));
    cfg.php.session.save_path = Some(dir.path().join("sessions"));
    cfg.code.validation = Validation::Immutable;
    cfg.code.preload = vec![pre];
    let app = App::new(cfg).unwrap();
    assert_eq!(Counter::Unit.get(), 3);
    std::fs::remove_dir_all(&root).unwrap();
    let counts = || {
        [
            Counter::Open,
            Counter::Stat,
            Counter::Script,
            Counter::Function,
            Counter::Unit,
        ]
        .map(Counter::get)
    };
    let boot = counts();
    for path in ["/", "/index.php/more", "/"] {
        let head = RequestHead {
            method: "GET".into(),
            path: path.into(),
            query: String::new(),
            protocol: "HTTP/1.1".into(),
            headers: vec![],
            origin: RequestOrigin::Http {
                peer: "127.0.0.1:5000".parse().unwrap(),
                local: "127.0.0.1:8080".parse().unwrap(),
            },
            https: false,
        };
        let response = app
            .dispatch(
                head,
                futures_util::stream::empty::<Result<bytes::Bytes, std::io::Error>>(),
            )
            .await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "1");
        assert_eq!(counts(), boot);
    }
}
