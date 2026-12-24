#![forbid(unsafe_code)]

use crate::arena::{PhpClosure, PhpObject, VarSlot};
use crate::eval::{LBase, LPath, RequestIsolate, VmSignal};
use indexmap::IndexMap;
use phc_syntax::{
    ArrayElement, AssignOp, BinaryOp, CastKind, Expr, MagicConst, MatchArm, Param, Stmt, UnaryOp,
    UseCapture,
};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use std::cmp::Ordering;
use std::sync::Arc;

impl RequestIsolate {
    pub fn eval(&mut self, expr: &Expr) -> Result<PhpValue, VmSignal> {
        match expr {
            Expr::Eval(code) => {
                let value = self.eval(code)?;
                let code = self.to_str(&value)?;
                self.eval_code(&code)
            }
            Expr::Null => Ok(PhpValue::Null),
            Expr::Bool(b) => Ok(PhpValue::Bool(*b)),
            Expr::Int(i) => Ok(PhpValue::Int(*i)),
            Expr::Float(f) => Ok(PhpValue::Float(f.parse::<f64>().unwrap_or(0.0))),
            Expr::String(s) => Ok(PhpValue::String(s.clone())),
            Expr::InterpolatedString(parts) => {
                let mut out = phc_value::PhpString::empty();
                for p in parts {
                    let v = self.eval(p)?;
                    out.push_bytes(self.to_bytes_string(&v)?.as_bytes());
                }
                Ok(PhpValue::String(out))
            }
            Expr::MagicConst(m) => Ok(self.magic_const(*m)),
            Expr::Constant(name) => self.lookup_constant(name),
            Expr::ClassConstant { class, name } => self.eval_class_constant(class, name),
            Expr::DynamicClassConstant { class, name } => {
                let ordinary_class_name = matches!(name.as_ref(), Expr::String(s) if s.as_bytes().eq_ignore_ascii_case(b"class"))
                    && !matches!(class.as_ref(), Expr::Constant(_));
                let (class, name) = self.eval_static_name(class, name, true)?;
                if name.eq_ignore_ascii_case("class") && !ordinary_class_name {
                    Ok(PhpValue::from_string(self.class_display_name(&class)))
                } else {
                    self.class_constant(&class, &name)
                }
            }
            Expr::Variable(name) => match self.read_var(name) {
                Some(v) => Ok(v),
                None => {
                    self.warn(&format!("Undefined variable ${name}"))?;
                    Ok(PhpValue::Null)
                }
            },
            Expr::VariableVariable(inner) => {
                let n = self.eval(inner)?;
                let name = self.to_str(&n)?;
                match self.read_var(&name) {
                    Some(v) => Ok(v),
                    None => {
                        self.warn(&format!("Undefined variable ${name}"))?;
                        Ok(PhpValue::Null)
                    }
                }
            }
            Expr::StaticProperty { class, property } => {
                let lower = self.resolve_class_expr(class)?;
                match self.find_static_owner(&lower, property) {
                    Some(owner) => {
                        self.property_access(&LBase::StaticProp(owner.clone(), property.clone()))?;
                        self.read_initialized_property(&LPath {
                            base: LBase::StaticProp(owner, property.clone()),
                            dims: vec![],
                        })
                    }
                    None => {
                        let cname = self.class_display_name(&lower);
                        Err(self.throw_error(
                            "Error",
                            &format!("Access to undeclared static property {cname}::${property}"),
                        ))
                    }
                }
            }
            Expr::PropertyFetch {
                target,
                property,
                nullsafe,
            } => {
                let t = self.eval(target)?;
                if *nullsafe && t.is_null() {
                    return Ok(PhpValue::Null);
                }
                let name = self.member_name(property)?;
                self.read_property(&t, &name)
            }
            Expr::ArrayDimFetch { target, index } => {
                let t = self.eval(target)?;
                let Some(index) = index else {
                    return Err(self.throw_error("Error", "Cannot use [] for reading"));
                };
                let k = self.eval(index)?;
                self.read_dim(&t, &k)
            }
            Expr::ArrayLiteral(items) => self.eval_array_literal(items),
            Expr::ListDestructure(_) => Err(self.throw_error(
                "Error",
                "Cannot use list() outside of an assignment context",
            )),
            Expr::Unary { op, expr } => self.eval_unary(*op, expr),
            Expr::Cast { kind, expr } => {
                let v = self.eval(expr)?;
                self.cast(*kind, v)
            }
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right),
            Expr::Assign { op, target, value } => self.eval_assign(*op, target, value),
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                let c = self.eval(condition)?;
                if c.is_truthy() {
                    match then_expr {
                        Some(t) => self.eval(t),
                        None => Ok(c),
                    }
                } else {
                    self.eval(else_expr)
                }
            }
            Expr::Match { subject, arms } => self.eval_match(subject, arms),
            Expr::FunctionCall { callee, args, line } => {
                self.current_line = *line;
                self.eval_function_call(callee, args)
            }
            Expr::FirstClassCallable { target, line } => {
                self.current_line = *line;
                self.eval_first_class_callable(target)
            }
            Expr::MethodCall {
                target,
                method,
                args,
                nullsafe,
                line,
            } => {
                self.current_line = *line;
                let t = self.eval(target)?;
                if *nullsafe && t.is_null() {
                    return Ok(PhpValue::Null);
                }
                let name = self.member_name(method)?;
                let params = match &t {
                    PhpValue::Object(id) => {
                        self.method_parameters(&self.object_class_lower(*id), &name)
                    }
                    _ => None,
                };
                let (pos, named, paths) =
                    self.eval_args(args, params.as_deref().map(Vec::as_slice))?;
                let (v, wb) = self.with_argument_paths(paths.clone(), |iso| {
                    iso.call_method_on_value(&t, &name, pos, named)
                })?;
                let reference = self.returned_reference;
                self.apply_evaluated_writebacks(&paths, wb)?;
                self.returned_reference = reference;
                Ok(v)
            }
            Expr::StaticCall {
                class,
                method,
                args,
                line,
            } => {
                self.current_line = *line;
                let forward = matches!(
                    class.as_ref(),
                    Expr::Constant(n) if matches!(n.to_ascii_lowercase().as_str(), "self" | "parent" | "static")
                );
                let (lower, name) = self.eval_static_name(class, method, false)?;
                let params = self.method_parameters(&lower, &name);
                let (pos, named, paths) =
                    self.eval_args(args, params.as_deref().map(Vec::as_slice))?;
                let (v, wb) = self.with_argument_paths(paths.clone(), |iso| {
                    iso.call_static_method(&lower, &name, pos, named, forward)
                })?;
                let reference = self.returned_reference;
                self.apply_evaluated_writebacks(&paths, wb)?;
                self.returned_reference = reference;
                Ok(v)
            }
            Expr::New { class, args, line } => {
                self.current_line = *line;
                let lower = self.resolve_class_expr(class)?;
                let params = self.method_parameters(&lower, "__construct");
                let (pos, named, paths) =
                    self.eval_args(args, params.as_deref().map(Vec::as_slice))?;
                let id =
                    self.with_argument_paths(paths, |iso| iso.instantiate(&lower, pos, named))?;
                Ok(PhpValue::Object(id))
            }
            Expr::Clone(inner) => {
                let v = self.eval(inner)?;
                self.clone_value(v)
            }
            Expr::Closure {
                returns_reference,
                is_static,
                params,
                uses,
                return_type,
                body,
                is_arrow,
            } => self.create_closure(
                *returns_reference,
                *is_static,
                params,
                uses,
                return_type.as_deref(),
                body,
                *is_arrow,
            ),
            Expr::Yield { key, value, from } => {
                self.eval_yield(key.as_deref(), value.as_deref(), *from)
            }
            Expr::AnonymousClass { decl, args, line } => {
                self.eval_anonymous_class(decl, args, *line)
            }
            Expr::Isset(exprs) => {
                for e in exprs {
                    match self.eval_quiet(e)? {
                        Some(v) if !v.is_null() => {}
                        _ => return Ok(PhpValue::Bool(false)),
                    }
                }
                Ok(PhpValue::Bool(true))
            }
            Expr::Empty(inner) => {
                let v = self.eval_quiet(inner)?;
                Ok(PhpValue::Bool(!v.map(|v| v.is_truthy()).unwrap_or(false)))
            }
            Expr::Print(inner) => {
                let v = self.eval(inner)?;
                let s = self.to_bytes_string(&v)?;
                self.output.write_bytes(s.as_bytes());
                Ok(PhpValue::Int(1))
            }
            Expr::Exit(arg) => {
                let Some(arg) = arg else {
                    return Err(VmSignal::Exit(0));
                };
                match self.eval(arg)? {
                    PhpValue::Int(code) => Err(VmSignal::Exit(code as i32)),
                    other => {
                        let s = self.to_bytes_string(&other)?;
                        self.output.write_bytes(s.as_bytes());
                        Err(VmSignal::Exit(0))
                    }
                }
            }
            Expr::Include { kind, path, line } => {
                self.current_line = *line;
                let p = self.eval(path)?;
                let p = self.to_str(&p)?;
                let saved_line = self.current_line;
                let r = self.include_file(&p, *kind);
                self.current_line = saved_line;
                r
            }
            Expr::Throw(inner) => {
                let v = self.eval(inner)?;
                Err(self.throw_value(v))
            }
        }
    }

    /// Evaluates without "undefined" warnings. `None` means the variable/key/property does not exist.
    /// Used by `isset`, `empty`, `??`, `??=` and by-reference arguments.
    pub fn eval_quiet(&mut self, expr: &Expr) -> Result<Option<PhpValue>, VmSignal> {
        match expr {
            Expr::Variable(name) => Ok(self.read_var(name)),
            Expr::VariableVariable(inner) => {
                let n = self.eval(inner)?;
                let name = self.to_str(&n)?;
                Ok(self.read_var(&name))
            }
            Expr::ArrayDimFetch { target, index } => {
                let Some(t) = self.eval_quiet(target)? else {
                    return Ok(None);
                };
                let Some(index) = index else {
                    return Ok(None);
                };
                let k = self.eval(index)?;
                match &t {
                    PhpValue::Array(a) => {
                        let key = match self.array_key(&k) {
                            Ok(key) => key,
                            Err(_) => return Ok(None),
                        };
                        Ok(a.get(&key).cloned())
                    }
                    PhpValue::String(s) => Ok(string_offset(s, &k)),
                    PhpValue::Object(id) => {
                        let class = self.object_class_lower(*id);
                        if self.instance_of(&class, "arrayaccess") {
                            let exists = self.call_method(*id, "offsetExists", vec![k.clone()])?;
                            if !exists.is_truthy() {
                                return Ok(None);
                            }
                            return Ok(Some(self.call_method(*id, "offsetGet", vec![k])?));
                        }
                        Ok(None)
                    }
                    _ => Ok(None),
                }
            }
            Expr::PropertyFetch {
                target, property, ..
            } => {
                let Some(t) = self.eval_quiet(target)? else {
                    return Ok(None);
                };
                let name = self.member_name(property)?;
                if name.starts_with('\0') {
                    return Err(self
                        .throw_error("Error", "Cannot access property starting with a null byte"));
                }
                match t {
                    PhpValue::Object(id) => {
                        let base = LBase::Prop(id, name.clone());
                        let visible = self.property_contract(&base).is_none_or(|(owner, p, _)| {
                            self.property_visible(&owner, p.visibility)
                        });
                        if visible
                            && let Some(value) = self.read_path(&LPath { base, dims: vec![] })
                        {
                            return Ok(Some(value));
                        }
                        let class = self.object_class_lower(id);
                        // Nested isset($this->$name) inside __isset must not re-enter.
                        let in_isset = self
                            .arena
                            .get(id)
                            .is_some_and(|o| o.inside_magic(crate::arena::Magic::Isset, &name));
                        if in_isset {
                            return Ok(None);
                        }
                        if self.find_method(&class, "__isset").is_some() {
                            let entered = self.arena.get_mut(id).is_some_and(|o| {
                                o.enter_magic(crate::arena::Magic::Isset, name.clone())
                            });
                            let isset =
                                self.call_method(id, "__isset", vec![PhpValue::from_string(&name)]);
                            if entered && let Some(o) = self.arena.get_mut(id) {
                                o.leave_magic(crate::arena::Magic::Isset, &name);
                            }
                            let isset = isset?;
                            if !isset.is_truthy() {
                                return Ok(None);
                            }
                            if self.find_method(&class, "__get").is_some() {
                                return Ok(Some(self.call_method(
                                    id,
                                    "__get",
                                    vec![PhpValue::from_string(&name)],
                                )?));
                            }
                        }
                        Ok(None)
                    }
                    _ => Ok(None),
                }
            }
            Expr::StaticProperty { class, property } => {
                let lower = self.resolve_class_expr(class)?;
                let Some(owner) = self.find_static_owner(&lower, property) else {
                    return Ok(None);
                };
                let base = LBase::StaticProp(owner, property.clone());
                if self
                    .property_contract(&base)
                    .is_some_and(|(owner, p, _)| !self.property_visible(&owner, p.visibility))
                {
                    return Ok(None);
                }
                Ok(self.read_path(&LPath { base, dims: vec![] }))
            }
            Expr::ClassConstant { .. } | Expr::DynamicClassConstant { .. } | Expr::Constant(_) => {
                match self.eval(expr) {
                    Ok(v) => Ok(Some(v)),
                    Err(VmSignal::Throw(_)) => Ok(None),
                    Err(e) => Err(e),
                }
            }
            other => Ok(Some(self.eval(other)?)),
        }
    }

    pub fn is_lvalue_expr(&self, expr: &Expr) -> bool {
        matches!(
            expr,
            Expr::Variable(_)
                | Expr::VariableVariable(_)
                | Expr::ArrayDimFetch { .. }
                | Expr::PropertyFetch { .. }
                | Expr::StaticProperty { .. }
        )
    }

    pub fn resolve_lpath(&mut self, expr: &Expr) -> Result<LPath, VmSignal> {
        match expr {
            Expr::FunctionCall { .. } | Expr::MethodCall { .. } | Expr::StaticCall { .. } => {
                self.returned_reference = None;
                self.eval(expr)?;
                match self.returned_reference.take() {
                    Some(id) => Ok(LPath {
                        base: LBase::Reference(id),
                        dims: vec![],
                    }),
                    None => Err(self.throw_error("Error", "Call does not return a reference")),
                }
            }
            Expr::Variable(name) => Ok(LPath {
                base: LBase::Var(name.clone()),
                dims: Vec::new(),
            }),
            Expr::VariableVariable(inner) => {
                let n = self.eval(inner)?;
                let name = self.to_str(&n)?;
                Ok(LPath {
                    base: LBase::Var(name),
                    dims: Vec::new(),
                })
            }
            Expr::ArrayDimFetch { target, index } => {
                let mut path = self.resolve_lpath(target)?;
                let raw_key = match index {
                    Some(i) => self.eval(i)?,
                    None => PhpValue::Null,
                };
                // peek_path: ArrayAccess type check must not deep-snapshot sibling trees.
                if let Some(PhpValue::Object(id)) = self.peek_path(&path) {
                    let class = self.object_class_lower(id);
                    if !self.instance_of(&class, "arrayaccess") {
                        return Err(self.throw_error("Error", "Cannot use object as array"));
                    }
                    self.native_reference_requested = true;
                    let result = self.call_method(id, "offsetGet", vec![raw_key]);
                    self.native_reference_requested = false;
                    let value = result?;
                    let reference = if let Some(id) = self.returned_reference.take() {
                        id
                    } else {
                        if !matches!(value, PhpValue::Object(_)) {
                            self.raise(crate::eval::E_NOTICE, &format!("Indirect modification of overloaded element of {class} has no effect"))?;
                        }
                        self.refs.insert(value)
                    };
                    return Ok(LPath {
                        base: LBase::Reference(reference),
                        dims: vec![],
                    });
                }
                let key = match index {
                    Some(_) => Some(self.array_key(&raw_key)?),
                    None => None,
                };
                if let LBase::Var(n) = &path.base
                    && n == "GLOBALS"
                {
                    let Some(k) = key else {
                        return Err(self.throw_error("Error", "Cannot use [] for writing"));
                    };
                    return Ok(LPath {
                        base: LBase::Var(format!("\0g:{k}")),
                        dims: Vec::new(),
                    });
                }
                path.dims.push(key);
                Ok(path)
            }
            Expr::PropertyFetch {
                target, property, ..
            } => {
                let t = self.eval(target)?;
                let name = self.member_name(property)?;
                if name.starts_with('\0') {
                    return Err(self
                        .throw_error("Error", "Cannot access property starting with a null byte"));
                }
                match t {
                    PhpValue::Object(id) => Ok(LPath {
                        base: LBase::Prop(id, self.property_storage_key(id, &name)),
                        dims: Vec::new(),
                    }),
                    other => {
                        let tn = if other.is_null() {
                            "null"
                        } else {
                            other.type_name()
                        };
                        Err(self.throw_error(
                            "Error",
                            &format!("Attempt to assign property \"{name}\" on {tn}"),
                        ))
                    }
                }
            }
            Expr::StaticProperty { class, property } => {
                let lower = self.resolve_class_expr(class)?;
                match self.find_static_owner(&lower, property) {
                    Some(owner) => Ok(LPath {
                        base: LBase::StaticProp(owner, property.clone()),
                        dims: Vec::new(),
                    }),
                    None => {
                        let cname = self.class_display_name(&lower);
                        Err(self.throw_error(
                            "Error",
                            &format!("Access to undeclared static property {cname}::${property}"),
                        ))
                    }
                }
            }
            _ => Err(self.throw_error("Error", "Cannot assign to this expression")),
        }
    }

    pub fn assign_to(&mut self, target: &Expr, value: PhpValue) -> Result<(), VmSignal> {
        match target {
            Expr::ArrayLiteral(items) => {
                let pairs: Vec<Option<(Option<&Expr>, &Expr)>> = items
                    .iter()
                    .map(|el: &ArrayElement| {
                        if el.key.is_none() && el.value == Expr::Null {
                            None
                        } else {
                            Some((el.key.as_ref(), &el.value))
                        }
                    })
                    .collect();
                self.destructure(&value, &pairs)
            }
            Expr::ListDestructure(items) => {
                let pairs: Vec<Option<(Option<&Expr>, &Expr)>> = items
                    .iter()
                    .map(|it| it.as_ref().map(|(k, v)| (k.as_ref(), v)))
                    .collect();
                self.destructure(&value, &pairs)
            }
            Expr::ArrayDimFetch {
                target: container,
                index,
            } => {
                let mut path = self.resolve_lpath(container)?;
                // peek_path: ArrayAccess type check must not deep-snapshot sibling trees
                // (WordPress theme.json schema builds are O(n²) otherwise once any
                // request-local array element reference exists).
                // Retaining an array snapshot across the write forces a full CoW clone.
                let parent = match &path.base {
                    LBase::Var(name)
                        if path.dims.is_empty()
                            && matches!(
                                self.frame().vars.get(name),
                                Some(VarSlot::Value(PhpValue::Array(_)))
                            ) =>
                    {
                        None
                    }
                    _ => self.peek_path(&path),
                };
                let key = match index {
                    Some(i) => self.eval(i)?,
                    None => PhpValue::Null,
                };
                if let Some(PhpValue::Object(id)) = parent {
                    let class = self.object_class_lower(id);
                    if self.instance_of(&class, "arrayaccess") {
                        self.call_method(id, "offsetSet", vec![key, value])?;
                        return Ok(());
                    }
                    let cname = self.class_display_name(&class);
                    return Err(self.throw_error(
                        "Error",
                        &format!("Cannot use object of type {cname} as array"),
                    ));
                }
                if matches!(&path.base, LBase::Var(name) if name == "GLOBALS") {
                    if index.is_none() {
                        return Err(self.throw_error("Error", "Cannot use [] for writing"));
                    }
                    let key = self.array_key(&key)?;
                    return self.write_path(
                        &LPath {
                            base: LBase::Var(format!("\0g:{key}")),
                            dims: vec![],
                        },
                        value,
                    );
                }
                path.dims.push(if index.is_some() {
                    Some(self.array_key(&key)?)
                } else {
                    None
                });
                self.write_path(&path, value)
            }
            _ => {
                let path = self.resolve_lpath(target)?;
                self.write_path(&path, value)
            }
        }
    }

    fn destructure(
        &mut self,
        value: &PhpValue,
        pairs: &[Option<(Option<&Expr>, &Expr)>],
    ) -> Result<(), VmSignal> {
        let mut position: i64 = 0;
        for pair in pairs {
            let Some((key_expr, target)) = pair else {
                position += 1;
                continue;
            };
            let key = match key_expr {
                Some(k) => self.eval(k)?,
                None => {
                    let k = PhpValue::Int(position);
                    position += 1;
                    k
                }
            };
            let item = match value {
                PhpValue::Array(a) => {
                    let ak = self.array_key(&key)?;
                    match a.get(&ak) {
                        Some(v) => v.clone(),
                        None => {
                            self.warn(&format!("Undefined array key {}", describe_key(&ak)))?;
                            PhpValue::Null
                        }
                    }
                }
                _ => PhpValue::Null,
            };
            self.assign_to(target, item)?;
        }
        Ok(())
    }

    pub fn unset_expr(&mut self, target: &Expr) -> Result<(), VmSignal> {
        match target {
            Expr::Variable(_)
            | Expr::VariableVariable(_)
            | Expr::ArrayDimFetch { .. }
            | Expr::PropertyFetch { .. } => {
                if let Expr::ArrayDimFetch {
                    target: container,
                    index: Some(index),
                } = target
                    && let Some(PhpValue::Object(id)) = self.eval_quiet(container)?
                {
                    let class = self.object_class_lower(id);
                    if self.instance_of(&class, "arrayaccess") {
                        let k = self.eval(index)?;
                        self.call_method(id, "offsetUnset", vec![k])?;
                    }
                    return Ok(());
                }
                if let Expr::PropertyFetch { target: obj, .. } = target
                    && !matches!(self.eval_quiet(obj)?, Some(PhpValue::Object(_)))
                {
                    return Ok(());
                }
                let path = self.resolve_lpath(target)?;
                self.unset_path(&path)
            }
            _ => Ok(()),
        }
    }

    pub fn array_key(&mut self, v: &PhpValue) -> Result<ArrayKey, VmSignal> {
        match v {
            PhpValue::Array(_) | PhpValue::Object(_) | PhpValue::Closure(_) => {
                let tn = v.type_name();
                Err(self.throw_error("TypeError", &format!("Illegal offset type: {tn}")))
            }
            PhpValue::Float(f) => Ok(ArrayKey::Int(*f as i64)),
            other => Ok(ArrayKey::from_value(other)),
        }
    }

    pub fn member_name(&mut self, expr: &Expr) -> Result<String, VmSignal> {
        match expr {
            Expr::String(s) => Ok(s.to_string()),
            other => {
                let v = self.eval(other)?;
                self.to_str(&v)
            }
        }
    }

    fn call_magic_get(
        &mut self,
        id: phc_value::ObjectId,
        name: &str,
    ) -> Result<PhpValue, VmSignal> {
        if !self
            .arena
            .get_mut(id)
            .is_some_and(|o| o.enter_magic(crate::arena::Magic::Get, name.to_string()))
        {
            let class = self.object_class_lower(id);
            self.warn(&format!(
                "Undefined property: {}::${name}",
                self.class_display_name(&class)
            ))?;
            return Ok(PhpValue::Null);
        }
        let result = self.call_method(id, "__get", vec![PhpValue::from_string(name)]);
        if let Some(o) = self.arena.get_mut(id) {
            o.leave_magic(crate::arena::Magic::Get, name);
        }
        result
    }

    pub fn read_property(&mut self, target: &PhpValue, name: &str) -> Result<PhpValue, VmSignal> {
        if name.starts_with('\0') {
            return Err(
                self.throw_error("Error", "Cannot access property starting with a null byte")
            );
        }
        match target {
            PhpValue::Object(id) => {
                let key = self.property_storage_key(*id, name);
                let base = LBase::Prop(*id, key.clone());
                if let Some((owner, p, _)) = self.property_contract(&base)
                    && !self.property_visible(&owner, p.visibility)
                    && self
                        .find_method(&self.object_class_lower(*id), "__get")
                        .is_some()
                {
                    return self.call_magic_get(*id, name);
                }
                self.property_access(&base)?;
                if let Some(value) = self.read_path(&LPath {
                    base: base.clone(),
                    dims: vec![],
                }) {
                    return Ok(value);
                }
                let class = self.object_class_lower(*id);
                if let Some((owner, p, _)) = self.property_contract(&base)
                    && p.type_hint.is_some()
                    && !self.arena.get(*id).is_some_and(|o| o.was_unset(&key))
                {
                    return Err(self.throw_error("Error",&format!("Typed property {owner}::${name} must not be accessed before initialization")));
                }
                if self.find_method(&class, "__get").is_some() {
                    return self.call_magic_get(*id, name);
                }
                let cname = self.class_display_name(&class);
                self.warn(&format!("Undefined property: {cname}::${name}"))?;
                Ok(PhpValue::Null)
            }
            PhpValue::Null => {
                self.warn(&format!("Attempt to read property \"{name}\" on null"))?;
                Ok(PhpValue::Null)
            }
            other => {
                let tn = other.type_name();
                self.warn(&format!("Attempt to read property \"{name}\" on {tn}"))?;
                Ok(PhpValue::Null)
            }
        }
    }

    pub fn read_dim(&mut self, target: &PhpValue, key: &PhpValue) -> Result<PhpValue, VmSignal> {
        match target {
            PhpValue::Array(a) => {
                let k = self.array_key(key)?;
                if let Some(id) = a.reference(&k) {
                    return Ok(self.refs.get(id).cloned().unwrap_or_default());
                }
                match a.get(&k) {
                    Some(v) => Ok(v.clone()),
                    None => {
                        self.warn(&format!("Undefined array key {}", describe_key(&k)))?;
                        Ok(PhpValue::Null)
                    }
                }
            }
            PhpValue::String(s) => {
                if let PhpValue::String(ks) = key
                    && !ks.as_str().is_some_and(crate::ops::is_numeric_str)
                {
                    return Err(self.throw_error(
                        "TypeError",
                        "Cannot access offset of type string on string",
                    ));
                }
                match string_offset(s, key) {
                    Some(byte) => Ok(byte),
                    None => {
                        self.warn(&format!("Uninitialized string offset {}", key.to_int()))?;
                        Ok(PhpValue::from_string(""))
                    }
                }
            }
            PhpValue::Object(id) => {
                let class = self.object_class_lower(*id);
                if self.instance_of(&class, "arrayaccess") {
                    return self.call_method(*id, "offsetGet", vec![key.clone()]);
                }
                let cname = self.class_display_name(&class);
                Err(self.throw_error(
                    "Error",
                    &format!("Cannot use object of type {cname} as array"),
                ))
            }
            PhpValue::Null => {
                self.warn("Trying to access array offset on null")?;
                Ok(PhpValue::Null)
            }
            other => {
                let tn = other.type_name();
                self.warn(&format!("Trying to access array offset on {tn}"))?;
                Ok(PhpValue::Null)
            }
        }
    }

    fn eval_array_literal(&mut self, items: &[ArrayElement]) -> Result<PhpValue, VmSignal> {
        let mut arr = PhpArray::with_capacity(items.len());
        for el in items {
            if el.unpack {
                let v = self.eval(&el.value)?;
                match v {
                    PhpValue::Array(src) => {
                        for (k, v) in src.iter() {
                            let key = match k {
                                ArrayKey::Int(_) => arr
                                    .append_key()
                                    .map_err(|message| self.throw_error("Error", message))?,
                                ArrayKey::Str(_) => k.clone(),
                            };
                            arr.unbind_reference(&key);
                            arr.insert(key.clone(), v.clone());
                            if let Some(id) = src.reference(&k) {
                                arr.bind_reference(key, id);
                            }
                        }
                    }
                    PhpValue::Object(id) => {
                        let items = self.iterate_to_vec(PhpValue::Object(id))?;
                        for (_, v) in items {
                            let k = arr
                                .append_key()
                                .map_err(|message| self.throw_error("Error", message))?;
                            arr.insert(k, v);
                        }
                    }
                    _ => {
                        return Err(self
                            .throw_error("Error", "Only arrays and Traversables can be unpacked"));
                    }
                }
                continue;
            }
            let key = match &el.key {
                Some(k) => {
                    let value = self.eval(k)?;
                    self.array_key(&value)?
                }
                None => arr
                    .append_key()
                    .map_err(|message| self.throw_error("Error", message))?,
            };
            if el.by_ref {
                let path = self.resolve_lpath(&el.value)?;
                let id = self.make_path_ref(&path)?;
                let value = self.refs.get(id).cloned().unwrap_or_default();
                arr.insert(key.clone(), value);
                arr.bind_reference(key, id);
                self.has_container_refs = true;
            } else {
                let value = self.eval(&el.value)?;
                arr.unbind_reference(&key);
                arr.insert(key, value);
            }
        }
        Ok(PhpValue::from_array(arr))
    }

    /// Materializes any iterable (array, Iterator, IteratorAggregate, plain object) as key/value pairs.
    pub fn iterate_to_vec(&mut self, v: PhpValue) -> Result<Vec<(PhpValue, PhpValue)>, VmSignal> {
        match v {
            PhpValue::Array(a) => Ok(a
                .iter()
                .map(|(k, v)| (k.to_php_value(), v.clone()))
                .collect()),
            PhpValue::Object(id) => {
                let class = self.object_class_lower(id);
                if self.instance_of(&class, "iteratoraggregate") {
                    let inner = self.call_method(id, "getIterator", vec![])?;
                    return self.iterate_to_vec(inner);
                }
                if self.instance_of(&class, "iterator") {
                    let mut out = Vec::new();
                    self.call_method(id, "rewind", vec![])?;
                    while self.call_method(id, "valid", vec![])?.is_truthy() {
                        let val = self.call_method(id, "current", vec![])?;
                        let key = self.call_method(id, "key", vec![])?;
                        out.push((key, val));
                        self.call_method(id, "next", vec![])?;
                        self.tick()?;
                    }
                    return Ok(out);
                }
                Ok(self
                    .arena
                    .get(id)
                    .map(|o| {
                        o.properties
                            .iter()
                            .map(|(k, v)| (PhpValue::from_string(k), v.clone()))
                            .collect()
                    })
                    .unwrap_or_default())
            }
            _ => Ok(Vec::new()),
        }
    }

    fn eval_unary(&mut self, op: UnaryOp, inner: &Expr) -> Result<PhpValue, VmSignal> {
        match op {
            UnaryOp::Not => Ok(PhpValue::Bool(!self.eval(inner)?.is_truthy())),
            UnaryOp::Neg => {
                let v = self.eval(inner)?;
                match v {
                    PhpValue::Int(i) => Ok(i
                        .checked_neg()
                        .map(PhpValue::Int)
                        .unwrap_or(PhpValue::Float(-(i as f64)))),
                    PhpValue::Float(f) => Ok(PhpValue::Float(-f)),
                    other => self.arith(BinaryOp::Mul, &other, &PhpValue::Int(-1)),
                }
            }
            UnaryOp::Plus => {
                let v = self.eval(inner)?;
                self.arith(BinaryOp::Mul, &v, &PhpValue::Int(1))
            }
            UnaryOp::BitwiseNot => {
                let v = self.eval(inner)?;
                Ok(PhpValue::Int(!v.to_int()))
            }
            UnaryOp::Silence => {
                self.silence_depth += 1;
                let r = self.eval(inner);
                self.silence_depth -= 1;
                r
            }
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                let path = self.resolve_lpath(inner)?;
                let old = match self.read_path(&path) {
                    Some(v) => v,
                    None => {
                        if let LBase::Var(name) = &path.base
                            && path.dims.is_empty()
                        {
                            self.warn(&format!("Undefined variable ${name}"))?;
                        }
                        PhpValue::Null
                    }
                };
                let inc = matches!(op, UnaryOp::PreInc | UnaryOp::PostInc);
                if let Some(counts) = &mut self.operator_counts {
                    counts.ast += 1;
                }
                let new = self.increment_value(&old, inc)?;
                self.write_path(&path, new.clone())?;
                Ok(if matches!(op, UnaryOp::PreInc | UnaryOp::PreDec) {
                    new
                } else {
                    old
                })
            }
        }
    }

    pub fn cast(&mut self, kind: CastKind, v: PhpValue) -> Result<PhpValue, VmSignal> {
        Ok(match kind {
            CastKind::Int => PhpValue::Int(match &v {
                PhpValue::String(s) => crate::ops::parse_numeric_prefix(&s.to_utf8_lossy())
                    .map(|(n, _)| match n {
                        crate::ops::Num::Int(i) => i,
                        crate::ops::Num::Float(f) => f as i64,
                    })
                    .unwrap_or(0),
                PhpValue::Float(f) if !f.is_finite() => 0,
                other => other.to_int(),
            }),
            CastKind::Float => PhpValue::Float(match &v {
                PhpValue::String(s) => crate::ops::parse_numeric_prefix(&s.to_utf8_lossy())
                    .map(|(n, _)| n.as_f64())
                    .unwrap_or(0.0),
                other => other.to_float(),
            }),
            CastKind::String => PhpValue::String(self.to_bytes_string(&v)?),
            CastKind::Bool => PhpValue::Bool(v.is_truthy()),
            CastKind::Array => match v {
                PhpValue::Null => PhpValue::empty_array(),
                PhpValue::Array(_) => v,
                PhpValue::Object(id) => {
                    let mut arr = PhpArray::new();
                    for (key, value) in self.wire_object_properties(id) {
                        arr.insert(key, value);
                    }
                    PhpValue::from_array(arr)
                }
                other => PhpValue::from_array(PhpArray::from_vec(vec![other])),
            },
            CastKind::Object => match v {
                PhpValue::Object(_) | PhpValue::Closure(_) => v,
                PhpValue::Array(a) => {
                    let mut obj = PhpObject::new("stdClass");
                    for (k, v) in a.iter() {
                        obj.properties.insert(k.to_string(), v.clone());
                    }
                    PhpValue::Object(self.arena.insert(obj))
                }
                PhpValue::Null => PhpValue::Object(self.arena.insert(PhpObject::new("stdClass"))),
                other => {
                    let mut obj = PhpObject::new("stdClass");
                    obj.properties.insert("scalar".into(), other);
                    PhpValue::Object(self.arena.insert(obj))
                }
            },
            CastKind::Unset => PhpValue::Null,
        })
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<PhpValue, VmSignal> {
        match op {
            BinaryOp::BooleanAnd | BinaryOp::LogicalAnd => {
                let l = self.eval(left)?.is_truthy();
                Ok(PhpValue::Bool(l && self.eval(right)?.is_truthy()))
            }
            BinaryOp::BooleanOr | BinaryOp::LogicalOr => {
                let l = self.eval(left)?.is_truthy();
                Ok(PhpValue::Bool(l || self.eval(right)?.is_truthy()))
            }
            BinaryOp::LogicalXor => {
                let l = self.eval(left)?.is_truthy();
                let r = self.eval(right)?.is_truthy();
                Ok(PhpValue::Bool(l ^ r))
            }
            BinaryOp::NullCoalesce => match self.eval_quiet(left)? {
                Some(v) if !v.is_null() => Ok(v),
                _ => self.eval(right),
            },
            BinaryOp::Instanceof => {
                let l = self.eval(left)?;
                let target = match right {
                    Expr::Constant(name) => self.instanceof_target(name)?,
                    other => match self.eval(other)? {
                        PhpValue::String(s) => s
                            .to_utf8_lossy()
                            .trim_start_matches('\\')
                            .to_ascii_lowercase(),
                        PhpValue::Object(id) => self.object_class_lower(id),
                        _ => {
                            return Err(self.throw_error(
                                "Error",
                                "Class name must be a valid object or a string",
                            ));
                        }
                    },
                };
                Ok(PhpValue::Bool(match l {
                    PhpValue::Object(id) => {
                        let class = self.object_class_lower(id);
                        self.instance_of(&class, &target)
                    }
                    PhpValue::Closure(_) => target == "closure",
                    _ => false,
                }))
            }
            _ => {
                let l = self.eval(left)?;
                let r = self.eval(right)?;
                self.binary_values(op, &l, &r)
            }
        }
    }

    pub fn binary_values(
        &mut self,
        op: BinaryOp,
        l: &PhpValue,
        r: &PhpValue,
    ) -> Result<PhpValue, VmSignal> {
        Ok(match op {
            BinaryOp::Concat => {
                let mut s = self.to_bytes_string(l)?;
                s.push_bytes(self.to_bytes_string(r)?.as_bytes());
                PhpValue::String(s)
            }
            BinaryOp::Eq => PhpValue::Bool(self.loose_equals(l, r)),
            BinaryOp::NotEq => PhpValue::Bool(!self.loose_equals(l, r)),
            BinaryOp::Identical => PhpValue::Bool(l.strict_eq(r)),
            BinaryOp::NotIdentical => PhpValue::Bool(!l.strict_eq(r)),
            BinaryOp::Lt => PhpValue::Bool(self.compare_values(l, r) == Ordering::Less),
            BinaryOp::LtEq => PhpValue::Bool(self.compare_values(l, r) != Ordering::Greater),
            BinaryOp::Gt => PhpValue::Bool(self.compare_values(l, r) == Ordering::Greater),
            BinaryOp::GtEq => PhpValue::Bool(self.compare_values(l, r) != Ordering::Less),
            BinaryOp::Spaceship => PhpValue::Int(match self.compare_values(l, r) {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            }),
            other => return self.arith(other, l, r),
        })
    }

    fn eval_assign(
        &mut self,
        op: AssignOp,
        target: &Expr,
        value: &Expr,
    ) -> Result<PhpValue, VmSignal> {
        match op {
            AssignOp::Assign => {
                let v = self.eval(value)?;
                self.assign_to(target, v.clone())?;
                Ok(v)
            }
            AssignOp::AssignRef => {
                let source = self.resolve_lpath(value)?;
                let id = self.make_path_ref(&source)?;
                let target = self.resolve_lpath(target)?;
                self.bind_path_ref(&target, id)?;
                Ok(self.refs.get(id).cloned().unwrap_or_default())
            }
            AssignOp::NullCoalesceAssign => {
                if let Some(v) = self.eval_quiet(target)?
                    && !v.is_null()
                {
                    return Ok(v);
                }
                let v = self.eval(value)?;
                self.assign_to(target, v.clone())?;
                Ok(v)
            }
            compound => {
                let path = self.resolve_lpath(target)?;
                let suffix = if matches!(compound, AssignOp::ConcatAssign) {
                    Some(self.eval(value)?)
                } else {
                    None
                };
                let current = match self.read_path(&path) {
                    Some(v) => v,
                    None => {
                        match (&path.base, path.dims.last()) {
                            (LBase::Var(name), None) => {
                                self.warn(&format!("Undefined variable ${name}"))?;
                            }
                            (_, Some(Some(k))) => {
                                self.warn(&format!("Undefined array key {}", describe_key(k)))?;
                            }
                            _ => {}
                        }
                        PhpValue::Null
                    }
                };
                let rhs = match suffix {
                    Some(v) => v,
                    None => self.eval(value)?,
                };
                if matches!(compound, AssignOp::ConcatAssign)
                    && path.dims.is_empty()
                    && let LBase::Var(name) = &path.base
                    && let (PhpValue::String(_), PhpValue::String(suffix)) = (&current, &rhs)
                    && let Some(VarSlot::Value(PhpValue::String(buf))) =
                        self.frame_mut().vars.get_mut(name)
                {
                    drop(current);
                    let copied = if buf.is_shared() { buf.len() } else { 0 };
                    buf.push_bytes(suffix.as_bytes());
                    let result = PhpValue::String(buf.clone());
                    self.record_alloc(copied + suffix.len());
                    return Ok(result);
                }
                let bin = match compound {
                    AssignOp::AddAssign => BinaryOp::Add,
                    AssignOp::SubAssign => BinaryOp::Sub,
                    AssignOp::MulAssign => BinaryOp::Mul,
                    AssignOp::DivAssign => BinaryOp::Div,
                    AssignOp::ModAssign => BinaryOp::Mod,
                    AssignOp::PowAssign => BinaryOp::Pow,
                    AssignOp::ConcatAssign => BinaryOp::Concat,
                    AssignOp::BitwiseAndAssign => BinaryOp::BitwiseAnd,
                    AssignOp::BitwiseOrAssign => BinaryOp::BitwiseOr,
                    AssignOp::BitwiseXorAssign => BinaryOp::BitwiseXor,
                    AssignOp::ShiftLeftAssign => BinaryOp::ShiftLeft,
                    AssignOp::ShiftRightAssign => BinaryOp::ShiftRight,
                    _ => BinaryOp::Add,
                };
                let result = self.binary_values(bin, &current, &rhs)?;
                self.write_path(&path, result.clone())?;
                Ok(result)
            }
        }
    }

    fn eval_match(&mut self, subject: &Expr, arms: &[MatchArm]) -> Result<PhpValue, VmSignal> {
        let s = self.eval(subject)?;
        let mut default_arm = None;
        for arm in arms {
            match &arm.conditions {
                None => default_arm = Some(&arm.body),
                Some(conds) => {
                    for c in conds {
                        let v = self.eval(c)?;
                        if s.strict_eq(&v) {
                            return self.eval(&arm.body);
                        }
                    }
                }
            }
        }
        if let Some(body) = default_arm {
            return self.eval(body);
        }
        let shown = match &s {
            PhpValue::String(st) => format!(
                "'{}'",
                st.to_utf8_lossy()
                    .replace('\\', "\\\\")
                    .replace('\'', "\\'")
            ),
            PhpValue::Object(_) | PhpValue::Closure(_) => "of type object".to_string(),
            PhpValue::Array(_) => "of type array".to_string(),
            PhpValue::Bool(b) => {
                if *b {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            PhpValue::Null => "NULL".to_string(),
            other => other.to_php_string(),
        };
        Err(self.throw_error(
            "UnhandledMatchError",
            &format!("Unhandled match case {shown}"),
        ))
    }

    fn eval_first_class_callable(&mut self, target: &Expr) -> Result<PhpValue, VmSignal> {
        let callable = match target {
            Expr::MethodCall { target, method, .. } => {
                let obj = self.eval(target)?;
                let name = self.eval(method)?;
                let mut a = PhpArray::new();
                a.push(obj);
                a.push(name);
                PhpValue::from_array(a)
            }
            Expr::StaticCall { class, method, .. } => {
                let (class_name, name) = self.eval_static_name(class, method, false)?;
                let display = self.class_display_name(&class_name);
                let name = PhpValue::from_string(name);
                let mut a = PhpArray::new();
                a.push(PhpValue::from_string(display));
                a.push(name);
                PhpValue::from_array(a)
            }
            Expr::Constant(name) => {
                let (primary, fallback) = self.current_ctx().resolve_function(name);
                let resolved = std::iter::once(primary.clone())
                    .chain(fallback)
                    .find(|candidate| self.function_exists(candidate))
                    .unwrap_or(primary);
                PhpValue::from_string(resolved)
            }
            other => self.eval(other)?,
        };
        if !self.prepare_callable(&callable)? {
            return Err(self.throw_error("TypeError", "Value cannot be converted to callable"));
        }
        let c = PhpClosure {
            yields: false,
            returns_reference: false,
            params: Arc::new(Vec::new()),
            captured: Default::default(),
            return_type: None,
            body: Arc::new(Vec::new()),
            bound_this: None,
            bound_class: None,
            static_class: None,
            ctx: self.current_ctx(),
            target: Some(callable),
        };
        Ok(PhpValue::Closure(self.closures.insert(c)))
    }

    fn eval_function_call(
        &mut self,
        callee: &Expr,
        args: &[phc_syntax::CallArg],
    ) -> Result<PhpValue, VmSignal> {
        let callable = match callee {
            Expr::Constant(name) => PhpValue::from_string(name),
            other => self.eval(other)?,
        };
        let params = self.callable_parameters(&callable);
        let name = match &callable {
            PhpValue::String(s) => s.as_str(),
            _ => None,
        };
        let (pos, named, paths) =
            self.eval_call_args(args, params.as_deref().map(Vec::as_slice), name)?;
        let (v, wb) = self.with_argument_paths(paths.clone(), |iso| match callee {
            Expr::Constant(name) => iso.call_function_named(name, pos, named),
            _ => iso.call_value(&callable, pos, named),
        })?;
        let reference = self.returned_reference;
        self.apply_evaluated_writebacks(&paths, wb)?;
        self.returned_reference = reference;
        Ok(v)
    }

    fn clone_value(&mut self, v: PhpValue) -> Result<PhpValue, VmSignal> {
        match v {
            PhpValue::Object(id) => {
                let Some(mut obj) = self.arena.get(id).cloned() else {
                    return Err(self.throw_error("Error", "__clone method called on non-object"));
                };
                let class = obj.class_name.to_ascii_lowercase();
                obj.reset_magic();
                let aliases: Vec<_> = self
                    .property_refs
                    .iter()
                    .filter(|((object, _), _)| *object == id)
                    .map(|((_, name), reference)| (name.clone(), *reference))
                    .collect();
                let new_id = self.arena.insert(obj);
                for (name, reference) in aliases {
                    self.property_refs.insert((new_id, name.clone()), reference);
                    let base = LBase::Prop(new_id, name);
                    self.reference_constraints
                        .entry(reference)
                        .or_default()
                        .push(base);
                }
                if self.find_method(&class, "__clone").is_some() {
                    self.call_method(new_id, "__clone", vec![])?;
                }
                Ok(PhpValue::Object(new_id))
            }
            PhpValue::Closure(cid) => {
                let c = self.closures.get(cid).cloned();
                match c {
                    Some(c) => Ok(PhpValue::Closure(self.closures.insert(c))),
                    None => Ok(PhpValue::Null),
                }
            }
            _ => Err(self.throw_error("Error", "__clone method called on non-object")),
        }
    }

    #[allow(clippy::too_many_arguments)] // Mirrors PHP closure syntax metadata; no host authority is passed.
    fn create_closure(
        &mut self,
        returns_reference: bool,
        is_static: bool,
        params: &Arc<Vec<Param>>,
        uses: &[UseCapture],
        return_type: Option<&str>,
        body: &Arc<Vec<Stmt>>,
        is_arrow: bool,
    ) -> Result<PhpValue, VmSignal> {
        use crate::symbols::ClosureCaptureSpec;
        let capture_spec = self
            .current_ctx()
            .unit
            .capture(params, body, is_arrow, uses);
        let mut captured = IndexMap::with_capacity(uses.len());
        if is_arrow {
            let mut capture = |name: &String| {
                if let Some(slot) = self.frame().vars.get(name) {
                    let value = match slot {
                        VarSlot::Value(v) => v.clone(),
                        VarSlot::Ref(id) => self.refs.get(*id).cloned().unwrap_or_default(),
                    };
                    captured.insert(name.clone(), VarSlot::Value(value));
                }
            };
            match &capture_spec.spec {
                ClosureCaptureSpec::Named(names) => names.iter().for_each(capture),
                ClosureCaptureSpec::Explicit(_) => unreachable!(),
                ClosureCaptureSpec::Dynamic => {
                    for name in self.frame().vars.keys() {
                        if name != "this"
                            && !crate::eval::is_superglobal_name(name)
                            && !params.iter().any(|p| p.name == *name)
                        {
                            capture(name);
                        }
                    }
                }
            }
        }
        if let ClosureCaptureSpec::Explicit(uses) = &capture_spec.spec {
            for u in uses {
                if u.by_ref {
                    let id = self.make_var_ref(&u.name);
                    captured.insert(u.name.clone(), VarSlot::Ref(id));
                } else {
                    let v = match self.read_var(&u.name) {
                        Some(v) => v,
                        None => {
                            self.warn(&format!("Undefined variable ${}", u.name))?;
                            PhpValue::Null
                        }
                    };
                    captured.insert(u.name.clone(), VarSlot::Value(v));
                }
            }
        }
        let frame = self.frame();
        let closure = PhpClosure {
            yields: capture_spec.yields,
            returns_reference,
            params: Arc::clone(params),
            captured,
            return_type: return_type.map(str::to_string),
            body: Arc::clone(body),
            bound_this: if is_static { None } else { frame.this_obj },
            bound_class: frame.class.clone(),
            static_class: frame.static_class.clone(),
            ctx: self.current_ctx(),
            target: None,
        };
        Ok(PhpValue::Closure(self.closures.insert(closure)))
    }

    fn magic_const(&self, m: MagicConst) -> PhpValue {
        let ctx = self.current_ctx();
        let frame = self.frame();
        match m {
            MagicConst::Dir => PhpValue::from_string(
                ctx.dir()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default(),
            ),
            MagicConst::File => PhpValue::from_string(
                ctx.file_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            ),
            MagicConst::Line(l) => PhpValue::Int(i64::from(l)),
            MagicConst::Class => {
                PhpValue::from_string(if ctx.eval_source && frame.function_name.is_none() {
                    String::new()
                } else {
                    frame.class.clone().unwrap_or_default()
                })
            }
            MagicConst::Function => {
                PhpValue::from_string(frame.function_name.clone().unwrap_or_default())
            }
            MagicConst::Method => {
                PhpValue::from_string(match (&frame.class, &frame.function_name) {
                    (Some(c), Some(f)) => format!("{c}::{f}"),
                    (None, Some(f)) => f.clone(),
                    _ => String::new(),
                })
            }
            MagicConst::Namespace => {
                PhpValue::from_string(ctx.namespace.clone().unwrap_or_default())
            }
        }
    }

    pub fn lookup_constant(&mut self, raw: &str) -> Result<PhpValue, VmSignal> {
        let ctx = self.current_ctx();
        let (primary, fallback) = ctx.resolve_constant(raw);
        for name in std::iter::once(primary.clone()).chain(fallback) {
            if let Some(v) = self.constants.get(&name) {
                return Ok(v.clone());
            }
            if let Some(v) = self.extensions.constants.get(&name) {
                return Ok(v.clone());
            }
            match name.to_ascii_lowercase().as_str() {
                "true" => return Ok(PhpValue::Bool(true)),
                "false" => return Ok(PhpValue::Bool(false)),
                "null" => return Ok(PhpValue::Null),
                _ => {}
            }
        }
        Err(self.throw_error("Error", &format!("Undefined constant \"{primary}\"")))
    }

    fn eval_static_name(
        &mut self,
        class: &Expr,
        name: &Expr,
        constant: bool,
    ) -> Result<(String, String), VmSignal> {
        let name_first = matches!(class, Expr::Constant(n) if !matches!(n.to_ascii_lowercase().as_str(), "self" | "parent" | "static"));
        let evaluate_name = |iso: &mut Self| -> Result<String, VmSignal> {
            match iso.eval(name)? {
                PhpValue::String(name) => Ok(name.to_string()),
                value => Err(iso.throw_error(
                    if constant { "TypeError" } else { "Error" },
                    &if constant {
                        format!(
                            "Cannot use value of type {} as class constant name",
                            value.type_name()
                        )
                    } else {
                        "Method name must be a string".to_string()
                    },
                )),
            }
        };
        if name_first {
            let name = evaluate_name(self)?;
            let class = self.resolve_class_expr(class)?;
            Ok((class, name))
        } else {
            let class = self.resolve_class_expr(class)?;
            let name = evaluate_name(self)?;
            Ok((class, name))
        }
    }

    fn eval_class_constant(&mut self, class: &Expr, name: &str) -> Result<PhpValue, VmSignal> {
        if name.eq_ignore_ascii_case("class") {
            return match class {
                Expr::Constant(n) => {
                    let lower = n.to_ascii_lowercase();
                    if matches!(lower.as_str(), "self" | "static" | "parent") {
                        let l = self.resolve_class_name_to_lower(n)?;
                        Ok(PhpValue::from_string(self.class_display_name(&l)))
                    } else {
                        Ok(PhpValue::from_string(self.current_ctx().resolve_class(n)))
                    }
                }
                other => match self.eval(other)? {
                    PhpValue::Object(id) => Ok(PhpValue::from_string(
                        self.arena
                            .get(id)
                            .map(|o| o.class_name.clone())
                            .unwrap_or_default(),
                    )),
                    PhpValue::Closure(_) => Ok(PhpValue::from_string("Closure")),
                    _ => {
                        Err(self
                            .throw_error("TypeError", "Cannot use \"::class\" on non-object value"))
                    }
                },
            };
        }
        let lower = self.resolve_class_expr(class)?;
        self.class_constant(&lower, name)
    }

    /// String conversion for echo/concatenation, invoking `__toString` on objects.
    pub fn to_str(&mut self, v: &PhpValue) -> Result<String, VmSignal> {
        Ok(self.to_bytes_string(v)?.to_string())
    }
    pub fn to_bytes_string(&mut self, v: &PhpValue) -> Result<phc_value::PhpString, VmSignal> {
        match v {
            PhpValue::String(s) => Ok(s.clone()),
            PhpValue::Object(id) => {
                let class = self.object_class_lower(*id);
                if self.find_method(&class, "__tostring").is_some() {
                    let r = self.call_method(*id, "__toString", vec![])?;
                    return Ok(match r {
                        PhpValue::String(s) => s,
                        _ => r.to_php_string().into(),
                    });
                }
                let cname = self.class_display_name(&class);
                Err(self.throw_error(
                    "Error",
                    &format!("Object of class {cname} could not be converted to string"),
                ))
            }
            PhpValue::Closure(_) => Err(self.throw_error(
                "Error",
                "Object of class Closure could not be converted to string",
            )),
            PhpValue::Array(_) => {
                self.warn("Array to string conversion")?;
                Ok("Array".into())
            }
            other => Ok(other.to_php_string().into()),
        }
    }

    fn instanceof_target(&mut self, name: &str) -> Result<String, VmSignal> {
        let lower = name.to_ascii_lowercase();
        let frame = self.frame();
        Ok(match lower.as_str() {
            "self" => frame.class.clone().unwrap_or_default().to_ascii_lowercase(),
            "static" => frame
                .static_class
                .clone()
                .or_else(|| frame.class.clone())
                .unwrap_or_default()
                .to_ascii_lowercase(),
            "parent" => frame
                .class
                .as_ref()
                .and_then(|c| self.class_def(&c.to_ascii_lowercase()))
                .and_then(|d| d.parent.clone())
                .unwrap_or_default()
                .to_ascii_lowercase(),
            _ => {
                // Unqualified class names do not fall back to the global table.
                // `use Twig\Error\Error` must not match the builtin `Error`.
                let fq = self.current_ctx().resolve_class(name);
                match self.ensure_class(&fq)? {
                    Some(key) => key,
                    None => fq.to_ascii_lowercase(),
                }
            }
        })
    }
}

pub fn describe_key(k: &ArrayKey) -> String {
    match k {
        ArrayKey::Int(i) => i.to_string(),
        ArrayKey::Str(s) => format!("\"{s}\""),
    }
}

fn string_offset(s: &phc_value::PhpString, key: &PhpValue) -> Option<PhpValue> {
    let bytes = s.as_bytes();
    let len = bytes.len() as i64;
    let idx = match key {
        PhpValue::Int(i) => *i,
        PhpValue::String(s) => s.as_str()?.trim().parse::<i64>().ok()?,
        PhpValue::Float(f) => *f as i64,
        PhpValue::Bool(b) => i64::from(*b),
        _ => return None,
    };
    let idx = if idx < 0 { len + idx } else { idx };
    let byte = bytes.get(usize::try_from(idx).ok()?)?;
    Some(PhpValue::from_string([*byte]))
}

/// PHP's alphanumeric string increment: "a" -> "b", "Az" -> "Ba", "zz" -> "aaa".
pub(crate) fn perl_increment(s: &str) -> String {
    let mut bytes: Vec<u8> = s.bytes().collect();
    let mut i = bytes.len();
    loop {
        if i == 0 {
            let first = bytes.first().copied().unwrap_or(b'a');
            let prefix = match first {
                b'0'..=b'9' => b'1',
                b'A'..=b'Z' => b'A',
                _ => b'a',
            };
            bytes.insert(0, prefix);
            break;
        }
        i -= 1;
        match bytes[i] {
            b'z' => bytes[i] = b'a',
            b'Z' => bytes[i] = b'A',
            b'9' => bytes[i] = b'0',
            b'a'..=b'y' | b'A'..=b'Y' | b'0'..=b'8' => {
                bytes[i] += 1;
                break;
            }
            _ => break,
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
