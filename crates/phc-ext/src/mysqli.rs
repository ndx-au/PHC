//! Procedural and object `mysqli` over the safe `mysql` crate. Blocking I/O stays
//! on dedicated PHP threads. Advertise the extension only with real connections.

use crate::{NativeResult, arg_int, arg_str, arr_val, bytes_val, str_val};
use mysql::consts::CapabilityFlags;
use mysql::prelude::Queryable;
use mysql::{Conn, OptsBuilder, Value};
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue, ResourceId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use std::any::Any;
use std::time::Duration;

const MYSQLI_ASSOC: i64 = 1;
const MYSQLI_NUM: i64 = 2;
const MYSQLI_BOTH: i64 = 3;
const MYSQLI_REPORT_OFF: i64 = 0;
const MYSQLI_REPORT_ERROR: i64 = 1;
const MYSQLI_REPORT_STRICT: i64 = 2;
const MYSQLI_OPT_CONNECT_TIMEOUT: i64 = 0;
const MYSQLI_INIT_COMMAND: i64 = 3;
const MYSQLI_SET_CHARSET_NAME: i64 = 7;
const MYSQLI_CLIENT_FOUND_ROWS: i64 = 2;
const MYSQLI_CLIENT_SSL: i64 = 2048;

struct MysqliState {
    report: i64,
    connect_errno: i64,
    connect_error: String,
}

impl Default for MysqliState {
    fn default() -> Self {
        Self {
            report: MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT,
            connect_errno: 0,
            connect_error: String::new(),
        }
    }
}

struct ConnHandle {
    conn: Option<Conn>,
    charset: String,
    errno: i64,
    error: String,
    sqlstate: String,
    connect_errno: i64,
    connect_error: String,
    insert_id: u64,
    affected_rows: i64,
    server_info: String,
    connect_timeout: Option<u64>,
    init_command: Option<String>,
    ssl: bool,
}

impl Default for ConnHandle {
    fn default() -> Self {
        Self {
            conn: None,
            charset: "utf8mb4".into(),
            errno: 0,
            error: String::new(),
            sqlstate: "00000".into(),
            connect_errno: 0,
            connect_error: String::new(),
            insert_id: 0,
            affected_rows: 0,
            server_info: String::new(),
            connect_timeout: None,
            init_command: None,
            ssl: false,
        }
    }
}

