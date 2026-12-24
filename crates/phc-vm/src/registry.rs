#![forbid(unsafe_code)]

use crate::eval::{RequestIsolate, VmError, VmSignal};
use indexmap::IndexMap;
use phc_syntax::{
    Attribute, Expr, MethodDecl, Param, Program, PropertyDecl, Stmt, parse_php_source,
};
use phc_value::{ObjectId, PhpValue};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Name-resolution context of a PHP source file (or braced namespace block).
#[derive(Debug, Clone, Default)]
pub struct FileCtx {
    pub eval_source: bool,
    pub file_path: Option<PathBuf>,
    pub namespace: Option<String>,
    /// Lowercased alias -> fully qualified name.
    pub imports: IndexMap<String, String>,
    pub function_imports: IndexMap<String, String>,
    pub constant_imports: IndexMap<String, String>,
    pub strict_types: bool,
}

impl FileCtx {
    pub fn display_file(&self) -> std::borrow::Cow<'_, str> {
        self.file_path
            .as_deref()
            .map(|p| p.to_string_lossy())
            .unwrap_or_else(|| "Standard input code".into())
    }

    /// Import each PHP symbol kind into its independent namespace.
    pub fn add_import(&mut self, kind: phc_syntax::ImportKind, full: &str, alias: &str) {
        let (map, alias) = match kind {
            phc_syntax::ImportKind::Class => (&mut self.imports, alias.to_ascii_lowercase()),
            phc_syntax::ImportKind::Function => {
                (&mut self.function_imports, alias.to_ascii_lowercase())
            }
            phc_syntax::ImportKind::Constant => (&mut self.constant_imports, alias.to_string()),
        };
        map.insert(alias, full.trim_start_matches('\\').to_string());
    }

    pub fn dir(&self) -> Option<PathBuf> {
        self.file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    }

    /// Resolves a class-like name (class, interface, trait) against namespace and imports.
    pub fn resolve_class(&self, raw: &str) -> String {
        if let Some(fq) = raw.strip_prefix('\\') {
            return fq.to_string();
        }
        if let Some((prefix, ns_rel)) = raw.split_once('\\')
            && prefix.eq_ignore_ascii_case("namespace")
        {
            return self.prefix_namespace(ns_rel);
        }
        let (first, rest) = match raw.split_once('\\') {
            Some((f, r)) => (f, Some(r)),
            None => (raw, None),
        };
        if let Some(imported) = self.imports.get(&first.to_ascii_lowercase()) {
            return match rest {
                Some(r) => format!("{imported}\\{r}"),
                None => imported.clone(),
            };
        }
        self.prefix_namespace(raw)
    }

    /// Resolves a function or constant name. Returns (namespaced candidate, global fallback).
    pub fn resolve_function(&self, raw: &str) -> (String, Option<String>) {
        if let Some(imported) = self.function_imports.get(&raw.to_ascii_lowercase()) {
            return (imported.clone(), None);
        }
        self.resolve_symbol(raw)
    }

    pub fn resolve_constant(&self, raw: &str) -> (String, Option<String>) {
        if let Some(imported) = self.constant_imports.get(raw) {
            return (imported.clone(), None);
        }
        self.resolve_symbol(raw)
    }

    fn resolve_symbol(&self, raw: &str) -> (String, Option<String>) {
        if let Some(fq) = raw.strip_prefix('\\') {
            return (fq.to_string(), None);
        }
        if raw.contains('\\') {
            return (self.resolve_class(raw), None);
        }
        match &self.namespace {
            Some(ns) => (format!("{ns}\\{raw}"), Some(raw.to_string())),
            None => (raw.to_string(), None),
        }
    }

    fn prefix_namespace(&self, name: &str) -> String {
        match &self.namespace {
            Some(ns) if !ns.is_empty() => format!("{ns}\\{name}"),
            _ => name.to_string(),
        }
    }
}

pub struct CallContext {
    pub wants_reference: bool,
    pub return_reference: Option<phc_value::RefId>,
    pub args: Vec<PhpValue>,
    pub named_args: IndexMap<String, PhpValue>,
    pub ref_writebacks: IndexMap<usize, PhpValue>,
    /// Evaluated caller paths, consumed at native dispatch rather than inherited by callbacks.
    pub argument_paths: Vec<crate::references::ArgumentPath>,
    pub strict_types: bool,
    pub line: u32,
}

