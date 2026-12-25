//! PHP 8.1–8.3 language surface used by Symfony 7 / Drupal 11: enums, generators,
//! anonymous classes, and `class_alias`. These are first-class VM features, not
//! application-specific stubs.

use crate::arena::PhpResource;
use crate::call::Invocation;
use crate::eval::{RequestIsolate, VmSignal};
use crate::registry::{CallContext, ClassDef};
use indexmap::IndexMap;
use phc_syntax::{Expr, Stmt};
use phc_value::{ObjectId, PhpArray, PhpValue};
use std::any::Any;
use std::sync::Arc;

enum Delegate {
    Generator(ObjectId),
    Items(std::vec::IntoIter<(PhpValue, PhpValue)>),
}

pub(crate) struct Suspended {
    pub inv: Invocation,
    frame: Option<crate::eval::CallFrame>,
    pub registers: Vec<PhpValue>,
    pub pc: usize,
    pub dst: usize,
    pub pending: Vec<crate::vm_dispatch::Transfer>,
    pub item: Option<(Option<PhpValue>, PhpValue, bool)>,
    pub result: PhpValue,
    next_key: i64,
    delegate: Option<Delegate>,
}

pub struct GeneratorState {
    id: ObjectId,
    suspended: Option<Box<Suspended>>,
    advanced: bool,
    finished: bool,
    pub pending: Option<(Invocation, Vec<PhpValue>, IndexMap<String, PhpValue>)>,
    pub items: Vec<(PhpValue, PhpValue)>,
    pub index: i64,
    pub return_value: PhpValue,
    pub executed: bool,
}