impl PhpResource for ConnHandle {
    fn estimated_bytes(&self) -> usize {
        4096
    }
    fn resource_type(&self) -> &'static str {
        "mysqli"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct ResultHandle {
    columns: Vec<String>,
    rows: Vec<Vec<PhpValue>>,
    cursor: usize,
    field_cursor: usize,
    types: Vec<i64>,
    tables: Vec<String>,
}

impl PhpResource for ResultHandle {
    fn estimated_bytes(&self) -> usize {
        self.rows
            .iter()
            .map(|r| r.iter().map(value_bytes).sum::<usize>())
            .sum::<usize>()
            + self.columns.iter().map(String::len).sum::<usize>()
    }
    fn resource_type(&self) -> &'static str {
        "mysqli_result"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn value_bytes(v: &PhpValue) -> usize {
    match v {
        PhpValue::String(s) => s.len() + 24,
        _ => 24,
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    let mut sqlx = ClassDef::new("mysqli_sql_exception").with_parent("RuntimeException");
    sqlx.add_native_method("__construct", |iso, this, ctx| {
        let msg = ctx.arg(0).map(|v| v.to_php_string()).unwrap_or_default();
        if let Some(id) = this {
            iso.set_prop(id, "message", str_val(msg));
            iso.set_prop(id, "code", PhpValue::Int(arg_int(ctx, 1, 0)));
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(sqlx);

    let mut link = ClassDef::new("mysqli");
    for (n, v) in [
        ("MYSQLI_ASSOC", MYSQLI_ASSOC),
        ("MYSQLI_NUM", MYSQLI_NUM),
        ("MYSQLI_BOTH", MYSQLI_BOTH),
        ("MYSQLI_REPORT_OFF", MYSQLI_REPORT_OFF),
        ("MYSQLI_REPORT_ERROR", MYSQLI_REPORT_ERROR),
        ("MYSQLI_REPORT_STRICT", MYSQLI_REPORT_STRICT),
        ("MYSQLI_OPT_CONNECT_TIMEOUT", MYSQLI_OPT_CONNECT_TIMEOUT),
        ("MYSQLI_INIT_COMMAND", MYSQLI_INIT_COMMAND),
        ("MYSQLI_SET_CHARSET_NAME", MYSQLI_SET_CHARSET_NAME),
        ("MYSQLI_CLIENT_FOUND_ROWS", MYSQLI_CLIENT_FOUND_ROWS),
        ("MYSQLI_CLIENT_SSL", MYSQLI_CLIENT_SSL),
        ("MYSQLI_STORE_RESULT", 0),
        ("MYSQLI_USE_RESULT", 1),
        ("MYSQLI_TYPE_DECIMAL", 0),
        ("MYSQLI_TYPE_TINY", 1),
        ("MYSQLI_TYPE_SHORT", 2),
        ("MYSQLI_TYPE_LONG", 3),
        ("MYSQLI_TYPE_FLOAT", 4),
        ("MYSQLI_TYPE_DOUBLE", 5),
        ("MYSQLI_TYPE_NULL", 6),
        ("MYSQLI_TYPE_TIMESTAMP", 7),
        ("MYSQLI_TYPE_LONGLONG", 8),
        ("MYSQLI_TYPE_INT24", 9),
        ("MYSQLI_TYPE_DATE", 10),
        ("MYSQLI_TYPE_TIME", 11),
        ("MYSQLI_TYPE_DATETIME", 12),
        ("MYSQLI_TYPE_YEAR", 13),
        ("MYSQLI_TYPE_VAR_STRING", 253),
        ("MYSQLI_TYPE_STRING", 254),
        ("MYSQLI_TYPE_BLOB", 252),
        ("MYSQLI_TYPE_NEWDECIMAL", 246),
    ] {
        link.add_constant(n, PhpValue::Int(v));
        reg.register_constant(n, PhpValue::Int(v));
    }
    link.add_native_method("__construct", mysqli_construct);
    link.add_native_method("real_connect", method_real_connect);
    link.add_native_method("connect", method_real_connect);
    link.add_native_method("options", method_options);
    link.add_native_method("select_db", method_select_db);
    link.add_native_method("query", method_query);
    link.add_native_method("real_query", method_query);
    link.add_native_method("prepare", method_prepare);
    link.add_native_method("set_charset", method_set_charset);
    link.add_native_method("character_set_name", method_charset_name);
    link.add_native_method("real_escape_string", method_escape);
    link.add_native_method("escape_string", method_escape);
    link.add_native_method("error", method_error);
    link.add_native_method("errno", method_errno);
    link.add_native_method("sqlstate", method_sqlstate);
    link.add_native_method("insert_id", method_insert_id);
    link.add_native_method("affected_rows", method_affected);
    link.add_native_method("get_server_info", method_server_info);
    link.add_native_method("close", method_close);
    link.add_native_method("ping", method_ping);
    link.add_native_method("more_results", |_, _, _| Ok(PhpValue::Bool(false)));
    link.add_native_method("next_result", |_, _, _| Ok(PhpValue::Bool(false)));
    reg.register_class(link);

    let mut result = ClassDef::new("mysqli_result");
    result.add_native_method("fetch_object", method_fetch_object);
    result.add_native_method("fetch_assoc", method_fetch_assoc);
    result.add_native_method("fetch_row", method_fetch_row);
    result.add_native_method("fetch_array", method_fetch_array);
    result.add_native_method("fetch_field", method_fetch_field);
    result.add_native_method("num_rows", method_num_rows);
    result.add_native_method("num_fields", method_num_fields);
    result.add_native_method("data_seek", method_data_seek);
    result.add_native_method("free", method_free);
    result.add_native_method("free_result", method_free);
    result.add_native_method("close", method_free);
    reg.register_class(result);

    let mut stmt = ClassDef::new("mysqli_stmt");
    stmt.add_native_method("bind_param", method_stmt_bind_param);
    stmt.add_native_method("execute", method_stmt_execute);
    stmt.add_native_method("bind_result", method_stmt_bind_result);
    stmt.add_native_method("fetch", method_stmt_fetch);
    stmt.add_native_method("get_result", method_stmt_get_result);
    stmt.add_native_method("store_result", |_, _, _| Ok(PhpValue::Bool(true)));
    stmt.add_native_method("free_result", method_stmt_close);
    stmt.add_native_method("close", method_stmt_close);
    stmt.add_native_method("num_rows", method_stmt_num_rows);
    stmt.add_native_method("affected_rows", method_stmt_affected_rows);
    reg.register_class(stmt);

    reg.register_function("mysqli_prepare", fn_mysqli_prepare);
    reg.register_function("mysqli_stmt_bind_param", fn_mysqli_stmt_bind_param);
    reg.register_function("mysqli_stmt_execute", fn_mysqli_stmt_execute);
    reg.register_function("mysqli_stmt_bind_result", fn_mysqli_stmt_bind_result);
    reg.register_function("mysqli_stmt_fetch", fn_mysqli_stmt_fetch);
    reg.register_function("mysqli_stmt_get_result", fn_mysqli_stmt_get_result);
    reg.register_function("mysqli_stmt_close", fn_mysqli_stmt_close);
    reg.register_function("mysqli_stmt_num_rows", fn_mysqli_stmt_num_rows);
    reg.register_function("mysqli_stmt_affected_rows", fn_mysqli_stmt_affected_rows);

    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("mysqli_init", fn_init),
        ("mysqli_connect", fn_connect),
        ("mysqli_real_connect", fn_real_connect),
        ("mysqli_options", fn_options),
        ("mysqli_select_db", fn_select_db),
        ("mysqli_query", fn_query),
        ("mysqli_real_query", fn_query),
        ("mysqli_set_charset", fn_set_charset),
        ("mysqli_character_set_name", fn_charset_name),
        ("mysqli_real_escape_string", fn_escape),
        ("mysqli_escape_string", fn_escape),
        ("mysqli_error", fn_error),
        ("mysqli_errno", fn_errno),
        ("mysqli_sqlstate", fn_sqlstate),
        ("mysqli_insert_id", fn_insert_id),
        ("mysqli_affected_rows", fn_affected),
        ("mysqli_get_server_info", fn_server_info),
        ("mysqli_get_client_info", |_, _| {
            Ok(str_val("mysqlnd 8.4.0-phc"))
        }),
        ("mysqli_get_client_version", |_, _| Ok(PhpValue::Int(80400))),
        ("mysqli_close", fn_close),
        ("mysqli_ping", fn_ping),
        ("mysqli_more_results", |_, _| Ok(PhpValue::Bool(false))),
        ("mysqli_next_result", |_, _| Ok(PhpValue::Bool(false))),
        ("mysqli_fetch_object", fn_fetch_object),
        ("mysqli_fetch_assoc", fn_fetch_assoc),
        ("mysqli_fetch_row", fn_fetch_row),
        ("mysqli_fetch_array", fn_fetch_array),
        ("mysqli_fetch_field", fn_fetch_field),
        ("mysqli_num_rows", fn_num_rows),
        ("mysqli_num_fields", fn_num_fields),
        ("mysqli_data_seek", fn_data_seek),
        ("mysqli_free_result", fn_free),
        ("mysqli_report", fn_report),
        ("mysqli_connect_errno", fn_connect_errno),
        ("mysqli_connect_error", fn_connect_error),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }
}

fn state(iso: &mut RequestIsolate) -> &mut MysqliState {
    iso.ext_state.get_mut::<MysqliState>()
}

fn new_link(iso: &mut RequestIsolate) -> Result<ObjectId, VmSignal> {
    let id = iso.create_object("mysqli")?;
    let rid = iso.resources.insert(ConnHandle::default());
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    sync_props(iso, id);
    Ok(id)
}

fn conn_rid(iso: &mut RequestIsolate, id: ObjectId) -> Result<ResourceId, VmSignal> {
    iso.object_resource(id)
        .filter(|&rid| iso.resources.get_downcast::<ConnHandle>(rid).is_some())
        .ok_or_else(|| iso.throw_error("Error", "mysqli object is already closed"))
}

fn result_rid(iso: &mut RequestIsolate, id: ObjectId) -> Result<ResourceId, VmSignal> {
    iso.object_resource(id)
        .filter(|&rid| iso.resources.get_downcast::<ResultHandle>(rid).is_some())
        .ok_or_else(|| iso.throw_error("Error", "mysqli_result object is already closed"))
}

fn handle(iso: &mut RequestIsolate, rid: ResourceId) -> &mut ConnHandle {
    iso.resources
        .get_downcast_mut::<ConnHandle>(rid)
        .expect("checked mysqli handle")
}

fn result(iso: &mut RequestIsolate, rid: ResourceId) -> &mut ResultHandle {
    iso.resources
        .get_downcast_mut::<ResultHandle>(rid)
        .expect("checked mysqli_result")
}

fn obj_arg(iso: &mut RequestIsolate, ctx: &CallContext, i: usize) -> Result<ObjectId, VmSignal> {
    match ctx.arg(i) {
        Some(PhpValue::Object(id)) => Ok(*id),
        _ => Err(iso.throw_error(
            "TypeError",
            &format!("Argument #{} must be of type mysqli", i + 1),
        )),
    }
}

fn result_arg(iso: &mut RequestIsolate, ctx: &CallContext, i: usize) -> Result<ObjectId, VmSignal> {
    match ctx.arg(i) {
        Some(PhpValue::Object(id)) => Ok(*id),
        _ => Err(iso.throw_error(
            "TypeError",
            &format!("Argument #{} must be of type mysqli_result", i + 1),
        )),
    }
}

fn sync_props(iso: &mut RequestIsolate, id: ObjectId) {
    let rid = match iso.object_resource(id) {
        Some(r) => r,
        None => return,
    };
    let snap = iso.resources.get_downcast::<ConnHandle>(rid).map(|h| {
        (
            h.connect_errno,
            h.connect_error.clone(),
            h.errno,
            h.error.clone(),
            h.sqlstate.clone(),
            h.insert_id,
            h.affected_rows,
            h.server_info.clone(),
            h.charset.clone(),
        )
    });
    let Some((ceno, cerr, eno, err, state, iid, aff, info, cs)) = snap else {
        return;
    };
    iso.set_prop(id, "connect_errno", PhpValue::Int(ceno));
    iso.set_prop(
        id,
        "connect_error",
        if cerr.is_empty() {
            PhpValue::Null
        } else {
            str_val(cerr)
        },
    );
    iso.set_prop(id, "errno", PhpValue::Int(eno));
    iso.set_prop(id, "error", str_val(err));
    iso.set_prop(id, "sqlstate", str_val(state));
    iso.set_prop(
        id,
        "insert_id",
        if iid > i64::MAX as u64 {
            str_val(iid.to_string())
        } else {
            PhpValue::Int(iid as i64)
        },
    );
    iso.set_prop(id, "affected_rows", PhpValue::Int(aff));
    iso.set_prop(id, "server_info", str_val(info));
    iso.set_prop(id, "client_info", str_val("mysqlnd 8.4.0-phc"));
    iso.set_prop(id, "client_version", PhpValue::Int(80400));
    iso.set_prop(id, "host_info", str_val("via TCP/IP"));
    iso.set_prop(id, "protocol_version", PhpValue::Int(10));
    iso.set_prop(id, "character_set_name", str_val(cs));
}

fn report_mode(iso: &RequestIsolate) -> i64 {
    iso.ext_state
        .get::<MysqliState>()
        .map(|s| s.report)
        .unwrap_or(MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT)
}

fn fail_connect(
    iso: &mut RequestIsolate,
    id: ObjectId,
    code: i64,
    msg: String,
) -> Result<PhpValue, VmSignal> {
    let rid = conn_rid(iso, id)?;
    let h = handle(iso, rid);
    h.connect_errno = code;
    h.connect_error = msg.clone();
    h.errno = code;
    h.error = msg.clone();
    h.sqlstate = "HY000".into();
    let st = state(iso);
    st.connect_errno = code;
    st.connect_error = msg.clone();
    sync_props(iso, id);
    let report = report_mode(iso);
    if report & MYSQLI_REPORT_STRICT != 0 {
        return Err(iso.throw_error("mysqli_sql_exception", &msg));
    }
    if report & MYSQLI_REPORT_ERROR != 0 {
        iso.warn(&format!("mysqli_real_connect(): ({code}) {msg}"))?;
    }
    Ok(PhpValue::Bool(false))
}

fn fail_query(
    iso: &mut RequestIsolate,
    id: ObjectId,
    code: i64,
    msg: String,
    sqlstate: String,
) -> Result<PhpValue, VmSignal> {
    let rid = conn_rid(iso, id)?;
    let h = handle(iso, rid);
    h.errno = code;
    h.error = msg.clone();
    h.sqlstate = sqlstate;
    sync_props(iso, id);
    let report = report_mode(iso);
    if report & MYSQLI_REPORT_STRICT != 0 {
        return Err(iso.throw_error("mysqli_sql_exception", &msg));
    }
    if report & MYSQLI_REPORT_ERROR != 0 {
        iso.warn(&format!("mysqli_query(): ({code}) {msg}"))?;
    }
    Ok(PhpValue::Bool(false))
}

fn parse_mysql_err(e: mysql::Error) -> (i64, String, String) {
    match e {
        mysql::Error::MySqlError(m) => (i64::from(m.code), m.message, m.state),
        other => (2002, other.to_string(), "HY000".into()),
    }
}

type ConnectArgs = (String, String, String, String, u16, String, i64);
type RowValues = (Vec<String>, Vec<PhpValue>);

fn connect_inner(
    iso: &mut RequestIsolate,
    id: ObjectId,
    args: &ConnectArgs,
) -> Result<PhpValue, VmSignal> {
    let (host, user, pass, db, port, socket, flags) = args;
    let (port, flags) = (*port, *flags);
    if !iso.sandbox.allow_network {
        return fail_connect(
            iso,
            id,
            2002,
            "network access is disabled by the PHC sandbox (set allow_network in phc.toml)".into(),
        );
    }
    let rid = conn_rid(iso, id)?;
    let timeout = handle(iso, rid).connect_timeout;
    let init = handle(iso, rid).init_command.clone();
    let want_ssl = flags & MYSQLI_CLIENT_SSL != 0 || handle(iso, rid).ssl;
    if want_ssl {
        return fail_connect(
            iso,
            id,
            2026,
            "SSL connections are not configured for this mysqli build".into(),
        );
    }
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let port = if port == 0 { 3306 } else { port };
    let mut opts = OptsBuilder::new()
        .ip_or_hostname(Some(host))
        .tcp_port(port)
        .user(Some(user))
        .pass(Some(pass))
        .prefer_socket(false)
        .stmt_cache_size(Some(64));
    if !socket.is_empty() {
        opts = opts.socket(Some(socket.to_string()));
    }
    if !db.is_empty() {
        opts = opts.db_name(Some(db.to_string()));
    }
    if let Some(secs) = timeout {
        opts = opts.tcp_connect_timeout(Some(Duration::from_secs(secs.max(1))));
    }
    if let Some(cmd) = init {
        opts = opts.init(vec![cmd]);
    }
    if flags & MYSQLI_CLIENT_FOUND_ROWS != 0 {
        opts = opts.additional_capabilities(CapabilityFlags::CLIENT_FOUND_ROWS);
    }
    match Conn::new(opts) {
        Ok(mut conn) => {
            if let Err(e) = conn.query_drop("SET NAMES utf8mb4") {
                let (c, m, _) = parse_mysql_err(e);
                return fail_connect(iso, id, c, m);
            }
            let info = format!(
                "{}.{}.{}",
                conn.server_version().0,
                conn.server_version().1,
                conn.server_version().2
            );
            let h = handle(iso, rid);
            h.conn = Some(conn);
            h.connect_errno = 0;
            h.connect_error.clear();
            h.errno = 0;
            h.error.clear();
            h.sqlstate = "00000".into();
            h.server_info = info;
            h.charset = "utf8mb4".into();
            let st = state(iso);
            st.connect_errno = 0;
            st.connect_error.clear();
            sync_props(iso, id);
            Ok(PhpValue::Bool(true))
        }
        Err(e) => {
            let (c, m, _) = parse_mysql_err(e);
            fail_connect(iso, id, c, m)
        }
    }
}

fn query_inner(iso: &mut RequestIsolate, id: ObjectId, sql: &str) -> Result<PhpValue, VmSignal> {
    let rid = conn_rid(iso, id)?;
    if handle(iso, rid).conn.is_none() {
        return fail_query(
            iso,
            id,
            2006,
            "MySQL server has gone away".into(),
            "HY000".into(),
        );
    }
    let cap = iso.remaining_memory() / 2;
    enum Outcome {
        Rows {
            names: Vec<String>,
            tables: Vec<String>,
            types: Vec<i64>,
            rows: Vec<Vec<PhpValue>>,
            affected: i64,
            insert_id: u64,
        },
        Ok {
            affected: i64,
            insert_id: u64,
        },
        Fail(mysql::Error),
        TooBig,
    }
    enum Collected {
        Ready {
            columns: Vec<mysql::Column>,
            rows: Vec<Vec<PhpValue>>,
        },
        Fail(mysql::Error),
        TooBig,
    }
    let collected = {
        let conn = handle(iso, rid).conn.as_mut().expect("connected");
        let query = conn.query_iter(sql);
        match query {
            Ok(mut result) => {
                let columns = result.columns().as_ref().to_vec();
                let mut rows = Vec::new();
                let mut bytes = 0usize;
                let mut fail = None;
                let mut too_big = false;
                if !columns.is_empty() {
                    for row in result.by_ref() {
                        let row = match row {
                            Ok(r) => r,
                            Err(e) => {
                                fail = Some(e);
                                break;
                            }
                        };
                        let mut out = Vec::with_capacity(columns.len());
                        for i in 0..columns.len() {
                            let v = php_from_value(row.as_ref(i).unwrap_or(&Value::NULL));
                            bytes += value_bytes(&v);
                            if bytes > cap {
                                too_big = true;
                                break;
                            }
                            out.push(v);
                        }
                        if too_big || fail.is_some() {
                            break;
                        }
                        rows.push(out);
                    }
                }
                drop(result);
                if let Some(e) = fail {
                    Collected::Fail(e)
                } else if too_big {
                    Collected::TooBig
                } else {
                    Collected::Ready { columns, rows }
                }
            }
            Err(e) => Collected::Fail(e),
        }
    };
    let outcome = match collected {
        Collected::Fail(e) => Outcome::Fail(e),
        Collected::TooBig => Outcome::TooBig,
        Collected::Ready { columns, rows } => {
            let conn = handle(iso, rid).conn.as_ref().expect("connected");
            let insert_id = conn.last_insert_id();
            if columns.is_empty() {
                Outcome::Ok {
                    affected: conn.affected_rows() as i64,
                    insert_id,
                }
            } else {
                Outcome::Rows {
                    names: columns.iter().map(|c| c.name_str().into_owned()).collect(),
                    tables: columns.iter().map(|c| c.table_str().into_owned()).collect(),
                    types: columns
                        .iter()
                        .map(|c| i64::from(c.column_type() as u8))
                        .collect(),
                    affected: rows.len() as i64,
                    insert_id,
                    rows,
                }
            }
        }
    };
    match outcome {
        Outcome::Fail(e) => {
            let (c, m, s) = parse_mysql_err(e);
            fail_query(iso, id, c, m, s)
        }
        Outcome::TooBig => fail_query(
            iso,
            id,
            2008,
            "result set exceeds the PHC memory limit".into(),
            "HY001".into(),
        ),
        Outcome::Ok {
            affected,
            insert_id,
        } => {
            let h = handle(iso, rid);
            h.errno = 0;
            h.error.clear();
            h.sqlstate = "00000".into();
            h.affected_rows = affected;
            h.insert_id = insert_id;
            sync_props(iso, id);
            Ok(PhpValue::Bool(true))
        }
        Outcome::Rows {
            names,
            tables,
            types,
            rows,
            affected,
            insert_id,
        } => {
            let h = handle(iso, rid);
            h.errno = 0;
            h.error.clear();
            h.sqlstate = "00000".into();
            h.affected_rows = affected;
            h.insert_id = insert_id;
            sync_props(iso, id);
            let nfields = names.len() as i64;
            let nrows = rows.len() as i64;
            let res_id = iso.create_object("mysqli_result")?;
            let rrid = iso.resources.insert(ResultHandle {
                columns: names,
                rows,
                cursor: 0,
                field_cursor: 0,
                types,
                tables,
            });
            if let Some(o) = iso.arena.get_mut(res_id) {
                o.set_native_resource(Some(rrid));
            }
            iso.set_prop(res_id, "num_rows", PhpValue::Int(nrows));
            iso.set_prop(res_id, "field_count", PhpValue::Int(nfields));
            Ok(PhpValue::Object(res_id))
        }
    }
}

fn php_from_value(v: &Value) -> PhpValue {
    match v {
        Value::NULL => PhpValue::Null,
        Value::Bytes(b) => bytes_val(b),
        Value::Int(i) => str_val(i.to_string()),
        Value::UInt(u) => str_val(u.to_string()),
        Value::Float(f) => str_val(format!("{f}")),
        Value::Double(f) => str_val(format!("{f}")),
        Value::Date(y, m, d, h, min, s, us) => {
            if *h == 0 && *min == 0 && *s == 0 && *us == 0 {
                str_val(format!("{y:04}-{m:02}-{d:02}"))
            } else if *us == 0 {
                str_val(format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}"))
            } else {
                str_val(format!(
                    "{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}"
                ))
            }
        }
        Value::Time(neg, d, h, min, s, us) => {
            let sign = if *neg { "-" } else { "" };
            let hours = i64::from(*d) * 24 + i64::from(*h);
            if *us == 0 {
                str_val(format!("{sign}{hours}:{min:02}:{s:02}"))
            } else {
                str_val(format!("{sign}{hours}:{min:02}:{s:02}.{us:06}"))
            }
        }
    }
}

fn mysql_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\u{1a}' => out.push_str("\\Z"),
            other => out.push(other),
        }
    }
    out
}

fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn fetch_row_values(iso: &mut RequestIsolate, id: ObjectId) -> Result<Option<RowValues>, VmSignal> {
    let rid = result_rid(iso, id)?;
    let r = result(iso, rid);
    if r.cursor >= r.rows.len() {
        return Ok(None);
    }
    let row = r.rows[r.cursor].clone();
    let cols = r.columns.clone();
    r.cursor += 1;
    Ok(Some((cols, row)))
}

fn fetch_assoc_val(iso: &mut RequestIsolate, id: ObjectId) -> Result<PhpValue, VmSignal> {
    Ok(match fetch_row_values(iso, id)? {
        None => PhpValue::Null,
        Some((cols, row)) => {
            let mut a = PhpArray::with_capacity(cols.len());
            for (k, v) in cols.into_iter().zip(row) {
                a.insert(ArrayKey::from_str_canonical(&k), v);
            }
            arr_val(a)
        }
    })
}

fn fetch_num_val(iso: &mut RequestIsolate, id: ObjectId) -> Result<PhpValue, VmSignal> {
    Ok(match fetch_row_values(iso, id)? {
        None => PhpValue::Null,
        Some((_, row)) => arr_val(PhpArray::from_vec(row)),
    })
}

fn fetch_object_val(iso: &mut RequestIsolate, id: ObjectId) -> Result<PhpValue, VmSignal> {
    Ok(match fetch_row_values(iso, id)? {
        None => PhpValue::Null,
        Some((cols, row)) => {
            let oid = iso.create_object("stdclass")?;
            for (k, v) in cols.into_iter().zip(row) {
                iso.set_prop(oid, &k, v);
            }
            PhpValue::Object(oid)
        }
    })
}

fn fetch_field_val(iso: &mut RequestIsolate, id: ObjectId) -> Result<PhpValue, VmSignal> {
    let rid = result_rid(iso, id)?;
    let (name, table, ty) = {
        let r = result(iso, rid);
        if r.field_cursor >= r.columns.len() {
            return Ok(PhpValue::Bool(false));
        }
        let i = r.field_cursor;
        r.field_cursor += 1;
        (
            r.columns[i].clone(),
            r.tables.get(i).cloned().unwrap_or_default(),
            r.types.get(i).copied().unwrap_or(253),
        )
    };
    let oid = iso.create_object("stdclass")?;
    iso.set_prop(oid, "name", str_val(&name));
    iso.set_prop(oid, "orgname", str_val(&name));
    iso.set_prop(oid, "table", str_val(&table));
    iso.set_prop(oid, "orgtable", str_val(&table));
    iso.set_prop(oid, "def", str_val(""));
    iso.set_prop(oid, "db", str_val(""));
    iso.set_prop(oid, "catalog", str_val("def"));
    iso.set_prop(oid, "max_length", PhpValue::Int(0));
    iso.set_prop(oid, "length", PhpValue::Int(0));
    iso.set_prop(oid, "charsetnr", PhpValue::Int(224));
    iso.set_prop(oid, "flags", PhpValue::Int(0));
    iso.set_prop(oid, "type", PhpValue::Int(ty));
    iso.set_prop(oid, "decimals", PhpValue::Int(0));
    Ok(PhpValue::Object(oid))
}

fn connect_args(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    base: usize,
) -> Result<ConnectArgs, VmSignal> {
    Ok((
        arg_str(iso, ctx, base)?,
        arg_str(iso, ctx, base + 1)?,
        arg_str(iso, ctx, base + 2)?,
        match ctx.arg(base + 3) {
            None | Some(PhpValue::Null) => String::new(),
            Some(v) => v.to_php_string(),
        },
        arg_int(ctx, base + 4, 3306).clamp(0, 65535) as u16,
        match ctx.arg(base + 5) {
            None | Some(PhpValue::Null) => String::new(),
            Some(v) => v.to_php_string(),
        },
        arg_int(ctx, base + 6, 0),
    ))
}

fn fn_init(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Object(new_link(iso)?))
}

fn fn_connect(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = new_link(iso)?;
    let args = connect_args(iso, ctx, 0)?;
    match connect_inner(iso, id, &args)? {
        PhpValue::Bool(false) => Ok(PhpValue::Bool(false)),
        _ => Ok(PhpValue::Object(id)),
    }
}

fn mysqli_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let rid = iso.resources.insert(ConnHandle::default());
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    sync_props(iso, id);
    if ctx.arg(0).is_none() {
        return Ok(PhpValue::Null);
    }
    let args = connect_args(iso, ctx, 0)?;
    connect_inner(iso, id, &args)?;
    Ok(PhpValue::Null)
}

