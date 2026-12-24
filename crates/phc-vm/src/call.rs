#![forbid(unsafe_code)]

use crate::arena::{PhpObject, VarSlot};
use crate::eval::{CallFrame, RequestIsolate, VmSignal};
use crate::registry::{CallContext, FileCtx, NativeMethodFn, UserMethod};
use indexmap::IndexMap;
use phc_syntax::{CallArg, Expr, Param, Stmt};
use phc_value::{ArrayKey, ClosureId, ObjectId, PhpArray, PhpValue};
use std::sync::Arc;

pub type EvaluatedArgs = (
    Vec<PhpValue>,
    IndexMap<String, PhpValue>,
    Vec<crate::references::ArgumentPath>,
);

pub type CallResult = Result<(PhpValue, IndexMap<usize, PhpValue>), VmSignal>;

#[derive(Clone)]
pub enum MethodRef {
    User(UserMethod),
    Native(NativeMethodFn),
}

#[derive(Clone)]
pub struct Invocation {
    pub bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
    pub yields: bool,
    pub is_generator_body: bool,
    pub returns_reference: bool,
    pub display_name: String,
    pub func_name: String,
    pub params: Arc<Vec<Param>>,
    pub body: Arc<Vec<Stmt>>,
    pub ctx: Arc<FileCtx>,
    pub return_type: Option<String>,
    pub this: Option<ObjectId>,
    pub class: Option<String>,
    pub static_class: Option<String>,
    pub captured: Option<IndexMap<String, VarSlot>>,
}

impl Invocation {
    pub(crate) fn closure(c: crate::PhpClosure) -> Self {
        let display = match &c.bound_class {
            Some(cls) => format!("{cls}::{{closure}}"),
            None => "{closure}".to_string(),
        };
        Invocation {
            is_generator_body: false,
            bytecode: c.ctx.unit.compiled().and_then(|u| u.closure_code(&c.body)),
            yields: c.yields,
            returns_reference: c.returns_reference,
            display_name: display,
            func_name: "{closure}".into(),
            params: c.params,
            body: c.body,
            ctx: c.ctx,
            return_type: c.return_type,
            this: c.bound_this,
            class: c.bound_class.clone(),
            static_class: c.static_class.or(c.bound_class),
            captured: Some(c.captured),
        }
    }

    pub(crate) fn function(def: &crate::registry::UserFunctionDef) -> Self {
        Invocation {
            is_generator_body: false,
            bytecode: def.bytecode.clone(),
            yields: def.yields,
            returns_reference: def.returns_reference,
            display_name: def.name.clone(),
            func_name: def.name.clone(),
            params: def.params.clone(),
            body: def.body.clone(),
            ctx: def.ctx.clone(),
            return_type: def.return_type.clone(),
            this: None,
            class: None,
            static_class: None,
            captured: None,
        }
    }
}

impl Invocation {
    pub(crate) fn method(
        m: crate::registry::UserMethod,
        body: Arc<Vec<Stmt>>,
        this: Option<ObjectId>,
        static_class: &str,
        display: String,
    ) -> Self {
        Invocation {
            is_generator_body: false,
            bytecode: m.bytecode,
            yields: m.yields,
            returns_reference: m.decl.returns_reference,
            display_name: display,
            func_name: m.decl.name.clone(),
            params: Arc::clone(&m.params),
            body,
            ctx: Arc::clone(&m.ctx),
            return_type: m.decl.return_type.clone(),
            this: if m.decl.is_static { None } else { this },
            class: Some(m.owner.clone()),
            static_class: Some(static_class.to_string()),
            captured: None,
        }
    }
}

const SCALAR_TYPES: &[&str] = &[
    "null", "int", "float", "string", "bool", "array", "false", "true", "void", "never",
];

// PHP prints union members in canonical order in diagnostics, regardless
// of their order in the declaration.
fn diagnostic_type(hint: &str) -> String {
    let mut parts: Vec<_> = hint.split('|').map(str::trim).collect();
    parts.sort_by_key(|part| match part.to_ascii_lowercase().as_str() {
        "callable" => 1,
        "object" => 2,
        "array" => 3,
        "string" => 4,
        "int" => 5,
        "float" => 6,
        "bool" | "true" | "false" => 7,
        "null" => 8,
        _ => 0,
    });
    if let [ty, "null"] = parts.as_slice() {
        return format!("?{ty}");
    }
    parts.join("|")
}

impl RequestIsolate {
    // ----- arguments -----

    pub(crate) fn method_parameters(&self, class: &str, method: &str) -> Option<Arc<Vec<Param>>> {
        match self.find_method(class, &method.to_ascii_lowercase())? {
            (MethodRef::User(m), _) => Some(m.params),
            _ => None,
        }
    }

    pub(crate) fn callable_parameters(&self, value: &PhpValue) -> Option<Arc<Vec<Param>>> {
        match value {
            PhpValue::Closure(id) => {
                let closure = self.closures.get(*id)?;
                if let Some(target) = &closure.target {
                    self.callable_parameters(target)
                } else {
                    Some(Arc::clone(&closure.params))
                }
            }
            PhpValue::Object(id) => {
                self.method_parameters(&self.object_class_lower(*id), "__invoke")
            }
            PhpValue::String(name) => {
                let name = name.as_str()?;
                if let Some((class, method)) = name.split_once("::") {
                    return self.method_parameters(&class.to_ascii_lowercase(), method);
                }
                let (primary, fallback) = self.current_ctx().resolve_function(name);
                std::iter::once(primary).chain(fallback).find_map(|n| {
                    self.functions
                        .get(&n.to_ascii_lowercase())
                        .map(|f| Arc::clone(&f.params))
                        .or_else(|| {
                            self.extensions
                                .function_parameters
                                .get(&n.to_ascii_lowercase())
                                .cloned()
                        })
                })
            }
            PhpValue::Array(a) => {
                let class = match a.get_int(0)? {
                    PhpValue::Object(id) => self.object_class_lower(*id),
                    PhpValue::String(name) => name.as_str()?.to_ascii_lowercase(),
                    _ => return None,
                };
                self.method_parameters(&class, &a.get_int(1)?.to_php_string())
            }
            _ => None,
        }
    }

