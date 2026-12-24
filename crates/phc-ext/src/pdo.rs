//! `PDO`, `PDOStatement`, `PDOException` over the drivers in [`crate::pdo_driver`].
//!
//! Prepares are always native (server-side for PostgreSQL); `ATTR_EMULATE_PREPARES` is
//! accepted and ignored. Result sets are buffered and bounded by the isolate memory limit.
//! Connections are pooled per host and returned with `ROLLBACK` (and `DISCARD ALL` when the
//! script changed session state) when the request ends.

use crate::pdo_driver::{
    Backend, Column, DbError, ParamRef, ParamVal, PgParams, ResultSet, Rewritten, pg_connect,
    rewrite_placeholders, sqlite_open,
};
use crate::{NativeResult, arg_int, arg_str, arr_val, bytes_val, str_val};
use indexmap::IndexMap;
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue, ResourceId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use std::any::Any;

#[path = "pdo_sqlite.rs"]
mod sqlite_callbacks;
const PARAM_NULL: i64 = 0;
const PARAM_INT: i64 = 1;
const PARAM_STR: i64 = 2;
const PARAM_BOOL: i64 = 5;

const FETCH_LAZY: i64 = 1;
const FETCH_ASSOC: i64 = 2;
const FETCH_NUM: i64 = 3;
const FETCH_BOTH: i64 = 4;
const FETCH_OBJ: i64 = 5;
const FETCH_BOUND: i64 = 6;
const FETCH_COLUMN: i64 = 7;
const FETCH_CLASS: i64 = 8;
const FETCH_INTO: i64 = 9;
const FETCH_FUNC: i64 = 10;
const FETCH_NAMED: i64 = 11;
const FETCH_KEY_PAIR: i64 = 12;
const FETCH_GROUP: i64 = 0x10000;
const FETCH_UNIQUE: i64 = 0x30000;
const FETCH_CLASSTYPE: i64 = 0x40000;
const FETCH_PROPS_LATE: i64 = 0x100000;

const ATTR_AUTOCOMMIT: i64 = 0;
const ATTR_TIMEOUT: i64 = 2;
const ATTR_ERRMODE: i64 = 3;
const ATTR_SERVER_VERSION: i64 = 4;
const ATTR_CLIENT_VERSION: i64 = 5;
const ATTR_CASE: i64 = 8;
const ATTR_ORACLE_NULLS: i64 = 11;
const ATTR_PERSISTENT: i64 = 12;
const ATTR_DRIVER_NAME: i64 = 16;
const ATTR_STRINGIFY_FETCHES: i64 = 17;
const ATTR_DEFAULT_FETCH_MODE: i64 = 19;
const ATTR_EMULATE_PREPARES: i64 = 20;

