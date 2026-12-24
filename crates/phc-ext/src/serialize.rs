//! PHP `serialize` / `unserialize` wire format, also used for session files so existing
//! PHP session data remains readable.

use crate::{NativeResult, arg_bytes, bytes_val};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue, RefId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};
use std::sync::Arc;

const MAX_DEPTH: usize = 4096;

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("serialize", serialize);
    reg.register_function("unserialize", unserialize);
    reg.register_class(ClassDef::new("__PHP_Incomplete_Class"));
}

fn float_repr(f: f64) -> String {
    if f.is_nan() {
        "NAN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "INF".into() } else { "-INF".into() }
    } else {
        phc_value::php_float_repr(f)
    }
}

fn write_str(out: &mut Vec<u8>, s: &phc_value::PhpString) {
    let b = s.as_bytes();
    out.extend_from_slice(format!("s:{}:\"", b.len()).as_bytes());
    out.extend_from_slice(b);
    out.extend_from_slice(b"\";");
}

fn write_key(out: &mut Vec<u8>, k: &ArrayKey) {
    match k {
        ArrayKey::Int(i) => out.extend_from_slice(format!("i:{i};").as_bytes()),
        ArrayKey::Str(s) => write_str(out, s),
    }
}

/// Slot numbering shared by one `serialize()` call (or one whole session payload): every
/// value takes a slot, and an object seen before is written as `r:<slot>;` so identity and
/// cycles survive the round trip.
///
/// Arrays follow PHP's rules, not CoW Arc identity:
/// - plain shared arrays are copied (`$x=[$a,$a]` → two `a:…` payloads)
/// - real `&` refs reuse a prior slot as `R:n`
/// - an array Arc re-entered while still open (cycles via `&`) also becomes `R:n`
#[derive(Default)]
pub struct SerState {
    depth: usize,
    max_bytes: Option<usize>,
    slots: usize,
    objects: std::collections::HashMap<ObjectId, usize>,
    /// PHP `&` bindings → first serialize slot.
    array_refs: std::collections::HashMap<RefId, usize>,
    /// Array Arcs currently open on the stack (cycle detection).
    arrays_in_progress: std::collections::HashMap<usize, usize>,
}

