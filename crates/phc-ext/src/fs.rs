//! Sandboxed filesystem, streams and environment. Every real path is resolved (symlinks
//! included) and checked against the isolate's `SandboxPolicy` before it is touched.

use crate::{NativeResult, arg_bool, arg_bytes, arg_int, arg_str, arr_val, bytes_val, str_val};
use phc_value::{ArrayKey, PhpArray, PhpValue, ResourceId};
use phc_vm::filesystem::OpenOptions;
use phc_vm::{CallContext, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Files the server received as uploads for this request (`is_uploaded_file`).
#[derive(Default)]
pub struct UploadedFiles {
    pub paths: HashSet<PathBuf>,
}

pub enum StreamKind {
    File(BufReader<fs::File>),
    Memory {
        buf: Vec<u8>,
        pos: usize,
    },
    Output,
    Stderr,
    Input {
        pos: usize,
    },
    Tcp(BufReader<std::net::TcpStream>),
    Dir {
        entries: Vec<String>,
        pos: usize,
    },
    Context(PhpArray),
    /// PHP user-space stream wrapper instance (`stream_wrapper_register`).
    User {
        object: phc_value::ObjectId,
    },
}

#[derive(Default)]
pub struct StreamWrappers {
    pub map: HashMap<String, String>,
    pub flags: HashMap<String, i64>,
}

pub struct Stream {
    pub kind: StreamKind,
    pub eof: bool,
    pub uri: String,
    /// PHP fopen mode retained for `stream_get_meta_data()`.
    pub mode: String,
}

impl PhpResource for Stream {
    fn estimated_bytes(&self) -> usize {
        match &self.kind {
            StreamKind::Memory { buf, .. } => buf.capacity(),
            StreamKind::Dir { entries, .. } => entries.iter().map(String::len).sum(),
            _ => 8192,
        }
    }
    fn resource_type(&self) -> &'static str {
        match self.kind {
            StreamKind::Context(_) => "stream-context",
            _ => "stream",
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("file_exists", file_exists),
        ("is_file", is_file),
        ("is_dir", is_dir),
        ("is_link", is_link),
        ("is_readable", file_exists),
        ("is_writable", is_writable),
        ("is_writeable", is_writable),
        ("is_executable", is_file),
        ("file_get_contents", file_get_contents),
        ("file_put_contents", file_put_contents),
        ("file", file),
        ("readfile", readfile),
        ("fopen", fopen),
        ("fclose", fclose),
        ("fwrite", fwrite),
        ("fputs", fwrite),
        ("fread", fread),
        ("fgets", fgets),
        ("fgetc", fgetc),
        ("feof", feof),
        ("fflush", fflush),
        ("ftell", ftell),
        ("fseek", fseek),
        ("rewind", rewind),
        ("ftruncate", ftruncate),
        ("fputcsv", fputcsv),
        ("fgetcsv", fgetcsv),
        ("str_getcsv", str_getcsv),
        ("stream_get_contents", stream_get_contents),
        ("stream_get_meta_data", stream_get_meta_data),
        ("fpassthru", fpassthru),
        ("flock", flock),
        ("fstat", fstat),
        ("stat", path_stat),
        ("lstat", path_lstat),
        ("unlink", unlink),
        ("mkdir", mkdir),
        ("umask", umask),
        ("rmdir", rmdir),
        ("rename", rename),
        ("copy", copy),
        ("filesize", filesize),
        ("filemtime", filemtime),
        ("fileperms", fileperms),
        ("fileowner", fileowner),
        ("filegroup", filegroup),
        ("fileinode", fileinode),
        ("filectime", filectime),
        ("fileatime", fileatime),
        ("touch", touch),
        ("chmod", chmod),
        ("scandir", scandir),
        ("glob", glob),
        ("opendir", opendir),
        ("readdir", readdir),
        ("closedir", fclose),
        ("rewinddir", rewind),
        ("realpath", realpath),
        ("basename", basename),
        ("dirname", dirname),
        ("pathinfo", pathinfo),
        ("fnmatch", fnmatch),
        ("tempnam", tempnam),
        ("tmpfile", tmpfile),
        ("sys_get_temp_dir", sys_get_temp_dir),
        ("getcwd", getcwd),
        ("chdir", chdir),
        ("is_uploaded_file", is_uploaded_file),
        ("move_uploaded_file", move_uploaded_file),
        ("getenv", getenv),
        ("putenv", putenv),
        ("error_log", error_log),
        ("get_resource_type", get_resource_type),
        ("get_resource_id", get_resource_id),
        ("stream_context_create", stream_context_create),
        ("clearstatcache", clearstatcache),
        ("stream_wrapper_register", stream_wrapper_register),
        ("stream_wrapper_unregister", stream_wrapper_unregister),
        ("stream_get_wrappers", stream_get_wrappers),
        ("stream_is_local", stream_is_local),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
    for (name, value) in [
        ("GLOB_BRACE", 1024),
        ("GLOB_ERR", 1),
        ("GLOB_MARK", 2),
        ("GLOB_NOCHECK", 16),
        ("GLOB_NOESCAPE", 64),
        ("GLOB_NOSORT", 4),
        ("GLOB_ONLYDIR", 8192),
        ("GLOB_AVAILABLE_FLAGS", 9303),
    ] {
        reg.register_constant(name, PhpValue::Int(value));
    }
}

// ----- path helpers -----

fn local_file_path(raw: &str) -> Option<&str> {
    if !raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        return Some(raw);
    }
    let path = &raw[7..];
    if path.starts_with('/') {
        return Some(path);
    }
    if path
        .get(..10)
        .is_some_and(|p| p.eq_ignore_ascii_case("localhost/"))
    {
        return Some(&path[9..]);
    }
    None // PHP's local file wrapper does not permit remote authorities.
}

fn absolute_plain(iso: &RequestIsolate, raw: &str) -> PathBuf {
    // `realpath('')` must still resolve to the cwd (Drupal install.php). Empty
    // paths are rejected earlier by checked/checked_quiet for file_exists/stat.
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        iso.cwd.join(p)
    }
}

pub fn absolute(iso: &RequestIsolate, raw: &str) -> PathBuf {
    // File wrapper paths are literal: PHP does not percent-decode them.
    absolute_plain(iso, local_file_path(raw).unwrap_or(raw))
}

/// Resolves and sandbox-checks a path; emits PHP's open_basedir warning on denial.
pub fn checked(
    iso: &mut RequestIsolate,
    fname: &str,
    raw: &str,
) -> Result<Option<PathBuf>, VmSignal> {
    if raw.contains('\0') {
        return Err(iso.throw_error(
            "ValueError",
            &format!("{fname}(): Argument #1 ($filename) must not contain any null bytes"),
        ));
    }
    if raw.is_empty() {
        return Ok(None);
    }
    if local_file_path(raw).is_none() {
        iso.warn(&format!("{fname}(): Remote host file access not supported"))?;
        return Ok(None);
    }
    let abs = absolute(iso, raw);
    match if matches!(
        fname,
        "file_get_contents" | "file" | "readfile" | "hash_file" | "hash_hmac_file"
    ) {
        iso.sandbox.check_read_path(&abs)
    } else {
        iso.sandbox.check_path(&abs)
    } {
        Ok(p) => Ok(Some(p)),
        Err(e) => {
            iso.warn(&format!("{fname}(): {e}"))?;
            Ok(None)
        }
    }
}

/// Silent variant for predicates (`file_exists` returns false outside the sandbox).
fn checked_quiet(iso: &RequestIsolate, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') || local_file_path(raw).is_none() {
        return None;
    }
    iso.sandbox.check_read_path(&absolute(iso, raw)).ok()
}

fn io_warn(
    iso: &mut RequestIsolate,
    fname: &str,
    raw: &str,
    e: &std::io::Error,
) -> Result<PhpValue, VmSignal> {
    let reason = match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
        std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
        std::io::ErrorKind::AlreadyExists => "File exists".to_string(),
        _ => e.to_string(),
    };
    iso.warn(&format!("{fname}({raw}): Failed to open stream: {reason}"))?;
    Ok(PhpValue::Bool(false))
}

// ----- predicates & metadata -----

fn file_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(stat) = wrapper_stat(iso, &raw)? {
        return Ok(PhpValue::Bool(!matches!(
            stat,
            PhpValue::Bool(false) | PhpValue::Null
        )));
    }
    Ok(PhpValue::Bool(
        checked_quiet(iso, &raw).is_some_and(|p| iso.sandbox.fs_metadata(&p).is_ok()),
    ))
}

fn is_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(stat) = wrapper_stat(iso, &raw)? {
        return Ok(PhpValue::Bool(stat_mode(&stat) & 0o100000 != 0));
    }
    Ok(PhpValue::Bool(checked_quiet(iso, &raw).is_some_and(|p| {
        iso.sandbox.fs_metadata(&p).is_ok_and(|m| m.is_file())
    })))
}