const ERRMODE_SILENT: i64 = 0;
const ERRMODE_WARNING: i64 = 1;
const ERRMODE_EXCEPTION: i64 = 2;

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::new("PDOException").with_parent("RuntimeException"));

    let mut pdo = ClassDef::new("PDO");
    let consts: &[(&str, i64)] = &[
        ("PARAM_NULL", PARAM_NULL),
        ("PARAM_INT", PARAM_INT),
        ("PARAM_STR", PARAM_STR),
        ("PARAM_LOB", 3),
        ("PARAM_STMT", 4),
        ("PARAM_BOOL", PARAM_BOOL),
        ("PARAM_STR_NATL", 0x40000000),
        ("PARAM_STR_CHAR", 0x20000000),
        ("PARAM_INPUT_OUTPUT", 0x80000000),
        ("FETCH_DEFAULT", 0),
        ("FETCH_LAZY", FETCH_LAZY),
        ("FETCH_ASSOC", FETCH_ASSOC),
        ("FETCH_NUM", FETCH_NUM),
        ("FETCH_BOTH", FETCH_BOTH),
        ("FETCH_OBJ", FETCH_OBJ),
        ("FETCH_BOUND", FETCH_BOUND),
        ("FETCH_COLUMN", FETCH_COLUMN),
        ("FETCH_CLASS", FETCH_CLASS),
        ("FETCH_INTO", FETCH_INTO),
        ("FETCH_FUNC", FETCH_FUNC),
        ("FETCH_NAMED", FETCH_NAMED),
        ("FETCH_KEY_PAIR", FETCH_KEY_PAIR),
        ("FETCH_GROUP", FETCH_GROUP),
        ("FETCH_UNIQUE", FETCH_UNIQUE),
        ("FETCH_CLASSTYPE", FETCH_CLASSTYPE),
        ("FETCH_SERIALIZE", 0x80000),
        ("FETCH_PROPS_LATE", FETCH_PROPS_LATE),
        ("FETCH_ORI_NEXT", 0),
        ("FETCH_ORI_PRIOR", 1),
        ("FETCH_ORI_FIRST", 2),
        ("FETCH_ORI_LAST", 3),
        ("FETCH_ORI_ABS", 4),
        ("FETCH_ORI_REL", 5),
        ("ATTR_AUTOCOMMIT", ATTR_AUTOCOMMIT),
        ("ATTR_PREFETCH", 1),
        ("ATTR_TIMEOUT", ATTR_TIMEOUT),
        ("ATTR_ERRMODE", ATTR_ERRMODE),
        ("ATTR_SERVER_VERSION", ATTR_SERVER_VERSION),
        ("ATTR_CLIENT_VERSION", ATTR_CLIENT_VERSION),
        ("ATTR_SERVER_INFO", 6),
        ("ATTR_CONNECTION_STATUS", 7),
        ("ATTR_CASE", ATTR_CASE),
        ("ATTR_CURSOR_NAME", 9),
        ("ATTR_CURSOR", 10),
        ("ATTR_ORACLE_NULLS", ATTR_ORACLE_NULLS),
        ("ATTR_PERSISTENT", ATTR_PERSISTENT),
        ("ATTR_STATEMENT_CLASS", 13),
        ("ATTR_FETCH_TABLE_NAMES", 14),
        ("ATTR_FETCH_CATALOG_NAMES", 15),
        ("ATTR_DRIVER_NAME", ATTR_DRIVER_NAME),
        ("ATTR_STRINGIFY_FETCHES", ATTR_STRINGIFY_FETCHES),
        ("ATTR_MAX_COLUMN_LEN", 18),
        ("ATTR_DEFAULT_FETCH_MODE", ATTR_DEFAULT_FETCH_MODE),
        ("ATTR_EMULATE_PREPARES", ATTR_EMULATE_PREPARES),
        ("ATTR_DEFAULT_STR_PARAM", 21),
        ("ERRMODE_SILENT", ERRMODE_SILENT),
        ("ERRMODE_WARNING", ERRMODE_WARNING),
        ("ERRMODE_EXCEPTION", ERRMODE_EXCEPTION),
        ("CASE_NATURAL", 0),
        ("CASE_UPPER", 1),
        ("CASE_LOWER", 2),
        ("NULL_NATURAL", 0),
        ("NULL_EMPTY_STRING", 1),
        ("NULL_TO_STRING", 2),
        ("CURSOR_FWDONLY", 0),
        ("CURSOR_SCROLL", 1),
        ("PGSQL_ATTR_DISABLE_PREPARES", 1000),
        ("SQLITE_ATTR_OPEN_FLAGS", 1000),
        ("SQLITE_OPEN_READONLY", 1),
        ("SQLITE_OPEN_READWRITE", 2),
        ("SQLITE_OPEN_CREATE", 4),
    ];
    for (n, v) in consts {
        pdo.add_constant(*n, PhpValue::Int(*v));
    }
    pdo.add_constant("SQLITE_DETERMINISTIC", PhpValue::Int(2048));
    pdo.add_native_method("sqliteCreateFunction", sqlite_callbacks::create_function);
    pdo.add_native_method("sqliteCreateCollation", sqlite_callbacks::create_collation);
    pdo.add_static_native_method("connect", |iso, _, ctx| {
        let dsn = ctx.arg_or_null(0).to_php_string();
        let class = if dsn.starts_with("sqlite:") {
            "pdo\\sqlite"
        } else if dsn.starts_with("pgsql:") {
            "pdo\\pgsql"
        } else {
            "pdo"
        };
        iso.instantiate(class, ctx.args.clone(), ctx.named_args.clone())
            .map(PhpValue::Object)
    });
    pdo.add_constant("ERR_NONE", str_val("00000"));
    pdo.add_native_method("__construct", pdo_construct);
    pdo.add_native_method("prepare", pdo_prepare);
    pdo.add_native_method("query", pdo_query);
    pdo.add_native_method("exec", pdo_exec);
    pdo.add_native_method("lastInsertId", pdo_last_insert_id);
    pdo.add_native_method("beginTransaction", pdo_begin);
    pdo.add_native_method("commit", pdo_commit);
    pdo.add_native_method("rollBack", pdo_rollback);
    pdo.add_native_method("inTransaction", pdo_in_tx);
    pdo.add_native_method("setAttribute", pdo_set_attribute);
    pdo.add_native_method("getAttribute", pdo_get_attribute);
    pdo.add_native_method("quote", pdo_quote);
    pdo.add_native_method("errorCode", pdo_error_code);
    pdo.add_native_method("errorInfo", pdo_error_info);
    pdo.add_static_native_method("getAvailableDrivers", |_, _, _| Ok(drivers()));
    reg.register_class(pdo);
    for (name, driver) in [("Pdo\\Sqlite", "sqlite:"), ("Pdo\\Pgsql", "pgsql:")] {
        let mut class = ClassDef::new(name).with_parent("PDO");
        class.add_native_method(
            "__construct",
            if driver == "sqlite:" {
                sqlite_callbacks::construct_sqlite
            } else {
                sqlite_callbacks::construct_pgsql
            },
        );
        if driver == "sqlite:" {
            class.add_constant("DETERMINISTIC", PhpValue::Int(2048));
            class.add_native_method("createFunction", sqlite_callbacks::create_function);
            class.add_native_method("createCollation", sqlite_callbacks::create_collation);
        }
        reg.register_class(class);
    }

    let mut st = ClassDef::new("PDOStatement").with_interface("IteratorAggregate");
    st.add_native_method("execute", stmt_execute);
    st.add_native_method("fetch", stmt_fetch);
    st.add_native_method("fetchAll", stmt_fetch_all);
    st.add_native_method("fetchColumn", stmt_fetch_column);
    st.add_native_method("fetchObject", stmt_fetch_object);
    st.add_native_method("rowCount", stmt_row_count);
    st.add_native_method("columnCount", stmt_column_count);
    st.add_native_method("bindValue", stmt_bind_value);
    st.add_native_method("bindParam", stmt_bind_value);
    st.add_native_method("closeCursor", stmt_close_cursor);
    st.add_native_method("setFetchMode", stmt_set_fetch_mode);
    st.add_native_method("errorCode", stmt_error_code);
    st.add_native_method("errorInfo", stmt_error_info);
    st.add_native_method("getColumnMeta", stmt_column_meta);
    st.add_native_method("getIterator", stmt_get_iterator);
    st.add_native_method("debugDumpParams", stmt_debug_dump);
    reg.register_class(st);

    reg.register_function("pdo_drivers", |_, _| Ok(drivers()));
}

fn drivers() -> PhpValue {
    arr_val(PhpArray::from_vec(vec![
        str_val("pgsql"),
        str_val("sqlite"),
    ]))
}

// ----- resources -----

