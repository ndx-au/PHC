#![forbid(unsafe_code)]

use crate::eval::{RequestIsolate, VmError, VmSignal};
use arc_swap::ArcSwap;
use indexmap::IndexMap;
use phc_syntax::{
    Attribute, Expr, MethodDecl, Param, Program, PropertyDecl, Stmt, parse_php_source,
};
use phc_value::{FreezeError, FrozenValue, ObjectId, PhpValue};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Name-resolution context of a PHP source file (or braced namespace block).
#[derive(Debug, Clone, Default)]
pub struct FileCtx {
    pub(crate) unit: Arc<crate::symbols::Unit>,
    pub(crate) links: std::sync::Weak<crate::layout::Links>,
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
    pub pending: Option<Box<crate::CallbackRequest>>,
    pub scratch: Vec<PhpValue>,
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
            pending: None,
            scratch: vec![],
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
    pub template: Arc<FunctionTemplate>,
    pub ctx: Arc<FileCtx>,
}
impl std::ops::Deref for UserFunctionDef {
    type Target = FunctionTemplate;
    fn deref(&self) -> &Self::Target {
        &self.template
    }
}
#[derive(Debug, Clone)]
pub struct FunctionTemplate {
    pub identity: crate::symbols::FunctionId,
    pub unit: crate::symbols::UnitId,
    pub symbol: Option<crate::symbols::SymbolId>,
    pub yields: bool,
    pub returns_reference: bool,
    pub name: String,
    pub params: Arc<Vec<Param>>,
    pub return_type: Option<String>,
    pub body: Arc<Vec<Stmt>>,
    pub bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
}

