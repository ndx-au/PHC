//! Upstream `.phpt` conformance test parser, runner, and ratchet evaluator.

use indexmap::IndexMap;
use phc_value::{ArrayKey, PhpArray, PhpValue};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

/// Parsed representation of a `.phpt` test file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhptTest {
    pub test: String,
    pub skipif: Option<String>,
    pub fixtures: Vec<String>,
    pub ini: Option<String>,
    pub file: Option<String>,
    pub expect: Option<String>,
    pub expectf: Option<String>,
    pub expectregex: Option<String>,
    pub args: Option<String>,
    pub env: Option<String>,
    pub stdin: Option<String>,
}

/// Outcome status of a single `.phpt` test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestStatus {
    Pass,
    Fail,
    Skip,
    Xfail,
    Xpass,
}

/// Per-test execution result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub path: String,
    pub title: String,
    pub status: TestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Baseline / ratchet manifest loaded via `--baseline` or `--xfail`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BaselineManifest {
    #[serde(default)]
    pub min_pass: Option<usize>,
    #[serde(default)]
    pub min_pass_rate: Option<f64>,
    #[serde(default)]
    pub expected_pass: Vec<String>,
    #[serde(default)]
    pub xfail: BTreeMap<String, String>,
}

/// Aggregate JSON report emitted by `phc compat-test --phpt --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhptReport {
    pub total: usize,
    pub pass: usize,
    pub fail: usize,
    pub skip: usize,
    pub xfail: usize,
    pub xpass: usize,
    pub pass_rate: f64,
    pub ratchet_ok: bool,
    pub ratchet_errors: Vec<String>,
    pub tests: Vec<TestResult>,
}

/// Parse a `.phpt` file into its constituent sections.
pub fn parse_phpt(content: &str) -> Result<PhptTest, String> {
    let normalized = content.replace("\r\n", "\n");
    let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;

    for line in normalized.split('\n') {
        if let Some(header) = parse_section_header(line) {
            if !matches!(
                header,
                "TEST"
                    | "SKIPIF"
                    | "INI"
                    | "ARGS"
                    | "ENV"
                    | "STDIN"
                    | "FILE"
                    | "EXPECT"
                    | "EXPECTF"
                    | "EXPECTREGEX"
                    | "PHC_FIXTURES"
            ) {
                return Err(format!("unsupported section --{header}--"));
            }
            if sections.contains_key(header) {
                return Err(format!("duplicate section --{header}--"));
            }
            current = Some(header.to_string());
            sections.entry(header.to_string()).or_default();
        } else if let Some(ref sec) = current {
            sections
                .entry(sec.clone())
                .or_default()
                .push(line.to_string());
        }
    }

    let get_section = |name: &str| -> Option<String> {
        sections.get(name).map(|lines| {
            let joined = lines.join("\n");
            joined.trim_end_matches('\n').to_string()
        })
    };

    let test = get_section("TEST")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let file = get_section("FILE");
    if file.is_none() {
        return Err("missing --FILE-- section".to_string());
    }

    let expect = get_section("EXPECT");
    let expectf = get_section("EXPECTF");
    let expectregex = get_section("EXPECTREGEX");
    if expect.is_none() && expectf.is_none() && expectregex.is_none() {
        return Err("missing --EXPECT--, --EXPECTF--, or --EXPECTREGEX-- section".to_string());
    }

    if [expect.is_some(), expectf.is_some(), expectregex.is_some()]
        .into_iter()
        .filter(|b| *b)
        .count()
        != 1
    {
        return Err("multiple expectation sections".into());
    }

    Ok(PhptTest {
        fixtures: sections
            .get("PHC_FIXTURES")
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect(),
        test,
        skipif: get_section("SKIPIF"),
        ini: get_section("INI"),
        file,
        expect,
        expectf,
        expectregex,
        args: get_section("ARGS"),
        env: get_section("ENV"),
        stdin: get_section("STDIN"),
    })
}

