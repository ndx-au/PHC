#![forbid(unsafe_code)]

mod check;
mod compat;
mod ini;
mod phpt;

use clap::{Parser, Subcommand};
use indexmap::IndexMap;
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{RequestIsolate, ScriptCache};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "phc",
    version,
    about = "PHC: a memory-safe PHP application server"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a PHP script from the command line (like `php file.php`).
    Run {
        /// Run code given on the command line instead of a file.
        #[arg(short = 'r', long = "code")]
        code: Option<String>,
        /// Script to run, followed by its arguments.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
        /// Fail instead of running forever (seconds).
        #[arg(long)]
        timeout: Option<u64>,
        /// Memory limit in MiB.
        #[arg(long, default_value_t = 512)]
        memory_mb: usize,
        /// Print a bounded end-of-request heap census as JSON on stderr.
        #[arg(long)]
        heap_report: bool,
        /// Count increment and decrement dispatches by execution path on stderr.
        #[arg(long)]
        operator_report: bool,
        /// Experimentally reclaim unreachable plain objects at main-script loop boundaries.
        #[arg(long)]
        experimental_plain_object_gc: bool,
    },
    /// Serve a PHP application over HTTP (and optionally FastCGI).
    Serve {
        /// `phc.toml`, or a document root directory (default: ./phc.toml, else .).
        path: Option<PathBuf>,
        /// Load a 1.0 phc.toml file instead of searching the working directory.
        #[arg(long, conflicts_with = "path")]
        config: Option<PathBuf>,
        /// Override http.listen when HTTP is enabled.
        #[arg(long)]
        listen: Option<String>,
        /// Set http.fastcgi_listen and enable FastCGI.
        #[arg(long)]
        fastcgi: Option<String>,
        /// Override runtime.workers (auto or 1..128).
        #[arg(long)]
        workers: Option<String>,
        /// Front controller script for paths that are not files (e.g. index.php).
        #[arg(long)]
        front: Option<String>,
    },
    #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
    #[command(hide = true)]
    SupervisedWorker,
    /// Parse every PHP file under a directory and report syntax errors and unsupported
    /// functions/classes.
    Check {
        #[arg(required_unless_present = "config")]
        dir: Option<PathBuf>,
        /// Validate a 1.0 phc.toml and print resolved capacity without binding listeners.
        #[arg(long,conflicts_with_all=["dir","exclude"])]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
        /// Directory names to skip (repeatable).
        #[arg(long = "exclude")]
        exclude: Vec<String>,
    },
    /// Run each `*.php` that has a sibling `*.expected` and compare output, or run `.phpt` tests with `--phpt`.
    CompatTest {
        dir: PathBuf,
        /// Run upstream `.phpt` conformance tests instead of `.php`/`.expected` fixtures.
        #[arg(long)]
        phpt: bool,
        /// Emit machine-readable JSON report (used with `--phpt`).
        #[arg(long)]
        json: bool,
        /// Baseline/xfail manifest JSON file for ratchet enforcement (used with `--phpt`).
        #[arg(long, alias = "xfail")]
        baseline: Option<PathBuf>,
        /// Write missing `.expected` files using this PHP binary first.
        #[arg(long)]
        generate_with: Option<PathBuf>,
        /// Permit missing golden files (reported as skipped).
        #[arg(long)]
        allow_partial: bool,
        /// Fail if fixture environment prerequisites are unavailable.
        #[arg(long)]
        require_prerequisites: bool,
    },
}

/// Interpreter thread stack for `run` / `compat-test` (reserved lazily by the OS).
pub const CLI_STACK: usize = 256 * 1024 * 1024;

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match std::thread::Builder::new()
        .name("phc-main".into())
        .stack_size(CLI_STACK)
        .spawn(f)
    {
        Ok(h) => h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
        Err(e) => {
            eprintln!("phc: cannot start interpreter thread: {e}");
            std::process::exit(1);
        }
    }
}

