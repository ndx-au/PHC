#![forbid(unsafe_code)]

use indexmap::IndexMap;
use phc_vm::RequestIsolate;
use std::path::{Path, PathBuf};

/// Parsed `php.ini` configuration with provenance for `--ini`.
#[derive(Debug, Clone, Default)]
pub struct LoadedIni {
    pub search_path: Option<PathBuf>,
    pub loaded_file: Option<PathBuf>,
    pub directives: IndexMap<String, String>,
}

/// Parse a `php.ini` document into directive key-value pairs.
///
/// Supports `[section]` headers, `;` and `#` comments, double/single quoted
/// values, and PHP boolean shorthand (`On`/`Off`/`True`/`False`/`Yes`/`No`/`None`).
/// Returns an error on malformed syntax so invalid files fail deterministically.
pub fn parse_php_ini(content: &str) -> Result<IndexMap<String, String>, String> {
    let mut out = IndexMap::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.len() < 3 {
                return Err(format!(
                    "php.ini:{line_no}: malformed section header: {line}"
                ));
            }
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(format!(
                "php.ini:{line_no}: expected 'key = value', got: {line}"
            ));
        };
        let key = raw_key.trim();
        if key.is_empty() || !is_valid_ini_key(key) {
            return Err(format!(
                "php.ini:{line_no}: invalid directive name: {key:?}"
            ));
        }
        let val = parse_ini_value(raw_val.trim(), line_no)?;
        out.insert(key.to_string(), val);
    }
    Ok(out)
}

fn is_valid_ini_key(key: &str) -> bool {
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn parse_ini_value(raw: &str, line_no: usize) -> Result<String, String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(esc) = chars.next() {
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                } else {
                    return Err(format!(
                        "php.ini:{line_no}: trailing backslash in quoted value"
                    ));
                }
            } else if c == '"' {
                closed = true;
                break;
            } else {
                out.push(c);
            }
        }
        if !closed {
            return Err(format!("php.ini:{line_no}: unclosed double-quoted value"));
        }
        let trailing = chars.as_str().trim();
        if !trailing.is_empty() && !trailing.starts_with(';') && !trailing.starts_with('#') {
            return Err(format!(
                "php.ini:{line_no}: unexpected trailing tokens after quoted value: {trailing}"
            ));
        }
        return Ok(out);
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some((val, trailing)) = rest.split_once('\'') else {
            return Err(format!("php.ini:{line_no}: unclosed single-quoted value"));
        };
        let trailing = trailing.trim();
        if !trailing.is_empty() && !trailing.starts_with(';') && !trailing.starts_with('#') {
            return Err(format!(
                "php.ini:{line_no}: unexpected trailing tokens after quoted value: {trailing}"
            ));
        }
        return Ok(val.to_string());
    }

    // Unquoted value: strip inline ';' comment
    let unquoted = match raw.find(';') {
        Some(pos) => raw[..pos].trim(),
        None => raw.trim(),
    };
    Ok(normalize_unquoted_bool(unquoted))
}

fn normalize_unquoted_bool(val: &str) -> String {
    match val.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" => "1".to_string(),
        "off" | "false" | "no" | "none" => String::new(),
        _ => val.to_string(),
    }
}

/// Parse a `-d key[=val]` CLI override.
pub fn parse_d_override(spec: &str) -> Result<(String, String), String> {
    if spec.is_empty() {
        return Err("empty -d directive".to_string());
    }
    let (key, val) = match spec.split_once('=') {
        Some((k, v)) => (k.trim(), v.trim()),
        None => (spec.trim(), "1"),
    };
    if key.is_empty() || !is_valid_ini_key(key) {
        return Err(format!("invalid -d directive name: {key:?}"));
    }
    let parsed_val = if val.starts_with('"') || val.starts_with('\'') {
        parse_ini_value(val, 0)?
    } else {
        normalize_unquoted_bool(val)
    };
    Ok((key.to_string(), parsed_val))
}