impl GeneratorState {
    pub(crate) fn running(&self) -> Option<ObjectId> {
        (self.executed && !self.finished && self.suspended.is_none()).then_some(self.id)
    }
    pub(crate) fn trace<'a>(&'a self, trace: &mut crate::heap::Trace<'a>) -> Result<(), ()> {
        trace.values([&self.return_value])?;
        if let Some(saved) = &self.suspended {
            trace.execution(saved.frame.as_slice(), &saved.pending, &[], &[], &[])?;
            trace.values(&saved.registers)?;
            match &saved.delegate {
                Some(Delegate::Generator(child)) => trace.object(*child)?,
                Some(Delegate::Items(items)) => {
                    for (k, v) in items.as_slice() {
                        trace.values([k, v])?;
                    }
                }
                None => {}
            }
        }
        for (k, v) in &self.items {
            trace.values([k, v])?;
        }
        if let Some((inv, pos, named)) = &self.pending {
            trace.values(pos)?;
            trace.values(named.values())?;
            if let Some(id) = inv.this {
                trace.object(id)?;
            }
            if let Some(captured) = &inv.captured {
                trace.slots(captured.values())?;
            }
        }
        Ok(())
    }
}
impl PhpResource for GeneratorState {
    fn estimated_bytes(&self) -> usize {
        size_of::<Self>()
            + self.items.capacity() * size_of::<(PhpValue, PhpValue)>()
            + self
                .pending
                .as_ref()
                .map_or(0, |(_, args, named)| {
                    args.capacity() * size_of::<PhpValue>() + named.capacity() * 48
                })
                .saturating_add(self.suspended.as_ref().map_or(0, |s| {
                    s.registers.capacity() * std::mem::size_of::<PhpValue>()
                        + std::mem::size_of::<Suspended>()
                }))
    }
    fn resource_type(&self) -> &'static str {
        "generator"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn contains_yield_stmts(stmts: &[Stmt]) -> bool {
    stmts.iter().any(contains_yield_stmt)
}

fn contains_yield_stmt(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Echo(es) => es.iter().any(contains_yield_expr),
        Stmt::Global { .. } => false,
        Stmt::Expr { expr, .. } | Stmt::Throw(expr) => contains_yield_expr(expr),
        Stmt::Block(b)
        | Stmt::Declare { body: Some(b), .. }
        | Stmt::Namespace { body: Some(b), .. } => contains_yield_stmts(b),
        Stmt::If {
            condition,
            then_branch,
            elseif_branches,
            else_branch,
        } => {
            contains_yield_expr(condition)
                || contains_yield_stmts(then_branch)
                || elseif_branches
                    .iter()
                    .any(|(c, b)| contains_yield_expr(c) || contains_yield_stmts(b))
                || else_branch
                    .as_ref()
                    .is_some_and(|b| contains_yield_stmts(b))
        }
        Stmt::While { condition, body } | Stmt::DoWhile { body, condition } => {
            contains_yield_expr(condition) || contains_yield_stmts(body)
        }
        Stmt::For {
            init,
            condition,
            update,
            body,
        } => {
            init.iter().any(contains_yield_expr)
                || condition.iter().any(contains_yield_expr)
                || update.iter().any(contains_yield_expr)
                || contains_yield_stmts(body)
        }
        Stmt::Foreach {
            iterable,
            key_var,
            value_var,
            body,
            ..
        } => {
            contains_yield_expr(iterable)
                || key_var.as_ref().is_some_and(contains_yield_expr)
                || contains_yield_expr(value_var)
                || contains_yield_stmts(body)
        }
        Stmt::Switch { expr, cases } => {
            contains_yield_expr(expr)
                || cases.iter().any(|c| {
                    c.condition.as_ref().is_some_and(contains_yield_expr)
                        || contains_yield_stmts(&c.body)
                })
        }
        Stmt::Try {
            body,
            catches,
            finally_body,
        } => {
            contains_yield_stmts(body)
                || catches.iter().any(|c| contains_yield_stmts(&c.body))
                || finally_body
                    .as_ref()
                    .is_some_and(|b| contains_yield_stmts(b))
        }
        Stmt::Return(e) | Stmt::Break(e) | Stmt::Continue(e) => {
            e.as_ref().is_some_and(contains_yield_expr)
        }
        Stmt::FunctionDecl { .. } | Stmt::ClassDecl { .. } => false,
        Stmt::StaticVar { vars } => vars
            .iter()
            .any(|(_, e)| e.as_ref().is_some_and(contains_yield_expr)),
        Stmt::Unset { targets } => targets.iter().any(contains_yield_expr),
        Stmt::ConstDecl { constants } => constants.iter().any(|(_, e)| contains_yield_expr(e)),
        _ => false,
    }
}

pub fn contains_yield_expr(expr: &Expr) -> bool {
    matches!(expr, Expr::Yield { .. }) || any_child(expr, contains_yield_expr)
}

