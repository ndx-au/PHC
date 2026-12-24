//! Request-arena reference identity, including references retained by CoW array copies.
use crate::arena::{RefId, VarSlot};
use crate::eval::{LBase, LPath, RequestIsolate, VmSignal};
use crate::fast_hash::{FxHashMap, FxHashSet};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct ArgumentPath {
    pub position: Option<usize>,
    pub name: Option<String>,
    pub path: Option<LPath>,
}

impl RequestIsolate {
    pub(crate) fn validate_reference_constraints(
        &mut self,
        constraints: &[LBase],
        dims: &[Option<ArrayKey>],
        value: PhpValue,
    ) -> Result<PhpValue, VmSignal> {
        let mut accepted: Option<PhpValue> = None;
        for base in constraints {
            if self
                .property_contract(base)
                .is_none_or(|(_, p, _)| p.type_hint.is_none())
            {
                continue;
            }
            let candidate = self.validate_property_reference(
                &LPath {
                    base: base.clone(),
                    dims: dims.to_vec(),
                },
                value.clone(),
            )?;
            if let Some(previous) = &accepted {
                // Property type checks preserve array identity. Avoid recursive equality on
                // arbitrarily deep arrays when checking whether scalar coercions agree.
                let same = match (previous, &candidate) {
                    (PhpValue::Array(a), PhpValue::Array(b)) => Arc::ptr_eq(a, b),
                    (PhpValue::Float(a), PhpValue::Float(b)) => a.to_bits() == b.to_bits(),
                    _ => previous.strict_eq(&candidate),
                };
                if !same {
                    return Err(self.throw_error(
                        "TypeError",
                        "Incompatible typed property reference constraints",
                    ));
                }
            } else {
                accepted = Some(candidate);
            }
        }
        Ok(accepted.unwrap_or(value))
    }

    /// Supply explicit, request-local reference paths for one callback invocation.
    /// Native dispatch consumes these paths; nested calls cannot inherit them.
    pub fn with_argument_paths<T>(
        &mut self,
        paths: Vec<ArgumentPath>,
        call: impl FnOnce(&mut Self) -> Result<T, VmSignal>,
    ) -> Result<T, VmSignal> {
        let saved = self.argument_paths.replace(paths);
        let result = call(self);
        self.argument_paths = saved;
        result
    }

    pub(crate) fn reference_snapshot(&self, value: &PhpValue) -> PhpValue {
        if !self.has_container_refs {
            return value.clone();
        }
        let PhpValue::Array(array) = value else {
            return value.clone();
        };
        if array.is_empty() {
            return value.clone();
        }
        let needs_walk = array
            .iter()
            .any(|(k, v)| array.reference(k).is_some() || matches!(v, PhpValue::Array(_)));
        if !needs_walk {
            return value.clone();
        }
        fn snapshot(
            iso: &RequestIsolate,
            value: &PhpValue,
            seen_refs: &mut FxHashSet<RefId>,
            seen_arrays: &mut FxHashMap<*const PhpArray, PhpValue>,
            depth: usize,
        ) -> PhpValue {
            if depth >= 64 {
                return value.clone();
            }
            let PhpValue::Array(array) = value else {
                return value.clone();
            };
            let ptr = Arc::as_ptr(array);
            if let Some(cached) = seen_arrays.get(&ptr) {
                return cached.clone();
            }
            // Reserve before recursion so shared/cyclic graphs are not re-walked.
            seen_arrays.insert(ptr, PhpValue::Array(Arc::clone(array)));

            let mut result = Arc::clone(array);
            let mut changed = false;
            for (key, v) in array.iter() {
                let updated = if let Some(id) = array.reference(key) {
                    if !seen_refs.insert(id) {
                        continue;
                    }
                    let updated = iso
                        .refs
                        .get(id)
                        .map(|v| snapshot(iso, v, seen_refs, seen_arrays, depth + 1))
                        .unwrap_or_default();
                    seen_refs.remove(&id);
                    Some(updated)
                } else if matches!(v, PhpValue::Array(_)) {
                    Some(snapshot(iso, v, seen_refs, seen_arrays, depth + 1))
                } else {
                    None
                };
                if let Some(updated) = updated {
                    let unchanged = match (v, &updated) {
                        (PhpValue::Array(a), PhpValue::Array(b)) => Arc::ptr_eq(a, b),
                        (PhpValue::String(a), PhpValue::String(b)) => Arc::ptr_eq(a, b),
                        (PhpValue::Int(a), PhpValue::Int(b)) => a == b,
                        (PhpValue::Null, PhpValue::Null) => true,
                        _ => false,
                    };
                    if !unchanged {
                        Arc::make_mut(&mut result).insert(key.clone(), updated);
                        changed = true;
                    }
                }
            }
            let out = PhpValue::Array(result);
            if changed {
                seen_arrays.insert(ptr, out.clone());
            }
            out
        }
        snapshot(
            self,
            value,
            &mut FxHashSet::default(),
            &mut FxHashMap::default(),
            0,
        )
    }

