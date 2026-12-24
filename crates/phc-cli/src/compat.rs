//! Differential fixtures have explicit output, exit-status and prerequisite contracts.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const MAX_ORACLE_BYTES: u64 = 64 * 1024 * 1024;

fn expected_exit(path: &Path) -> Result<i32, String> {
    match std::fs::read_to_string(path.with_extension("exit")) {
        Ok(s) => s.trim().parse().map_err(|_| "invalid .exit status".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.to_string()),
    }
}

fn reference(bin: &Path, script: &Path, status: i32) -> Result<Vec<u8>, String> {
    // Files avoid a child blocking on full stdout/stderr pipes while its parent polls.
    let out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let err = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut child = Command::new(bin)
        .args(["-d", "display_errors=0", "-d", "log_errors=0"])
        .arg(script)
        .current_dir(script.parent().ok_or("script has no parent")?)
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone().map_err(|e| e.to_string())?)
        .stderr(err.try_clone().map_err(|e| e.to_string())?)
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let exit = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
        }
        if Instant::now() >= deadline
            || out.metadata().map_err(|e| e.to_string())?.len() > MAX_ORACLE_BYTES
            || err.metadata().map_err(|e| e.to_string())?.len() > MAX_ORACLE_BYTES
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err("reference exceeded time/output budget".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if exit.code() != Some(status) {
        return Err(format!(
            "reference status {exit}, expected {status}; no expectation written"
        ));
    }
    use std::io::{Seek, SeekFrom};
    let mut out = out;
    out.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    out.take(MAX_ORACLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_ORACLE_BYTES {
        return Err("reference output too large".into());
    }
    Ok(bytes)
}

/// Collapse PHP/PHC warning spacing and pin fixture paths so `.stderr` oracles
/// stay shared across the reference verifier and PHC compat-test.
fn normalize_diagnostics(raw: &str, script: &Path) -> String {
    let mut text = raw.replace("\r\n", "\n");
    let replacements = [
        script.display().to_string(),
        script
            .canonicalize()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        script
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    ];
    for path in replacements {
        if !path.is_empty() {
            text = text.replace(&path, "<fixture>");
        }
    }
    // PHP prints `Warning:  msg`; PHC prints `Warning: msg`.
    for label in [
        "Warning",
        "Notice",
        "Deprecated",
        "Fatal error",
        "Parse error",
    ] {
        let fat = format!("{label}:  ");
        let thin = format!("{label}: ");
        text = text.replace(&fat, &thin);
    }
    let mut lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    // Keep oracle order; trim accidental trailing blanks only.
    if !lines.is_empty() {
        lines.push("");
    }
    lines.join("\n")
}

enum DiagOracle {
    /// Fixture must emit no diagnostics (default for exit 0).
    Empty,
    /// Compare normalised PHC diagnostics to this oracle.
    Exact(String),
    /// Non-zero exits without a `.stderr` oracle skip diagnostic equality.
    Ignore,
}

fn diagnostic_oracle(script: &Path, status: i32) -> Result<DiagOracle, String> {
    match std::fs::read_to_string(script.with_extension("stderr")) {
        Ok(s) => Ok(DiagOracle::Exact(normalize_diagnostics(&s, script))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if status == 0 {
                Ok(DiagOracle::Empty)
            } else {
                Ok(DiagOracle::Ignore)
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

fn run_one(script: &Path, generate_with: Option<&Path>) -> Result<(), String> {
    let status = expected_exit(script)?;
    let exp = script.with_extension("expected");
    if !exp.is_file() {
        let bin = generate_with.ok_or("missing .expected file")?;
        let output = reference(bin, script, status)?;
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&exp)
            .map_err(|e| e.to_string())?;
        file.write_all(&output).map_err(|e| e.to_string())?;
    }
    let expected = std::fs::read(&exp).map_err(|e| e.to_string())?;
    let diag_oracle = diagnostic_oracle(script, status)?;
    let mut iso = crate::cli_isolate(
        Some(script),
        vec![script.display().to_string()],
        128,
        Some(60),
    );
    // Keep warnings out of stdout; compare `iso.diagnostics` to `.stderr`.
    iso.display_errors = false;
    iso.cwd = script.parent().ok_or("script has no parent")?.to_path_buf();
    let outcome = iso.execute_main(script);
    let got = iso.take_output();
    let got_diag = normalize_diagnostics(&iso.diagnostics.join("\n"), script);
    let failed_hard = outcome.exit_code != status
        || (status == 0 && (outcome.fatal.is_some() || outcome.uncaught.is_some()));
    if failed_hard {
        return Err(format!(
            "execution failed: {outcome:?}; expected exit {status}"
        ));
    }
    if got != expected {
        let offset = got
            .iter()
            .zip(&expected)
            .position(|(a, b)| a != b)
            .unwrap_or(got.len().min(expected.len()));
        return Err(format!(
            "output differs at byte {offset} (actual {} bytes, expected {})",
            got.len(),
            expected.len()
        ));
    }
    match diag_oracle {
        DiagOracle::Ignore => {}
        DiagOracle::Empty if got_diag.is_empty() => {}
        DiagOracle::Empty => {
            return Err(format!("unexpected diagnostics\n--- phc ---\n{got_diag}"));
        }
        DiagOracle::Exact(expected_diag) if got_diag == expected_diag => {}
        DiagOracle::Exact(expected_diag) => {
            return Err(format!(
                "diagnostics differ\n--- phc ---\n{got_diag}--- expected ---\n{expected_diag}"
            ));
        }
    }
    Ok(())
}

pub fn run(
    dir: &Path,
    generate_with: Option<&Path>,
    allow_partial: bool,
    require_prerequisites: bool,
) -> ExitCode {
    let root = match dir.canonicalize() {
        Ok(p) if p.is_dir() => p,
        _ => {
            eprintln!("compat-test: invalid directory");
            return ExitCode::from(1);
        }
    };
    let generator = generate_with.map(|p| {
        if p.components().count() > 1 {
            p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
        } else {
            p.to_path_buf()
        }
    });
    let mut files: Vec<PathBuf> = Vec::new();
    let (mut pass, mut fail, mut skipped) = (0, 0, 0);
    for entry in walkdir::WalkDir::new(&root) {
        match entry {
            Ok(e)
                if e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "php") =>
            {
                files.push(e.into_path())
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("FAIL traversal: {e}");
                fail += 1;
            }
        }
    }
    files.sort();
    let discovered = files.len();
    for script in files {
        let missing = match phc_ext::verification::missing_prerequisites(&script) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("FAIL {}: {e}", script.display());
                fail += 1;
                continue;
            }
        };
        if !missing.is_empty() {
            if require_prerequisites {
                fail += 1;
            } else {
                skipped += 1;
            }
            println!(
                "{} {}: missing prerequisites {}",
                if require_prerequisites {
                    "FAIL"
                } else {
                    "SKIP"
                },
                script.display(),
                missing.join(", ")
            );
            continue;
        }
        if allow_partial && !script.with_extension("expected").is_file() && generator.is_none() {
            println!(
                "SKIP {}: missing expectation (--allow-partial)",
                script.display()
            );
            skipped += 1;
            continue;
        }
        match run_one(&script, generator.as_deref()) {
            Ok(()) => {
                pass += 1;
                println!("PASS {}", script.display());
            }
            Err(e) => {
                fail += 1;
                eprintln!("FAIL {}: {e}", script.display());
            }
        }
    }
    println!("{discovered} discovered; {pass} passed, {fail} failed, {skipped} skipped");
    if fail == 0 && pass > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