pub struct PdoHandle {
    backend: Backend,
    callbacks: Vec<PhpValue>,
    callback_state: std::sync::Arc<sqlite_callbacks::CallbackState>,
    errmode: i64,
    default_fetch: i64,
    stringify: bool,
    case: i64,
    in_tx: bool,
    error: Option<DbError>,
}

impl PhpResource for PdoHandle {
    fn php_values(&self) -> Vec<&PhpValue> {
        self.callbacks.iter().collect()
    }
    fn estimated_bytes(&self) -> usize {
        self.callbacks.len() * 64
    }
    fn resource_type(&self) -> &'static str {
        "pdo"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum BindKey {
    Pos(usize),
    Name(String),
}

#[derive(Clone, Default)]
struct FetchSpec {
    mode: i64,
    class: Option<String>,
    ctor_args: Vec<PhpValue>,
    column: usize,
    into: Option<ObjectId>,
}

pub struct StmtState {
    pdo: ResourceId,
    rewritten: Rewritten,
    bound: IndexMap<BindKey, (PhpValue, i64)>,
    result: Option<ResultSet>,
    cursor: usize,
    fetch: Option<FetchSpec>,
    error: Option<DbError>,
}

impl PhpResource for StmtState {
    fn estimated_bytes(&self) -> usize {
        self.result.as_ref().map_or(0, |r| {
            r.rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|v| match v {
                            PhpValue::String(s) => s.len() + 32,
                            _ => 32,
                        })
                        .sum::<usize>()
                })
                .sum()
        })
    }
    fn resource_type(&self) -> &'static str {
        "pdo statement"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn handle_rid(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Result<ResourceId, VmSignal> {
    if let Some(id) = this
        && let Some(rid) = iso.object_resource(id)
        && iso.resources.get_downcast::<PdoHandle>(rid).is_some()
    {
        return Ok(rid);
    }
    Err(iso.throw_error("Error", "PDO object is uninitialized"))
}

fn stmt_rid(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Result<ResourceId, VmSignal> {
    if let Some(id) = this
        && let Some(rid) = iso.object_resource(id)
        && iso.resources.get_downcast::<StmtState>(rid).is_some()
    {
        return Ok(rid);
    }
    Err(iso.throw_error("Error", "PDOStatement object is uninitialized"))
}

fn h(iso: &mut RequestIsolate, rid: ResourceId) -> &mut PdoHandle {
    iso.resources
        .get_downcast_mut::<PdoHandle>(rid)
        .expect("checked PDO handle")
}

fn st(iso: &mut RequestIsolate, rid: ResourceId) -> &mut StmtState {
    iso.resources
        .get_downcast_mut::<StmtState>(rid)
        .expect("checked statement")
}

fn memory_cap(iso: &RequestIsolate) -> usize {
    iso.remaining_memory() / 2
}

// ----- errors -----

fn make_exception(iso: &mut RequestIsolate, message: &str, e: Option<&DbError>) -> VmSignal {
    let id = iso.create_exception("PDOException", message, 0);
    if let Some(e) = e {
        iso.set_prop(id, "code", str_val(&e.sqlstate));
        let info = PhpArray::from_vec(vec![
            str_val(&e.sqlstate),
            PhpValue::Int(e.code),
            str_val(&e.message),
        ]);
        iso.set_prop(id, "errorInfo", arr_val(info));
    }
    VmSignal::Throw(id)
}

/// Reports a driver error according to the connection's error mode; returns `false` when not
/// throwing.
fn fail(
    iso: &mut RequestIsolate,
    pdo: ResourceId,
    stmt: Option<ResourceId>,
    e: DbError,
    method: &str,
) -> NativeResult {
    let mode = h(iso, pdo).errmode;
    h(iso, pdo).error = Some(e.clone());
    if let Some(s) = stmt {
        st(iso, s).error = Some(e.clone());
    }
    let msg = e.pdo_message();
    match mode {
        ERRMODE_EXCEPTION => Err(make_exception(iso, &msg, Some(&e))),
        ERRMODE_WARNING => {
            iso.warn(&format!("{method}(): {msg}"))?;
            Ok(PhpValue::Bool(false))
        }
        _ => Ok(PhpValue::Bool(false)),
    }
}

fn error_info(e: Option<&DbError>) -> PhpValue {
    let v = match e {
        Some(e) => vec![
            str_val(&e.sqlstate),
            PhpValue::Int(e.code),
            str_val(&e.message),
        ],
        None => vec![str_val("00000"), PhpValue::Null, PhpValue::Null],
    };
    arr_val(PhpArray::from_vec(v))
}

// ----- PDO -----

fn dsn_pairs(body: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for part in body
        .split([';', ' '])
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if let Some((k, v)) = part.split_once('=') {
            out.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    out
}

fn pdo_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let dsn = arg_str(iso, ctx, 0)?;
    let user = match ctx.arg(1) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_php_string()),
    };
    let pass = match ctx.arg(2) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_php_string()),
    };
    let options = match ctx.arg(3) {
        Some(PhpValue::Array(a)) => Some(a.clone()),
        _ => None,
    };
    let opt = |k: i64| {
        options
            .as_ref()
            .and_then(|o| o.get(&ArrayKey::Int(k)).cloned())
    };

    let Some((driver, body)) = dsn.split_once(':') else {
        return Err(make_exception(
            iso,
            "PDO::__construct(): Argument #1 ($dsn) must be a valid data source name",
            None,
        ));
    };
    let mut backend = match driver {
        "sqlite" => {
            let path = match body {
                "" | ":memory:" => None,
                p => {
                    if !iso.sandbox.allow_file_databases {
                        return Err(make_exception(
                            iso,
                            "File-backed SQLite requires sandbox.allow_file_databases for a trusted, OS-isolated application",
                            None,
                        ));
                    }
                    let full = iso.cwd.join(p);
                    match iso.sandbox.check_path(&full) {
                        Ok(_) => Some(full),
                        Err(e) => {
                            return Err(make_exception(
                                iso,
                                &format!("SQLSTATE[HY000] [14] unable to open database file ({e})"),
                                None,
                            ));
                        }
                    }
                }
            };
            match sqlite_open(path.as_deref()) {
                Ok(c) => Backend::Sqlite(c),
                Err(e) => {
                    return Err(make_exception(
                        iso,
                        &format!("SQLSTATE[{}] [{}] {}", e.sqlstate, e.code, e.message),
                        Some(&e),
                    ));
                }
            }
        }
        "pgsql" => {
            if !iso.sandbox.allow_network {
                let e = DbError::new(
                    "08006",
                    7,
                    "network access is disabled by the PHC sandbox (set allow_network in phc.toml)",
                );
                return Err(make_exception(
                    iso,
                    &format!("SQLSTATE[08006] [7] {}", e.message),
                    Some(&e),
                ));
            }
            let kv = dsn_pairs(body);
            let user = kv.get("user").cloned().or(user).unwrap_or_default();
            let sslrootcert = kv.get("sslrootcert").cloned();
            let sslrootcert_data =
                if let Some(path) = sslrootcert.as_ref().filter(|p| p.as_str() != "system") {
                    let full = iso.cwd.join(path);
                    match iso.sandbox.check_read_path(&full).and_then(|p| {
                        iso.sandbox
                            .fs_read(&p, 1024 * 1024)
                            .map_err(|e| e.to_string())
                    }) {
                        Ok(bytes) => Some(bytes),
                        Err(_) => {
                            return Err(make_exception(
                                iso,
                                "SQLSTATE[08006] invalid or unauthorized root certificate file",
                                None,
                            ));
                        }
                    }
                } else {
                    None
                };
            let params = PgParams {
                host: kv
                    .get("host")
                    .cloned()
                    .unwrap_or_else(|| "localhost".into()),
                port: kv.get("port").and_then(|p| p.parse().ok()).unwrap_or(5432),
                dbname: kv.get("dbname").cloned().unwrap_or_else(|| user.clone()),
                password: kv.get("password").cloned().or(pass).unwrap_or_default(),
                user,
                sslmode: kv
                    .get("sslmode")
                    .cloned()
                    .unwrap_or_else(|| "prefer".into()),
                sslrootcert,
                sslrootcert_data,
                connect_timeout: kv
                    .get("connect_timeout")
                    .and_then(|t| t.parse().ok())
                    .or_else(|| opt(ATTR_TIMEOUT).map(|v| v.to_int().max(1) as u64))
                    .unwrap_or(30)
                    .min(iso.limits.deadline.map_or(30, |d| {
                        d.saturating_duration_since(std::time::Instant::now())
                            .as_secs()
                            .saturating_add(1)
                    }))
                    .max(1),
                application_name: kv.get("application_name").cloned(),
            };
            match pg_connect(&params) {
                Ok(c) => Backend::Pg(Box::new(c)),
                Err(e) => {
                    return Err(make_exception(
                        iso,
                        &format!("SQLSTATE[{}] [{}] {}", e.sqlstate, e.code, e.message),
                        Some(&e),
                    ));
                }
            }
        }
        other => {
            return Err(make_exception(
                iso,
                &format!("could not find driver ({other} is not available in PHC)"),
                None,
            ));
        }
    };
    backend
        .configure_budget(
            iso.limits.deadline,
            std::sync::Arc::clone(&iso.limits.cancelled),
        )
        .map_err(|e| iso.throw_error("PDOException", &e.pdo_message()))?;
    let mut handle = PdoHandle {
        backend,
        callbacks: Vec::new(),
        callback_state: Default::default(),
        errmode: ERRMODE_EXCEPTION,
        default_fetch: FETCH_BOTH,
        stringify: false,
        case: 0,
        in_tx: false,
        error: None,
    };
    if let Some(o) = &options {
        for (k, v) in o.iter() {
            if let ArrayKey::Int(k) = k {
                apply_attr(&mut handle, k, v);
            }
        }
    }
    let rid = iso.resources.insert(handle);
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Null)
}