    /// Resolve a path for type checks without materializing a deep reference snapshot of
    /// sibling/nested array trees. Follows array-element references along the path only.
    pub(crate) fn peek_path(&self, path: &LPath) -> Option<PhpValue> {
        let path = self.reference_path(path);
        let mut cur: PhpValue = match &path.base {
            LBase::Reference(id) => self.refs.get(*id)?.clone(),
            LBase::Var(name) => {
                if let Some(global) = name.strip_prefix("\0g:") {
                    match self.frames.first().and_then(|f| f.vars.get(global)) {
                        Some(VarSlot::Value(v)) => v.clone(),
                        Some(VarSlot::Ref(id)) => self.refs.get(*id)?.clone(),
                        None => return None,
                    }
                } else if name == "this" {
                    PhpValue::Object(self.frame().this_obj?)
                } else if crate::eval::is_superglobal_name(name) {
                    if name == "GLOBALS" {
                        return None; // dim writes use a dedicated GLOBALS path
                    }
                    self.global_refs
                        .get(name)
                        .and_then(|id| self.refs.get(*id))
                        .or_else(|| self.superglobals.get(name))
                        .cloned()?
                } else {
                    match self.frame().vars.get(name)? {
                        VarSlot::Value(v) => v.clone(),
                        VarSlot::Ref(id) => self.refs.get(*id)?.clone(),
                    }
                }
            }
            LBase::StaticProp(owner, prop) => self
                .classes
                .get(owner)?
                .static_properties
                .get(prop)?
                .clone(),
            LBase::Prop(id, prop) => self.arena.get(*id)?.properties.get(prop)?.clone(),
        };
        for dim in &path.dims {
            let key = dim.as_ref()?;
            cur = match &cur {
                PhpValue::Array(a) => {
                    if let Some(id) = a.reference(key) {
                        self.refs.get(id)?.clone()
                    } else {
                        a.get(key)?.clone()
                    }
                }
                _ => return None,
            };
        }
        Some(cur)
    }

    fn base_reference(&self, base: &LBase) -> Option<RefId> {
        match base {
            LBase::Reference(id) => Some(*id),
            LBase::Var(name) if name.starts_with("\0g:") => {
                let global = &name[3..];
                if crate::eval::is_superglobal_name(global) {
                    return self.global_refs.get(global).copied();
                }
                match self.frames.first().and_then(|f| f.vars.get(global)) {
                    Some(VarSlot::Ref(id)) => Some(*id),
                    _ => None,
                }
            }
            LBase::Var(name) => {
                self.global_refs
                    .get(name)
                    .copied()
                    .or_else(|| match self.frame().vars.get(name) {
                        Some(VarSlot::Ref(id)) => Some(*id),
                        _ => None,
                    })
            }
            LBase::Prop(id, name) => self.property_refs.get(&(*id, name.clone())).copied(),
            LBase::StaticProp(class, name) => self
                .static_refs
                .get(&(class.clone(), name.clone()))
                .copied(),
        }
    }