impl CallContext {
    pub fn new(args: Vec<PhpValue>, strict_types: bool, line: u32) -> Self {
        Self {
            wants_reference: false,
            return_reference: None,
            args,
            named_args: IndexMap::new(),
            ref_writebacks: IndexMap::new(),
            argument_paths: Vec::new(),
            strict_types,
            line,
        }
    }

    pub fn arg(&self, index: usize) -> Option<&PhpValue> {
        self.args.get(index)
    }

    pub fn arg_or_null(&self, index: usize) -> PhpValue {
        self.args.get(index).cloned().unwrap_or(PhpValue::Null)
    }

    /// Positional argument, falling back to a PHP 8 named argument.
    pub fn arg_named(&self, index: usize, name: &str) -> Option<&PhpValue> {
        self.args.get(index).or_else(|| self.named_args.get(name))
    }

    pub fn len(&self) -> usize {
        self.args.len()
    }

    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
    }

    /// Writes a value back to a by-reference argument (e.g. `preg_match`'s `$matches`).
    pub fn set_out_arg(&mut self, index: usize, value: PhpValue) {
        self.ref_writebacks.insert(index, value);
    }
}

pub type NativeFn = fn(&mut RequestIsolate, &mut CallContext) -> Result<PhpValue, VmSignal>;
pub type NativeMethodFn =
    fn(&mut RequestIsolate, Option<ObjectId>, &mut CallContext) -> Result<PhpValue, VmSignal>;

#[derive(Debug, Clone)]
pub struct UserFunctionDef {
    pub yields: bool,
    pub returns_reference: bool,
    pub name: String,
    pub params: Arc<Vec<Param>>,
    pub return_type: Option<String>,
    pub body: Arc<Vec<Stmt>>,
    pub ctx: Arc<FileCtx>,
    pub bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
}

#[derive(Debug, Clone)]
pub struct UserMethod {
    pub(crate) integer_leaf: Option<Arc<crate::integer_leaf::IntegerLeaf>>,
    pub bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
    pub yields: bool,
    pub decl: Arc<MethodDecl>,
    pub params: Arc<Vec<Param>>,
    pub body: Option<Arc<Vec<Stmt>>>,
    /// Class whose `self::` this method binds to (the using class for trait methods).
    pub owner: String,
    pub ctx: Arc<FileCtx>,
}

#[derive(Debug, Clone)]
pub struct ClassConstantMetadata {
    pub is_final: bool,
    pub type_hint: Option<String>,
    pub attributes: Vec<Attribute>,
    pub ctx: Arc<FileCtx>,
    pub is_enum_case: bool,
}

#[derive(Clone)]
pub struct ClassDef {
    pub name: String,
    pub is_abstract: bool,
    pub is_final: bool,
    pub is_interface: bool,
    pub is_trait: bool,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub traits: Vec<String>,
    pub constants: IndexMap<String, PhpValue>,
    pub constant_visibilities: IndexMap<String, phc_syntax::Visibility>,
    pub constant_metadata: IndexMap<String, ClassConstantMetadata>,
    pub pending_constants: IndexMap<String, Expr>,
    pub properties: IndexMap<String, PropertyDecl>,
    pub property_contexts: IndexMap<String, Arc<FileCtx>>,
    pub static_properties: IndexMap<String, PhpValue>,
    pub methods: IndexMap<String, UserMethod>,
    pub native_methods: IndexMap<String, NativeMethodFn>,
    pub static_native_methods: Vec<String>,
    pub ctx: Arc<FileCtx>,
    pub(crate) defaults_throwable: bool,
    pub resolved_defaults: Option<IndexMap<String, PhpValue>>,
    pub is_enum: bool,
    pub enum_backing: Option<String>,
    pub attributes: Vec<Attribute>,
}

impl std::fmt::Debug for ClassDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClassDef")
            .field("name", &self.name)
            .field("parent", &self.parent)
            .finish()
    }
}