/// Visit direct expression children without crossing function boundaries.
pub(crate) fn any_child(expr: &Expr, mut visit: impl FnMut(&Expr) -> bool) -> bool {
    match expr {
        Expr::Yield { key, value, .. } => {
            key.as_deref().is_some_and(&mut visit) || value.as_deref().is_some_and(&mut visit)
        }
        Expr::AnonymousClass { args, .. } => args.iter().any(|a| visit(&a.value)),
        Expr::Unary { expr, .. }
        | Expr::Eval(expr)
        | Expr::Cast { expr, .. }
        | Expr::Clone(expr)
        | Expr::Empty(expr)
        | Expr::Print(expr)
        | Expr::Throw(expr)
        | Expr::VariableVariable(expr) => visit(expr),
        Expr::Binary { left, right, .. }
        | Expr::Assign {
            target: left,
            value: right,
            ..
        } => visit(left) || visit(right),
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => visit(condition) || then_expr.as_ref().is_some_and(|e| visit(e)) || visit(else_expr),
        Expr::Match { subject, arms } => {
            visit(subject)
                || arms
                    .iter()
                    .any(|a| a.conditions.iter().flatten().any(&mut visit) || visit(&a.body))
        }
        Expr::FunctionCall { callee, args, .. } => {
            visit(callee) || args.iter().any(|a| visit(&a.value))
        }
        Expr::FirstClassCallable { target, .. } => visit(target),
        Expr::MethodCall {
            target,
            method,
            args,
            ..
        } => visit(target) || visit(method) || args.iter().any(|a| visit(&a.value)),
        Expr::StaticCall {
            class,
            method,
            args,
            ..
        } => visit(class) || visit(method) || args.iter().any(|a| visit(&a.value)),
        Expr::New { class, args, .. } => visit(class) || args.iter().any(|a| visit(&a.value)),
        Expr::PropertyFetch {
            target, property, ..
        } => visit(target) || visit(property),
        Expr::ArrayDimFetch { target, index } => {
            visit(target) || index.as_ref().is_some_and(|i| visit(i))
        }
        Expr::ArrayLiteral(els) => els
            .iter()
            .any(|e| e.key.as_ref().is_some_and(&mut visit) || visit(&e.value)),
        Expr::ListDestructure(items) => items
            .iter()
            .flatten()
            .any(|(k, v)| k.as_ref().is_some_and(&mut visit) || visit(v)),
        Expr::InterpolatedString(parts) | Expr::Isset(parts) => parts.iter().any(&mut visit),
        Expr::Closure { .. } => false,
        Expr::Include { path, .. } => visit(path),
        Expr::Exit(e) => e.as_ref().is_some_and(|e| visit(e)),
        Expr::DynamicClassConstant { class, name } => visit(class) || visit(name),
        Expr::ClassConstant { class, .. } | Expr::StaticProperty { class, .. } => visit(class),
        _ => false,
    }
}

/// None means a variable-variable requires dynamic lookup.
pub(crate) fn arrow_captures(
    params: &[phc_syntax::Param],
    body: &[Stmt],
) -> Option<indexmap::IndexSet<String>> {
    fn dynamic(expr: &Expr, names: &mut indexmap::IndexSet<String>) -> bool {
        match expr {
            Expr::VariableVariable(_) => return true,
            Expr::Variable(name) => {
                names.insert(name.clone());
            }
            Expr::Closure {
                is_arrow: true,
                params,
                body,
                ..
            } => {
                let Some(inner) = arrow_captures(params, body) else {
                    return true;
                };
                names.extend(inner);
            }
            Expr::Closure { uses, .. } => names.extend(uses.iter().map(|u| u.name.clone())),
            _ => return any_child(expr, |child| dynamic(child, names)),
        }
        false
    }
    let [Stmt::Return(Some(expr))] = body else {
        return None;
    };
    let mut names = indexmap::IndexSet::new();
    if dynamic(expr, &mut names) {
        return None;
    }
    names.retain(|n| {
        n != "this" && !crate::eval::is_superglobal_name(n) && !params.iter().any(|p| p.name == *n)
    });
    Some(names)
}

impl RequestIsolate {
    pub fn canonical_class_key(&self, lower: &str) -> String {
        let mut cur = lower.trim_start_matches('\\').to_ascii_lowercase();
        let mut guard = 0;
        while let Some(next) = self.class_aliases.get(&cur) {
            if next == &cur || guard > 16 {
                break;
            }
            cur = next.clone();
            guard += 1;
        }
        cur
    }

    pub(crate) fn declare_anonymous(&mut self, decl: &Stmt) -> Result<String, VmSignal> {
        self.anonymous_seq = self.anonymous_seq.saturating_add(1);
        let mut stmt = decl.clone();
        let name = format!("class@anonymous#{}", self.anonymous_seq);
        if let Stmt::ClassDecl { name: n, .. } = &mut stmt {
            *n = name.clone();
        }
        let ctx = self.current_ctx();
        self.declare_class(&stmt, &ctx, true)?;
        let lower = crate::exec::qualify(&ctx, &name).to_ascii_lowercase();
        Ok(lower)
    }