pub fn serialize_into(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    out: &mut Vec<u8>,
    st: &mut SerState,
) -> Result<(), VmSignal> {
    if iso.limits.stack_exhausted() || st.depth > MAX_DEPTH * 16 {
        return Err(iso.fatal("serialize(): nesting level too deep"));
    }
    iso.reserve_native(0)?;
    // One output budget per serialization, rather than a heap walk per scalar.
    let mut cap = *st
        .max_bytes
        .get_or_insert_with(|| iso.remaining_memory().saturating_div(4));
    let extra = match v {
        PhpValue::String(s) => s.len().saturating_add(32),
        _ => 128,
    };
    if out.len().saturating_add(extra) > cap {
        return Err(iso.fatal("serialize(): output budget exceeded"));
    }
    st.slots += 1;
    let slot = st.slots;
    match v {
        PhpValue::Null => out.extend_from_slice(b"N;"),
        PhpValue::Bool(b) => out.extend_from_slice(if *b { b"b:1;" } else { b"b:0;" }),
        PhpValue::Int(i) => out.extend_from_slice(format!("i:{i};").as_bytes()),
        PhpValue::Float(f) => out.extend_from_slice(format!("d:{};", float_repr(*f)).as_bytes()),
        PhpValue::String(s) => write_str(out, s),
        PhpValue::Array(a) => {
            let ptr = Arc::as_ptr(a) as usize;
            if let Some(&first) = st.arrays_in_progress.get(&ptr) {
                // Incomplete cycle via `&` — `R:n` does not allocate a new slot.
                st.slots = st.slots.saturating_sub(1);
                out.extend_from_slice(format!("R:{first};").as_bytes());
                return Ok(());
            }
            st.arrays_in_progress.insert(ptr, slot);
            out.extend_from_slice(format!("a:{}:{{", a.len()).as_bytes());
            st.depth += 1;
            for (k, item) in a.iter() {
                let key_bytes = match &k {
                    ArrayKey::Str(s) => s.len().saturating_add(32),
                    _ => 32,
                };
                if out.len().saturating_add(key_bytes) > cap {
                    st.arrays_in_progress.remove(&ptr);
                    return Err(iso.fatal("serialize(): output budget exceeded"));
                }
                write_key(out, &k);
                if let Some(rid) = a.reference(&k) {
                    if let Some(&first) = st.array_refs.get(&rid) {
                        out.extend_from_slice(format!("R:{first};").as_bytes());
                        continue;
                    }
                    // Next serialize_into call claims st.slots+1 for this value.
                    st.array_refs.insert(rid, st.slots + 1);
                }
                serialize_into(iso, item, out, st)?;
            }
            st.depth -= 1;
            st.arrays_in_progress.remove(&ptr);
            out.push(b'}');
        }
        PhpValue::Object(id) => {
            let id = *id;
            if let Some(first) = st.objects.get(&id) {
                out.extend_from_slice(format!("r:{first};").as_bytes());
                return Ok(());
            }
            st.objects.insert(id, slot);
            let class_lower = iso.object_class_lower(id);
            let class = iso.class_display_name(&class_lower);
            if class_lower == "closure" {
                return Err(
                    iso.throw_error("Exception", "Serialization of 'Closure' is not allowed")
                );
            }
            let props: Vec<(ArrayKey, PhpValue)> =
                if iso.find_method(&class_lower, "__serialize").is_some() {
                    match iso.call_method(id, "__serialize", Vec::new())? {
                        PhpValue::Array(a) => a.iter().map(|(k, v)| (k, v.clone())).collect(),
                        _ => {
                            return Err(iso.throw_error(
                                "TypeError",
                                &format!("{class}::__serialize() must return an array"),
                            ));
                        }
                    }
                } else if iso.find_method(&class_lower, "__sleep").is_some() {
                    let names = iso.call_method(id, "__sleep", Vec::new())?;
                    let mut list = Vec::new();
                    if let PhpValue::Array(n) = names {
                        for name in n.values() {
                            let key = name.to_php_string();
                            let val = iso.get_prop(id, &key);
                            list.push((ArrayKey::Str(key.as_str().into()), val));
                        }
                    }
                    list
                } else {
                    iso.wire_object_properties(id)
                        .into_iter()
                        .map(|(key, value)| (ArrayKey::from(key), value))
                        .collect()
                };
            // Hooks can grow the PHP heap; refresh the available output budget
            // at those boundaries while ordinary scalar traversal stays linear.
            if iso.find_method(&class_lower, "__serialize").is_some()
                || iso.find_method(&class_lower, "__sleep").is_some()
            {
                cap = cap.min(iso.remaining_memory().saturating_div(4));
                st.max_bytes = Some(cap);
            }
            let cb = class.as_bytes().to_vec();
            out.extend_from_slice(format!("O:{}:\"", cb.len()).as_bytes());
            out.extend_from_slice(&cb);
            out.extend_from_slice(format!("\":{}:{{", props.len()).as_bytes());
            st.depth += 1;
            for (k, item) in &props {
                let key_bytes = match k {
                    ArrayKey::Str(s) => s.len().saturating_add(32),
                    _ => 32,
                };
                if out.len().saturating_add(key_bytes) > cap {
                    return Err(iso.fatal("serialize(): output budget exceeded"));
                }
                write_key(out, k);
                serialize_into(iso, item, out, st)?;
            }
            st.depth -= 1;
            out.push(b'}');
        }
        PhpValue::Closure(_) => {
            return Err(iso.throw_error("Exception", "Serialization of 'Closure' is not allowed"));
        }
        PhpValue::Resource(_) => out.extend_from_slice(b"i:0;"),
    }
    Ok(())
}

pub fn serialize_value(iso: &mut RequestIsolate, v: &PhpValue) -> Result<Vec<u8>, VmSignal> {
    let mut out = Vec::new();
    serialize_into(iso, v, &mut out, &mut SerState::default())?;
    Ok(out)
}

fn serialize(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = ctx.arg_or_null(0);
    Ok(bytes_val(&serialize_value(iso, &v)?))
}

pub enum Allowed {
    All,
    None,
    List(Vec<String>),
}

pub struct Parser<'a> {
    pub s: &'a [u8],
    pub pos: usize,
    allowed: Allowed,
    values: Vec<PhpValue>,
    wakeups: Vec<(ObjectId, Option<PhpArray>)>,
}

impl<'a> Parser<'a> {
    pub fn new(s: &'a [u8], allowed: Allowed) -> Self {
        Self {
            s,
            pos: 0,
            allowed,
            values: Vec::new(),
            wakeups: Vec::new(),
        }
    }

    fn expect(&mut self, b: u8) -> Option<()> {
        (self.s.get(self.pos) == Some(&b)).then(|| self.pos += 1)
    }