fn fn_real_connect(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let args = connect_args(iso, ctx, 1)?;
    connect_inner(iso, id, &args)
}

fn method_real_connect(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let args = connect_args(iso, ctx, 0)?;
    connect_inner(iso, id, &args)
}

fn apply_option(
    iso: &mut RequestIsolate,
    id: ObjectId,
    opt: i64,
    value: &PhpValue,
) -> Result<bool, VmSignal> {
    let rid = conn_rid(iso, id)?;
    let h = handle(iso, rid);
    match opt {
        MYSQLI_OPT_CONNECT_TIMEOUT => {
            h.connect_timeout = Some(value.to_int().max(0) as u64);
            Ok(true)
        }
        MYSQLI_INIT_COMMAND => {
            h.init_command = Some(value.to_php_string());
            Ok(true)
        }
        MYSQLI_SET_CHARSET_NAME => {
            h.charset = value.to_php_string();
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn fn_options(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let opt = arg_int(ctx, 1, 0);
    let v = ctx.arg_or_null(2);
    Ok(PhpValue::Bool(apply_option(iso, id, opt, &v)?))
}

fn method_options(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let opt = arg_int(ctx, 0, 0);
    let v = ctx.arg_or_null(1);
    Ok(PhpValue::Bool(apply_option(iso, id, opt, &v)?))
}

fn select_db_inner(iso: &mut RequestIsolate, id: ObjectId, db: &str) -> Result<PhpValue, VmSignal> {
    query_inner(iso, id, &format!("USE {}", quote_ident(db)))
}

fn fn_select_db(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let db = arg_str(iso, ctx, 1)?;
    select_db_inner(iso, id, &db)
}

fn method_select_db(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let db = arg_str(iso, ctx, 0)?;
    select_db_inner(iso, id, &db)
}

fn fn_query(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let sql = arg_str(iso, ctx, 1)?;
    query_inner(iso, id, &sql)
}

fn method_query(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let sql = arg_str(iso, ctx, 0)?;
    query_inner(iso, id, &sql)
}

fn set_charset_inner(
    iso: &mut RequestIsolate,
    id: ObjectId,
    charset: &str,
) -> Result<PhpValue, VmSignal> {
    let r = query_inner(iso, id, &format!("SET NAMES {}", quote_ident(charset)))?;
    if r.is_truthy() {
        let rid = conn_rid(iso, id)?;
        handle(iso, rid).charset = charset.to_string();
        sync_props(iso, id);
        Ok(PhpValue::Bool(true))
    } else {
        Ok(r)
    }
}

fn fn_set_charset(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let cs = arg_str(iso, ctx, 1)?;
    set_charset_inner(iso, id, &cs)
}

fn method_set_charset(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let cs = arg_str(iso, ctx, 0)?;
    set_charset_inner(iso, id, &cs)
}

fn fn_charset_name(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).charset.clone()))
}

