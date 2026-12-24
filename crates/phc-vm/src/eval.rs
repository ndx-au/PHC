#![forbid(unsafe_code)]

use crate::arena::{ClosureArena, ObjectArena, PhpObject, RefArena, RefId, ResourceArena, VarSlot};
use crate::fast_hash::{FxHashMap, FxIndexMap};
use crate::registry::{ClassDef, ExtensionRegistry, FileCtx, ScriptCache, UserFunctionDef};
use crate::sapi::{OutputBufferStack, ResourceLimits, ResponseMeta, SandboxPolicy, SessionState};
use indexmap::IndexMap;
use phc_syntax::{IncludeKind, Program, Stmt};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use std::any::{Any, TypeId};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;

pub const E_ERROR: i64 = 1;
pub const E_WARNING: i64 = 2;
pub const E_PARSE: i64 = 4;
pub const E_NOTICE: i64 = 8;
pub const E_CORE_ERROR: i64 = 16;
pub const E_COMPILE_ERROR: i64 = 64;
pub const E_USER_ERROR: i64 = 256;
pub const E_USER_WARNING: i64 = 512;
pub const E_USER_NOTICE: i64 = 1024;
pub const E_DEPRECATED: i64 = 8192;
pub const E_USER_DEPRECATED: i64 = 16384;
pub const E_ALL: i64 = 32767;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum VmError {
    #[error("{message}")]
    RuntimeError { message: String, line: u32 },
    #[error("Maximum execution time or instruction budget exceeded")]
    ExecutionLimitExceeded { line: u32 },
    #[error("Allowed memory size exhausted")]
    MemoryLimitExceeded { line: u32 },
}

/// Non-local control flow. `exit()`, `return`, `throw` and fatal errors unwind the PHP stack
/// through this enum; nothing ever unwinds or aborts the host Rust process.
#[derive(Debug, Clone, PartialEq)]
pub enum VmSignal {
    Return(PhpValue),
    Break(usize),
    Continue(usize),
    Goto(String),
    Exit(i32),
    Throw(ObjectId),
    Error(VmError),
}