impl ClassDef {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_abstract: false,
            is_final: false,
            is_interface: false,
            is_trait: false,
            parent: None,
            interfaces: Vec::new(),
            traits: Vec::new(),
            constants: IndexMap::new(),
            constant_visibilities: IndexMap::new(),
            constant_metadata: IndexMap::new(),
            pending_constants: IndexMap::new(),
            properties: IndexMap::new(),
            property_contexts: IndexMap::new(),
            static_properties: IndexMap::new(),
            methods: IndexMap::new(),
            native_methods: IndexMap::new(),
            static_native_methods: Vec::new(),
            ctx: Arc::new(FileCtx::default()),
            defaults_throwable: false,
            resolved_defaults: None,
            is_enum: false,
            enum_backing: None,
            attributes: Vec::new(),
        }
    }

    pub fn interface(name: impl Into<String>) -> Self {
        let mut c = Self::new(name);
        c.is_interface = true;
        c
    }

    pub fn with_parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    pub fn with_interface(mut self, iface: impl Into<String>) -> Self {
        self.interfaces.push(iface.into());
        self
    }

    pub fn add_native_method(&mut self, name: &str, func: NativeMethodFn) {
        self.native_methods.insert(name.to_ascii_lowercase(), func);
    }

    pub fn add_static_native_method(&mut self, name: &str, func: NativeMethodFn) {
        let lower = name.to_ascii_lowercase();
        self.native_methods.insert(lower.clone(), func);
        self.static_native_methods.push(lower);
    }

    pub fn add_constant(&mut self, name: impl Into<String>, value: PhpValue) {
        self.constants.insert(name.into(), value);
    }
}

#[derive(Default, Clone)]
pub struct ExtensionRegistry {
    pub functions: IndexMap<String, NativeFn>,
    pub constants: IndexMap<String, PhpValue>,
    pub classes: IndexMap<String, ClassDef>,
    pub modules: Vec<Arc<dyn PhcExtension>>,
    pub function_parameters: HashMap<String, Arc<Vec<Param>>>,
}

impl std::fmt::Debug for ExtensionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionRegistry")
            .field("functions", &self.functions.len())
            .field("constants", &self.constants.len())
            .field("classes", &self.classes.len())
            .finish()
    }
}

impl ExtensionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_function(&mut self, name: &str, func: NativeFn) {
        self.functions.insert(name.to_ascii_lowercase(), func);
    }

    /// Reference positions needed before evaluating arguments (native signatures remain partial).
    pub fn register_reference_parameters(
        &mut self,
        name: &str,
        positions: &[usize],
        variadic_from: Option<usize>,
    ) {
        let count = positions
            .iter()
            .copied()
            .chain(variadic_from)
            .max()
            .map_or(0, |n| n + 1);
        let params = (0..count)
            .map(|i| Param {
                name: format!("arg{i}"),
                type_hint: None,
                by_ref: positions.contains(&i) || variadic_from.is_some_and(|n| i >= n),
                variadic: variadic_from == Some(i),
                default: None,
                promoted_visibility: None,
                readonly: false,
                attributes: Vec::new(),
            })
            .collect();
        self.function_parameters
            .insert(name.to_ascii_lowercase(), Arc::new(params));
    }

    pub fn register_constant(&mut self, name: &str, val: PhpValue) {
        self.constants.insert(name.to_string(), val);
    }

    pub fn register_class(&mut self, class_def: ClassDef) {
        self.classes
            .insert(class_def.name.to_ascii_lowercase(), class_def);
    }

    pub fn add_module(&mut self, module: Arc<dyn PhcExtension>) {
        module.register(self);
        self.modules.push(module);
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(&name.to_ascii_lowercase())
    }

    pub fn has_class(&self, name: &str) -> bool {
        self.classes.contains_key(&name.to_ascii_lowercase())
    }
}

/// A native extension module. Implementations must be safe Rust; there is no Zend C ABI.
pub trait PhcExtension: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn register(&self, registry: &mut ExtensionRegistry);
    fn on_request_init(&self, _isolate: &mut RequestIsolate) -> Result<(), VmError> {
        Ok(())
    }
    fn on_request_shutdown(&self, _isolate: &mut RequestIsolate) -> Result<(), VmError> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: std::time::SystemTime,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}
impl FileStamp {
    // Coarse clocks can give consecutive in-place writes identical timestamps.
    // Recheck newly changed files until one read is outside that clock window.
    fn recent(&self) -> bool {
        #[cfg(unix)]
        let changed = std::time::UNIX_EPOCH
            + std::time::Duration::new(self.identity.2.max(0) as u64, self.identity.3 as u32);
        #[cfg(not(unix))]
        let changed = self.modified;
        changed.elapsed().is_ok_and(|age| age.as_secs() < 2)
    }

