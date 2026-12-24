#![forbid(unsafe_code)]

use std::process::Command;

#[test]
fn operator_report_distinguishes_real_dispatch_and_fallback() {
    let result = Command::new(env!("CARGO_BIN_EXE_phc"))
        .args([
            "run",
            "--operator-report",
            "-r",
            r#"function bump($v) { $v++; return $v; }
               function bumpTyped($v): string { $v++; return $v; }
               // By-reference parameters still require AST lvalue handling.
               function bumpRef(&$v) { $v++; }
               $ref = "Az";
               bumpRef($ref);
               function up($v) { return ++$v; }
               function down($v) { return --$v; }
               var_dump(bump("Az"), bumpTyped("Az"), up("2.5"), down("2.5"), $ref);"#,
        ])
        .output()
        .expect("run PHC CLI");
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8_lossy(&result.stdout),
        "string(2) \"Ba\"\nstring(2) \"Ba\"\nfloat(3.5)\nfloat(1.5)\nstring(2) \"Ba\"\n"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stderr).unwrap(),
        serde_json::json!({"event":"operator_counts","ast":1,"bytecode":4})
    );
}