#[derive(Debug, Clone)]
pub struct UserMethod {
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

pub type ClassDef = ClassState;
#[derive(Clone)]
pub struct ClassState {
    pub layout: Option<Arc<crate::layout::ClassLayout>>,
    /// Written values and references. Declaration defaults remain available to reflection.
    pub(crate) static_slots: IndexMap<String, crate::VarSlot>,
    pub(crate) template: Arc<ClassTemplate>,
    pub constants: IndexMap<String, PhpValue>,
    pub static_properties: IndexMap<String, PhpValue>,
    pub(crate) resolved_defaults: Option<Box<[crate::arena::PropertyValue]>>,
}
impl std::ops::Deref for ClassDef {
    type Target = ClassTemplate;
    fn deref(&self) -> &Self::Target {
        &self.template
    }
}
impl std::ops::DerefMut for ClassDef {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.template)
    }
}
#[derive(Clone, Debug)]
pub struct ClassTemplate {
    pub identity: crate::symbols::ClassId,
    pub symbol: Option<crate::symbols::SymbolId>,
    pub lower_name: String,
    pub name: String,
    pub is_abstract: bool,
    pub is_final: bool,
    pub is_interface: bool,
    pub is_trait: bool,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub traits: Vec<String>,
    pub constant_visibilities: IndexMap<String, phc_syntax::Visibility>,
    pub constant_metadata: IndexMap<String, ClassConstantMetadata>,
    pub pending_constants: IndexMap<String, Expr>,
    pub properties: IndexMap<String, PropertyDecl>,
    pub property_contexts: IndexMap<String, Arc<FileCtx>>,
    pub methods: IndexMap<String, UserMethod>,
    pub native_methods: IndexMap<String, NativeMethodFn>,
    pub static_native_methods: Vec<String>,
    pub ctx: Arc<FileCtx>,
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
        let name = name.into();
        Self {
            constants: IndexMap::new(),
            static_properties: IndexMap::new(),
            layout: None,
            static_slots: Default::default(),
            resolved_defaults: None,
            template: Arc::new(ClassTemplate {
                identity: crate::symbols::ClassId::fresh(),
                lower_name: name.to_ascii_lowercase(),
                symbol: None,

                name,
                is_abstract: false,
                is_final: false,
                is_interface: false,
                is_trait: false,
                parent: None,
                interfaces: Vec::new(),
                traits: Vec::new(),
                constant_visibilities: IndexMap::new(),
                constant_metadata: IndexMap::new(),
                pending_constants: IndexMap::new(),
                properties: IndexMap::new(),
                property_contexts: IndexMap::new(),
                methods: IndexMap::new(),
                native_methods: IndexMap::new(),
                static_native_methods: Vec::new(),
                ctx: Arc::new(FileCtx::default()),
                is_enum: false,
                enum_backing: None,
                attributes: Vec::new(),
            }),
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

/// Native declarations contain no request state. Materialization happens on
/// first class lookup, with a separate overlay in each isolate.
#[derive(Clone)]
pub struct FrozenClass {
    template: Arc<ClassTemplate>,
    constants: IndexMap<String, FrozenValue>,
    statics: IndexMap<String, FrozenValue>,
}

impl FrozenClass {
    pub(crate) fn materialize(&self) -> ClassState {
        let thaw = |values: &IndexMap<String, FrozenValue>| {
            values
                .iter()
                .map(|(k, v)| (k.clone(), v.to_php_value()))
                .collect()
        };
        ClassState {
            template: self.template.clone(),
            layout: None,
            static_properties: thaw(&self.statics),
            static_slots: Default::default(),
            constants: thaw(&self.constants),
            resolved_defaults: None,
        }
    }
}

#[derive(Default, Clone)]
pub struct ExtensionRegistry {
    pub functions: IndexMap<String, NativeFn>,
    pub constants: IndexMap<String, FrozenValue>,
    pub classes: IndexMap<String, FrozenClass>,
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
        self.try_register_constant(name, &val)
            .expect("extension constants must be immutable");
    }

    pub fn try_register_constant(
        &mut self,
        name: &str,
        value: &PhpValue,
    ) -> Result<(), FreezeError> {
        self.constants
            .insert(name.to_string(), FrozenValue::try_from(value)?);
        Ok(())
    }

    pub fn register_class(&mut self, class_def: ClassDef) {
        self.try_register_class(class_def)
            .expect("extension class defaults must be immutable");
    }

    pub fn try_register_class(&mut self, class: ClassDef) -> Result<(), FreezeError> {
        let freeze = |values: IndexMap<String, PhpValue>| {
            values
                .into_iter()
                .map(|(k, v)| Ok((k, FrozenValue::try_from(&v)?)))
                .collect::<Result<_, FreezeError>>()
        };
        let name = class.name.to_ascii_lowercase();
        let frozen = FrozenClass {
            template: class.template,
            constants: freeze(class.constants)?,
            statics: freeze(class.static_properties)?,
        };
        self.classes.insert(name, frozen);
        Ok(())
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
    fn source(&self, file: &std::fs::File) -> std::io::Result<String> {
        use std::io::Read;
        let mut source = String::with_capacity(self.len as usize);
        file.take(phc_syntax::MAX_SOURCE_BYTES as u64 + 1)
            .read_to_string(&mut source)?;
        if source.len() as u64 != self.len || Self::read(file)? != *self {
            return Err(std::io::Error::other("Script changed during read"));
        }
        Ok(source)
    }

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
        crate::telemetry::Counter::SourceStat.increment();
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
type Script = Arc<crate::compiled::CompiledUnit>;
use crate::sapi::SandboxPolicy;
use crate::telemetry::Counter;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};

const SHARDS: usize = 32;
type Key = (u64, PathBuf);
type Resolution = (u64, PathBuf, Option<PathBuf>, PathBuf);

#[derive(Debug)]
struct CachedScript {
    stamp: FileStamp,
    recent_source: Option<Arc<str>>,
    settled: std::sync::atomic::AtomicBool,
    script: Script,
    _links: Arc<crate::layout::Links>,
    last_used: AtomicU64,
    valid_until: AtomicU64,
}

#[derive(Debug, Default)]
struct Shard {
    scripts: ArcSwap<HashMap<Key, Arc<CachedScript>>>,
    paths: ArcSwap<HashMap<Resolution, (PathBuf, u64)>>,
    // Only misses and expired entries take these striped single-flight gates.
    refresh: Mutex<()>,
    resolve: Mutex<()>,
}

#[derive(Debug)]
struct Cache {
    shards: [Shard; SHARDS],
    start: std::time::Instant,
    ttl: u64,
    budget: u64,
    bytes: AtomicU64,
    count: AtomicUsize,
    publication: Mutex<()>,
    ambient: SandboxPolicy,
}

impl Cache {
    fn now(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }
    fn shard(&self, key: &impl std::hash::Hash) -> &Shard {
        use std::hash::Hasher;
        let mut hash = std::hash::DefaultHasher::new();
        key.hash(&mut hash);
        &self.shards[hash.finish() as usize % SHARDS]
    }
    fn remove(&self, key: &Key) {
        // All writers hold publication. Readers retain a consistent shard snapshot.
        let scripts = &self.shard(key).scripts;
        let current = scripts.load();
        if let Some(old) = current.get(key) {
            let mut next = HashMap::clone(&current);
            next.remove(key);
            scripts.store(Arc::new(next));
            self.bytes.fetch_sub(old.script.retained_bytes(), Relaxed);
            self.count.fetch_sub(1, Relaxed);
        }
    }
    fn publish(&self, key: Key, entry: CachedScript) {
        let _guard = self.publication.lock().unwrap();
        self.remove(&key);
        let len = entry.script.retained_bytes();
        if len > self.budget || self.budget == 0 {
            return;
        }
        while self.count.load(Relaxed) >= 4096 || self.bytes.load(Relaxed) > self.budget - len {
            // Sample atomic recency only under pressure. Readers never reorder a list.
            let victim = self
                .shards
                .iter()
                .filter_map(|s| {
                    let map = s.scripts.load();
                    map.iter()
                        .map(|(k, v)| (v.last_used.load(Relaxed), k))
                        .min_by_key(|v| v.0)
                        .map(|(t, k)| (t, k.clone()))
                })
                .min_by_key(|v| v.0);
            let Some((_, key)) = victim else { break };
            self.remove(&key);
            Counter::Evict.increment();
        }
        self.bytes.fetch_add(len, Relaxed);
        self.count.fetch_add(1, Relaxed);
        let scripts = &self.shard(&key).scripts;
        let mut next = HashMap::clone(&scripts.load());
        next.insert(key, Arc::new(entry));
        scripts.store(Arc::new(next));
    }
}

/// Each engine owns a cache generation. Frozen roots distinguish authorities within it.
#[derive(Debug, Clone)]
pub struct ScriptCache(Arc<Cache>);
impl Default for ScriptCache {
    fn default() -> Self {
        Self::with_limits(64 * 1024 * 1024, 0)
    }
}
impl SandboxPolicy {
    /// A generation never derives executable membership from upload grants or
    /// symlink aliases. Resolve relative to the same pinned directory used to open.
    pub fn generation_source(&self, path: &Path) -> std::io::Result<String> {
        let (dir, relative) = self.cap_path(path)?;
        if dir.canonicalize(&relative)? != relative || !dir.metadata(&relative)?.is_file() {
            return Err(std::io::Error::other(
                "expected a regular script without aliases",
            ));
        }
        let file = dir.open(relative)?.into_std();
        FileStamp::read(&file)?.source(&file)
    }
}

impl ScriptCache {
    pub fn new() -> Self {
        Self::default()
    }
    /// Estimated retained bytes including syntax, declarations and verified code.
    pub fn with_limits(budget: u64, revalidate_ms: u64) -> Self {
        Self(Arc::new(Cache {
            shards: std::array::from_fn(|_| Shard::default()),
            start: std::time::Instant::now(),
            ttl: revalidate_ms.saturating_mul(1_000_000),
            budget,
            bytes: 0.into(),
            count: 0.into(),
            publication: Mutex::new(()),
            ambient: SandboxPolicy::default(),
        }))
    }
    pub fn retained_bytes(&self) -> u64 {
        self.0.bytes.load(Relaxed)
    }
    pub fn len(&self) -> usize {
        self.0.count.load(Relaxed)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn resolve_code(
        &self,
        iso: &RequestIsolate,
        raw: &str,
    ) -> Result<Option<PathBuf>, String> {
        let sandbox = &iso.sandbox;
        let fresh = || {
            iso.resolve_include_path(raw)
                .map(|p| sandbox.check_path(&p))
                .transpose()
        };
        let c = &self.0;
        if c.ttl == 0 || c.budget == 0 || !sandbox.upload_reads.is_empty() {
            return fresh();
        }
        let key = (
            sandbox.roots().map_err(|e| e.to_string())?.id,
            iso.cwd.clone(),
            iso.current_ctx().dir(),
            PathBuf::from(raw),
        );
        let shard = c.shard(&key);
        let lookup = || {
            shard
                .paths
                .load()
                .get(&key)
                .filter(|(_, until)| c.now() < *until)
                .map(|(p, _)| p.clone())
        };
        if let Some(p) = lookup() {
            return Ok(Some(p));
        }
        let _guard = shard.resolve.lock().unwrap();
        if let Some(p) = lookup() {
            return Ok(Some(p));
        }
        let until = c.now().saturating_add(c.ttl);
        let Some(path) = fresh()? else {
            return Ok(None);
        };
        // Validate the resolved target before publishing even for require_once.
        sandbox
            .fs_open_read(&path)
            .and_then(|f| FileStamp::read(&f))
            .map_err(|e| e.to_string())?;
        let mut paths = HashMap::clone(&shard.paths.load());
        if paths.len() >= 4096 / SHARDS {
            let oldest = paths.iter().min_by_key(|(_, v)| v.1).unwrap().0.clone();
            paths.remove(&oldest);
        }
        paths.insert(key, (path.clone(), until));
        shard.paths.store(Arc::new(paths));
        Ok(Some(path))
    }

    pub fn load_or_parse(&self, path: &Path) -> Result<Arc<Program>, VmError> {
        self.load_or_parse_sandbox(path, &self.0.ambient)
    }
    pub fn load_or_parse_sandbox(
        &self,
        path: &Path,
        sandbox: &SandboxPolicy,
    ) -> Result<Arc<Program>, VmError> {
        self.load_script(path, sandbox).map(|s| s.program.clone())
    }
    /// Resolve through the sandbox before admitting or returning a unit.
    pub fn load_script(
        &self,
        path: &Path,
        sandbox: &SandboxPolicy,
    ) -> Result<Arc<crate::compiled::CompiledUnit>, VmError> {
        let canon = crate::sapi::normalize_lexically(path);
        let error = |message: String| VmError::RuntimeError { message, line: 0 };
        let c = &self.0;
        let upload = sandbox.upload_reads.contains_key(&canon);
        let key = (
            sandbox.roots().map_err(|e| error(e.to_string()))?.id,
            canon.clone(),
        );
        let shard = c.shard(&key);
        let lookup = || {
            if upload {
                None
            } else {
                Counter::CacheWaitNs
                    .timed(|| shard.scripts.load())
                    .get(&key)
                    .cloned()
            }
        };
        let hit = |entry: &CachedScript| {
            entry.last_used.store(c.now(), Relaxed);
            Counter::Hit.increment();
            Ok(entry.script.clone())
        };
        let mut old = lookup();
        if let Some(entry) = &old
            && c.now() < entry.valid_until.load(Relaxed)
        {
            return hit(entry);
        }
        let mut flight = None;
        if c.ttl != 0 && !upload {
            flight = Some(shard.refresh.lock().unwrap());
            old = lookup();
            if let Some(entry) = &old
                && c.now() < entry.valid_until.load(Relaxed)
            {
                return hit(entry);
            }
        }
        let until = if c.ttl == 0 {
            0
        } else {
            c.now().saturating_add(c.ttl)
        };
        let (file, stamp) = sandbox
            .fs_open_read(&canon)
            .and_then(|f| {
                let stamp = FileStamp::read(&f)?;
                Ok((f, stamp))
            })
            .map_err(|e| {
                if !upload {
                    let _guard = c.publication.lock().unwrap();
                    c.remove(&key);
                }
                error(format!(
                    "Failed opening required '{}': {e}",
                    canon.display()
                ))
            })?;
        let matching = old.as_ref().filter(|entry| entry.stamp == stamp);
        if let Some(entry) = matching
            && (entry.recent_source.is_none() || entry.settled.load(Relaxed))
        {
            entry.valid_until.store(until, Relaxed);
            return hit(entry);
        }
        let source = stamp.source(&file).map_err(|e| error(e.to_string()))?;
        if let Some(entry) = matching
            && entry.recent_source.as_deref() == Some(&source)
        {
            if !stamp.recent() {
                entry.settled.store(true, Relaxed);
            }
            entry.valid_until.store(until, Relaxed);
            return hit(entry);
        }
        Counter::Miss.increment();
        Counter::Script.increment();
        let program = Arc::new(
            parse_php_source(&source, Some(canon.clone()))
                .map_err(|e| error(format!("{e} in {}", canon.display())))?,
        );
        let links = Arc::new(crate::layout::Links::default());
        let script = crate::compiled::CompiledUnit::build(program, &links, stamp.len)
            .map_err(|e| error(format!("Invalid bytecode in {}: {e}", canon.display())))?;
        Counter::Unit.increment();
        if !upload {
            c.publish(
                key,
                CachedScript {
                    settled: false.into(),
                    recent_source: stamp.recent().then(|| Arc::from(source)),
                    stamp,
                    script: script.clone(),
                    _links: links,
                    last_used: c.now().into(),
                    valid_until: until.into(),
                },
            );
        }
        drop(flight);
        Ok(script)
    }
}
#[cfg(test)]
mod cache_regressions {
    use super::*;
    #[test]
    fn metrics_count_never_waits_for_cache_publication() {
        let cache = ScriptCache::new();
        let _guard = cache.0.publication.lock().unwrap();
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
        for (file, unit) in &scripts {
            let hit = cache.load_script(file, &sandbox).unwrap();
            assert!(Arc::ptr_eq(unit, &hit) && Arc::ptr_eq(&unit.ctx, &hit.ctx));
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

    #[test]
    fn ttl_is_scoped_and_refreshes_after_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("a.php");
        std::fs::write(&path, "<?php return 1;").unwrap();
        let cache = ScriptCache::with_limits(64 * 1024, 300);
        let sandbox = SandboxPolicy {
            allowed_roots: vec![root.clone()],
            ..Default::default()
        };
        let old = cache.load_script(&path, &sandbox).unwrap();
        std::fs::write(&path, "<?php return 2;").unwrap();
        assert!(Arc::ptr_eq(
            &old,
            &cache.load_script(&path, &sandbox).unwrap()
        ));
        let other = tempfile::tempdir().unwrap();
        let mut restricted = SandboxPolicy {
            allowed_roots: vec![other.path().to_owned()],
            ..Default::default()
        };
        assert!(cache.load_script(&path, &restricted).is_err());
        restricted.grant_upload_read(&path).unwrap();
        assert_ne!(
            old.unit_id(),
            cache.load_script(&path, &restricted).unwrap().unit_id()
        );
        assert_eq!(cache.len(), 1);
        std::thread::sleep(std::time::Duration::from_millis(350));
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| cache.load_script(&path, &sandbox).unwrap()))
                .collect();
            let programs: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
            assert_ne!(old.unit_id(), programs[0].unit_id());
            assert!(programs.iter().all(|p| Arc::ptr_eq(p, &programs[0])));
        });
        #[cfg(unix)]
        {
            let outside = other.path().join("secret.php");
            std::fs::write(&outside, "<?php return 3;").unwrap();
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(outside, &path).unwrap();
            assert!(sandbox.fs_open_read(&path).is_err());
            std::thread::sleep(std::time::Duration::from_millis(350));
            assert!(cache.load_script(&path, &sandbox).is_err());
        }
    }