fn is_dir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(stat) = wrapper_stat(iso, &raw)? {
        return Ok(PhpValue::Bool(stat_mode(&stat) & 0o040000 != 0));
    }
    Ok(PhpValue::Bool(checked_quiet(iso, &raw).is_some_and(|p| {
        iso.sandbox.fs_metadata(&p).is_ok_and(|m| m.is_dir())
    })))
}

fn is_link(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let abs = absolute(iso, &raw);
    Ok(PhpValue::Bool(
        checked_quiet(iso, &raw).is_some() && iso.sandbox.fs_is_symlink(&abs),
    ))
}

fn is_writable(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let Some(p) = checked_quiet(iso, &raw) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Bool(
        iso.sandbox
            .fs_metadata(&p)
            .is_ok_and(|m| !m.permissions().readonly()),
    ))
}

fn filesize(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let Some(p) = checked(iso, "filesize", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_metadata(&p) {
        Ok(m) => Ok(PhpValue::Int(m.len() as i64)),
        Err(_) => {
            iso.warn(&format!("filesize(): stat failed for {raw}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn file_metadata_field(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
    name: &str,
    field: &str,
    index: i64,
) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(stat) = wrapper_stat(iso, &raw)? {
        return Ok(match stat {
            PhpValue::Array(a) => a
                .get_str(field)
                .or_else(|| a.get_int(index))
                .cloned()
                .unwrap_or(PhpValue::Bool(false)),
            _ => PhpValue::Bool(false),
        });
    }
    let Some(path) = checked(iso, name, &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_metadata(&path) {
        Ok(metadata) => {
            #[cfg(unix)]
            {
                use cap_std::fs::MetadataExt;
                let value = match field {
                    "mode" => metadata.mode() as i64,
                    "uid" => metadata.uid() as i64,
                    "gid" => metadata.gid() as i64,
                    "ino" => metadata.ino() as i64,
                    "atime" => metadata.atime(),
                    "ctime" => metadata.ctime(),
                    _ => metadata.mtime(),
                };
                Ok(PhpValue::Int(value))
            }
            #[cfg(not(unix))]
            {
                let time = if field == "atime" {
                    metadata.accessed()
                } else {
                    metadata.modified()
                };
                Ok(time
                    .ok()
                    .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|t| PhpValue::Int(t.as_secs() as i64))
                    .unwrap_or(PhpValue::Bool(false)))
            }
        }
        Err(_) => {
            iso.warn(&format!("{name}(): stat failed for {raw}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}
fn filemtime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "filemtime", "mtime", 9)
}
fn fileatime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "fileatime", "atime", 8)
}
fn filectime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "filectime", "ctime", 10)
}
fn fileperms(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "fileperms", "mode", 2)
}
fn fileowner(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "fileowner", "uid", 4)
}
fn filegroup(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "filegroup", "gid", 5)
}
fn fileinode(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    file_metadata_field(iso, ctx, "fileinode", "ino", 1)
}

fn fstat(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Ok(PhpValue::Bool(false));
    };
    let size = match iso
        .resources
        .get_downcast_mut::<Stream>(id)
        .map(|s| &mut s.kind)
    {
        Some(StreamKind::File(f)) => f.get_ref().metadata().map(|m| m.len() as i64).unwrap_or(0),
        Some(StreamKind::Memory { buf, .. }) => buf.len() as i64,
        _ => 0,
    };
    let mut out = PhpArray::new();
    out.insert("size", PhpValue::Int(size));
    Ok(arr_val(out))
}

fn path_stat_array(metadata: &cap_std::fs::Metadata) -> PhpArray {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        let mut out = PhpArray::new();
        let fields: [(&str, i64, i64); 13] = [
            ("dev", 0, metadata.dev() as i64),
            ("ino", 1, metadata.ino() as i64),
            ("mode", 2, metadata.mode() as i64),
            ("nlink", 3, metadata.nlink() as i64),
            ("uid", 4, metadata.uid() as i64),
            ("gid", 5, metadata.gid() as i64),
            ("rdev", 6, metadata.rdev() as i64),
            ("size", 7, metadata.len() as i64),
            ("atime", 8, metadata.atime()),
            ("mtime", 9, metadata.mtime()),
            ("ctime", 10, metadata.ctime()),
            ("blksize", 11, metadata.blksize() as i64),
            ("blocks", 12, metadata.blocks() as i64),
        ];
        for &(name, index, value) in &fields {
            out.insert(index, PhpValue::Int(value));
            out.insert(name, PhpValue::Int(value));
        }
        out
    }
    #[cfg(not(unix))]
    {
        let mut out = PhpArray::new();
        let size = metadata.len() as i64;
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
            .map(|t| t.as_secs() as i64)
            .unwrap_or(0);
        let atime = metadata
            .accessed()
            .ok()
            .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
            .map(|t| t.as_secs() as i64)
            .unwrap_or(mtime);
        let mode = if metadata.is_dir() {
            0o040755
        } else {
            0o100644
        };
        for (name, index, value) in [
            ("dev", 0, 0),
            ("ino", 1, 0),
            ("mode", 2, mode),
            ("nlink", 3, 1),
            ("uid", 4, 0),
            ("gid", 5, 0),
            ("rdev", 6, 0),
            ("size", 7, size),
            ("atime", 8, atime),
            ("mtime", 9, mtime),
            ("ctime", 10, mtime),
            ("blksize", 11, 4096),
            ("blocks", 12, (size + 511) / 512),
        ] {
            out.insert(index, PhpValue::Int(value));
            out.insert(name, PhpValue::Int(value));
        }
        out
    }
}