fn apply_attr(handle: &mut PdoHandle, k: i64, v: &PhpValue) -> bool {
    match k {
        ATTR_ERRMODE => handle.errmode = v.to_int(),
        ATTR_DEFAULT_FETCH_MODE => handle.default_fetch = v.to_int(),
        ATTR_STRINGIFY_FETCHES => handle.stringify = v.to_bool(),
        ATTR_CASE => handle.case = v.to_int(),
        ATTR_EMULATE_PREPARES
        | ATTR_PERSISTENT
        | ATTR_TIMEOUT
        | ATTR_ORACLE_NULLS
        | ATTR_AUTOCOMMIT => {}
        _ => return false,
    }
    true
}

fn new_statement(
    iso: &mut RequestIsolate,
    pdo: ResourceId,
    sql: &str,
) -> Result<Result<(ObjectId, ResourceId), DbError>, VmSignal> {
    let dollar = matches!(h(iso, pdo).backend, Backend::Pg(_));
    let rewritten = match rewrite_placeholders(sql, dollar) {
        Ok(r) => r,
        Err(e) => return Ok(Err(e)),
    };
    let rid = iso.resources.insert(StmtState {
        pdo,
        rewritten,
        bound: IndexMap::new(),
        result: None,
        cursor: 0,
        fetch: None,
        error: None,
    });
    let id = iso.create_object("pdostatement")?;
    iso.set_prop(id, "queryString", str_val(sql));
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(Ok((id, rid)))
}

fn pdo_prepare(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let sql = arg_str(iso, ctx, 0)?;
    match new_statement(iso, pdo, &sql)? {
        Ok((id, _)) => Ok(PhpValue::Object(id)),
        Err(e) => fail(iso, pdo, None, e, "PDO::prepare"),
    }
}