fn parse_section_header(line: &str) -> Option<&str> {
    let trimmed = line.trim_end();
    if trimmed.len() >= 5 && trimmed.starts_with("--") && trimmed.ends_with("--") {
        let inner = &trimmed[2..trimmed.len() - 2];
        if !inner.is_empty()
            && inner
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Some(inner);
        }
    }
    None
}

/// Convert a `--EXPECTF--` template into an anchored regular expression.
pub fn expectf_to_regex(template: &str) -> Result<Regex, String> {
    let normalized = template.replace("\r\n", "\n");
    let chars: Vec<char> = normalized.chars().collect();
    let mut out = String::from("(?s)^");
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            match chars[i + 1] {
                '%' => {
                    out.push('%');
                    i += 2;
                }
                'e' => {
                    out.push_str(&regex::escape(std::path::MAIN_SEPARATOR_STR));
                    i += 2;
                }
                's' => {
                    out.push_str(r"[^\r\n]+");
                    i += 2;
                }
                'S' => {
                    out.push_str(r"[^\r\n]*");
                    i += 2;
                }
                'a' => {
                    out.push_str(r".+");
                    i += 2;
                }
                'A' => {
                    out.push_str(r".*");
                    i += 2;
                }
                'w' => {
                    out.push_str(r"\s*");
                    i += 2;
                }
                'i' => {
                    out.push_str(r"[+-]?\d+");
                    i += 2;
                }
                'd' => {
                    out.push_str(r"\d+");
                    i += 2;
                }
                'x' => {
                    out.push_str(r"[0-9a-fA-F]+");
                    i += 2;
                }
                'f' => {
                    out.push_str(r"[+-]?\.?\d+\.?\d*(?:[Ee][+-]?\d+)?");
                    i += 2;
                }
                'c' => {
                    out.push('.');
                    i += 2;
                }
                'r' => {
                    // Inline regex delimited by %r...%r
                    i += 2;
                    let start = i;
                    while i + 1 < chars.len() && !(chars[i] == '%' && chars[i + 1] == 'r') {
                        i += 1;
                    }
                    let raw: String = chars[start..i].iter().collect();
                    out.push_str(&raw);
                    if i + 1 < chars.len() && chars[i] == '%' && chars[i + 1] == 'r' {
                        i += 2;
                    }
                }
                _ => {
                    out.push_str(&regex::escape(&chars[i].to_string()));
                    i += 1;
                }
            }
        } else {
            out.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }

    out.push('$');
    Regex::new(&out).map_err(|e| format!("invalid EXPECTF regex: {e}"))
}

/// Match actual output against the test's expectation section.
pub fn match_expectation(test: &PhptTest, actual: &str) -> Result<(), String> {
    let actual_norm = actual.replace("\r\n", "\n");
    let actual_trimmed = actual_norm.trim_end_matches('\n');

    if let Some(ref expect) = test.expect {
        let exp_norm = expect.replace("\r\n", "\n");
        let exp_trimmed = exp_norm.trim_end_matches('\n');
        if actual_trimmed == exp_trimmed {
            return Ok(());
        }
        return Err(format!(
            "EXPECT mismatch\n--- expected ---\n{exp_trimmed}\n--- actual ---\n{actual_trimmed}"
        ));
    }

    if let Some(ref expectf) = test.expectf {
        let re = expectf_to_regex(expectf.trim_end_matches('\n'))?;
        if re.is_match(actual_trimmed) {
            return Ok(());
        }
        return Err(format!(
            "EXPECTF mismatch\n--- pattern ---\n{expectf}\n--- actual ---\n{actual_trimmed}"
        ));
    }

    if let Some(ref expectregex) = test.expectregex {
        let pattern = format!("(?s)^{}$", expectregex.trim_end_matches('\n'));
        let re = Regex::new(&pattern).map_err(|e| format!("invalid EXPECTREGEX: {e}"))?;
        if re.is_match(actual_trimmed) {
            return Ok(());
        }
        return Err(format!(
            "EXPECTREGEX mismatch\n--- regex ---\n{expectregex}\n--- actual ---\n{actual_trimmed}"
        ));
    }

    Err("no expectation section present".to_string())
}