fn path_stat_impl(iso: &mut RequestIsolate, ctx: &mut CallContext, name: &str) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(stat) = wrapper_stat(iso, &raw)? {
        return Ok(stat);
    }
    let Some(path) = checked(iso, name, &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_metadata(&path) {
        Ok(metadata) => Ok(arr_val(path_stat_array(&metadata))),
        Err(_) => {
            // `@stat` / quiet callers expect false without a warning when suppressed.
            iso.warn(&format!("{name}(): stat failed for {raw}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn path_stat(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    path_stat_impl(iso, ctx, "stat")
}

fn path_lstat(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // Sandbox metadata follows the same path resolution as `stat` today.
    path_stat_impl(iso, ctx, "lstat")
}

// ----- whole-file I/O -----

fn file_get_contents(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let offset = arg_int(ctx, 3, 0).max(0) as usize;
    let maxlen = match ctx.arg(4) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_int().max(0) as usize),
    };
    let slice = |b: Vec<u8>| -> PhpValue {
        let start = offset.min(b.len());
        let end = maxlen.map(|m| (start + m).min(b.len())).unwrap_or(b.len());
        bytes_val(&b[start..end])
    };
    if raw == "php://input" || raw == "php://stdin" {
        return Ok(slice(iso.raw_body.to_vec()));
    }
    if registered_wrapper_class(iso, &raw).is_some() {
        let Some(s) = open_stream(iso, &raw, "rb")? else {
            return Ok(PhpValue::Bool(false));
        };
        let id = iso.resources.insert(s);
        let buf = read_all_stream(iso, id);
        close_stream(iso, id);
        return Ok(slice(buf));
    }
    if raw.starts_with("php://") {
        return Ok(str_val(""));
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return crate::net::fetch_url_contents(iso, &raw);
    }
    let Some(p) = checked(iso, "file_get_contents", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    if let Ok(m) = iso.sandbox.fs_metadata(&p)
        && m.len() as usize > iso.limits.max_memory_bytes
    {
        return Err(iso.fatal(format!(
            "Allowed memory size of {} bytes exhausted (file_get_contents)",
            iso.limits.max_memory_bytes
        )));
    }
    match iso.sandbox.fs_read(&p, iso.remaining_memory() / 8) {
        Ok(b) => Ok(slice(b)),
        Err(e) => io_warn(iso, "file_get_contents", &raw, &e),
    }
}

/// Atomic-replace write: temp file in the same directory, then rename.
fn write_atomic(
    policy: &phc_vm::sapi::SandboxPolicy,
    path: &Path,
    data: &[u8],
) -> std::io::Result<()> {
    struct Temp {
        policy: phc_vm::sapi::SandboxPolicy,
        path: PathBuf,
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = self.policy.fs_remove_file(&self.path);
        }
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let temp = Temp {
        policy: policy.clone(),
        path: dir.join(format!(".phc-tmp-{:016x}", rand::random::<u64>())),
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use phc_vm::filesystem::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = policy.fs_open(&temp.path, &options)?;
    file.write_all(data)?;
    file.sync_data()?;
    policy.fs_rename(&temp.path, path)
}

fn data_bytes<'a>(
    iso: &mut RequestIsolate,
    ctx: &'a CallContext,
) -> Result<std::borrow::Cow<'a, [u8]>, VmSignal> {
    Ok(match ctx.arg(1).unwrap_or(&PhpValue::Null) {
        PhpValue::Array(a) => {
            let mut out = Vec::new();
            for item in a.values() {
                out.extend_from_slice(iso.to_bytes_string(item)?.as_bytes());
            }
            out.into()
        }
        PhpValue::Resource(id) => read_all(iso, *id).into(),
        _ => return arg_bytes(iso, ctx, 1),
    })
}

fn file_put_contents(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let data = data_bytes(iso, ctx)?;
    let flags = arg_int(ctx, 2, 0);
    if raw == "php://output" || raw == "php://stdout" {
        iso.output.write_bytes(&data);
        return Ok(PhpValue::Int(data.len() as i64));
    }
    if raw == "php://stderr" {
        iso.record_diagnostic(String::from_utf8_lossy(&data).into_owned());
        return Ok(PhpValue::Int(data.len() as i64));
    }
    if registered_wrapper_class(iso, &raw).is_some() {
        let mode = if flags & 8 != 0 { "ab" } else { "wb" };
        let Some(s) = open_stream(iso, &raw, mode)? else {
            return Ok(PhpValue::Bool(false));
        };
        let id = iso.resources.insert(s);
        let n = write_stream(iso, id, &data);
        close_stream(iso, id);
        return Ok(n
            .map(|k| PhpValue::Int(k as i64))
            .unwrap_or(PhpValue::Bool(false)));
    }
    let Some(p) = checked(iso, "file_put_contents", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    let res = if flags & 8 != 0 {
        iso.sandbox
            .fs_open(
                &p,
                iso.sandbox
                    .file_creation_options()
                    .create(true)
                    .append(true),
            )
            .and_then(|mut f| f.write_all(&data))
    } else if flags & 2 != 0 {
        write_atomic(&iso.sandbox, &p, &data)
    } else {
        iso.sandbox.fs_write(&p, &data)
    };
    match res {
        Ok(()) => Ok(PhpValue::Int(data.len() as i64)),
        Err(e) => io_warn(iso, "file_put_contents", &raw, &e),
    }
}

fn file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let flags = arg_int(ctx, 1, 0);
    let mut sub = CallContext::new(vec![ctx.arg_or_null(0)], ctx.strict_types, ctx.line);
    let content = file_get_contents(iso, &mut sub)?;
    let PhpValue::String(s) = content else {
        return Ok(content);
    };
    let bytes = s.into_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' {
            let end = if flags & 2 != 0 { i } else { i + 1 };
            lines.push(&bytes[start..end]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    let items: Vec<PhpValue> = lines
        .into_iter()
        .map(|l| {
            if flags & 2 != 0 {
                l.strip_suffix(b"\r").unwrap_or(l)
            } else {
                l
            }
        })
        .filter(|l| !(flags & 4 != 0 && l.is_empty()))
        .map(bytes_val)
        .collect();
    Ok(arr_val(PhpArray::from_vec(items)))
}

fn readfile(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut sub = CallContext::new(vec![ctx.arg_or_null(0)], ctx.strict_types, ctx.line);
    match file_get_contents(iso, &mut sub)? {
        PhpValue::String(s) => {
            let b = s.into_bytes();
            iso.output.write_bytes(&b);
            Ok(PhpValue::Int(b.len() as i64))
        }
        other => Ok(other),
    }
}

// ----- streams -----

fn res_id(ctx: &CallContext, i: usize) -> Option<ResourceId> {
    match ctx.arg(i) {
        Some(PhpValue::Resource(id)) => Some(*id),
        _ => None,
    }
}

fn stream_mut(iso: &mut RequestIsolate, id: ResourceId) -> Option<&mut Stream> {
    iso.resources.get_downcast_mut::<Stream>(id)
}

fn bad_resource(iso: &mut RequestIsolate, fname: &str) -> VmSignal {
    iso.throw_error(
        "TypeError",
        &format!("{fname}(): supplied resource is not a valid stream resource"),
    )
}

pub fn open_stream(
    iso: &mut RequestIsolate,
    raw: &str,
    mode: &str,
) -> Result<Option<Stream>, VmSignal> {
    let uri = raw.to_string();
    if let Some((scheme, _)) = raw.split_once("://")
        && !matches!(scheme, "php" | "file" | "http" | "https")
    {
        let class = iso
            .ext_state
            .get::<StreamWrappers>()
            .and_then(|w| w.map.get(scheme).cloned());
        if let Some(class) = class {
            return open_user_wrapper(iso, &class, raw, mode);
        }
    }
    let kind = match raw {
        "php://output" | "php://stdout" => StreamKind::Output,
        "php://stderr" => StreamKind::Stderr,
        "php://input" | "php://stdin" => StreamKind::Input { pos: 0 },
        r if r == "php://memory" || r.starts_with("php://temp") => StreamKind::Memory {
            buf: Vec::new(),
            pos: 0,
        },
        _ => {
            if raw.starts_with("http://") || raw.starts_with("https://") {
                return match crate::net::fetch_url_contents(iso, raw)? {
                    PhpValue::String(s) => Ok(Some(Stream {
                        kind: StreamKind::Memory {
                            buf: s.into_bytes(),
                            pos: 0,
                        },
                        eof: false,
                        mode: recorded_mode(&uri, mode),
                        uri,
                    })),
                    _ => Ok(None),
                };
            }
            let Some(p) = checked(
                iso,
                if mode.trim_end_matches(['b', 't']) == "r" {
                    "file_get_contents"
                } else {
                    "fopen"
                },
                raw,
            )?
            else {
                return Ok(None);
            };
            let mut o = iso.sandbox.file_creation_options();
            let base = mode.trim_end_matches(['b', 't']);
            match base {
                "r" => o.read(true),
                "r+" => o.read(true).write(true),
                "w" => o.write(true).create(true).truncate(true),
                "w+" => o.read(true).write(true).create(true).truncate(true),
                "a" => o.append(true).create(true),
                "a+" => o.read(true).append(true).create(true),
                "x" => o.write(true).create_new(true),
                "x+" => o.read(true).write(true).create_new(true),
                "c" => o.write(true).create(true),
                "c+" => o.read(true).write(true).create(true),
                _ => {
                    return Err(iso.throw_error(
                        "ValueError",
                        "fopen(): Argument #2 ($mode) must be a valid mode",
                    ));
                }
            };
            match if base == "r" {
                iso.sandbox.fs_open_read(&p)
            } else {
                iso.sandbox.fs_open(&p, &o)
            } {
                Ok(f) => StreamKind::File(BufReader::new(f)),
                Err(e) => {
                    io_warn(iso, "fopen", raw, &e)?;
                    return Ok(None);
                }
            }
        }
    };
    Ok(Some(Stream {
        kind,
        eof: false,
        mode: recorded_mode(&uri, mode),
        uri,
    }))
}

fn fopen(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let mode = arg_str(iso, ctx, 1)?;
    match open_stream(iso, &raw, &mode)? {
        Some(s) => Ok(PhpValue::Resource(iso.resources.insert(s))),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn stream_wrapper_register(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let scheme = arg_str(iso, ctx, 0)?;
    let class = arg_str(iso, ctx, 1)?;
    let flags = arg_int(ctx, 2, 0);
    let wrappers = iso.ext_state.get_mut::<StreamWrappers>();
    if matches!(scheme.as_str(), "file" | "php" | "http" | "https")
        || wrappers.map.contains_key(&scheme)
    {
        return Ok(PhpValue::Bool(false));
    }
    wrappers.map.insert(scheme.clone(), class);
    wrappers.flags.insert(scheme, flags);
    Ok(PhpValue::Bool(true))
}

const STREAM_IS_URL: i64 = 1;

fn stream_is_local(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = match ctx.arg(0) {
        Some(PhpValue::Resource(rid)) => iso
            .resources
            .get_downcast::<Stream>(*rid)
            .map(|s| s.uri.clone())
            .unwrap_or_default(),
        Some(v) => iso.to_str(v)?,
        None => String::new(),
    };
    let local = if let Some((scheme, _)) = raw.split_once("://") {
        match scheme.to_ascii_lowercase().as_str() {
            "file" | "php" | "glob" | "data" | "phar" => true,
            "http" | "https" | "ftp" | "ftps" => false,
            other => iso
                .ext_state
                .get::<StreamWrappers>()
                .map(|w| w.flags.get(other).copied().unwrap_or(0) & STREAM_IS_URL == 0)
                .unwrap_or(false),
        }
    } else {
        true
    };
    Ok(PhpValue::Bool(local))
}

fn stream_wrapper_unregister(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let scheme = arg_str(iso, ctx, 0)?;
    let wrappers = iso.ext_state.get_mut::<StreamWrappers>();
    wrappers.flags.remove(&scheme);
    Ok(PhpValue::Bool(wrappers.map.remove(&scheme).is_some()))
}

fn stream_get_wrappers(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let wrappers = iso.ext_state.get::<StreamWrappers>();
    let mut out = Vec::new();
    if let Some(w) = wrappers {
        for k in w.map.keys() {
            out.push(str_val(k.clone()));
        }
    }
    // always include built-ins
    for b in ["php", "file", "http", "https"] {
        out.push(str_val(b));
    }
    Ok(arr_val(PhpArray::from_vec(out)))
}

fn registered_wrapper_class(iso: &RequestIsolate, raw: &str) -> Option<String> {
    let (scheme, _) = raw.split_once("://")?;
    if matches!(scheme, "php" | "file" | "http" | "https") {
        return None;
    }
    iso.ext_state
        .get::<StreamWrappers>()
        .and_then(|w| w.map.get(scheme).cloned())
}

fn wrapper_operation(
    iso: &mut RequestIsolate,
    uri: &str,
    method: &str,
    rest: Vec<PhpValue>,
) -> Result<Option<PhpValue>, VmSignal> {
    let Some(class) = registered_wrapper_class(iso, uri) else {
        return Ok(None);
    };
    if iso
        .find_method(&class.to_ascii_lowercase(), &method.to_ascii_lowercase())
        .is_none()
    {
        iso.warn(&format!("{class}::{method} is not implemented"))?;
        return Ok(Some(PhpValue::Bool(false)));
    }
    let object = iso.instantiate(&class.to_ascii_lowercase(), Vec::new(), Default::default())?;
    let mut args = vec![str_val(uri)];
    args.extend(rest);
    iso.call_method(object, method, args).map(Some)
}

fn wrapper_stat(iso: &mut RequestIsolate, raw: &str) -> Result<Option<PhpValue>, VmSignal> {
    let Some(class) = registered_wrapper_class(iso, raw) else {
        return Ok(None);
    };
    let obj = iso.instantiate(&class.to_ascii_lowercase(), vec![], Default::default())?;
    // STREAM_URL_STAT_QUIET = 2
    match iso.call_method(obj, "url_stat", vec![str_val(raw), PhpValue::Int(2)]) {
        Ok(v) => Ok(Some(v)),
        Err(_) => Ok(Some(PhpValue::Bool(false))),
    }
}

fn stat_mode(stat: &PhpValue) -> i64 {
    match stat {
        PhpValue::Array(a) => a
            .get(&ArrayKey::from_str_canonical("mode"))
            .or_else(|| a.get(&ArrayKey::Int(2)))
            .map(PhpValue::to_int)
            .unwrap_or(0),
        _ => 0,
    }
}

fn open_user_wrapper(
    iso: &mut RequestIsolate,
    class: &str,
    raw: &str,
    mode: &str,
) -> Result<Option<Stream>, VmSignal> {
    let cls = class.to_ascii_lowercase();
    let obj = iso.instantiate(&cls, vec![], Default::default())?;
    let (opened, _outputs) = iso.call_method_full(
        obj,
        "stream_open",
        vec![
            str_val(raw),
            str_val(mode),
            PhpValue::Int(0),
            PhpValue::Null,
        ],
        Default::default(),
    )?;
    if !opened.is_truthy() {
        return Ok(None);
    }
    Ok(Some(Stream {
        kind: StreamKind::User { object: obj },
        eof: false,
        uri: raw.to_string(),
        mode: recorded_mode(raw, mode),
    }))
}

fn close_stream(iso: &mut RequestIsolate, id: ResourceId) {
    let user_obj = stream_mut(iso, id).and_then(|s| match &s.kind {
        StreamKind::User { object } => Some(*object),
        _ => None,
    });
    if let Some(obj) = user_obj {
        let _ = iso.call_method(obj, "stream_close", vec![]);
    }
    iso.resources.remove(id);
}

fn read_all_stream(iso: &mut RequestIsolate, id: ResourceId) -> Vec<u8> {
    let mut buf = Vec::new();
    loop {
        match read_stream(iso, id, 8192, false) {
            Some(chunk) if !chunk.is_empty() => buf.extend_from_slice(&chunk),
            _ => break,
        }
    }
    buf
}

fn fclose(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fclose"));
    };
    let existed = iso.resources.get(id).is_some();
    close_stream(iso, id);
    Ok(PhpValue::Bool(existed))
}

pub fn write_stream(iso: &mut RequestIsolate, id: ResourceId, data: &[u8]) -> Option<usize> {
    let kind_is_output = matches!(stream_mut(iso, id)?.kind, StreamKind::Output);
    if kind_is_output {
        iso.output.write_bytes(data);
        return Some(data.len());
    }
    let user_obj = stream_mut(iso, id).and_then(|s| match &s.kind {
        StreamKind::User { object } => Some(*object),
        _ => None,
    });
    if let Some(object) = user_obj {
        let v = iso
            .call_method(object, "stream_write", vec![bytes_val(data)])
            .ok()?;
        return Some(v.to_int() as usize);
    }
    let s = stream_mut(iso, id)?;
    match &mut s.kind {
        StreamKind::File(f) => {
            f.stream_position().ok()?;
            f.get_mut().write_all(data).ok()?;
            Some(data.len())
        }
        StreamKind::Memory { buf, pos } => {
            let end = *pos + data.len();
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[*pos..end].copy_from_slice(data);
            *pos = end;
            Some(data.len())
        }
        StreamKind::Tcp(t) => {
            t.get_mut().write_all(data).ok()?;
            Some(data.len())
        }
        StreamKind::Stderr => {
            let msg = String::from_utf8_lossy(data).into_owned();
            iso.record_diagnostic(msg);
            Some(data.len())
        }
        _ => None,
    }
}

fn fwrite(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fwrite"));
    };
    let bytes = arg_bytes(iso, ctx, 1)?;
    let data = match ctx.arg(2) {
        Some(PhpValue::Int(n)) => &bytes[..bytes.len().min((*n).max(0) as usize)],
        _ => bytes.as_ref(),
    };
    iso.check_budget(data.len().saturating_mul(2))?;
    Ok(write_stream(iso, id, data)
        .map(|n| PhpValue::Int(n as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

/// Reads up to `max` bytes; `line` stops after a newline.
fn read_stream(
    iso: &mut RequestIsolate,
    id: ResourceId,
    max: usize,
    line: bool,
) -> Option<Vec<u8>> {
    let max = max.min(iso.remaining_memory() / 8);
    if max == 0 {
        return None;
    }
    let user_obj = stream_mut(iso, id).and_then(|s| match &s.kind {
        StreamKind::User { object } => Some(*object),
        _ => None,
    });
    if let Some(object) = user_obj {
        let n = PhpValue::Int(max as i64);
        let v = iso.call_method(object, "stream_read", vec![n]).ok()?;
        let bytes = iso.to_bytes_string(&v).ok()?.into_bytes();
        return Some(if line {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(i) => bytes[..=i].to_vec(),
                None => bytes,
            }
        } else {
            bytes
        });
    }
    let body = std::sync::Arc::clone(&iso.raw_body);
    let s = stream_mut(iso, id)?;
    let mut out = Vec::new();
    match &mut s.kind {
        StreamKind::File(f) => {
            if line {
                let mut buf = Vec::new();
                let mut limited = f.take(max as u64);
                limited.read_until(b'\n', &mut buf).ok()?;
                out = buf;
            } else {
                let mut buf = vec![0u8; max.min(8 * 1024 * 1024)];
                let n = f.read(&mut buf).ok()?;
                buf.truncate(n);
                out = buf;
            }
        }
        StreamKind::Tcp(t) => {
            if line {
                let mut limited = t.take(max as u64);
                limited.read_until(b'\n', &mut out).ok()?;
            } else {
                let mut buf = vec![0u8; max.min(1024 * 1024)];
                let n = t.read(&mut buf).ok()?;
                buf.truncate(n);
                out = buf;
            }
        }
        StreamKind::Memory { buf, pos } => {
            let avail = &buf[(*pos).min(buf.len())..];
            let mut n = avail.len().min(max);
            if line && let Some(nl) = avail[..n].iter().position(|&b| b == b'\n') {
                n = nl + 1;
            }
            out.extend_from_slice(&avail[..n]);
            *pos += n;
        }
        StreamKind::Input { pos } => {
            let avail = &body[(*pos).min(body.len())..];
            let mut n = avail.len().min(max);
            if line && let Some(nl) = avail[..n].iter().position(|&b| b == b'\n') {
                n = nl + 1;
            }
            out.extend_from_slice(&avail[..n]);
            *pos += n;
        }
        _ => return None,
    }
    if out.is_empty() && max > 0 {
        s.eof = true;
    }
    Some(out)
}

/// Remaining bytes from the current stream position, for `PDO::PARAM_LOB` and similar.
pub(crate) fn remaining_stream_bytes(iso: &mut RequestIsolate, id: ResourceId) -> Vec<u8> {
    read_all(iso, id)
}

fn read_all(iso: &mut RequestIsolate, id: ResourceId) -> Vec<u8> {
    let mut all = Vec::new();
    let limit = iso.remaining_memory() / 8;
    while let Some(chunk) = read_stream(
        iso,
        id,
        (1 << 20).min(limit.saturating_sub(all.len())),
        false,
    ) {
        if chunk.is_empty() {
            break;
        }
        all.extend_from_slice(&chunk);
        if all.len() > iso.limits.max_memory_bytes {
            break;
        }
    }
    all
}

fn fread(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fread"));
    };
    let n = arg_int(ctx, 1, 0).max(0) as usize;
    Ok(read_stream(iso, id, n, false)
        .map(|b| bytes_val(&b))
        .unwrap_or(PhpValue::Bool(false)))
}

fn fgets(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fgets"));
    };
    let max = match ctx.arg(1) {
        None | Some(PhpValue::Null) => usize::MAX,
        Some(v) => (v.to_int().max(1) - 1) as usize,
    };
    match read_stream(iso, id, max, true) {
        Some(b) if !b.is_empty() => Ok(bytes_val(&b)),
        _ => Ok(PhpValue::Bool(false)),
    }
}

fn fgetc(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fgetc"));
    };
    match read_stream(iso, id, 1, false) {
        Some(b) if !b.is_empty() => Ok(bytes_val(&b)),
        _ => Ok(PhpValue::Bool(false)),
    }
}

fn feof(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "feof"));
    };
    let user_obj = stream_mut(iso, id).and_then(|s| match &s.kind {
        StreamKind::User { object } => Some(*object),
        _ => None,
    });
    if let Some(obj) = user_obj
        && let Ok(v) = iso.call_method(obj, "stream_eof", vec![])
    {
        return Ok(PhpValue::Bool(v.is_truthy()));
    }
    let body_len = iso.raw_body.len();
    let Some(s) = stream_mut(iso, id) else {
        return Ok(PhpValue::Bool(true));
    };
    Ok(PhpValue::Bool(match &mut s.kind {
        StreamKind::Memory { buf, pos } => *pos >= buf.len(),
        StreamKind::Input { pos } => *pos >= body_len,
        StreamKind::File(f) => f.fill_buf().map(|b| b.is_empty()).unwrap_or(true),
        _ => s.eof,
    }))
}