    #[test]
    fn source_budget_exceeds_two_mib_and_accounts_for_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("large.php");
        let len = 2 * 1024 * 1024 + 1;
        std::fs::write(&file, " ".repeat(len)).unwrap();
        let sandbox = SandboxPolicy::default();
        let budget = ScriptCache::new()
            .load_script(&file, &sandbox)
            .unwrap()
            .retained_bytes();
        assert!(budget > len as u64);
        let cache = ScriptCache::with_limits(budget, 0);
        cache.load_or_parse(&file).unwrap();
        assert_eq!(cache.retained_bytes(), budget);
        let small = dir.path().join("small.php");
        std::fs::write(&small, "<?php").unwrap();
        cache.load_or_parse(&small).unwrap();
        assert_eq!(cache.len(), 1);
        assert!((6..budget).contains(&cache.retained_bytes()));
    }

    #[test]
    #[ignore = "manual throughput measurement on a dedicated host"]
    fn concurrent_autoload_scaling() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cache = ScriptCache::with_limits(64 << 20, 600_000);
        let sandbox = SandboxPolicy {
            allowed_roots: vec![root.clone()],
            ..Default::default()
        };
        sandbox.pin_roots().unwrap();
        let registry = Arc::new(crate::core_registry());
        let main = root.join("main.php");
        let mut src = String::from("<?php ");
        for i in 0..200 {
            std::fs::write(
                root.join(format!("{i}.php")),
                format!("<?php class C{i} {{}}"),
            )
            .unwrap();
            src.push_str(&format!("require_once __DIR__ . '/{i}.php';"));
        }
        std::fs::write(&main, src).unwrap();
        let request = || {
            let mut iso = RequestIsolate::new(registry.clone(), cache.clone());
            iso.sandbox = sandbox.clone();
            iso.cwd = root.clone();
            let out = iso.execute_main(&main);
            assert!(out.fatal.is_none() && out.uncaught.is_none());
            assert_eq!(iso.included_files.len(), 201);
        };
        request();
        // Hold both writer gates to detect unintended hot-path serialization.
        let _guards: Vec<_> = cache
            .0
            .shards
            .iter()
            .map(|s| (s.refresh.lock().unwrap(), s.resolve.lock().unwrap()))
            .collect();
        for workers in [4, 8, 16] {
            let start = std::time::Instant::now();
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        for _ in 0..(320 / workers) {
                            request()
                        }
                    });
                }
            });
            println!(
                "W={workers} requests/s={:.2}",
                320.0 / start.elapsed().as_secs_f64()
            );
        }
    }
}