fn method_charset_name(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).charset.clone()))
}

fn fn_escape(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let _ = conn_rid(iso, id)?;
    Ok(str_val(mysql_escape(&arg_str(iso, ctx, 1)?)))
}

fn method_escape(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let _ = conn_rid(iso, id)?;
    Ok(str_val(mysql_escape(&arg_str(iso, ctx, 0)?)))
}

fn fn_error(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).error.clone()))
}
fn method_error(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(str_val(""));
    };
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).error.clone()))
}
fn fn_errno(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).errno))
}
fn method_errno(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Int(0));
    };
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).errno))
}
fn fn_sqlstate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).sqlstate.clone()))
}
fn method_sqlstate(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(str_val("00000"));
    };
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).sqlstate.clone()))
}
fn fn_insert_id(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).insert_id as i64))
}
fn method_insert_id(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Int(0));
    };
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).insert_id as i64))
}
fn fn_affected(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).affected_rows))
}
fn method_affected(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Int(0));
    };
    let rid = conn_rid(iso, id)?;
    Ok(PhpValue::Int(handle(iso, rid).affected_rows))
}
fn fn_server_info(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).server_info.clone()))
}
fn method_server_info(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(str_val(""));
    };
    let rid = conn_rid(iso, id)?;
    Ok(str_val(handle(iso, rid).server_info.clone()))
}