fn fflush(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let success = match res_id(ctx, 0)
        .and_then(|id| stream_mut(iso, id))
        .map(|s| &mut s.kind)
    {
        Some(StreamKind::File(f)) => f.get_mut().flush().is_ok(),
        Some(StreamKind::Tcp(t)) => t.get_mut().flush().is_ok(),
        Some(StreamKind::Memory { .. }) => true,
        _ => false,
    };
    Ok(PhpValue::Bool(success))
}

fn ftell(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "ftell"));
    };
    Ok(match stream_mut(iso, id).map(|s| &mut s.kind) {
        Some(StreamKind::File(f)) => f
            .stream_position()
            .map(|p| PhpValue::Int(p as i64))
            .unwrap_or(PhpValue::Bool(false)),
        Some(StreamKind::Memory { pos, .. }) | Some(StreamKind::Input { pos }) => {
            PhpValue::Int(*pos as i64)
        }
        _ => PhpValue::Bool(false),
    })
}

fn fseek(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fseek"));
    };
    let off = arg_int(ctx, 1, 0);
    let whence = arg_int(ctx, 2, 0);
    let ok = match stream_mut(iso, id).map(|s| &mut s.kind) {
        Some(StreamKind::File(f)) => {
            let sf = match whence {
                1 => SeekFrom::Current(off),
                2 => SeekFrom::End(off),
                _ => SeekFrom::Start(off.max(0) as u64),
            };
            f.seek(sf).is_ok()
        }
        Some(StreamKind::Memory { buf, pos }) => {
            let base = match whence {
                1 => *pos as i64,
                2 => buf.len() as i64,
                _ => 0,
            };
            let np = base + off;
            if np >= 0 {
                *pos = np as usize;
                true
            } else {
                false
            }
        }
        _ => false,
    };
    if ok && let Some(s) = stream_mut(iso, id) {
        s.eof = false;
    }
    Ok(PhpValue::Int(if ok { 0 } else { -1 }))
}

