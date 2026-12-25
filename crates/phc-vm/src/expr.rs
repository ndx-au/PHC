#![forbid(unsafe_code)]

use crate::arena::{PhpClosure, PhpObject, VarSlot};
use crate::eval::{LBase, LPath, RequestIsolate, VmSignal};
use indexmap::IndexMap;
use phc_syntax::{BinaryOp, CastKind, MagicConst, Param, Stmt, UseCapture};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use std::cmp::Ordering;
use std::sync::Arc;

impl RequestIsolate {
    // Declaration expressions supplied by reflection and default arguments
    // use the same verifier and register dispatcher as function bodies.
    pub(crate) fn initializer(&mut self, expr: &phc_syntax::Expr) -> Result<PhpValue, VmSignal> {
        let code =
            crate::bytecode::compile_function(&[], &[Stmt::Return(Some(expr.clone()))], false)
                .map_err(|error| self.fatal(error.to_string()))?;
        Ok(self.execute_bound_chunk(&code)?.unwrap_or_default())
    }

    pub(crate) fn quiet_dimension(
        &mut self,
        t: PhpValue,
        k: PhpValue,
    ) -> Result<Option<PhpValue>, VmSignal> {
        match &t {
            PhpValue::Array(a) => {
                let key = match self.array_key(&k) {
                    Ok(key) => key,
                    Err(_) => return Ok(None),
                };
                if let Some(id) = a.reference(&key) {
                    return Ok(self.refs.get(id).map(|v| self.reference_snapshot(v)));
                }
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

    pub(crate) fn quiet_property(
        &mut self,
        t: PhpValue,
        name: String,
    ) -> Result<Option<PhpValue>, VmSignal> {
        if name.starts_with('\0') {
            return Err(
                self.throw_error("Error", "Cannot access property starting with a null byte")
            );
        }
        match t {
            PhpValue::Object(id) => {
                let base = LBase::Prop(id, name.clone());
                let visible = self
                    .property_contract(&base)
                    .is_none_or(|(owner, p, _)| self.property_visible(&owner, p.visibility));
                if visible && let Some(value) = self.read_path(&LPath { base, dims: vec![] }) {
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
                    let entered = self
                        .arena
                        .get_mut(id)
                        .is_some_and(|o| o.enter_magic(crate::arena::Magic::Isset, name.clone()));
                    let isset = self.call_method(id, "__isset", vec![PhpValue::from_string(&name)]);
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
                    // A cell can itself hold array elements bound by recursive
                    // calls. Native consumers and foreach need those current values.
                    return Ok(self
                        .refs
                        .get(id)
                        .map(|v| self.reference_snapshot(v))
                        .unwrap_or_default());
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

    pub(crate) fn spread_array(&mut self, arr: &mut PhpArray, v: PhpValue) -> Result<(), VmSignal> {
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
                return Err(
                    self.throw_error("Error", "Only arrays and Traversables can be unpacked")
                );
            }
        }
        Ok(())
    }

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
                    .object_properties(id, false)
                    .into_iter()
                    .map(|(k, v)| (PhpValue::from_string(k), v))
                    .collect())
            }
            _ => Ok(Vec::new()),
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
                    let arr = self.property_array(id, true);
                    PhpValue::from_array(arr)
                }
                other => PhpValue::from_array(PhpArray::from_vec(vec![other])),
            },
            CastKind::Object => match v {
                PhpValue::Object(_) | PhpValue::Closure(_) => v,
                PhpValue::Array(a) => {
                    let mut obj = PhpObject::new("stdClass");
                    for (k, v) in a.iter() {
                        obj.put_slot(
                            k.to_string(),
                            a.reference(&k)
                                .map_or_else(|| VarSlot::Value(v.clone()), VarSlot::Ref),
                        );
                    }
                    PhpValue::Object(self.arena.insert(obj))
                }
                PhpValue::Null => PhpValue::Object(self.arena.insert(PhpObject::new("stdClass"))),
                other => {
                    let mut obj = PhpObject::new("stdClass");
                    obj.initialize_property("scalar".into(), other);
                    PhpValue::Object(self.arena.insert(obj))
                }
            },
            CastKind::Unset => PhpValue::Null,
        })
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

    pub(crate) fn unhandled_match(&mut self, s: &PhpValue) -> VmSignal {
        let shown = match s {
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
        self.throw_error(
            "UnhandledMatchError",
            &format!("Unhandled match case {shown}"),
        )
    }

    pub(crate) fn make_first_class_callable(
        &mut self,
        callable: PhpValue,
    ) -> Result<PhpValue, VmSignal> {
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

    pub(crate) fn clone_value(&mut self, v: PhpValue) -> Result<PhpValue, VmSignal> {
        match v {
            PhpValue::Object(id) => {
                let Some(mut obj) = self.arena.get(id).cloned() else {
                    return Err(self.throw_error("Error", "__clone method called on non-object"));
                };
                let class = obj.class_name.to_ascii_lowercase();
                obj.reset_magic();
                let aliases: Vec<_> = obj
                    .slots()
                    .filter_map(|(name, slot)| match slot {
                        VarSlot::Ref(r) => Some((name.clone(), *r)),
                        _ => None,
                    })
                    .collect();
                let new_id = self.arena.insert(obj);
                for (name, reference) in aliases {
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
    pub(crate) fn create_closure(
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

    pub(crate) fn magic_const(&self, m: MagicConst) -> PhpValue {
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
                return Ok(v.to_php_value());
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

    pub(crate) fn instanceof_target(&mut self, name: &str) -> Result<String, VmSignal> {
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
