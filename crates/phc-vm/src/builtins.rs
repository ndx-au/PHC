#![forbid(unsafe_code)]

//! Core runtime built-ins that need direct access to VM internals (classes, frames, handlers).
//! Library-style functions (strings, arrays, json, pdo, ...) live in `phc-ext`.

use crate::arena::PhpObject;
use crate::eval::{
    E_USER_DEPRECATED, E_USER_ERROR, E_USER_NOTICE, E_USER_WARNING, RequestIsolate, VmSignal,
};
use crate::registry::{CallContext, ClassDef, ExtensionRegistry};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use slotmap::Key;
use std::io::Write as _;

type R = Result<PhpValue, VmSignal>;

pub fn object_handle(id: ObjectId) -> i64 {
    (id.data().as_ffi() & 0xffff_ffff) as i64
}

pub fn register(reg: &mut ExtensionRegistry) {
    register_classes(reg);
    let f = &mut |name: &str, func: crate::registry::NativeFn| reg.register_function(name, func);
    f("function_exists", function_exists);
    f("get_defined_functions", |iso, _| {
        let mut result = PhpArray::new();
        result.insert(
            "internal",
            PhpValue::from_array(PhpArray::from_vec(
                iso.extensions
                    .functions
                    .keys()
                    .map(PhpValue::from_string)
                    .collect(),
            )),
        );
        result.insert(
            "user",
            PhpValue::from_array(PhpArray::from_vec(
                iso.functions.keys().map(PhpValue::from_string).collect(),
            )),
        );
        Ok(PhpValue::from_array(result))
    });
    f("get_declared_classes", |iso, _| Ok(declared_types(iso, 0)));
    f("get_declared_interfaces", |iso, _| {
        Ok(declared_types(iso, 1))
    });
    f("get_declared_traits", |iso, _| Ok(declared_types(iso, 2)));
    f("class_exists", class_exists);
    f("interface_exists", class_exists);
    f("trait_exists", class_exists);
    f("enum_exists", enum_exists);
    f("class_alias", class_alias);
    f("method_exists", method_exists);
    f("property_exists", property_exists);
    f("is_callable", is_callable);
    f("call_user_func", call_user_func);
    f("call_user_func_array", call_user_func_array);
    f("func_get_args", |iso, _| {
        Ok(PhpValue::from_array(PhpArray::from_vec(current_call_args(
            iso,
            "func_get_args",
        )?)))
    });
    f("func_num_args", |iso, _| {
        Ok(PhpValue::Int(
            current_call_args(iso, "func_num_args")?.len() as i64,
        ))
    });
    f("func_get_arg", |iso, ctx| {
        let Some(position) = ctx.arg_named(0, "position") else {
            return Err(iso.throw_error(
                "ArgumentCountError",
                "func_get_arg() expects exactly 1 argument, 0 given",
            ));
        };
        let index = position.to_int();
        let args = current_call_args(iso, "func_get_arg")?;
        if index < 0 || index as usize >= args.len() {
            return Err(iso.throw_error("ValueError", "func_get_arg(): Argument #1 ($position) must refer to an argument passed to this function"));
        }
        Ok(args[index as usize].clone())
    });
    f("spl_autoload_register", spl_autoload_register);
    f("spl_autoload_unregister", |iso, ctx| {
        let target = ctx.arg_or_null(0);
        let before = iso.autoloaders.len();
        iso.autoloaders.retain(|l| !l.strict_eq(&target));
        Ok(PhpValue::Bool(iso.autoloaders.len() != before))
    });
    f("spl_autoload_functions", |iso, _| {
        Ok(PhpValue::from_array(PhpArray::from_vec(
            iso.autoloaders.clone(),
        )))
    });
    f("define", define);
    f("defined", defined);
    f("constant", constant);
    f("get_class", get_class);
    f("get_parent_class", get_parent_class);
    f("get_called_class", |iso, _| {
        let f = iso.frame();
        Ok(f.static_class
            .clone()
            .or_else(|| f.class.clone())
            .map(PhpValue::from_string)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("get_object_vars", get_object_vars);
    f("get_class_vars", get_class_vars);
    f("get_class_methods", get_class_methods);
    f("is_a", is_a);
    f("is_subclass_of", is_subclass_of);
    f("set_error_handler", set_error_handler);
    f("restore_error_handler", |iso, _| {
        iso.error_handlers.pop();
        Ok(PhpValue::Bool(true))
    });
    f("set_exception_handler", set_exception_handler);
    f("restore_exception_handler", |iso, _| {
        iso.exception_handlers.pop();
        Ok(PhpValue::Bool(true))
    });
    f("register_shutdown_function", |iso, ctx| {
        let callable = ctx.arg_or_null(0);
        let rest = ctx.args.iter().skip(1).cloned().collect();
        iso.shutdown_functions.push((callable, rest));
        Ok(PhpValue::Null)
    });
    f("trigger_error", trigger_error);
    f("user_error", trigger_error);
    f("error_reporting", |iso, ctx| {
        let old = iso.error_reporting;
        if let Some(v) = ctx.arg(0)
            && !v.is_null()
        {
            iso.error_reporting = v.to_int();
        }
        Ok(PhpValue::Int(old))
    });
    f("error_get_last", |iso, _| {
        Ok(match &iso.last_error {
            Some(e) => {
                let mut a = PhpArray::new();
                a.insert("type", PhpValue::Int(e.level));
                a.insert("message", PhpValue::from_string(&e.message));
                a.insert("file", PhpValue::from_string(&e.file));
                a.insert("line", PhpValue::Int(i64::from(e.line)));
                PhpValue::from_array(a)
            }
            None => PhpValue::Null,
        })
    });
    f("error_clear_last", |iso, _| {
        iso.last_error = None;
        Ok(PhpValue::Null)
    });
    f("ini_set", |iso, ctx| {
        let key = ctx.arg_or_null(0).to_php_string();
        if key.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("phc."))
            || key.eq_ignore_ascii_case("allow_url_fopen")
        {
            return Ok(PhpValue::Bool(false));
        }
        let val = ctx.arg_or_null(1).to_php_string();
        let previous = session_ini_value(iso, &key).or_else(|| iso.ini.get(&key).cloned());
        let setter = match key.as_str() {
            "session.name" => Some("session_name"),
            "session.save_path" => Some("session_save_path"),
            "session.cache_limiter" => Some("session_cache_limiter"),
            "session.cache_expire" => Some("session_cache_expire"),
            _ if key.starts_with("session.cookie_") => Some("session_set_cookie_params"),
            _ => None,
        };
        if let Some(setter) = setter.filter(|name| iso.function_exists(name)) {
            let argument = if setter == "session_set_cookie_params" {
                let mut options = PhpArray::new();
                options.insert(
                    key.trim_start_matches("session.cookie_"),
                    PhpValue::from_string(&val),
                );
                PhpValue::from_array(options)
            } else {
                PhpValue::from_string(&val)
            };
            let (result, _) = iso.call_function_named(
                &format!("\\{setter}"),
                vec![argument],
                Default::default(),
            )?;
            if matches!(result, PhpValue::Bool(false)) {
                return Ok(PhpValue::Bool(false));
            }
        }

        if key == "display_errors" {
            iso.display_errors = matches!(
                val.to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "stdout" | "stderr"
            );
        }
        iso.ini.insert(key, val);
        Ok(previous
            .map(PhpValue::from_string)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("ini_get", |iso, ctx| {
        let key = ctx.arg_or_null(0).to_php_string();
        Ok(session_ini_value(iso, &key)
            .or_else(|| iso.ini.get(&key).cloned())
            .map(PhpValue::from_string)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("set_time_limit", |iso, ctx| {
        let secs = ctx.arg_or_null(0).to_int();
        iso.limits.deadline = (secs > 0)
            .then(|| std::time::Instant::now() + std::time::Duration::from_secs(secs as u64));
        Ok(PhpValue::Bool(true))
    });
    f("compact", compact);
    f("extract", extract);
    f("get_defined_vars", |iso, _| {
        Ok(PhpValue::from_array(iso.current_vars_array()))
    });
    f("spl_object_id", |iso, ctx| match ctx.arg_or_null(0) {
        PhpValue::Object(id) => Ok(PhpValue::Int(object_handle(id))),
        _ => Err(iso.throw_error(
            "TypeError",
            "spl_object_id(): Argument #1 ($object) must be of type object",
        )),
    });
    f("spl_object_hash", |iso, ctx| match ctx.arg_or_null(0) {
        PhpValue::Object(id) => Ok(PhpValue::from_string(format!("{:032x}", object_handle(id)))),
        _ => Err(iso.throw_error(
            "TypeError",
            "spl_object_hash(): Argument #1 ($object) must be of type object",
        )),
    });
    f("iterator_to_array", |iso, ctx| {
        let preserve = ctx.arg(1).map(PhpValue::is_truthy).unwrap_or(true);
        let items = iso.iterate_to_vec(ctx.arg_or_null(0))?;
        let mut arr = PhpArray::new();
        for (k, v) in items {
            if preserve {
                arr.insert(ArrayKey::from_value(&k), v);
            } else {
                arr.push(v);
            }
        }
        Ok(PhpValue::from_array(arr))
    });
    f("iterator_count", |iso, ctx| {
        Ok(PhpValue::Int(
            iso.iterate_to_vec(ctx.arg_or_null(0))?.len() as i64
        ))
    });
    f("gettype", |_, ctx| {
        Ok(PhpValue::from_string(ctx.arg_or_null(0).gettype_str()))
    });
    f("get_debug_type", |iso, ctx| {
        let v = ctx.arg_or_null(0);
        Ok(PhpValue::from_string(iso.value_type_for_error(&v)))
    });
    f("is_object", |_, ctx| {
        Ok(PhpValue::Bool(matches!(
            ctx.arg_or_null(0),
            PhpValue::Object(_) | PhpValue::Closure(_)
        )))
    });
    f("is_iterable", |iso, ctx| {
        Ok(PhpValue::Bool(match ctx.arg_or_null(0) {
            PhpValue::Array(_) => true,
            PhpValue::Object(id) => {
                let c = iso.object_class_lower(id);
                iso.instance_of(&c, "traversable")
            }
            _ => false,
        }))
    });
    f("is_countable", |iso, ctx| {
        Ok(PhpValue::Bool(match ctx.arg_or_null(0) {
            PhpValue::Array(_) => true,
            PhpValue::Object(id) => {
                let c = iso.object_class_lower(id);
                iso.instance_of(&c, "countable")
            }
            _ => false,
        }))
    });
    f("count", count);
    f("sizeof", count);
    f("assert", php_assert);
    f("assert", php_assert);
    f("var_dump", |iso, ctx| {
        for v in ctx.args.clone() {
            let mut out = Vec::new();
            let mut dump = DumpCtx::new(iso);
            var_dump_with(iso, &mut dump, &v, 0, &mut out);
            dump.into_result(iso, "var_dump")?;
            iso.output.write_bytes(&out);
        }
        Ok(PhpValue::Null)
    });
    f("print_r", |iso, ctx| {
        let v = ctx.arg_or_null(0);
        let mut out = Vec::new();
        print_r_into(iso, &v, 0, &mut out)?;
        if ctx.arg(1).is_some_and(PhpValue::is_truthy) {
            Ok(PhpValue::String(phc_value::PhpString::from_vec(out)))
        } else {
            iso.output.write_bytes(&out);
            Ok(PhpValue::Bool(true))
        }
    });
    f("var_export", |iso, ctx| {
        let v = ctx.arg_or_null(0);
        let mut out = Vec::new();
        let mut dump = DumpCtx::new(iso);
        var_export_with(iso, &mut dump, &v, 0, &mut out);
        for _ in 0..dump.circular {
            iso.warn("var_export does not handle circular references")?;
        }
        dump.into_result(iso, "var_export")?;
        if ctx.arg(1).is_some_and(PhpValue::is_truthy) {
            Ok(PhpValue::String(phc_value::PhpString::from_vec(out)))
        } else {
            iso.output.write_bytes(&out);
            Ok(PhpValue::Null)
        }
    });
    f("ob_start", |iso, ctx| {
        if ctx.arg(0).is_some_and(|v| !v.is_null())
            || ctx.arg(1).is_some_and(|v| v.to_int() != 0)
            || ctx.arg(2).is_some_and(|v| v.to_int() != 112)
        {
            return Ok(PhpValue::Bool(false));
        }
        iso.output.ob_start();
        Ok(PhpValue::Bool(true))
    });
    f("ob_get_clean", |iso, _| {
        Ok(iso
            .output
            .ob_get_clean()
            .map(PhpValue::String)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("ob_get_contents", |iso, _| {
        Ok(iso
            .output
            .ob_get_contents()
            .map(PhpValue::String)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("ob_end_clean", |iso, _| {
        Ok(PhpValue::Bool(iso.output.ob_end_clean()))
    });
    f("ob_end_flush", |iso, _| {
        Ok(PhpValue::Bool(iso.output.ob_end_flush()))
    });
    f("ob_get_flush", |iso, _| {
        let contents = iso.output.ob_get_contents();
        iso.output.ob_end_flush();
        Ok(contents
            .map(PhpValue::String)
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("ob_clean", |iso, _| {
        Ok(PhpValue::Bool(iso.output.ob_clean()))
    });
    f("ob_get_level", |iso, _| {
        Ok(PhpValue::Int(iso.output.ob_get_level() as i64))
    });
    f("ob_get_length", |iso, _| {
        Ok(iso
            .output
            .ob_get_length()
            .map(|l| PhpValue::Int(l as i64))
            .unwrap_or(PhpValue::Bool(false)))
    });
    f("flush", |iso, ctx| {
        if !ctx.is_empty() {
            return Err(iso.throw_error(
                "ArgumentCountError",
                &format!("flush() expects exactly 0 arguments, {} given", ctx.len()),
            ));
        }
        // The transport holds the body until request completion. Commit web
        // headers now, leaving user buffers and their accounting untouched.
        if !iso.is_cli {
            iso.response.headers_sent = true;
        }
        Ok(PhpValue::Null)
    });
    f("ob_flush", |iso, _| {
        Ok(PhpValue::Bool(iso.output.ob_flush()))
    });
    f("ob_get_status", |iso, ctx| {
        let full = ctx.arg(0).is_some_and(PhpValue::is_truthy);
        let mut rows = Vec::new();
        for (level, used) in iso.output.ob_levels() {
            let mut row = PhpArray::new();
            row.insert("name", PhpValue::from_string("default output handler"));
            row.insert("type", PhpValue::Int(0));
            row.insert("flags", PhpValue::Int(112));
            row.insert("level", PhpValue::Int(level as i64));
            row.insert("chunk_size", PhpValue::Int(0));
            row.insert("buffer_size", PhpValue::Int(16384));
            row.insert("buffer_used", PhpValue::Int(used as i64));
            rows.push(PhpValue::from_array(row));
        }
        if full {
            Ok(PhpValue::from_array(PhpArray::from_vec(rows)))
        } else {
            Ok(rows
                .pop()
                .unwrap_or_else(|| PhpValue::from_array(PhpArray::new())))
        }
    });
    f("ob_list_handlers", |iso, _| {
        let n = iso.output.ob_get_level();
        Ok(PhpValue::from_array(PhpArray::from_vec(
            (0..n)
                .map(|_| PhpValue::from_string("default output handler"))
                .collect(),
        )))
    });
}

fn current_call_args(iso: &mut RequestIsolate, name: &str) -> Result<Vec<PhpValue>, VmSignal> {
    if iso.frame().function_name.is_none() {
        return Err(iso.throw_error(
            "Error",
            &format!("{name}() cannot be called from the global scope"),
        ));
    }
    let mut args = iso.frame().args.clone();
    for (i, name) in iso
        .frame()
        .parameters
        .iter()
        .take_while(|p| !p.variadic)
        .map(|p| &p.name)
        .enumerate()
        .take(args.len())
    {
        if let Some(value) = iso.read_var(name) {
            args[i] = value;
        }
    }
    Ok(args)
}

fn declared_types(iso: &RequestIsolate, kind: u8) -> PhpValue {
    let matches = |c: &ClassDef| match kind {
        1 => c.is_interface,
        2 => c.is_trait,
        _ => !c.is_interface && !c.is_trait,
    };
    let mut names: Vec<PhpValue> = iso
        .extensions
        .classes
        .keys()
        .filter_map(|k| iso.class_def(k))
        .chain(iso.classes.values())
        .filter(|c| matches(c))
        .map(|c| PhpValue::from_string(&c.name))
        .collect();
    for (alias, original) in &iso.class_aliases {
        if iso.class_def(original).is_some_and(matches) {
            names.push(PhpValue::from_string(alias));
        }
    }
    PhpValue::from_array(PhpArray::from_vec(names))
}

// ----- classes -----

fn register_classes(reg: &mut ExtensionRegistry) {
    for iface in [
        "Traversable",
        "Stringable",
        "Countable",
        "ArrayAccess",
        "JsonSerializable",
        "Serializable",
        "UnitEnum",
    ] {
        reg.register_class(ClassDef::interface(iface));
    }
    reg.register_class(ClassDef::interface("Throwable").with_interface("Stringable"));
    reg.register_class(ClassDef::interface("Iterator").with_interface("Traversable"));
    reg.register_class(ClassDef::interface("IteratorAggregate").with_interface("Traversable"));
    crate::language::register_language_classes(reg);
    crate::reflection::register(reg);
    crate::fiber::register(reg);
    crate::weak::register(reg);
    reg.register_class(ClassDef::new("stdClass"));

    for base in ["Exception", "Error"] {
        let mut c = ClassDef::new(base).with_interface("Throwable");
        c.add_native_method("__construct", exception_construct);
        c.add_native_method("getMessage", |iso, this, _| Ok(prop(iso, this, "message")));
        c.add_native_method("getCode", |iso, this, _| Ok(prop(iso, this, "code")));
        c.add_native_method("getPrevious", |iso, this, _| {
            Ok(prop(iso, this, "previous"))
        });
        c.add_native_method("getFile", |iso, this, _| Ok(prop(iso, this, "file")));
        c.add_native_method("getLine", |iso, this, _| Ok(prop(iso, this, "line")));
        c.add_native_method("getTrace", |iso, this, _| Ok(prop(iso, this, "trace")));
        c.add_native_method("getTraceAsString", |iso, this, _| {
            Ok(PhpValue::from_string(exception_trace_string(iso, this)))
        });
        c.add_native_method("__toString", |iso, this, _| {
            let Some(id) = this else {
                return Ok(PhpValue::from_string(""));
            };
            Ok(PhpValue::from_string(format!(
                "{}\nStack trace:\n{}",
                iso.describe_exception(id),
                exception_trace_string(iso, this)
            )))
        });
        reg.register_class(c);
    }

    let mut error_exception = ClassDef::new("ErrorException").with_parent("Exception");
    error_exception.add_native_method("__construct", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.set_prop(
            id,
            "message",
            PhpValue::from_string(
                ctx.arg_named(0, "message")
                    .map(PhpValue::to_php_string)
                    .unwrap_or_default(),
            ),
        );
        iso.set_prop(
            id,
            "code",
            PhpValue::Int(ctx.arg_named(1, "code").map(PhpValue::to_int).unwrap_or(0)),
        );
        iso.set_prop(
            id,
            "severity",
            PhpValue::Int(
                ctx.arg_named(2, "severity")
                    .map(PhpValue::to_int)
                    .unwrap_or(1),
            ),
        );
        if let Some(file) = ctx
            .arg_named(3, "filename")
            .filter(|v| !v.is_null())
            .cloned()
        {
            iso.set_prop(id, "file", file);
        }
        if let Some(line) = ctx.arg_named(4, "line").filter(|v| !v.is_null()).cloned() {
            iso.set_prop(id, "line", line);
        }
        iso.set_prop(
            id,
            "previous",
            ctx.arg_named(5, "previous").cloned().unwrap_or_default(),
        );
        Ok(PhpValue::Null)
    });
    error_exception.add_native_method("getSeverity", |iso, this, _| {
        Ok(prop(iso, this, "severity"))
    });
    reg.register_class(error_exception);

    let hierarchy: &[(&str, &str)] = &[
        ("TypeError", "Error"),
        ("ValueError", "Error"),
        ("ArithmeticError", "Error"),
        ("DivisionByZeroError", "ArithmeticError"),
        ("ArgumentCountError", "TypeError"),
        ("UnhandledMatchError", "Error"),
        ("AssertionError", "Error"),
        ("CompileError", "Error"),
        ("ParseError", "CompileError"),
        ("RuntimeException", "Exception"),
        ("LogicException", "Exception"),
        ("InvalidArgumentException", "LogicException"),
        ("DomainException", "LogicException"),
        ("LengthException", "LogicException"),
        ("OutOfRangeException", "LogicException"),
        ("BadFunctionCallException", "LogicException"),
        ("BadMethodCallException", "BadFunctionCallException"),
        ("OutOfBoundsException", "RuntimeException"),
        ("RangeException", "RuntimeException"),
        ("OverflowException", "RuntimeException"),
        ("UnderflowException", "RuntimeException"),
        ("UnexpectedValueException", "RuntimeException"),
        ("JsonException", "Exception"),
    ];
    for (name, parent) in hierarchy {
        reg.register_class(ClassDef::new(*name).with_parent(*parent));
    }

    let mut closure = ClassDef::new("Closure");
    closure.is_final = true;
    closure.add_static_native_method("fromCallable", |iso, _, ctx| {
        let target = ctx.arg_or_null(0);
        if let PhpValue::Closure(_) = target {
            return Ok(target);
        }
        if !iso.prepare_callable(&target)? {
            return Err(iso.throw_error("TypeError", "Failed to create closure from callable"));
        }
        let c = crate::arena::PhpClosure {
            yields: false,
            returns_reference: false,
            params: std::sync::Arc::new(Vec::new()),
            captured: Default::default(),
            return_type: None,
            body: std::sync::Arc::new(Vec::new()),
            bound_this: None,
            bound_class: None,
            static_class: None,
            ctx: iso.current_ctx(),
            target: Some(target),
        };
        Ok(PhpValue::Closure(iso.closures.insert(c)))
    });
    closure.add_static_native_method("bind", |iso, _, ctx| {
        let PhpValue::Closure(cid) = ctx.arg_or_null(0) else {
            return Err(iso.throw_error(
                "TypeError",
                "Closure::bind(): Argument #1 ($closure) must be of type Closure",
            ));
        };
        let new_this = match ctx.arg_or_null(1) {
            PhpValue::Object(id) => Some(id),
            _ => None,
        };
        let scope = match ctx.arg(2) {
            Some(PhpValue::Object(id)) => iso.arena.get(*id).map(|o| o.class_name.clone()),
            Some(PhpValue::String(s)) => {
                Some(s.to_utf8_lossy().trim_start_matches('\\').to_string())
            }
            _ => None,
        };
        Ok(iso
            .rebind_closure(cid, new_this, scope)
            .map(PhpValue::Closure)
            .unwrap_or_default())
    });
    reg.register_class(closure);
}

fn prop(iso: &RequestIsolate, this: Option<ObjectId>, name: &str) -> PhpValue {
    this.map(|id| iso.get_prop(id, name)).unwrap_or_default()
}

fn exception_trace_string(iso: &RequestIsolate, this: Option<ObjectId>) -> String {
    let mut lines = Vec::new();
    if let PhpValue::Array(trace) = prop(iso, this, "trace") {
        for (index, value) in trace.values().enumerate() {
            if let PhpValue::Array(entry) = value {
                let text = |key: &str| {
                    entry
                        .get_str(key)
                        .map(PhpValue::to_php_string)
                        .unwrap_or_default()
                };
                lines.push(format!(
                    "#{index} {}({}): {}{}{}()",
                    text("file"),
                    text("line"),
                    text("class"),
                    text("type"),
                    text("function")
                ));
            }
        }
    }
    lines.push(format!("#{} {{main}}", lines.len()));
    lines.join("\n")
}

fn exception_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if let Some(m) = ctx.arg_named(0, "message") {
        let s = iso.to_str(&m.clone())?;
        iso.set_prop(id, "message", PhpValue::from_string(s));
    }
    if let Some(c) = ctx.arg_named(1, "code") {
        iso.set_prop(id, "code", PhpValue::Int(c.to_int()));
    }
    if let Some(p) = ctx.arg_named(2, "previous") {
        iso.set_prop(id, "previous", p.clone());
    }
    Ok(PhpValue::Null)
}

// ----- functions -----

fn function_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    Ok(PhpValue::Bool(iso.function_exists(&name)))
}

fn class_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let autoload = ctx.arg(1).map(PhpValue::is_truthy).unwrap_or(true);
    let lower = iso.canonical_class_key(&name.trim_start_matches('\\').to_ascii_lowercase());
    if iso.class_def(&lower).is_some() {
        return Ok(PhpValue::Bool(true));
    }
    if autoload {
        return Ok(PhpValue::Bool(iso.ensure_class(&name)?.is_some()));
    }
    Ok(PhpValue::Bool(false))
}

fn enum_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let autoload = ctx.arg(1).map(PhpValue::is_truthy).unwrap_or(true);
    if autoload {
        let _ = iso.ensure_class(&name);
    }
    let lower = iso.canonical_class_key(&name.trim_start_matches('\\').to_ascii_lowercase());
    Ok(PhpValue::Bool(
        iso.class_def(&lower).is_some_and(|c| c.is_enum),
    ))
}

fn class_alias(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let original = ctx.arg_or_null(0).to_php_string();
    let alias = ctx.arg_or_null(1).to_php_string();
    iso.alias_class(&original, &alias).map(PhpValue::Bool)
}

fn class_of_arg(iso: &mut RequestIsolate, v: &PhpValue) -> Result<Option<String>, VmSignal> {
    Ok(match v {
        PhpValue::Object(id) => Some(iso.object_class_lower(*id)),
        PhpValue::Closure(_) => Some("closure".into()),
        PhpValue::String(s) => iso.ensure_class(&s.to_utf8_lossy())?,
        _ => None,
    })
}

fn method_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let target = ctx.arg_or_null(0);
    let method = ctx.arg_or_null(1).to_php_string().to_ascii_lowercase();
    let Some(class) = class_of_arg(iso, &target)? else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Bool(iso.find_method(&class, &method).is_some()))
}

fn property_exists(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let target = ctx.arg_or_null(0);
    let prop = ctx.arg_or_null(1).to_php_string();
    if let PhpValue::Object(id) = target
        && iso.arena.get(id).is_some_and(|o| o.has_property(&prop))
    {
        return Ok(PhpValue::Bool(true));
    }
    let Some(mut class) = class_of_arg(iso, &target)? else {
        return Ok(PhpValue::Bool(false));
    };
    while let Some(def) = iso.class_def(&class) {
        if def.properties.contains_key(&prop) || def.static_properties.contains_key(&prop) {
            return Ok(PhpValue::Bool(true));
        }
        match &def.parent {
            Some(p) => class = p.to_ascii_lowercase(),
            None => break,
        }
    }
    Ok(PhpValue::Bool(false))
}

fn is_callable(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let v = ctx.arg_or_null(0);
    Ok(PhpValue::Bool(iso.prepare_callable(&v)?))
}

fn call_user_func(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let callable = ctx.arg_or_null(0);
    let args: Vec<PhpValue> = ctx.args.iter().skip(1).cloned().collect();
    let named = std::mem::take(&mut ctx.named_args);
    let result = ctx.invoke(callable, args, |_, _, answer| answer.map(|(v, _)| v));
    ctx.pending.as_mut().unwrap().named = named;
    result
}

fn call_user_func_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let callable = ctx.arg_or_null(0);
    let mut positional = Vec::new();
    let mut named = indexmap::IndexMap::new();
    let mut paths = Vec::new();
    if let PhpValue::Array(a) = ctx.arg_or_null(1) {
        let has_refs = a.reference_slots().next().is_some();
        for (k, v) in a.iter() {
            if has_refs {
                // Keep ordinary arguments in their positions for variadic by-ref
                // callbacks, without making them aliases of the caller's array.
                let id = a
                    .reference(&k)
                    .unwrap_or_else(|| iso.refs.insert(v.clone()));
                paths.push(crate::references::ArgumentPath {
                    position: matches!(k, ArrayKey::Int(_)).then_some(positional.len()),
                    name: match &k {
                        ArrayKey::Str(name) => Some(name.to_string()),
                        _ => None,
                    },
                    path: Some(crate::eval::LPath {
                        base: crate::eval::LBase::Reference(id),
                        dims: vec![],
                    }),
                });
            }
            match k {
                ArrayKey::Int(_) => positional.push(v.clone()),
                ArrayKey::Str(s) => {
                    named.insert(s.to_string(), v.clone());
                }
            }
        }
    }
    let provided_paths = paths.clone();
    let result = ctx.invoke(callable, positional, move |iso, _, answer| {
        let (value, writeback) = answer?;
        for provided in provided_paths {
            if let Some(updated) = provided.position.and_then(|i| writeback.get(&i))
                && let Some(path) = provided.path
            {
                iso.write_path(&path, updated.clone())?;
            }
        }
        Ok(value)
    });
    let request = ctx.pending.as_mut().unwrap();
    request.paths = paths;
    request.named = named;
    result
}

fn spl_autoload_register(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let loader = ctx.arg_or_null(0);
    if loader.is_null() {
        return Ok(PhpValue::Bool(true));
    }
    let prepend = ctx.arg(2).is_some_and(PhpValue::is_truthy);
    if prepend {
        iso.autoloaders.insert(0, loader);
    } else {
        iso.autoloaders.push(loader);
    }
    Ok(PhpValue::Bool(true))
}

fn define(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let name = name.trim_start_matches('\\').to_string();
    if iso.constants.contains_key(&name) || iso.extensions.constants.contains_key(&name) {
        iso.warn(&format!("Constant {name} already defined"))?;
        return Ok(PhpValue::Bool(false));
    }
    iso.constants.insert(name, ctx.arg_or_null(1));
    Ok(PhpValue::Bool(true))
}

fn defined(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    if let Some((class, constant)) = name.split_once("::") {
        let key = if matches!(
            class.to_ascii_lowercase().as_str(),
            "self" | "static" | "parent"
        ) {
            iso.resolve_class_name_to_lower(class)?
        } else {
            let Some(key) = iso.ensure_class(class.trim_start_matches('\\'))? else {
                return Ok(PhpValue::Bool(false));
            };
            key
        };
        return Ok(PhpValue::Bool(
            iso.find_class_constant(&key, constant)?.is_some(),
        ));
    }
    let name = name.trim_start_matches('\\');
    Ok(PhpValue::Bool(
        iso.constants.contains_key(name) || iso.extensions.constants.contains_key(name),
    ))
}

fn constant(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    if let Some((class, cname)) = name.split_once("::") {
        let lower = if matches!(
            class.to_ascii_lowercase().as_str(),
            "self" | "static" | "parent"
        ) {
            iso.resolve_class_name_to_lower(class)?
        } else {
            iso.resolve_class_name_to_lower(&format!("\\{}", class.trim_start_matches('\\')))?
        };
        return iso.class_constant(&lower, cname);
    }
    let name = name.trim_start_matches('\\');
    if let Some(v) = iso.constants.get(name).cloned().or_else(|| {
        iso.extensions
            .constants
            .get(name)
            .map(phc_value::FrozenValue::to_php_value)
    }) {
        return Ok(v);
    }
    Err(iso.throw_error("Error", &format!("Undefined constant \"{name}\"")))
}

fn get_class(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    match ctx.arg(0) {
        Some(PhpValue::Object(id)) => Ok(PhpValue::from_string(
            iso.arena
                .get(*id)
                .map(|o| o.class_name.clone())
                .unwrap_or_default(),
        )),
        Some(PhpValue::Closure(_)) => Ok(PhpValue::from_string("Closure")),
        None => Ok(iso
            .frame()
            .class
            .clone()
            .map(PhpValue::from_string)
            .unwrap_or(PhpValue::Bool(false))),
        Some(other) => {
            let tn = other.type_name();
            Err(iso.throw_error(
                "TypeError",
                &format!("get_class(): Argument #1 ($object) must be of type object, {tn} given"),
            ))
        }
    }
}

fn get_parent_class(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let class = match ctx.arg(0) {
        Some(v) => class_of_arg(iso, &v.clone())?,
        None => iso.frame().class.clone().map(|c| c.to_ascii_lowercase()),
    };
    Ok(class
        .and_then(|c| iso.class_def(&c))
        .and_then(|d| d.parent.clone())
        .map(PhpValue::from_string)
        .unwrap_or(PhpValue::Bool(false)))
}

fn session_ini_value(iso: &RequestIsolate, key: &str) -> Option<String> {
    let cookie = &iso.session.cookie_params;
    Some(match key {
        "session.name" => iso.session.name.clone(),
        "session.save_path" => iso.session.save_path.display().to_string(),
        "session.cookie_lifetime" => cookie.lifetime.to_string(),
        "session.cookie_path" => cookie.path.clone(),
        "session.cookie_domain" => cookie.domain.clone(),
        "session.cookie_secure" => if cookie.secure { "1" } else { "0" }.into(),
        "session.cookie_httponly" => if cookie.httponly { "1" } else { "0" }.into(),
        "session.cookie_samesite" => cookie.samesite.clone(),
        _ => return None,
    })
}

fn get_class_vars(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let Some(mut class) = iso.ensure_class(&name)? else {
        return Err(iso.throw_error(
            "TypeError",
            "get_class_vars(): class must be a valid class name",
        ));
    };
    let mut chain = Vec::new();
    while let Some(definition) = iso.class_def(&class) {
        if chain.len() >= 128 {
            break;
        }
        chain.push(definition.clone());
        let Some(parent) = &definition.parent else {
            break;
        };
        class = parent.to_ascii_lowercase();
    }
    let mut result = PhpArray::new();
    for definition in chain.into_iter().rev() {
        for (name, property) in &definition.properties {
            if !iso.property_visible(&definition.name.to_ascii_lowercase(), property.visibility) {
                continue;
            }
            let value = match &property.default {
                Some(expression) => iso.eval_in_class_context(
                    expression,
                    &definition.name,
                    definition
                        .property_contexts
                        .get(name)
                        .unwrap_or(&definition.ctx),
                )?,
                None => PhpValue::Null,
            };
            result.insert(name.as_str(), value);
        }
    }
    Ok(PhpValue::from_array(result))
}

fn get_object_vars(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let PhpValue::Object(id) = ctx.arg_or_null(0) else {
        return Ok(PhpValue::Null);
    };
    let arr = iso.property_array(id, false);
    Ok(PhpValue::from_array(arr))
}

fn get_class_methods(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let target = ctx.arg_or_null(0);
    let Some(mut class) = class_of_arg(iso, &target)? else {
        return Ok(PhpValue::empty_array());
    };
    let mut names = PhpArray::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(def) = iso.class_def(&class) {
        for m in def.methods.values() {
            if seen.insert(m.decl.name.to_ascii_lowercase()) {
                names.push(PhpValue::from_string(&m.decl.name));
            }
        }
        for k in def.native_methods.keys() {
            if seen.insert(k.clone()) {
                names.push(PhpValue::from_string(k));
            }
        }
        match &def.parent {
            Some(p) => class = p.to_ascii_lowercase(),
            None => break,
        }
    }
    Ok(PhpValue::from_array(names))
}

fn is_a(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let v = ctx.arg_or_null(0);
    let target = ctx
        .arg_or_null(1)
        .to_php_string()
        .trim_start_matches('\\')
        .to_ascii_lowercase();
    let allow_string = ctx.arg(2).is_some_and(PhpValue::is_truthy);
    let class = match &v {
        PhpValue::Object(id) => Some(iso.object_class_lower(*id)),
        PhpValue::String(_) if allow_string => class_of_arg(iso, &v)?,
        _ => None,
    };
    Ok(PhpValue::Bool(
        class.is_some_and(|c| iso.instance_of(&c, &target)),
    ))
}

fn is_subclass_of(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let v = ctx.arg_or_null(0);
    let target = ctx
        .arg_or_null(1)
        .to_php_string()
        .trim_start_matches('\\')
        .to_ascii_lowercase();
    let Some(class) = class_of_arg(iso, &v)? else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Bool(
        class != target && iso.instance_of(&class, &target),
    ))
}

fn set_error_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let previous = iso.error_handlers.last().cloned().unwrap_or_default();
    iso.error_handlers.push(ctx.arg_or_null(0));
    Ok(previous)
}

fn set_exception_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let previous = iso.exception_handlers.last().cloned().unwrap_or_default();
    iso.exception_handlers.push(ctx.arg_or_null(0));
    Ok(previous)
}

fn trigger_error(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let msg = ctx.arg_or_null(0).to_php_string();
    let level = ctx.arg(1).map(PhpValue::to_int).unwrap_or(E_USER_NOTICE);
    if !matches!(
        level,
        E_USER_ERROR | E_USER_WARNING | E_USER_NOTICE | E_USER_DEPRECATED
    ) {
        return Err(iso.throw_error(
            "ValueError",
            "trigger_error(): Argument #2 ($error_level) must be one of E_USER_ERROR, E_USER_WARNING, E_USER_NOTICE, or E_USER_DEPRECATED",
        ));
    }
    let value = iso.raise_native(level, &msg, ctx, PhpValue::Bool(true))?;
    if level == E_USER_ERROR && ctx.pending.is_none() {
        return Err(VmSignal::Exit(255));
    }
    Ok(value)
}

fn compact(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    fn collect(iso: &mut RequestIsolate, v: &PhpValue, out: &mut PhpArray) -> Result<(), VmSignal> {
        match v {
            PhpValue::Array(a) => {
                for (_, item) in a.iter() {
                    collect(iso, item, out)?;
                }
            }
            other => {
                let name = other.to_php_string();
                match iso.read_var(&name) {
                    Some(val) => out.insert(name.as_str(), val),
                    None => iso.warn(&format!("compact(): Undefined variable ${name}"))?,
                }
            }
        }
        Ok(())
    }
    let mut out = PhpArray::new();
    for v in ctx.args.clone() {
        collect(iso, &v, &mut out)?;
    }
    Ok(PhpValue::from_array(out))
}

const EXTR_OVERWRITE: i64 = 0;
const EXTR_SKIP: i64 = 1;

fn extract(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let PhpValue::Array(arr) = ctx.arg_or_null(0) else {
        return Err(iso.throw_error(
            "TypeError",
            "extract(): Argument #1 ($array) must be of type array",
        ));
    };
    let flags = ctx.arg(1).map(PhpValue::to_int).unwrap_or(EXTR_OVERWRITE);
    let mut count = 0;
    for (k, v) in arr.iter() {
        let ArrayKey::Str(name) = k else { continue };
        let Some(name) = name.as_str() else { continue };
        if name.is_empty()
            || name == "this"
            || !name
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        if flags & 0xff == EXTR_SKIP && iso.read_var(name).is_some() {
            continue;
        }
        iso.write_path(
            &crate::eval::LPath {
                base: crate::eval::LBase::Var(name.to_string()),
                dims: vec![],
            },
            v.clone(),
        )?;
        count += 1;
    }
    Ok(PhpValue::Int(count))
}

fn php_assert(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    if ctx.arg_or_null(0).is_truthy() {
        return Ok(PhpValue::Bool(true));
    }
    if let Some(PhpValue::Object(id)) = ctx.arg(1).cloned() {
        return Err(VmSignal::Throw(id));
    }
    let desc = match ctx.arg(1) {
        None | Some(PhpValue::Null) => "assert(): Assertion failed".to_string(),
        Some(v) => iso.to_str(v)?,
    };
    Err(iso.throw_error("AssertionError", &desc))
}

fn count(iso: &mut RequestIsolate, ctx: &mut CallContext) -> R {
    let recursive = ctx.arg(1).map(PhpValue::to_int).unwrap_or(0) == 1;
    match ctx.arg_or_null(0) {
        PhpValue::Array(a) => {
            if recursive {
                let mut total = 0i64;
                let mut pending: Vec<&PhpArray> = vec![&a];
                while let Some(arr) = pending.pop() {
                    for v in arr.values() {
                        total += 1;
                        if let PhpValue::Array(inner) = v {
                            pending.push(inner);
                        }
                    }
                }
                Ok(PhpValue::Int(total))
            } else {
                Ok(PhpValue::Int(a.len() as i64))
            }
        }
        PhpValue::Object(id) => {
            let class = iso.object_class_lower(id);
            if iso.instance_of(&class, "countable") {
                let v = iso.call_method(id, "count", vec![])?;
                return Ok(PhpValue::Int(v.to_int()));
            }
            let cname = iso.class_display_name(&class);
            Err(iso.throw_error(
                "TypeError",
                &format!(
                    "count(): Argument #1 ($value) must be of type Countable|array, {cname} given"
                ),
            ))
        }
        other => {
            let tn = other.type_name();
            Err(iso.throw_error(
                "TypeError",
                &format!(
                    "count(): Argument #1 ($value) must be of type Countable|array, {tn} given"
                ),
            ))
        }
    }
}

// ----- dumpers -----

pub fn format_float_repr(f: f64) -> String {
    phc_value::php_float_repr(f)
}

/// State shared by the recursive dumpers: objects currently being printed (PHP's
/// `*RECURSION*` detection) and an output/stack budget, so a hostile structure ends in a PHP
/// fatal error rather than a host stack overflow or unbounded allocation.
pub struct DumpCtx {
    seen: Vec<ObjectId>,
    budget: usize,
    pub overflow: bool,
    pub circular: usize,
}

impl DumpCtx {
    pub fn new(iso: &RequestIsolate) -> Self {
        let budget = if iso.limits.max_memory_bytes > 0 {
            iso.limits.max_memory_bytes
        } else {
            usize::MAX
        };
        Self {
            seen: Vec::new(),
            budget,
            overflow: false,
            circular: 0,
        }
    }

    fn stop(&mut self, iso: &RequestIsolate, out: &[u8]) -> bool {
        if !self.overflow && (out.len() > self.budget || iso.limits.stack_exhausted()) {
            self.overflow = true;
        }
        self.overflow
    }

    pub fn into_result(self, iso: &RequestIsolate, func: &str) -> Result<(), VmSignal> {
        if self.overflow {
            return Err(iso.fatal(format!(
                "{func}(): output exceeds the memory limit of {} bytes or nesting is too deep",
                self.budget
            )));
        }
        Ok(())
    }
}

pub fn var_dump_into(iso: &RequestIsolate, v: &PhpValue, indent: usize, out: &mut Vec<u8>) {
    let mut ctx = DumpCtx::new(iso);
    var_dump_with(iso, &mut ctx, v, indent, out);
}

pub fn var_dump_with(
    iso: &RequestIsolate,
    ctx: &mut DumpCtx,
    v: &PhpValue,
    indent: usize,
    out: &mut Vec<u8>,
) {
    if ctx.stop(iso, out) {
        return;
    }
    let pad = " ".repeat(indent);
    match v {
        PhpValue::Null => {
            let _ = writeln!(out, "{pad}NULL");
        }
        PhpValue::Bool(b) => {
            let _ = writeln!(out, "{pad}bool({b})");
        }
        PhpValue::Int(i) => {
            let _ = writeln!(out, "{pad}int({i})");
        }
        PhpValue::Float(f) => {
            let _ = writeln!(out, "{pad}float({})", format_float_repr(*f));
        }
        PhpValue::String(s) => {
            let _ = write!(out, "{pad}string({}) \"", s.len());
            out.extend_from_slice(s.as_bytes());
            out.extend_from_slice(b"\"\n");
        }
        PhpValue::Array(a) => {
            let _ = writeln!(out, "{pad}array({}) {{", a.len());
            for (k, item) in a.iter() {
                if ctx.overflow {
                    return;
                }
                match k {
                    ArrayKey::Int(i) => {
                        let _ = writeln!(out, "{pad}  [{i}]=>");
                    }
                    ArrayKey::Str(s) => {
                        let _ = write!(out, "{pad}  [\"");
                        out.extend_from_slice(s.as_bytes());
                        out.extend_from_slice(b"\"]=>\n");
                    }
                }
                var_dump_with(iso, ctx, item, indent + 2, out);
            }
            let _ = writeln!(out, "{pad}}}");
        }
        PhpValue::Object(id) => {
            let Some(o) = iso.arena.get(*id) else {
                let _ = writeln!(out, "{pad}NULL");
                return;
            };
            if ctx.seen.contains(id) {
                let _ = writeln!(out, "{pad}*RECURSION*");
                return;
            }
            let _ = writeln!(
                out,
                "{pad}object({})#{} ({}) {{",
                o.class_name,
                object_handle(*id),
                o.debug_keys().filter(|(_, ty)| ty.is_none()).count()
            );
            ctx.seen.push(*id);
            for (key, uninit) in o.debug_keys() {
                if ctx.overflow {
                    break;
                }
                let k = iso.debug_property_name(*id, key, true);
                let _ = writeln!(out, "{pad}  [{k}]=>");
                if let Some(ty) = uninit {
                    let _ = writeln!(out, "{pad}  uninitialized({ty})");
                } else {
                    let start = out.len();
                    var_dump_with(
                        iso,
                        ctx,
                        &iso.stored_property_value(*id, key),
                        indent + 2,
                        out,
                    );
                    if o.reference(key).is_some() && out.len() > start + indent + 2 {
                        out.insert(start + indent + 2, b'&');
                    }
                }
            }
            ctx.seen.pop();
            let _ = writeln!(out, "{pad}}}");
        }
        PhpValue::Closure(_) => {
            let _ = writeln!(out, "{pad}object(Closure)#0 (0) {{\n{pad}}}");
        }
        PhpValue::Resource(_) => {
            let _ = writeln!(out, "{pad}resource");
        }
    }
}

pub fn print_r_into(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    indent: usize,
    out: &mut Vec<u8>,
) -> Result<(), VmSignal> {
    let mut ctx = DumpCtx::new(iso);
    print_r_with(iso, &mut ctx, v, indent, out)?;
    ctx.into_result(iso, "print_r")
}

pub fn print_r_with(
    iso: &mut RequestIsolate,
    ctx: &mut DumpCtx,
    v: &PhpValue,
    indent: usize,
    out: &mut Vec<u8>,
) -> Result<(), VmSignal> {
    if ctx.stop(iso, out) {
        return Ok(());
    }
    let pad = " ".repeat(indent);
    match v {
        PhpValue::Array(a) => {
            out.extend_from_slice(b"Array\n");
            let _ = writeln!(out, "{pad}(");
            for (k, item) in a.iter() {
                if ctx.overflow {
                    return Ok(());
                }
                let _ = write!(out, "{pad}    [");
                match k {
                    ArrayKey::Str(s) => out.extend_from_slice(s.as_bytes()),
                    ArrayKey::Int(i) => {
                        let _ = write!(out, "{i}");
                    }
                }
                out.extend_from_slice(b"] => ");
                print_r_with(iso, ctx, item, indent + 8, out)?;
                out.push(b'\n');
            }
            let _ = writeln!(out, "{pad})");
        }
        PhpValue::Object(id) => {
            let (name, props) = match iso.arena.get(*id) {
                Some(o) => (
                    o.class_name.clone(),
                    o.debug_keys()
                        .filter(|(_, ty)| ty.is_none())
                        .map(|(k, _)| {
                            (
                                iso.debug_property_name(*id, k, false),
                                iso.stored_property_value(*id, k),
                            )
                        })
                        .collect::<Vec<_>>(),
                ),
                None => (String::from("stdClass"), Vec::new()),
            };
            if ctx.seen.contains(id) {
                let _ = write!(out, "{name} Object\n *RECURSION*");
                return Ok(());
            }
            let _ = writeln!(out, "{name} Object");
            let _ = writeln!(out, "{pad}(");
            ctx.seen.push(*id);
            for (k, item) in props {
                if ctx.overflow {
                    break;
                }
                let _ = write!(out, "{pad}    [{k}] => ");
                print_r_with(iso, ctx, &item, indent + 8, out)?;
                out.push(b'\n');
            }
            ctx.seen.pop();
            let _ = writeln!(out, "{pad})");
        }
        PhpValue::Closure(_) => out.extend_from_slice(b"Closure Object\n(\n)\n"),
        other => out.extend_from_slice(iso.to_bytes_string(other)?.as_bytes()),
    }
    Ok(())
}

pub fn var_export_into(iso: &RequestIsolate, v: &PhpValue, indent: usize, out: &mut Vec<u8>) {
    let mut ctx = DumpCtx::new(iso);
    var_export_with(iso, &mut ctx, v, indent, out);
}

fn export_str(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'\'');
    for &b in s {
        match b {
            b'\'' | b'\\' => {
                out.push(b'\\');
                out.push(b);
            }
            0 => out.extend_from_slice(b"' . \"\\0\" . '"),
            _ => out.push(b),
        }
    }
    out.push(b'\'');
}

pub fn var_export_with(
    iso: &RequestIsolate,
    ctx: &mut DumpCtx,
    v: &PhpValue,
    indent: usize,
    out: &mut Vec<u8>,
) {
    if ctx.stop(iso, out) {
        return;
    }
    let pad = " ".repeat(indent);
    match v {
        PhpValue::Null => out.extend_from_slice(b"NULL"),
        PhpValue::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        PhpValue::Int(i) => out.extend_from_slice(i.to_string().as_bytes()),
        PhpValue::Float(f) => {
            let s = phc_value::php_float_repr(*f);
            if f.is_finite() && !s.contains(['.', 'E']) {
                let _ = write!(out, "{s}.0");
            } else {
                out.extend_from_slice(s.as_bytes());
            }
        }
        PhpValue::String(s) => export_str(out, s.as_bytes()),
        PhpValue::Array(a) => {
            out.extend_from_slice(b"array (\n");
            for (k, item) in a.iter() {
                if ctx.overflow {
                    return;
                }
                match k {
                    ArrayKey::Int(i) => {
                        let _ = write!(out, "{pad}  {i} => ");
                    }
                    ArrayKey::Str(s) => {
                        let _ = write!(out, "{pad}  ");
                        export_str(out, s.as_bytes());
                        out.extend_from_slice(b" => ");
                    }
                }
                if matches!(item, PhpValue::Array(_))
                    || matches!(item, PhpValue::Object(id) if !ctx.seen.contains(id))
                {
                    let _ = write!(out, "\n{pad}  ");
                }
                var_export_with(iso, ctx, item, indent + 2, out);
                out.extend_from_slice(b",\n");
            }
            let _ = write!(out, "{pad})");
        }
        PhpValue::Object(id) => {
            if ctx.seen.contains(id) {
                ctx.circular += 1;
                out.extend_from_slice(b"NULL");
                return;
            }
            let Some(o) = iso.arena.get(*id) else {
                out.extend_from_slice(b"NULL");
                return;
            };
            if o.class_name.eq_ignore_ascii_case("stdClass") {
                out.extend_from_slice(b"(object) array(\n");
            } else {
                let _ = writeln!(out, "\\{}::__set_state(array(", o.class_name);
            }
            ctx.seen.push(*id);
            for (k, ref item) in iso.iter_properties(*id) {
                if ctx.overflow {
                    break;
                }
                let _ = write!(out, "{pad}   ");
                export_str(out, k.as_bytes());
                out.extend_from_slice(b" => ");
                if matches!(item, PhpValue::Array(_))
                    || matches!(item, PhpValue::Object(i) if !ctx.seen.contains(i))
                {
                    let _ = write!(out, "\n{pad}  ");
                }
                var_export_with(iso, ctx, item, indent + 2, out);
                out.extend_from_slice(b",\n");
            }
            ctx.seen.pop();
            if o.class_name.eq_ignore_ascii_case("stdClass") {
                let _ = write!(out, "{pad})");
            } else {
                let _ = write!(out, "{pad}))");
            }
        }
        PhpValue::Closure(_) => out.extend_from_slice(b"\\Closure::__set_state(array(\n))"),
        PhpValue::Resource(_) => out.extend_from_slice(b"NULL"),
    }
}

/// Creates a plain object of a registered class (used by extensions for result rows, etc.).
pub fn new_plain_object(iso: &mut RequestIsolate, class: &str) -> ObjectId {
    iso.arena.insert(PhpObject::new(class))
}