fn rewind(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "rewind"));
    };
    if let Some(s) = stream_mut(iso, id) {
        s.eof = false;
        match &mut s.kind {
            StreamKind::File(f) => {
                return Ok(PhpValue::Bool(f.rewind().is_ok()));
            }
            StreamKind::Memory { pos, .. }
            | StreamKind::Input { pos }
            | StreamKind::Dir { pos, .. } => *pos = 0,
            _ => return Ok(PhpValue::Bool(false)),
        }
    } else {
        return Ok(PhpValue::Bool(false));
    }
    Ok(PhpValue::Bool(true))
}

fn ftruncate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "ftruncate"));
    };
    let size = arg_int(ctx, 1, 0).max(0) as usize;
    if let Some(Stream {
        kind: StreamKind::Memory { buf, .. },
        ..
    }) = iso.resources.get_downcast::<Stream>(id)
    {
        iso.check_budget(size.saturating_sub(buf.capacity()))?;
    }
    Ok(PhpValue::Bool(
        match stream_mut(iso, id).map(|s| &mut s.kind) {
            Some(StreamKind::File(f)) => f.get_mut().set_len(size as u64).is_ok(),
            Some(StreamKind::Memory { buf, .. }) => {
                buf.resize(size, 0);
                true
            }
            _ => false,
        },
    ))
}

fn recorded_mode(uri: &str, mode: &str) -> String {
    let text = if mode.is_empty() || mode.contains('b') || mode.contains('t') {
        mode.to_string()
    } else {
        format!("{mode}b")
    };
    if uri == "php://temp" || uri.starts_with("php://temp/") {
        let suffix = if text.ends_with('t') { "t" } else { "b" };
        let base = text.trim_end_matches(['b', 't']);
        if matches!(base, "r+" | "w" | "w+") {
            return format!("w+{suffix}");
        }
    }
    text
}

fn stream_get_meta_data(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "stream_get_meta_data"));
    };
    let Some(stream) = iso.resources.get_downcast::<Stream>(id) else {
        return Err(bad_resource(iso, "stream_get_meta_data"));
    };
    if matches!(stream.kind, StreamKind::Context(_)) {
        return Err(bad_resource(iso, "stream_get_meta_data"));
    }
    let uri = stream.uri.clone();
    let mode = stream.mode.clone();
    let eof = stream.eof;
    let (stream_type, seekable) = match &stream.kind {
        StreamKind::Memory { .. } if uri == "php://temp" || uri.starts_with("php://temp/") => {
            ("TEMP", true)
        }
        StreamKind::Memory { .. } => ("MEMORY", true),
        StreamKind::Output => ("Output", false),
        StreamKind::Stderr => ("STDIO", false),
        StreamKind::Input { .. } => ("Input", true),
        StreamKind::File(_) => ("STDIO", true),
        StreamKind::Dir { .. } => ("dir", true),
        StreamKind::Tcp(_) => ("tcp_socket", false),
        StreamKind::User { .. } => ("user-space", true),
        StreamKind::Context(_) => unreachable!(),
    };
    let wrapper_type = if uri.starts_with("php://") {
        "PHP"
    } else if uri.starts_with("http://") || uri.starts_with("https://") {
        "http"
    } else if matches!(stream.kind, StreamKind::Tcp(_)) {
        "tcp_socket"
    } else {
        "plainfile"
    };
    let mut out = PhpArray::new();
    // PHP's php://temp metadata omits the transport flags.
    if stream_type != "TEMP" {
        out.insert("timed_out", PhpValue::Bool(false));
        out.insert("blocked", PhpValue::Bool(true));
        out.insert("eof", PhpValue::Bool(eof));
    }
    out.insert("wrapper_type", str_val(wrapper_type));
    out.insert("stream_type", str_val(stream_type));
    out.insert("mode", str_val(&mode));
    out.insert("unread_bytes", PhpValue::Int(0));
    out.insert("seekable", PhpValue::Bool(seekable));
    out.insert("uri", str_val(&uri));
    Ok(arr_val(out))
}

fn stream_get_contents(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "stream_get_contents"));
    };
    match ctx.arg(2) {
        Some(v) if !v.is_null() && v.to_int() >= 0 => {
            let off = v.to_int();
            let ok = match stream_mut(iso, id).map(|s| &mut s.kind) {
                Some(StreamKind::File(f)) => f.seek(SeekFrom::Start(off as u64)).is_ok(),
                Some(StreamKind::Memory { pos, .. }) | Some(StreamKind::Input { pos }) => {
                    *pos = off as usize;
                    true
                }
                _ => false,
            };
            if ok && let Some(s) = stream_mut(iso, id) {
                s.eof = false;
            }
        }
        _ => {}
    }
    let data = match ctx.arg(1) {
        Some(v) if !v.is_null() && v.to_int() >= 0 => {
            read_stream(iso, id, v.to_int() as usize, false).unwrap_or_default()
        }
        _ => read_all(iso, id),
    };
    Ok(bytes_val(&data))
}