fn pdo_query(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let sql = arg_str(iso, ctx, 0)?;
    let (id, rid) = match new_statement(iso, pdo, &sql)? {
        Ok(x) => x,
        Err(e) => return fail(iso, pdo, None, e, "PDO::query"),
    };
    if let Some(mode) = ctx.arg(1).filter(|v| !v.is_null()) {
        let spec = fetch_spec(iso, mode.to_int(), ctx, 2)?;
        st(iso, rid).fetch = Some(spec);
    }
    if run_statement(iso, rid, IndexMap::new(), "PDO::query")? {
        Ok(PhpValue::Object(id))
    } else {
        Ok(PhpValue::Bool(false))
    }
}

fn pdo_exec(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let sql = arg_str(iso, ctx, 0)?;
    let r = sqlite_callbacks::with_backend(iso, pdo, |backend| backend.exec_batch(&sql))?;
    match r {
        Ok(n) => {
            h(iso, pdo).error = None;
            Ok(PhpValue::Int(n))
        }
        Err(e) => fail(iso, pdo, None, e, "PDO::exec"),
    }
}

fn pdo_last_insert_id(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let name = match ctx.arg(0) {
        None | Some(PhpValue::Null) => None,
        Some(v) => Some(v.to_php_string()),
    };
    let r = h(iso, pdo).backend.last_insert_id(name.as_deref());
    match r {
        Ok(s) => Ok(str_val(s)),
        Err(e) => fail(iso, pdo, None, e, "PDO::lastInsertId"),
    }
}

fn tx(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    sql: &str,
    want_active: bool,
    method: &str,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let active = h(iso, pdo).in_tx;
    if active != want_active {
        let msg = if active {
            "There is already an active transaction"
        } else {
            "There is no active transaction"
        };
        return Err(make_exception(iso, msg, None));
    }
    let r = sqlite_callbacks::with_backend(iso, pdo, |backend| backend.exec_batch(sql))?;
    match r {
        Ok(_) => {
            h(iso, pdo).in_tx = !want_active;
            Ok(PhpValue::Bool(true))
        }
        Err(e) => {
            if want_active {
                // A failed COMMIT/ROLLBACK still ends the transaction server-side.
                h(iso, pdo).in_tx = false;
            }
            fail(iso, pdo, None, e, method)
        }
    }
}

fn pdo_begin(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    tx(iso, this, "BEGIN", false, "PDO::beginTransaction")
}

fn pdo_commit(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    tx(iso, this, "COMMIT", true, "PDO::commit")
}

fn pdo_rollback(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    tx(iso, this, "ROLLBACK", true, "PDO::rollBack")
}

fn pdo_in_tx(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    Ok(PhpValue::Bool(h(iso, pdo).in_tx))
}

fn pdo_set_attribute(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let k = arg_int(ctx, 0, -1);
    let v = ctx.arg_or_null(1);
    Ok(PhpValue::Bool(apply_attr(h(iso, pdo), k, &v)))
}

fn pdo_get_attribute(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let k = arg_int(ctx, 0, -1);
    let hd = h(iso, pdo);
    Ok(match k {
        ATTR_ERRMODE => PhpValue::Int(hd.errmode),
        ATTR_DEFAULT_FETCH_MODE => PhpValue::Int(hd.default_fetch),
        ATTR_STRINGIFY_FETCHES => PhpValue::Bool(hd.stringify),
        ATTR_CASE => PhpValue::Int(hd.case),
        ATTR_DRIVER_NAME => str_val(hd.backend.driver_name()),
        ATTR_SERVER_VERSION => str_val(hd.backend.server_version()),
        ATTR_CLIENT_VERSION => str_val(format!("phc {}", env!("CARGO_PKG_VERSION"))),
        ATTR_EMULATE_PREPARES | ATTR_PERSISTENT => PhpValue::Bool(false),
        ATTR_AUTOCOMMIT => PhpValue::Bool(!hd.in_tx),
        _ => PhpValue::Bool(false),
    })
}

fn pdo_quote(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    let s = crate::arg_bytes(iso, ctx, 0)?;
    let q = h(iso, pdo).backend.quote(&s);
    Ok(bytes_val(&q))
}

fn pdo_error_code(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    Ok(match &h(iso, pdo).error {
        Some(e) => str_val(&e.sqlstate),
        None => str_val("00000"),
    })
}

fn pdo_error_info(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let pdo = handle_rid(iso, this)?;
    Ok(error_info(h(iso, pdo).error.as_ref()))
}

// ----- statements -----

fn to_param(iso: &mut RequestIsolate, v: &PhpValue, ty: i64) -> Result<ParamVal, VmSignal> {
    let ty = ty & 0xFFFF;
    if let PhpValue::Resource(id) = v
        && iso
            .resources
            .get_downcast::<crate::fs::Stream>(*id)
            .is_some()
    {
        return Ok(ParamVal::Bytes(crate::fs::remaining_stream_bytes(iso, *id)));
    }
    Ok(match v {
        PhpValue::Null => ParamVal::Null,
        _ if ty == PARAM_NULL => ParamVal::Null,
        _ if ty == PARAM_BOOL => ParamVal::Bool(v.to_bool()),
        PhpValue::Bool(b) => ParamVal::Bool(*b),
        PhpValue::Int(i) => ParamVal::Int(*i),
        PhpValue::Float(f) => ParamVal::Float(*f),
        PhpValue::String(s) => ParamVal::Bytes(s.as_bytes().to_vec()),
        other => ParamVal::Bytes(iso.to_bytes_string(other)?.into_bytes()),
    })
}

