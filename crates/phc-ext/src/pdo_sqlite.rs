//! Safe reentrant PHP dispatch for SQLite scalar functions and collations.
//! The connection is detached while SQL executes. Callbacks temporarily own the
//! isolate on the same dedicated PHP thread; no borrowed VM pointer crosses FFI.
use super::*;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
pub(super) struct CallbackState {
    isolate: Mutex<Option<Box<RequestIsolate>>>,
    error: Mutex<Option<VmSignal>>,
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
impl CallbackState {
    fn invoke(
        &self,
        callback: &PhpValue,
        args: Vec<PhpValue>,
    ) -> Result<PhpValue, rusqlite::Error> {
        let failed = || {
            rusqlite::Error::UserFunctionError(Box::new(std::io::Error::other(
                "PHP SQLite callback failed",
            )))
        };
        if lock(&self.error).is_some() {
            return Err(failed());
        }
        let mut holder = lock(&self.isolate);
        let Some(iso) = holder.as_mut() else {
            return Err(failed());
        };
        match iso.call_callable(callback, args) {
            Ok(value) => {
                if let Err(error) = iso.check_budget(match &value {
                    PhpValue::String(s) => s.len(),
                    _ => 0,
                }) {
                    *lock(&self.error) = Some(error);
                    Err(failed())
                } else {
                    Ok(value)
                }
            }
            Err(error) => {
                *lock(&self.error) = Some(error);
                Err(failed())
            }
        }
    }
}

pub(super) fn with_backend<T>(
    iso: &mut RequestIsolate,
    rid: ResourceId,
    operation: impl FnOnce(&mut Backend) -> Result<T, DbError>,
) -> Result<Result<T, DbError>, VmSignal> {
    if h(iso, rid).callbacks.is_empty() {
        let handle = h(iso, rid);
        let result = operation(&mut handle.backend);
        if let Backend::Sqlite(connection) = &handle.backend {
            handle.in_tx = !connection.is_autocommit();
        }
        return Ok(result);
    }
    let state = Arc::clone(&h(iso, rid).callback_state);
    let driver = h(iso, rid).backend.driver_name();
    let mut backend = std::mem::replace(&mut h(iso, rid).backend, Backend::Busy(driver));
    // A nested operation on the same connection must fail without replacing
    // the outer operation's live VM slot or trying to re-lock its callback.
    if matches!(backend, Backend::Busy(_)) {
        h(iso, rid).backend = backend;
        return Ok(Err(DbError::new(
            "HY000",
            0,
            "Connection is executing a PHP callback",
        )));
    }
    let placeholder = RequestIsolate::new(Arc::clone(&iso.extensions), iso.script_cache.clone());
    *lock(&state.isolate) = Some(Box::new(std::mem::replace(iso, placeholder)));
    *lock(&state.error) = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| operation(&mut backend)));
    let original = lock(&state.isolate)
        .take()
        .expect("SQLite callback isolate");
    *iso = *original;
    if let Backend::Sqlite(connection) = &backend {
        h(iso, rid).in_tx = !connection.is_autocommit();
    }
    h(iso, rid).backend = backend;
    if let Some(error) = lock(&state.error).take() {
        return Err(error);
    }
    match result {
        Ok(result) => Ok(result),
        Err(_) => Err(iso.fatal("SQLite callback panicked")),
    }
}

fn construct_driver(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
    prefix: &str,
) -> NativeResult {
    let dsn = arg_str(iso, ctx, 0)?;
    if !dsn.starts_with(prefix) {
        return Err(iso.throw_error("TypeError", "DSN does not match the PDO driver class"));
    }
    pdo_construct(iso, this, ctx)
}
pub(super) fn construct_sqlite(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    construct_driver(iso, this, ctx, "sqlite:")
}
pub(super) fn construct_pgsql(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    construct_driver(iso, this, ctx, "pgsql:")
}

pub(super) fn create_function(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = handle_rid(iso, this)?;
    let name = arg_str(iso, ctx, 0)?;
    let callback = ctx.arg_or_null(1);
    if !iso.prepare_callable(&callback)? {
        return Err(iso.throw_error("TypeError", "SQLite function callback must be callable"));
    }
    let arity = arg_int(ctx, 2, -1);
    if !(-1..=127).contains(&arity) {
        return Err(iso.throw_error(
            "ValueError",
            "SQLite function argument count must be between -1 and 127",
        ));
    }
    let flags = arg_int(ctx, 3, 0);
    let state = Arc::clone(&h(iso, rid).callback_state);
    let keep = callback.clone();
    let Backend::Sqlite(connection) = &h(iso, rid).backend else {
        return Err(iso.throw_error(
            "Error",
            "SQLite function registration requires an idle SQLite connection",
        ));
    };
    let mut native_flags = rusqlite::functions::FunctionFlags::SQLITE_UTF8;
    if flags & 2048 != 0 {
        native_flags |= rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC;
    }
    let result = connection.create_scalar_function(
        name.as_str(),
        arity as i32,
        native_flags,
        move |context| {
            use rusqlite::types::{Value, ValueRef};
            let mut args = Vec::with_capacity(context.len());
            for i in 0..context.len() {
                args.push(match context.get_raw(i) {
                    ValueRef::Null => PhpValue::Null,
                    ValueRef::Integer(i) => PhpValue::Int(i),
                    ValueRef::Real(f) => PhpValue::Float(f),
                    ValueRef::Text(s) | ValueRef::Blob(s) => bytes_val(s),
                });
            }
            Ok(match state.invoke(&callback, args)? {
                PhpValue::Null => Value::Null,
                PhpValue::Int(i) => Value::Integer(i),
                PhpValue::Bool(b) => Value::Integer(i64::from(b)),
                PhpValue::Float(f) => Value::Real(f),
                PhpValue::String(s) => match String::from_utf8(php_bytes(&s).into_owned()) {
                    Ok(text) => Value::Text(text),
                    Err(e) => Value::Blob(e.into_bytes()),
                },
                other => Value::Text(other.to_php_string()),
            })
        },
    );
    if let Err(error) = result {
        return Err(make_exception(iso, &error.to_string(), None));
    }
    h(iso, rid).callbacks.push(keep);
    Ok(PhpValue::Bool(true))
}

pub(super) fn create_collation(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = handle_rid(iso, this)?;
    let name = arg_str(iso, ctx, 0)?;
    let callback = ctx.arg_or_null(1);
    if !iso.prepare_callable(&callback)? {
        return Err(iso.throw_error("TypeError", "SQLite collation callback must be callable"));
    }
    let state = Arc::clone(&h(iso, rid).callback_state);
    let keep = callback.clone();
    let Backend::Sqlite(connection) = &h(iso, rid).backend else {
        return Err(iso.throw_error(
            "Error",
            "SQLite collation registration requires an idle SQLite connection",
        ));
    };
    let interrupt = connection.get_interrupt_handle();
    let result = connection.create_collation(name.as_str(), move |left, right| {
        state
            .invoke(&callback, vec![str_val(left), str_val(right)])
            .map(|v| v.to_int().cmp(&0))
            .unwrap_or_else(|_| {
                interrupt.interrupt();
                std::cmp::Ordering::Equal
            })
    });
    if let Err(error) = result {
        return Err(make_exception(iso, &error.to_string(), None));
    }
    h(iso, rid).callbacks.push(keep);
    Ok(PhpValue::Bool(true))
}