impl From<VmError> for VmSignal {
    fn from(e: VmError) -> Self {
        VmSignal::Error(e)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CallFrame {
    pub caller: Arc<FileCtx>,
    pub caller_line: u32,
    pub parameters: Arc<Vec<phc_syntax::Param>>,
    pub named_variadic: Option<PhpValue>,
    pub returns_reference: bool,
    pub returned_reference: Option<RefId>,
    pub vars: FxIndexMap<String, VarSlot>,
    pub this_obj: Option<ObjectId>,
    /// Class that `self::` refers to.
    pub class: Option<String>,
    /// Late-static-binding class that `static::` refers to.
    pub static_class: Option<String>,
    pub function_name: Option<String>,
    pub args: Vec<PhpValue>,
}

#[derive(Debug, Clone)]
pub struct LastError {
    pub level: i64,
    pub message: String,
    pub file: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LBase {
    Reference(RefId),
    Var(String),
    StaticProp(String, String),
    Prop(ObjectId, String),
}

#[derive(Debug, Clone)]
pub struct LPath {
    pub base: LBase,
    pub dims: Vec<Option<ArrayKey>>,
}

#[derive(Debug, Clone, Default)]
pub struct ExecutionOutcome {
    pub exit_code: i32,
    pub uncaught: Option<String>,
    pub fatal: Option<String>,
}

/// Declaration tables captured from a booted worker; cloned into each fresh request.
#[derive(Debug, Clone, Default)]
pub struct WarmState {
    pub constants: IndexMap<String, PhpValue>,
    pub autoloaders: Vec<PhpValue>,
    pub functions: IndexMap<String, UserFunctionDef>,
    pub classes: IndexMap<String, ClassDef>,
}

const SUPERGLOBAL_NAMES: &[&str] = &[
    "_SERVER", "_GET", "_POST", "_COOKIE", "_FILES", "_SESSION", "_ENV", "_REQUEST", "GLOBALS",
];

#[inline]
pub fn is_superglobal_name(name: &str) -> bool {
    match name.as_bytes().first() {
        Some(b'_') | Some(b'G') => SUPERGLOBAL_NAMES.contains(&name),
        _ => false,
    }
}

#[derive(Clone, Default)]
pub struct OperatorCounts {
    pub ast: u64,
    pub bytecode: u64,
}

/// All state for one PHP request. Dropping it releases every object, closure, reference cell
/// and native resource the request created, in O(arena) time and without reference cycles.
pub struct RequestIsolate {
    /// Run the same verified instructions with generic operations and lookups.
    pub disable_specialization: bool,
    /// Differential control for CLI operator reports.
    pub force_ast_control: bool,
    pub(crate) inline_caches: crate::specialization::InlineCaches,
    pub arena: ObjectArena,
    pub closures: ClosureArena,
    pub refs: RefArena,
    pub(crate) native_static_slots: FxHashMap<String, IndexMap<String, VarSlot>>,
    pub(crate) global_refs: FxHashMap<String, RefId>,
    pub(crate) reference_constraints: FxHashMap<RefId, Vec<LBase>>,
    pub(crate) argument_paths: Option<Vec<crate::references::ArgumentPath>>,
    pub(crate) has_container_refs: bool,
    pub resources: ResourceArena,
    pub superglobals: IndexMap<String, PhpValue>,
    pub frames: Vec<CallFrame>,
    /// Optional counts of updates actually dispatched by the AST and bytecode.
    pub operator_counts: Option<OperatorCounts>,
    pub(crate) unwinds: Vec<crate::vm_dispatch::Transfer>,
    pub(crate) native_frames: Vec<crate::native::NativeFrame>,
    pub(crate) parked_registers: Vec<VarSlot>,
    pub(crate) bytecode_frames: Vec<crate::vm_dispatch::BytecodeFrame>,
    pub ctx_stack: Vec<Arc<FileCtx>>,
    pub functions: IndexMap<String, UserFunctionDef>,
    pub classes: IndexMap<String, ClassDef>,
    pub constants: IndexMap<String, PhpValue>,
    pub static_vars: IndexMap<String, RefId>,
    pub autoloaders: Vec<PhpValue>,
    pub autoloading: HashSet<String>,
    pub included_files: HashSet<PathBuf>,
    pub extensions: Arc<ExtensionRegistry>,
    native_classes: Box<[std::sync::OnceLock<Box<ClassDef>>]>,
    pub script_cache: ScriptCache,
    pub output: OutputBufferStack,
    pub response: ResponseMeta,
    pub session: SessionState,
    pub sandbox: SandboxPolicy,
    pub limits: ResourceLimits,
    pub ini: IndexMap<String, String>,
    pub raw_body: Arc<Vec<u8>>,
    pub diagnostics: Vec<String>,
    pub error_handlers: Vec<PhpValue>,
    pub exception_handlers: Vec<PhpValue>,
    pub shutdown_functions: Vec<(PhpValue, Vec<PhpValue>)>,
    pub last_error: Option<LastError>,
    pub error_reporting: i64,
    pub display_errors: bool,
    pub silence_depth: u32,
    pub current_line: u32,
    pub cwd: PathBuf,
    pub is_cli: bool,
    pub argv: Vec<String>,
    pub services: FxHashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    /// Classes declared during this request, as they were at declaration (for worker warm-up).
    /// Capture immutable class snapshots only during worker bootstrap.
    pub capturing_declarations: bool,
    pub declared_classes: Vec<ClassDef>,
    pub declared_functions: Vec<UserFunctionDef>,
    pub started_at: Instant,
    /// Per-request mutable state owned by extensions (json/preg last error, timezone, ...).
    pub ext_state: ExtState,
    /// PHP values rooted by extensions (e.g. session save handler objects).
    pub(crate) ext_roots: FxHashMap<&'static str, Vec<PhpValue>>,
    /// Late-static-binding class of the native method currently executing.
    pub native_called_class: Option<String>,
    /// Set before extension shutdown hooks when the request ended in a fatal error
    /// (resource limit, uncaught engine failure); hooks must not persist partial state.
    pub request_failed: bool,
    /// Set while a generator function is executing: `yield` collects into `generator_items`.
    pub(crate) collecting_generator: bool,
    pub(crate) generator_next_key: i64,
    /// Sink for `(key, value)` pairs produced by `yield` in the active generator.
    pub(crate) cached_heap_bytes: usize,
    pub(crate) incremental_alloc_bytes: usize,
    pub(crate) peak_heap_bytes: usize,
    pub(crate) gc_alloc_count: usize,
    pub(crate) reconciled_arena_len: usize,
    pub(crate) native_allocation_charge: usize,
    pub(crate) constant_evaluations: Vec<(String, String)>,
    pub(crate) generator_items: Option<Vec<(PhpValue, PhpValue)>>,
    /// Counter for anonymous-class unique names.
    pub(crate) anonymous_seq: usize,
    /// `class_alias` map: alias (lower) -> canonical original (lower).
    pub(crate) class_aliases: IndexMap<String, String>,
    pub(crate) in_error_handler: bool,
    pub(crate) active_fiber: Option<ObjectId>,
    pub(crate) fiber_threads: usize,
    next_memory_check: u64,
    pub(crate) plain_object_gc_at: Option<usize>,
    plain_object_gc_claimed: bool,
    pub(crate) gc: crate::heap::GcState,
    pub(crate) returned_reference: Option<RefId>,
    pub(crate) native_reference_requested: bool,
}

/// Type-keyed per-request extension state. Cloning yields an empty map: request state is never
/// shared between isolates.
#[derive(Default)]
pub struct ExtState(FxHashMap<TypeId, Box<dyn Any + Send>>);

impl Clone for ExtState {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ExtState {
    pub fn get_mut<T: Any + Send + Default>(&mut self) -> &mut T {
        self.0
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut::<T>()
            .expect("ExtState entry keyed by its own TypeId")
    }

    pub fn get<T: Any + Send>(&self) -> Option<&T> {
        self.0
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }
}

impl RequestIsolate {
    pub fn class_def(&self, key: &str) -> Option<&ClassDef> {
        self.classes.get(key).or_else(|| {
            let (i, _, frozen) = self.extensions.classes.get_full(key)?;
            Some(
                self.native_classes
                    .get(i)?
                    .get_or_init(|| Box::new(frozen.materialize()))
                    .as_ref(),
            )
        })
    }
    pub(crate) fn static_slot(&self, owner: &str, prop: &str) -> Option<&VarSlot> {
        self.classes
            .get(owner)
            .map(|c| &c.static_slots)
            .or_else(|| self.native_static_slots.get(owner))?
            .get(prop)
    }
    pub(crate) fn static_slots_mut(&mut self, owner: &str) -> &mut IndexMap<String, VarSlot> {
        if let Some(c) = self.classes.get_mut(owner) {
            &mut c.static_slots
        } else {
            self.native_static_slots
                .entry(owner.to_string())
                .or_default()
        }
    }
    pub(crate) fn static_value(&self, owner: &str, prop: &str) -> Option<&PhpValue> {
        self.static_slot(owner, prop)
            .and_then(|slot| match slot {
                VarSlot::Value(v) => Some(v),
                VarSlot::Ref(id) => self.refs.get(*id),
            })
            .or_else(|| self.class_def(owner)?.static_properties.get(prop))
    }

    pub fn new(extensions: Arc<ExtensionRegistry>, script_cache: ScriptCache) -> Self {
        let classes = IndexMap::new();
        let mut isolate = Self {
            arena: ObjectArena::default(),
            closures: ClosureArena::with_key(),
            refs: RefArena::with_key(),
            native_static_slots: Default::default(),
            global_refs: Default::default(),
            reference_constraints: Default::default(),
            argument_paths: None,
            has_container_refs: false,
            resources: ResourceArena::new(),
            superglobals: IndexMap::new(),
            frames: vec![CallFrame::default()],
            unwinds: Vec::new(),
            force_ast_control: false,
            disable_specialization: std::env::var_os("PHC_DISABLE_SPECIALIZATION")
                .is_some_and(|v| v == "1"),
            inline_caches: Default::default(),
            native_frames: Vec::new(),
            parked_registers: Vec::new(),
            bytecode_frames: Vec::new(),
            operator_counts: None,
            ctx_stack: vec![Arc::new(FileCtx::default())],
            functions: IndexMap::new(),
            classes,
            constants: IndexMap::new(),
            static_vars: IndexMap::new(),
            autoloaders: Vec::new(),
            autoloading: HashSet::new(),
            included_files: HashSet::new(),
            native_classes: (0..extensions.classes.len())
                .map(|_| Default::default())
                .collect(),
            extensions,
            script_cache,
            output: OutputBufferStack::new(),
            response: ResponseMeta::default(),
            session: SessionState::default(),
            sandbox: SandboxPolicy::default(),
            limits: ResourceLimits::default(),
            ini: IndexMap::new(),
            raw_body: Arc::new(Vec::new()),
            diagnostics: Vec::new(),
            error_handlers: Vec::new(),
            exception_handlers: Vec::new(),
            shutdown_functions: Vec::new(),
            last_error: None,
            error_reporting: E_ALL,
            display_errors: true,
            silence_depth: 0,
            current_line: 0,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            is_cli: true,
            argv: Vec::new(),
            services: FxHashMap::default(),
            capturing_declarations: false,
            declared_classes: Vec::new(),
            declared_functions: Vec::new(),
            started_at: Instant::now(),
            ext_state: ExtState::default(),
            ext_roots: FxHashMap::default(),
            native_called_class: None,
            request_failed: false,
            collecting_generator: false,
            generator_next_key: 0,
            cached_heap_bytes: 0,
            incremental_alloc_bytes: 0,
            peak_heap_bytes: 0,
            gc_alloc_count: 0,
            reconciled_arena_len: 0,
            native_allocation_charge: 0,
            constant_evaluations: Vec::new(),
            generator_items: None,
            anonymous_seq: 0,
            class_aliases: IndexMap::new(),
            in_error_handler: false,
            active_fiber: None,
            fiber_threads: 0,
            next_memory_check: 0,
            plain_object_gc_at: None,
            plain_object_gc_claimed: false,
            gc: crate::heap::GcState::default(),
            returned_reference: None,
            native_reference_requested: false,
        };
        for name in SUPERGLOBAL_NAMES {
            if *name != "GLOBALS" {
                isolate
                    .superglobals
                    .insert((*name).to_string(), PhpValue::empty_array());
            }
        }
        isolate.superglobals.shift_remove("_SESSION");
        isolate
    }

    pub fn set_ext_roots(&mut self, key: &'static str, values: Vec<PhpValue>) {
        if values.is_empty() {
            self.ext_roots.remove(key);
        } else {
            self.ext_roots.insert(key, values);
        }
    }

    pub fn with_warm_state(mut self, warm: &WarmState) -> Self {
        self.constants.extend(warm.constants.clone());
        self.autoloaders = warm.autoloaders.clone();
        for (k, v) in &warm.functions {
            self.functions.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (k, v) in &warm.classes {
            self.classes.entry(k.clone()).or_insert_with(|| v.clone());
        }
        self
    }

    // ----- host services -----

    pub fn set_service<T: Any + Send + Sync>(&mut self, service: Arc<T>) {
        self.services.insert(TypeId::of::<T>(), service);
    }

    pub fn service<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.services
            .get(&TypeId::of::<T>())
            .and_then(|s| Arc::clone(s).downcast::<T>().ok())
    }

    // ----- context helpers -----

    pub fn current_ctx(&self) -> Arc<FileCtx> {
        self.ctx_stack
            .last()
            .cloned()
            .unwrap_or_else(|| Arc::new(FileCtx::default()))
    }

    pub fn current_file(&self) -> String {
        self.ctx_stack
            .last()
            .and_then(|c| c.file_path.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Standard input code".to_string())
    }

    pub fn frame(&self) -> &CallFrame {
        self.frames
            .last()
            .expect("isolate always has a global frame")
    }

    pub fn frame_mut(&mut self) -> &mut CallFrame {
        self.frames
            .last_mut()
            .expect("isolate always has a global frame")
    }

    pub fn echo(&mut self, s: &str) {
        self.output.write_str(s);
    }

    pub fn ini_get(&self, key: &str) -> Option<&str> {
        self.ini.get(key).map(String::as_str)
    }

    // ----- variables -----

    pub fn read_var(&self, name: &str) -> Option<PhpValue> {
        if name == "this" {
            return self.frame().this_obj.map(PhpValue::Object);
        }
        if is_superglobal_name(name) {
            if name == "GLOBALS" {
                return Some(self.globals_array());
            }
            return self
                .global_refs
                .get(name)
                .and_then(|id| self.refs.get(*id))
                .or_else(|| self.superglobals.get(name))
                .map(|v| self.reference_snapshot(v));
        }
        match self.frame().vars.get(name)? {
            VarSlot::Value(v) => Some(self.reference_snapshot(v)),
            VarSlot::Ref(id) => self.refs.get(*id).map(|v| self.reference_snapshot(v)),
        }
    }

    pub fn set_var(&mut self, name: &str, value: PhpValue) {
        let alloc = match &value {
            PhpValue::String(s) => 24 + s.len(),
            PhpValue::Array(a) => 48 + a.len() * 32,
            _ => 0,
        };
        if alloc > 0 {
            self.record_alloc(alloc);
        }
        if is_superglobal_name(name) {
            if name != "GLOBALS" {
                self.superglobals.insert(name.to_string(), value);
            }
            return;
        }
        let frame = self
            .frames
            .last_mut()
            .expect("isolate always has a global frame");
        match frame.vars.get(name) {
            Some(VarSlot::Ref(id)) => {
                if let Some(cell) = self.refs.get_mut(*id) {
                    *cell = value;
                }
            }
            _ => {
                frame.vars.insert(name.to_string(), VarSlot::Value(value));
            }
        }
    }

    pub fn unset_var(&mut self, name: &str) {
        if is_superglobal_name(name) {
            self.global_refs.remove(name);
            self.superglobals.shift_remove(name);
            return;
        }
        self.frame_mut().vars.shift_remove(name);
    }

    /// Converts a variable in frame `frame_idx` into a shared reference cell and returns it.
    pub fn make_var_ref_in(&mut self, frame_idx: usize, name: &str) -> RefId {
        let existing = self.frames[frame_idx].vars.get(name).cloned();
        match existing {
            Some(VarSlot::Ref(id)) if self.refs.contains_key(id) => id,
            Some(VarSlot::Value(v)) => {
                let id = self.refs.insert(v);
                self.frames[frame_idx]
                    .vars
                    .insert(name.to_string(), VarSlot::Ref(id));
                id
            }
            _ => {
                let id = self.refs.insert(PhpValue::Null);
                self.frames[frame_idx]
                    .vars
                    .insert(name.to_string(), VarSlot::Ref(id));
                id
            }
        }
    }

    pub fn make_var_ref(&mut self, name: &str) -> RefId {
        let idx = self.frames.len() - 1;
        self.make_var_ref_in(idx, name)
    }

    pub fn bind_ref(&mut self, name: &str, id: RefId) {
        self.frame_mut()
            .vars
            .insert(name.to_string(), VarSlot::Ref(id));
    }

    pub fn current_vars_array(&self) -> PhpArray {
        let mut arr = PhpArray::new();
        for (k, slot) in &self.frame().vars {
            let v = match slot {
                VarSlot::Value(v) => v.clone(),
                VarSlot::Ref(id) => self.refs.get(*id).cloned().unwrap_or_default(),
            };
            arr.insert(k.as_str(), v);
        }
        arr
    }

    fn globals_array(&self) -> PhpValue {
        let mut arr = PhpArray::new();
        for (k, slot) in &self.frames[0].vars {
            let v = match slot {
                VarSlot::Value(v) => v.clone(),
                VarSlot::Ref(id) => self.refs.get(*id).cloned().unwrap_or_default(),
            };
            arr.insert(k.as_str(), v);
        }
        for (k, v) in &self.superglobals {
            arr.insert(k.as_str(), v.clone());
        }
        PhpValue::from_array(arr)
    }

    // ----- l-value paths -----

    fn base_mut(&mut self, base: &LBase) -> Result<&mut PhpValue, String> {
        match base {
            LBase::Reference(id) => self
                .refs
                .get_mut(*id)
                .ok_or_else(|| "dangling reference".to_string()),
            LBase::Var(name) => {
                if name == "this" {
                    return Err("Cannot re-assign $this".to_string());
                }
                if let Some(global) = name.strip_prefix("\0g:") {
                    let frame = self
                        .frames
                        .first_mut()
                        .ok_or_else(|| "no global frame".to_string())?;
                    let slot = frame
                        .vars
                        .entry(global.to_string())
                        .or_insert(VarSlot::Value(PhpValue::Null));
                    return match slot {
                        VarSlot::Value(v) => Ok(v),
                        VarSlot::Ref(id) => {
                            let id = *id;
                            self.refs
                                .get_mut(id)
                                .ok_or_else(|| "dangling reference".to_string())
                        }
                    };
                }
                if is_superglobal_name(name) {
                    return Ok(self
                        .superglobals
                        .entry(name.clone())
                        .or_insert(PhpValue::Null));
                }
                let frame = self
                    .frames
                    .last_mut()
                    .ok_or_else(|| "no active frame".to_string())?;
                let slot = frame
                    .vars
                    .entry(name.clone())
                    .or_insert(VarSlot::Value(PhpValue::Null));
                match slot {
                    VarSlot::Value(v) => Ok(v),
                    VarSlot::Ref(id) => {
                        let id = *id;
                        self.refs
                            .get_mut(id)
                            .ok_or_else(|| "dangling reference".to_string())
                    }
                }
            }
            LBase::StaticProp(owner, prop) => {
                if let Some(c) = self.class_def(owner)
                    && (c.static_properties.contains_key(prop)
                        || c.properties.get(prop).is_some_and(|p| p.is_static))
                {
                    let initial = c
                        .static_properties
                        .get(prop)
                        .cloned()
                        .unwrap_or(PhpValue::Null);
                    match self
                        .static_slots_mut(owner)
                        .entry(prop.clone())
                        .or_insert(VarSlot::Value(initial))
                    {
                        VarSlot::Value(v) => Ok(v),
                        VarSlot::Ref(_) => Err("unresolved static reference".into()),
                    }
                } else {
                    Err(format!(
                        "Access to undeclared static property {owner}::${prop}"
                    ))
                }
            }
            LBase::Prop(id, prop) => self
                .arena
                .get_mut(*id)
                .and_then(|o| o.ensure_value(prop))
                .ok_or_else(|| "object no longer exists".to_string()),
        }
    }

    pub fn lvalue_mut(&mut self, path: &LPath) -> Result<&mut PhpValue, String> {
        let path = self.reference_path(path);
        let mut cur = self.base_mut(&path.base)?;
        for dim in &path.dims {
            if matches!(cur, PhpValue::Null | PhpValue::Bool(false)) {
                *cur = PhpValue::empty_array();
            }
            let taken = cur;
            let arr = match taken {
                PhpValue::Array(a) => Arc::make_mut(a),
                PhpValue::Object(_) => {
                    return Err("Cannot use object as array".to_string());
                }
                PhpValue::String(_) => {
                    return Err("String offset assignment is not supported".to_string());
                }
                _ => return Err("Cannot use a scalar value as an array".to_string()),
            };
            cur = match dim {
                Some(k) => arr.get_or_insert_null(k.clone()),
                None => arr.get_or_insert_null(arr.append_key()?),
            };
        }
        Ok(cur)
    }

    pub fn read_path(&self, path: &LPath) -> Option<PhpValue> {
        let path = self.reference_path(path);
        let mut cur: PhpValue = match &path.base {
            LBase::Reference(id) => self.refs.get(*id).map(|v| self.reference_snapshot(v))?,
            LBase::Var(name) => {
                if let Some(global) = name.strip_prefix("\0g:") {
                    match self.frames.first().and_then(|f| f.vars.get(global)) {
                        Some(VarSlot::Value(v)) => self.reference_snapshot(v),
                        Some(VarSlot::Ref(id)) => self
                            .refs
                            .get(*id)
                            .map(|v| self.reference_snapshot(v))
                            .unwrap_or_default(),
                        None => return None,
                    }
                } else {
                    self.read_var(name)?
                }
            }
            LBase::StaticProp(owner, prop) => self.static_value(owner, prop)?.clone(),
            LBase::Prop(id, prop) => self.arena.get(*id)?.value(prop)?.clone(),
        };
        for dim in &path.dims {
            let key = dim.as_ref()?;
            cur = match &cur {
                PhpValue::Array(a) => a.get(key)?.clone(),
                _ => return None,
            };
        }
        Some(self.reference_snapshot(&cur))
    }

    fn call_magic_set(
        &mut self,
        id: ObjectId,
        name: &str,
        value: PhpValue,
    ) -> Result<bool, VmSignal> {
        if !self
            .arena
            .get_mut(id)
            .is_some_and(|o| o.enter_magic(crate::arena::Magic::Set, name.to_string()))
        {
            return Ok(false);
        }
        let result = self.call_method(id, "__set", vec![PhpValue::from_string(name), value]);
        if let Some(o) = self.arena.get_mut(id) {
            o.leave_magic(crate::arena::Magic::Set, name);
        }
        result.map(|_| true)
    }

    pub fn write_path(&mut self, path: &LPath, value: PhpValue) -> Result<(), VmSignal> {
        let alloc = match &value {
            PhpValue::String(s) => 24 + s.len(),
            PhpValue::Array(a) => 48 + a.len() * 32,
            _ => 0,
        };
        if alloc > 0 {
            self.record_alloc(alloc);
        }
        if let (LBase::Var(name), [key]) = (&path.base, path.dims.as_slice())
            && !is_superglobal_name(name)
            && !name.starts_with('\0')
            && let Some(VarSlot::Value(PhpValue::Array(array))) =
                self.frame_mut().vars.get_mut(name)
            && key.as_ref().is_none_or(|k| array.reference(k).is_none())
        {
            let copied = if Arc::strong_count(array) > 1 {
                array.len() * 32
            } else {
                0
            };
            let array = Arc::make_mut(array);
            let before = array.len();
            match key {
                Some(k) => array.insert(k.clone(), value),
                None => match array.append_key() {
                    Ok(k) => array.insert(k, value),
                    Err(message) => return Err(self.throw_error("Error", message)),
                },
            }
            let growth = (array.len() - before)
                * (32
                    + match key {
                        Some(ArrayKey::Str(k)) => k.len(),
                        _ => 0,
                    });
            self.record_alloc(copied + growth);
            return Ok(());
        }
        if let Some((key, dims)) = path.dims.split_last() {
            let parent = LPath {
                base: path.base.clone(),
                dims: dims.to_vec(),
            };
            if let Some(PhpValue::String(s)) = self.read_path(&parent) {
                let Some(ArrayKey::Int(index)) = key else {
                    return Err(self.throw_error("TypeError", "Invalid string offset"));
                };
                let mut bytes = s.into_bytes();
                let pos = if *index < 0 {
                    bytes.len() as i64 + index
                } else {
                    *index
                };
                let Ok(pos) = usize::try_from(pos) else {
                    self.warn(&format!("Illegal string offset {index}"))?;
                    return Ok(());
                };
                let replacement = self.to_bytes_string(&value)?;
                let replacement = replacement.as_bytes();
                let Some(&first) = replacement.first() else {
                    return Err(self
                        .throw_error("Error", "Cannot assign an empty string to a string offset"));
                };
                if replacement.len() > 1 {
                    self.warn("Only the first byte will be assigned to the string offset")?;
                }
                if pos >= bytes.len() {
                    self.check_budget(pos.saturating_add(1))?;
                    bytes
                        .try_reserve(pos - bytes.len() + 1)
                        .map_err(|_| self.throw_error("Error", "String offset too large"))?;
                    bytes.resize(pos + 1, b' ');
                }
                bytes[pos] = first;
                return self.write_path(
                    &parent,
                    PhpValue::String(phc_value::PhpString::from_vec(bytes)),
                );
            }
        }
        let canonical = self.property_path(path);
        let path = &canonical;
        let normalized = self.reference_path(path);
        let constraints = if let LBase::Reference(id) = &normalized.base {
            self.reference_constraints
                .get(id)
                .cloned()
                .unwrap_or_default()
        } else {
            vec![]
        };
        let value = self.validate_reference_constraints(&constraints, &normalized.dims, value)?;
        if let LBase::Prop(id, name) = &path.base
            && path.dims.is_empty()
            && let Some((owner, p, _)) = self.property_contract(&path.base)
        {
            let class = self.object_class_lower(*id);
            if !self.property_visible(&owner, p.visibility)
                && self.find_method(&class, "__set").is_some()
                && self.call_magic_set(*id, Self::property_display_name(name), value.clone())?
            {
                return Ok(());
            }
        }
        let value = self.validate_property_write(path, value)?;
        if let (LBase::Prop(id, prop), true) = (&path.base, path.dims.is_empty()) {
            let (exists, class) = match self.arena.get(*id) {
                Some(o) => (o.has_property(prop), o.class_name.clone()),
                None => (true, String::new()),
            };
            let declared = self.property_contract(&path.base).is_some();
            let explicitly_unset = self.arena.get(*id).is_some_and(|o| o.was_unset(prop));
            if !exists
                && (!declared || explicitly_unset)
                && self
                    .find_method(&class.to_ascii_lowercase(), "__set")
                    .is_some()
                && self.call_magic_set(*id, Self::property_display_name(prop), value.clone())?
            {
                return Ok(());
            }
        }

        let result = self.lvalue_mut(path).map(|slot| *slot = value);
        result.map_err(|m| self.throw_error("Error", &m))?;
        Ok(())
    }

    pub fn unset_path(&mut self, path: &LPath) -> Result<(), VmSignal> {
        let canonical = self.property_path(path);
        let path = &canonical;
        if let LBase::Prop(id, key) = &path.base
            && path.dims.is_empty()
        {
            let overloaded = match self.property_contract(&path.base) {
                Some((owner, p, _)) => !self.property_visible(&owner, p.visibility),
                None => self.arena.get(*id).is_some_and(|o| !o.has_property(key)),
            };
            let name = Self::property_display_name(key);
            if overloaded
                && self
                    .find_method(&self.object_class_lower(*id), "__unset")
                    .is_some()
                && self
                    .arena
                    .get_mut(*id)
                    .is_some_and(|o| o.enter_magic(crate::arena::Magic::Unset, name.into()))
            {
                let result = self.call_method(*id, "__unset", vec![PhpValue::from_string(name)]);
                if let Some(o) = self.arena.get_mut(*id) {
                    o.leave_magic(crate::arena::Magic::Unset, name);
                }
                return result.map(|_| ());
            }
        }
        self.property_access(&path.base)?;
        if let Some((owner, p, _)) = self.property_contract(&path.base)
            && p.is_readonly
            && self
                .read_path(&LPath {
                    base: path.base.clone(),
                    dims: vec![],
                })
                .is_some()
        {
            return Err(self.throw_error(
                "Error",
                &format!("Cannot unset readonly property {owner}::${}", p.name),
            ));
        }
        let Some((last, parent_dims)) = path.dims.split_last() else {
            match &path.base {
                LBase::Reference(_) => {
                    return Err(self.throw_error("Error", "Cannot unset a reference cell directly"));
                }
                LBase::Var(name) => {
                    let previous = self.read_var(name);
                    self.unset_var(name);
                    if let Some(PhpValue::Object(id)) = previous {
                        let mut ctx = crate::CallContext::new(vec![], false, self.current_line);
                        let result = self.finalize_unset_object(id, &mut ctx);
                        self.drive_native(&mut ctx, result)?;
                    }
                }
                LBase::Prop(id, prop) => {
                    self.detach_property_constraint(&path.base);
                    if let Some(o) = self.arena.get_mut(*id) {
                        o.remove_property(prop);
                    }
                }
                LBase::StaticProp(..) => {
                    return Err(self.throw_error("Error", "Attempt to unset static property"));
                }
            }
            return Ok(());
        };
        let Some(key) = last.clone() else {
            return Err(self.throw_error("Error", "Cannot use [] for unsetting"));
        };
        let parent = LPath {
            base: path.base.clone(),
            dims: parent_dims.to_vec(),
        };
        if self.read_path(&parent).is_none() {
            return Ok(());
        }
        if let Ok(PhpValue::Array(a)) = self.lvalue_mut(&parent).map(|v| &mut *v) {
            Arc::make_mut(a).remove(&key);
        }
        Ok(())
    }

    // ----- diagnostics & errors -----

    pub fn record_diagnostic(&mut self, msg: String) {
        if self.diagnostics.len() < 10_000 {
            self.diagnostics.push(msg);
        }
    }

    /// Raises a PHP warning/notice/deprecation, honouring `@`, `error_reporting()` and
    /// `set_error_handler()`. A user handler may throw (e.g. `ErrorException`), which propagates.
    pub fn raise(&mut self, level: i64, message: &str) -> Result<(), VmSignal> {
        let mut ctx = crate::CallContext::new(vec![], false, self.current_line);
        let result = self.raise_native(level, message, &mut ctx);
        self.drive_native(&mut ctx, result).map(|_| ())
    }

    pub(crate) fn raise_native(
        &mut self,
        level: i64,
        message: &str,
        ctx: &mut crate::CallContext,
    ) -> Result<PhpValue, VmSignal> {
        let file = self.current_file();
        let line = self.current_line;
        self.last_error = Some(LastError {
            level,
            message: message.to_string(),
            file: file.clone(),
            line,
        });
        if self.silence_depth > 0 {
            return Ok(PhpValue::Bool(true));
        }
        if !self.in_error_handler
            && let Some(handler) = self.error_handlers.last().cloned()
            && !handler.is_null()
        {
            self.in_error_handler = true;
            let message = message.to_owned();
            return ctx.invoke(
                handler,
                vec![
                    PhpValue::Int(level),
                    PhpValue::from_string(&message),
                    PhpValue::from_string(&file),
                    PhpValue::Int(i64::from(line)),
                ],
                move |iso, _, result| {
                    iso.in_error_handler = false;
                    if matches!(result?.0, PhpValue::Bool(false)) {
                        iso.report_error(level, &message, &file, line)?;
                    }
                    Ok(PhpValue::Bool(true))
                },
            );
        }
        self.report_error(level, message, &file, line)?;
        Ok(PhpValue::Bool(true))
    }

    fn report_error(
        &mut self,
        level: i64,
        message: &str,
        file: &str,
        line: u32,
    ) -> Result<(), VmSignal> {
        if self.error_reporting & level == 0 {
            return Ok(());
        }
        let label = match level {
            E_WARNING | E_USER_WARNING => "Warning",
            E_NOTICE | E_USER_NOTICE => "Notice",
            E_DEPRECATED | E_USER_DEPRECATED => "Deprecated",
            _ => "Fatal error",
        };
        let text = format!("{label}: {message} in {file} on line {line}");
        self.record_diagnostic(format!("PHP {text}"));
        if self.display_errors {
            self.echo(&format!("\n{text}\n"));
        }
        Ok(())
    }

    pub fn warn(&mut self, message: &str) -> Result<(), VmSignal> {
        self.raise(E_WARNING, message)
    }

    pub fn deprecated(&mut self, message: &str) -> Result<(), VmSignal> {
        self.raise(E_DEPRECATED, message)
    }

    /// Backtraces observe live formal parameters and original extra arguments,
    /// including named extras which func_get_args deliberately excludes.
    pub fn trace_arguments(&self, frame: &CallFrame) -> PhpArray {
        let mut args = PhpArray::new();
        for (index, original) in frame.args.iter().enumerate() {
            let slot = frame
                .parameters
                .get(index)
                .filter(|p| !p.variadic)
                .and_then(|p| frame.vars.get(&p.name));
            let value = match slot {
                Some(VarSlot::Value(v)) => v,
                Some(VarSlot::Ref(id)) => self.refs.get(*id).unwrap_or(original),
                None => original,
            };
            args.push(self.reference_snapshot(value));
        }
        if let Some(PhpValue::Array(extra)) = &frame.named_variadic {
            for (key, value) in extra.iter() {
                if matches!(key, ArrayKey::Str(_)) {
                    args.insert(key.clone(), self.reference_snapshot(value));
                }
            }
        }
        args
    }

    /// Snapshot active PHP call sites before frames unwind.
    pub fn capture_trace(&self, include_args: bool) -> PhpValue {
        let mut trace = PhpArray::new();
        for frame in self.frames.iter().skip(1).rev() {
            let Some(function) = &frame.function_name else {
                continue;
            };
            let mut entry = PhpArray::new();
            entry.insert(
                "file",
                PhpValue::from_string(frame.caller.display_file().as_ref()),
            );
            entry.insert("line", PhpValue::Int(frame.caller_line.into()));
            entry.insert("function", PhpValue::from_string(function));
            if let Some(class) = &frame.class {
                entry.insert(
                    "class",
                    PhpValue::from_string(self.class_display_name(class)),
                );
                entry.insert(
                    "type",
                    PhpValue::from_string(if frame.this_obj.is_some() { "->" } else { "::" }),
                );
            }
            if include_args {
                entry.insert("args", PhpValue::from_array(self.trace_arguments(frame)));
            }
            trace.push(PhpValue::from_array(entry));
        }
        PhpValue::from_array(trace)
    }

    pub fn exception_trace(&self) -> PhpValue {
        let include_args = self
            .ini_get("zend.exception_ignore_args")
            .is_some_and(|v| matches!(v, "" | "0"));
        self.capture_trace(include_args)
    }

    /// Creates an exception object of a built-in or user class without running a constructor.
    pub fn create_exception(&mut self, class: &str, message: &str, code: i64) -> ObjectId {
        let lower = class.trim_start_matches('\\').to_ascii_lowercase();
        let class_name = self
            .class_def(&lower)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Error".to_string());
        let mut obj = PhpObject::new(class_name);
        obj.initialize_property("message".into(), PhpValue::from_string(message));
        obj.initialize_property("code".into(), PhpValue::Int(code));
        obj.initialize_property("file".into(), PhpValue::from_string(self.current_file()));
        obj.initialize_property("line".into(), PhpValue::Int(i64::from(self.current_line)));
        obj.initialize_property("previous".into(), PhpValue::Null);
        obj.initialize_property("trace".into(), self.exception_trace());
        self.arena.insert(obj)
    }

    pub fn throw_error(&mut self, class: &str, message: &str) -> VmSignal {
        VmSignal::Throw(self.create_exception(class, message, 0))
    }

    pub fn fatal(&self, message: impl Into<String>) -> VmSignal {
        VmSignal::Error(VmError::RuntimeError {
            message: message.into(),
            line: self.current_line,
        })
    }

    // ----- limits -----

    #[inline]
    pub(crate) fn record_alloc(&mut self, bytes: usize) {
        self.incremental_alloc_bytes = self.incremental_alloc_bytes.saturating_add(bytes);
        let cur = self.current_estimated_bytes();
        if cur > self.peak_heap_bytes {
            self.peak_heap_bytes = cur;
        }
    }

    #[inline]
    pub fn current_estimated_bytes(&self) -> usize {
        self.cached_heap_bytes
            .saturating_add(self.incremental_alloc_bytes)
            .saturating_add(self.arena.growth)
            .saturating_add(self.native_allocation_charge)
            .saturating_add(self.resources.estimated_bytes())
            .saturating_add(self.output.total_len())
    }

    pub fn reconcile_memory_accounting(&mut self) {
        let used = self.estimate_memory();
        self.cached_heap_bytes = used;
        self.arena.growth = 0;
        self.incremental_alloc_bytes = 0;
        self.native_allocation_charge = 0;
        self.gc_alloc_count = 0;
        self.reconciled_arena_len = self.arena.len();
        if used > self.peak_heap_bytes {
            self.peak_heap_bytes = used;
        }
    }

    pub fn check_budget(&mut self, additional: usize) -> Result<(), VmSignal> {
        self.check_control_budget()?;
        if self.limits.max_memory_bytes > 0 {
            let projected = self.current_estimated_bytes().saturating_add(additional);
            if projected >= self.limits.max_memory_bytes {
                if self.gc.enabled && !self.gc.running {
                    self.collect_cycles()?;
                } else {
                    self.reconcile_memory_accounting();
                }
                if self.cached_heap_bytes.saturating_add(additional) > self.limits.max_memory_bytes
                {
                    return Err(VmError::MemoryLimitExceeded {
                        line: self.current_line,
                    }
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Reserve bounded native output without walking the entire request heap
    /// for each tiny operation. The scan interval shrinks as the cached heap
    /// approaches its quota, with immediate checks at the quota boundary.
    pub fn reserve_native(&mut self, additional: usize) -> Result<(), VmSignal> {
        self.check_control_budget()?;
        if self.limits.max_memory_bytes == 0 {
            return Ok(());
        }
        let charge = self.native_allocation_charge.saturating_add(additional);
        let headroom = self
            .limits
            .max_memory_bytes
            .saturating_sub(self.cached_heap_bytes);
        let scan_interval = (headroom / 4).clamp(64 * 1024, 256 * 1024);
        if self.limits.current_ticks >= self.next_memory_check
            || charge >= scan_interval
            || charge > headroom
        {
            self.check_budget(additional)?;
            self.native_allocation_charge = additional;
        } else {
            self.native_allocation_charge = charge;
        }
        Ok(())
    }

    pub(crate) fn check_control_budget(&self) -> Result<(), VmSignal> {
        if self.output.exhausted {
            return Err(VmError::MemoryLimitExceeded {
                line: self.current_line,
            }
            .into());
        }
        if self
            .limits
            .cancelled
            .load(std::sync::atomic::Ordering::Relaxed)
            || self.limits.deadline.is_some_and(|d| Instant::now() >= d)
        {
            return Err(VmError::ExecutionLimitExceeded {
                line: self.current_line,
            }
            .into());
        }
        Ok(())
    }

    /// Check cooperative cancellation, deadline and the amortized native memory budget.
    pub fn check_native_budget(&mut self) -> Result<(), VmSignal> {
        self.check_control_budget()?;
        if self.limits.max_memory_bytes > 0
            && self.current_estimated_bytes() > self.limits.max_memory_bytes
        {
            self.check_budget(0)?;
        }
        Ok(())
    }

    pub fn remaining_memory(&self) -> usize {
        if self.limits.max_memory_bytes == 0 {
            usize::MAX / 4
        } else {
            self.limits
                .max_memory_bytes
                .saturating_sub(self.current_estimated_bytes())
        }
    }

    pub fn tick(&mut self) -> Result<(), VmSignal> {
        if self
            .limits
            .cancelled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(VmError::ExecutionLimitExceeded {
                line: self.current_line,
            }
            .into());
        }
        self.limits.current_ticks += 1;
        let ticks = self.limits.current_ticks;
        if self.limits.max_ticks > 0 && ticks > self.limits.max_ticks {
            return Err(VmSignal::Error(VmError::ExecutionLimitExceeded {
                line: self.current_line,
            }));
        }
        if ticks.is_multiple_of(1024) {
            if let Some(deadline) = self.limits.deadline
                && Instant::now() > deadline
            {
                return Err(VmSignal::Error(VmError::ExecutionLimitExceeded {
                    line: self.current_line,
                }));
            }
            let limit = self.limits.max_memory_bytes;
            if limit > 0 {
                let used = self.current_estimated_bytes();
                if used >= limit {
                    self.check_budget(0)?;
                } else if used >= limit - limit / 4
                    && self
                        .incremental_alloc_bytes
                        .saturating_add(self.arena.growth)
                        >= (limit / 32).max(64 * 1024)
                {
                    self.reconcile_memory_accounting();
                    self.check_budget(0)?;
                }
            }
        }
        Ok(())
    }

    /// O(1) `memory_get_usage()` backed by incremental allocation accounting.
    pub fn reported_memory_usage(&mut self) -> usize {
        let cur = self.current_estimated_bytes();
        if cur > self.peak_heap_bytes {
            self.peak_heap_bytes = cur;
        }
        cur
    }

    /// O(1) `memory_get_peak_usage()` backed by incremental allocation accounting.
    pub fn reported_peak_memory_usage(&self) -> usize {
        self.peak_heap_bytes.max(self.current_estimated_bytes())
    }

    /// `memory_reset_peak_usage()` resets peak usage to the current usage.
    pub fn reset_peak_memory_usage(&mut self) {
        self.peak_heap_bytes = self.current_estimated_bytes();
    }

    /// Coarse heap estimate used for the per-isolate memory quota. Walks live data
    /// iteratively (arbitrarily deep arrays are fine) and counts each shared copy-on-write
    /// array once.
    pub fn estimate_memory(&self) -> usize {
        let mut total = self.closures.len() * 128
            + self.output.total_len()
            + self.resources.estimated_bytes()
            + self.raw_body.len()
            + self.diagnostics.iter().map(String::len).sum::<usize>();
        let mut pending: Vec<&PhpValue> = Vec::new();
        for o in self.arena.values() {
            total += std::mem::size_of::<PhpObject>() + o.class_name.len();
            total += o.storage_bytes();
            pending.extend(o.slots().filter_map(|(_, slot)| match slot {
                VarSlot::Value(v) => Some(v),
                _ => None,
            }));
        }
        for slot in self.frames.iter().flat_map(|f| f.vars.values()) {
            match slot {
                VarSlot::Value(v) => pending.push(v),
                VarSlot::Ref(_) => total += 16,
            }
        }
        pending.extend(
            self.bytecode_frames
                .iter()
                .flat_map(|frame| frame.locals.iter()),
        );
        pending.extend(self.parked_registers.iter().filter_map(|slot| match slot {
            VarSlot::Value(v) => Some(v),
            VarSlot::Ref(_) => None,
        }));
        pending.extend(self.refs.values());
        pending.extend(self.superglobals.values());
        pending.extend(self.resources.php_values());
        let mut seen_arrays: HashSet<usize> = HashSet::new();
        while let Some(v) = pending.pop() {
            match v {
                PhpValue::String(s) => total += 24 + s.len(),
                PhpValue::Array(a) => {
                    if seen_arrays.insert(Arc::as_ptr(a) as usize) {
                        total += 48 + a.len() * 32 + a.reference_slots().count() * 64;
                        pending.extend(a.values());
                    }
                }
                _ => total += 16,
            }
        }
        total
    }

    // ----- includes & program execution -----

    pub fn resolve_include_path(&self, raw: &str) -> Option<PathBuf> {
        let p = Path::new(raw);
        if p.is_absolute() {
            return p.exists().then(|| p.to_path_buf());
        }
        let script_dir = self.current_ctx().dir();
        let mut candidates = Vec::new();
        candidates.push(self.cwd.join(p));
        if let Some(d) = &script_dir {
            candidates.push(d.join(p));
        }
        candidates.into_iter().find(|c| c.is_file())
    }

    pub fn include_file(
        &mut self,
        raw_path: &str,
        kind: IncludeKind,
    ) -> Result<PhpValue, VmSignal> {
        let fn_name = match kind {
            IncludeKind::Require => "require",
            IncludeKind::RequireOnce => "require_once",
            IncludeKind::Include => "include",
            IncludeKind::IncludeOnce => "include_once",
        };
        let is_require = matches!(kind, IncludeKind::Require | IncludeKind::RequireOnce);
        let resolved = self.script_cache.resolve_code(self, raw_path);
        let Some(canon) = (match resolved {
            Ok(path) => path,
            Err(msg) => {
                if is_require {
                    return Err(self.fatal(msg));
                }
                self.warn(&format!("{fn_name}(): {msg}"))?;
                return Ok(PhpValue::Bool(false));
            }
        }) else {
            let msg =
                format!("{fn_name}({raw_path}): Failed to open stream: No such file or directory");
            if is_require {
                return Err(self.fatal(format!(
                    "Uncaught Error: Failed opening required '{raw_path}'"
                )));
            }
            self.warn(&msg)?;
            return Ok(PhpValue::Bool(false));
        };
        if matches!(kind, IncludeKind::RequireOnce | IncludeKind::IncludeOnce)
            && self.included_files.contains(&canon)
        {
            return Ok(PhpValue::Bool(true));
        }
        self.included_files.insert(canon.clone());
        let program = match self.script_cache.load_script(&canon, &self.sandbox) {
            Ok(p) => p,
            Err(e) => {
                return Err(self.throw_error("ParseError", &e.to_string()));
            }
        };
        self.exec_with_context(
            program.program.clone(),
            program.ctx.clone(),
            Some(&program.entry),
        )
    }

    pub fn exec_program(&mut self, program: Arc<Program>) -> Result<PhpValue, VmSignal> {
        let unit = crate::compiled::CompiledUnit::build(program, &Arc::default(), 0)
            .map_err(|e| self.fatal(format!("Bytecode verification failed: {e}")))?;
        self.exec_with_context(unit.program.clone(), unit.ctx.clone(), Some(&unit.entry))
    }

    fn exec_with_context(
        &mut self,
        program: Arc<Program>,
        ctx: Arc<FileCtx>,
        entry: Option<&crate::compiled::CompiledBody>,
    ) -> Result<PhpValue, VmSignal> {
        self.ctx_stack.push(ctx);
        self.hoist_declarations(&program.statements);
        let main_boundary = self.plain_object_gc_at.is_some()
            && self.ctx_stack.len() == 2
            && self.frames.len() == 1
            && !std::mem::replace(&mut self.plain_object_gc_claimed, true);
        let result = if let Some(crate::compiled::CompiledBody::Verified(code)) = entry
            && !self.force_ast_control
        {
            self.execute_verified_stmt_chunk(code)
        } else {
            self.exec_block_with_boundaries(&program.statements, main_boundary)
        };
        self.ctx_stack.pop();
        match result {
            Ok(()) => Ok(PhpValue::Int(1)),
            Err(VmSignal::Return(v)) => Ok(v),
            Err(VmSignal::Goto(label)) => {
                Err(self.fatal(format!("'goto' to undefined label '{label}'")))
            }
            Err(e) => Err(e),
        }
    }

    /// Evaluate dynamically supplied PHP in the caller's variable/class scope.
    /// Declarations use a fresh file context and do not inherit namespace imports.
    pub fn eval_code(&mut self, code: &str) -> Result<PhpValue, VmSignal> {
        if self.ctx_stack.len() >= self.limits.max_call_depth
            || (self.limits.stack_base != 0
                && self
                    .limits
                    .stack_base
                    .abs_diff(crate::sapi::approx_stack_pointer())
                    .saturating_add(512 * 1024)
                    > self.limits.stack_budget_bytes)
        {
            return Err(self.fatal("Maximum call stack size exceeded while evaluating code"));
        }
        self.check_budget(code.len().saturating_mul(4))?;
        let path = PathBuf::from(format!(
            "{}({}) : eval()'d code",
            self.current_file(),
            self.current_line
        ));
        let source = format!("<?php {code}");
        crate::telemetry::Counter::Script.increment();
        let program = phc_syntax::parse_php_source(&source, Some(path))
            .map_err(|e| self.throw_error("ParseError", &e.to_string()))?;
        let mut ctx = scan_file_ctx(
            &program.statements,
            program.file_path,
            program.strict_types,
            None,
        );
        ctx.eval_source = true;
        self.ctx_stack.push(Arc::new(ctx));
        let function = self.frame_mut().function_name.take();
        let by_ref = std::mem::replace(&mut self.frame_mut().returns_reference, false);
        let returned = self.frame_mut().returned_reference.take();
        let line = self.current_line;
        self.hoist_declarations(&program.statements);
        let result = self.exec_block(&program.statements);
        self.current_line = line;
        self.frame_mut().function_name = function;
        self.frame_mut().returns_reference = by_ref;
        self.frame_mut().returned_reference = returned;
        self.ctx_stack.pop();
        match result {
            Ok(()) => Ok(PhpValue::Null),
            Err(VmSignal::Return(value)) => Ok(value),
            Err(VmSignal::Goto(label)) => {
                Err(self.fatal(format!("'goto' to undefined label '{label}'")))
            }
            Err(error) => Err(error),
        }
    }

    /// Runs `source` as the main script (used by tests, `phc run -r`, and embedding).
    pub fn execute_source(&mut self, source: &str, file_path: Option<PathBuf>) -> ExecutionOutcome {
        crate::telemetry::Counter::Script.increment();
        match phc_syntax::parse_php_source(source, file_path) {
            Ok(program) => {
                let program = Arc::new(program);
                self.execute_main_with(|iso| iso.exec_program(program))
            }
            Err(e) => {
                let msg = format!("PHP Parse error:  {e}");
                if self.display_errors {
                    self.echo(&format!("{msg}\n"));
                }
                self.record_diagnostic(msg.clone());
                self.response.status_code = 500;
                ExecutionOutcome {
                    exit_code: 255,
                    uncaught: None,
                    fatal: Some(msg),
                }
            }
        }
    }

    pub fn execute_main(&mut self, path: &Path) -> ExecutionOutcome {
        let path_str = path.display().to_string();
        if let Ok(canon) = path.canonicalize()
            && let Some(dir) = canon.parent()
            && !self.is_cli
        {
            self.cwd = dir.to_path_buf();
        }
        self.execute_main_with(move |iso| iso.include_file(&path_str, IncludeKind::Require))
    }

    fn execute_main_with<F>(&mut self, run: F) -> ExecutionOutcome
    where
        F: FnOnce(&mut Self) -> Result<PhpValue, VmSignal>,
    {
        self.output.set_limit(self.limits.max_memory_bytes);
        if self.limits.stack_base == 0 {
            self.limits.stack_base = crate::sapi::approx_stack_pointer();
        }
        let modules = self.extensions.modules.clone();
        for m in &modules {
            if let Err(e) = m.on_request_init(self) {
                self.record_diagnostic(format!("extension {} init failed: {e}", m.name()));
            }
        }
        let mut outcome = ExecutionOutcome::default();
        let result = run(self);
        self.settle_signal(result, &mut outcome);

        self.request_failed = outcome.fatal.is_some() || outcome.uncaught.is_some();
        let shutdown = std::mem::take(&mut self.shutdown_functions);
        for (callable, args) in shutdown {
            let r = self.call_callable(&callable, args).map(|_| PhpValue::Null);
            if matches!(r, Err(VmSignal::Exit(_))) {
                self.settle_signal(r, &mut outcome);
                break;
            }
            self.settle_signal(r, &mut outcome);
            self.request_failed = outcome.fatal.is_some() || outcome.uncaught.is_some();
        }

        if outcome.fatal.is_none()
            && outcome.uncaught.is_none()
            && let Err(signal) = self.check_budget(0)
        {
            self.settle_signal(Err(signal), &mut outcome);
        }
        self.request_failed = outcome.fatal.is_some() || outcome.uncaught.is_some();
        for m in modules.iter().rev() {
            if let Err(e) = m.on_request_shutdown(self) {
                self.record_diagnostic(format!("extension {} shutdown failed: {e}", m.name()));
                self.request_failed = true;
                self.response.status_code = 500;
            }
        }
        if self.request_failed && outcome.fatal.is_none() && outcome.uncaught.is_none() {
            outcome.fatal = Some("request shutdown failed".into());
            outcome.exit_code = 255;
        }
        outcome
    }

    fn settle_signal(
        &mut self,
        result: Result<PhpValue, VmSignal>,
        outcome: &mut ExecutionOutcome,
    ) {
        match result {
            Ok(_) | Err(VmSignal::Return(_)) => {}
            Err(VmSignal::Exit(code)) => outcome.exit_code = code,
            Err(VmSignal::Goto(label)) => {
                self.report_fatal(&format!("'goto' to undefined label '{label}'"), outcome)
            }
            Err(VmSignal::Break(_)) | Err(VmSignal::Continue(_)) => {
                self.report_fatal(
                    "'break' or 'continue' not in the loop or switch context",
                    outcome,
                );
            }
            Err(VmSignal::Throw(id)) => self.handle_uncaught(id, outcome),
            Err(VmSignal::Error(e)) => {
                let msg = match &e {
                    VmError::RuntimeError { message, .. } => message.clone(),
                    VmError::ExecutionLimitExceeded { .. } => {
                        "Maximum execution time exceeded".to_string()
                    }
                    VmError::MemoryLimitExceeded { .. } => {
                        format!(
                            "Allowed memory size of {} bytes exhausted",
                            self.limits.max_memory_bytes
                        )
                    }
                };
                self.report_fatal(&msg, outcome);
            }
        }
    }

    fn report_fatal(&mut self, msg: &str, outcome: &mut ExecutionOutcome) {
        let file = self.current_file();
        let line = self.current_line;
        self.last_error = Some(LastError {
            level: E_ERROR,
            message: msg.to_string(),
            file: file.clone(),
            line,
        });
        let text = format!("PHP Fatal error:  {msg} in {file} on line {line}");
        self.record_diagnostic(text.clone());
        if self.display_errors {
            self.echo(&format!("{text}\n"));
        }
        if !self.response.headers_sent {
            self.response.status_code = 500;
        }
        outcome.exit_code = 255;
        outcome.fatal = Some(msg.to_string());
    }

    fn handle_uncaught(&mut self, id: ObjectId, outcome: &mut ExecutionOutcome) {
        if let Some(handler) = self.exception_handlers.pop()
            && !handler.is_null()
        {
            let r = self.call_callable(&handler, vec![PhpValue::Object(id)]);
            match r {
                Ok(_) => {
                    outcome.exit_code = 255;
                    return;
                }
                Err(VmSignal::Exit(code)) => {
                    outcome.exit_code = code;
                    return;
                }
                Err(VmSignal::Throw(inner)) => {
                    self.handle_uncaught(inner, outcome);
                    return;
                }
                Err(other) => {
                    self.settle_signal(Err(other), outcome);
                    return;
                }
            }
        }
        let summary = self.describe_exception(id);
        let (file, line) = self.exception_location(id);
        let text = format!(
            "PHP Fatal error:  Uncaught {summary}\nStack trace:\n#0 {{main}}\n  thrown in {file} on line {line}"
        );
        self.record_diagnostic(text.clone());
        if self.display_errors {
            self.echo(&format!("{text}\n"));
        }
        if !self.response.headers_sent {
            self.response.status_code = 500;
        }
        outcome.exit_code = 255;
        outcome.uncaught = Some(summary);
    }

    pub fn describe_exception(&self, id: ObjectId) -> String {
        let Some(obj) = self.arena.get(id) else {
            return "unknown exception".to_string();
        };
        let msg = obj
            .value("message")
            .map(PhpValue::to_php_string)
            .unwrap_or_default();
        let (file, line) = self.exception_location(id);
        format!("{}: {msg} in {file}:{line}", obj.class_name)
    }

    pub fn exception_location(&self, id: ObjectId) -> (String, i64) {
        let Some(obj) = self.arena.get(id) else {
            return (String::new(), 0);
        };
        (
            obj.value("file")
                .map(PhpValue::to_php_string)
                .unwrap_or_default(),
            obj.value("line").map(PhpValue::to_int).unwrap_or(0),
        )
    }

    /// Final response body: closes any open output buffers in order.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output).finish_all()
    }
}

/// Collects namespace and `use` imports for a file (or braced namespace) before execution, so that
/// hoisted declarations resolve names exactly as they would after the `use` statements ran.
pub fn scan_file_ctx(
    stmts: &[Stmt],
    file_path: Option<PathBuf>,
    strict_types: bool,
    namespace: Option<String>,
) -> FileCtx {
    let mut ctx = FileCtx {
        unit: Default::default(),
        links: Default::default(),
        eval_source: false,
        file_path,
        namespace,
        imports: IndexMap::new(),
        function_imports: IndexMap::new(),
        constant_imports: IndexMap::new(),
        strict_types,
    };
    for stmt in stmts {
        match stmt {
            Stmt::Namespace { name, body: None } if ctx.namespace.is_none() => {
                ctx.namespace = name.clone().map(|n| n.trim_start_matches('\\').to_string());
            }
            Stmt::Use { imports } => {
                for (kind, full, alias) in imports {
                    ctx.add_import(*kind, full, alias);
                }
            }
            Stmt::Declare {
                strict_types: true, ..
            } => ctx.strict_types = true,
            _ => {}
        }
    }
    ctx
}