    pub fn make_generator(
        &mut self,
        inv: Invocation,
        positional: Vec<PhpValue>,
        named: IndexMap<String, PhpValue>,
    ) -> Result<PhpValue, VmSignal> {
        let id = self.create_object("generator")?;
        let state = GeneratorState {
            id,
            suspended: None,
            advanced: false,
            finished: false,
            pending: Some((inv, positional, named)),
            items: Vec::new(),
            index: -1,
            return_value: PhpValue::Null,
            executed: false,
        };
        let rid = self.resources.insert(state);
        if let Some(o) = self.arena.get_mut(id) {
            o.set_native_resource(Some(rid));
        }
        Ok(PhpValue::Object(id))
    }

    pub fn generator_rewind(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        if self.generator_state(id).is_some_and(|s| s.advanced) {
            return Err(self.throw_error(
                "Exception",
                "Cannot rewind a generator that was already run",
            ));
        }
        if let Some(s) = self.generator_state_mut(id) {
            s.index = if s.items.is_empty() { -1 } else { 0 };
        }
        Ok(PhpValue::Null)
    }

    pub fn generator_valid(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        let ok = self
            .generator_state(id)
            .is_some_and(|s| s.index >= 0 && (s.index as usize) < s.items.len());
        Ok(PhpValue::Bool(ok))
    }

    pub fn generator_current(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        let v = self
            .generator_state(id)
            .and_then(|s| s.items.get(s.index.max(0) as usize).map(|p| p.1.clone()))
            .unwrap_or(PhpValue::Null);
        Ok(v)
    }

    pub fn generator_key(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        let v = self
            .generator_state(id)
            .and_then(|s| s.items.get(s.index.max(0) as usize).map(|p| p.0.clone()))
            .unwrap_or(PhpValue::Null);
        Ok(v)
    }

    pub fn generator_next(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        self.advance_generator(id, Ok(PhpValue::Null))?;
        Ok(PhpValue::Null)
    }

    pub fn generator_return(&mut self, id: ObjectId) -> Result<PhpValue, VmSignal> {
        self.materialize_generator(id)?;
        if self.generator_state(id).is_some_and(|s| !s.finished) {
            return Err(self.throw_error(
                "Exception",
                "Cannot get return value of a generator that hasn't returned",
            ));
        }
        Ok(self
            .generator_state(id)
            .map(|s| s.return_value.clone())
            .unwrap_or(PhpValue::Null))
    }

    fn generator_state(&self, id: ObjectId) -> Option<&GeneratorState> {
        let rid = self.arena.get(id)?.native_resource()?;
        self.resources.get_downcast::<GeneratorState>(rid)
    }

    fn generator_state_mut(&mut self, id: ObjectId) -> Option<&mut GeneratorState> {
        let rid = self.arena.get(id)?.native_resource()?;
        self.resources.get_downcast_mut::<GeneratorState>(rid)
    }

    fn advance_generator(
        &mut self,
        id: ObjectId,
        input: Result<PhpValue, VmSignal>,
    ) -> Result<PhpValue, VmSignal> {
        self.check_control_budget()?;
        if let Some(s) = self.generator_state_mut(id) {
            s.advanced = true;
        }
        let Some(mut suspended) = self
            .generator_state_mut(id)
            .and_then(|s| s.suspended.take())
        else {
            if let Some(s) = self.generator_state_mut(id) {
                s.index = s.index.saturating_add(1).min(s.items.len() as i64);
            }
            input?;
            return self.generator_current(id);
        };
        let mut input = input;
        if let Some(delegate) = suspended.delegate.take() {
            let next = match delegate {
                Delegate::Generator(child) => {
                    let step = self.advance_generator(child, input);
                    match step {
                        Err(e) => Err(e),
                        Ok(_) if self.generator_valid(child)?.is_truthy() => {
                            let k = self.generator_key(child)?;
                            let v = self.generator_current(child)?;
                            suspended.delegate = Some(Delegate::Generator(child));
                            self.save_generator(id, suspended, k, v.clone());
                            return Ok(v);
                        }
                        Ok(_) => self.generator_return(child),
                    }
                }
                Delegate::Items(mut items) => match input {
                    Ok(_) => {
                        if let Some((k, v)) = items.next() {
                            suspended.delegate = Some(Delegate::Items(items));
                            self.save_generator(id, suspended, k, v.clone());
                            return Ok(v);
                        }
                        Ok(PhpValue::Null)
                    }
                    Err(e) => Err(e),
                },
            };
            input = next;
        }
        self.frames.push(
            suspended
                .frame
                .take()
                .ok_or_else(|| self.fatal("Missing generator frame"))?,
        );
        self.ctx_stack.push(suspended.inv.ctx.clone());
        self.drive_generator(id, *suspended, Some(input))
    }

