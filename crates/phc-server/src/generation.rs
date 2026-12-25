//! One publication boundary for routing, source authority and verified code.
use crate::config::{AppConfig, Validation};
use phc_vm::{FixedCode, sapi::SandboxPolicy};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) struct ApplicationGeneration {
    pub generation_id: u64,
    pub filesystem: SandboxPolicy,
    pub code: Arc<FixedCode>,
    // Only supervised parents retain source for replacement children.
    pub sources: Vec<(PathBuf, String)>,
    routes: HashMap<PathBuf, bool>,
}

fn resolve_under_allowed_roots(path: &Path, roots: &[PathBuf]) -> PathBuf {
    let path = phc_vm::sapi::normalize_lexically(path);
    if roots.iter().any(|root| path.starts_with(root)) {
        return path;
    }

    // Stop at the first root so generation_source sees every interior alias.
    let ancestors: Vec<_> = path.ancestors().skip(1).collect();
    for ancestor in ancestors.into_iter().rev() {
        if let Ok(root) = ancestor.canonicalize()
            && roots.contains(&root)
        {
            return root.join(path.strip_prefix(ancestor).expect("ancestor is a prefix"));
        }
    }
    path
}

impl ApplicationGeneration {
    pub fn routes(&self) -> Option<&HashMap<PathBuf, bool>> {
        self.code.closed.then_some(&self.routes)
    }

    pub fn build(
        cfg: &AppConfig,
        id: u64,
        snapshot: Option<Vec<(PathBuf, String)>>,
    ) -> Result<Self, String> {
        // Boot and reload may be called from a small async runtime thread.
        if snapshot.is_some()
            || (cfg.code.validation == Validation::Checked && cfg.code.preload.is_empty())
        {
            return Self::compile(cfg, id, snapshot);
        }
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("phc-generation".into())
                .stack_size(cfg.runtime.php_stack_mb * 1024 * 1024)
                .spawn_scoped(scope, || Self::compile(cfg, id, None))
                .map_err(|e| e.to_string())?
                .join()
                .map_err(|_| "generation compilation panicked".to_string())?
        })
    }

    fn compile(
        cfg: &AppConfig,
        generation_id: u64,
        snapshot: Option<Vec<(PathBuf, String)>>,
    ) -> Result<Self, String> {
        let mut filesystem = SandboxPolicy::default();
        filesystem.allowed_roots = cfg.sandbox.allowed_roots.clone();
        let closed = cfg.code.validation == Validation::Immutable;
        if (closed || !cfg.code.preload.is_empty()) && filesystem.allowed_roots.is_empty() {
            return Err("compiled code requires configured application roots".into());
        }
        filesystem
            .pin_roots()
            .map_err(|e| format!("cannot pin filesystem roots: {e}"))?;
        for root in &filesystem.allowed_roots {
            if root.canonicalize().as_ref().ok() != Some(root) {
                return Err(format!("application root changed: {}", root.display()));
            }
        }
        let preload: Vec<_> = cfg
            .code
            .preload
            .iter()
            .map(|path| resolve_under_allowed_roots(path, &filesystem.allowed_roots))
            .collect();
        let mut code = FixedCode::new(closed);
        let mut routes = HashMap::new();
        let mut sources = Vec::new();
        if let Some(files) = snapshot {
            for (path, source) in files {
                code.compile(path, &source)?;
            }
        } else {
            let mut members = BTreeSet::new();
            if closed {
                let mut dirs = filesystem.allowed_roots.clone();
                while let Some(dir) = dirs.pop() {
                    if routes.insert(dir.clone(), false).is_some() {
                        continue;
                    }
                    let entries = filesystem
                        .fs_read_dir(&dir)
                        .map_err(|e| format!("{}: {e}", dir.display()))?;
                    for entry in entries {
                        let entry = entry.map_err(|e| e.to_string())?;
                        let path = dir.join(entry.file_name());
                        let kind = entry.file_type().map_err(|e| e.to_string())?;
                        if kind.is_dir() {
                            dirs.push(path);
                            continue;
                        }
                        if path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("php"))
                        {
                            if !kind.is_file() {
                                return Err(format!("not a regular script: {}", path.display()));
                            }
                            members.insert(path.clone());
                        }
                        if kind.is_file() {
                            routes.insert(path, true);
                        }
                    }
                }
            }
            members.extend(preload.iter().cloned());
            for path in members {
                let source = filesystem
                    .generation_source(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                code.compile(path.clone(), &source)?;
                if cfg.is_supervised() {
                    sources.push((path, source));
                }
            }
        }
        #[cfg(feature = "ndx-ingress")]
        if closed && let Some(ingress) = cfg.ingress() {
            for binding in ingress.services.values() {
                if !code
                    .units
                    .contains_key(&cfg.http.document_root.join(&binding.handler))
                {
                    return Err(format!("unverified ingress handler: {}", binding.handler));
                }
            }
        }
        for path in preload {
            let unit = code.units.get(&path).ok_or("missing preloaded unit")?;
            code.preload.push((path, unit.clone()));
        }
        Ok(Self {
            generation_id,
            filesystem,
            code: Arc::new(code),
            routes,
            sources,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn fixture() -> (tempfile::TempDir, AppConfig) {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("real/app");
        fs::create_dir_all(app.join("public")).unwrap();
        fs::create_dir(app.join("src")).unwrap();
        fs::write(app.join("src/Greeter.php"), "<?php class Greeter {}").unwrap();
        symlink(temp.path().join("real"), temp.path().join("alias")).unwrap();
        let cfg = AppConfig::for_document_root(&temp.path().join("alias/app/public")).unwrap();
        (temp, cfg)
    }

    #[test]
    fn preload_through_ancestor_alias_binds_one_canonical_unit() {
        let (temp, mut cfg) = fixture();
        let script = cfg.sandbox.allowed_roots[0].join("src/Greeter.php");
        cfg.code.preload = vec![temp.path().join("alias/app/src/Greeter.php")];
        for mode in [Validation::Checked, Validation::Immutable] {
            cfg.code.validation = mode;
            let code = ApplicationGeneration::build(&cfg, 1, None).unwrap().code;
            assert_eq!(code.units.len(), 1);
            assert_eq!(code.preload.len(), 1);
            assert_eq!(code.preload[0].0, script);
            assert!(Arc::ptr_eq(&code.preload[0].1, &code.units[&script]));
        }
    }

    #[test]
    fn preload_rejects_interior_symlinks_even_through_ancestor_alias() {
        let (temp, mut cfg) = fixture();
        let src = cfg.sandbox.allowed_roots[0].join("src");
        let secret = temp.path().join("outside_secret.php");
        fs::write(&secret, "<?php return 42;").unwrap();
        symlink(secret, src.join("evil.php")).unwrap();
        symlink("Greeter.php", src.join("alias.php")).unwrap();
        for dir in [src, temp.path().join("alias/app/src")] {
            for name in ["evil.php", "alias.php"] {
                cfg.code.preload = vec![dir.join(name)];
                assert!(
                    ApplicationGeneration::build(&cfg, 1, None).is_err(),
                    "{name}"
                );
            }
        }
    }
}