fn fpassthru(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fpassthru"));
    };
    let data = read_all(iso, id);
    iso.output.write_bytes(&data);
    Ok(PhpValue::Int(data.len() as i64))
}

fn flock(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (ok, blocked) = lock_stream(iso, ctx.arg_or_null(0), arg_int(ctx, 1, 0));
    ctx.set_out_arg(2, PhpValue::Int(i64::from(blocked)));
    Ok(PhpValue::Bool(ok))
}

/// Poll even for blocking locks so a PHP request cannot outlive its deadline.
pub(crate) fn lock_stream(iso: &RequestIsolate, handle: PhpValue, flags: i64) -> (bool, bool) {
    use rustix::fs::FlockOperation;
    let PhpValue::Resource(id) = handle else {
        return (false, false);
    };
    let Some(StreamKind::File(file)) = iso.resources.get_downcast::<Stream>(id).map(|s| &s.kind)
    else {
        return (false, false);
    };
    let operation = match flags & !4 {
        1 => FlockOperation::NonBlockingLockShared,
        2 => FlockOperation::NonBlockingLockExclusive,
        3 => FlockOperation::Unlock,
        _ => return (false, false),
    };
    loop {
        match rustix::fs::flock(file.get_ref(), operation) {
            Ok(()) => return (true, false),
            Err(rustix::io::Errno::WOULDBLOCK) => {}
            Err(_) => return (false, false),
        }
        if flags & 4 != 0
            || iso
                .limits
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed)
            || iso
                .limits
                .deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
        {
            return (false, true);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

// ----- CSV -----

pub fn csv_line(fields: &[Vec<u8>], sep: u8, enc: u8, eol: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(sep);
        }
        let needs = f.iter().any(|&c| {
            c == sep
                || c == enc
                || c == b'\n'
                || c == b'\r'
                || c == b'\t'
                || c == b' '
                || c == b'\\'
        });
        if needs {
            out.push(enc);
            for &c in f {
                if c == enc {
                    out.push(enc);
                }
                out.push(c);
            }
            out.push(enc);
        } else {
            out.extend_from_slice(f);
        }
    }
    out.extend_from_slice(eol);
    out
}