    fn save_generator(
        &mut self,
        id: ObjectId,
        suspended: Box<Suspended>,
        key: PhpValue,
        value: PhpValue,
    ) {
        if let Some(s) = self.generator_state_mut(id) {
            s.items = vec![(key, value)];
            s.index = 0;
            s.suspended = Some(suspended);
        }
    }

    fn drive_generator(
        &mut self,
        id: ObjectId,
        mut suspended: Suspended,
        mut input: Option<Result<PhpValue, VmSignal>>,
    ) -> Result<PhpValue, VmSignal> {
        let result = loop {
            let outcome = self.resume_registers(&mut suspended, input.take());
            let Some((key, value, from)) = suspended.item.take() else {
                break outcome;
            };
            if !from {
                let key = key.unwrap_or(PhpValue::Int(suspended.next_key));
                if let PhpValue::Int(k) = key {
                    suspended.next_key = suspended.next_key.max(k.saturating_add(1));
                }
                break Ok(Some((key, value)));
            }
            if let PhpValue::Object(child) = value
                && self.generator_state(child).is_some()
            {
                match self.generator_valid(child) {
                    Ok(valid) if valid.is_truthy() => {
                        suspended.delegate = Some(Delegate::Generator(child));
                        break self.generator_key(child).and_then(|key| {
                            self.generator_current(child)
                                .map(|value| Some((key, value)))
                        });
                    }
                    Ok(_) => input = Some(self.generator_return(child)),
                    Err(e) => input = Some(Err(e)),
                }
            } else {
                match self.iterate_to_vec(value) {
                    Ok(items) => {
                        let mut items = items.into_iter();
                        if let Some(pair) = items.next() {
                            suspended.delegate = Some(Delegate::Items(items));
                            break Ok(Some(pair));
                        }
                        input = Some(Ok(PhpValue::Null));
                    }
                    Err(e) => input = Some(Err(e)),
                }
            }
        };
        self.ctx_stack.pop();
        suspended.frame = self.frames.pop();
        if let Some(state) = self.generator_state_mut(id) {
            state.finished = !matches!(result, Ok(Some(_)));
            state.items.clear();
            state.index = -1;
            state.return_value = std::mem::take(&mut suspended.result);
        }
        if let Some((key, value)) = result? {
            self.save_generator(id, Box::new(suspended), key, value.clone());
            Ok(value)
        } else {
            Ok(PhpValue::Null)
        }
    }

    fn materialize_generator(&mut self, id: ObjectId) -> Result<(), VmSignal> {
        if let Some(saved) = self.begin_generator(id)? {
            self.drive_generator(id, saved, None)?;
        }
        Ok(())
    }