    fn read_until(&mut self, end: u8) -> Option<&'a [u8]> {
        let start = self.pos;
        let rel = self.s[start..].iter().position(|&c| c == end)?;
        self.pos = start + rel + 1;
        Some(&self.s[start..start + rel])
    }

    fn read_int(&mut self, end: u8) -> Option<i64> {
        std::str::from_utf8(self.read_until(end)?)
            .ok()?
            .parse()
            .ok()
    }

    fn read_string_body(&mut self) -> Option<&'a [u8]> {
        let len = self.read_int(b':')? as usize;
        self.expect(b'"')?;
        let body = self.s.get(self.pos..self.pos.checked_add(len)?)?;
        self.pos += len;
        self.expect(b'"')?;
        Some(body)
    }

    fn class_allowed(&self, name: &str) -> bool {
        match &self.allowed {
            Allowed::All => true,
            Allowed::None => false,
            Allowed::List(l) => l.iter().any(|c| c.eq_ignore_ascii_case(name)),
        }
    }

    pub fn value(
        &mut self,
        iso: &mut RequestIsolate,
        depth: usize,
    ) -> Result<Option<PhpValue>, VmSignal> {
        if depth > MAX_DEPTH || iso.limits.stack_exhausted() {
            return Ok(None);
        }
        let Some(&tag) = self.s.get(self.pos) else {
            return Ok(None);
        };
        self.pos += 1;
        if tag != b'N' && self.expect(b':').is_none() {
            return Ok(None);
        }
        let v = match tag {
            b'N' => {
                if self.expect(b';').is_none() {
                    return Ok(None);
                }
                PhpValue::Null
            }
            b'b' => match self.read_int(b';') {
                Some(n) => PhpValue::Bool(n != 0),
                None => return Ok(None),
            },
            b'i' => match self.read_int(b';') {
                Some(n) => PhpValue::Int(n),
                None => return Ok(None),
            },
            b'd' => {
                let Some(raw) = self.read_until(b';') else {
                    return Ok(None);
                };
                let t = String::from_utf8_lossy(raw);
                PhpValue::Float(match t.as_ref() {
                    "INF" => f64::INFINITY,
                    "-INF" => f64::NEG_INFINITY,
                    "NAN" => f64::NAN,
                    other => match other.parse() {
                        Ok(f) => f,
                        Err(_) => return Ok(None),
                    },
                })
            }
            b's' => {
                let Some(body) = self.read_string_body() else {
                    return Ok(None);
                };
                if self.expect(b';').is_none() {
                    return Ok(None);
                }
                bytes_val(body)
            }
            b'r' | b'R' => {
                let Some(n) = self.read_int(b';') else {
                    return Ok(None);
                };
                let v = self
                    .values
                    .get((n as usize).saturating_sub(1))
                    .cloned()
                    .unwrap_or(PhpValue::Null);
                if tag == b'r' {
                    self.values.push(v.clone());
                }
                return Ok(Some(v));
            }
            b'a' => {
                let Some(n) = self.read_int(b':') else {
                    return Ok(None);
                };
                if self.expect(b'{').is_none() || n < 0 {
                    return Ok(None);
                }
                let slot = self.values.len();
                self.values.push(PhpValue::Null);
                let mut arr = PhpArray::with_capacity((n as usize).min(1024));
                for _ in 0..n {
                    let Some(k) = self.key(iso)? else {
                        return Ok(None);
                    };
                    let Some(v) = self.value(iso, depth + 1)? else {
                        return Ok(None);
                    };
                    arr.insert(k, v);
                }
                if self.expect(b'}').is_none() {
                    return Ok(None);
                }
                let v = PhpValue::from_array(arr);
                self.values[slot] = v.clone();
                return Ok(Some(v));
            }
            b'O' => {
                let Some(name_b) = self.read_string_body() else {
                    return Ok(None);
                };
                let Ok(class_name) = String::from_utf8(name_b.to_vec()) else {
                    return Ok(None);
                };
                if self.expect(b':').is_none() {
                    return Ok(None);
                }
                let Some(n) = self.read_int(b':') else {
                    return Ok(None);
                };
                if self.expect(b'{').is_none() || n < 0 {
                    return Ok(None);
                }
                let resolved = if self.class_allowed(&class_name) {
                    iso.ensure_class(&class_name)?
                } else {
                    None
                };
                let id = match &resolved {
                    Some(lower) => iso.create_object(lower)?,
                    None => {
                        let id = iso.create_object("__php_incomplete_class")?;
                        iso.set_prop(
                            id,
                            "__PHP_Incomplete_Class_Name",
                            crate::str_val(&class_name),
                        );
                        id
                    }
                };
                self.values.push(PhpValue::Object(id));
                let mut data = PhpArray::new();
                for _ in 0..n {
                    let Some(k) = self.key(iso)? else {
                        return Ok(None);
                    };
                    let Some(v) = self.value(iso, depth + 1)? else {
                        return Ok(None);
                    };
                    data.insert(k, v);
                }
                if self.expect(b'}').is_none() {
                    return Ok(None);
                }
                let has_unser = resolved
                    .as_ref()
                    .is_some_and(|l| iso.find_method(l, "__unserialize").is_some());
                if has_unser {
                    self.wakeups.push((id, Some(data)));
                } else {
                    for (k, v) in data.iter() {
                        let name = k.to_string();
                        iso.hydrate_prop(id, &name, v.clone())?;
                    }
                    if resolved
                        .as_ref()
                        .is_some_and(|l| iso.find_method(l, "__wakeup").is_some())
                    {
                        self.wakeups.push((id, None));
                    }
                }
                return Ok(Some(PhpValue::Object(id)));
            }
            _ => return Ok(None),
        };
        self.values.push(v.clone());
        Ok(Some(v))
    }

    fn key(&mut self, iso: &mut RequestIsolate) -> Result<Option<ArrayKey>, VmSignal> {
        let save = self.values.len();
        let k = self.value(iso, 0)?;
        self.values.truncate(save);
        Ok(match k {
            Some(PhpValue::Int(i)) => Some(ArrayKey::Int(i)),
            Some(PhpValue::String(s)) => Some(ArrayKey::from_value(&PhpValue::String(s))),
            _ => None,
        })
    }

    /// Runs deferred `__unserialize` / `__wakeup` hooks (after the whole graph exists).
    pub fn finish(&mut self, iso: &mut RequestIsolate) -> Result<(), VmSignal> {
        for (id, data) in std::mem::take(&mut self.wakeups) {
            match data {
                Some(d) => {
                    iso.call_method(id, "__unserialize", vec![PhpValue::from_array(d)])?;
                }
                None => {
                    iso.call_method(id, "__wakeup", Vec::new())?;
                }
            }
        }
        Ok(())
    }
}