pub fn parse_csv_line(line: &[u8], sep: u8, enc: u8) -> Vec<Vec<u8>> {
    let mut fields = Vec::new();
    let mut cur = Vec::new();
    let mut i = 0;
    let mut quoted = false;
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    while i < line.len() {
        let c = line[i];
        if quoted {
            if c == enc {
                if line.get(i + 1) == Some(&enc) {
                    cur.push(enc);
                    i += 1;
                } else {
                    quoted = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == enc && cur.iter().all(u8::is_ascii_whitespace) {
            cur.clear();
            quoted = true;
        } else if c == sep {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        i += 1;
    }
    fields.push(cur);
    fields
}

fn csv_opts(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    start: usize,
) -> Result<(u8, u8), VmSignal> {
    let sep = match ctx.arg(start) {
        Some(PhpValue::String(s)) if !s.is_empty() => s.as_bytes()[0],
        _ => b',',
    };
    let enc = match ctx.arg(start + 1) {
        Some(PhpValue::String(s)) if !s.is_empty() => s.as_bytes()[0],
        _ => b'"',
    };
    let _ = iso;
    Ok((sep, enc))
}

fn fputcsv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fputcsv"));
    };
    let fields = crate::arg_array(iso, ctx, 1, "fputcsv")?;
    let (sep, enc) = csv_opts(iso, ctx, 2)?;
    let eol = match ctx.arg(5) {
        Some(PhpValue::String(s)) => s.as_bytes().to_vec(),
        _ => b"\n".to_vec(),
    };
    let mut cols = Vec::new();
    for v in fields.values() {
        cols.push(iso.to_bytes_string(v)?.into_bytes());
    }
    let line = csv_line(&cols, sep, enc, &eol);
    iso.check_budget(line.len().saturating_mul(2))?;
    Ok(write_stream(iso, id, &line)
        .map(|n| PhpValue::Int(n as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

fn fgetcsv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "fgetcsv"));
    };
    let (sep, enc) = csv_opts(iso, ctx, 2)?;
    let mut line = match read_stream(iso, id, usize::MAX, true) {
        Some(b) if !b.is_empty() => b,
        _ => return Ok(PhpValue::Bool(false)),
    };
    // Quoted fields may span lines.
    while line.iter().filter(|&&c| c == enc).count() % 2 == 1 {
        match read_stream(iso, id, usize::MAX, true) {
            Some(more) if !more.is_empty() => line.extend_from_slice(&more),
            _ => break,
        }
    }
    if line == b"\n" || line == b"\r\n" {
        return Ok(arr_val(PhpArray::from_vec(vec![PhpValue::Null])));
    }
    Ok(arr_val(PhpArray::from_vec(
        parse_csv_line(&line, sep, enc)
            .iter()
            .map(|f| bytes_val(f))
            .collect(),
    )))
}

fn str_getcsv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_bytes(iso, ctx, 0)?;
    let (sep, enc) = csv_opts(iso, ctx, 1)?;
    Ok(arr_val(PhpArray::from_vec(
        parse_csv_line(&s, sep, enc)
            .iter()
            .map(|f| bytes_val(f))
            .collect(),
    )))
}

// ----- directory & file management -----

fn unlink(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(value) = wrapper_operation(iso, &raw, "unlink", Vec::new())? {
        return Ok(PhpValue::Bool(value.to_bool()));
    }
    let Some(p) = checked(iso, "unlink", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_remove_file(&p) {
        Ok(()) => Ok(PhpValue::Bool(true)),
        Err(e) => {
            iso.warn(&format!(
                "unlink({raw}): {}",
                if e.kind() == std::io::ErrorKind::NotFound {
                    "No such file or directory".to_string()
                } else {
                    e.to_string()
                }
            ))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn umask(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let previous = iso.sandbox.creation_umask;
    if let Some(value) = ctx.arg(0).filter(|value| !matches!(value, PhpValue::Null)) {
        iso.sandbox.creation_umask = value.to_int() as u32 & 0o777;
    }
    Ok(PhpValue::Int(previous as i64))
}

fn mkdir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let recursive = arg_bool(ctx, 2, false);
    let mode = arg_int(ctx, 1, 0o777) as u32;
    if let Some(value) = wrapper_operation(
        iso,
        &raw,
        "mkdir",
        vec![
            PhpValue::Int(mode as i64),
            PhpValue::Int(8 | i64::from(recursive)),
        ],
    )? {
        return Ok(PhpValue::Bool(value.to_bool()));
    }
    let Some(p) = checked(iso, "mkdir", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    let r = iso.sandbox.fs_create_dir_mode(&p, recursive, mode);
    match r {
        Ok(()) => Ok(PhpValue::Bool(true)),
        Err(e) => {
            let reason = match e.kind() {
                std::io::ErrorKind::AlreadyExists => "File exists".to_string(),
                std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                _ => e.to_string(),
            };
            iso.warn(&format!("mkdir(): {reason}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn rmdir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    if let Some(value) = wrapper_operation(iso, &raw, "rmdir", vec![PhpValue::Int(8)])? {
        return Ok(PhpValue::Bool(value.to_bool()));
    }
    let Some(p) = checked(iso, "rmdir", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_remove_dir(&p) {
        Ok(()) => Ok(PhpValue::Bool(true)),
        Err(e) => {
            iso.warn(&format!("rmdir({raw}): {e}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn two_paths(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    fname: &str,
) -> Result<Option<(PathBuf, PathBuf)>, VmSignal> {
    let a = arg_str(iso, ctx, 0)?;
    let b = arg_str(iso, ctx, 1)?;
    let Some(pa) = checked(iso, fname, &a)? else {
        return Ok(None);
    };
    let Some(pb) = checked(iso, fname, &b)? else {
        return Ok(None);
    };
    Ok(Some((pa, pb)))
}

fn rename(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let source = arg_str(iso, ctx, 0)?;
    let destination = arg_str(iso, ctx, 1)?;
    if let Some(class) = registered_wrapper_class(iso, &source) {
        if registered_wrapper_class(iso, &destination).as_deref() != Some(class.as_str()) {
            iso.warn("rename(): Cannot rename across different stream wrappers")?;
            return Ok(PhpValue::Bool(false));
        }
        return Ok(PhpValue::Bool(
            wrapper_operation(iso, &source, "rename", vec![str_val(destination)])?
                .is_some_and(|value| value.to_bool()),
        ));
    }
    let Some((a, b)) = two_paths(iso, ctx, "rename")? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_rename(&a, &b) {
        Ok(()) => Ok(PhpValue::Bool(true)),
        Err(e) => {
            iso.warn(&format!("rename({},{}): {e}", a.display(), b.display()))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn copy(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some((a, b)) = two_paths(iso, ctx, "copy")? else {
        return Ok(PhpValue::Bool(false));
    };
    match iso.sandbox.fs_copy(&a, &b) {
        Ok(_) => Ok(PhpValue::Bool(true)),
        Err(e) => {
            iso.warn(&format!(
                "copy({}): Failed to open stream: {e}",
                a.display()
            ))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn touch(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let times = match ctx.arg(1) {
        Some(modified) => vec![modified.clone(), ctx.arg(2).unwrap_or(modified).clone()],
        None => Vec::new(),
    };
    if let Some(value) = wrapper_operation(
        iso,
        &raw,
        "stream_metadata",
        vec![
            PhpValue::Int(1),
            PhpValue::from_array(PhpArray::from_vec(times)),
        ],
    )? {
        return Ok(PhpValue::Bool(value.to_bool()));
    }
    let Some(p) = checked(iso, "touch", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    let r = iso
        .sandbox
        .fs_open(
            &p,
            iso.sandbox
                .file_creation_options()
                .create(true)
                .append(true),
        )
        .and_then(|f| f.set_modified(std::time::SystemTime::now()));
    Ok(PhpValue::Bool(r.is_ok()))
}

fn chmod(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let mode = arg_int(ctx, 1, 0o644) as u32;
    if let Some(value) = wrapper_operation(
        iso,
        &raw,
        "stream_metadata",
        vec![PhpValue::Int(6), PhpValue::Int(mode as i64)],
    )? {
        return Ok(PhpValue::Bool(value.to_bool()));
    }
    let Some(p) = checked(iso, "chmod", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    use std::os::unix::fs::PermissionsExt;
    Ok(PhpValue::Bool(
        iso.sandbox
            .fs_set_permissions(&p, fs::Permissions::from_mode(mode & 0o777))
            .is_ok(),
    ))
}

fn list_dir(iso: &RequestIsolate, p: &Path) -> std::io::Result<Vec<String>> {
    let mut names: Vec<String> = iso
        .sandbox
        .fs_read_dir(p)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.push(".".into());
    names.push("..".into());
    Ok(names)
}

fn scandir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let order = arg_int(ctx, 1, 0);
    let Some(p) = checked(iso, "scandir", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match list_dir(iso, &p) {
        Ok(mut names) => {
            names.sort();
            if order == 1 {
                names.reverse();
            }
            Ok(arr_val(PhpArray::from_vec(
                names.into_iter().map(str_val).collect(),
            )))
        }
        Err(e) => {
            iso.warn(&format!("scandir({raw}): Failed to open directory: {e}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

/// Shell wildcard match (`*`, `?`, `[...]`).
pub fn wildcard_match(pat: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let (mut star_p, mut star_n) = (None, 0);
    while n < name.len() {
        if p < pat.len() {
            match pat[p] {
                b'*' => {
                    star_p = Some(p);
                    star_n = n;
                    p += 1;
                    continue;
                }
                b'?' => {
                    p += 1;
                    n += 1;
                    continue;
                }
                b'[' => {
                    if let Some(close) = pat[p + 1..]
                        .iter()
                        .position(|&c| c == b']')
                        .map(|x| x + p + 1)
                    {
                        let set = &pat[p + 1..close];
                        let (neg, set) = match set.first() {
                            Some(b'!') | Some(b'^') => (true, &set[1..]),
                            _ => (false, set),
                        };
                        let mut hit = false;
                        let mut i = 0;
                        while i < set.len() {
                            if i + 2 < set.len() && set[i + 1] == b'-' {
                                hit |= (set[i]..=set[i + 2]).contains(&name[n]);
                                i += 3;
                            } else {
                                hit |= set[i] == name[n];
                                i += 1;
                            }
                        }
                        if hit != neg {
                            p = close + 1;
                            n += 1;
                            continue;
                        }
                    } else if name[n] == b'[' {
                        p += 1;
                        n += 1;
                        continue;
                    }
                }
                c if c == name[n] => {
                    p += 1;
                    n += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star_p {
            Some(sp) => {
                p = sp + 1;
                star_n += 1;
                n = star_n;
            }
            None => return false,
        }
    }
    pat[p..].iter().all(|&c| c == b'*')
}

fn expand_braces(pat: &str) -> Vec<String> {
    if let (Some(open), Some(close)) = (pat.find('{'), pat.find('}'))
        && open < close
    {
        let (pre, rest) = pat.split_at(open);
        let inner = &rest[1..close - open];
        let post = &rest[close - open + 1..];
        return inner
            .split(',')
            .flat_map(|alt| expand_braces(&format!("{pre}{alt}{post}")))
            .collect();
    }
    vec![pat.to_string()]
}

fn glob(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, 0);
    let patterns = if flags & 1024 != 0 {
        expand_braces(&raw)
    } else {
        vec![raw.clone()]
    };
    let mut results = Vec::new();
    for pattern in patterns {
        let abs = absolute_plain(iso, &pattern);
        let mut bases: Vec<PathBuf> = vec![if abs.is_absolute() {
            PathBuf::from("/")
        } else {
            PathBuf::new()
        }];
        for comp in abs.components().skip(1) {
            let part = comp.as_os_str().to_string_lossy().into_owned();
            let mut next = Vec::new();
            for b in &bases {
                if part.contains(['*', '?', '[']) {
                    if checked_quiet(iso, &b.to_string_lossy()).is_none() {
                        continue;
                    }
                    if let Ok(rd) = iso.sandbox.fs_read_dir(b) {
                        let mut names: Vec<String> = rd
                            .filter_map(|e| e.ok())
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect();
                        if flags & 4 == 0 {
                            names.sort();
                        }
                        for n in names {
                            if (!n.starts_with('.') || part.starts_with('.'))
                                && wildcard_match(part.as_bytes(), n.as_bytes())
                            {
                                next.push(b.join(&n));
                            }
                        }
                    }
                } else {
                    next.push(b.join(&part));
                }
            }
            bases = next;
        }
        for b in bases {
            if b.exists() && checked_quiet(iso, &b.to_string_lossy()).is_some() {
                if flags & 8192 != 0 && !b.is_dir() {
                    continue;
                }
                let mut s = b.to_string_lossy().into_owned();
                if !Path::new(&raw).is_absolute()
                    && let Ok(rel) = b.strip_prefix(&iso.cwd)
                {
                    s = rel.to_string_lossy().into_owned();
                }
                if flags & 2 != 0 && b.is_dir() {
                    s.push('/');
                }
                results.push(str_val(s));
            }
        }
    }
    if results.is_empty() && flags & 16 != 0 {
        results.push(str_val(raw));
    }
    Ok(arr_val(PhpArray::from_vec(results)))
}

fn opendir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let Some(p) = checked(iso, "opendir", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    match list_dir(iso, &p) {
        Ok(entries) => Ok(PhpValue::Resource(iso.resources.insert(Stream {
            kind: StreamKind::Dir { entries, pos: 0 },
            eof: false,
            uri: raw,
            mode: "rb".into(),
        }))),
        Err(e) => {
            iso.warn(&format!("opendir({raw}): Failed to open directory: {e}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn readdir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = res_id(ctx, 0) else {
        return Err(bad_resource(iso, "readdir"));
    };
    if let Some(Stream {
        kind: StreamKind::Dir { entries, pos },
        ..
    }) = stream_mut(iso, id)
        && let Some(e) = entries.get(*pos).cloned()
    {
        *pos += 1;
        return Ok(str_val(e));
    }
    Ok(PhpValue::Bool(false))
}

fn realpath(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    Ok(realpath_value(iso, &raw))
}

pub(crate) fn realpath_value(iso: &RequestIsolate, raw: &str) -> PhpValue {
    if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        return PhpValue::Bool(false);
    }
    // PHP `realpath('')` and `realpath('.')` both mean the cwd. Empty strings
    // are rejected by checked_quiet for file_exists/stat, so map them here.
    let effective = if raw.is_empty() { "." } else { raw };
    let abs = absolute_plain(iso, effective);
    match (abs.canonicalize(), checked_quiet(iso, effective)) {
        (Ok(p), Some(_)) => str_val(p.to_string_lossy()),
        _ => PhpValue::Bool(false),
    }
}

pub fn php_basename(path: &str, suffix: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or("");
    let base = if trimmed.is_empty() && path.starts_with('/') {
        ""
    } else {
        base
    };
    if !suffix.is_empty() && base.len() > suffix.len() && base.ends_with(suffix) {
        base[..base.len() - suffix.len()].to_string()
    } else {
        base.to_string()
    }
}

pub fn php_dirname(path: &str, levels: usize) -> String {
    let mut cur = path.to_string();
    for _ in 0..levels.max(1) {
        let trimmed = cur.trim_end_matches('/');
        if trimmed.is_empty() {
            return if path.starts_with('/') {
                "/".into()
            } else {
                ".".into()
            };
        }
        cur = match trimmed.rfind('/') {
            Some(0) => "/".into(),
            Some(i) => trimmed[..i].trim_end_matches('/').to_string(),
            None => ".".into(),
        };
        if cur.is_empty() {
            cur = "/".into();
        }
    }
    cur
}

fn basename(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let p = arg_str(iso, ctx, 0)?;
    let suffix = arg_str(iso, ctx, 1)?;
    Ok(str_val(php_basename(&p, &suffix)))
}

fn dirname(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let p = arg_str(iso, ctx, 0)?;
    Ok(str_val(php_dirname(&p, arg_int(ctx, 1, 1).max(1) as usize)))
}

fn pathinfo(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let p = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, 15);
    let base = php_basename(&p, "");
    let mut out = PhpArray::new();
    if flags & 1 != 0 && p.contains('/') {
        out.insert("dirname", str_val(php_dirname(&p, 1)));
    } else if flags & 1 != 0 {
        out.insert("dirname", str_val("."));
    }
    if flags & 2 != 0 {
        out.insert("basename", str_val(&base));
    }
    let dot = base.rfind('.');
    if flags & 4 != 0
        && let Some(d) = dot
    {
        out.insert("extension", str_val(&base[d + 1..]));
    }
    if flags & 8 != 0 {
        out.insert(
            "filename",
            str_val(dot.map(|d| &base[..d]).unwrap_or(&base)),
        );
    }
    if flags != 15 {
        return Ok(out.values().next().cloned().unwrap_or(str_val("")));
    }
    Ok(arr_val(out))
}

fn fnmatch(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let pat = arg_bytes(iso, ctx, 0)?;
    let name = arg_bytes(iso, ctx, 1)?;
    Ok(PhpValue::Bool(wildcard_match(&pat, &name)))
}

fn tempnam(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let dir = arg_str(iso, ctx, 0)?;
    let prefix: String = arg_str(iso, ctx, 1)?.chars().take(63).collect();
    if prefix.contains(['/', '\\']) || prefix == "." || prefix == ".." {
        return Err(iso.throw_error(
            "ValueError",
            "tempnam(): prefix must be a filename component",
        ));
    }
    let dir = if dir.is_empty() {
        std::env::temp_dir().to_string_lossy().into_owned()
    } else {
        dir
    };
    let Some(d) = checked(iso, "tempnam", &dir)? else {
        return Ok(PhpValue::Bool(false));
    };
    for _ in 0..16 {
        let p = d.join(format!("{prefix}{:06x}", rand::random::<u32>() & 0xff_ffff));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use phc_vm::filesystem::OpenOptionsExt;
            options.mode(0o600);
        }
        if iso.sandbox.fs_open(&p, &options).is_ok() {
            return Ok(str_val(p.to_string_lossy()));
        }
    }
    Ok(PhpValue::Bool(false))
}

fn tmpfile(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Resource(iso.resources.insert(Stream {
        kind: StreamKind::Memory {
            buf: Vec::new(),
            pos: 0,
        },
        eof: false,
        uri: "php://temp".into(),
        mode: "r+b".into(),
    })))
}

fn sys_get_temp_dir(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(
        std::env::temp_dir().to_string_lossy().trim_end_matches('/'),
    ))
}

fn getcwd(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(iso.cwd.to_string_lossy()))
}

fn chdir(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let Some(p) = checked(iso, "chdir", &raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    if iso.sandbox.fs_metadata(&p).is_ok_and(|m| m.is_dir()) {
        iso.cwd = p;
        Ok(PhpValue::Bool(true))
    } else {
        iso.warn("chdir(): No such file or directory (errno 2)")?;
        Ok(PhpValue::Bool(false))
    }
}

fn is_uploaded_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    let p = PathBuf::from(&raw);
    Ok(PhpValue::Bool(
        iso.ext_state.get_mut::<UploadedFiles>().paths.contains(&p),
    ))
}

fn move_uploaded_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let from = PathBuf::from(arg_str(iso, ctx, 0)?);
    if !iso
        .ext_state
        .get_mut::<UploadedFiles>()
        .paths
        .contains(&from)
    {
        return Ok(PhpValue::Bool(false));
    }
    let to_raw = arg_str(iso, ctx, 1)?;
    let Some(to) = checked(iso, "move_uploaded_file", &to_raw)? else {
        return Ok(PhpValue::Bool(false));
    };
    let ok = iso.sandbox.fs_copy(&from, &to).is_ok();
    if ok {
        iso.ext_state.get_mut::<UploadedFiles>().paths.remove(&from);
    }
    Ok(PhpValue::Bool(ok))
}

// ----- environment -----

pub fn env_lookup(iso: &RequestIsolate, name: &str) -> Option<String> {
    if let Some(v) = iso.sandbox.env_overrides.get(name) {
        return Some(v.clone());
    }
    let allowed = match &iso.sandbox.env_allowlist {
        None => true,
        Some(list) => list
            .iter()
            .any(|p| p == name || (p.ends_with('*') && name.starts_with(p.trim_end_matches('*')))),
    };
    if allowed {
        std::env::var(name).ok()
    } else {
        None
    }
}

fn getenv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    match ctx.arg(0) {
        None | Some(PhpValue::Null) => {
            let mut out = PhpArray::new();
            for (k, _) in std::env::vars() {
                if let Some(v) = env_lookup(iso, &k) {
                    out.insert(ArrayKey::Str(k.as_str().into()), str_val(v));
                }
            }
            for (k, v) in &iso.sandbox.env_overrides {
                out.insert(ArrayKey::Str(k.as_str().into()), str_val(v));
            }
            Ok(arr_val(out))
        }
        Some(_) => {
            let name = arg_str(iso, ctx, 0)?;
            Ok(env_lookup(iso, &name)
                .map(str_val)
                .unwrap_or(PhpValue::Bool(false)))
        }
    }
}

/// Request-local only: never mutates the host process environment.
fn putenv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?;
    match s.split_once('=') {
        Some((k, v)) => {
            iso.sandbox
                .env_overrides
                .insert(k.to_string(), v.to_string());
        }
        None => {
            iso.sandbox.env_overrides.shift_remove(&s);
        }
    }
    Ok(PhpValue::Bool(true))
}

fn error_log(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let msg = arg_str(iso, ctx, 0)?;
    let ty = arg_int(ctx, 1, 0);
    if ty == 3 {
        let dest = arg_str(iso, ctx, 2)?;
        let Some(p) = checked(iso, "error_log", &dest)? else {
            return Ok(PhpValue::Bool(false));
        };
        let r = iso
            .sandbox
            .fs_open(
                &p,
                iso.sandbox
                    .file_creation_options()
                    .create(true)
                    .append(true),
            )
            .and_then(|mut f| f.write_all(msg.as_bytes()));
        return Ok(PhpValue::Bool(r.is_ok()));
    }
    if let Some(dest) = iso
        .ini_get("error_log")
        .map(str::to_string)
        .filter(|d| !d.is_empty())
        && let Ok(Some(p)) = checked(iso, "error_log", &dest)
    {
        let line = format!(
            "[{}] {msg}\n",
            crate::date::format_date(
                "d-M-Y H:i:s e",
                crate::date::now_ts().0,
                0,
                crate::date::Zone::parse("UTC").unwrap_or(crate::date::Zone::Fixed(0))
            )
        );
        let result = iso
            .sandbox
            .fs_open(
                &p,
                iso.sandbox
                    .file_creation_options()
                    .create(true)
                    .append(true),
            )
            .and_then(|mut f| f.write_all(line.as_bytes()));
        return Ok(PhpValue::Bool(result.is_ok()));
    }
    iso.record_diagnostic(format!("error_log: {msg}"));
    Ok(PhpValue::Bool(true))
}

fn get_resource_type(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(match res_id(ctx, 0).and_then(|id| iso.resources.get(id)) {
        Some(r) => str_val(r.resource_type()),
        None => str_val("Unknown"),
    })
}

fn get_resource_id(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use slotmap::Key;
    Ok(PhpValue::Int(
        res_id(ctx, 0)
            .map(|id| (id.data().as_ffi() & 0xffff_ffff) as i64)
            .unwrap_or(0),
    ))
}

fn stream_context_create(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let opts = match ctx.arg(0) {
        Some(PhpValue::Array(a)) => (**a).clone(),
        _ => PhpArray::new(),
    };
    Ok(PhpValue::Resource(iso.resources.insert(Stream {
        kind: StreamKind::Context(opts),
        eof: false,
        uri: String::new(),
        mode: String::new(),
    })))
}

// File metadata is always fetched on demand. PHC has no PHP stat cache.
fn clearstatcache(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Null)
}