    fn begin_generator(&mut self, id: ObjectId) -> Result<Option<Suspended>, VmSignal> {
        let pending = {
            let Some(state) = self.generator_state_mut(id) else {
                return Ok(None);
            };
            if state.executed {
                return Ok(None);
            }
            state.executed = true;
            state.pending.take()
        };
        let Some((mut inv, positional, named)) = pending else {
            return Ok(None);
        };
        inv.is_generator_body = true;
        if inv.bytecode.is_some() {
            self.check_user_depth()?;
            let mut named = named;
            self.begin_user(&mut inv, positional, &mut named)?;
            if let Some(code) = &inv.bytecode {
                let registers = code
                    .chunk()
                    .local_names
                    .iter()
                    .map(|name| self.read_var(name).unwrap_or_default())
                    .collect();
                let suspended = Suspended {
                    inv,
                    registers,
                    frame: None,
                    pc: 0,
                    dst: 0,
                    pending: Vec::new(),
                    item: None,
                    result: PhpValue::Null,
                    next_key: 0,
                    delegate: None,
                };
                return Ok(Some(suspended));
            }
            self.frames.pop();
            self.ctx_stack.pop();
            return Err(self.fatal("Unsupported generator argument binding"));
        }
        Err(self.fatal("Missing verified generator body"))
    }

    pub fn finish_enum_class(
        &mut self,
        lower: &str,
        cases: &[phc_syntax::EnumCaseDecl],
        backing: Option<&str>,
        ctx: &Arc<crate::registry::FileCtx>,
        fq: &str,
    ) -> Result<(), VmSignal> {
        let mut next_int = 0i64;
        let mut case_objects: Vec<(String, ObjectId, PhpValue)> = Vec::new();
        for case in cases {
            let value = if let Some(expr) = &case.value {
                self.eval_in_class_context(expr, fq, ctx)?
            } else if backing.is_some_and(|b| b.eq_ignore_ascii_case("int")) {
                let v = PhpValue::Int(next_int);
                next_int += 1;
                v
            } else {
                PhpValue::Null
            };
            if let PhpValue::Int(i) = &value {
                next_int = i + 1;
            }
            let id = self.create_object(lower)?;
            self.set_prop(id, "name", PhpValue::from_string(&case.name));
            if backing.is_some() {
                self.set_prop(id, "value", value.clone());
            }
            case_objects.push((case.name.clone(), id, value));
        }
        if let Some(def) = self.classes.get_mut(lower) {
            for (name, id, _) in &case_objects {
                def.constants.insert(name.clone(), PhpValue::Object(*id));
            }
            for case in cases {
                def.constant_metadata.insert(
                    case.name.clone(),
                    crate::registry::ClassConstantMetadata {
                        is_final: false,
                        type_hint: None,
                        attributes: case.attributes.clone(),
                        ctx: Arc::clone(ctx),
                        is_enum_case: true,
                    },
                );
            }
            def.add_static_native_method("cases", enum_cases);
            if backing.is_some() {
                def.add_static_native_method("from", enum_from);
                def.add_static_native_method("tryFrom", enum_try_from);
            }
        }
        let _ = case_objects;
        Ok(())
    }

    pub fn alias_class(&mut self, original: &str, alias: &str) -> Result<bool, VmSignal> {
        let orig_lower = original.trim_start_matches('\\').to_ascii_lowercase();
        let alias_lower = alias.trim_start_matches('\\').to_ascii_lowercase();
        let Some(key) = self.ensure_class(original)? else {
            return Err(self.throw_error("Error", &format!("Class \"{original}\" not found")));
        };
        if self.class_def(&alias_lower).is_some() {
            return Ok(false);
        }
        let Some(mut def) = self.class_def(&key).cloned() else {
            return Ok(false);
        };
        def.name = alias.trim_start_matches('\\').to_string();
        self.classes.insert(alias_lower.clone(), def);
        self.class_aliases.insert(alias_lower, orig_lower);
        Ok(true)
    }
}

fn enum_class_lower(iso: &RequestIsolate) -> Option<String> {
    iso.native_called_class
        .as_ref()
        .map(|c| iso.canonical_class_key(&c.to_ascii_lowercase()))
}