fn fn_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    close_inner(iso, id)
}
fn method_close(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    close_inner(iso, id)
}
fn close_inner(iso: &mut RequestIsolate, id: ObjectId) -> NativeResult {
    let rid = conn_rid(iso, id)?;
    handle(iso, rid).conn = None;
    Ok(PhpValue::Bool(true))
}

fn fn_ping(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = obj_arg(iso, ctx, 0)?;
    ping_inner(iso, id)
}
fn method_ping(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    ping_inner(iso, id)
}
fn ping_inner(iso: &mut RequestIsolate, id: ObjectId) -> NativeResult {
    query_inner(iso, id, "DO 1").map(|v| PhpValue::Bool(v.is_truthy()))
}

fn require_this(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    kind: &str,
) -> Result<ObjectId, VmSignal> {
    this.ok_or_else(|| iso.throw_error("Error", &format!("{kind} object is already closed")))
}

fn fn_fetch_object(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    fetch_object_val(iso, id)
}
fn method_fetch_object(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    fetch_object_val(iso, id)
}
fn fn_fetch_assoc(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    fetch_assoc_val(iso, id)
}
fn method_fetch_assoc(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    fetch_assoc_val(iso, id)
}
fn fn_fetch_row(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    fetch_num_val(iso, id)
}
fn method_fetch_row(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    fetch_num_val(iso, id)
}
fn fn_fetch_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    let mode = arg_int(ctx, 1, MYSQLI_BOTH);
    fetch_array_mode(iso, id, mode)
}
fn method_fetch_array(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    fetch_array_mode(iso, id, arg_int(ctx, 0, MYSQLI_BOTH))
}
fn fetch_array_mode(iso: &mut RequestIsolate, id: ObjectId, mode: i64) -> NativeResult {
    match fetch_row_values(iso, id)? {
        None => Ok(PhpValue::Null),
        Some((cols, row)) => {
            let mut a = PhpArray::new();
            for (i, (k, v)) in cols.into_iter().zip(row).enumerate() {
                if mode & MYSQLI_NUM != 0 {
                    a.insert(ArrayKey::Int(i as i64), v.clone());
                }
                if mode & MYSQLI_ASSOC != 0 {
                    a.insert(ArrayKey::from_str_canonical(&k), v);
                }
            }
            Ok(arr_val(a))
        }
    }
}
fn fn_fetch_field(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    fetch_field_val(iso, id)
}
fn method_fetch_field(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    fetch_field_val(iso, id)
}
fn fn_num_rows(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    let rid = result_rid(iso, id)?;
    Ok(PhpValue::Int(result(iso, rid).rows.len() as i64))
}
fn method_num_rows(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    let rid = result_rid(iso, id)?;
    Ok(PhpValue::Int(result(iso, rid).rows.len() as i64))
}
fn fn_num_fields(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    let rid = result_rid(iso, id)?;
    Ok(PhpValue::Int(result(iso, rid).columns.len() as i64))
}
fn method_num_fields(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    let rid = result_rid(iso, id)?;
    Ok(PhpValue::Int(result(iso, rid).columns.len() as i64))
}
fn fn_data_seek(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    data_seek_inner(iso, id, arg_int(ctx, 1, 0))
}
fn method_data_seek(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = require_this(iso, this, "mysqli_result")?;
    data_seek_inner(iso, id, arg_int(ctx, 0, 0))
}
fn data_seek_inner(iso: &mut RequestIsolate, id: ObjectId, offset: i64) -> NativeResult {
    let rid = result_rid(iso, id)?;
    let r = result(iso, rid);
    if offset < 0 || offset as usize > r.rows.len() {
        return Ok(PhpValue::Bool(false));
    }
    r.cursor = offset as usize;
    Ok(PhpValue::Bool(true))
}
fn fn_free(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let id = result_arg(iso, ctx, 0)?;
    if let Some(rid) = iso.object_resource(id) {
        iso.resources.remove(rid);
    }
    Ok(PhpValue::Null)
}
fn method_free(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    if let Some(id) = this
        && let Some(rid) = iso.object_resource(id)
    {
        iso.resources.remove(rid);
    }
    Ok(PhpValue::Null)
}