fn is_subcommand_invocation(args: &[String]) -> bool {
    let Some(first) = args.get(1) else {
        return true;
    };
    matches!(
        first.as_str(),
        "run"
            | "serve"
            | "check"
            | "compat-test"
            | "supervised-worker"
            | "help"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    )
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    if !is_subcommand_invocation(&raw_args) {
        return run_php_compat_cli(&raw_args[1..]);
    }
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Run {
            code,
            args,
            timeout,
            memory_mb,
            heap_report,
            operator_report,
            experimental_plain_object_gc,
        } => on_big_stack(move || {
            run(
                code,
                args,
                timeout,
                memory_mb,
                heap_report,
                operator_report,
                experimental_plain_object_gc,
            )
        }),
        Cmd::Serve {
            path,
            config,
            listen,
            fastcgi,
            workers,
            front,
        } => serve(config.or(path), listen, fastcgi, workers, front),
        #[cfg(any(target_os = "linux", target_os = "openbsd", target_os = "macos"))]
        Cmd::SupervisedWorker => match phc_server::run_supervised_worker() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("phc: worker: {error}");
                ExitCode::FAILURE
            }
        },
        Cmd::Check {
            dir,
            config,
            json,
            exclude,
        } => {
            if let Some(path) = config {
                match phc_server::AppConfig::load(&path) {
                    Ok(cfg) => {
                        println!(
                            "{}",
                            serde_json::json!({"capacity":cfg.capacity(),"backend":cfg.runtime.backend,"supervision":cfg.guarantee()})
                        );
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("phc: {e}");
                        ExitCode::from(78)
                    }
                }
            } else {
                check::run(&dir.expect("required by clap"), json, &exclude)
            }
        }
        Cmd::CompatTest {
            dir,
            phpt,
            json,
            baseline,
            generate_with,
            allow_partial,
            require_prerequisites,
        } => on_big_stack(move || {
            if phpt {
                phpt::run(&dir, baseline.as_deref(), json)
            } else {
                compat::run(
                    &dir,
                    generate_with.as_deref(),
                    allow_partial,
                    require_prerequisites,
                )
            }
        }),
    }
}