pub fn unserialize_bytes(
    iso: &mut RequestIsolate,
    s: &[u8],
    allowed: Allowed,
) -> Result<Option<PhpValue>, VmSignal> {
    let mut p = Parser::new(s, allowed);
    let v = p.value(iso, 0)?;
    if v.is_some() {
        p.finish(iso)?;
    }
    Ok(v)
}

fn unserialize(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_bytes(iso, ctx, 0)?;
    let allowed = match ctx.arg(1) {
        Some(PhpValue::Array(o)) => match o.get_str("allowed_classes") {
            Some(PhpValue::Bool(false)) => Allowed::None,
            Some(PhpValue::Array(list)) => {
                Allowed::List(list.values().map(PhpValue::to_php_string).collect())
            }
            _ => Allowed::All,
        },
        _ => Allowed::All,
    };
    if s.is_empty() {
        return Ok(PhpValue::Bool(false));
    }
    let mut p = Parser::new(&s, allowed);
    match p.value(iso, 0)? {
        Some(v) => {
            p.finish(iso)?;
            Ok(v)
        }
        None => {
            let off = p.pos.min(s.len());
            iso.raise(
                phc_vm::E_NOTICE,
                &format!("unserialize(): Error at offset {off} of {} bytes", s.len()),
            )?;
            Ok(PhpValue::Bool(false))
        }
    }
}

/// `session.serialize_handler = php`: `name|<serialized>name2|<serialized>`.
pub fn session_encode(iso: &mut RequestIsolate, data: &PhpArray) -> Result<Vec<u8>, VmSignal> {
    let mut out = Vec::new();
    let cap = iso
        .remaining_memory()
        .saturating_div(4)
        .min(crate::session::MAX_SESSION_BYTES);
    let mut st = SerState {
        max_bytes: Some(cap),
        ..Default::default()
    };
    for (k, v) in data.iter() {
        let name = iso.to_bytes_string(&k.to_php_value())?;
        if name.as_bytes().contains(&b'|') {
            continue;
        }
        if out.len().saturating_add(name.len()).saturating_add(1) > cap {
            return Err(iso.fatal("session_encode(): output budget exceeded"));
        }
        out.extend_from_slice(name.as_bytes());
        out.push(b'|');
        serialize_into(iso, v, &mut out, &mut st)?;
    }
    Ok(out)
}

pub fn session_decode(iso: &mut RequestIsolate, s: &[u8]) -> Result<Option<PhpArray>, VmSignal> {
    let mut out = PhpArray::new();
    let mut p = Parser::new(s, Allowed::All);
    while p.pos < s.len() {
        let Some(name) = p.read_until(b'|') else {
            return Ok(None);
        };

        let Some(v) = p.value(iso, 0)? else {
            return Ok(None);
        };
        out.insert(ArrayKey::Str(phc_value::PhpString::from_bytes(name)), v);
    }
    p.finish(iso)?;
    Ok(Some(out))
}