fn fn_report(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    state(iso).report = arg_int(ctx, 0, MYSQLI_REPORT_OFF);
    Ok(PhpValue::Bool(true))
}
fn fn_connect_errno(iso: &mut RequestIsolate, _: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(state(iso).connect_errno))
}
fn fn_connect_error(iso: &mut RequestIsolate, _: &mut CallContext) -> NativeResult {
    let s = &state(iso).connect_error;
    Ok(if s.is_empty() {
        PhpValue::Null
    } else {
        str_val(s.clone())
    })
}

struct MysqliStmtState {
    conn_rid: ResourceId,
    query: String,
    param_count: usize,
    bound_params: Vec<Value>,
    result_rows: Vec<Vec<PhpValue>>,
    result_cols: Vec<String>,
    cursor: usize,
    affected_rows: i64,
    errno: i64,
    error: String,
}

impl PhpResource for MysqliStmtState {
    fn estimated_bytes(&self) -> usize {
        self.query.len() + self.bound_params.len() * 32 + self.result_rows.len() * 64
    }
    fn resource_type(&self) -> &'static str {
        "mysqli_stmt"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn count_placeholders(sql: &str) -> usize {
    sql.bytes().filter(|&b| b == b'?').count()
}

fn create_stmt(iso: &mut RequestIsolate, conn_rid: ResourceId, query: String) -> NativeResult {
    let param_count = count_placeholders(&query);
    let rid = iso.resources.insert(MysqliStmtState {
        conn_rid,
        query,
        param_count,
        bound_params: Vec::new(),
        result_rows: Vec::new(),
        result_cols: Vec::new(),
        cursor: 0,
        affected_rows: 0,
        errno: 0,
        error: String::new(),
    });
    let oid = iso.create_object("mysqli_stmt")?;
    if let Some(o) = iso.arena.get_mut(oid) {
        o.set_native_resource(Some(rid));
    }
    iso.set_prop(oid, "param_count", PhpValue::Int(param_count as i64));
    iso.set_prop(oid, "num_rows", PhpValue::Int(0));
    iso.set_prop(oid, "affected_rows", PhpValue::Int(0));
    iso.set_prop(oid, "errno", PhpValue::Int(0));
    iso.set_prop(oid, "error", str_val(""));
    Ok(PhpValue::Object(oid))
}

fn method_prepare(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(conn_rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let query = arg_str(iso, ctx, 0)?;
    create_stmt(iso, conn_rid, query)
}

fn fn_mysqli_prepare(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(conn_rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let query = arg_str(iso, ctx, 1)?;
    create_stmt(iso, conn_rid, query)
}

fn stmt_bind_param_impl(
    iso: &mut RequestIsolate,
    stmt_rid: ResourceId,
    types: &str,
    params: &[PhpValue],
) -> Result<bool, VmSignal> {
    if types.len() != params.len() {
        return Err(iso.throw_error(
            "ArgumentCountError",
            "mysqli_stmt::bind_param(): The number of elements in the type definition string must match the number of bind variables",
        ));
    }
    let Some(st) = iso.resources.get_downcast_mut::<MysqliStmtState>(stmt_rid) else {
        return Ok(false);
    };
    if types.len() != st.param_count {
        return Err(iso.throw_error(
            "ValueError",
            "mysqli_stmt::bind_param(): Number of variables doesn't match number of parameters in prepared statement",
        ));
    }
    let mut vals = Vec::with_capacity(params.len());
    for (ch, p) in types.bytes().zip(params.iter()) {
        let v = if matches!(p, PhpValue::Null) {
            Value::NULL
        } else {
            match ch {
                b'i' => Value::Int(p.to_int()),
                b'd' => Value::Double(p.to_float()),
                b's' | b'b' => Value::Bytes(p.to_php_string().into_bytes()),
                _ => Value::Bytes(p.to_php_string().into_bytes()),
            }
        };
        vals.push(v);
    }
    st.bound_params = vals;
    Ok(true)
}

fn method_stmt_bind_param(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let types = arg_str(iso, ctx, 0)?;
    let params: Vec<PhpValue> = ctx.args.iter().skip(1).cloned().collect();
    Ok(PhpValue::Bool(stmt_bind_param_impl(
        iso, rid, &types, &params,
    )?))
}

fn fn_mysqli_stmt_bind_param(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let types = arg_str(iso, ctx, 1)?;
    let params: Vec<PhpValue> = ctx.args.iter().skip(2).cloned().collect();
    Ok(PhpValue::Bool(stmt_bind_param_impl(
        iso, rid, &types, &params,
    )?))
}

fn stmt_execute_impl(
    iso: &mut RequestIsolate,
    stmt_oid: ObjectId,
    stmt_rid: ResourceId,
    override_params: Option<Vec<Value>>,
) -> NativeResult {
    let (conn_rid, query, params) = {
        let Some(st) = iso.resources.get_downcast_mut::<MysqliStmtState>(stmt_rid) else {
            return Ok(PhpValue::Bool(false));
        };
        if let Some(p) = override_params {
            st.bound_params = p;
        }
        (st.conn_rid, st.query.clone(), st.bound_params.clone())
    };

    type StmtExecOk = (Vec<String>, Vec<Vec<PhpValue>>, i64);
    let exec_res: Result<StmtExecOk, String> = {
        let Some(ch) = iso.resources.get_downcast_mut::<ConnHandle>(conn_rid) else {
            return Ok(PhpValue::Bool(false));
        };
        let Some(conn) = ch.conn.as_mut() else {
            return Ok(PhpValue::Bool(false));
        };
        match conn.exec_iter(query, params) {
            Ok(mut res) => {
                let cols: Vec<String> = res
                    .columns()
                    .as_ref()
                    .iter()
                    .map(|c| c.name_str().into_owned())
                    .collect();
                let affected = res.affected_rows() as i64;
                let mut rows = Vec::new();
                for row in res.by_ref().flatten() {
                    let mut vals = Vec::with_capacity(row.len());
                    for i in 0..row.len() {
                        let val = match row.as_ref(i) {
                            Some(Value::NULL) | None => PhpValue::Null,
                            Some(Value::Int(n)) => PhpValue::Int(*n),
                            Some(Value::UInt(n)) => PhpValue::Int(*n as i64),
                            Some(Value::Float(f)) => PhpValue::Float(*f as f64),
                            Some(Value::Double(f)) => PhpValue::Float(*f),
                            Some(Value::Bytes(b)) => bytes_val(b),
                            Some(other) => str_val(format!("{other:?}")),
                        };
                        vals.push(val);
                    }
                    rows.push(vals);
                }
                Ok((cols, rows, affected))
            }
            Err(e) => Err(e.to_string()),
        }
    };

    match exec_res {
        Ok((cols, rows, affected)) => {
            let num_rows = rows.len() as i64;
            if let Some(st) = iso.resources.get_downcast_mut::<MysqliStmtState>(stmt_rid) {
                st.result_cols = cols;
                st.result_rows = rows;
                st.cursor = 0;
                st.affected_rows = affected;
                st.errno = 0;
                st.error.clear();
            }
            iso.set_prop(stmt_oid, "num_rows", PhpValue::Int(num_rows));
            iso.set_prop(stmt_oid, "affected_rows", PhpValue::Int(affected));
            iso.set_prop(stmt_oid, "errno", PhpValue::Int(0));
            iso.set_prop(stmt_oid, "error", str_val(""));
            Ok(PhpValue::Bool(true))
        }
        Err(msg) => {
            if let Some(st) = iso.resources.get_downcast_mut::<MysqliStmtState>(stmt_rid) {
                st.errno = 1;
                st.error = msg.clone();
            }
            iso.set_prop(stmt_oid, "errno", PhpValue::Int(1));
            iso.set_prop(stmt_oid, "error", str_val(msg));
            Ok(PhpValue::Bool(false))
        }
    }
}

fn method_stmt_execute(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let override_params = match ctx.arg(0) {
        Some(PhpValue::Array(arr)) => Some(
            arr.values()
                .map(|v| Value::Bytes(v.to_php_string().into_bytes()))
                .collect(),
        ),
        _ => None,
    };
    stmt_execute_impl(iso, oid, rid, override_params)
}

fn fn_mysqli_stmt_execute(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let override_params = match ctx.arg(1) {
        Some(PhpValue::Array(arr)) => Some(
            arr.values()
                .map(|v| Value::Bytes(v.to_php_string().into_bytes()))
                .collect(),
        ),
        _ => None,
    };
    stmt_execute_impl(iso, oid, rid, override_params)
}

fn method_stmt_bind_result(
    _iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Bool(true))
}

fn fn_mysqli_stmt_bind_result(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(true))
}

fn method_stmt_fetch(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Null);
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Null);
    };
    if let Some(st) = iso.resources.get_downcast_mut::<MysqliStmtState>(rid)
        && st.cursor < st.result_rows.len()
    {
        st.cursor += 1;
        return Ok(PhpValue::Bool(true));
    }
    Ok(PhpValue::Null)
}

