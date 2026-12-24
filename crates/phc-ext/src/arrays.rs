//! Array functions. Sorting uses stable merges, which cannot panic on
//! inconsistent user comparators.

use crate::{NativeResult, arg_array, arg_bool, arg_int, arr_val, str_val, value_error};
use phc_value::{ArrayKey, PhpArray, PhpValue, merge_sort_by};
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate, VmSignal};
use std::cmp::Ordering;
use std::sync::Arc;

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("array_keys", array_keys),
        ("array_values", array_values),
        ("array_merge", array_merge),
        ("array_merge_recursive", array_merge_recursive),
        ("array_replace", array_replace),
        ("array_replace_recursive", array_replace_recursive),
        ("array_combine", array_combine),
        ("array_flip", array_flip),
        ("array_change_key_case", array_change_key_case),
        ("array_fill", array_fill),
        ("array_fill_keys", array_fill_keys),
        ("array_pad", array_pad),
        ("array_filter", array_filter),
        ("array_map", array_map),
        ("array_reduce", array_reduce),
        ("array_walk", array_walk),
        ("array_walk_recursive", array_walk_recursive),
        ("array_search", array_search),
        ("in_array", in_array),
        ("array_key_exists", array_key_exists),
        ("key_exists", array_key_exists),
        ("array_key_first", array_key_first),
        ("array_key_last", array_key_last),
        ("array_is_list", array_is_list),
        ("array_push", array_push),
        ("array_pop", array_pop),
        ("array_shift", array_shift),
        ("array_unshift", array_unshift),
        ("array_slice", array_slice),
        ("array_splice", array_splice),
        ("array_reverse", array_reverse),
        ("array_unique", array_unique),
        ("array_count_values", array_count_values),
        ("array_column", array_column),
        ("array_chunk", array_chunk),
        ("array_sum", array_sum),
        ("array_product", array_product),
        ("array_diff", array_diff),
        ("array_diff_key", array_diff_key),
        ("array_diff_assoc", array_diff_assoc),
        ("array_intersect", array_intersect),
        ("array_intersect_key", array_intersect_key),
        ("array_intersect_assoc", array_intersect_assoc),
        ("array_rand", array_rand),
        ("array_find", array_find),
        ("array_find_key", array_find_key),
        ("array_any", array_any),
        ("array_all", array_all),
        ("shuffle", shuffle),
        ("range", range),
        ("min", min),
        ("max", max),
        ("sort", sort),
        ("rsort", rsort),
        ("usort", usort),
        ("uasort", uasort),
        ("uksort", uksort),
        ("asort", asort),
        ("arsort", arsort),
        ("ksort", ksort),
        ("krsort", krsort),
        ("natsort", natsort),
        ("natcasesort", natcasesort),
        ("array_multisort", array_multisort),
        ("reset", reset),
        ("end", end),
        ("current", current),
        ("pos", current),
        ("key", key),
        ("next", next),
        ("prev", prev),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

fn arr(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    i: usize,
    f: &str,
) -> Result<Arc<PhpArray>, VmSignal> {
    arg_array(iso, ctx, i, f)
}

fn key_val(k: &ArrayKey) -> PhpValue {
    k.to_php_value()
}

fn array_keys(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_keys")?;
    let filter = ctx.arg(1).cloned();
    let strict = arg_bool(ctx, 2, false);
    let mut out = PhpArray::with_capacity(a.len());
    for (k, v) in a.iter() {
        if let Some(f) = &filter {
            let eq = if strict {
                v.strict_eq(f)
            } else {
                iso.loose_equals(v, f)
            };
            if !eq {
                continue;
            }
        }
        out.push(key_val(&k));
    }
    Ok(arr_val(out))
}

fn array_values(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_values")?;
    let mut values = PhpArray::from_vec(a.values().cloned().collect());
    if a.reference_slots().next().is_some() {
        for (i, k) in a.keys().enumerate() {
            if let Some(id) = a.reference(&k) {
                values.bind_reference((i as i64).into(), id);
            }
        }
    }
    Ok(arr_val(values))
}

fn merge_into(out: &mut PhpArray, a: &PhpArray) {
    for (key, value) in a.iter() {
        let destination = match key {
            ArrayKey::Int(_) => ArrayKey::Int(out.next_integer_key()),
            ArrayKey::Str(_) => {
                out.unbind_reference(&key);
                key.clone()
            }
        };
        out.insert(destination.clone(), value.clone());
        if let Some(id) = a.reference(&key) {
            out.bind_reference(destination, id);
        }
    }
}

fn array_merge(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut out = PhpArray::new();
    for i in 0..ctx.len() {
        let a = arr(iso, ctx, i, "array_merge")?;
        merge_into(&mut out, &a);
    }
    Ok(arr_val(out))
}

/// Nesting beyond this is merged shallowly instead of recursing (script-built depth bound).
const RECURSIVE_MERGE_DEPTH: usize = 512;