    /// Preserve ordinary read semantics while recording locations without evaluating effects twice.
    fn eval_argument_value(
        &mut self,
        expr: &Expr,
    ) -> Result<(PhpValue, Option<crate::eval::LPath>), VmSignal> {
        use crate::eval::{LBase, LPath};
        match expr {
            Expr::FunctionCall { .. } | Expr::MethodCall { .. } | Expr::StaticCall { .. } => {
                self.returned_reference = None;
                let value = self.eval(expr)?;
                let path = self.returned_reference.take().map(|id| LPath {
                    base: LBase::Reference(id),
                    dims: vec![],
                });
                Ok((value, path))
            }
            Expr::Variable(name) => Ok((
                self.eval(expr)?,
                Some(LPath {
                    base: LBase::Var(name.clone()),
                    dims: vec![],
                }),
            )),
            Expr::VariableVariable(inner) => {
                let n = self.eval(inner)?;
                let name = self.to_str(&n)?;
                let value = self.eval(&Expr::Variable(name.clone()))?;
                Ok((
                    value,
                    Some(LPath {
                        base: LBase::Var(name),
                        dims: vec![],
                    }),
                ))
            }
            Expr::ArrayDimFetch {
                target,
                index: Some(index),
            } => {
                let (container, path) = self.eval_argument_value(target)?;
                let key = self.eval(index)?;
                let value = self.read_dim(&container, &key)?;
                let path = if matches!(container, PhpValue::Array(_)) {
                    if let Some(mut path) = path {
                        path.dims.push(Some(self.array_key(&key)?));
                        Some(path)
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok((value, path))
            }
            Expr::PropertyFetch {
                target,
                property,
                nullsafe,
            } => {
                let target = self.eval(target)?;
                if *nullsafe && target.is_null() {
                    return Ok((PhpValue::Null, None));
                }
                let name = self.member_name(property)?;
                let value = self.read_property(&target, &name)?;
                let path = match target {
                    PhpValue::Object(id) => Some(LPath {
                        base: LBase::Prop(id, name),
                        dims: vec![],
                    }),
                    _ => None,
                };
                Ok((value, path))
            }
            Expr::StaticProperty { .. } => {
                let path = self.resolve_lpath(expr)?;
                self.property_access(&path.base)?;
                let value = self.read_initialized_property(&path)?;
                Ok((value, Some(path)))
            }
            _ => Ok((self.eval(expr)?, None)),
        }
    }

    pub fn eval_args(
        &mut self,
        args: &[CallArg],
        params: Option<&[Param]>,
    ) -> Result<EvaluatedArgs, VmSignal> {
        self.eval_call_args(args, params, None)
    }

    pub(crate) fn eval_call_args(
        &mut self,
        args: &[CallArg],
        params: Option<&[Param]>,
        callee: Option<&str>,
    ) -> Result<EvaluatedArgs, VmSignal> {
        let mut positional = Vec::new();
        let mut named = IndexMap::new();
        let mut paths = Vec::new();
        for arg in args {
            let parameter = params.and_then(|ps| {
                arg.name
                    .as_ref()
                    .and_then(|n| ps.iter().find(|p| &p.name == n))
                    .or_else(|| ps.get(positional.len()))
                    .or_else(|| ps.last().filter(|p| p.variadic))
            });
            let (value, path) = if let Some(param) = parameter.filter(|p| p.by_ref && !arg.unpack) {
                if let Some(name) = callee
                    && !self.is_lvalue_expr(&arg.value)
                    && !matches!(
                        arg.value,
                        Expr::MethodCall { .. }
                            | Expr::FunctionCall { .. }
                            | Expr::StaticCall { .. }
                    )
                {
                    return Err(self.throw_error(
                        "Error",
                        &format!(
                            "{name}(): Argument #{} (${}) could not be passed by reference",
                            positional.len() + 1,
                            param.name
                        ),
                    ));
                }
                let path = self.resolve_lpath(&arg.value)?;
                let id = self.make_path_ref(&path)?;
                (
                    self.refs.get(id).cloned().unwrap_or_default(),
                    Some(crate::eval::LPath {
                        base: crate::eval::LBase::Reference(id),
                        dims: vec![],
                    }),
                )
            } else {
                self.eval_argument_value(&arg.value)?
            };
            if arg.unpack {
                let array = match &value {
                    PhpValue::Array(a) => Some(a.clone()),
                    _ => None,
                };
                let entries = self.iterate_to_vec(value)?;
                for (key, value) in entries {
                    let mut item_path = path.as_ref().map(|p| {
                        let mut p = p.clone();
                        p.dims.push(Some(ArrayKey::from_value(&key)));
                        self.reference_path(&p)
                    });
                    if let Some(array) = &array {
                        let key = ArrayKey::from_value(&key);
                        if let Some(id) = array.reference(&key) {
                            item_path = Some(crate::eval::LPath {
                                base: crate::eval::LBase::Reference(id),
                                dims: vec![],
                            });
                        } else if item_path.is_none() {
                            // Temporary array elements are valid reference arguments too.
                            let id = self.refs.insert(value.clone());
                            item_path = Some(crate::eval::LPath {
                                base: crate::eval::LBase::Reference(id),
                                dims: vec![],
                            });
                        }
                    }
                    let param = params.and_then(|ps| match &key {
                        PhpValue::String(name) => ps
                            .iter()
                            .find(|p| Some(p.name.as_str()) == name.as_str())
                            .or_else(|| ps.last().filter(|p| p.variadic)),
                        _ => ps
                            .get(positional.len())
                            .or_else(|| ps.last().filter(|p| p.variadic)),
                    });
                    if param.is_some_and(|p| p.by_ref)
                        && let Some(p) = &item_path
                    {
                        let id = self.make_path_ref(p)?;
                        item_path = Some(crate::eval::LPath {
                            base: crate::eval::LBase::Reference(id),
                            dims: vec![],
                        });
                    }
                    match key {
                        PhpValue::String(name) => {
                            paths.push(crate::references::ArgumentPath {
                                position: None,
                                name: Some(name.to_string()),
                                path: item_path,
                            });
                            named.insert(name.to_string(), value);
                        }
                        _ => {
                            paths.push(crate::references::ArgumentPath {
                                position: Some(positional.len()),
                                name: None,
                                path: item_path,
                            });
                            positional.push(value);
                        }
                    }
                }
            } else if let Some(name) = &arg.name {
                paths.push(crate::references::ArgumentPath {
                    position: None,
                    name: Some(name.clone()),
                    path,
                });
                named.insert(name.clone(), value);
            } else {
                paths.push(crate::references::ArgumentPath {
                    position: Some(positional.len()),
                    name: None,
                    path,
                });
                positional.push(value);
            }
        }
        Ok((positional, named, paths))
    }

    pub fn apply_evaluated_writebacks(
        &mut self,
        paths: &[crate::references::ArgumentPath],
        writebacks: IndexMap<usize, PhpValue>,
    ) -> Result<(), VmSignal> {
        for (index, value) in writebacks {
            if let Some(path) = paths
                .iter()
                .find(|p| p.position == Some(index))
                .and_then(|p| p.path.as_ref())
            {
                self.write_path(path, value)?;
            }
        }
        Ok(())
    }

    pub fn apply_writebacks(
        &mut self,
        args: &[CallArg],
        writebacks: IndexMap<usize, PhpValue>,
    ) -> Result<(), VmSignal> {
        for (idx, value) in writebacks {
            let Some(arg) = args.get(idx) else { continue };
            if arg.unpack || arg.name.is_some() || !self.is_lvalue_expr(&arg.value) {
                continue;
            }
            if args[..idx].iter().any(|a| a.unpack || a.name.is_some()) {
                continue;
            }
            self.assign_to(&arg.value, value)?;
        }
        Ok(())
    }

    // ----- user code invocation -----

    pub(crate) fn check_user_depth(&mut self) -> Result<(), VmSignal> {
        self.returned_reference = None;
        if self.frames.len() >= self.limits.max_call_depth {
            return Err(self.fatal(format!(
                "Maximum function nesting level of '{}' reached, aborting!",
                self.limits.max_call_depth
            )));
        }
        if self.limits.stack_exhausted() {
            return Err(self.fatal(format!(
                "Maximum call stack size of {} bytes reached at nesting level {}. Infinite recursion?",
                self.limits.stack_budget_bytes,
                self.frames.len()
            )));
        }
        Ok(())
    }

    pub fn invoke_user(
        &mut self,
        mut inv: Invocation,
        positional: Vec<PhpValue>,
        mut named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        self.check_user_depth()?;
        if inv.yields && !inv.is_generator_body {
            // `: \Generator` describes the object returned to the caller, not the
            // implicit null / `return` inside the generator body (that's getReturn()).
            let rt = inv.return_type.clone();
            let display = inv.display_name.clone();
            let strict = inv.ctx.strict_types;
            let generator = self.make_generator(inv, positional, named)?;
            let generator = match rt.as_deref() {
                Some(rt) => self.coerce_return(generator, rt, strict, &display)?,
                None => generator,
            };
            return Ok((generator, IndexMap::new()));
        }
        let direct_refs = self.begin_user(&mut inv, positional, &mut named)?;
        let result = self.run_bound(&inv);
        self.finish_user(&inv, direct_refs, result)
    }

    pub(crate) fn begin_user(
        &mut self,
        inv: &mut Invocation,
        positional: Vec<PhpValue>,
        named: &mut IndexMap<String, PhpValue>,
    ) -> Result<bool, VmSignal> {
        let incoming = self.argument_paths.take();
        let direct_refs = incoming.is_some();
        // Build the final variable table directly, while paths still refer to the caller.
        let mut vars: crate::fast_hash::FxIndexMap<String, VarSlot> =
            inv.captured.take().into_iter().flatten().collect();
        if let Some(paths) = &incoming {
            for (i, param) in inv.params.iter().enumerate().filter(|(_, p)| p.by_ref) {
                if param.variadic {
                    let mut rest = PhpArray::new();
                    for provided in paths.iter().filter(|p| {
                        p.position.is_some_and(|n| n >= i)
                            || p.name
                                .as_ref()
                                .is_some_and(|n| !inv.params[..i].iter().any(|p| &p.name == n))
                    }) {
                        let Some(path) = &provided.path else {
                            return Err(
                                self.throw_error("Error", "Argument cannot be passed by reference")
                            );
                        };
                        let id = self.make_path_ref(path)?;
                        let key = provided
                            .name
                            .as_ref()
                            .map(|n| ArrayKey::from_str_canonical(n))
                            .unwrap_or_else(|| ArrayKey::Int(rest.next_integer_key()));
                        rest.insert(key.clone(), self.refs.get(id).cloned().unwrap_or_default());
                        rest.bind_reference(key, id);
                    }
                    vars.insert(
                        param.name.clone(),
                        VarSlot::Value(PhpValue::from_array(rest)),
                    );
                    self.has_container_refs = true;
                    continue;
                }
                let provided = paths.iter().find(|p| {
                    p.position == Some(i) || p.name.as_deref() == Some(param.name.as_str())
                });
                if let Some(provided) = provided {
                    let Some(path) = &provided.path else {
                        return Err(
                            self.throw_error("Error", "Argument cannot be passed by reference")
                        );
                    };
                    let id = self.make_path_ref(path)?;
                    vars.insert(param.name.clone(), VarSlot::Ref(id));
                }
            }
        }
        let caller = self.current_ctx();
        let caller_line = self.current_line;
        let positional_count = positional.len();
        self.frames.push(CallFrame {
            caller: Arc::clone(&caller),
            caller_line,
            parameters: Arc::clone(&inv.params),
            named_variadic: None,
            returns_reference: inv.returns_reference,
            returned_reference: None,
            vars,
            this_obj: inv.this,
            class: inv.class.take(),
            static_class: inv.static_class.take(),
            function_name: Some(std::mem::take(&mut inv.func_name)),
            args: positional,
        });
        self.ctx_stack.push(Arc::clone(&inv.ctx));
        let caller_file = caller.display_file();
        let result = self.bind_parameters(
            inv,
            positional_count,
            named,
            caller.strict_types,
            caller_line,
            &caller_file,
        );
        if let Err(error) = result {
            self.ctx_stack.pop();
            self.frames.pop();
            self.current_line = caller_line;
            return Err(error);
        }
        Ok(direct_refs)
    }

    pub(crate) fn finish_user(
        &mut self,
        inv: &Invocation,
        direct_refs: bool,
        mut result: Result<PhpValue, VmSignal>,
    ) -> CallResult {
        let caller_line = self.frame().caller_line;
        let reference = self.frame().returned_reference;
        if let (Some(id), Ok(value)) = (reference, &result)
            && let Err(e) = self.write_path(
                &crate::eval::LPath {
                    base: crate::eval::LBase::Reference(id),
                    dims: vec![],
                },
                value.clone(),
            )
        {
            result = Err(e);
        }
        let mut out = IndexMap::new();
        if result.is_ok() && !direct_refs {
            for (i, p) in inv.params.iter().enumerate() {
                if p.by_ref
                    && !p.variadic
                    && let Some(v) = self.read_var(&p.name)
                {
                    out.insert(i, v);
                }
            }
        }
        self.ctx_stack.pop();
        self.frames.pop();
        self.current_line = caller_line;
        self.returned_reference = if result.is_ok() { reference } else { None };
        result.map(|v| (v, out))
    }

    fn bind_parameters(
        &mut self,
        inv: &Invocation,
        positional_count: usize,
        named: &mut IndexMap<String, PhpValue>,
        caller_strict: bool,
        caller_line: u32,
        caller_file: &str,
    ) -> Result<(), VmSignal> {
        let params = Arc::clone(&inv.params);
        let required = params
            .iter()
            .rposition(|p| p.default.is_none() && !p.variadic)
            .map(|i| i + 1)
            .unwrap_or(0);
        let has_variadic = params.iter().any(|p| p.variadic);
        if !has_variadic
            && let Some(k) = named
                .keys()
                .find(|key| !params.iter().any(|p| &p.name == *key))
        {
            return Err(self.throw_error("Error", &format!("Unknown named parameter ${k}")));
        }
        if !named.is_empty()
            && let Some(p) = params
                .iter()
                .take(positional_count)
                .find(|p| !p.variadic && named.contains_key(&p.name))
        {
            return Err(self.throw_error(
                "Error",
                &format!("Named parameter ${} overwrites previous argument", p.name),
            ));
        }
        let passed = positional_count + named.len();
        let actual_count = params
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.variadic && named.contains_key(&p.name))
            .map(|(i, _)| i + 1)
            .max()
            .unwrap_or(0)
            .max(positional_count);
        self.frame_mut().args.resize(actual_count, PhpValue::Null);

        for (i, p) in params.iter().enumerate() {
            if p.variadic {
                let mut rest = if p.by_ref {
                    match self.read_var(&p.name) {
                        Some(PhpValue::Array(a)) => (*a).clone(),
                        _ => PhpArray::new(),
                    }
                } else {
                    PhpArray::new()
                };
                if !p.by_ref {
                    for v in self.frame().args.iter().take(positional_count).skip(i) {
                        rest.push(v.clone());
                    }
                    for (k, v) in named.drain(..) {
                        rest.insert(k, v);
                    }
                } else {
                    named.clear();
                }
                if let Some(hint) = &p.type_hint {
                    let entries: Vec<_> = rest.iter().map(|(k, v)| (k, v.clone())).collect();
                    for (key, value) in entries {
                        let value = self.coerce_param(
                            value,
                            hint,
                            caller_strict,
                            i,
                            &p.name,
                            &inv.display_name,
                            caller_file,
                            caller_line,
                        )?;
                        if let Some(id) = rest.reference(&key) {
                            self.write_path(
                                &crate::eval::LPath {
                                    base: crate::eval::LBase::Reference(id),
                                    dims: vec![],
                                },
                                value.clone(),
                            )?;
                        }
                        rest.insert(key, value);
                    }
                }
                for (offset, value) in rest
                    .values()
                    .take(positional_count.saturating_sub(i))
                    .enumerate()
                {
                    self.frame_mut().args[i + offset] = value.clone();
                }
                let has_named = rest.len() > positional_count.saturating_sub(i);
                let value = PhpValue::from_array(rest);
                if has_named {
                    self.frame_mut().named_variadic = Some(value.clone());
                }
                self.set_var(&p.name, value);
                break;
            }
            let mut from_default = false;
            let value = if i < positional_count {
                self.frame().args[i].clone()
            } else if let Some(v) = named.shift_remove(&p.name) {
                v
            } else if let Some(d) = &p.default {
                from_default = true;
                self.eval(d)?
            } else {
                let qualifier = if has_variadic || required < params.len() {
                    "at least"
                } else {
                    "exactly"
                };
                return Err(self.throw_error(
                    "ArgumentCountError",
                    &format!(
                        "Too few arguments to function {}(), {passed} passed in {caller_file} on line {caller_line} and {qualifier} {required} expected",
                        inv.display_name
                    ),
                ));
            };
            let value =
                if p.by_ref && matches!(self.frame().vars.get(&p.name), Some(VarSlot::Ref(_))) {
                    self.read_var(&p.name).unwrap_or_default()
                } else {
                    value
                };
            let implicit_nullable = value.is_null() && matches!(p.default, Some(Expr::Null));
            let value = match &p.type_hint {
                Some(hint) if !(from_default || implicit_nullable) => self.coerce_param(
                    value,
                    hint,
                    caller_strict,
                    i,
                    &p.name,
                    &inv.display_name,
                    caller_file,
                    caller_line,
                )?,
                _ => value,
            };
            if p.promoted_visibility.is_some()
                && let Some(this) = inv.this
            {
                self.write_path(
                    &crate::eval::LPath {
                        base: crate::eval::LBase::Prop(this, p.name.clone()),
                        dims: vec![],
                    },
                    value.clone(),
                )?;
            }
            self.write_path(
                &crate::eval::LPath {
                    base: crate::eval::LBase::Var(p.name.clone()),
                    dims: vec![],
                },
                value,
            )?;
        }
        for (i, p) in params.iter().enumerate().take_while(|(_, p)| !p.variadic) {
            if i < self.frame().args.len()
                && let Some(value) = self.read_var(&p.name)
            {
                self.frame_mut().args[i] = value;
            }
        }

        Ok(())
    }

    pub(crate) fn run_bound(&mut self, inv: &Invocation) -> Result<PhpValue, VmSignal> {
        let returned = if !self.force_ast_control
            && let Some(bc) = &inv.bytecode
        {
            self.execute_bound_chunk(bc)?
        } else {
            match self.exec_block(&inv.body) {
                Ok(()) => None,
                Err(VmSignal::Return(v)) => Some(v),
                Err(VmSignal::Goto(label)) => {
                    return Err(self.fatal(format!("'goto' to undefined label '{label}'")));
                }
                Err(e) => return Err(e),
            }
        };
        self.validate_return(inv, returned)
    }

    pub(crate) fn validate_return(
        &mut self,
        inv: &Invocation,
        returned: Option<PhpValue>,
    ) -> Result<PhpValue, VmSignal> {
        if !inv.is_generator_body
            && returned.is_none()
            && let Some(rt) = &inv.return_type
            && !rt.eq_ignore_ascii_case("void")
        {
            return Err(self.throw_error(
                "TypeError",
                &format!(
                    "{}(): Return value must be of type {rt}, none returned",
                    inv.display_name
                ),
            ));
        }
        let returned = returned.unwrap_or_default();
        if inv.is_generator_body {
            return Ok(returned);
        }
        match &inv.return_type {
            Some(rt) => self.coerce_return(returned, rt, inv.ctx.strict_types, &inv.display_name),
            None => Ok(returned),
        }
    }

    #[allow(clippy::too_many_arguments)] // PHP TypeError compatibility needs argument and call-site metadata.
    fn coerce_param(
        &mut self,
        value: PhpValue,
        hint: &str,
        strict: bool,
        idx: usize,
        pname: &str,
        fname: &str,
        file: &str,
        line: u32,
    ) -> Result<PhpValue, VmSignal> {
        let coerced = self.checked_type_value(&value, hint, strict)?;
        match coerced {
            Some(v) => Ok(v),
            None => {
                let hint = diagnostic_type(hint);
                let given = self.value_type_for_error(&value);
                Err(self.throw_error(
                    "TypeError",
                    &format!(
                        "{fname}(): Argument #{} (${pname}) must be of type {hint}, {given} given, called in {file} on line {line}",
                        idx + 1
                    ),
                ))
            }
        }
    }

    fn coerce_return(
        &mut self,
        value: PhpValue,
        rt: &str,
        strict: bool,
        fname: &str,
    ) -> Result<PhpValue, VmSignal> {
        let valid_void = rt.eq_ignore_ascii_case("void") && value.is_null();
        if valid_void {
            return Ok(PhpValue::Null);
        }
        if !rt.eq_ignore_ascii_case("never")
            && !rt.eq_ignore_ascii_case("void")
            && let Some(v) = self.checked_type_value(&value, rt, strict)?
        {
            return Ok(v);
        }
        let rt = diagnostic_type(rt);
        let given = self.value_type_for_error(&value);
        Err(self.throw_error(
            "TypeError",
            &format!("{fname}(): Return value must be of type {rt}, {given} returned"),
        ))
    }

    pub(crate) fn checked_type_value(
        &mut self,
        value: &PhpValue,
        hint: &str,
        strict: bool,
    ) -> Result<Option<PhpValue>, VmSignal> {
        if matches!(
            value,
            PhpValue::Int(_) | PhpValue::Bool(_) | PhpValue::String(_) | PhpValue::Float(_)
        ) && hint.eq_ignore_ascii_case(value.type_name())
        {
            return Ok(Some(value.clone()));
        }
        if value.is_null() && hint.starts_with('?') {
            return Ok(Some(PhpValue::Null));
        }
        let parts: Vec<_> = hint
            .trim_start_matches('?')
            .split('|')
            .map(str::trim)
            .collect();
        // Preserve an exact alternative anywhere in a union before coercing another.
        for part in &parts {
            let exact = match part.to_ascii_lowercase().as_str() {
                "callable" => self.prepare_callable(value)?,
                "iterable" => {
                    matches!(value, PhpValue::Array(_))
                        || matches!(value, PhpValue::Object(id) if self.instance_of(&self.object_class_lower(*id), "traversable"))
                }
                _ => value.coerce_to_type(part, true).ok().is_some_and(|v| {
                    self.object_matches_hint(&v, part)
                        && std::mem::discriminant(&v) == std::mem::discriminant(value)
                }),
            };
            if exact {
                return Ok(Some(value.clone()));
            }
        }
        // The only strict scalar widening is int to float.
        if matches!(value, PhpValue::Int(_))
            && parts.iter().any(|p| p.eq_ignore_ascii_case("float"))
        {
            return Ok(Some(PhpValue::Float(value.to_float())));
        }
        if !strict
            && !matches!(
                value,
                PhpValue::Null | PhpValue::Closure(_) | PhpValue::Resource(_)
            )
        {
            // A decimal numeric string selects float in an int|float union.
            if let PhpValue::String(text) = value
                && let Some(text) = text.as_str()
                && parts.iter().any(|p| p.eq_ignore_ascii_case("int"))
                && parts.iter().any(|p| p.eq_ignore_ascii_case("float"))
                && text.trim().parse::<i64>().is_err()
                && let Ok(number) = text.trim().parse::<f64>()
                && number.is_finite()
            {
                return Ok(Some(PhpValue::Float(number)));
            }
            for preferred in ["int", "float", "string", "bool"] {
                if preferred == "string"
                    && parts.iter().any(|p| p.eq_ignore_ascii_case("string"))
                    && let PhpValue::Object(id) = value
                    && self
                        .find_method(&self.object_class_lower(*id), "__tostring")
                        .is_some()
                {
                    return Ok(Some(PhpValue::from_string(self.to_str(value)?)));
                }
                if parts.iter().any(|p| p.eq_ignore_ascii_case(preferred))
                    && let Ok(v) = value.coerce_to_type(preferred, false)
                {
                    return Ok(Some(v));
                }
            }
        }
        Ok(None)
    }

    fn object_matches_hint(&self, v: &PhpValue, hint: &str) -> bool {
        let class_lower = match v {
            PhpValue::Object(id) => self.object_class_lower(*id),
            PhpValue::Closure(_) => "closure".to_string(),
            _ => return true,
        };
        let ctx = self.current_ctx();
        for part in hint.trim_start_matches('?').split('|') {
            let p = part.trim();
            let pl = p.trim_start_matches('\\').to_ascii_lowercase();
            match pl.as_str() {
                "mixed" | "object" => return true,
                "callable" => {
                    if matches!(v, PhpValue::Closure(_))
                        || self.find_method(&class_lower, "__invoke").is_some()
                    {
                        return true;
                    }
                    continue;
                }
                "iterable" => {
                    if self.instance_of(&class_lower, "traversable") {
                        return true;
                    }
                    continue;
                }
                "self" | "static" | "parent" => {
                    let owner = self.frame().class.as_ref().map(|s| s.to_ascii_lowercase());
                    let target = match pl.as_str() {
                        "static" => self
                            .frame()
                            .static_class
                            .as_ref()
                            .map(|s| s.to_ascii_lowercase())
                            .or(owner),
                        "parent" => owner
                            .and_then(|c| self.class_def(&c).and_then(|c| c.parent.clone()))
                            .map(|s| s.to_ascii_lowercase()),
                        _ => owner,
                    };
                    if target.is_some_and(|t| self.instance_of(&class_lower, &t)) {
                        return true;
                    }
                    continue;
                }
                _ => {}
            }
            if SCALAR_TYPES.contains(&pl.as_str()) {
                continue;
            }
            let resolved = ctx.resolve_class(p).to_ascii_lowercase();
            if self.instance_of(&class_lower, &resolved) || self.instance_of(&class_lower, &pl) {
                return true;
            }
        }
        false
    }

    pub fn value_type_for_error(&self, v: &PhpValue) -> String {
        match v {
            PhpValue::Object(id) => self
                .arena
                .get(*id)
                .map(|o| o.class_name.clone())
                .unwrap_or_else(|| "object".into()),
            PhpValue::Closure(_) => "Closure".into(),
            other => other.type_name().into(),
        }
    }

    // ----- functions -----

    pub fn call_function_named(
        &mut self,
        raw: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        let ctx = self.current_ctx();
        let (primary, fallback) = ctx.resolve_function(raw);
        for name in std::iter::once(primary.clone()).chain(fallback) {
            let lower = name.to_ascii_lowercase();
            if let Some(def) = self.functions.get(&lower).cloned() {
                if named.is_empty()
                    && !def.yields
                    && !def.returns_reference
                    && def.return_type.is_none()
                    && def.params.iter().all(|p| p.type_hint.is_none())
                    && let Some(bc) = &def.bytecode
                    && !self.force_ast_control
                    && bc.frame_free()
                    && positional.len() == usize::from(bc.chunk().param_count)
                {
                    let v = self.execute_verified_chunk(bc, &positional)?;
                    return Ok((v, IndexMap::new()));
                }
                return self.invoke_user(Invocation::function(&def), positional, named);
            }
            if let Some(f) = self.extensions.functions.get(&lower).copied() {
                return self.call_native_function(f, positional, named, ctx.strict_types);
            }
        }
        Err(self.throw_error("Error", &format!("Call to undefined function {primary}()")))
    }

    pub(crate) fn call_native_function(
        &mut self,
        f: crate::registry::NativeFn,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
        strict: bool,
    ) -> CallResult {
        let argument_paths = self.argument_paths.take().unwrap_or_default();
        self.check_native_budget()?;
        let mut cctx = CallContext::new(positional, strict, self.current_line);
        cctx.named_args = named;
        cctx.argument_paths = argument_paths;
        self.returned_reference = None;
        let outcome = f(self, &mut cctx);
        let v = self.drive_native(&mut cctx, outcome)?;
        self.returned_reference = None;
        self.check_native_budget()?;
        Ok((v, cctx.ref_writebacks))
    }

    pub fn function_exists(&self, name: &str) -> bool {
        let lower = name.trim_start_matches('\\').to_ascii_lowercase();
        self.functions.contains_key(&lower) || self.extensions.functions.contains_key(&lower)
    }

    // ----- callables -----

    /// Calls any PHP callable (closure, "func", "Class::method", [obj, 'm'], [Class, 'm'], invokable).
    pub fn call_callable(
        &mut self,
        callable: &PhpValue,
        args: Vec<PhpValue>,
    ) -> Result<PhpValue, VmSignal> {
        self.call_value(callable, args, IndexMap::new())
            .map(|(v, _)| v)
    }

    pub fn call_value(
        &mut self,
        callable: &PhpValue,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        match callable {
            PhpValue::Closure(cid) => self.call_closure(*cid, positional, named),
            PhpValue::String(s) => {
                let s = s.as_str().unwrap_or_default();
                if let Some((class, method)) = s.split_once("::") {
                    let lower = self.resolve_class_name_to_lower(&format!(
                        "\\{}",
                        class.trim_start_matches('\\')
                    ))?;
                    return self.call_static_method(&lower, method, positional, named, false);
                }
                let name = format!("\\{}", s.trim_start_matches('\\'));
                self.call_function_named(&name, positional, named)
            }
            PhpValue::Array(a) if a.len() == 2 => {
                let target = a.get_int(0).cloned().unwrap_or_default();
                let method = a
                    .get_int(1)
                    .map(PhpValue::to_php_string)
                    .unwrap_or_default();
                match target {
                    PhpValue::Object(id) => {
                        if let Some(m) = method.strip_prefix("parent::") {
                            let class = self.object_class_lower(id);
                            let parent = self
                                .class_def(&class)
                                .and_then(|c| c.parent.clone())
                                .unwrap_or_default()
                                .to_ascii_lowercase();
                            return self.dispatch_method(&parent, m, Some(id), positional, named);
                        }
                        self.call_method_full(id, &method, positional, named)
                    }
                    PhpValue::Closure(cid) => {
                        self.call_closure_method(cid, &method, positional, named)
                    }
                    PhpValue::String(class) => {
                        let class = class.as_str().unwrap_or_default();
                        let lowered = class.to_ascii_lowercase();
                        let forward = matches!(lowered.as_str(), "self" | "parent" | "static");
                        let lower = if forward {
                            self.resolve_class_name_to_lower(class)?
                        } else {
                            self.resolve_class_name_to_lower(&format!(
                                "\\{}",
                                class.trim_start_matches('\\')
                            ))?
                        };
                        self.call_static_method(&lower, &method, positional, named, forward)
                    }
                    _ => {
                        Err(self
                            .throw_error("Error", "Array callback must have exactly two elements"))
                    }
                }
            }
            PhpValue::Object(id) => self.call_method_full(*id, "__invoke", positional, named),
            other => {
                let tn = other.type_name();
                Err(self.throw_error("Error", &format!("Value of type {tn} is not callable")))
            }
        }
    }

    /// Autoload class targets using their source spelling before checking them.
    pub fn prepare_callable(&mut self, value: &PhpValue) -> Result<bool, VmSignal> {
        let class = match value {
            PhpValue::String(s) => s
                .as_str()
                .and_then(|s| s.split_once("::"))
                .map(|(c, _)| c.to_string()),
            PhpValue::Array(a) if a.len() == 2 => match a.get_int(0) {
                Some(PhpValue::String(c)) => Some(c.to_string()),
                _ => None,
            },
            _ => None,
        };
        if let Some(class) = class
            && !matches!(
                class.to_ascii_lowercase().as_str(),
                "self" | "parent" | "static"
            )
        {
            self.ensure_class(&class)?;
        }
        Ok(self.is_callable(value))
    }

    fn callable_method(&self, class: &str, name: &str, object: bool) -> bool {
        let name = name.to_ascii_lowercase();
        let accessible = |method: &MethodRef, owner: &str| match method {
            MethodRef::Native(_) => true,
            MethodRef::User(m) => {
                if m.decl.is_abstract {
                    return false;
                }
                let scope = self
                    .frame()
                    .class
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match m.decl.visibility {
                    phc_syntax::Visibility::Public => true,
                    phc_syntax::Visibility::Private => scope.eq_ignore_ascii_case(owner),
                    phc_syntax::Visibility::Protected => {
                        !scope.is_empty()
                            && (self.instance_of(&scope, owner) || self.instance_of(owner, &scope))
                    }
                }
            }
        };
        if let Some((method, owner)) = self.find_method(class, &name) {
            let is_static = match &method {
                MethodRef::User(m) => m.decl.is_static,
                MethodRef::Native(_) => self
                    .class_def(&owner)
                    .is_some_and(|c| c.static_native_methods.contains(&name)),
            };
            if !object && !is_static {
                return false;
            }
            if accessible(&method, &owner) {
                return true;
            }
        }
        let magic = if object { "__call" } else { "__callstatic" };
        self.find_method(class, magic)
            .is_some_and(|(method, owner)| accessible(&method, &owner))
    }

    pub fn is_callable(&self, v: &PhpValue) -> bool {
        match v {
            PhpValue::Closure(id) => self.closures.get(*id).is_some(),
            PhpValue::String(s) => match s.as_str().and_then(|s| s.split_once("::")) {
                Some((c, m)) => {
                    self.callable_method(&c.trim_start_matches('\\').to_ascii_lowercase(), m, false)
                }
                None => s.as_str().is_some_and(|s| self.function_exists(s)),
            },
            PhpValue::Array(a) if a.len() == 2 => {
                let Some(PhpValue::String(method)) = a.get_int(1) else {
                    return false;
                };
                let (class, object) = match a.get_int(0) {
                    Some(PhpValue::Object(id)) => (self.object_class_lower(*id), true),
                    Some(PhpValue::String(c)) => {
                        let lower = c
                            .as_str()
                            .unwrap_or_default()
                            .trim_start_matches('\\')
                            .to_ascii_lowercase();
                        let class = match lower.as_str() {
                            "self" => self
                                .frame()
                                .class
                                .clone()
                                .unwrap_or_default()
                                .to_ascii_lowercase(),
                            "static" => self
                                .frame()
                                .static_class
                                .clone()
                                .unwrap_or_default()
                                .to_ascii_lowercase(),
                            "parent" => self
                                .frame()
                                .class
                                .as_ref()
                                .and_then(|c| self.class_def(&c.to_ascii_lowercase()))
                                .and_then(|c| c.parent.clone())
                                .unwrap_or_default()
                                .to_ascii_lowercase(),
                            _ => lower,
                        };
                        (class, false)
                    }
                    Some(PhpValue::Closure(_)) => {
                        return method.as_bytes().eq_ignore_ascii_case(b"__invoke");
                    }
                    _ => return false,
                };
                method
                    .as_str()
                    .is_some_and(|m| self.callable_method(&class, m, object))
            }
            PhpValue::Object(id) => self
                .find_method(&self.object_class_lower(*id), "__invoke")
                .is_some_and(|(method, _)| match method {
                    MethodRef::Native(_) => true,
                    MethodRef::User(m) => {
                        m.decl.visibility == phc_syntax::Visibility::Public && !m.decl.is_abstract
                    }
                }),
            _ => false,
        }
    }

    pub fn call_closure(
        &mut self,
        cid: ClosureId,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        let Some(c) = self.closures.get(cid).cloned() else {
            return Err(self.throw_error("Error", "Closure no longer exists"));
        };
        if let Some(target) = &c.target {
            return self.call_value(target, positional, named);
        }
        self.invoke_user(Invocation::closure(c), positional, named)
    }

    pub fn rebind_closure(
        &mut self,
        cid: ClosureId,
        new_this: Option<ObjectId>,
        scope: Option<String>,
    ) -> Option<ClosureId> {
        let mut c = self.closures.get(cid)?.clone();
        c.bound_this = new_this;
        if let Some(this) = new_this {
            let cls = self.arena.get(this).map(|o| o.class_name.clone());
            c.static_class = cls.clone();
            if scope.is_none() {
                c.bound_class = cls;
            }
        }
        if let Some(s) = scope {
            c.bound_class = Some(s);
        }
        Some(self.closures.insert(c))
    }

    fn call_closure_method(
        &mut self,
        cid: ClosureId,
        method: &str,
        mut positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        match method.to_ascii_lowercase().as_str() {
            "__invoke" => self.call_closure(cid, positional, named),
            "call" => {
                if positional.is_empty() {
                    return Err(self.throw_error(
                        "ArgumentCountError",
                        "Closure::call() expects at least 1 argument",
                    ));
                }
                let new_this = match positional.remove(0) {
                    PhpValue::Object(id) => Some(id),
                    _ => None,
                };
                let bound = self.rebind_closure(cid, new_this, None).unwrap_or(cid);
                self.call_closure(bound, positional, named)
            }
            "bindto" => {
                let new_this = match positional.first() {
                    Some(PhpValue::Object(id)) => Some(*id),
                    _ => None,
                };
                let scope = match positional.get(1) {
                    Some(PhpValue::Object(id)) => self.arena.get(*id).map(|o| o.class_name.clone()),
                    Some(PhpValue::String(s)) => {
                        Some(s.to_utf8_lossy().trim_start_matches('\\').to_string())
                    }
                    _ => None,
                };
                let bound = self.rebind_closure(cid, new_this, scope);
                Ok((
                    bound.map(PhpValue::Closure).unwrap_or_default(),
                    IndexMap::new(),
                ))
            }
            other => Err(self.throw_error(
                "Error",
                &format!("Call to undefined method Closure::{other}()"),
            )),
        }
    }

    // ----- methods -----

    pub fn call_method(
        &mut self,
        id: ObjectId,
        name: &str,
        args: Vec<PhpValue>,
    ) -> Result<PhpValue, VmSignal> {
        self.call_method_full(id, name, args, IndexMap::new())
            .map(|(v, _)| v)
    }

    pub fn call_method_on_value(
        &mut self,
        target: &PhpValue,
        name: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        match target {
            PhpValue::Object(id) => self.call_method_full(*id, name, positional, named),
            PhpValue::Closure(cid) => self.call_closure_method(*cid, name, positional, named),
            PhpValue::Null => Err(self.throw_error(
                "Error",
                &format!("Call to a member function {name}() on null"),
            )),
            other => {
                let tn = other.type_name();
                Err(self.throw_error(
                    "Error",
                    &format!("Call to a member function {name}() on {tn}"),
                ))
            }
        }
    }

    pub fn call_method_full(
        &mut self,
        id: ObjectId,
        name: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        let class = self.object_class_lower(id);
        self.dispatch_method(&class, name, Some(id), positional, named)
    }

    fn dispatch_method(
        &mut self,
        class_lower: &str,
        name: &str,
        this: Option<ObjectId>,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        let static_class = this
            .and_then(|t| self.arena.get(t).map(|o| o.class_name.clone()))
            .unwrap_or_else(|| self.class_display_name(class_lower));
        if let Some((m, _)) = self.find_method(class_lower, &name.to_ascii_lowercase()) {
            return self.call_method_ref(m, this, &static_class, name, positional, named);
        }
        if let Some((m, _)) = self.find_method(class_lower, "__call") {
            let mut list = PhpArray::new();
            for v in positional {
                list.push(v);
            }
            for (k, v) in named {
                list.insert(k, v);
            }
            return self.call_method_ref(
                m,
                this,
                &static_class,
                "__call",
                vec![PhpValue::from_string(name), PhpValue::from_array(list)],
                IndexMap::new(),
            );
        }
        let cname = self.class_display_name(class_lower);
        Err(self.throw_error(
            "Error",
            &format!("Call to undefined method {cname}::{name}()"),
        ))
    }

    pub fn call_method_ref(
        &mut self,
        method: MethodRef,
        this: Option<ObjectId>,
        static_class: &str,
        name: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> CallResult {
        let wants_reference = std::mem::take(&mut self.native_reference_requested);
        match method {
            MethodRef::User(m) => {
                let display = format!("{}::{}", m.owner, m.decl.name);
                let Some(body) = m.body.clone() else {
                    return Err(self.throw_error(
                        "Error",
                        &format!("Cannot call abstract method {display}()"),
                    ));
                };
                self.invoke_user(
                    Invocation::method(m, body, this, static_class, display),
                    positional,
                    named,
                )
            }
            MethodRef::Native(f) => {
                let argument_paths = self.argument_paths.take().unwrap_or_default();
                self.check_native_budget()?;
                let strict = self.current_ctx().strict_types;
                let mut cctx = CallContext::new(positional, strict, self.current_line);
                cctx.named_args = named;
                cctx.argument_paths = argument_paths;
                cctx.wants_reference = wants_reference;
                let _ = name;
                let saved = self.native_called_class.replace(static_class.to_string());
                self.returned_reference = None;
                let r = f(self, this, &mut cctx);
                self.returned_reference = cctx.return_reference;
                self.native_called_class = saved;
                let result = self.drive_native(&mut cctx, r)?;
                self.check_native_budget()?;
                Ok((result, cctx.ref_writebacks))
            }
        }
    }

    pub fn call_static_method(
        &mut self,
        class_lower: &str,
        name: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
        forward: bool,
    ) -> CallResult {
        let method_lower = name.to_ascii_lowercase();
        let class_name = self.class_display_name(class_lower);
        if let Some((m, owner)) = self.find_method(class_lower, &method_lower) {
            let is_static = match &m {
                MethodRef::User(u) => u.decl.is_static,
                MethodRef::Native(_) => self
                    .class_def(&owner)
                    .is_some_and(|c| c.static_native_methods.contains(&method_lower)),
            };
            let this = if is_static {
                None
            } else {
                self.frame().this_obj.filter(|t| {
                    let tc = self.object_class_lower(*t);
                    self.instance_of(&tc, class_lower)
                })
            };
            if !is_static && this.is_none() {
                return Err(self.throw_error(
                    "Error",
                    &format!(
                        "Non-static method {class_name}::{name}() cannot be called statically"
                    ),
                ));
            }
            let static_class = if forward {
                self.frame()
                    .static_class
                    .clone()
                    .unwrap_or_else(|| class_name.clone())
            } else if let Some(t) = this {
                self.arena
                    .get(t)
                    .map(|o| o.class_name.clone())
                    .unwrap_or_else(|| class_name.clone())
            } else {
                class_name.clone()
            };
            return self.call_method_ref(m, this, &static_class, name, positional, named);
        }
        if let Some((m, _)) = self.find_method(class_lower, "__callstatic") {
            let mut list = PhpArray::new();
            for v in positional {
                list.push(v);
            }
            return self.call_method_ref(
                m,
                None,
                &class_name,
                "__callStatic",
                vec![PhpValue::from_string(name), PhpValue::from_array(list)],
                named,
            );
        }
        if let Some(this) = self.frame().this_obj
            && self.find_method(class_lower, "__call").is_some()
        {
            return self.dispatch_method(class_lower, name, Some(this), positional, named);
        }
        Err(self.throw_error(
            "Error",
            &format!("Call to undefined method {class_name}::{name}()"),
        ))
    }

    pub fn find_method(
        &self,
        class_lower: &str,
        method_lower: &str,
    ) -> Option<(MethodRef, String)> {
        let start = class_lower.trim_start_matches('\\');
        let mut current = Some(
            self.class_def(start)
                .and_then(|d| d.layout.as_ref())
                .and_then(|l| l.methods.get(method_lower))
                .map_or(start, String::as_str)
                .to_string(),
        );
        let mut guard = 0;
        while let Some(c) = current {
            guard += 1;
            if guard > 64 {
                return None;
            }
            let def = self.class_def(&c)?;
            if let Some(m) = def.methods.get(method_lower) {
                return Some((MethodRef::User(m.clone()), c));
            }
            if let Some(f) = def.native_methods.get(method_lower) {
                return Some((MethodRef::Native(*f), c));
            }
            current = def.parent.as_ref().map(|p| p.to_ascii_lowercase());
        }
        None
    }

    // ----- classes -----

    pub fn object_class_lower(&self, id: ObjectId) -> String {
        self.arena
            .get(id)
            .map(|o| o.class_name.to_ascii_lowercase())
            .unwrap_or_default()
    }

    pub fn class_display_name(&self, lower: &str) -> String {
        self.class_def(lower)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| lower.to_string())
    }

    pub fn instance_of(&self, class_lower: &str, target_lower: &str) -> bool {
        let class = self.canonical_class_key(class_lower);
        let target = self.canonical_class_key(target_lower.trim_start_matches('\\'));
        self.instance_of_inner(&class, &target, 0)
    }

    fn instance_of_inner(&self, class_lower: &str, target: &str, depth: usize) -> bool {
        if depth > 64 {
            return false;
        }
        if class_lower == target {
            return true;
        }
        let Some(def) = self.class_def(class_lower) else {
            return false;
        };
        if target == "stringable" && def.methods.contains_key("__tostring") {
            return true;
        }
        for iface in &def.interfaces {
            if self.instance_of_inner(&iface.to_ascii_lowercase(), target, depth + 1) {
                return true;
            }
        }
        match &def.parent {
            Some(p) => self.instance_of_inner(&p.to_ascii_lowercase(), target, depth + 1),
            None => false,
        }
    }

    pub fn find_static_owner(&self, class_lower: &str, prop: &str) -> Option<String> {
        let mut current = Some(class_lower.to_string());
        while let Some(c) = current {
            let def = self.class_def(&c)?;
            if def.properties.get(prop).is_some_and(|p| p.is_static)
                || def.static_properties.contains_key(prop)
            {
                return Some(c);
            }
            current = def.parent.as_ref().map(|p| p.to_ascii_lowercase());
        }
        None
    }

    /// Ensures a class is loaded, running registered autoloaders if needed. Returns its key.
    pub fn ensure_class(&mut self, name: &str) -> Result<Option<String>, VmSignal> {
        let fq = name.trim_start_matches('\\');
        let lower = self.canonical_class_key(&fq.to_ascii_lowercase());
        if self.class_def(&lower).is_some() {
            return Ok(Some(lower));
        }
        if fq.is_empty() || fq.contains("@anonymous") || self.autoloading.contains(&lower) {
            return Ok(None);
        }
        self.autoloading.insert(lower.clone());
        let loaders = self.autoloaders.clone();
        let mut result = Ok(());
        for loader in loaders {
            if let Err(e) = self.call_callable(&loader, vec![PhpValue::from_string(fq)]) {
                result = Err(e);
                break;
            }
            if self.class_def(&lower).is_some() {
                break;
            }
        }
        self.autoloading.remove(&lower);
        result?;
        Ok(self.class_def(&lower).is_some().then_some(lower))
    }

    pub fn resolve_class_name_to_lower(&mut self, raw: &str) -> Result<String, VmSignal> {
        let lowered = raw.to_ascii_lowercase();
        match lowered.as_str() {
            "self" => {
                return match self.frame().class.clone() {
                    Some(c) => Ok(c.to_ascii_lowercase()),
                    None => Err(self
                        .throw_error("Error", "Cannot use \"self\" when no class scope is active")),
                };
            }
            "static" => {
                let f = self.frame();
                return match f.static_class.clone().or_else(|| f.class.clone()) {
                    Some(c) => Ok(c.to_ascii_lowercase()),
                    None => Err(self.throw_error(
                        "Error",
                        "Cannot use \"static\" when no class scope is active",
                    )),
                };
            }
            "parent" => {
                let parent = self
                    .frame()
                    .class
                    .as_ref()
                    .and_then(|c| self.class_def(&c.to_ascii_lowercase()))
                    .and_then(|d| d.parent.clone());
                return match parent {
                    Some(p) => Ok(p.to_ascii_lowercase()),
                    None => Err(self.throw_error(
                        "Error",
                        "Cannot use \"parent\" when current class scope has no parent",
                    )),
                };
            }
            _ => {}
        }
        let fq = self.current_ctx().resolve_class(raw);
        if let Some(l) = self.ensure_class(&fq)? {
            return Ok(l);
        }
        Err(self.throw_error("Error", &format!("Class \"{fq}\" not found")))
    }

    pub fn resolve_class_expr(&mut self, expr: &Expr) -> Result<String, VmSignal> {
        match expr {
            Expr::Constant(name) => self.resolve_class_name_to_lower(name),
            other => match self.eval(other)? {
                PhpValue::String(s) => self.resolve_class_name_to_lower(&format!(
                    "\\{}",
                    s.to_utf8_lossy().trim_start_matches('\\')
                )),
                PhpValue::Object(id) => Ok(self.object_class_lower(id)),
                PhpValue::Closure(_) => Ok("closure".into()),
                _ => Err(self.throw_error("Error", "Cannot use value as class name")),
            },
        }
    }

    pub fn find_class_constant(
        &mut self,
        class_lower: &str,
        name: &str,
    ) -> Result<Option<PhpValue>, VmSignal> {
        self.find_class_constant_inner(class_lower, name, true)
    }

    pub(crate) fn reflect_class_constant_value(
        &mut self,
        class_lower: &str,
        name: &str,
    ) -> Result<Option<PhpValue>, VmSignal> {
        self.find_class_constant_inner(class_lower, name, false)
    }

    fn find_class_constant_inner(
        &mut self,
        class_lower: &str,
        name: &str,
        check_visibility: bool,
    ) -> Result<Option<PhpValue>, VmSignal> {
        let mut queue = vec![class_lower.to_string()];
        let mut seen = 0;
        while let Some(c) = queue.pop() {
            seen += 1;
            if seen > 128 {
                break;
            }
            let Some(def) = self.class_def(&c) else {
                continue;
            };
            if check_visibility
                && (def.constants.contains_key(name) || def.pending_constants.contains_key(name))
                && def
                    .constant_visibilities
                    .get(name)
                    .is_some_and(|visibility| !self.property_visible(&c, *visibility))
            {
                return Ok(None);
            }
            if let Some(v) = def.constants.get(name) {
                return Ok(Some(v.clone()));
            }
            if let Some(expr) = def.pending_constants.get(name).cloned() {
                let owner = def.name.clone();
                let ctx = def
                    .constant_metadata
                    .get(name)
                    .map(|m| Arc::clone(&m.ctx))
                    .unwrap_or_else(|| Arc::clone(&def.ctx));
                let key = (c.clone(), name.to_string());
                if self.constant_evaluations.contains(&key) {
                    return Err(self.throw_error(
                        "Error",
                        &format!("Cannot declare self-referencing constant {owner}::{name}"),
                    ));
                }
                if self.constant_evaluations.len() >= 128 {
                    return Err(
                        self.throw_error("Error", "Class constant evaluation depth limit exceeded")
                    );
                }
                self.constant_evaluations.push(key);
                let evaluated = self.eval_in_class_context(&expr, &owner, &ctx);
                self.constant_evaluations.pop();
                let v = evaluated?;
                if let Some(d) = self.classes.get_mut(&c) {
                    d.constants.insert(name.to_string(), v.clone());
                }
                return Ok(Some(v));
            }
            for i in def.interfaces.iter().rev() {
                queue.push(i.to_ascii_lowercase());
            }
            if let Some(p) = &def.parent {
                queue.push(p.to_ascii_lowercase());
            }
        }
        Ok(None)
    }

    pub fn class_constant(&mut self, class_lower: &str, name: &str) -> Result<PhpValue, VmSignal> {
        if let Some(value) = self.find_class_constant(class_lower, name)? {
            return Ok(value);
        }
        let cname = self.class_display_name(class_lower);
        Err(self.throw_error("Error", &format!("Undefined constant {cname}::{name}")))
    }

    /// Allocate declared slots from the request's evaluated defaults.
    pub fn create_object(&mut self, class_lower: &str) -> Result<ObjectId, VmSignal> {
        use crate::arena::{PropertyValue, VarSlot};
        let class = self.canonical_class_key(class_lower);
        let layout = self.class_def(&class).and_then(|d| d.layout.clone());
        let throwable = layout
            .as_ref()
            .map_or_else(|| self.instance_of(&class, "throwable"), |l| l.throwable);
        let mut obj = if let Some(layout) = layout {
            let fixed = if let Some(defaults) = self
                .classes
                .get(&class)
                .and_then(|d| d.resolved_defaults.as_ref())
            {
                defaults.clone()
            } else {
                let mut values = Vec::with_capacity(layout.properties.len());
                for p in &layout.properties {
                    let v = match &p.decl.default {
                        Some(e) => self.eval_in_class_context(e, &p.owner, &p.ctx)?,
                        None if p.decl.type_hint.is_some() => {
                            values.push(PropertyValue::Uninitialized);
                            continue;
                        }
                        None => PhpValue::Null,
                    };
                    values.push(PropertyValue::Present(VarSlot::Value(v)));
                }
                let defaults = values.into_boxed_slice();
                if let Some(state) = self.classes.get_mut(&class) {
                    state.resolved_defaults = Some(defaults.clone());
                }
                defaults
            };
            PhpObject::linked(layout, fixed)
        } else {
            PhpObject::new(self.class_display_name(&class))
        };
        if throwable {
            obj.initialize_property("trace".into(), self.exception_trace());
            for (key, value) in [
                ("message", PhpValue::from_string("")),
                ("code", PhpValue::Int(0)),
                ("previous", PhpValue::Null),
            ] {
                if !obj.has_property(key) {
                    obj.initialize_property(key.into(), value);
                }
            }
            obj.initialize_property("file".into(), PhpValue::from_string(self.current_file()));
            obj.initialize_property("line".into(), PhpValue::Int(i64::from(self.current_line)));
        }
        self.gc_alloc_count = self.gc_alloc_count.saturating_add(1);
        Ok(self.arena.insert(obj))
    }

    pub fn instantiate(
        &mut self,
        class_lower: &str,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> Result<ObjectId, VmSignal> {
        let (id, name) = self.allocate_instance(class_lower)?;
        let class_key = self.canonical_class_key(class_lower);
        if let Some((m, _)) = self.find_method(&class_key, "__construct") {
            self.call_method_ref(m, Some(id), &name, "__construct", positional, named)?;
        }
        Ok(id)
    }

    pub(crate) fn allocate_instance(
        &mut self,
        class_lower: &str,
    ) -> Result<(ObjectId, String), VmSignal> {
        let class_key = self.canonical_class_key(class_lower);
        let (is_abstract, is_interface, is_trait, is_enum, name) = match self.class_def(&class_key)
        {
            Some(c) => (
                c.is_abstract,
                c.is_interface,
                c.is_trait,
                c.is_enum,
                c.name.clone(),
            ),
            None => {
                return Err(self.throw_error("Error", &format!("Class \"{class_key}\" not found")));
            }
        };
        if is_enum {
            return Err(self.throw_error("Error", &format!("Cannot instantiate enum {name}")));
        }
        if is_interface || is_trait || is_abstract {
            let kind = if is_interface {
                "interface"
            } else if is_trait {
                "trait"
            } else {
                "abstract class"
            };
            return Err(self.throw_error("Error", &format!("Cannot instantiate {kind} {name}")));
        }
        let id = self.create_object(&class_key)?;
        Ok((id, name))
    }

    /// Reads a native-backed resource handle attached to an object (PDO, PDOStatement, ...).
    pub fn object_resource(&self, id: ObjectId) -> Option<phc_value::ResourceId> {
        self.arena.get(id).and_then(|o| o.native_resource())
    }

    pub fn get_prop(&self, id: ObjectId, name: &str) -> PhpValue {
        self.read_path(&crate::eval::LPath {
            base: crate::eval::LBase::Prop(id, name.to_string()),
            dims: vec![],
        })
        .unwrap_or_default()
    }

    pub fn set_prop(&mut self, id: ObjectId, name: &str, value: PhpValue) {
        let alloc = match &value {
            PhpValue::String(s) => 24 + s.len(),
            PhpValue::Array(a) => 48 + a.len() * 32,
            _ => 16,
        };
        let key = self.property_storage_key(id, name);
        if let Some(r) = self.arena.get(id).and_then(|o| o.reference(&key))
            && let Some(cell) = self.refs.get_mut(r)
        {
            *cell = value;
            self.record_alloc(alloc);
            return;
        }
        let inserted_new = if let Some(o) = self.arena.get_mut(id) {
            o.initialize_property(key, value)
        } else {
            false
        };
        self.record_alloc(alloc + if inserted_new { 48 } else { 0 });
    }

    pub fn array_key_of(v: &PhpValue) -> ArrayKey {
        ArrayKey::from_value(v)
    }
}