    fn read(file: &std::fs::File) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        crate::telemetry::Counter::Stat.increment();
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > phc_syntax::MAX_SOURCE_BYTES as u64 {
            return Err(std::io::Error::other(
                "invalid script or source exceeds read budget",
            ));
        }
        Ok(Self {
            modified: meta.modified()?,
            len: meta.len(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}
type Script = (Arc<Program>, Arc<FileCtx>);
#[derive(Debug)]
struct CachedScript {
    generation: u64,
    stamp: FileStamp,
    recent_source: Option<Arc<str>>,
    script: Script,
}

#[derive(Debug, Default)]
struct Entries {
    scripts: HashMap<PathBuf, CachedScript>,
    order: BTreeMap<u64, PathBuf>,
    bytes: u64,
}
impl Entries {
    fn remove(&mut self, path: &Path) {
        if let Some(old) = self.scripts.remove(path) {
            self.order.remove(&old.generation);
            self.bytes -= old.stamp.len;
        }
    }
    fn hit(
        &mut self,
        path: &Path,
        stamp: &FileStamp,
        generation: u64,
    ) -> Option<(Script, Option<Arc<str>>)> {
        let cached = self.scripts.get_mut(path)?;
        if &cached.stamp != stamp {
            return None;
        }
        if generation > cached.generation {
            let key = self.order.remove(&cached.generation).unwrap();
            cached.generation = generation;
            self.order.insert(generation, key);
        }
        Some((cached.script.clone(), cached.recent_source.clone()))
    }
}

/// Share immutable programs and name resolution across isolates.
#[derive(Debug, Clone, Default)]
pub struct ScriptCache {
    entries: Arc<RwLock<Entries>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}
impl ScriptCache {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn load_or_parse(&self, path: &Path) -> Result<Arc<Program>, VmError> {
        self.load_or_parse_sandbox(path, &crate::sapi::SandboxPolicy::default())
    }
    pub fn load_or_parse_sandbox(
        &self,
        path: &Path,
        sandbox: &crate::sapi::SandboxPolicy,
    ) -> Result<Arc<Program>, VmError> {
        self.load_script(path, sandbox).map(|script| script.0)
    }
    pub(crate) fn load_script(
        &self,
        path: &Path,
        sandbox: &crate::sapi::SandboxPolicy,
    ) -> Result<Script, VmError> {
        use std::io::Read;
        let canon = crate::sapi::normalize_lexically(path);
        let error = |message: String| VmError::RuntimeError { message, line: 0 };
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Authorize every hit and inspect the same descriptor we would parse.
        let (file, stamp) = sandbox
            .fs_open_read(&canon)
            .and_then(|file| {
                let stamp = FileStamp::read(&file)?;
                Ok((file, stamp))
            })
            .map_err(|e| {
                if let Ok(mut entries) = self.entries.write()
                    && entries
                        .scripts
                        .get(&canon)
                        .is_some_and(|c| c.generation <= generation)
                {
                    entries.remove(&canon);
                }
                error(format!(
                    "Failed opening required '{}': {e}",
                    canon.display()
                ))
            })?;
        let hit = crate::telemetry::Counter::CacheWaitNs
            .timed(|| self.entries.write())
            .ok()
            .and_then(|mut entries| entries.hit(&canon, &stamp, generation));
        let pending = match hit {
            Some((script, None)) => {
                crate::telemetry::Counter::Hit.increment();
                return Ok(script);
            }
            Some((script, Some(source))) => Some((script, source)),
            None => None,
        };
        let recent = stamp.recent();
        let mut source = String::with_capacity(stamp.len as usize);
        (&file)
            .take(phc_syntax::MAX_SOURCE_BYTES as u64 + 1)
            .read_to_string(&mut source)
            .map_err(|e| error(e.to_string()))?;
        if source.len() as u64 != stamp.len || FileStamp::read(&file).ok().as_ref() != Some(&stamp)
        {
            return Err(error("Script changed during read".into()));
        }
        if let Some((script, previous)) = pending
            && previous.as_ref() == source
        {
            if !recent
                && let Ok(mut entries) = self.entries.write()
                && let Some(entry) = entries.scripts.get_mut(&canon)
                && entry.generation == generation
            {
                entry.recent_source = None;
            }
            crate::telemetry::Counter::Hit.increment();
            return Ok(script);
        }
        crate::telemetry::Counter::Miss.increment();
        crate::telemetry::Counter::Script.increment();
        let program = Arc::new(
            parse_php_source(&source, Some(canon.clone()))
                .map_err(|e| error(format!("{e} in {}", canon.display())))?,
        );
        let ctx = Arc::new(crate::eval::scan_file_ctx(
            &program.statements,
            program.file_path.clone(),
            program.strict_types,
            None,
        ));
        let script = (program, ctx);
        let mut entries = crate::telemetry::Counter::CacheWaitNs
            .timed(|| self.entries.write())
            .map_err(|_| error("script cache unavailable".into()))?;
        if entries
            .scripts
            .get(&canon)
            .is_some_and(|c| c.generation > generation)
        {
            return Ok(script);
        }
        // Retain the existing estimated AST budget as well as the count bound.
        const SOURCE_BUDGET: u64 = 64 * 1024 * 1024 / 32;
        entries.remove(&canon);
        if stamp.len <= SOURCE_BUDGET {
            while entries.scripts.len() >= 4096 || entries.bytes + stamp.len > SOURCE_BUDGET {
                let oldest = entries.order.first_key_value().unwrap().1.clone();
                entries.remove(&oldest);
                crate::telemetry::Counter::Evict.increment();
            }
            entries.bytes += stamp.len;
            entries.order.insert(generation, canon.clone());
            entries.scripts.insert(
                canon,
                CachedScript {
                    generation,
                    stamp,
                    recent_source: recent.then(|| Arc::from(source)),
                    script: script.clone(),
                },
            );
        }
        Ok(script)
    }
    pub fn len(&self) -> usize {
        self.entries
            .try_read()
            .map(|g| g.scripts.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod cache_regressions {
    use super::*;
    #[test]
    fn metrics_count_never_waits_for_cache_publication() {
        let cache = ScriptCache::new();
        let _guard = cache.entries.write().unwrap();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn content_identity_survives_preserved_timestamps_and_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cached.php");
        std::fs::write(&file, "<?php echo 'old';").unwrap();
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        let cache = ScriptCache::new();
        let old = cache.load_or_parse(&file).unwrap();
        std::fs::write(&file, "<?php echo 'new';").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let new = cache.load_or_parse(&file).unwrap();
        assert_ne!(*old, *new);
        assert!(Arc::ptr_eq(&new, &cache.load_or_parse(&file).unwrap()));
        std::fs::remove_file(&file).unwrap();
        assert!(cache.load_or_parse(&file).is_err());
        assert!(cache.is_empty());
    }

    #[test]
    fn autoload_keeps_programs_and_contexts_hot_and_rechecks_access() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ScriptCache::new();
        let sandbox = crate::SandboxPolicy::default();
        let scripts: Vec<_> = (0..320)
            .map(|i| {
                let file = dir.path().join(format!("{i}.php"));
                std::fs::write(&file, format!("<?php class C{i} {{}}")).unwrap();
                let script = cache.load_script(&file, &sandbox).unwrap();
                (file, script)
            })
            .collect();
        for (file, (program, ctx)) in &scripts {
            let hit = cache.load_script(file, &sandbox).unwrap();
            assert!(Arc::ptr_eq(program, &hit.0) && Arc::ptr_eq(ctx, &hit.1));
        }
        let other = tempfile::tempdir().unwrap();
        let restricted = crate::SandboxPolicy {
            allowed_roots: vec![other.path().to_owned()],
            ..Default::default()
        };
        assert!(cache.load_script(&scripts[0].0, &restricted).is_err());
    }

    #[test]
    fn fresh_requests_execute_changed_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.php");
        let cache = ScriptCache::new();
        let registry = Arc::new(crate::core_registry());
        for (i, value) in ["one", "two", "longer"].iter().enumerate() {
            std::fs::write(&path, format!("<?php echo '{value}';")).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(100 + i as u64),
                )
                .unwrap();
            let mut iso = RequestIsolate::new(registry.clone(), cache.clone());
            iso.execute_main(&path);
            assert_eq!(iso.take_output(), value.as_bytes());
        }
    }

    #[test]
    fn capacity_evicts_only_the_least_recently_used_script() {
        use crate::telemetry::Counter::*;
        let counters = [Script, Hit, Miss, Evict, Stat, Open];
        let before = counters.map(|c| c.get());
        let dir = tempfile::tempdir().unwrap();
        let cache = ScriptCache::new();
        let load = |n: usize| {
            let file = dir.path().join(format!("{n}.php"));
            if !file.exists() {
                std::fs::write(&file, "<?php return 1;").unwrap();
            }
            cache.load_or_parse(&file).unwrap()
        };
        let first = load(0);
        let second = load(1);
        for n in 2..4096 {
            load(n);
        }
        assert!(Arc::ptr_eq(&first, &load(0)));
        load(4096);
        assert_eq!(cache.len(), 4096);
        assert!(Arc::ptr_eq(&first, &load(0)));
        assert!(!Arc::ptr_eq(&second, &load(1)));
        for (counter, start) in counters.into_iter().zip(before) {
            assert!(counter.get() > start);
        }
    }
}