fn merge_recursive(out: &mut PhpArray, a: &PhpArray, depth: usize) {
    for (k, v) in a.iter() {
        match k {
            ArrayKey::Int(_) => out.push(v.clone()),
            ArrayKey::Str(_) => {
                if let Some(existing) = out.get(&k).cloned() {
                    let mut merged = match existing {
                        PhpValue::Array(e) => (*e).clone(),
                        other => PhpArray::from_vec(vec![other]),
                    };
                    match v {
                        PhpValue::Array(va) if depth < RECURSIVE_MERGE_DEPTH => {
                            merge_recursive(&mut merged, va, depth + 1)
                        }
                        other => merged.push(other.clone()),
                    }
                    out.insert(k.clone(), arr_val(merged));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

fn array_merge_recursive(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut out = PhpArray::new();
    for i in 0..ctx.len() {
        let a = arr(iso, ctx, i, "array_merge_recursive")?;
        merge_recursive(&mut out, &a, 0);
    }
    Ok(arr_val(out))
}

fn array_replace(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut out = (*arr(iso, ctx, 0, "array_replace")?).clone();
    for i in 1..ctx.len() {
        let a = arr(iso, ctx, i, "array_replace")?;
        for (k, v) in a.iter() {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn replace_recursive(base: &mut PhpArray, with: &PhpArray, depth: usize) {
    for (k, v) in with.iter() {
        match (base.get(&k).cloned(), v) {
            (Some(PhpValue::Array(b)), PhpValue::Array(w)) if depth < RECURSIVE_MERGE_DEPTH => {
                let mut nb = (*b).clone();
                replace_recursive(&mut nb, w, depth + 1);
                base.insert(k.clone(), arr_val(nb));
            }
            _ => base.insert(k.clone(), v.clone()),
        }
    }
}

fn array_replace_recursive(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut out = (*arr(iso, ctx, 0, "array_replace_recursive")?).clone();
    for i in 1..ctx.len() {
        let a = arr(iso, ctx, i, "array_replace_recursive")?;
        replace_recursive(&mut out, &a, 0);
    }
    Ok(arr_val(out))
}

fn array_combine(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let keys = arr(iso, ctx, 0, "array_combine")?;
    let vals = arr(iso, ctx, 1, "array_combine")?;
    if keys.len() != vals.len() {
        return Err(value_error(
            iso,
            "array_combine(): Argument #1 ($keys) and argument #2 ($values) must have the same number of elements",
        ));
    }
    let mut out = PhpArray::with_capacity(keys.len());
    for (k, v) in keys.values().zip(vals.values()) {
        out.insert(iso.array_key(k)?, v.clone());
    }
    Ok(arr_val(out))
}

fn array_flip(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_flip")?;
    let mut out = PhpArray::with_capacity(a.len());
    for (k, v) in a.iter() {
        match v {
            PhpValue::Int(_) | PhpValue::String(_) => {
                out.insert(ArrayKey::from_value(v), key_val(&k))
            }
            _ => {
                iso.warn("array_flip(): Can only flip string and integer values, entry skipped")?
            }
        }
    }
    Ok(arr_val(out))
}

fn array_change_key_case(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_change_key_case")?;
    let upper = arg_int(ctx, 1, 0) == 1;
    let mut out = PhpArray::with_capacity(a.len());
    for (k, v) in a.iter() {
        let key = match k {
            ArrayKey::Int(i) => ArrayKey::Int(i),
            ArrayKey::Str(s) => {
                let folded = if upper {
                    s.as_bytes().to_ascii_uppercase()
                } else {
                    s.as_bytes().to_ascii_lowercase()
                };
                ArrayKey::Str(phc_value::PhpString::from_vec(folded))
            }
        };
        out.insert(key, v.clone());
    }
    Ok(arr_val(out))
}

fn array_fill(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let start = arg_int(ctx, 0, 0);
    let count = arg_int(ctx, 1, 0);
    if count < 0 {
        return Err(value_error(
            iso,
            "array_fill(): Argument #2 ($count) must be greater than or equal to 0",
        ));
    }
    let v = ctx.arg_or_null(2);
    let mut out = PhpArray::with_capacity(count as usize);
    for i in 0..count {
        out.insert(ArrayKey::Int(start + i), v.clone());
    }
    Ok(arr_val(out))
}

fn array_fill_keys(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let keys = arr(iso, ctx, 0, "array_fill_keys")?;
    let v = ctx.arg_or_null(1);
    let mut out = PhpArray::with_capacity(keys.len());
    for k in keys.values() {
        out.insert(iso.array_key(k)?, v.clone());
    }
    Ok(arr_val(out))
}

fn array_pad(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_pad")?;
    let size = arg_int(ctx, 1, 0);
    let v = ctx.arg_or_null(2);
    let n = size.unsigned_abs() as usize;
    if n <= a.len() {
        return Ok(PhpValue::Array(a));
    }
    let pad = n - a.len();
    let mut out = PhpArray::new();
    if size < 0 {
        for _ in 0..pad {
            out.push(v.clone());
        }
        merge_into(&mut out, &a);
    } else {
        merge_into(&mut out, &a);
        for _ in 0..pad {
            out.push(v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_filter(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_filter")?;
    if ctx.arg_or_null(1).is_null() {
        let mut out = PhpArray::new();
        for (k, v) in a.iter() {
            if v.to_bool() {
                out.insert(k, v.clone());
            }
        }
        return Ok(arr_val(out));
    }
    ctx.scratch.push(PhpValue::empty_array());
    filter_next(ctx, a, 0)
}

fn filter_next(ctx: &mut CallContext, a: Arc<PhpArray>, i: usize) -> NativeResult {
    let Some((key, value)) = a.get_index(i) else {
        return Ok(ctx.scratch.pop().unwrap());
    };
    let value = value.clone();
    let args = match arg_int(ctx, 2, 0) {
        2 => vec![key_val(&key)],
        1 => vec![value.clone(), key_val(&key)],
        _ => vec![value.clone()],
    };
    ctx.invoke(ctx.arg_or_null(1), args, move |_, ctx, result| {
        if result?.0.to_bool() {
            ctx.scratch[0].as_array_mut().unwrap().insert(key, value);
        }
        filter_next(ctx, a, i + 1)
    })
}

fn array_map(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let arrays = (1..ctx.len().max(2))
        .map(|i| arr(iso, ctx, i, "array_map"))
        .collect::<Result<Vec<_>, _>>()?;
    let n = arrays.iter().map(|a| a.len()).max().unwrap_or_default();
    ctx.scratch.push(arr_val(PhpArray::with_capacity(n)));
    map_next(ctx, arrays, 0, n)
}

fn map_next(
    ctx: &mut CallContext,
    arrays: Vec<Arc<PhpArray>>,
    start: usize,
    n: usize,
) -> NativeResult {
    let cb = ctx.arg_or_null(0);
    for i in start..n {
        let key = if arrays.len() == 1 {
            arrays[0].get_index(i).unwrap().0
        } else {
            ArrayKey::Int(i as i64)
        };
        let mut args: Vec<_> = arrays
            .iter()
            .map(|a| a.get_index(i).map(|(_, v)| v.clone()).unwrap_or_default())
            .collect();
        if cb.is_null() {
            let value = if args.len() == 1 {
                args.pop().unwrap()
            } else {
                arr_val(PhpArray::from_vec(args))
            };
            ctx.scratch[0].as_array_mut().unwrap().insert(key, value);
            continue;
        }
        return ctx.invoke(cb, args, move |_, ctx, result| {
            ctx.scratch[0]
                .as_array_mut()
                .unwrap()
                .insert(key, result?.0);
            map_next(ctx, arrays, i + 1, n)
        });
    }
    Ok(ctx.scratch.pop().unwrap())
}

fn array_reduce(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_reduce")?;
    reduce_next(ctx, a, 0, ctx.arg_or_null(2))
}
fn reduce_next(ctx: &mut CallContext, a: Arc<PhpArray>, i: usize, acc: PhpValue) -> NativeResult {
    let Some((_, value)) = a.get_index(i) else {
        return Ok(acc);
    };
    ctx.invoke(
        ctx.arg_or_null(1),
        vec![acc, value.clone()],
        move |_, ctx, result| reduce_next(ctx, a, i + 1, result?.0),
    )
}

// Root the caller path in a reference cell before entering callbacks: their
// frames cannot resolve the caller's variable names. All reads and mutations then
// use live cells, including elements referenced before the walk and partial writes
// made by a callback which subsequently throws.
fn walk_root(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    name: &str,
) -> Result<phc_vm::eval::LPath, phc_vm::VmSignal> {
    let a = arr(iso, ctx, 0, name)?;
    let id = if let Some(path) = ctx
        .argument_paths
        .iter()
        .find(|p| p.position == Some(0))
        .and_then(|p| p.path.as_ref())
    {
        iso.make_path_ref(path)?
    } else {
        iso.refs.insert(arr_val((*a).clone()))
    };
    Ok(phc_vm::eval::LPath {
        base: phc_vm::eval::LBase::Reference(id),
        dims: Vec::new(),
    })
}

type WalkLevel = (phc_vm::eval::LPath, std::collections::HashSet<ArrayKey>);
fn walk_array(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
    mut levels: Vec<WalkLevel>,
    recursive: bool,
) -> NativeResult {
    while let Some((path, visited)) = levels.last_mut() {
        iso.check_native_budget()?;
        let next = match iso.read_path(path) {
            Some(PhpValue::Array(a)) => a
                .iter()
                .find(|(key, _)| !visited.contains(key))
                .map(|(k, v)| (k, v.clone())),
            _ => None,
        };
        let Some((key, value)) = next else {
            let (path, _) = levels.pop().unwrap();
            if levels.is_empty() && ctx.argument_paths.is_empty() {
                ctx.set_out_arg(0, iso.read_path(&path).unwrap_or_default());
            }
            continue;
        };
        visited.insert(key.clone());
        let mut element = path.clone();
        element.dims.push(Some(key.clone()));
        if recursive && matches!(value, PhpValue::Array(_)) {
            if levels.len() > 64 {
                return Err(
                    iso.throw_error("Error", "array_walk_recursive(): recursion limit reached")
                );
            }
            levels.push((element, Default::default()));
            continue;
        }
        let mut args = vec![value, key_val(&key)];
        args.extend(ctx.arg(2).cloned());
        let path = element.clone();
        let result = ctx.invoke(ctx.arg_or_null(1), args, move |iso, ctx, answer| {
            if let Some(v) = answer?.1.get(&0) {
                iso.write_path(&element, v.clone())?;
            }
            walk_array(iso, ctx, levels, recursive)
        });
        ctx.pending
            .as_mut()
            .unwrap()
            .paths
            .push(phc_vm::references::ArgumentPath {
                position: Some(0),
                name: None,
                path: Some(path),
            });
        return result;
    }
    Ok(PhpValue::Bool(true))
}

fn array_walk(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = walk_root(iso, ctx, "array_walk")?;
    walk_array(iso, ctx, vec![(path, Default::default())], false)
}
fn array_walk_recursive(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = walk_root(iso, ctx, "array_walk_recursive")?;
    walk_array(iso, ctx, vec![(path, Default::default())], true)
}

fn array_search(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let needle = ctx.arg_or_null(0);
    let a = arr(iso, ctx, 1, "array_search")?;
    let strict = arg_bool(ctx, 2, false);
    for (k, v) in a.iter() {
        if if strict {
            v.strict_eq(&needle)
        } else {
            iso.loose_equals(v, &needle)
        } {
            return Ok(key_val(&k));
        }
    }
    Ok(PhpValue::Bool(false))
}

fn in_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(!matches!(
        array_search(iso, ctx)?,
        PhpValue::Bool(false)
    )))
}

fn array_key_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let key = ctx.arg_or_null(0);
    match ctx.arg(1).cloned() {
        Some(PhpValue::Array(a)) => Ok(PhpValue::Bool(a.contains_key(&iso.array_key(&key)?))),
        Some(PhpValue::Object(id)) => Ok(PhpValue::Bool(
            iso.arena
                .get(id)
                .is_some_and(|o| o.has_property(&key.to_php_string())),
        )),
        _ => Err(iso.throw_error(
            "TypeError",
            "array_key_exists(): Argument #2 ($array) must be of type array",
        )),
    }
}

fn array_key_first(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_key_first")?;
    Ok(a.first()
        .map(|(k, _)| key_val(&k))
        .unwrap_or(PhpValue::Null))
}

fn array_key_last(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_key_last")?;
    Ok(a.last().map(|(k, _)| key_val(&k)).unwrap_or(PhpValue::Null))
}

fn array_is_list(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(arr(iso, ctx, 0, "array_is_list")?.is_list()))
}

fn array_push(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut a = (*arr(iso, ctx, 0, "array_push")?).clone();
    for v in ctx.args.iter().skip(1) {
        let key = a
            .append_key()
            .map_err(|message| iso.throw_error("Error", message))?;
        a.insert(key, v.clone());
    }
    let n = a.len();
    ctx.set_out_arg(0, arr_val(a));
    Ok(PhpValue::Int(n as i64))
}

fn array_pop(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut a = (*arr(iso, ctx, 0, "array_pop")?).clone();
    let v = a.pop().unwrap_or(PhpValue::Null);
    ctx.set_out_arg(0, arr_val(a));
    Ok(v)
}

fn array_shift(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let mut a = (*arr(iso, ctx, 0, "array_shift")?).clone();
    let v = a.shift().unwrap_or(PhpValue::Null);
    ctx.set_out_arg(0, arr_val(a));
    Ok(v)
}

fn array_unshift(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_unshift")?;
    let mut out = PhpArray::new();
    for v in ctx.args.iter().skip(1) {
        out.push(v.clone());
    }
    merge_into(&mut out, &a);
    let n = out.len();
    ctx.set_out_arg(0, arr_val(out));
    Ok(PhpValue::Int(n as i64))
}

fn slice_bounds(len: usize, offset: i64, length: Option<i64>) -> (usize, usize) {
    let start = if offset < 0 {
        len.saturating_sub(offset.unsigned_abs() as usize)
    } else {
        (offset as usize).min(len)
    };
    let end = match length {
        None => len,
        Some(l) if l < 0 => len.saturating_sub(l.unsigned_abs() as usize),
        Some(l) => start.saturating_add(l as usize).min(len),
    };
    (start, end.max(start))
}

fn array_slice(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_slice")?;
    let length = match ctx.arg(2) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_int()),
    };
    let preserve = arg_bool(ctx, 3, false);
    let (s, e) = slice_bounds(a.len(), arg_int(ctx, 1, 0), length);
    let mut out = PhpArray::new();
    for (k, v) in a.iter().skip(s).take(e - s) {
        match k {
            ArrayKey::Int(_) if !preserve => out.push(v.clone()),
            _ => out.insert(k.clone(), v.clone()),
        }
    }
    Ok(arr_val(out))
}

fn array_splice(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_splice")?;
    let length = match ctx.arg(2) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_int()),
    };
    let (s, e) = slice_bounds(a.len(), arg_int(ctx, 1, 0), length);
    let replacement: Vec<PhpValue> = match ctx.arg(3) {
        None | Some(PhpValue::Null) => Vec::new(),
        Some(PhpValue::Array(r)) => r.values().cloned().collect(),
        Some(v) => vec![v.clone()],
    };
    let mut removed = PhpArray::new();
    let mut out = PhpArray::new();
    for (i, (k, v)) in a.iter().enumerate() {
        if i == s {
            for r in &replacement {
                out.push(r.clone());
            }
        }
        if i >= s && i < e {
            removed.push(v.clone());
            continue;
        }
        match k {
            ArrayKey::Int(_) => out.push(v.clone()),
            ArrayKey::Str(_) => out.insert(k.clone(), v.clone()),
        }
    }
    if s >= a.len() {
        for r in &replacement {
            out.push(r.clone());
        }
    }
    ctx.set_out_arg(0, arr_val(out));
    Ok(arr_val(removed))
}

fn array_reverse(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_reverse")?;
    let preserve = arg_bool(ctx, 1, false);
    let items: Vec<_> = a.iter().collect();
    let mut out = PhpArray::with_capacity(items.len());
    for (k, v) in items.into_iter().rev() {
        match k {
            ArrayKey::Int(_) if !preserve => out.push(v.clone()),
            _ => out.insert(k.clone(), v.clone()),
        }
    }
    Ok(arr_val(out))
}

fn array_unique(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_unique")?;
    let flags = arg_int(ctx, 1, 2);
    let mut out = PhpArray::new();
    let mut seen_str: std::collections::HashSet<String> = Default::default();
    let mut seen_vals: Vec<PhpValue> = Vec::new();
    for (k, v) in a.iter() {
        let dup = if flags == 2 || flags == 5 {
            !seen_str.insert(iso.to_str(v)?)
        } else {
            let d = seen_vals.iter().any(|s| iso.loose_equals(s, v));
            if !d {
                seen_vals.push(v.clone());
            }
            d
        };
        if !dup {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_count_values(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_count_values")?;
    let mut out = PhpArray::new();
    for v in a.values() {
        match v {
            PhpValue::Int(_) | PhpValue::String(_) => {
                let k = ArrayKey::from_value(v);
                let n = out.get(&k).map(PhpValue::to_int).unwrap_or(0);
                out.insert(k, PhpValue::Int(n + 1));
            }
            _ => iso.warn(
                "array_count_values(): Can only count string and integer values, entry skipped",
            )?,
        }
    }
    Ok(arr_val(out))
}

fn column_of(iso: &RequestIsolate, row: &PhpValue, col: &PhpValue) -> Option<PhpValue> {
    match row {
        PhpValue::Array(r) => r.get(&ArrayKey::from_value(col)).cloned(),
        PhpValue::Object(id) => iso.arena.get(*id).and_then(|o| {
            o.has_property(&col.to_php_string())
                .then(|| iso.get_prop(*id, &col.to_php_string()))
        }),
        _ => None,
    }
}

fn array_column(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_column")?;
    let col = ctx.arg_or_null(1);
    let idx = ctx.arg(2).cloned().filter(|v| !v.is_null());
    let mut out = PhpArray::new();
    for row in a.values() {
        let val = if col.is_null() {
            Some(row.clone())
        } else {
            column_of(iso, row, &col)
        };
        let Some(val) = val else { continue };
        match idx.as_ref().and_then(|i| column_of(iso, row, i)) {
            Some(k) => out.insert(iso.array_key(&k)?, val),
            None => out.push(val),
        }
    }
    Ok(arr_val(out))
}

fn array_chunk(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_chunk")?;
    let size = arg_int(ctx, 1, 0);
    if size < 1 {
        return Err(value_error(
            iso,
            "array_chunk(): Argument #2 ($length) must be greater than 0",
        ));
    }
    let preserve = arg_bool(ctx, 2, false);
    let mut out = PhpArray::new();
    let mut cur = PhpArray::new();
    for (k, v) in a.iter() {
        if preserve {
            cur.insert(k.clone(), v.clone());
        } else {
            cur.push(v.clone());
        }
        if cur.len() as i64 == size {
            out.push(arr_val(std::mem::take(&mut cur)));
        }
    }
    if !cur.is_empty() {
        out.push(arr_val(cur));
    }
    Ok(arr_val(out))
}

fn array_sum(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_sum")?;
    let mut acc = PhpValue::Int(0);
    for v in a.values() {
        let n = match v {
            PhpValue::Array(_) | PhpValue::Object(_) => continue,
            PhpValue::String(s) => match phc_vm::ops::parse_numeric_prefix(&s.to_utf8_lossy()) {
                Some((n, _)) => n.to_value(),
                None => PhpValue::Int(0),
            },
            other => other.clone(),
        };
        acc = iso.arith(phc_syntax::BinaryOp::Add, &acc, &n)?;
    }
    Ok(acc)
}

fn array_product(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_product")?;
    let mut acc = PhpValue::Int(1);
    for v in a.values() {
        let n = match v {
            PhpValue::String(s) => match phc_vm::ops::parse_numeric_prefix(&s.to_utf8_lossy()) {
                Some((n, _)) => n.to_value(),
                None => PhpValue::Int(0),
            },
            other => other.clone(),
        };
        acc = iso.arith(phc_syntax::BinaryOp::Mul, &acc, &n)?;
    }
    Ok(acc)
}

fn others(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    f: &str,
) -> Result<Vec<Arc<PhpArray>>, VmSignal> {
    (1..ctx.len()).map(|i| arr(iso, ctx, i, f)).collect()
}

fn array_diff(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_diff")?;
    let rest = others(iso, ctx, "array_diff")?;
    let mut exclude = std::collections::HashSet::new();
    for r in &rest {
        for v in r.values() {
            exclude.insert(iso.to_str(v)?);
        }
    }
    let mut out = PhpArray::new();
    for (k, v) in a.iter() {
        if !exclude.contains(&iso.to_str(v)?) {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_diff_key(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_diff_key")?;
    let rest = others(iso, ctx, "array_diff_key")?;
    let mut out = PhpArray::new();
    for (k, v) in a.iter() {
        if !rest.iter().any(|r| r.contains_key(&k)) {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_diff_assoc(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_diff_assoc")?;
    let rest = others(iso, ctx, "array_diff_assoc")?;
    let mut out = PhpArray::new();
    for (k, v) in a.iter() {
        let mut found = false;
        for r in &rest {
            if let Some(rv) = r.get(&k)
                && iso.to_str(rv)? == iso.to_str(v)?
            {
                found = true;
                break;
            }
        }
        if !found {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_intersect(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_intersect")?;
    let rest = others(iso, ctx, "array_intersect")?;
    let mut sets = Vec::new();
    for r in &rest {
        let mut s = std::collections::HashSet::new();
        for v in r.values() {
            s.insert(iso.to_str(v)?);
        }
        sets.push(s);
    }
    let mut out = PhpArray::new();
    for (k, v) in a.iter() {
        let sv = iso.to_str(v)?;
        if sets.iter().all(|s| s.contains(&sv)) {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_intersect_key(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_intersect_key")?;
    let rest = others(iso, ctx, "array_intersect_key")?;
    let mut out = PhpArray::new();
    for (k, v) in a.iter() {
        if rest.iter().all(|r| r.contains_key(&k)) {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(arr_val(out))
}

fn array_intersect_assoc(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_intersect_assoc")?;
    let rest = others(iso, ctx, "array_intersect_assoc")?;
    let mut out = PhpArray::new();
    'entries: for (k, v) in a.iter() {
        let value = iso.to_str(v)?;
        for other in &rest {
            match other.get(&k) {
                Some(found) if iso.to_str(found)? == value => {}
                _ => continue 'entries,
            }
        }
        out.insert(k.clone(), v.clone());
    }
    Ok(arr_val(out))
}

fn array_rand(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use rand::seq::index::sample;
    let a = arr(iso, ctx, 0, "array_rand")?;
    let n = arg_int(ctx, 1, 1);
    if a.is_empty() || n < 1 || n as usize > a.len() {
        return Err(value_error(
            iso,
            "array_rand(): Argument #2 ($num) must be between 1 and the number of elements in argument #1 ($array)",
        ));
    }
    let mut idx = sample(&mut rand::thread_rng(), a.len(), n as usize).into_vec();
    idx.sort_unstable();
    let keys: Vec<PhpValue> = idx
        .into_iter()
        .filter_map(|i| a.get_index(i).map(|(k, _)| key_val(&k)))
        .collect();
    Ok(if n == 1 {
        keys.into_iter().next().unwrap_or(PhpValue::Null)
    } else {
        arr_val(PhpArray::from_vec(keys))
    })
}

fn find_impl(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
) -> Result<Option<(PhpValue, PhpValue)>, VmSignal> {
    let a = arr(iso, ctx, 0, "array_find")?;
    let cb = ctx.arg_or_null(1);
    for (k, v) in a.iter() {
        if iso
            .call_callable(&cb, vec![v.clone(), key_val(&k)])?
            .to_bool()
        {
            return Ok(Some((key_val(&k), v.clone())));
        }
    }
    Ok(None)
}

fn array_find(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(find_impl(iso, ctx)?
        .map(|(_, v)| v)
        .unwrap_or(PhpValue::Null))
}

fn array_find_key(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(find_impl(iso, ctx)?
        .map(|(k, _)| k)
        .unwrap_or(PhpValue::Null))
}

fn array_any(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(find_impl(iso, ctx)?.is_some()))
}

fn array_all(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "array_all")?;
    let cb = ctx.arg_or_null(1);
    for (k, v) in a.iter() {
        if !iso
            .call_callable(&cb, vec![v.clone(), key_val(&k)])?
            .to_bool()
        {
            return Ok(PhpValue::Bool(false));
        }
    }
    Ok(PhpValue::Bool(true))
}

fn shuffle(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use rand::seq::SliceRandom;
    let a = arr(iso, ctx, 0, "shuffle")?;
    let mut vals: Vec<PhpValue> = a.values().cloned().collect();
    vals.shuffle(&mut rand::thread_rng());
    ctx.set_out_arg(0, arr_val(PhpArray::from_vec(vals)));
    Ok(PhpValue::Bool(true))
}

fn range(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let start = ctx.arg_or_null(0);
    let end = ctx.arg_or_null(1);
    let step = ctx.arg(2).cloned().unwrap_or(PhpValue::Int(1));
    let is_char = |v: &PhpValue| matches!(v, PhpValue::String(s) if s.len() == 1 && !s.as_bytes()[0].is_ascii_digit());
    if is_char(&start) && is_char(&end) {
        let (a, b) = (
            start.to_php_string().as_bytes()[0],
            end.to_php_string().as_bytes()[0],
        );
        let st = step.to_int().unsigned_abs().max(1) as usize;
        let chars: Vec<u8> = if a <= b {
            (a..=b).step_by(st).collect()
        } else {
            (b..=a).rev().step_by(st).collect()
        };
        return Ok(arr_val(PhpArray::from_vec(
            chars
                .into_iter()
                .map(|c| str_val((c as char).to_string()))
                .collect(),
        )));
    }
    let float_mode = matches!(start, PhpValue::Float(_))
        || matches!(end, PhpValue::Float(_))
        || matches!(step, PhpValue::Float(f) if f.fract() != 0.0);
    let mut out = PhpArray::new();
    if float_mode {
        let (a, b, s) = (start.to_float(), end.to_float(), step.to_float().abs());
        if s == 0.0 {
            return Err(value_error(iso, "range(): Argument #3 ($step) cannot be 0"));
        }
        let n = ((b - a).abs() / s).floor() as usize;
        if n > 10_000_000 {
            return Err(value_error(iso, "range(): too many elements"));
        }
        iso.check_budget((n + 1).saturating_mul(128))?;
        for i in 0..=n {
            if i.is_multiple_of(1024) {
                iso.tick()?;
            }
            out.push(PhpValue::Float(if a <= b {
                a + i as f64 * s
            } else {
                a - i as f64 * s
            }));
        }
    } else {
        let (a, b, s) = (start.to_int(), end.to_int(), step.to_int().unsigned_abs());
        if s == 0 {
            return Err(value_error(iso, "range(): Argument #3 ($step) cannot be 0"));
        }
        let n = a.abs_diff(b) / s;
        if n > 10_000_000 {
            return Err(value_error(iso, "range(): too many elements"));
        }
        iso.check_budget((n as usize + 1).saturating_mul(128))?;
        for i in 0..=n {
            if i.is_multiple_of(1024) {
                iso.tick()?;
            }
            let off = (i * s) as i64;
            out.push(PhpValue::Int(if a <= b { a + off } else { a - off }));
        }
    }
    Ok(arr_val(out))
}

fn minmax(iso: &mut RequestIsolate, ctx: &CallContext, want: Ordering, name: &str) -> NativeResult {
    let vals: Vec<PhpValue> = if ctx.len() == 1 {
        match ctx.arg(0) {
            Some(PhpValue::Array(a)) => a.values().cloned().collect(),
            _ => {
                return Err(iso.throw_error(
                    "TypeError",
                    &format!("{name}(): Argument #1 ($value) must be of type array"),
                ));
            }
        }
    } else {
        ctx.args.clone()
    };
    let mut it = vals.into_iter();
    let Some(mut best) = it.next() else {
        return Err(value_error(
            iso,
            &format!("{name}(): Argument #1 ($value) must contain at least one element"),
        ));
    };
    for v in it {
        if iso.compare_values(&v, &best) == want {
            best = v;
        }
    }
    Ok(best)
}

fn min(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    minmax(iso, ctx, Ordering::Less, "min")
}

fn max(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    minmax(iso, ctx, Ordering::Greater, "max")
}

// ----- sorting -----

fn flag_cmp(
    iso: &mut RequestIsolate,
    a: &PhpValue,
    b: &PhpValue,
    flags: i64,
) -> Result<Ordering, VmSignal> {
    Ok(match flags & !8 {
        1 => a
            .to_float()
            .partial_cmp(&b.to_float())
            .unwrap_or(Ordering::Equal),
        2 => {
            let (x, y) = (iso.to_str(a)?, iso.to_str(b)?);
            if flags & 8 != 0 {
                x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
            } else {
                x.cmp(&y)
            }
        }
        6 => crate::strings::natcmp(&iso.to_str(a)?, &iso.to_str(b)?, flags & 8 != 0),
        _ => iso.compare_values(a, b),
    })
}

enum SortBy {
    Value(i64),
    Key(i64),
}

// Stable bottom-up merge. Only indices move while callbacks can observe the input.
struct UserSort {
    input: Arc<PhpArray>,
    order: Vec<usize>,
    merged: Vec<usize>,
    width: usize,
    left: usize,
    right: usize,
    keys: bool,
    preserve: bool,
}
impl UserSort {
    fn start(iso: &mut RequestIsolate, ctx: &mut CallContext, name: &str) -> NativeResult {
        let input = arr(iso, ctx, 0, name)?;
        let n = input.len();
        Self {
            input,
            order: (0..n).collect(),
            merged: Vec::with_capacity(n),
            width: 1,
            left: 0,
            right: 1,
            keys: name == "uksort",
            preserve: name != "usort",
        }
        .advance(ctx)
    }
    fn take(&mut self, right: bool) {
        let index = if right {
            &mut self.right
        } else {
            &mut self.left
        };
        self.merged.push(self.order[*index]);
        *index += 1;
    }
    fn operand(&self, i: usize) -> PhpValue {
        let (key, v) = self.input.get_index(self.order[i]).unwrap();
        if self.keys { key_val(&key) } else { v.clone() }
    }
    fn advance(mut self, ctx: &mut CallContext) -> NativeResult {
        let n = self.order.len();
        while self.width < n {
            let pos = self.merged.len();
            if pos == n {
                std::mem::swap(&mut self.order, &mut self.merged);
                self.merged.clear();
                self.width *= 2;
                self.left = 0;
                self.right = self.width;
                continue;
            }
            let base = pos / (2 * self.width) * (2 * self.width);
            if base == pos {
                self.left = base;
                self.right = base + self.width;
            }
            if self.left >= base + self.width {
                self.take(true);
            } else if self.right >= (base + 2 * self.width).min(n) {
                self.take(false);
            } else {
                let args = vec![self.operand(self.right), self.operand(self.left)];
                return ctx.invoke(ctx.arg_or_null(1), args, move |_, ctx, answer| {
                    let less = match answer?.0 {
                        PhpValue::Float(f) => f < 0.,
                        v => v.to_int() < 0,
                    };
                    self.take(less);
                    self.advance(ctx)
                });
            }
        }
        let mut out = PhpArray::with_capacity(n);
        for i in self.order {
            let (k, v) = self.input.get_index(i).unwrap();
            if self.preserve {
                out.insert(k, v.clone());
            } else {
                out.push(v.clone());
            }
        }
        ctx.set_out_arg(0, arr_val(out));
        Ok(PhpValue::Bool(true))
    }
}

fn do_sort(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
    name: &str,
    by: SortBy,
    reverse: bool,
    keep_keys: bool,
) -> NativeResult {
    let a = arr(iso, ctx, 0, name)?;
    let items: Vec<(ArrayKey, PhpValue)> = a.iter().map(|(k, v)| (k, v.clone())).collect();
    let sorted = merge_sort_by(items, |x, y| {
        let o = match &by {
            SortBy::Value(f) => flag_cmp(iso, &x.1, &y.1, *f)?,
            SortBy::Key(f) => flag_cmp(iso, &key_val(&x.0), &key_val(&y.0), *f)?,
        };
        Ok::<_, VmSignal>(if reverse { o.reverse() } else { o })
    })?;
    let mut out = PhpArray::with_capacity(sorted.len());
    for (k, v) in sorted {
        if keep_keys {
            out.insert(k, v);
        } else {
            out.push(v);
        }
    }
    ctx.set_out_arg(0, arr_val(out));
    Ok(PhpValue::Bool(true))
}

fn sort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "sort", SortBy::Value(f), false, false)
}
fn rsort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "rsort", SortBy::Value(f), true, false)
}
fn usort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    UserSort::start(iso, ctx, "usort")
}
fn uasort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    UserSort::start(iso, ctx, "uasort")
}
fn uksort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    UserSort::start(iso, ctx, "uksort")
}
fn asort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "asort", SortBy::Value(f), false, true)
}
fn arsort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "arsort", SortBy::Value(f), true, true)
}
fn ksort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "ksort", SortBy::Key(f), false, true)
}
fn krsort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let f = arg_int(ctx, 1, 0);
    do_sort(iso, ctx, "krsort", SortBy::Key(f), true, true)
}
fn natsort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    do_sort(iso, ctx, "natsort", SortBy::Value(6), false, true)
}
fn natcasesort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    do_sort(iso, ctx, "natcasesort", SortBy::Value(14), false, true)
}

fn array_multisort(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    // (argument index, entries, descending, sort flags)
    type SortColumn = (usize, Vec<(ArrayKey, PhpValue)>, bool, i64);
    let mut cols: Vec<SortColumn> = Vec::new();
    for i in 0..ctx.len() {
        match ctx.arg_or_null(i) {
            PhpValue::Array(a) => {
                cols.push((i, a.iter().map(|(k, v)| (k, v.clone())).collect(), false, 0))
            }
            PhpValue::Int(f) => {
                match cols.last_mut() {
                    Some(c) if f == 3 => c.2 = true,
                    Some(c) if f == 4 => c.2 = false,
                    Some(c) => c.3 = f,
                    None => return Err(iso.throw_error(
                        "TypeError",
                        "array_multisort(): Argument #1 ($array) must be an array or a sort flag",
                    )),
                }
            }
            _ => {
                return Err(iso.throw_error(
                    "TypeError",
                    &format!(
                        "array_multisort(): Argument #{} must be an array or a sort flag",
                        i + 1
                    ),
                ));
            }
        }
    }
    let Some(len) = cols.first().map(|c| c.1.len()) else {
        return Ok(PhpValue::Bool(false));
    };
    if cols.iter().any(|c| c.1.len() != len) {
        return Err(value_error(iso, "Array sizes are inconsistent"));
    }
    let order = merge_sort_by((0..len).collect::<Vec<usize>>(), |&x, &y| {
        for (_, entries, desc, flags) in &cols {
            let o = flag_cmp(iso, &entries[x].1, &entries[y].1, *flags)?;
            if o != Ordering::Equal {
                return Ok::<_, VmSignal>(if *desc { o.reverse() } else { o });
            }
        }
        Ok(Ordering::Equal)
    })?;
    for (idx, entries, _, _) in &cols {
        let mut out = PhpArray::with_capacity(len);
        for &j in &order {
            match &entries[j].0 {
                ArrayKey::Str(k) => {
                    out.insert(ArrayKey::Str(k.clone()), entries[j].1.clone());
                }
                ArrayKey::Int(_) => out.push(entries[j].1.clone()),
            }
        }
        ctx.set_out_arg(*idx, arr_val(out));
    }
    Ok(PhpValue::Bool(true))
}

// ----- internal array pointer -----

fn cursor_move(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
    name: &str,
    movement: i8,
) -> NativeResult {
    let mut a = (*arr(iso, ctx, 0, name)?).clone();
    match movement {
        0 => a.reset_cursor(),
        1 => a.end_cursor(),
        2 => a.advance_cursor(true),
        _ => a.advance_cursor(false),
    }
    let value = a
        .cursor_entry()
        .map(|(_, v)| v.clone())
        .unwrap_or(PhpValue::Bool(false));
    ctx.set_out_arg(0, arr_val(a));
    Ok(value)
}
fn reset(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cursor_move(iso, ctx, "reset", 0)
}
fn end(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cursor_move(iso, ctx, "end", 1)
}
fn next(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cursor_move(iso, ctx, "next", 2)
}
fn prev(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    cursor_move(iso, ctx, "prev", 3)
}
fn current(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "current")?;
    Ok(a.cursor_entry()
        .map(|(_, v)| v.clone())
        .unwrap_or(PhpValue::Bool(false)))
}
fn key(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arr(iso, ctx, 0, "key")?;
    Ok(a.cursor_entry()
        .map(|(k, _)| key_val(&k))
        .unwrap_or(PhpValue::Null))
}