fn parse_ini_section(raw: &str) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Ok((k, v)) = crate::ini::parse_d_override(trimmed) {
            map.insert(k, v);
        }
    }
    map
}

fn parse_env_section(raw: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            vars.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    vars
}

fn parse_args_section(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;

    for ch in raw.trim().chars() {
        match in_quote {
            Some(q) if ch == q => {
                in_quote = None;
            }
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                in_quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

/// Check whether `--SKIPIF--` output indicates the test should be skipped.
pub fn parse_skipif_output(output: &str) -> Option<String> {
    let trimmed = output.trim();
    if trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("skip"))
    {
        let reason = trimmed[4..].trim_start_matches([':', ' ', '-']).trim();
        Some(if reason.is_empty() {
            "skipped by SKIPIF".to_string()
        } else {
            reason.to_string()
        })
    } else {
        None
    }
}

fn run_single_phpt(path: &Path, rel_path: &str, xfail_reason: Option<&str>) -> TestResult {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return TestResult {
                path: rel_path.to_string(),
                title: String::new(),
                status: TestStatus::Fail,
                message: Some(format!("failed to read file: {e}")),
            };
        }
    };

    let parsed = match parse_phpt(&raw) {
        Ok(p) => p,
        Err(e) => {
            return TestResult {
                path: rel_path.to_string(),
                title: String::new(),
                status: TestStatus::Fail,
                message: Some(format!("parse error: {e}")),
            };
        }
    };

    let ini_map = parsed
        .ini
        .as_deref()
        .map(parse_ini_section)
        .unwrap_or_default();
    let env_vars = parsed
        .env
        .as_deref()
        .map(parse_env_section)
        .unwrap_or_default();

    let temp_dir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => {
            return TestResult {
                path: rel_path.to_string(),
                title: parsed.test,
                status: TestStatus::Fail,
                message: Some(format!("tempdir error: {e}")),
            };
        }
    };
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("phpt_test");
    let script_path = temp_dir.path().join(format!("{stem}.php"));
    let file_src = parsed.file.as_deref().unwrap_or("");
    if let Err(e) = std::fs::write(&script_path, file_src) {
        return TestResult {
            path: rel_path.to_string(),
            title: parsed.test,
            status: TestStatus::Fail,
            message: Some(format!("failed to write temp script: {e}")),
        };
    }

    let failure = |message: String| TestResult {
        path: rel_path.to_string(),
        title: parsed.test.clone(),
        status: TestStatus::Fail,
        message: Some(message),
    };
    // Stage only declared regular files beside the isolated script. Setup and
    // FILE share the copy, never the source directory.
    for name in &parsed.fixtures {
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return failure(format!("invalid sibling fixture name: {name}"));
        }
        let source = path.with_file_name(name);
        let destination = temp_dir.path().join(name);
        if destination.exists() || !source.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return failure(format!("missing or invalid sibling fixture: {name}"));
        }
        if let Err(e) = std::fs::copy(source, destination) {
            return failure(format!("cannot stage sibling fixture {name}: {e}"));
        }
    }

    if let Some(ref skipif_src) = parsed.skipif {
        let mut iso = crate::cli_isolate(
            Some(&script_path),
            vec![script_path.display().to_string()],
            128,
            Some(30),
        );
        iso.cwd = temp_dir.path().to_path_buf();
        iso.display_errors = false;
        crate::ini::apply_ini_to_isolate(&mut iso, &ini_map);
        apply_env(&mut iso, &env_vars);
        let setup = iso.execute_source(skipif_src, Some(script_path.clone()));
        if let Some(message) = setup
            .fatal
            .or(setup.uncaught)
            .or_else(|| iso.diagnostics.first().cloned())
        {
            return failure(format!("SKIPIF failed: {message}"));
        }
        if setup.exit_code != 0 {
            return failure(format!("SKIPIF failed with exit {}", setup.exit_code));
        }
        let skip_out = String::from_utf8_lossy(&iso.take_output()).into_owned();
        if let Some(reason) = parse_skipif_output(&skip_out) {
            return TestResult {
                path: rel_path.to_string(),
                title: parsed.test,
                status: TestStatus::Skip,
                message: Some(reason),
            };
        }
        if !skip_out.trim().is_empty() {
            return failure(format!("unexpected SKIPIF output: {skip_out}"));
        }
    }

    let mut argv = vec![script_path.display().to_string()];
    if let Some(ref args_raw) = parsed.args {
        argv.extend(parse_args_section(args_raw));
    }

    let mut iso = crate::cli_isolate(Some(&script_path), argv, 128, Some(60));
    iso.cwd = temp_dir.path().to_path_buf();
    iso.display_errors = true;
    crate::ini::apply_ini_to_isolate(&mut iso, &ini_map);
    apply_env(&mut iso, &env_vars);

    if let Some(ref stdin_str) = parsed.stdin {
        iso.raw_body = Arc::new(stdin_str.as_bytes().to_vec());
    }

    let outcome = iso.execute_main(&script_path);
    let mut output = String::from_utf8_lossy(&iso.take_output()).into_owned();
    if let Some(ref uncaught) = outcome.uncaught
        && !output.contains(uncaught)
    {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(uncaught);
    }
    if let Some(ref fatal) = outcome.fatal
        && !output.contains(fatal)
    {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(fatal);
    }

    match match_expectation(&parsed, &output) {
        Ok(()) => {
            if let Some(reason) = xfail_reason {
                TestResult {
                    path: rel_path.to_string(),
                    title: parsed.test,
                    status: TestStatus::Xpass,
                    message: Some(format!("unexpectedly passed (xfail: {reason})")),
                }
            } else {
                TestResult {
                    path: rel_path.to_string(),
                    title: parsed.test,
                    status: TestStatus::Pass,
                    message: None,
                }
            }
        }
        Err(err) => {
            if let Some(reason) = xfail_reason {
                TestResult {
                    path: rel_path.to_string(),
                    title: parsed.test,
                    status: TestStatus::Xfail,
                    message: Some(format!("expected failure ({reason}): {err}")),
                }
            } else {
                TestResult {
                    path: rel_path.to_string(),
                    title: parsed.test,
                    status: TestStatus::Fail,
                    message: Some(err),
                }
            }
        }
    }
}