fn enum_cases(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> Result<PhpValue, VmSignal> {
    let Some(lower) = enum_class_lower(iso) else {
        return Ok(PhpValue::empty_array());
    };
    let mut arr = PhpArray::new();
    if let Some(def) = iso.class_def(&lower) {
        for (_, v) in &def.constants {
            if matches!(v, PhpValue::Object(_)) {
                arr.push(v.clone());
            }
        }
    }
    Ok(PhpValue::from_array(arr))
}

fn enum_from(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> Result<PhpValue, VmSignal> {
    match enum_try_from(iso, this, ctx)? {
        PhpValue::Null => Err(iso.throw_error(
            "ValueError",
            "Enum::from() could not match the backing value",
        )),
        other => Ok(other),
    }
}

fn enum_try_from(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> Result<PhpValue, VmSignal> {
    let needle = ctx.arg_or_null(0);
    let Some(lower) = enum_class_lower(iso) else {
        return Ok(PhpValue::Null);
    };
    let constants: Vec<PhpValue> = iso
        .class_def(&lower)
        .map(|d| d.constants.values().cloned().collect())
        .unwrap_or_default();
    for v in constants {
        if let PhpValue::Object(id) = v {
            let val = iso.get_prop(id, "value");
            if val.strict_eq(&needle) {
                return Ok(PhpValue::Object(id));
            }
        }
    }
    Ok(PhpValue::Null)
}

pub fn register_language_classes(reg: &mut crate::registry::ExtensionRegistry) {
    reg.register_class(ClassDef::interface("BackedEnum").with_interface("UnitEnum"));
    let mut generator = ClassDef::new("Generator").with_interface("Iterator");
    generator.add_native_method("rewind", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.generator_rewind(id)
    });
    generator.add_native_method("valid", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        iso.generator_valid(id)
    });
    generator.add_native_method("current", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.generator_current(id)
    });
    generator.add_native_method("key", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.generator_key(id)
    });
    generator.add_native_method("send", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.materialize_generator(id)?;
        iso.advance_generator(id, Ok(ctx.arg_or_null(0)))
    });
    generator.add_native_method("throw", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.materialize_generator(id)?;
        let signal = iso.throw_value(ctx.arg_or_null(0));
        iso.advance_generator(id, Err(signal))
    });
    generator.add_native_method("next", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.generator_next(id)
    });
    generator.add_native_method("getReturn", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.generator_return(id)
    });
    reg.register_class(generator);
}

// A foreach inside a fiber must run generator bytecode in the fiber's dispatch
// loop. Keep yield-from parents in their normal generator resources so the GC
// can trace them while the leaf executes or the entire fiber is suspended.
pub(crate) struct FiberIteration {
    id: ObjectId,
    parents: Vec<ObjectId>,
    first: bool,
    result: Option<Result<PhpValue, VmSignal>>,
}

type GeneratorEntry = (Box<Suspended>, Option<VmSignal>);

impl FiberIteration {
    pub fn new(id: ObjectId, first: bool) -> Self {
        Self {
            id,
            first,
            parents: vec![],
            result: None,
        }
    }

    fn descend(&mut self, id: ObjectId, first: bool) {
        self.parents.push(self.id);
        self.id = id;
        self.first = first;
    }

    pub fn finish(
        &mut self,
        iso: &mut RequestIsolate,
        result: Result<PhpValue, VmSignal>,
    ) -> Result<bool, VmSignal> {
        if let Some(state) = iso.generator_state_mut(self.id) {
            state.finished = true;
            state.items.clear();
            state.index = -1;
            state.return_value = result.clone().unwrap_or_default();
        }
        if let Some(parent) = self.parents.pop() {
            self.id = parent;
            self.result = Some(result);
            Ok(false)
        } else {
            result.map(|_| true)
        }
    }

    fn publish(&self, iso: &mut RequestIsolate, pair: (PhpValue, PhpValue)) {
        for &id in self.parents.iter().chain([&self.id]) {
            if let Some(state) = iso.generator_state_mut(id) {
                state.items = vec![pair.clone()];
                state.index = 0;
            }
        }
    }

