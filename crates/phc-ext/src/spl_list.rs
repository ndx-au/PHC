//! Linked lists, stacks and queues with object-owned, copy-on-write storage.
use crate::{NativeResult, arg_int, arr_val};
use phc_value::{ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};

const ITEMS: &str = "\0spl_list_items";
const MODE: &str = "\0spl_list_mode";
const POS: &str = "\0spl_list_pos";

pub fn register(reg: &mut ExtensionRegistry) {
    let mut list = ClassDef::new("SplDoublyLinkedList")
        .with_interface("Iterator")
        .with_interface("Countable")
        .with_interface("ArrayAccess")
        .with_interface("Serializable");
    for (n, v) in [
        ("IT_MODE_KEEP", 0),
        ("IT_MODE_DELETE", 1),
        ("IT_MODE_FIFO", 0),
        ("IT_MODE_LIFO", 2),
    ] {
        list.add_constant(n, PhpValue::Int(v));
    }
    list.add_native_method("push", push);
    list.add_native_method("unshift", |iso, this, ctx| {
        let id = this.unwrap();
        let mut v = items(iso, id);
        v.insert(0, ctx.arg_or_null(0));
        store(iso, id, v);
        Ok(PhpValue::Null)
    });
    list.add_native_method("pop", pop);
    list.add_native_method("shift", shift);
    list.add_native_method("top", |iso, this, _| peek(iso, this.unwrap(), true));
    list.add_native_method("bottom", |iso, this, _| peek(iso, this.unwrap(), false));
    list.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(items(iso, this.unwrap()).len() as i64))
    });
    list.add_native_method("isEmpty", |iso, this, _| {
        Ok(PhpValue::Bool(items(iso, this.unwrap()).is_empty()))
    });
    list.add_native_method("getIteratorMode", |iso, this, _| {
        Ok(PhpValue::Int(mode(iso, this.unwrap())))
    });
    list.add_native_method("setIteratorMode", |iso, this, ctx| {
        let id = this.unwrap();
        let requested = arg_int(ctx, 0, 0) & 3;
        let default = default_mode(iso, id);
        if default & 4 != 0 && requested & 2 != default & 2 {
            return Err(iso.throw_error(
                "RuntimeException",
                "Iterators' LIFO/FIFO modes for SplStack/SplQueue objects are frozen",
            ));
        }
        let value = requested | (default & 4);
        iso.set_prop(id, MODE, PhpValue::Int(value));
        Ok(PhpValue::Int(value))
    });
    list.add_native_method("rewind", |iso, this, _| {
        let id = this.unwrap();
        let p = if mode(iso, id) & 2 != 0 {
            items(iso, id).len() as i64 - 1
        } else {
            0
        };
        iso.set_prop(id, POS, PhpValue::Int(p));
        Ok(PhpValue::Null)
    });
    list.add_native_method("valid", |iso, this, _| {
        let id = this.unwrap();
        let p = position(iso, id);
        Ok(PhpValue::Bool(
            p >= 0 && (p as usize) < items(iso, id).len(),
        ))
    });
    list.add_native_method("key", |iso, this, _| {
        Ok(PhpValue::Int(position(iso, this.unwrap())))
    });
    list.add_native_method("current", |iso, this, _| {
        let id = this.unwrap();
        Ok(items(iso, id)
            .get(position(iso, id) as usize)
            .cloned()
            .unwrap_or_default())
    });
    list.add_native_method("next", |iso, this, _| advance(iso, this.unwrap(), false));
    list.add_native_method("prev", |iso, this, _| advance(iso, this.unwrap(), true));
    list.add_native_method("offsetExists", |iso, this, ctx| {
        let id = this.unwrap();
        let n = arg_int(ctx, 0, -1);
        Ok(PhpValue::Bool(
            n >= 0 && (n as usize) < items(iso, id).len(),
        ))
    });
    list.add_native_method("offsetGet", |iso, this, ctx| {
        let id = this.unwrap();
        let v = items(iso, id);
        let n = offset(iso, id, ctx, v.len())?;
        Ok(v[n].clone())
    });
    list.add_native_method("offsetSet", |iso, this, ctx| {
        let id = this.unwrap();
        let mut v = items(iso, id);
        if ctx.arg_or_null(0).is_null() {
            v.push(ctx.arg_or_null(1));
        } else {
            let n = offset(iso, id, ctx, v.len())?;
            v[n] = ctx.arg_or_null(1);
        }
        store(iso, id, v);
        Ok(PhpValue::Null)
    });
    list.add_native_method("offsetUnset", |iso, this, ctx| {
        let id = this.unwrap();
        let mut v = items(iso, id);
        let n = offset(iso, id, ctx, v.len())?;
        v.remove(n);
        store(iso, id, v);
        Ok(PhpValue::Null)
    });
    list.add_native_method("add", |iso, this, ctx| {
        let id = this.unwrap();
        let mut v = items(iso, id);
        let n = arg_int(ctx, 0, -1);
        if n < 0 || n as usize > v.len() {
            return Err(iso.throw_error("OutOfRangeException", "Index invalid or out of range"));
        }
        let n = n as usize;
        let physical = if mode(iso, id) & 2 != 0 && n < v.len() {
            v.len() - 1 - n
        } else {
            n
        };
        v.insert(physical, ctx.arg_or_null(1));
        store(iso, id, v);
        Ok(PhpValue::Null)
    });
    list.add_native_method("__serialize", |iso, this, _| {
        let id = this.unwrap();
        let mut props = PhpArray::new();
        if let Some(o) = iso.arena.get(id) {
            for (k, v) in &o.properties {
                if ![ITEMS, MODE, POS].contains(&k.as_str()) {
                    props.insert(k.clone(), v.clone());
                }
            }
        }
        Ok(arr_val(PhpArray::from_vec(vec![
            PhpValue::Int(mode(iso, id)),
            arr_val(PhpArray::from_vec(items(iso, id))),
            arr_val(props),
        ])))
    });
    list.add_native_method("__unserialize", |iso, this, ctx| {
        let id = this.unwrap();
        let PhpValue::Array(a) = ctx.arg_or_null(0) else {
            return invalid(iso);
        };
        let (Some(PhpValue::Int(m)), Some(PhpValue::Array(v)), Some(PhpValue::Array(props))) =
            (a.get_int(0), a.get_int(1), a.get_int(2))
        else {
            return invalid(iso);
        };
        iso.set_prop(id, MODE, PhpValue::Int(*m));
        store(iso, id, v.values().cloned().collect());
        for (k, v) in props.iter() {
            iso.set_prop(id, &k.to_string(), v.clone());
        }
        Ok(PhpValue::Null)
    });
    list.add_native_method("serialize", |iso, this, _| {
        let id = this.unwrap();
        let mut out = Vec::new();
        let mut state = crate::serialize::SerState::default();
        crate::serialize::serialize_into(iso, &PhpValue::Int(mode(iso, id)), &mut out, &mut state)?;
        for value in items(iso, id) {
            out.push(b':');
            crate::serialize::serialize_into(iso, &value, &mut out, &mut state)?;
        }
        Ok(crate::bytes_val(&out))
    });
    list.add_native_method("unserialize", |iso, this, ctx| {
        let data = crate::arg_bytes(iso, ctx, 0)?;
        let mut p = crate::serialize::Parser::new(&data, crate::serialize::Allowed::All);
        let Some(PhpValue::Int(m)) = p.value(iso, 0)? else {
            return invalid(iso);
        };
        let mut values = Vec::new();
        while p.pos < data.len() {
            if data[p.pos] != b':' {
                return invalid(iso);
            }
            p.pos += 1;
            let Some(value) = p.value(iso, 0)? else {
                return invalid(iso);
            };
            values.push(value);
        }
        p.finish(iso)?;
        let id = this.unwrap();
        iso.set_prop(id, MODE, PhpValue::Int(m));
        store(iso, id, values);
        Ok(PhpValue::Null)
    });
    reg.register_class(list);
    reg.register_class(ClassDef::new("SplStack").with_parent("SplDoublyLinkedList"));
    let mut queue = ClassDef::new("SplQueue").with_parent("SplDoublyLinkedList");
    queue.add_native_method("enqueue", push);
    queue.add_native_method("dequeue", shift);
    reg.register_class(queue);
}
fn invalid(iso: &mut RequestIsolate) -> NativeResult {
    Err(iso.throw_error("UnexpectedValueException", "Invalid serialization data"))
}
fn items(iso: &RequestIsolate, id: ObjectId) -> Vec<PhpValue> {
    match iso.get_prop(id, ITEMS) {
        PhpValue::Array(a) => a.values().cloned().collect(),
        _ => Vec::new(),
    }
}
fn store(iso: &mut RequestIsolate, id: ObjectId, v: Vec<PhpValue>) {
    iso.set_prop(id, ITEMS, arr_val(PhpArray::from_vec(v)));
}
fn default_mode(iso: &RequestIsolate, id: ObjectId) -> i64 {
    let c = iso.object_class_lower(id);
    if iso.instance_of(&c, "splstack") {
        6
    } else if iso.instance_of(&c, "splqueue") {
        4
    } else {
        0
    }
}
fn mode(iso: &RequestIsolate, id: ObjectId) -> i64 {
    match iso.get_prop(id, MODE) {
        PhpValue::Int(m) => m,
        _ => default_mode(iso, id),
    }
}
fn position(iso: &RequestIsolate, id: ObjectId) -> i64 {
    iso.get_prop(id, POS).to_int()
}
fn push(iso: &mut RequestIsolate, this: Option<ObjectId>, ctx: &mut CallContext) -> NativeResult {
    let id = this.unwrap();
    let mut v = items(iso, id);
    v.push(ctx.arg_or_null(0));
    store(iso, id, v);
    Ok(PhpValue::Null)
}
fn pop(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    let id = this.unwrap();
    let mut v = items(iso, id);
    let value = v.pop().ok_or_else(|| {
        iso.throw_error("RuntimeException", "Can't pop from an empty datastructure")
    })?;
    store(iso, id, v);
    Ok(value)
}
fn shift(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    let id = this.unwrap();
    let mut v = items(iso, id);
    if v.is_empty() {
        return Err(iso.throw_error(
            "RuntimeException",
            "Can't shift from an empty datastructure",
        ));
    }
    let value = v.remove(0);
    store(iso, id, v);
    Ok(value)
}
fn peek(iso: &mut RequestIsolate, id: ObjectId, top: bool) -> NativeResult {
    let v = items(iso, id);
    (if top { v.last() } else { v.first() })
        .cloned()
        .ok_or_else(|| iso.throw_error("RuntimeException", "Can't peek at an empty datastructure"))
}
fn offset(
    iso: &mut RequestIsolate,
    id: ObjectId,
    ctx: &CallContext,
    len: usize,
) -> Result<usize, VmSignal> {
    let n = arg_int(ctx, 0, -1);
    if n < 0 || n as usize >= len {
        return Err(iso.throw_error("OutOfRangeException", "Index invalid or out of range"));
    }
    Ok(if mode(iso, id) & 2 != 0 {
        len - 1 - n as usize
    } else {
        n as usize
    })
}
fn advance(iso: &mut RequestIsolate, id: ObjectId, reverse: bool) -> NativeResult {
    let mut v = items(iso, id);
    let mut p = position(iso, id);
    let m = mode(iso, id);
    let step = if (m & 2 != 0) ^ reverse { -1 } else { 1 };
    if m & 1 != 0 && p >= 0 && (p as usize) < v.len() {
        v.remove(p as usize);
        store(iso, id, v);
        if step < 0 {
            p -= 1;
        }
    } else {
        p += step;
    }
    iso.set_prop(id, POS, PhpValue::Int(p));
    Ok(PhpValue::Null)
}