fn apply_env(iso: &mut phc_vm::RequestIsolate, vars: &[(String, String)]) {
    if vars.is_empty() {
        return;
    }
    let mut env_arr = match iso.superglobals.get("_ENV") {
        Some(PhpValue::Array(a)) => (**a).clone(),
        _ => PhpArray::new(),
    };
    let mut server_arr = match iso.superglobals.get("_SERVER") {
        Some(PhpValue::Array(a)) => (**a).clone(),
        _ => PhpArray::new(),
    };
    for (k, v) in vars {
        iso.sandbox.env_overrides.insert(k.clone(), v.clone());
        env_arr.insert(
            ArrayKey::from_str_canonical(k),
            PhpValue::from_string(v.clone()),
        );
        server_arr.insert(
            ArrayKey::from_str_canonical(k),
            PhpValue::from_string(v.clone()),
        );
    }
    iso.superglobals
        .insert("_ENV".into(), PhpValue::from_array(env_arr));
    iso.superglobals
        .insert("_SERVER".into(), PhpValue::from_array(server_arr));
}

/// Evaluate ratchet rules against a baseline manifest.
pub fn evaluate_ratchet(report: &PhptReport, baseline: &BaselineManifest) -> Vec<String> {
    let mut errors = Vec::new();
    let passed_set: BTreeSet<&str> = report
        .tests
        .iter()
        .filter(|t| matches!(t.status, TestStatus::Pass | TestStatus::Xpass))
        .map(|t| t.path.as_str())
        .collect();

    if let Some(min_pass) = baseline.min_pass
        && report.pass < min_pass
    {
        errors.push(format!(
            "ratchet regression: passed {} tests, baseline requires at least {min_pass}",
            report.pass
        ));
    }

    if let Some(min_rate) = baseline.min_pass_rate
        && report.pass_rate + 1e-9 < min_rate
    {
        errors.push(format!(
            "ratchet regression: pass rate {:.2}% dropped below baseline {:.2}%",
            report.pass_rate * 100.0,
            min_rate * 100.0
        ));
    }

    for expected in &baseline.expected_pass {
        if !passed_set.contains(expected.as_str()) {
            errors.push(format!(
                "ratchet regression: previously passing test '{expected}' did not pass"
            ));
        }
    }

    errors
}