    pub fn enter(&mut self, iso: &mut RequestIsolate) -> Result<Option<GeneratorEntry>, VmSignal> {
        loop {
            iso.check_control_budget()?;
            if let Some(saved) = iso.begin_generator(self.id)? {
                return Ok(Some((Box::new(saved), None)));
            }
            let Some(state) = iso.generator_state_mut(self.id) else {
                return Err(iso.fatal("Missing generator"));
            };
            if self.result.is_none() {
                if state.finished {
                    let value = state.return_value.clone();
                    if self.finish(iso, Ok(value))? {
                        return Ok(None);
                    }
                    continue;
                }
                if self.first {
                    if self.parents.is_empty() && state.advanced {
                        return Err(iso.throw_error(
                            "Exception",
                            "Cannot rewind a generator that was already run",
                        ));
                    }
                    if let Some(pair) = state.items.first().cloned() {
                        self.publish(iso, pair);
                        return Ok(None);
                    }
                } else {
                    state.advanced = true;
                }
            }
            let Some(saved) = state.suspended.as_mut() else {
                return Err(iso.throw_error("Error", "Cannot resume an already running generator"));
            };
            if self.result.is_none() {
                match &mut saved.delegate {
                    Some(Delegate::Generator(child)) => {
                        if self.parents.contains(child) || *child == self.id {
                            return Err(iso.throw_error(
                                "Error",
                                "Cannot yield from an already running generator",
                            ));
                        }
                        self.descend(*child, false);
                        continue;
                    }
                    Some(Delegate::Items(items)) => {
                        if let Some(pair) = items.next() {
                            self.publish(iso, pair);
                            return Ok(None);
                        }
                    }
                    None => {}
                }
            }
            let mut saved = state.suspended.take().expect("checked above");
            saved.delegate = None;
            let error = match self.result.take().unwrap_or(Ok(PhpValue::Null)) {
                Ok(value) => {
                    saved.registers[saved.dst] = value;
                    None
                }
                Err(error) => Some(error),
            };
            iso.check_user_depth()?;
            iso.frames.push(
                saved
                    .frame
                    .take()
                    .ok_or_else(|| iso.fatal("Missing generator frame"))?,
            );
            iso.ctx_stack.push(saved.inv.ctx.clone());
            return Ok(Some((saved, error)));
        }
    }

    pub fn pause(
        &mut self,
        iso: &mut RequestIsolate,
        mut saved: Box<Suspended>,
        key: Option<PhpValue>,
        value: PhpValue,
        from: bool,
    ) -> bool {
        let mut child = None;
        let pair = if !from {
            let key = key.unwrap_or(PhpValue::Int(saved.next_key));
            if let PhpValue::Int(k) = key {
                saved.next_key = saved.next_key.max(k.saturating_add(1));
            }
            Some((key, value))
        } else if let PhpValue::Object(id) = value
            && iso.generator_state(id).is_some()
        {
            saved.delegate = Some(Delegate::Generator(id));
            child = Some(id);
            None
        } else {
            match iso.iterate_to_vec(value) {
                Ok(items) => {
                    let mut items = items.into_iter();
                    let pair = items.next();
                    saved.delegate = Some(Delegate::Items(items));
                    pair
                }
                Err(error) => {
                    self.result = Some(Err(error));
                    None
                }
            }
        };
        iso.ctx_stack.pop();
        saved.frame = iso.frames.pop();
        let state = iso.generator_state_mut(self.id).expect("running generator");
        state.suspended = Some(saved);
        state.items.clear();
        if let Some(pair) = pair {
            self.publish(iso, pair);
            return true;
        }
        if let Some(id) = child {
            self.descend(id, true);
        } else if self.result.is_none() {
            self.result = Some(Ok(PhpValue::Null));
        }
        false
    }
}
