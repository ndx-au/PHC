//! Object-keyed weak containers. IDs are non-owning generational arena handles.
//! As elsewhere in PHC, object reclamation occurs at request teardown rather than
//! Zend-style mid-request collection; keys remain live while their arena entry does.
use crate::{ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use slotmap::Key;

const KEYS: &str = "\0weak_keys";
const VALUES: &str = "\0weak_values";
const TARGET: &str = "\0weak_target";
const OWNER: &str = "\0weak_owner";
const POS: &str = "\0weak_pos";

pub fn register(reg: &mut ExtensionRegistry) {
    let mut map = ClassDef::new("WeakMap")
        .with_interface("ArrayAccess")
        .with_interface("Countable")
        .with_interface("IteratorAggregate");
    map.is_final = true;
    map.add_native_method("offsetSet", |iso, this, ctx| {
        let id = this.unwrap();
        let object = ctx.arg_or_null(0);
        let key = key(iso, &object)?;
        let mut keys = array(iso, id, KEYS);
        keys.insert(key.clone(), object);
        iso.set_prop(id, KEYS, PhpValue::from_array(keys));
        let path = crate::eval::LPath {
            base: crate::eval::LBase::Prop(id, VALUES.into()),
            dims: vec![Some(key)],
        };
        iso.write_path(&path, ctx.arg_or_null(1))?;
        Ok(PhpValue::Null)
    });
    map.add_native_method("offsetGet", |iso, this, ctx| {
        let key = key(iso, &ctx.arg_or_null(0))?;
        let value = array(iso, this.unwrap(), VALUES)
            .get(&key)
            .cloned()
            .ok_or_else(|| iso.throw_error("Error", "Object is not contained in WeakMap"))?;
        if ctx.wants_reference {
            let path = crate::eval::LPath {
                base: crate::eval::LBase::Prop(this.unwrap(), VALUES.into()),
                dims: vec![Some(key)],
            };
            ctx.return_reference = Some(iso.make_path_ref(&path)?);
        }
        Ok(value)
    });
    map.add_native_method("offsetExists", |iso, this, ctx| {
        let key = key(iso, &ctx.arg_or_null(0))?;
        Ok(PhpValue::Bool(
            array(iso, this.unwrap(), VALUES)
                .get(&key)
                .is_some_and(|v| !v.is_null()),
        ))
    });
    map.add_native_method("offsetUnset", |iso, this, ctx| {
        let id = this.unwrap();
        let key = key(iso, &ctx.arg_or_null(0))?;
        for name in [KEYS, VALUES] {
            let mut a = array(iso, id, name);
            a.remove(&key);
            iso.set_prop(id, name, PhpValue::from_array(a));
        }
        Ok(PhpValue::Null)
    });
    map.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(array(iso, this.unwrap(), KEYS).len() as i64))
    });
    map.add_native_method("getIterator", |iso, this, _| {
        let id = iso.create_object("internaliterator")?;
        iso.set_prop(id, OWNER, PhpValue::Object(this.unwrap()));
        iso.set_prop(id, POS, PhpValue::Int(0));
        Ok(PhpValue::Object(id))
    });
    map.add_native_method("__serialize", |iso, _, _| {
        Err(iso.throw_error("Exception", "Serialization of 'WeakMap' is not allowed"))
    });
    reg.register_class(map);
    let mut iter = ClassDef::new("InternalIterator").with_interface("Iterator");
    iter.is_final = true;
    iter.add_native_method("__construct", |iso, _, _| {
        Err(iso.throw_error("Error", "Cannot directly construct InternalIterator"))
    });
    iter.add_native_method("rewind", |iso, this, _| {
        iso.set_prop(this.unwrap(), POS, PhpValue::Int(0));
        Ok(PhpValue::Null)
    });
    iter.add_native_method("next", |iso, this, _| {
        let id = this.unwrap();
        let p = iso.get_prop(id, POS).to_int();
        iso.set_prop(id, POS, PhpValue::Int(p + 1));
        Ok(PhpValue::Null)
    });
    iter.add_native_method("valid", |iso, this, _| {
        Ok(PhpValue::Bool(entry(iso, this.unwrap()).is_some()))
    });
    iter.add_native_method("key", |iso, this, _| {
        Ok(entry(iso, this.unwrap())
            .map(|(k, _)| k)
            .unwrap_or_default())
    });
    iter.add_native_method("current", |iso, this, _| {
        Ok(entry(iso, this.unwrap())
            .map(|(_, v)| v)
            .unwrap_or_default())
    });
    reg.register_class(iter);
    let mut reference = ClassDef::new("WeakReference");
    reference.is_final = true;
    reference.add_native_method("__construct", |iso,_,_| Err(iso.throw_error("Error","Direct instantiation of WeakReference is not allowed, use WeakReference::create instead")));
    reference.add_static_native_method("create", |iso, _, ctx| {
        let target = ctx.arg_or_null(0);
        key(iso, &target)?;
        let existing = iso
            .arena
            .iter()
            .find(|(_, o)| {
                o.class_name.eq_ignore_ascii_case("WeakReference")
                    && o.properties
                        .get(TARGET)
                        .is_some_and(|v| v.strict_eq(&target))
            })
            .map(|(id, _)| id);
        if let Some(id) = existing {
            return Ok(PhpValue::Object(id));
        }
        let id = iso.create_object("weakreference")?;
        iso.set_prop(id, TARGET, target);
        Ok(PhpValue::Object(id))
    });
    reference.add_native_method("get", |iso, this, _| {
        let value = iso.get_prop(this.unwrap(), TARGET);
        let alive = match value {
            PhpValue::Object(id) => iso.arena.contains_key(id),
            PhpValue::Closure(id) => iso.closures.contains_key(id),
            _ => false,
        };
        Ok(if alive { value } else { PhpValue::Null })
    });
    reference.add_native_method("__clone", |iso, _, _| {
        Err(iso.throw_error(
            "Error",
            "Trying to clone an uncloneable object of class WeakReference",
        ))
    });
    reference.add_native_method("__serialize", |iso, _, _| {
        Err(iso.throw_error(
            "Exception",
            "Serialization of 'WeakReference' is not allowed",
        ))
    });
    reg.register_class(reference);
}
fn key(iso: &mut RequestIsolate, value: &PhpValue) -> Result<ArrayKey, VmSignal> {
    Ok(ArrayKey::from_str_canonical(&match value {
        PhpValue::Object(id) => format!("o:{}", id.data().as_ffi()),
        PhpValue::Closure(id) => format!("c:{}", id.data().as_ffi()),
        _ => return Err(iso.throw_error("TypeError", "Weak container keys must be objects")),
    }))
}
fn array(iso: &RequestIsolate, id: ObjectId, name: &str) -> PhpArray {
    match iso.get_prop(id, name) {
        PhpValue::Array(a) => (*a).clone(),
        _ => PhpArray::new(),
    }
}
fn entry(iso: &RequestIsolate, id: ObjectId) -> Option<(PhpValue, PhpValue)> {
    let PhpValue::Object(owner) = iso.get_prop(id, OWNER) else {
        return None;
    };
    let pos = iso.get_prop(id, POS).to_int();
    if pos < 0 {
        return None;
    }
    let keys = array(iso, owner, KEYS);
    let (key, object) = keys.iter().nth(pos as usize)?;
    Some((
        object.clone(),
        array(iso, owner, VALUES)
            .get(&key)
            .cloned()
            .unwrap_or_default(),
    ))
}