/// Discover `.phpt` files from a single file or directory tree in deterministic sorted order.
pub fn discover_phpt_files(target: &Path) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let canonical = target
        .canonicalize()
        .map_err(|e| format!("invalid path '{}': {e}", target.display()))?;
    if canonical.is_file() {
        let base = canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return Ok((base, vec![canonical]));
    }
    if !canonical.is_dir() {
        return Err(format!("not a file or directory: {}", target.display()));
    }
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(&canonical) {
        let entry = entry.map_err(|e| format!("walk error: {e}"))?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "phpt")
        {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok((canonical, files))
}

/// Entry point for `phc compat-test --phpt <path>`.
pub fn run(target: &Path, baseline_path: Option<&Path>, json_output: bool) -> ExitCode {
    let (base_dir, files) = match discover_phpt_files(target) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("compat-test --phpt: {e}");
            return ExitCode::from(1);
        }
    };

    let baseline = match baseline_path {
        Some(p) => match std::fs::read_to_string(p)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<BaselineManifest>(&s).map_err(|e| e.to_string()))
        {
            Ok(b) => Some(b),
            Err(e) => {
                eprintln!(
                    "compat-test --phpt: failed to load baseline '{}': {e}",
                    p.display()
                );
                return ExitCode::from(1);
            }
        },
        None => None,
    };

    let mut tests = Vec::with_capacity(files.len());
    let (mut pass, mut fail, mut skip, mut xfail, mut xpass) = (0, 0, 0, 0, 0);

    for file in &files {
        let rel = file
            .strip_prefix(&base_dir)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let xfail_reason = baseline
            .as_ref()
            .and_then(|b| b.xfail.get(&rel).map(String::as_str));
        let res = run_single_phpt(file, &rel, xfail_reason);
        match res.status {
            TestStatus::Pass => pass += 1,
            TestStatus::Fail => fail += 1,
            TestStatus::Skip => skip += 1,
            TestStatus::Xfail => xfail += 1,
            TestStatus::Xpass => xpass += 1,
        }
        if !json_output {
            let tag = match res.status {
                TestStatus::Pass => "PASS",
                TestStatus::Fail => "FAIL",
                TestStatus::Skip => "SKIP",
                TestStatus::Xfail => "XFAIL",
                TestStatus::Xpass => "XPASS",
            };
            if res.status == TestStatus::Fail {
                eprintln!(
                    "{tag} {} ({}): {}",
                    res.path,
                    res.title,
                    res.message.as_deref().unwrap_or("")
                );
            } else {
                let detail = res
                    .message
                    .as_deref()
                    .map(|s| format!(": {s}"))
                    .unwrap_or_default();
                println!("{tag} {} ({}){detail}", res.path, res.title);
            }
        }
        tests.push(res);
    }

    let total = tests.len();
    let executed = total.saturating_sub(skip);
    let pass_rate = if executed == 0 {
        1.0
    } else {
        (pass + xpass) as f64 / executed as f64
    };

    let mut report = PhptReport {
        total,
        pass,
        fail,
        skip,
        xfail,
        xpass,
        pass_rate,
        ratchet_ok: true,
        ratchet_errors: Vec::new(),
        tests,
    };

    if let Some(ref b) = baseline {
        let errs = evaluate_ratchet(&report, b);
        if !errs.is_empty() {
            report.ratchet_ok = false;
            report.ratchet_errors = errs;
        }
    }

    if json_output {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("compat-test --phpt: failed to serialize JSON: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        println!(
            "{total} total; {pass} pass, {fail} fail, {skip} skip, {xfail} xfail, {xpass} xpass ({:.1}% pass rate)",
            report.pass_rate * 100.0
        );
        for err in &report.ratchet_errors {
            eprintln!("RATCHET ERROR: {err}");
        }
    }

    if fail == 0 && report.ratchet_ok && total > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_supported_sections() {
        let src = "\
--TEST--
Sample test
--SKIPIF--
<?php // no skip
--INI--
precision=10
--ARGS--
foo \"bar baz\"
--ENV--
PHPT_FOO=hello
--STDIN--
input line
--FILE--
<?php
echo \"ok\\n\";
--EXPECT--
ok
";
        let parsed = parse_phpt(src).expect("parse should succeed");
        assert_eq!(parsed.test, "Sample test");
        assert!(parsed.skipif.is_some());
        assert_eq!(parsed.ini.as_deref(), Some("precision=10"));
        assert_eq!(parsed.args.as_deref(), Some("foo \"bar baz\""));
        assert_eq!(parsed.env.as_deref(), Some("PHPT_FOO=hello"));
        assert_eq!(parsed.stdin.as_deref(), Some("input line"));
        assert!(parsed.file.as_deref().unwrap().contains("echo"));
        assert_eq!(parsed.expect.as_deref(), Some("ok"));
    }

    #[test]
    fn expectf_placeholders_match() {
        let re = expectf_to_regex("Line %d: %s = %f (%x) %% %i %c").unwrap();
        assert!(re.is_match("Line 42: hello world = -3.14 (deadBEEF) % -7 X"));
        assert!(!re.is_match("Line abc: hello world = -3.14 (deadBEEF) % -7 X"));
    }

    #[test]
    fn expectregex_matching() {
        let test = PhptTest {
            expectregex: Some(r"value=[0-9]+".to_string()),
            ..Default::default()
        };
        assert!(match_expectation(&test, "value=12345\n").is_ok());
        assert!(match_expectation(&test, "value=abc\n").is_err());
    }

    #[test]
    fn skipif_detection() {
        assert_eq!(
            parse_skipif_output("skip extension not loaded\n"),
            Some("extension not loaded".to_string())
        );
        assert_eq!(
            parse_skipif_output("SKIP: disabled"),
            Some("disabled".to_string())
        );
        assert_eq!(parse_skipif_output(""), None);
        assert_eq!(parse_skipif_output("ok"), None);
    }

    #[test]
    fn args_splitting_handles_quotes() {
        assert_eq!(
            parse_args_section("one \"two three\" 'four five'"),
            vec!["one", "two three", "four five"]
        );
    }

    #[test]
    fn ratchet_detects_regressions() {
        let report = PhptReport {
            total: 2,
            pass: 1,
            fail: 1,
            skip: 0,
            xfail: 0,
            xpass: 0,
            pass_rate: 0.5,
            ratchet_ok: true,
            ratchet_errors: vec![],
            tests: vec![
                TestResult {
                    path: "a.phpt".into(),
                    title: "A".into(),
                    status: TestStatus::Pass,
                    message: None,
                },
                TestResult {
                    path: "b.phpt".into(),
                    title: "B".into(),
                    status: TestStatus::Fail,
                    message: Some("boom".into()),
                },
            ],
        };
        let baseline = BaselineManifest {
            min_pass: Some(2),
            min_pass_rate: Some(1.0),
            expected_pass: vec!["a.phpt".into(), "b.phpt".into()],
            xfail: BTreeMap::new(),
        };
        let errs = evaluate_ratchet(&report, &baseline);
        assert_eq!(errs.len(), 3);
    }
}