pub fn cli_isolate(
    script: Option<&Path>,
    argv: Vec<String>,
    memory_mb: usize,
    timeout: Option<u64>,
) -> RequestIsolate {
    let mut iso = RequestIsolate::new(Arc::new(phc_ext::default_registry()), ScriptCache::new());
    iso.is_cli = true;
    iso.sandbox.allow_proc_open = true;
    iso.display_errors = true;
    iso.constants
        .insert("PHP_SAPI".into(), PhpValue::from_string("cli"));
    if let Ok(exe) = std::env::current_exe() {
        iso.constants.insert(
            "PHP_BINARY".into(),
            PhpValue::from_string(exe.display().to_string()),
        );
    }
    iso.limits.max_ticks = u64::MAX;
    iso.limits.max_call_depth = 100_000;
    iso.limits.max_memory_bytes = memory_mb * 1024 * 1024;
    iso.limits = iso.limits.clone().with_stack(CLI_STACK);
    if let Some(t) = timeout {
        iso.limits = iso
            .limits
            .clone()
            .with_timeout(std::time::Duration::from_secs(t));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut server = PhpArray::new();
    let mut set = |k: &str, v: PhpValue| server.insert(ArrayKey::from_str_canonical(k), v);
    let script_name = script
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Standard input code".into());
    for k in [
        "PHP_SELF",
        "SCRIPT_NAME",
        "SCRIPT_FILENAME",
        "PATH_TRANSLATED",
    ] {
        set(k, PhpValue::from_string(script_name.clone()));
    }
    set("DOCUMENT_ROOT", PhpValue::from_string(String::new()));
    set("REQUEST_TIME", PhpValue::Int(now.as_secs() as i64));
    set("REQUEST_TIME_FLOAT", PhpValue::Float(now.as_secs_f64()));
    let mut argv_arr = PhpArray::new();
    for a in &argv {
        argv_arr.push(PhpValue::from_string(a.clone()));
    }
    set("argv", PhpValue::from_array(argv_arr.clone()));
    set("argc", PhpValue::Int(argv.len() as i64));
    iso.superglobals
        .insert("_SERVER".into(), PhpValue::from_array(server));
    iso.set_var("argv", PhpValue::from_array(argv_arr));
    iso.set_var("argc", PhpValue::Int(argv.len() as i64));
    iso.argv = argv;
    iso
}

fn run(
    code: Option<String>,
    args: Vec<String>,
    timeout: Option<u64>,
    memory_mb: usize,
    heap_report: bool,
    operator_report: bool,
    experimental_plain_object_gc: bool,
) -> ExitCode {
    let (outcome, mut iso) = if let Some(code) = code {
        let mut argv = vec!["Standard input code".to_string()];
        argv.extend(args);
        let mut iso = cli_isolate(None, argv, memory_mb, timeout);
        if operator_report {
            iso.operator_counts = Some(Default::default());
        }
        if experimental_plain_object_gc {
            iso.enable_plain_object_gc();
        }
        let src = format!("<?php {code}");
        (iso.execute_source(&src, None), iso)
    } else {
        let Some(file) = args.first() else {
            eprintln!("usage: phc run <file.php> [args...]  |  phc run -r '<code>'");
            return ExitCode::from(64);
        };
        let path = PathBuf::from(file);
        if !path.is_file() {
            eprintln!("Could not open input file: {file}");
            return ExitCode::from(1);
        }
        let mut iso = cli_isolate(Some(&path), args.clone(), memory_mb, timeout);
        if operator_report {
            iso.operator_counts = Some(Default::default());
        }
        if experimental_plain_object_gc {
            iso.enable_plain_object_gc();
        }
        (iso.execute_main(&path), iso)
    };
    if let Some(counts) = &iso.operator_counts {
        eprintln!(
            "{}",
            serde_json::json!({
                "event": "operator_counts",
                "ast": counts.ast,
                "bytecode": counts.bytecode,
            })
        );
    }
    if heap_report {
        let started = std::time::Instant::now();
        let census = iso.end_request_heap_census(100_000);
        eprintln!(
            "{}",
            serde_json::json!({
                "event": "heap_census",
                "elapsed_us": started.elapsed().as_micros() as u64,
                "heap": census,
            })
        );
    }
    let out = iso.take_output();
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    let _ = stdout.flush();
    ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
}

fn serve(
    path: Option<PathBuf>,
    listen: Option<String>,
    fastcgi: Option<String>,
    workers: Option<String>,
    front: Option<String>,
) -> ExitCode {
    let path = path.unwrap_or_else(|| {
        if Path::new("phc.toml").is_file() {
            PathBuf::from("phc.toml")
        } else {
            PathBuf::from(".")
        }
    });
    use phc_server::config::{AutoOrUsize, ConfigError};
    let apply = |cfg: &mut phc_server::AppConfig| {
        if let Some(l) = listen {
            if !cfg.http.enabled {
                return Err(ConfigError::Invalid(
                    "--listen conflicts with http.enabled = false".into(),
                ));
            }
            cfg.http.listen = l;
        }
        if let Some(f) = fastcgi {
            cfg.http.fastcgi_listen = Some(f);
        }
        if let Some(w) = workers {
            cfg.runtime.workers =
                if w == "auto" {
                    AutoOrUsize::Auto
                } else {
                    AutoOrUsize::Fixed(w.parse().map_err(|_| {
                        ConfigError::Invalid("--workers expects auto or 1..128".into())
                    })?)
                };
        }
        if let Some(f) = front {
            cfg.http.front_controller = Some(f);
        }
        Ok(())
    };
    let loaded = if path.is_dir() && !path.join("phc.toml").is_file() {
        phc_server::AppConfig::for_document_root(&path).and_then(|mut cfg| {
            apply(&mut cfg)?;
            cfg.validate_limits()?;
            Ok(cfg)
        })
    } else {
        let file = if path.is_dir() {
            path.join("phc.toml")
        } else {
            path
        };
        phc_server::AppConfig::load_with(&file, apply)
    };
    let cfg = match loaded {
        Ok(c) => c,
        Err(e) => {
            eprintln!("phc: {e}");
            return ExitCode::from(78);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("phc: cannot start runtime: {e}");
            return ExitCode::from(1);
        }
    };
    match rt.block_on(phc_server::run(cfg)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("phc: {e}");
            ExitCode::from(1)
        }
    }
}