#[cfg(test)]
mod frozen_declarations {
    use super::*;
    #[test]
    fn registration_rejects_handles_before_publication() {
        let mut registry = ExtensionRegistry::new();
        let handle = PhpValue::Object(ObjectId::default());
        assert!(registry.try_register_constant("BAD", &handle).is_err());
        let mut class = ClassDef::new("Bad");
        class.add_constant("BAD", handle);
        assert!(registry.try_register_class(class).is_err());
        assert!(registry.constants.is_empty() && registry.classes.is_empty());
    }
}

#[cfg(test)]
mod compilation_tests {
    use super::*;
    use crate::{core_registry, telemetry::attempts};
    #[test]
    fn workers_reuse_one_generation_and_recompile_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("generation.php");
        let cache = ScriptCache::new();
        let sandbox = SandboxPolicy::default();
        sandbox.roots().unwrap();
        let registry = Arc::new(core_registry());
        let run = || {
            let mut iso = RequestIsolate::new(registry.clone(), cache.clone());
            iso.sandbox = sandbox.clone();
            let before = attempts();
            let outcome = iso.execute_main(&path);
            assert!(
                outcome.fatal.is_none() && outcome.uncaught.is_none(),
                "{outcome:?}"
            );
            let after = attempts();
            let delta: [u64; 3] = std::array::from_fn(|i| after[i] - before[i]);
            (iso.take_output(), delta)
        };
        let mut previous = None;
        for n in [1, 2] {
            std::fs::write(
                &path,
                format!(
                    r#"<?php namespace App {{
                function add($x) {{return $x+{n};}}
                class C {{public int $x=3; function step(int $v):int {{return $this->x+$v;}}}}
                $f=fn($v)=>$v+1;
                for($i=0;$i<2;$i++){{}}
                $o=new C;echo $f($o->step(add($i)));
            }}"#
                ),
            )
            .unwrap();
            let expected = (6 + n).to_string().into_bytes();
            assert_eq!(run(), (expected.clone(), [1, 3, 0]));
            let unit = cache.load_script(&path, &sandbox).unwrap();
            assert_ne!(previous, Some(unit.unit_id()));
            previous = Some(unit.unit_id());
            assert_eq!(unit.compiled_count(), 4);
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..4).map(|_| scope.spawn(run)).collect();
                for worker in workers {
                    assert_eq!(worker.join().unwrap(), (expected.clone(), [0; 3]));
                }
            });
            assert!(Arc::ptr_eq(
                &unit,
                &cache.load_script(&path, &sandbox).unwrap()
            ));
        }
    }
}
