//! Request-owned call and property sites. Entries never own PHP receivers.
//! A replacement discards only dispatch metadata, never a value or a write.
use crate::{
    RequestIsolate, VarSlot,
    bytecode::VerifiedChunk,
    call::MethodRef,
    registry::{NativeFn, UserFunctionDef},
    symbols::{ClassId, PropertySlot, UnitId},
};
use phc_value::{ObjectId, PhpValue};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    unit: UnitId,
    body: usize,
    pc: usize,
}

impl Site {
    pub(crate) fn new(unit: UnitId, code: &VerifiedChunk, pc: usize) -> Self {
        Self {
            unit,
            body: code.instructions.as_ptr() as usize,
            pc,
        }
    }

    fn index(self) -> usize {
        (self.body.rotate_right(5) ^ self.pc) % CAPACITY
    }
}

const CAPACITY: usize = 128;

struct Entry<T> {
    site: Site,
    name: String,
    target: T,
}

struct Table<T>(Vec<Option<Entry<T>>>);
impl<T> Default for Table<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Table<T> {
    fn get(&self, site: Site, name: &str) -> Option<&T> {
        let entry = self.0.get(site.index())?.as_ref()?;
        (entry.site == site && entry.name == name).then_some(&entry.target)
    }
    fn set(&mut self, site: Site, name: &str, target: T) {
        if self.0.is_empty() {
            self.0.resize_with(CAPACITY, || None);
        }
        self.0[site.index()] = Some(Entry {
            site,
            name: name.to_owned(),
            target,
        });
    }
}

struct PropertyCache {
    class: ClassId,
    scope: Option<String>,
    slot: PropertySlot,
}
struct MethodCache {
    class: ClassId,
    target: MethodRef,
    field: Option<PropertySlot>,
}
#[derive(Clone)]
pub(crate) enum FunctionTarget {
    User(UserFunctionDef),
    Native(NativeFn),
}
struct FunctionCache {
    generation: usize,
    target: FunctionTarget,
}

#[derive(Default)]
pub(crate) struct InlineCaches {
    properties: Table<PropertyCache>,
    methods: Table<MethodCache>,
    functions: Table<FunctionCache>,
}

impl RequestIsolate {
    pub(crate) fn cached_property(
        &mut self,
        site: Site,
        id: ObjectId,
        name: &str,
    ) -> Option<PhpValue> {
        let object = self.arena.get(id)?;
        let layout = object.class_layout()?;
        let scope = &self.frames.last()?.class;
        let slot = match self.inline_caches.properties.get(site, name) {
            Some(entry) if entry.class == layout.identity && &entry.scope == scope => entry.slot,
            _ => {
                if name.starts_with('\0') {
                    return None;
                }
                let key = self.property_storage_key(id, name);
                let slot = *layout.lookup.get(&key)?;
                let property = layout.properties.get(slot.0 as usize)?;
                if !self.property_visible(&property.owner, property.decl.visibility) {
                    return None;
                }
                self.inline_caches.properties.set(
                    site,
                    name,
                    PropertyCache {
                        class: layout.identity,
                        scope: scope.clone(),
                        slot,
                    },
                );
                slot
            }
        };
        match object.declared_slot(slot)? {
            VarSlot::Value(value) => Some(self.reference_snapshot(value)),
            VarSlot::Ref(_) => None,
        }
    }

    pub(crate) fn guarded_method(
        &mut self,
        site: Site,
        id: ObjectId,
        name: &str,
        args: &[PhpValue],
    ) -> Option<i64> {
        if self.frames.len() >= self.limits.max_call_depth || self.limits.stack_exhausted() {
            return None;
        }
        let class = self.arena.get(id)?.class_layout()?.identity;
        if self
            .inline_caches
            .methods
            .get(site, name)
            .is_none_or(|e| e.class != class)
        {
            self.method_target(site, id, name)?;
        }
        let hit = self.inline_caches.methods.get(site, name)?;
        let MethodRef::User(method) = &hit.target else {
            return None;
        };
        method.integer_leaf.as_ref()?.execute(
            method.bytecode.as_ref()?,
            self.arena.get_mut(id)?,
            hit.field?,
            args,
        )
    }

    pub(crate) fn method_target(
        &mut self,
        site: Site,
        id: ObjectId,
        name: &str,
    ) -> Option<MethodRef> {
        let receiver = self.arena.get(id)?;
        let identity = receiver.class_layout().map(|layout| layout.identity);
        if !self.disable_specialization
            && let Some(hit) = self.inline_caches.methods.get(site, name)
            && Some(hit.class) == identity
        {
            return Some(hit.target.clone());
        }
        let (method, _) = self.find_method(
            &receiver.class_name.to_ascii_lowercase(),
            &name.to_ascii_lowercase(),
        )?;
        if !self.disable_specialization
            && let Some(class) = identity
        {
            let field = match &method {
                MethodRef::User(m)
                    if m.owner == receiver.class_name
                        && receiver.class_layout()?.template.traits.is_empty() =>
                {
                    m.integer_leaf
                        .as_ref()
                        .and_then(|leaf| receiver.class_layout()?.lookup.get(&leaf.key).copied())
                }
                _ => None,
            };
            self.inline_caches.methods.set(
                site,
                name,
                MethodCache {
                    field,
                    class,
                    target: method.clone(),
                },
            );
        }
        Some(method)
    }