fn bind_key(v: &PhpValue) -> BindKey {
    match v {
        PhpValue::Int(i) => BindKey::Pos((*i - 1).max(0) as usize),
        other => {
            let s = other.to_php_string();
            BindKey::Name(s.trim_start_matches(':').to_string())
        }
    }
}

/// Executes the statement; returns false (after reporting) on error.
fn run_statement(
    iso: &mut RequestIsolate,
    rid: ResourceId,
    input: IndexMap<BindKey, (PhpValue, i64)>,
    method: &str,
) -> Result<bool, VmSignal> {
    let (pdo, rewritten, bound) = {
        let s = st(iso, rid);
        (
            s.pdo,
            s.rewritten.clone(),
            if input.is_empty() {
                s.bound.clone()
            } else {
                input
            },
        )
    };
    let mut vals = Vec::with_capacity(rewritten.params.len());
    for p in &rewritten.params {
        let key = match p {
            ParamRef::Pos(i) => BindKey::Pos(*i),
            ParamRef::Named(n) => BindKey::Name(n.clone()),
        };
        let lenient = matches!(h(iso, pdo).backend, Backend::Sqlite(_));
        let Some((v, ty)) = bound
            .get(&key)
            .cloned()
            .or_else(|| lenient.then_some((PhpValue::Null, PARAM_NULL)))
        else {
            let e = DbError::new(
                "HY093",
                0,
                "Invalid parameter number: parameter was not defined",
            );
            fail(iso, pdo, Some(rid), e, method)?;
            return Ok(false);
        };
        vals.push(to_param(iso, &v, ty)?);
    }
    if bound.len() > rewritten.params.len() {
        let e = DbError::new(
            "HY093",
            0,
            "Invalid parameter number: number of bound variables does not match number of tokens",
        );
        fail(iso, pdo, Some(rid), e, method)?;
        return Ok(false);
    }
    let cap = memory_cap(iso);
    let r = sqlite_callbacks::with_backend(iso, pdo, |backend| backend.run(&rewritten, vals, cap))?;
    match r {
        Ok(rs) => {
            h(iso, pdo).error = None;
            let s = st(iso, rid);
            s.result = Some(rs);
            s.cursor = 0;
            s.error = None;
            Ok(true)
        }
        Err(e) => {
            fail(iso, pdo, Some(rid), e, method)?;
            Ok(false)
        }
    }
}

fn stmt_execute(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let mut input = IndexMap::new();
    match ctx.arg(0) {
        Some(PhpValue::Array(a)) => {
            for (k, v) in a.iter() {
                let key = match k {
                    ArrayKey::Int(i) => BindKey::Pos(i.max(0) as usize),
                    ArrayKey::Str(s) => {
                        BindKey::Name(s.to_utf8_lossy().trim_start_matches(':').to_string())
                    }
                };
                input.insert(key, (v.clone(), PARAM_STR));
            }
            if a.is_empty() {
                st(iso, rid).bound.clear();
            }
        }
        None | Some(PhpValue::Null) => {}
        Some(_) => {
            return Err(iso.throw_error(
                "TypeError",
                "PDOStatement::execute(): Argument #1 ($params) must be of type ?array",
            ));
        }
    }
    Ok(PhpValue::Bool(run_statement(
        iso,
        rid,
        input,
        "PDOStatement::execute",
    )?))
}

fn stmt_bind_value(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let key = bind_key(&ctx.arg_or_null(0));
    let v = ctx.arg_or_null(1);
    let ty = arg_int(ctx, 2, PARAM_STR);
    st(iso, rid).bound.insert(key, (v, ty));
    Ok(PhpValue::Bool(true))
}

fn fetch_spec(
    iso: &mut RequestIsolate,
    mode: i64,
    ctx: &CallContext,
    at: usize,
) -> Result<FetchSpec, VmSignal> {
    let mut spec = FetchSpec {
        mode,
        ..Default::default()
    };
    match mode & 0xFFFF {
        FETCH_COLUMN => spec.column = ctx.arg(at).map(|v| v.to_int().max(0) as usize).unwrap_or(0),
        FETCH_CLASS => {
            spec.class = Some(match ctx.arg(at) {
                Some(v) if !v.is_null() => v.to_php_string(),
                _ => "stdClass".into(),
            });
            if let Some(PhpValue::Array(a)) = ctx.arg(at + 1) {
                spec.ctor_args = a.values().cloned().collect();
            }
        }
        FETCH_INTO => match ctx.arg(at) {
            Some(PhpValue::Object(o)) => spec.into = Some(*o),
            _ => {
                return Err(iso.throw_error(
                    "TypeError",
                    "PDOStatement::setFetchMode(): Argument #2 must be an object",
                ));
            }
        },
        _ => {}
    }
    Ok(spec)
}

fn stmt_set_fetch_mode(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let mode = arg_int(ctx, 0, FETCH_BOTH);
    let spec = fetch_spec(iso, mode, ctx, 1)?;
    st(iso, rid).fetch = Some(spec);
    Ok(PhpValue::Bool(true))
}

struct RowCtx {
    columns: Vec<Column>,
    names: Vec<String>,
    stringify: bool,
}

fn row_ctx(iso: &mut RequestIsolate, rid: ResourceId) -> RowCtx {
    let pdo = st(iso, rid).pdo;
    let (case, stringify) = {
        let hd = h(iso, pdo);
        (hd.case, hd.stringify)
    };
    let columns = st(iso, rid)
        .result
        .as_ref()
        .map(|r| r.columns.clone())
        .unwrap_or_default();
    let names = columns
        .iter()
        .map(|c| match case {
            1 => c.name.to_ascii_uppercase(),
            2 => c.name.to_ascii_lowercase(),
            _ => c.name.clone(),
        })
        .collect();
    RowCtx {
        columns,
        names,
        stringify,
    }
}

