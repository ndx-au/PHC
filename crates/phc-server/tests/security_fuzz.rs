//! Deterministic mutation fuzz smoke. No coverage feedback; larger campaigns remain a gap.
use phc_server::AppConfig;
use phc_server::fastcgi::{encode_params, parse_params};
use phc_server::router::{Route, resolve};

#[test]
fn fastcgi_parameter_mutations_are_bounded_and_round_trip_when_accepted() {
    let seeds = [
        encode_params(&[
            ("REQUEST_URI", "/index.php?x=1"),
            ("HTTP_HOST", "example.test"),
        ]),
        encode_params(&[("HTTP_X_LONG", &"x".repeat(300))]),
        vec![0xff; 16],
    ];
    for seed in seeds {
        for i in 0..1024usize {
            let mut input = seed.clone();
            let pos = i % input.len();
            input[pos] = (i / input.len()) as u8;
            if i % 3 == 0 {
                input.truncate(pos);
            }
            if let Ok(pairs) = parse_params(&input) {
                let refs: Vec<_> = pairs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                assert_eq!(parse_params(&encode_params(&refs)).unwrap(), pairs);
            }
        }
    }
}

#[test]
fn route_mutations_never_resolve_outside_document_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("public");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("index.php"), "<?php").unwrap();
    std::fs::write(dir.path().join("outside.php"), "<?php").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), root.join("escape")).unwrap();
    let cfg = AppConfig::for_document_root(&root).unwrap();
    let pieces = [
        "",
        ".",
        "..",
        "%2e%2e",
        "%252e%252e",
        "%00",
        "\\",
        ".git",
        "escape",
        "index.php",
        "outside.php",
    ];
    for a in pieces {
        for b in pieces {
            for c in pieces {
                let path = format!("/{a}/{b}/{c}");
                match resolve(&cfg, &path) {
                    Route::Php { script, .. } | Route::Static(script) => {
                        assert!(script.starts_with(&cfg.server.document_root), "{path}");
                    }
                    _ => {}
                }
            }
        }
    }
}
