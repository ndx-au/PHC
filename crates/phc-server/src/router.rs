//! Maps a URL path to a PHP script or a static file inside the document root.
//!
//! The path is percent-decoded once, split into segments, and walked from the root; `..` that
//! would escape, NUL bytes, and hidden segments (`.env`, `.git/`) are refused before the
//! filesystem is touched. The final target is canonicalized so symlinks cannot leave the root.

use crate::config::AppConfig;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Php {
        script: PathBuf,
        script_name: String,
        path_info: Option<String>,
    },
    Static(PathBuf),
    /// Directory requested without a trailing slash.
    Redirect(String),
    NotFound,
    Forbidden,
    BadRequest,
}

/// Extensions that are never served as static bytes (source, secrets, dumps).
const DENY_STATIC: &[&str] = &[
    "php", "phtml", "phar", "inc", "env", "ini", "sql", "log", "bak", "swp", "orig", "dist",
    "lock", "toml", "yml", "yaml", "sqlite", "db",
];

fn is_php(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("php"))
}

fn denied_static(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| DENY_STATIC.iter().any(|d| d.eq_ignore_ascii_case(e)))
        || p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with('~'))
}

fn inside(root: &Path, p: &Path) -> Option<PathBuf> {
    let canon = p.canonicalize().ok()?;
    canon.starts_with(root).then_some(canon)
}

/// Literal document-root-relative PHP file, with no index, redirect, URL
/// decoding, PATH_INFO or front-controller fallback. Reject symlink aliases.
#[cfg(feature = "ndx-ingress")]
pub(crate) fn fixed_handler(cfg: &AppConfig, handler: &str) -> Option<PathBuf> {
    let root = &cfg.server.document_root;
    if handler
        .split('/')
        .any(|s| s.is_empty() || s.starts_with('.') || s.contains(['\\', '\0']))
    {
        return None;
    }
    let file = root.join(handler);
    if !is_php(&file) || !file.is_file() || inside(root, &file)? != file {
        return None;
    }
    Some(file)
}

pub fn resolve(cfg: &AppConfig, raw_path: &str) -> Route {
    resolve_generation(cfg, raw_path, None)
}

type Routes = std::collections::HashMap<PathBuf, bool>;
fn script_path(root: &Path, p: &Path, routes: Option<&Routes>) -> Option<PathBuf> {
    if let Some(table) = routes {
        return (p.starts_with(root) && is_php(p) && table.get(p) == Some(&true))
            .then(|| p.to_owned());
    }
    inside(root, p)
}

pub(crate) fn resolve_generation(
    cfg: &AppConfig,
    raw_path: &str,
    routes: Option<&Routes>,
) -> Route {
    let kind = |p: &Path| match routes {
        Some(table) => table.get(p).copied(),
        None => std::fs::metadata(p)
            .ok()
            .and_then(|m| (m.is_file() || m.is_dir()).then(|| m.is_file())),
    };
    let root = &cfg.server.document_root;
    let Ok(decoded) = urlencoding::decode(raw_path) else {
        return Route::BadRequest;
    };
    if decoded.contains('\0') || !decoded.starts_with('/') {
        return Route::BadRequest;
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if segs.pop().is_none() {
                    return Route::Forbidden;
                }
            }
            s if s.starts_with('.') && s != ".well-known" => return Route::NotFound,
            s if s.contains('\\') => return Route::BadRequest,
            s => segs.push(s),
        }
    }
    let trailing_slash = decoded.ends_with('/');

    let mut cur = root.clone();
    for (i, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let Some(file) = kind(&cur) else {
            if routes.is_some() && segs[i..].iter().any(|s| is_php(Path::new(s))) {
                return Route::NotFound;
            }
            return fallback(cfg, routes);
        };
        if file {
            let rest = &segs[i + 1..];
            if !is_php(&cur) {
                return if rest.is_empty() && !trailing_slash {
                    static_or_forbidden(root, &cur)
                } else {
                    fallback(cfg, routes)
                };
            }
            let Some(script) = script_path(root, &cur, routes) else {
                return Route::Forbidden;
            };
            let script_name = format!("/{}", segs[..=i].join("/"));
            let path_info = if rest.is_empty() {
                trailing_slash.then(|| "/".to_string())
            } else {
                Some(format!(
                    "/{}{}",
                    rest.join("/"),
                    if trailing_slash { "/" } else { "" }
                ))
            };
            return Route::Php {
                script,
                script_name,
                path_info,
            };
        }
        if i == segs.len() - 1 && !trailing_slash {
            let enc: Vec<String> = segs
                .iter()
                .map(|s| urlencoding::encode(s).into_owned())
                .collect();
            return Route::Redirect(format!("/{}/", enc.join("/")));
        }
    }

    for index in &cfg.server.index {
        let candidate = cur.join(index);
        if kind(&candidate) == Some(true) {
            let base = if segs.is_empty() {
                String::new()
            } else {
                format!("/{}", segs.join("/"))
            };
            if is_php(&candidate) {
                let Some(script) = script_path(root, &candidate, routes) else {
                    return Route::Forbidden;
                };
                return Route::Php {
                    script,
                    script_name: format!("{base}/{index}"),
                    path_info: None,
                };
            }
            return static_or_forbidden(root, &candidate);
        }
    }
    fallback(cfg, routes)
}