#[derive(Default)]
struct PhpCompatArgs {
    code: Option<String>,
    file: Option<String>,
    lint: bool,
    modules: bool,
    version: bool,
    show_ini: bool,
    no_ini: bool,
    ini_path: Option<PathBuf>,
    d_overrides: Vec<String>,
    server_addr: Option<String>,
    docroot: Option<PathBuf>,
    script_args: Vec<String>,
}

fn parse_php_compat_args(args: &[String]) -> Result<PhpCompatArgs, String> {
    let mut out = PhpCompatArgs::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            out.script_args.extend(args[i + 1..].iter().cloned());
            break;
        }
        if out.file.is_some() && !out.lint && out.server_addr.is_none() {
            out.script_args.extend(args[i..].iter().cloned());
            break;
        }
        match arg.as_str() {
            "-r" => {
                i += 1;
                let code = args
                    .get(i)
                    .ok_or_else(|| "phc: option -r requires an argument".to_string())?;
                out.code = Some(code.clone());
            }
            "-f" => {
                i += 1;
                let file = args
                    .get(i)
                    .ok_or_else(|| "phc: option -f requires an argument".to_string())?;
                out.file = Some(file.clone());
            }
            "-l" => {
                out.lint = true;
            }
            "-m" => {
                out.modules = true;
            }
            "-v" => {
                out.version = true;
            }
            "--ini" => {
                out.show_ini = true;
            }
            "-n" => {
                out.no_ini = true;
            }
            "-c" => {
                i += 1;
                let p = args
                    .get(i)
                    .ok_or_else(|| "phc: option -c requires an argument".to_string())?;
                out.ini_path = Some(PathBuf::from(p));
            }
            "-d" => {
                i += 1;
                let spec = args
                    .get(i)
                    .ok_or_else(|| "phc: option -d requires an argument".to_string())?;
                out.d_overrides.push(spec.clone());
            }
            "-S" => {
                i += 1;
                let addr = args
                    .get(i)
                    .ok_or_else(|| "phc: option -S requires an argument".to_string())?;
                out.server_addr = Some(addr.clone());
            }
            "-t" => {
                i += 1;
                let dir = args
                    .get(i)
                    .ok_or_else(|| "phc: option -t requires an argument".to_string())?;
                out.docroot = Some(PathBuf::from(dir));
            }
            other if other.starts_with("-d") && other.len() > 2 => {
                out.d_overrides.push(other[2..].to_string());
            }
            other if other.starts_with("-c") && other.len() > 2 => {
                out.ini_path = Some(PathBuf::from(&other[2..]));
            }
            other if other.starts_with("-r") && other.len() > 2 => {
                out.code = Some(other[2..].to_string());
            }
            other if other.starts_with("-f") && other.len() > 2 => {
                out.file = Some(other[2..].to_string());
            }
            other if other.starts_with("-S") && other.len() > 2 => {
                out.server_addr = Some(other[2..].to_string());
            }
            other if other.starts_with("-t") && other.len() > 2 => {
                out.docroot = Some(PathBuf::from(&other[2..]));
            }
            other if other.starts_with('-') => {
                return Err(format!("phc: unrecognized option: {other}"));
            }
            positional => {
                if out.file.is_none() {
                    out.file = Some(positional.to_string());
                } else {
                    out.script_args.push(positional.to_string());
                }
            }
        }
        i += 1;
    }
    Ok(out)
}

