//! Filesystem operations relative to pinned directory capabilities.
use crate::sapi::{SandboxPolicy, normalize_lexically};
pub use cap_std::fs::OpenOptions;
#[cfg(unix)]
pub use cap_std::fs::OpenOptionsExt;
use cap_std::fs::{Dir, Metadata, Permissions, ReadDir};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct SandboxRoots {
    configured: Box<[PathBuf]>,
    pinned: Box<[PinnedRoot]>,
    pub(crate) id: u64,
}

#[derive(Debug)]
struct PinnedRoot {
    canonical: PathBuf,
    dir: Arc<Dir>,
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "filesystem capability denied",
    )
}

impl SandboxPolicy {
    /// PHP creation permissions, additionally constrained by the host OS mask.
    /// Explicit private temporary-file options continue to use mode 0600.
    pub fn file_creation_options(&self) -> OpenOptions {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        options.mode(0o666 & !self.creation_umask);
        options
    }

    /// Hosts call this before running PHP, so replacing a root path cannot replace authority.
    pub fn pin_roots(&self) -> io::Result<()> {
        self.roots().map(|_| ())
    }

    pub(crate) fn roots(&self) -> io::Result<&SandboxRoots> {
        if self.fs_roots.get().is_none() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let fallback = [PathBuf::from("/")];
            let paths = if self.allowed_roots.is_empty() {
                &fallback[..]
            } else {
                &self.allowed_roots
            };
            let mut pinned = Vec::with_capacity(paths.len());
            for path in paths {
                let canonical = normalize_lexically(path).canonicalize()?;
                let dir = Dir::open_ambient_dir(&canonical, cap_std::ambient_authority())?;
                pinned.push(PinnedRoot {
                    canonical,
                    dir: Arc::new(dir),
                });
            }
            // Concurrent first use publishes exactly one complete authority.
            let _ = self.fs_roots.set(Arc::new(SandboxRoots {
                configured: self.allowed_roots.clone().into_boxed_slice(),
                pinned: pinned.into_boxed_slice(),
                id: NEXT.fetch_add(1, Ordering::Relaxed),
            }));
        }
        let roots = self.fs_roots.get().ok_or_else(denied)?;
        // A changed policy must be pinned from scratch.
        if roots.configured.as_ref() != self.allowed_roots {
            return Err(denied());
        }
        Ok(roots)
    }

    pub(crate) fn cap_path(&self, path: &Path) -> io::Result<(Arc<Dir>, PathBuf)> {
        let path = normalize_lexically(path);
        let (root, relative) = self
            .roots()?
            .pinned
            .iter()
            .filter_map(|root| {
                path.strip_prefix(&root.canonical)
                    .ok()
                    .map(|relative| (root, relative))
            })
            .max_by_key(|(root, _)| root.canonical.components().count())
            .ok_or_else(denied)?;
        let relative = if relative.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            relative.to_path_buf()
        };
        Ok((Arc::clone(&root.dir), relative))
    }

    pub fn grant_upload_read(&mut self, path: &Path) -> io::Result<()> {
        // The host owns the private staging directory and pins the exact file, not its parent.
        let parent = path.parent().ok_or_else(denied)?;
        let name = path.file_name().ok_or_else(denied)?.to_os_string();
        let dir = Arc::new(Dir::open_ambient_dir(parent, cap_std::ambient_authority())?);
        crate::telemetry::Counter::Stat.increment();
        if !dir.metadata(&name)?.is_file() {
            return Err(denied());
        }
        self.upload_reads.insert(path.to_path_buf(), (dir, name));
        Ok(())
    }

    pub fn check_read_path(&self, path: &Path) -> Result<PathBuf, String> {
        let path = normalize_lexically(path);
        if self.upload_reads.contains_key(&path) {
            return Ok(path);
        }
        self.check_path(&path)
    }

    pub fn fs_open(&self, path: &Path, options: &OpenOptions) -> io::Result<File> {
        let (dir, relative) = self.cap_path(path)?;
        crate::telemetry::Counter::Open.increment();
        dir.open_with(relative, options).map(|f| f.into_std())
    }

    pub fn fs_open_read(&self, path: &Path) -> io::Result<File> {
        if let Some((dir, name)) = self.upload_reads.get(path) {
            crate::telemetry::Counter::Open.increment();
            return dir.open(name).map(|f| f.into_std());
        }
        self.fs_open(path, OpenOptions::new().read(true))
    }

    pub fn fs_read(&self, path: &Path, max: usize) -> io::Result<Vec<u8>> {
        let file = self.fs_open_read(path)?;
        crate::telemetry::Counter::Stat.increment();
        if file.metadata()?.len() > max as u64 {
            return Err(io::Error::other("file exceeds read budget"));
        }
        let mut out = Vec::new();
        file.take(max as u64 + 1).read_to_end(&mut out)?;
        if out.len() > max {
            return Err(io::Error::other("file exceeds read budget"));
        }
        Ok(out)
    }

    pub fn fs_metadata(&self, path: &Path) -> io::Result<Metadata> {
        crate::telemetry::Counter::Stat.increment();
        if let Some((dir, name)) = self.upload_reads.get(path) {
            return dir.metadata(name);
        }
        let (dir, relative) = self.cap_path(path)?;
        dir.metadata(relative)
    }

    pub fn fs_is_symlink(&self, path: &Path) -> bool {
        crate::telemetry::Counter::Stat.increment();
        self.cap_path(path)
            .and_then(|(d, p)| d.symlink_metadata(p))
            .is_ok_and(|m| m.file_type().is_symlink())
    }

    pub fn fs_write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.fs_open(
            path,
            self.file_creation_options()
                .write(true)
                .create(true)
                .truncate(true),
        )?
        .write_all(data)
    }

    pub fn fs_remove_file(&self, path: &Path) -> io::Result<()> {
        let (d, p) = self.cap_path(path)?;
        d.remove_file(p)
    }
    pub fn fs_remove_dir(&self, path: &Path) -> io::Result<()> {
        let (d, p) = self.cap_path(path)?;
        d.remove_dir(p)
    }
    pub fn fs_create_dir(&self, path: &Path, recursive: bool) -> io::Result<()> {
        self.fs_create_dir_mode(path, recursive, 0o777)
    }
    pub fn fs_create_dir_mode(&self, path: &Path, recursive: bool, mode: u32) -> io::Result<()> {
        use cap_std::fs::{DirBuilder, DirBuilderExt};
        let (directory, relative) = self.cap_path(path)?;
        let mut options = DirBuilder::new();
        options
            .recursive(recursive)
            .mode(mode & 0o777 & !self.creation_umask);
        directory.create_dir_with(relative, &options)
    }
    pub fn fs_read_dir(&self, path: &Path) -> io::Result<ReadDir> {
        let (d, p) = self.cap_path(path)?;
        d.read_dir(p)
    }
    pub fn fs_rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (a, p) = self.cap_path(from)?;
        let (b, q) = self.cap_path(to)?;
        a.rename(p, &b, q)
    }
    pub fn fs_copy(&self, from: &Path, to: &Path) -> io::Result<u64> {
        let mut source = self.fs_open_read(from)?;
        let mut destination = self.fs_open(
            to,
            self.file_creation_options()
                .write(true)
                .create(true)
                .truncate(true),
        )?;
        std::io::copy(&mut source, &mut destination)
    }
    pub fn fs_set_permissions(
        &self,
        path: &Path,
        permissions: std::fs::Permissions,
    ) -> io::Result<()> {
        let (d, p) = self.cap_path(path)?;
        d.set_permissions(p, Permissions::from_std(permissions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authorized_open_cannot_follow_replaced_parent_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(root.join("child/file"), "inside").unwrap();
        std::fs::write(outside.join("file"), "outside").unwrap();
        let sandbox = SandboxPolicy {
            allowed_roots: vec![root.clone()],
            ..Default::default()
        };
        sandbox.pin_roots().unwrap();
        let checked = sandbox.check_path(&root.join("child/file")).unwrap();
        std::fs::rename(root.join("child"), root.join("old-child")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("child")).unwrap();
            assert!(sandbox.fs_read(&checked, 1024).is_err());
        }
    }
}
