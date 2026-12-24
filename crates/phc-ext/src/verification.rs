//! Shared fixture prerequisites. Metadata names variables; it never stores their values.
use std::path::Path;

pub fn missing_prerequisites(script: &Path) -> std::io::Result<Vec<String>> {
    let text = match std::fs::read_to_string(script.with_extension("requires")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut missing = Vec::new();
    for name in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        if !name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid prerequisite variable name",
            ));
        }
        if std::env::var_os(name).is_none() {
            missing.push(name.to_string());
        }
    }
    Ok(missing)
}