    /// Resolve reference-bearing container slots before borrowing a mutable value.
    pub(crate) fn reference_path(&self, path: &LPath) -> LPath {
        let mut normalized = self.property_path(path);
        if let LBase::Var(name) = &path.base
            && let Some(global) = name.strip_prefix("\0g:")
            && crate::eval::is_superglobal_name(global)
        {
            normalized.base = LBase::Var(global.to_string());
        }
        let path = &normalized;
        let mut out = path.clone();
        let mut current = if let Some(id) = self.base_reference(&path.base) {
            out.base = LBase::Reference(id);
            self.refs.get(id)
        } else {
            match &path.base {
                LBase::Var(name) if name.starts_with("\0g:") => {
                    self.frames
                        .first()
                        .and_then(|f| match f.vars.get(&name[3..]) {
                            Some(VarSlot::Value(v)) => Some(v),
                            _ => None,
                        })
                }
                LBase::Var(name) => {
                    self.superglobals
                        .get(name)
                        .or_else(|| match self.frame().vars.get(name) {
                            Some(VarSlot::Value(v)) => Some(v),
                            _ => None,
                        })
                }
                LBase::Prop(id, name) => self.arena.get(*id).and_then(|o| o.properties.get(name)),
                LBase::StaticProp(class, name) => self
                    .classes
                    .get(class)
                    .and_then(|c| c.static_properties.get(name)),
                LBase::Reference(id) => self.refs.get(*id),
            }
        };
        let mut consumed = 0;
        for (index, dim) in path.dims.iter().enumerate() {
            let (Some(PhpValue::Array(array)), Some(key)) = (current, dim) else {
                break;
            };
            if let Some(id) = array.reference(key) {
                out.base = LBase::Reference(id);
                consumed = index + 1;
                current = self.refs.get(id);
            } else {
                current = array.get(key);
            }
        }
        out.dims = path.dims[consumed..].to_vec();
        out
    }

    pub(crate) fn detach_property_constraint(&mut self, base: &LBase) {
        if let Some(id) = self.base_reference(base)
            && let Some(constraints) = self.reference_constraints.get_mut(&id)
        {
            constraints.retain(|p| p != base);
            if constraints.is_empty() {
                self.reference_constraints.remove(&id);
            }
        }
    }

    pub fn make_path_ref(&mut self, path: &LPath) -> Result<RefId, VmSignal> {
        if path.dims.is_empty() && matches!(&path.base, LBase::Var(name) if name == "this") {
            let Some(object) = self.frame().this_obj else {
                return Err(self.throw_error("Error", "Using $this when not in object context"));
            };
            // Each &$this captures the object handle in a new cell. Rebinding that
            // cell must not replace the method receiver or another &$this capture.
            return Ok(self.refs.insert(PhpValue::Object(object)));
        }
        let canonical = self.property_path(path);
        let path = &canonical;
        self.property_access(&path.base)?;
        if let Some((owner, p, _)) = self.property_contract(&path.base)
            && p.is_readonly
        {
            return Err(self.throw_error(
                "Error",
                &format!(
                    "Cannot acquire reference to readonly property {owner}::${}",
                    p.name
                ),
            ));
        }
        let normalized = self.reference_path(path);
        if normalized.dims.is_empty() {
            if let Some(id) = self.base_reference(&normalized.base) {
                return Ok(id);
            }
            if let LBase::Var(name) = &normalized.base
                && !crate::eval::is_superglobal_name(name)
            {
                return Ok(if let Some(global) = name.strip_prefix("\0g:") {
                    self.make_var_ref_in(0, global)
                } else {
                    self.make_var_ref(name)
                });
            }
        }
        let value = self.read_path(path).unwrap_or_default();
        let id = self.refs.insert(value);
        self.bind_path_ref(path, id)?;
        Ok(id)
    }