fn cell(rc: &RowCtx, v: &PhpValue) -> PhpValue {
    if rc.stringify {
        match v {
            PhpValue::Null => PhpValue::Null,
            PhpValue::Bool(b) => str_val(if *b { "1" } else { "" }),
            other => str_val(other.to_php_string()),
        }
    } else {
        v.clone()
    }
}

fn next_row(iso: &mut RequestIsolate, rid: ResourceId) -> Option<Vec<PhpValue>> {
    let s = st(iso, rid);
    let rs = s.result.as_mut()?;
    if s.cursor >= rs.rows.len() {
        return None;
    }
    let row = std::mem::take(&mut rs.rows[s.cursor]);
    s.cursor += 1;
    Some(row)
}

fn effective_spec(
    iso: &mut RequestIsolate,
    rid: ResourceId,
    explicit: Option<FetchSpec>,
) -> FetchSpec {
    if let Some(s) = explicit.filter(|s| s.mode != 0) {
        return s;
    }
    if let Some(s) = st(iso, rid).fetch.clone() {
        return s;
    }
    let pdo = st(iso, rid).pdo;
    FetchSpec {
        mode: h(iso, pdo).default_fetch,
        ..Default::default()
    }
}

fn build_object(
    iso: &mut RequestIsolate,
    rc: &RowCtx,
    row: &[PhpValue],
    spec: &FetchSpec,
    offset: usize,
) -> NativeResult {
    let (id, call_ctor) = if let Some(into) = spec.into.filter(|_| spec.mode & 0xFFFF == FETCH_INTO)
    {
        (into, false)
    } else {
        let class = spec.class.clone().unwrap_or_else(|| "stdClass".into());
        let Some(lower) = iso.ensure_class(&class)? else {
            return Err(iso.throw_error("Error", &format!("Class \"{class}\" not found")));
        };
        let id = iso.create_object(&lower)?;
        let has_ctor = iso.find_method(&lower, "__construct").is_some();
        (id, has_ctor)
    };
    let late = spec.mode & FETCH_PROPS_LATE != 0;
    if call_ctor && late {
        iso.call_method(id, "__construct", spec.ctor_args.clone())?;
    }
    for (i, v) in row.iter().enumerate().skip(offset) {
        iso.hydrate_prop(id, &rc.names[i], cell(rc, v))?;
    }
    if call_ctor && !late {
        iso.call_method(id, "__construct", spec.ctor_args.clone())?;
    }
    Ok(PhpValue::Object(id))
}

fn shape_row(
    iso: &mut RequestIsolate,
    rc: &RowCtx,
    row: &[PhpValue],
    spec: &FetchSpec,
    offset: usize,
) -> NativeResult {
    let base = spec.mode & 0xFFFF;
    Ok(match base {
        FETCH_NUM => arr_val(PhpArray::from_vec(
            row[offset..].iter().map(|v| cell(rc, v)).collect(),
        )),
        FETCH_ASSOC | FETCH_NAMED => {
            let mut a = PhpArray::with_capacity(row.len());
            for (i, v) in row.iter().enumerate().skip(offset) {
                let key = ArrayKey::from_str_canonical(&rc.names[i]);
                if base == FETCH_NAMED
                    && let Some(existing) = a.get(&key).cloned()
                {
                    let mut list = match existing {
                        PhpValue::Array(l) if l.is_list() => (*l).clone(),
                        other => PhpArray::from_vec(vec![other]),
                    };
                    list.push(cell(rc, v));
                    a.insert(key, arr_val(list));
                    continue;
                }
                a.insert(key, cell(rc, v));
            }
            arr_val(a)
        }
        FETCH_OBJ | FETCH_LAZY => {
            let id = iso.create_object("stdclass")?;
            for (i, v) in row.iter().enumerate().skip(offset) {
                iso.hydrate_prop(id, &rc.names[i], cell(rc, v))?;
            }
            PhpValue::Object(id)
        }
        FETCH_COLUMN => row
            .get(offset + spec.column)
            .map(|v| cell(rc, v))
            .unwrap_or(PhpValue::Bool(false)),
        FETCH_CLASS | FETCH_INTO => build_object(iso, rc, row, spec, offset)?,
        FETCH_KEY_PAIR => {
            let mut a = PhpArray::new();
            if let (Some(k), Some(v)) = (row.first(), row.get(1)) {
                a.insert(
                    phc_vm::RequestIsolate::array_key_of(&cell(rc, k)),
                    cell(rc, v),
                );
            }
            arr_val(a)
        }
        _ => {
            let mut a = PhpArray::with_capacity(row.len() * 2);
            for (i, v) in row.iter().enumerate().skip(offset) {
                a.insert(ArrayKey::from_str_canonical(&rc.names[i]), cell(rc, v));
                a.insert(ArrayKey::Int(i as i64), cell(rc, v));
            }
            arr_val(a)
        }
    })
}

fn stmt_fetch(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let explicit = match ctx.arg(0) {
        Some(v) if !v.is_null() && v.to_int() != 0 => Some(FetchSpec {
            mode: v.to_int(),
            ..Default::default()
        }),
        _ => None,
    };
    let spec = effective_spec(iso, rid, explicit);
    let rc = row_ctx(iso, rid);
    let Some(row) = next_row(iso, rid) else {
        return Ok(PhpValue::Bool(false));
    };
    if spec.mode & 0xFFFF == FETCH_KEY_PAIR && rc.columns.len() != 2 {
        let pdo = st(iso, rid).pdo;
        let e = DbError::new(
            "HY000",
            0,
            "PDO::FETCH_KEY_PAIR fetch mode requires the result set to contain exactly 2 columns.",
        );
        return fail(iso, pdo, Some(rid), e, "PDOStatement::fetch");
    }
    shape_row(iso, &rc, &row, &spec, 0)
}