    pub(crate) fn function_target(&mut self, site: Site, name: &str) -> Option<FunctionTarget> {
        let generation = self.functions.len();
        if !self.disable_specialization
            && let Some(hit) = self.inline_caches.functions.get(site, name)
            && hit.generation == generation
        {
            return Some(hit.target.clone());
        }
        let (primary, fallback) = self.current_ctx().resolve_function(name);
        for candidate in std::iter::once(primary).chain(fallback) {
            let lower = candidate.to_ascii_lowercase();
            let target = if let Some(def) = self.functions.get(&lower) {
                FunctionTarget::User(def.clone())
            } else if let Some(handler) = self.extensions.functions.get(&lower) {
                FunctionTarget::Native(*handler)
            } else {
                continue;
            };
            if !self.disable_specialization {
                self.inline_caches.functions.set(
                    site,
                    name,
                    FunctionCache {
                        generation,
                        target: target.clone(),
                    },
                );
            }
            return Some(target);
        }
        None
    }
}

// Cloning an isolate starts a fresh cache generation.
impl Clone for InlineCaches {
    fn clone(&self) -> Self {
        Self::default()
    }
}

pub(crate) fn integer_binary(op: crate::bytecode::Op, left: i64, right: i64) -> Option<i64> {
    use crate::bytecode::Op;
    match op {
        Op::Add => left.checked_add(right),
        Op::Sub => left.checked_sub(right),
        Op::Mul => left.checked_mul(right),
        Op::Mod if right != 0 => Some(left.wrapping_rem(right)),
        Op::BitAnd => Some(left & right),
        Op::BitOr => Some(left | right),
        Op::BitXor => Some(left ^ right),
        Op::Shl => left.checked_shl(u32::try_from(right).ok()?),
        Op::Shr => left.checked_shr(u32::try_from(right).ok()?),
        _ => None,
    }
}

pub(crate) fn offset(value: &PhpValue, key: &PhpValue) -> Option<PhpValue> {
    let PhpValue::Int(i) = key else { return None };
    match value {
        PhpValue::Array(arr) => {
            let key = phc_value::ArrayKey::Int(*i);
            if arr.reference(&key).is_some() {
                return None;
            }
            arr.get(&key).cloned()
        }
        PhpValue::String(s) => {
            let byte = *s.as_bytes().get(usize::try_from(*i).ok()?)?;
            Some(PhpValue::from_string([byte]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry};
    use std::sync::Arc;

    #[test]
    fn disabled_dispatch_keeps_all_site_tables_empty() {
        let source = r#"<?php
            class First { public $x=3; function answer(){return 2;} }
            class Second { public $pad=20; public $x=9; function answer(){return 4;} }
            function probe($o){return $o->x+$o->answer();}
            $a=new First;$b=new Second;
            foreach([$a,$a,$b,$b,$a] as $item)echo probe($item),"/";
        "#;
        for disabled in [false, true] {
            let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
            iso.disable_specialization = disabled;
            let outcome = iso.execute_source(source, None);
            assert_eq!(outcome.exit_code, 0, "{outcome:?}");
            assert_eq!(iso.take_output(), b"5/5/13/13/5/");
            let caches = &iso.inline_caches;
            for size in [
                caches.properties.0.len(),
                caches.methods.0.len(),
                caches.functions.0.len(),
            ] {
                assert_eq!(size, if disabled { 0 } else { CAPACITY });
            }
        }
    }

    #[test]
    fn guarded_write_waits_for_every_operation() {
        let source = r#"<?php
            class Counter {
                private int $n=1;
                function step(int $shift):int {
                    $this->n=$this->n+1;
                    $this->n=$this->n<<$shift;
                    return $this->n;
                }
                function run(int $s):int{return $this->step($s);}
                function value():int{return $this->n;}
            }
            $c=new Counter;
            echo $c->run(1);
            try{$c->run(-1);}catch(ArithmeticError){echo $c->value();}
        "#;
        for disabled in [false, true] {
            let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
            iso.disable_specialization = disabled;
            let outcome = iso.execute_source(source, None);
            assert_eq!(outcome.exit_code, 0, "{outcome:?}");
            assert_eq!(iso.take_output(), b"45");
            if !disabled {
                assert!(
                    iso.inline_caches
                        .methods
                        .0
                        .iter()
                        .flatten()
                        .any(|hit| hit.target.field.is_some())
                );
            }
        }
    }
}