    pub(crate) fn bind_path_ref(&mut self, path: &LPath, id: RefId) -> Result<(), VmSignal> {
        let canonical = self.property_path(path);
        let path = &canonical;
        self.property_access(&path.base)?;
        if let Some((owner, p, _)) = self.property_contract(&path.base) {
            if p.is_readonly {
                return Err(self.throw_error(
                    "Error",
                    &format!(
                        "Cannot acquire reference to readonly property {owner}::${}",
                        p.name
                    ),
                ));
            }
            if path.dims.is_empty() {
                let value = self.refs.get(id).cloned().unwrap_or_default();
                let existing = self
                    .reference_constraints
                    .get(&id)
                    .cloned()
                    .unwrap_or_default();
                let mut constraints = existing.clone();
                if !constraints.contains(&path.base) {
                    constraints.push(path.base.clone());
                }
                let value = self.validate_reference_constraints(&constraints, &[], value)?;
                self.refs[id] = value;
                if !existing.contains(&path.base) {
                    self.reference_constraints
                        .entry(id)
                        .or_default()
                        .push(path.base.clone());
                }
            }
        }
        if path.dims.is_empty() {
            if matches!(path.base, LBase::Prop(..) | LBase::StaticProp(..))
                && self.base_reference(&path.base) != Some(id)
            {
                self.detach_property_constraint(&path.base);
            }
            match &path.base {
                LBase::Var(name) if name.starts_with("\0g:") => {
                    let global = &name[3..];
                    if crate::eval::is_superglobal_name(global) {
                        self.global_refs.insert(global.to_string(), id);
                    } else if let Some(frame) = self.frames.first_mut() {
                        frame.vars.insert(global.to_string(), VarSlot::Ref(id));
                    }
                }
                LBase::Var(name) if crate::eval::is_superglobal_name(name) => {
                    self.global_refs.insert(name.clone(), id);
                }
                LBase::Var(name) => self.bind_ref(name, id),
                LBase::Reference(_) => {
                    return Err(self.throw_error("Error", "Cannot rebind an internal reference"));
                }
                LBase::Prop(object, name) => {
                    self.property_refs.insert((*object, name.clone()), id);
                    self.mirror_property_reference(id);
                }
                LBase::StaticProp(class, name) => {
                    self.static_refs.insert((class.clone(), name.clone()), id);
                    self.mirror_property_reference(id);
                }
            }
            return Ok(());
        }
        let (last, dims) = path.dims.split_last().expect("nonempty");
        let parent = LPath {
            base: path.base.clone(),
            dims: dims.to_vec(),
        };
        let snapshot = self.refs.get(id).cloned().unwrap_or_default();
        let slot = match self.lvalue_mut(&parent) {
            Ok(v) => v,
            Err(e) => return Err(self.throw_error("Error", &e)),
        };
        if slot.is_null() {
            *slot = PhpValue::empty_array();
        }
        let PhpValue::Array(array) = slot else {
            return Err(self.throw_error("Error", "Reference target must be an array slot"));
        };
        let array = Arc::make_mut(array);
        let key = last
            .clone()
            .unwrap_or_else(|| ArrayKey::Int(array.next_integer_key()));
        array.insert(key.clone(), snapshot);
        array.bind_reference(key, id);
        self.has_container_refs = true;
        Ok(())
    }

    pub(crate) fn mirror_property_reference(&mut self, id: RefId) {
        let Some(value) = self.refs.get(id).cloned() else {
            return;
        };
        for ((object, name), rid) in &self.property_refs {
            if *rid == id
                && let Some(o) = self.arena.get_mut(*object)
            {
                o.properties.insert(name.clone(), value.clone());
            }
        }
        for ((class, name), rid) in &self.static_refs {
            if *rid == id
                && let Some(c) = self.classes.get_mut(class)
            {
                c.static_properties.insert(name.clone(), value.clone());
            }
        }
    }
}