fn stmt_fetch_all(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let explicit = match ctx.arg(0) {
        Some(v) if !v.is_null() && v.to_int() != 0 => Some(fetch_spec(iso, v.to_int(), ctx, 1)?),
        _ => None,
    };
    let spec = effective_spec(iso, rid, explicit);
    let rc = row_ctx(iso, rid);
    let base = spec.mode & 0xFFFF;
    if base == FETCH_KEY_PAIR && rc.columns.len() != 2 {
        let pdo = st(iso, rid).pdo;
        let e = DbError::new(
            "HY000",
            0,
            "PDO::FETCH_KEY_PAIR fetch mode requires the result set to contain exactly 2 columns.",
        );
        return fail(iso, pdo, Some(rid), e, "PDOStatement::fetchAll");
    }
    let func = (base == FETCH_FUNC).then(|| ctx.arg_or_null(1));
    let unique = spec.mode & FETCH_UNIQUE == FETCH_UNIQUE;
    let group = !unique && spec.mode & FETCH_GROUP != 0;
    let mut out = PhpArray::new();
    while let Some(row) = next_row(iso, rid) {
        if let Some(cb) = &func {
            let args = row.iter().map(|v| cell(&rc, v)).collect();
            out.push(iso.call_callable(cb, args)?);
            continue;
        }
        if base == FETCH_KEY_PAIR {
            if let (Some(k), Some(v)) = (row.first(), row.get(1)) {
                out.insert(
                    phc_vm::RequestIsolate::array_key_of(&cell(&rc, k)),
                    cell(&rc, v),
                );
            }
            continue;
        }
        if unique || group {
            let key = phc_vm::RequestIsolate::array_key_of(&cell(
                &rc,
                row.first().unwrap_or(&PhpValue::Null),
            ));
            let mut sub = spec.clone();
            if base == FETCH_COLUMN {
                sub.column = 0;
            }
            let v = shape_row(iso, &rc, &row, &sub, 1)?;
            if unique {
                out.insert(key, v);
            } else {
                let mut list = match out.get(&key) {
                    Some(PhpValue::Array(l)) => (**l).clone(),
                    _ => PhpArray::new(),
                };
                list.push(v);
                out.insert(key, arr_val(list));
            }
            continue;
        }
        out.push(shape_row(iso, &rc, &row, &spec, 0)?);
    }
    Ok(arr_val(out))
}

fn stmt_fetch_column(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let col = arg_int(ctx, 0, 0);
    let rc = row_ctx(iso, rid);
    if col < 0 || (col as usize >= rc.columns.len() && !rc.columns.is_empty()) {
        return Err(crate::value_error(iso, "Invalid column index"));
    }
    let Some(row) = next_row(iso, rid) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(row
        .get(col as usize)
        .map(|v| cell(&rc, v))
        .unwrap_or(PhpValue::Bool(false)))
}

fn stmt_fetch_object(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let spec = fetch_spec(iso, FETCH_CLASS, ctx, 0)?;
    let rc = row_ctx(iso, rid);
    let Some(row) = next_row(iso, rid) else {
        return Ok(PhpValue::Bool(false));
    };
    build_object(iso, &rc, &row, &spec, 0)
}

fn stmt_row_count(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    Ok(PhpValue::Int(
        st(iso, rid)
            .result
            .as_ref()
            .map(|r| r.affected)
            .unwrap_or(0),
    ))
}

fn stmt_column_count(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    Ok(PhpValue::Int(
        st(iso, rid)
            .result
            .as_ref()
            .map(|r| r.columns.len() as i64)
            .unwrap_or(0),
    ))
}

fn stmt_close_cursor(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let s = st(iso, rid);
    if let Some(r) = s.result.as_mut() {
        r.rows.clear();
    }
    s.cursor = 0;
    Ok(PhpValue::Bool(true))
}

fn stmt_error_code(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    Ok(match &st(iso, rid).error {
        Some(e) => str_val(&e.sqlstate),
        None => str_val("00000"),
    })
}

fn stmt_error_info(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    Ok(error_info(st(iso, rid).error.as_ref()))
}

fn stmt_column_meta(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let i = arg_int(ctx, 0, 0);
    let Some(c) = st(iso, rid)
        .result
        .as_ref()
        .and_then(|r| r.columns.get(i.max(0) as usize))
        .cloned()
    else {
        return Ok(PhpValue::Bool(false));
    };
    let pdo_type = match c.native_type.as_str() {
        "int2" | "int4" | "int8" | "integer" | "oid" => PARAM_INT,
        "bool" | "boolean" => PARAM_BOOL,
        _ => PARAM_STR,
    };
    let mut a = PhpArray::new();
    a.insert("native_type", str_val(&c.native_type));
    a.insert("pdo_type", PhpValue::Int(pdo_type));
    a.insert("flags", PhpValue::empty_array());
    a.insert("name", str_val(&c.name));
    a.insert("len", PhpValue::Int(-1));
    a.insert("precision", PhpValue::Int(-1));
    Ok(arr_val(a))
}

fn stmt_get_iterator(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let spec = effective_spec(iso, rid, None);
    let rc = row_ctx(iso, rid);
    let mut rows = PhpArray::new();
    while let Some(row) = next_row(iso, rid) {
        rows.push(shape_row(iso, &rc, &row, &spec, 0)?);
    }
    let it = iso.instantiate("arrayiterator", vec![arr_val(rows)], IndexMap::new())?;
    Ok(PhpValue::Object(it))
}

fn stmt_debug_dump(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let rid = stmt_rid(iso, this)?;
    let (sql, n) = {
        let s = st(iso, rid);
        (s.rewritten.sql.clone(), s.bound.len())
    };
    iso.echo(&format!("SQL: [{}] {}\nParams:  {}\n", sql.len(), sql, n));
    Ok(PhpValue::Null)
}