fn static_or_forbidden(root: &Path, p: &Path) -> Route {
    if denied_static(p) {
        return Route::NotFound;
    }
    match inside(root, p) {
        Some(c)
            if !denied_static(&c)
                && !c.strip_prefix(root).unwrap_or(&c).components().any(|p| {
                    p.as_os_str()
                        .to_str()
                        .is_some_and(|n| n.starts_with('.') && n != ".well-known")
                }) =>
        {
            Route::Static(c)
        }
        Some(_) => Route::NotFound,
        None => Route::Forbidden,
    }
}

fn fallback(cfg: &AppConfig, routes: Option<&Routes>) -> Route {
    let Some(fc) = &cfg.server.front_controller else {
        return Route::NotFound;
    };
    let root = &cfg.server.document_root;
    let rel = fc.trim_start_matches('/');
    match script_path(root, &root.join(rel), routes) {
        Some(script) => Route::Php {
            script,
            script_name: format!("/{rel}"),
            path_info: None,
        },
        None => Route::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, AppConfig) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("public");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".well-known")).unwrap();
        std::fs::write(root.join("index.php"), "<?php").unwrap();
        std::fs::write(root.join("app.php"), "<?php").unwrap();
        std::fs::write(root.join("style.css"), "a{}").unwrap();
        std::fs::write(root.join("config.inc"), "secret").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();
        std::fs::write(root.join(".well-known/acme"), "tok").unwrap();
        std::fs::write(root.join("sub/index.html"), "hi").unwrap();
        std::fs::write(dir.path().join("outside.txt"), "nope").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("outside.txt"), root.join("link.txt")).unwrap();
        let cfg = AppConfig::for_document_root(&root).unwrap();
        (dir, cfg)
    }

    #[test]
    fn routes() {
        let (_d, cfg) = setup();
        let root = cfg.server.document_root.clone();
        assert_eq!(
            resolve(&cfg, "/"),
            Route::Php {
                script: root.join("index.php"),
                script_name: "/index.php".into(),
                path_info: None
            }
        );
        assert_eq!(
            resolve(&cfg, "/app.php/users/7"),
            Route::Php {
                script: root.join("app.php"),
                script_name: "/app.php".into(),
                path_info: Some("/users/7".into())
            }
        );
        assert_eq!(
            resolve(&cfg, "/style.css"),
            Route::Static(root.join("style.css"))
        );
        assert_eq!(resolve(&cfg, "/sub"), Route::Redirect("/sub/".into()));
        assert_eq!(
            resolve(&cfg, "/sub/"),
            Route::Static(root.join("sub/index.html"))
        );
        assert_eq!(
            resolve(&cfg, "/.well-known/acme"),
            Route::Static(root.join(".well-known/acme"))
        );
        assert_eq!(resolve(&cfg, "/missing"), Route::NotFound);
    }

    #[test]
    fn hostile_paths() {
        let (_d, cfg) = setup();
        assert_eq!(resolve(&cfg, "/../outside.txt"), Route::Forbidden);
        assert_eq!(resolve(&cfg, "/%2e%2e/outside.txt"), Route::Forbidden);
        assert_eq!(resolve(&cfg, "/sub/../../outside.txt"), Route::Forbidden);
        assert_eq!(resolve(&cfg, "/.env"), Route::NotFound);
        assert_eq!(resolve(&cfg, "/.git/config"), Route::NotFound);
        assert_eq!(resolve(&cfg, "/config.inc"), Route::NotFound);
        assert_eq!(resolve(&cfg, "/index.php%00.css"), Route::BadRequest);
        assert_eq!(
            resolve(&cfg, "/sub\\..\\..\\outside.txt"),
            Route::BadRequest
        );
        #[cfg(unix)]
        assert_eq!(resolve(&cfg, "/link.txt"), Route::Forbidden);
    }

    #[cfg(unix)]
    #[test]
    fn internal_aliases_cannot_disclose_source_or_hidden_targets() {
        let (_dir, cfg) = setup();
        std::os::unix::fs::symlink(
            cfg.server.document_root.join("index.php"),
            cfg.server.document_root.join("source.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            cfg.server.document_root.join(".env"),
            cfg.server.document_root.join("config.txt"),
        )
        .unwrap();
        assert_eq!(resolve(&cfg, "/source.txt"), Route::NotFound);
        assert_eq!(resolve(&cfg, "/config.txt"), Route::NotFound);
    }

    #[test]
    fn front_controller_takes_unknown_paths() {
        let (_d, mut cfg) = setup();
        cfg.server.front_controller = Some("index.php".into());
        let root = cfg.server.document_root.clone();
        assert_eq!(
            resolve(&cfg, "/users/7/edit"),
            Route::Php {
                script: root.join("index.php"),
                script_name: "/index.php".into(),
                path_info: None
            }
        );
        assert_eq!(resolve(&cfg, "/.env"), Route::NotFound);
    }
}