fn fn_mysqli_stmt_fetch(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Null);
    };
    method_stmt_fetch(iso, Some(oid), ctx)
}

fn method_stmt_get_result(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Bool(false));
    };
    let (cols, rows) = match iso.resources.get_downcast::<MysqliStmtState>(rid) {
        Some(st) => (st.result_cols.clone(), st.result_rows.clone()),
        None => return Ok(PhpValue::Bool(false)),
    };
    let mut out = PhpArray::new();
    for row in rows {
        let mut r = PhpArray::new();
        for (c, v) in cols.iter().zip(row) {
            r.insert(ArrayKey::from_str_canonical(c), v);
        }
        out.push(arr_val(r));
    }
    Ok(arr_val(out))
}

fn fn_mysqli_stmt_get_result(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    method_stmt_get_result(iso, Some(oid), ctx)
}

fn method_stmt_close(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    if let Some(oid) = this
        && let Some(rid) = iso.object_resource(oid)
    {
        iso.resources.remove(rid);
    }
    Ok(PhpValue::Bool(true))
}

fn fn_mysqli_stmt_close(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    method_stmt_close(iso, Some(oid), ctx)
}

fn method_stmt_num_rows(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Int(0));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Int(0));
    };
    let n = iso
        .resources
        .get_downcast::<MysqliStmtState>(rid)
        .map_or(0, |st| st.result_rows.len() as i64);
    Ok(PhpValue::Int(n))
}

fn fn_mysqli_stmt_num_rows(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Int(0));
    };
    method_stmt_num_rows(iso, Some(oid), ctx)
}

fn method_stmt_affected_rows(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let Some(oid) = this else {
        return Ok(PhpValue::Int(0));
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Int(0));
    };
    let n = iso
        .resources
        .get_downcast::<MysqliStmtState>(rid)
        .map_or(0, |st| st.affected_rows);
    Ok(PhpValue::Int(n))
}

fn fn_mysqli_stmt_affected_rows(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Int(0));
    };
    method_stmt_affected_rows(iso, Some(oid), ctx)
}