/// Discover and load `php.ini` according to `-c`, `-n`, `PHPRC`, and `./php.ini`.
pub fn load_ini(explicit_c: Option<&Path>, no_ini: bool) -> Result<LoadedIni, String> {
    if no_ini {
        return Ok(LoadedIni::default());
    }
    let candidate = if let Some(c) = explicit_c {
        if c.is_dir() {
            Some((c.to_path_buf(), c.join("php.ini")))
        } else {
            Some((
                c.parent().unwrap_or_else(|| Path::new(".")).to_path_buf(),
                c.to_path_buf(),
            ))
        }
    } else if let Ok(phprc) = std::env::var("PHPRC") {
        let p = PathBuf::from(phprc);
        if p.is_dir() {
            Some((p.clone(), p.join("php.ini")))
        } else {
            Some((
                p.parent().unwrap_or_else(|| Path::new(".")).to_path_buf(),
                p,
            ))
        }
    } else {
        let local = PathBuf::from("php.ini");
        if local.is_file() {
            Some((PathBuf::from("."), local))
        } else {
            None
        }
    };

    let Some((search_path, ini_file)) = candidate else {
        return Ok(LoadedIni::default());
    };

    if !ini_file.is_file() {
        return Ok(LoadedIni {
            search_path: Some(search_path),
            loaded_file: None,
            directives: IndexMap::new(),
        });
    }

    let content = std::fs::read_to_string(&ini_file)
        .map_err(|e| format!("failed to read {}: {e}", ini_file.display()))?;
    let directives = parse_php_ini(&content)?;
    Ok(LoadedIni {
        search_path: Some(search_path),
        loaded_file: Some(ini_file),
        directives,
    })
}

/// Parse PHP shorthand byte values (e.g. `32M`, `1G`, `512K`, `1024`).
/// Returns `Ok(None)` for `-1` (unlimited).
pub fn parse_ini_size_bytes(val: &str) -> Result<Option<usize>, String> {
    let trimmed = val.trim();
    if trimmed == "-1" {
        return Ok(None);
    }
    if trimmed.is_empty() {
        return Err("empty byte size".to_string());
    }
    let (num_str, mult): (&str, usize) = match trimmed.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&trimmed[..trimmed.len() - 1], 1024),
        Some(b'm' | b'M') => (&trimmed[..trimmed.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&trimmed[..trimmed.len() - 1], 1024 * 1024 * 1024),
        _ => (trimmed, 1),
    };
    let n: usize = num_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid byte size: {val:?}"))?;
    n.checked_mul(mult)
        .map(Some)
        .ok_or_else(|| format!("byte size overflow: {val:?}"))
}

/// Apply loaded INI directives (and `-d` overrides) to a `RequestIsolate`.
pub fn apply_ini_to_isolate(iso: &mut RequestIsolate, directives: &IndexMap<String, String>) {
    for (k, v) in directives {
        iso.ini.insert(k.clone(), v.clone());
        match k.as_str() {
            // Only the CLI host may narrow the initial process grant.
            "phc.allow_proc_open" => {
                iso.sandbox.allow_proc_open &=
                    matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes");
            }
            "memory_limit" => {
                if let Ok(limit) = parse_ini_size_bytes(v) {
                    iso.limits.max_memory_bytes = limit.unwrap_or(usize::MAX);
                }
            }
            "display_errors" => {
                let lower = v.to_ascii_lowercase();
                iso.display_errors =
                    !matches!(lower.as_str(), "" | "0" | "off" | "false" | "no" | "none");
            }
            "max_execution_time" => {
                if let Ok(secs) = v.trim().parse::<u64>()
                    && secs > 0
                {
                    iso.limits = iso
                        .limits
                        .clone()
                        .with_timeout(std::time::Duration::from_secs(secs));
                }
            }
            _ => {}
        }
    }
}