fn run_php_compat_cli(args: &[String]) -> ExitCode {
    let parsed = match parse_php_compat_args(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };

    if parsed.version {
        println!(
            "PHP 8.4.0 (cli) (PHC {}, memory-safe Rust)",
            env!("CARGO_PKG_VERSION")
        );
        println!("Copyright (c) NDX Pty Ltd");
        return ExitCode::SUCCESS;
    }

    let loaded_ini = match ini::load_ini(parsed.ini_path.as_deref(), parsed.no_ini) {
        Ok(ini) => ini,
        Err(e) => {
            eprintln!("PHP:  {e}");
            return ExitCode::from(1);
        }
    };

    let mut effective_ini: IndexMap<String, String> = loaded_ini.directives.clone();
    for spec in &parsed.d_overrides {
        match ini::parse_d_override(spec) {
            Ok((k, v)) => {
                effective_ini.insert(k, v);
            }
            Err(e) => {
                eprintln!("PHP:  {e}");
                return ExitCode::from(1);
            }
        }
    }

    if parsed.show_ini {
        let search = loaded_ini
            .search_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(none)".to_string());
        let loaded = loaded_ini
            .loaded_file
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(none)".to_string());
        println!("Configuration File (php.ini) Path: {search}");
        println!("Loaded Configuration File:         {loaded}");
        println!("Scan for additional .ini files in: (none)");
        println!("Additional .ini files parsed:      (none)");
        return ExitCode::SUCCESS;
    }

    if parsed.modules {
        return on_big_stack(move || {
            let mut iso = cli_isolate(None, vec!["phc".into()], 512, None);
            let _ = iso.execute_source(
                "<?php $exts = get_loaded_extensions(); sort($exts); echo \"[PHP Modules]\\n\"; foreach ($exts as $e) { echo $e . \"\\n\"; } echo \"\\n[Zend Modules]\\n\";",
                None,
            );
            let out = iso.take_output();
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(&out);
            let _ = stdout.flush();
            ExitCode::SUCCESS
        });
    }

    if let Some(addr) = parsed.server_addr {
        let docroot = parsed.docroot.or_else(|| Some(PathBuf::from(".")));
        let router = parsed.file;
        return serve(docroot, Some(addr), None, Some("1".into()), router);
    }

    if parsed.lint {
        let Some(file) = parsed.file else {
            eprintln!("phc: -l requires a filename");
            return ExitCode::from(1);
        };
        let path = PathBuf::from(&file);
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => {
                eprintln!("Could not open input file: {file}");
                return ExitCode::from(1);
            }
        };
        match phc_syntax::parse_php_source(&src, Some(path.clone())) {
            Ok(_) => {
                println!("No syntax errors detected in {file}");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("PHP Parse error:  {e} in {file}");
                println!("Errors parsing {file}");
                return ExitCode::from(255);
            }
        }
    }

    if let Some(code) = parsed.code {
        let mut argv = vec!["Command line code".to_string()];
        argv.extend(parsed.script_args);
        return on_big_stack(move || {
            let mut iso = cli_isolate(None, argv, 512, None);
            ini::apply_ini_to_isolate(&mut iso, &effective_ini);
            let src = format!("<?php {code}");
            let outcome = iso.execute_source(&src, None);
            let out = iso.take_output();
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(&out);
            let _ = stdout.flush();
            ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
        });
    }

    if let Some(file) = parsed.file {
        let path = PathBuf::from(&file);
        if !path.is_file() {
            eprintln!("Could not open input file: {file}");
            return ExitCode::from(1);
        }
        let mut argv = vec![file];
        argv.extend(parsed.script_args);
        return on_big_stack(move || {
            let mut iso = cli_isolate(Some(&path), argv, 512, None);
            ini::apply_ini_to_isolate(&mut iso, &effective_ini);
            let outcome = iso.execute_main(&path);
            let out = iso.take_output();
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(&out);
            let _ = stdout.flush();
            ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
        });
    }

    eprintln!("phc: no input file or command specified (use --help for usage)");
    ExitCode::from(1)
}
