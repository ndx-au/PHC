//! Database drivers behind PDO: SQLite (rusqlite, bundled) and PostgreSQL (`postgres` crate,
//! rustls TLS, host-level connection pool). No libpq, no C extension API.

use crate::date::Zone;
use phc_value::PhpValue;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{Format, FromSql, IsNull, Kind, ToSql, Type, to_sql_checked};
use std::collections::HashMap;
use std::error::Error as StdError;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

type BoxErr = Box<dyn StdError + Sync + Send>;

#[derive(Debug, Clone)]
pub struct DbError {
    pub sqlstate: String,
    pub code: i64,
    pub message: String,
}

impl DbError {
    pub fn new(sqlstate: &str, code: i64, message: impl Into<String>) -> Self {
        Self {
            sqlstate: sqlstate.into(),
            code,
            message: message.into(),
        }
    }

    /// PDO's `SQLSTATE[xxxxx]: Description: code message` format.
    pub fn pdo_message(&self) -> String {
        format!(
            "SQLSTATE[{}]: {}: {} {}",
            self.sqlstate,
            describe_sqlstate(&self.sqlstate),
            self.code,
            self.message
        )
    }
}

pub fn describe_sqlstate(s: &str) -> &'static str {
    match s {
        "23000" => "Integrity constraint violation",
        "23502" => "Not null violation",
        "23503" => "Foreign key violation",
        "23505" => "Unique violation",
        "23514" => "Check violation",
        "42P01" => "Undefined table",
        "42703" => "Undefined column",
        "42601" => "Syntax error",
        "42883" => "Undefined function",
        "22P02" => "Invalid text representation",
        "22001" => "String data, right truncated",
        "22003" => "Numeric value out of range",
        "22007" => "Invalid datetime format",
        "22008" => "Datetime field overflow",
        "22012" => "Division by zero",
        "25P02" => "In failed sql transaction",
        "40001" => "Serialization failure",
        "40P01" => "Deadlock detected",
        "57014" => "Query canceled",
        "HY093" => "Invalid parameter number",
        "08006" | "08001" => "Connection failure",
        _ => "General error",
    }
}

#[derive(Debug, Clone)]
pub enum ParamVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub native_type: String,
}

#[derive(Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<PhpValue>>,
    pub affected: i64,
}

// ----- placeholder rewriting -----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamRef {
    Pos(usize),
    Named(String),
}

#[derive(Debug, Clone)]
pub struct Rewritten {
    pub sql: String,
    /// Backend parameter n (1-based `$n`/`?n`) is `params[n - 1]`.
    pub params: Vec<ParamRef>,
}

/// Rewrites PDO placeholders (`?`, `:name`) to numbered ones (`$1` for PostgreSQL, `?1` for
/// SQLite), skipping string literals, quoted identifiers, dollar quotes, comments and `::` casts.
/// `??` is PDO's escape for a literal `?` (jsonb operators).
pub fn rewrite_placeholders(sql: &str, dollar: bool) -> Result<Rewritten, DbError> {
    let b = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 8);
    let mut params: Vec<ParamRef> = Vec::new();
    let mut named_index: HashMap<String, usize> = HashMap::new();
    let (mut saw_pos, mut saw_named) = (false, false);
    let mut i = 0;
    let mark = |n: usize| {
        if dollar {
            format!("${n}")
        } else {
            format!("?{n}")
        }
    };
    while i < b.len() {
        let c = b[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let escape_backslash = c == b'\'' && i > 0 && matches!(b[i - 1], b'e' | b'E');
                let start = i;
                i += 1;
                while i < b.len() {
                    if escape_backslash && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == c {
                        if b.get(i + 1) == Some(&c) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.push_str(&sql[start..i]);
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                let end = sql[i..].find('\n').map(|e| i + e).unwrap_or(b.len());
                out.push_str(&sql[i..end]);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = sql[i + 2..]
                    .find("*/")
                    .map(|e| i + 2 + e + 2)
                    .unwrap_or(b.len());
                out.push_str(&sql[i..end]);
                i = end;
            }
            b'$' if dollar => {
                // Dollar-quoted string: $tag$ ... $tag$
                let tag_end = sql[i + 1..].find('$').map(|e| i + 1 + e);
                match tag_end {
                    Some(te)
                        if sql[i + 1..te]
                            .bytes()
                            .all(|x| x.is_ascii_alphanumeric() || x == b'_')
                            && !sql[i + 1..te].starts_with(|ch: char| ch.is_ascii_digit()) =>
                    {
                        let tag = &sql[i..=te];
                        let body_end = sql[te + 1..]
                            .find(tag)
                            .map(|e| te + 1 + e + tag.len())
                            .unwrap_or(b.len());
                        out.push_str(&sql[i..body_end]);
                        i = body_end;
                    }
                    _ => {
                        out.push('$');
                        i += 1;
                    }
                }
            }
            b'?' => {
                if b.get(i + 1) == Some(&b'?') {
                    out.push('?');
                    i += 2;
                    continue;
                }
                saw_pos = true;
                let n = params
                    .iter()
                    .filter(|p| matches!(p, ParamRef::Pos(_)))
                    .count();
                params.push(ParamRef::Pos(n));
                out.push_str(&mark(params.len()));
                i += 1;
            }
            b':' if b.get(i + 1) == Some(&b':') => {
                out.push_str("::");
                i += 2;
            }
            b':' if b
                .get(i + 1)
                .is_some_and(|x| x.is_ascii_alphanumeric() || *x == b'_') =>
            {
                let start = i + 1;
                let mut j = start;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                let name = sql[start..j].to_string();
                saw_named = true;
                let n = match named_index.get(&name) {
                    Some(n) => *n,
                    None => {
                        params.push(ParamRef::Named(name.clone()));
                        named_index.insert(name, params.len());
                        params.len()
                    }
                };
                out.push_str(&mark(n));
                i = j;
            }
            _ => {
                let ch_len = sql[i..].chars().next().map(char::len_utf8).unwrap_or(1);
                out.push_str(&sql[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    if saw_pos && saw_named {
        return Err(DbError::new(
            "HY093",
            0,
            "Invalid parameter number: mixed named and positional parameters",
        ));
    }
    Ok(Rewritten { sql: out, params })
}

// ----- connections -----

pub enum Backend {
    Busy(&'static str),
    Sqlite(rusqlite::Connection),
    Pg(Box<PgConn>),
}

impl Backend {
    pub fn configure_budget(
        &mut self,
        deadline: Option<Instant>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(), DbError> {
        match self {
            Self::Busy(_) => {}
            Self::Sqlite(conn) => {
                let budget = deadline.map_or(Duration::from_secs(5), |d| {
                    d.saturating_duration_since(Instant::now())
                        .min(Duration::from_secs(5))
                });
                conn.busy_timeout(budget).map_err(sqlite_err)?;
                conn.progress_handler(
                    1000,
                    Some(move || {
                        cancelled.load(Ordering::Relaxed)
                            || deadline.is_some_and(|d| Instant::now() >= d)
                    }),
                )
                .map_err(sqlite_err)?;
            }
            Self::Pg(conn) => {
                conn.deadline = deadline;
                if let Some(client) = conn.client.as_ref() {
                    conn.watchdog = DeadlineWatch::start(
                        client.cancel_token(),
                        deadline,
                        cancelled,
                        conn.tls.clone(),
                    );
                }
            }
        }
        Ok(())
    }

    pub fn driver_name(&self) -> &'static str {
        match self {
            Backend::Busy(name) => name,
            Backend::Sqlite(_) => "sqlite",
            Backend::Pg(_) => "pgsql",
        }
    }

    pub fn run(
        &mut self,
        sql: &Rewritten,
        params: Vec<ParamVal>,
        max_bytes: usize,
    ) -> Result<ResultSet, DbError> {
        match self {
            Backend::Busy(_) => Err(DbError::new(
                "HY000",
                0,
                "Connection is executing a PHP callback",
            )),
            Backend::Sqlite(c) => sqlite_run(c, &sql.sql, params, max_bytes),
            Backend::Pg(c) => c.run(&sql.sql, params, max_bytes),
        }
    }

    /// `PDO::exec` without parameters: may contain several statements.
    pub fn exec_batch(&mut self, sql: &str) -> Result<i64, DbError> {
        match self {
            Backend::Busy(_) => Err(DbError::new(
                "HY000",
                0,
                "Connection is executing a PHP callback",
            )),
            Backend::Sqlite(c) => {
                c.execute_batch(sql).map_err(sqlite_err)?;
                Ok(c.changes() as i64)
            }
            Backend::Pg(c) => c.exec_batch(sql),
        }
    }

    pub fn last_insert_id(&mut self, name: Option<&str>) -> Result<String, DbError> {
        match self {
            Backend::Busy(_) => Err(DbError::new(
                "HY000",
                0,
                "Connection is executing a PHP callback",
            )),
            Backend::Sqlite(c) => Ok(c.last_insert_rowid().to_string()),
            Backend::Pg(c) => {
                let (sql, params) = match name {
                    Some(n) => (
                        "SELECT currval($1)::text",
                        vec![ParamVal::Bytes(n.as_bytes().to_vec())],
                    ),
                    None => ("SELECT lastval()::text", vec![]),
                };
                let rs = c.run(sql, params, usize::MAX)?;
                Ok(rs
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .map(PhpValue::to_php_string)
                    .unwrap_or_default())
            }
        }
    }

    pub fn server_version(&mut self) -> String {
        match self {
            Backend::Busy(_) => String::new(),
            Backend::Sqlite(_) => rusqlite::version().to_string(),
            Backend::Pg(c) => c
                .run("SHOW server_version", vec![], usize::MAX)
                .ok()
                .and_then(|r| {
                    r.rows
                        .first()
                        .and_then(|row| row.first())
                        .map(PhpValue::to_php_string)
                })
                .unwrap_or_default(),
        }
    }

    pub fn quote(&self, s: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len() + 2);
        out.push(b'\'');
        for &c in s {
            if c == b'\'' {
                out.push(b'\'');
            }
            if c != 0 {
                out.push(c);
            }
        }
        out.push(b'\'');
        out
    }
}

// ----- SQLite -----

pub fn sqlite_open(path: Option<&std::path::Path>) -> Result<rusqlite::Connection, DbError> {
    let mut conn = match path {
        None => rusqlite::Connection::open_in_memory(),
        Some(p) => rusqlite::Connection::open(p),
    }
    .map_err(sqlite_err)?;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. }
            if [
                "temp_store_directory",
                "data_store_directory",
                "writable_schema",
            ]
            .iter()
            .any(|n| pragma_name.eq_ignore_ascii_case(n)) =>
        {
            Authorization::Deny
        }
        AuthAction::Function { function_name }
            if ["load_extension", "readfile", "writefile"]
                .iter()
                .any(|n| function_name.eq_ignore_ascii_case(n)) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }))
    .map_err(sqlite_err)?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    Ok(conn)
}

fn sqlite_err(e: rusqlite::Error) -> DbError {
    match &e {
        rusqlite::Error::SqliteFailure(f, msg) => {
            let state = if f.code == rusqlite::ErrorCode::ConstraintViolation {
                "23000"
            } else {
                "HY000"
            };
            DbError::new(
                state,
                i64::from(f.extended_code & 0xff),
                msg.clone().unwrap_or_else(|| f.to_string()),
            )
        }
        rusqlite::Error::SqlInputError { error, msg, .. } => {
            DbError::new("HY000", i64::from(error.extended_code & 0xff), msg.clone())
        }
        other => DbError::new("HY000", 1, other.to_string()),
    }
}

fn sqlite_run(
    conn: &rusqlite::Connection,
    sql: &str,
    params: Vec<ParamVal>,
    max_bytes: usize,
) -> Result<ResultSet, DbError> {
    use rusqlite::types::{Value, ValueRef};
    let mut stmt = conn.prepare_cached(sql).map_err(sqlite_err)?;
    let expected = stmt.parameter_count();
    if expected != params.len() {
        return Err(DbError::new(
            "HY093",
            0,
            "Invalid parameter number: number of bound variables does not match number of tokens",
        ));
    }
    for (i, p) in params.into_iter().enumerate() {
        let v = match p {
            ParamVal::Null => Value::Null,
            ParamVal::Bool(b) => Value::Integer(i64::from(b)),
            ParamVal::Int(n) => Value::Integer(n),
            ParamVal::Float(f) => Value::Real(f),
            ParamVal::Bytes(b) => match String::from_utf8(b) {
                Ok(s) => Value::Text(s),
                Err(e) => Value::Blob(e.into_bytes()),
            },
        };
        stmt.raw_bind_parameter(i + 1, v).map_err(sqlite_err)?;
    }
    let columns: Vec<Column> = stmt
        .columns()
        .map(|c| Column {
            name: c.name().to_string(),
            native_type: c.decl_type().unwrap_or("").to_ascii_lowercase(),
        })
        .collect();
    let readonly = stmt.readonly();
    let n = columns.len();
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    {
        let mut it = stmt.raw_query();
        while let Some(r) = it.next().map_err(sqlite_err)? {
            let mut row = Vec::with_capacity(n);
            for i in 0..n {
                let v = match r.get_ref(i).map_err(sqlite_err)? {
                    ValueRef::Null => PhpValue::Null,
                    ValueRef::Integer(x) => PhpValue::Int(x),
                    ValueRef::Real(f) => PhpValue::Float(f),
                    ValueRef::Text(t) | ValueRef::Blob(t) => {
                        bytes += t.len();
                        PhpValue::from_string(t)
                    }
                };
                row.push(v);
            }
            bytes += 16 * n;
            if bytes > max_bytes {
                return Err(DbError::new(
                    "HY000",
                    0,
                    "result set exceeds the PHC memory limit",
                ));
            }
            rows.push(row);
        }
    }
    let affected = if readonly { 0 } else { conn.changes() as i64 };
    Ok(ResultSet {
        columns,
        rows,
        affected,
    })
}

// ----- PostgreSQL -----

#[derive(Debug, Clone)]
pub struct PgParams {
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub password: String,
    pub sslmode: String,
    pub sslrootcert: Option<String>,
    pub sslrootcert_data: Option<Vec<u8>>,
    pub connect_timeout: u64,
    pub application_name: Option<String>,
}

impl PgParams {
    fn pool_key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
            self.application_name.as_deref().unwrap_or("phc"),
            self.host,
            self.port,
            self.dbname,
            self.user,
            self.sslmode,
            self.sslrootcert.as_deref().unwrap_or(""),
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
                self.sslrootcert_data.as_deref().unwrap_or_default()
            )),
            // Different passwords must not share connections.
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
                self.password.as_bytes()
            ))
        )
    }
}

struct Idle {
    client: postgres::Client,
    stmts: HashMap<String, postgres::Statement>,
    tz: Option<Zone>,
    since: Instant,
}

const MAX_IDLE_PER_KEY: usize = 16;
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

fn pool() -> &'static Mutex<HashMap<String, Vec<Idle>>> {
    static P: OnceLock<Mutex<HashMap<String, Vec<Idle>>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Idle pooled PostgreSQL connections, for `/_phc/metrics`.
pub fn pool_idle_count() -> usize {
    pool()
        .lock()
        .map(|p| p.values().map(Vec::len).sum())
        .unwrap_or(0)
}

static ACTIVE_PG: AtomicUsize = AtomicUsize::new(0);

fn reserve_pg_slot(active: &AtomicUsize) -> Result<(), DbError> {
    let mut count = active.load(Ordering::Relaxed);
    loop {
        if count >= 64 {
            return Err(DbError::new(
                "08004",
                7,
                "PostgreSQL connection capacity reached",
            ));
        }
        // Keep the Rust 1.88 baseline without the deprecated fetch_update API.
        match active.compare_exchange_weak(count, count + 1, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Ok(()),
            Err(current) => count = current,
        }
    }
}

struct PgLease;
impl PgLease {
    fn acquire() -> Result<Self, DbError> {
        reserve_pg_slot(&ACTIVE_PG).map(|()| Self)
    }
}
impl Drop for PgLease {
    fn drop(&mut self) {
        ACTIVE_PG.fetch_sub(1, Ordering::Release);
    }
}

struct DeadlineWatch {
    fired: Arc<AtomicBool>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl DeadlineWatch {
    fn start(
        token: postgres::CancelToken,
        deadline: Option<Instant>,
        cancelled: Arc<AtomicBool>,
        tls: Option<rustls::ClientConfig>,
    ) -> Option<Self> {
        let deadline = deadline?;
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let state = Arc::clone(&stop);
        let fired = Arc::new(AtomicBool::new(false));
        let firing = Arc::clone(&fired);
        let thread = std::thread::Builder::new()
            .name("phc-pg-deadline".into())
            .spawn(move || {
                let (lock, notify) = &*state;
                let mut stopped = lock.lock().unwrap_or_else(|p| p.into_inner());
                while !*stopped {
                    if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline {
                        drop(stopped);
                        firing.store(true, Ordering::Release);
                        let result = match tls {
                            Some(tls) => token
                                .cancel_query(tokio_postgres_rustls::MakeRustlsConnect::new(tls)),
                            None => token.cancel_query(postgres::NoTls),
                        };
                        if result.is_err() {
                            CANCEL_FAILURES.fetch_add(1, Ordering::Relaxed);
                        }
                        return;
                    }
                    let wait = deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(10));
                    stopped = notify
                        .wait_timeout(stopped, wait)
                        .unwrap_or_else(|p| p.into_inner())
                        .0;
                }
            })
            .ok()?;
        Some(Self {
            fired,
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for DeadlineWatch {
    fn drop(&mut self) {
        let (lock, notify) = &*self.stop;
        *lock.lock().unwrap_or_else(|p| p.into_inner()) = true;
        notify.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub struct PgConn {
    client: Option<postgres::Client>,
    deadline: Option<Instant>,
    watchdog: Option<DeadlineWatch>,
    tls: Option<rustls::ClientConfig>,
    _lease: PgLease,
    stmts: HashMap<String, postgres::Statement>,
    key: String,
    tz: Option<Zone>,
}

static CANCEL_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn cancel_failure_count() -> u64 {
    CANCEL_FAILURES.load(Ordering::Relaxed)
}

static RESET_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn reset_failure_count() -> u64 {
    RESET_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

impl Drop for PgConn {
    fn drop(&mut self) {
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return;
        }
        let Some(mut client) = self.client.take() else {
            return;
        };
        if client.is_closed() {
            return;
        }
        // Never hand a connection with an open transaction or session state to another request.
        if client.batch_execute("ROLLBACK").is_err() {
            RESET_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        // Any SQL (including routines and SELECT set_config) may change session state.
        if client.batch_execute("DISCARD ALL").is_err() {
            RESET_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let tz = session_zone(&mut client);
        // A previous request must have no live or in-flight cancellation before publication.
        if let Some(watchdog) = self.watchdog.take() {
            let fired = Arc::clone(&watchdog.fired);
            drop(watchdog); // Stop and join, including a cancel_query already in flight.
            if fired.load(Ordering::Acquire) {
                return;
            }
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return;
        }
        self.stmts.clear();
        let stmts = HashMap::new();
        if let Ok(mut p) = pool().lock() {
            if p.values().map(Vec::len).sum::<usize>() >= 64
                || (p.len() >= 64 && !p.contains_key(&self.key))
            {
                return;
            }
            let list = p.entry(self.key.clone()).or_default();
            if list.len() < MAX_IDLE_PER_KEY {
                list.push(Idle {
                    client,
                    stmts,
                    tz,
                    since: Instant::now(),
                });
            }
        }
    }
}

#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `verify-ca`: full chain validation, host name not checked (libpq semantics).
#[derive(Debug)]
struct ChainOnly(Arc<rustls::client::WebPkiServerVerifier>);

impl rustls::client::danger::ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName))
            | Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForNameContext { .. },
            )) => Ok(rustls::client::danger::ServerCertVerified::assertion()),
            other => other,
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn tls_config(p: &PgParams) -> Result<rustls::ClientConfig, DbError> {
    // Keep ring for pure-Rust/OpenBSD portability instead of pulling aws-lc-rs C/CMake toolchains.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| DbError::new("08006", 7, e.to_string()))?;
    let verify = matches!(p.sslmode.as_str(), "verify-ca" | "verify-full");
    if !verify {
        return Ok(builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth());
    }
    let mut roots = rustls::RootCertStore::empty();
    match &p.sslrootcert {
        Some(path) if path != "system" => {
            let pem = p.sslrootcert_data.as_deref().ok_or_else(|| {
                DbError::new(
                    "08006",
                    7,
                    "root certificate bytes must be authorized before connecting",
                )
            })?;
            use rustls::pki_types::pem::PemObject;
            for cert in rustls::pki_types::CertificateDer::pem_slice_iter(pem) {
                let cert = cert.map_err(|e| {
                    DbError::new(
                        "08006",
                        7,
                        format!("invalid root certificate \"{path}\": {e}"),
                    )
                })?;
                roots
                    .add(cert)
                    .map_err(|e| DbError::new("08006", 7, e.to_string()))?;
            }
        }
        _ => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    if p.sslmode == "verify-full" {
        return Ok(builder.with_root_certificates(roots).with_no_client_auth());
    }
    let inner =
        rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| DbError::new("08006", 7, e.to_string()))?;
    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(ChainOnly(inner)))
        .with_no_client_auth())
}

fn pg_err(e: postgres::Error) -> DbError {
    if let Some(db) = e.as_db_error() {
        let mut msg = format!("{}:  {}", db.severity(), db.message());
        if let Some(d) = db.detail() {
            msg.push_str(&format!("\nDETAIL:  {d}"));
        }
        if let Some(h) = db.hint() {
            msg.push_str(&format!("\nHINT:  {h}"));
        }
        if let Some(w) = db.where_() {
            msg.push_str(&format!("\nCONTEXT:  {w}"));
        }
        return DbError::new(db.code().code(), 7, msg);
    }
    if e.is_closed() {
        return DbError::new("08006", 7, "server closed the connection unexpectedly");
    }
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(&format!(": {s}"));
        src = s.source();
    }
    DbError::new("08006", 7, msg)
}

pub fn pg_connect(p: &PgParams) -> Result<PgConn, DbError> {
    let lease = PgLease::acquire()?;
    let key = p.pool_key();
    let tls = if p.sslmode == "disable" {
        None
    } else {
        Some(tls_config(p)?)
    };
    if let Ok(mut pl) = pool().lock() {
        pl.retain(|_, list| {
            list.retain(|idle| idle.since.elapsed() < IDLE_TIMEOUT && !idle.client.is_closed());
            !list.is_empty()
        });
        if let Some(list) = pl.get_mut(&key) {
            while let Some(idle) = list.pop() {
                if idle.since.elapsed() < IDLE_TIMEOUT && !idle.client.is_closed() {
                    return Ok(PgConn {
                        client: Some(idle.client),
                        deadline: None,
                        watchdog: None,
                        tls,
                        _lease: lease,
                        stmts: idle.stmts,
                        key,
                        tz: idle.tz,
                    });
                }
            }
        }
    }
    let mut cfg = postgres::Config::new();
    cfg.host(&p.host)
        .port(p.port)
        .dbname(&p.dbname)
        .user(&p.user);
    if !p.password.is_empty() {
        cfg.password(&p.password);
    }
    cfg.connect_timeout(Duration::from_secs(p.connect_timeout.max(1)));
    cfg.application_name(p.application_name.as_deref().unwrap_or("phc"));
    let client = match p.sslmode.as_str() {
        "disable" => cfg.connect(postgres::NoTls),
        "allow" | "prefer" | "" => {
            cfg.ssl_mode(postgres::config::SslMode::Prefer);
            cfg.connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls_config(
                p,
            )?))
        }
        "require" | "verify-ca" | "verify-full" => {
            cfg.ssl_mode(postgres::config::SslMode::Require);
            cfg.connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls_config(
                p,
            )?))
        }
        other => {
            return Err(DbError::new(
                "08006",
                7,
                format!("invalid sslmode value: \"{other}\""),
            ));
        }
    };
    let mut client = client.map_err(|e| {
        let d = pg_err(e);
        DbError::new(
            "08006",
            7,
            format!(
                "connection to server at \"{}\", port {} failed: {}",
                p.host, p.port, d.message
            ),
        )
    })?;
    let tz = session_zone(&mut client);
    let conn = PgConn {
        client: Some(client),
        deadline: None,
        watchdog: None,
        tls,
        _lease: lease,
        stmts: HashMap::new(),
        key,
        tz,
    };
    Ok(conn)
}

fn session_zone(client: &mut postgres::Client) -> Option<Zone> {
    client
        .query_one("SHOW TimeZone", &[])
        .ok()
        .and_then(|row| row.try_get::<_, String>(0).ok())
        .and_then(|s| Zone::parse(&s))
}

#[derive(Debug)]
struct PgParam(Option<Vec<u8>>);

impl ToSql for PgParam {
    fn to_sql(&self, _ty: &Type, out: &mut bytes::BytesMut) -> Result<IsNull, BoxErr> {
        match &self.0 {
            None => Ok(IsNull::Yes),
            Some(b) => {
                out.extend_from_slice(b);
                Ok(IsNull::No)
            }
        }
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
    fn encode_format(&self, ty: &Type) -> Format {
        if *ty == Type::BYTEA {
            Format::Binary
        } else {
            Format::Text
        }
    }
    to_sql_checked!();
}

fn encode_param(p: ParamVal, ty: &Type) -> PgParam {
    let is_bool = *ty == Type::BOOL;
    PgParam(match p {
        ParamVal::Null => None,
        ParamVal::Bool(b) if is_bool => Some(if b { b"t".to_vec() } else { b"f".to_vec() }),
        ParamVal::Bool(b) => Some(if b { b"1".to_vec() } else { b"0".to_vec() }),
        ParamVal::Int(i) if is_bool => Some(if i != 0 { b"t".to_vec() } else { b"f".to_vec() }),
        ParamVal::Int(i) => Some(i.to_string().into_bytes()),
        ParamVal::Float(f) => Some(phc_value::php_float_repr(f).into_bytes()),
        ParamVal::Bytes(b) if is_bool && b.is_empty() => Some(b"f".to_vec()),
        ParamVal::Bytes(b) => Some(b),
    })
}

enum Cell {
    Value(PhpValue),
    /// timestamptz, microseconds since 2000-01-01 UTC; formatted with the session time zone.
    TsTz(i64),
}

struct PgCell(Cell);

impl<'a> FromSql<'a> for PgCell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, BoxErr> {
        decode(ty, raw).map(PgCell)
    }
    fn from_sql_null(_ty: &Type) -> Result<Self, BoxErr> {
        Ok(PgCell(Cell::Value(PhpValue::Null)))
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
}

fn be<const N: usize>(raw: &[u8], at: usize) -> Result<[u8; N], BoxErr> {
    raw.get(at..at + N)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "truncated value".into())
}

fn text(raw: &[u8]) -> PhpValue {
    PhpValue::from_string(raw)
}

const PG_EPOCH_DAYS: i64 = 10957; // 1970-01-01 → 2000-01-01

fn fmt_date(days: i32) -> String {
    match days {
        i32::MAX => "infinity".into(),
        i32::MIN => "-infinity".into(),
        d => fmt_utc((i64::from(d) + PG_EPOCH_DAYS) * 86400, false),
    }
}

fn fmt_utc(seconds: i64, clock: bool) -> String {
    let Ok(date) = time::OffsetDateTime::from_unix_timestamp(seconds) else {
        return String::new();
    };
    let year = date.year();
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+05}")
    };
    let mut date_string = format!("{year}-{:02}-{:02}", date.month() as u8, date.day());
    if clock {
        date_string.push_str(&format!(
            " {:02}:{:02}:{:02}",
            date.hour(),
            date.minute(),
            date.second()
        ));
    }
    date_string
}

fn fmt_frac(us: i64) -> String {
    if us == 0 {
        return String::new();
    }
    let s = format!(".{us:06}");
    s.trim_end_matches('0').to_string()
}

fn fmt_timestamp(micros: i64, offset: Option<i32>) -> String {
    match micros {
        i64::MAX => return "infinity".into(),
        i64::MIN => return "-infinity".into(),
        _ => {}
    }
    let shifted = micros + i64::from(offset.unwrap_or(0)) * 1_000_000;
    let secs = shifted.div_euclid(1_000_000) + PG_EPOCH_DAYS * 86400;
    let us = shifted.rem_euclid(1_000_000);
    let base = fmt_utc(secs, true);
    let mut s = format!("{base}{}", fmt_frac(us));
    if let Some(off) = offset {
        s.push_str(&fmt_offset(off));
    }
    s
}

fn fmt_offset(off: i32) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.abs();
    let (h, m, s) = (a / 3600, (a % 3600) / 60, a % 60);
    match (m, s) {
        (0, 0) => format!("{sign}{h:02}"),
        (_, 0) => format!("{sign}{h:02}:{m:02}"),
        _ => format!("{sign}{h:02}:{m:02}:{s:02}"),
    }
}

fn fmt_time(us: i64) -> String {
    let secs = us / 1_000_000;
    format!(
        "{:02}:{:02}:{:02}{}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60,
        fmt_frac(us % 1_000_000)
    )
}

fn fmt_interval(us: i64, days: i32, months: i32) -> String {
    let mut parts = Vec::new();
    let (y, mo) = (months / 12, months % 12);
    let plural = |n: i64, unit: &str, many: &str| {
        format!(
            "{n} {}",
            if n.abs() == 1 {
                unit.to_string()
            } else {
                many.to_string()
            }
        )
    };
    if y != 0 {
        parts.push(plural(y as i64, "year", "years"));
    }
    if mo != 0 {
        parts.push(plural(mo as i64, "mon", "mons"));
    }
    if days != 0 {
        parts.push(plural(days as i64, "day", "days"));
    }
    if us != 0 || parts.is_empty() {
        let neg = us < 0;
        let t = fmt_time(us.abs());
        parts.push(if neg { format!("-{t}") } else { t });
    }
    parts.join(" ")
}

fn fmt_numeric(raw: &[u8]) -> Result<String, BoxErr> {
    let ndigits = i16::from_be_bytes(be(raw, 0)?) as usize;
    let weight = i16::from_be_bytes(be(raw, 2)?) as i32;
    let sign = u16::from_be_bytes(be(raw, 4)?);
    let dscale = u16::from_be_bytes(be(raw, 6)?) as usize;
    match sign {
        0xC000 => return Ok("NaN".into()),
        0xD000 => return Ok("Infinity".into()),
        0xF000 => return Ok("-Infinity".into()),
        _ => {}
    }
    let mut digits = Vec::with_capacity(ndigits);
    for k in 0..ndigits {
        digits.push(i16::from_be_bytes(be(raw, 8 + 2 * k)?) as i32);
    }
    let mut int_part = String::new();
    for w in 0..=weight.max(-1) {
        let d = digits.get(w as usize).copied().unwrap_or(0);
        if int_part.is_empty() {
            if d != 0 || w == weight {
                int_part = d.to_string();
            }
        } else {
            int_part.push_str(&format!("{d:04}"));
        }
    }
    if int_part.is_empty() {
        int_part.push('0');
    }
    let mut frac = String::new();
    if dscale > 0 {
        let mut idx = weight + 1;
        while frac.len() < dscale {
            let d = if idx >= 0 {
                digits.get(idx as usize).copied().unwrap_or(0)
            } else {
                0
            };
            frac.push_str(&format!("{d:04}"));
            idx += 1;
        }
        frac.truncate(dscale);
    }
    let mut s = String::new();
    if sign == 0x4000 && (int_part != "0" || frac.bytes().any(|b| b != b'0')) {
        s.push('-');
    }
    s.push_str(&int_part);
    if !frac.is_empty() {
        s.push('.');
        s.push_str(&frac);
    }
    Ok(s)
}

fn fmt_inet(raw: &[u8], cidr: bool) -> Result<String, BoxErr> {
    let family = raw.first().copied().ok_or("truncated inet")?;
    let bits = raw.get(1).copied().ok_or("truncated inet")?;
    let addr = raw.get(4..).ok_or("truncated inet")?;
    let (s, full) = if family == 2 {
        let a: [u8; 4] = addr
            .get(..4)
            .and_then(|x| x.try_into().ok())
            .ok_or("truncated inet")?;
        (std::net::Ipv4Addr::from(a).to_string(), 32)
    } else {
        let a: [u8; 16] = addr
            .get(..16)
            .and_then(|x| x.try_into().ok())
            .ok_or("truncated inet")?;
        (std::net::Ipv6Addr::from(a).to_string(), 128)
    };
    Ok(if cidr || bits != full {
        format!("{s}/{bits}")
    } else {
        s
    })
}

fn array_elem_text(v: &Cell) -> Option<String> {
    match v {
        Cell::Value(PhpValue::Null) => None,
        Cell::Value(PhpValue::Bool(b)) => Some(if *b { "t".into() } else { "f".into() }),
        Cell::Value(other) => Some(other.to_php_string()),
        Cell::TsTz(us) => Some(fmt_timestamp(*us, Some(0))),
    }
}

fn quote_array_elem(s: &str) -> String {
    let needs = s.is_empty()
        || s.eq_ignore_ascii_case("null")
        || s.bytes()
            .any(|b| matches!(b, b'{' | b'}' | b',' | b'"' | b'\\' | b' ' | b'\t' | b'\n'));
    if !needs {
        return s.to_string();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn fmt_array(member: &Type, raw: &[u8]) -> Result<String, BoxErr> {
    let ndim = i32::from_be_bytes(be(raw, 0)?) as usize;
    if ndim == 0 {
        return Ok("{}".into());
    }
    let mut dims = Vec::with_capacity(ndim);
    for d in 0..ndim {
        dims.push(i32::from_be_bytes(be(raw, 12 + 8 * d)?).max(0) as usize);
    }
    let mut pos = 12 + 8 * ndim;
    let total: usize = dims.iter().product();
    let mut elems = Vec::with_capacity(total.min(1 << 16));
    for _ in 0..total {
        let len = i32::from_be_bytes(be(raw, pos)?);
        pos += 4;
        if len < 0 {
            elems.push(None);
        } else {
            let body = raw.get(pos..pos + len as usize).ok_or("truncated array")?;
            pos += len as usize;
            elems.push(array_elem_text(&decode(member, body)?));
        }
    }
    fn build(dims: &[usize], elems: &mut std::vec::IntoIter<Option<String>>) -> String {
        let mut parts = Vec::with_capacity(dims[0]);
        for _ in 0..dims[0] {
            if dims.len() == 1 {
                parts.push(match elems.next().flatten() {
                    Some(s) => quote_array_elem(&s),
                    None => "NULL".into(),
                });
            } else {
                parts.push(build(&dims[1..], elems));
            }
        }
        format!("{{{}}}", parts.join(","))
    }
    Ok(build(&dims, &mut elems.into_iter()))
}

fn decode(ty: &Type, raw: &[u8]) -> Result<Cell, BoxErr> {
    if let Kind::Domain(base) = ty.kind() {
        return decode(base, raw);
    }
    if let Kind::Array(member) = ty.kind() {
        return Ok(Cell::Value(PhpValue::from_string(fmt_array(member, raw)?)));
    }
    if let Kind::Enum(_) = ty.kind() {
        return Ok(Cell::Value(text(raw)));
    }
    let v = match *ty {
        Type::BOOL => PhpValue::Bool(raw.first().is_some_and(|b| *b != 0)),
        Type::INT2 => PhpValue::Int(i16::from_be_bytes(be(raw, 0)?) as i64),
        Type::INT4 => PhpValue::Int(i32::from_be_bytes(be(raw, 0)?) as i64),
        Type::INT8 => PhpValue::Int(i64::from_be_bytes(be(raw, 0)?)),
        Type::OID | Type::XID | Type::CID | Type::REGPROC | Type::REGCLASS | Type::REGTYPE => {
            PhpValue::Int(u32::from_be_bytes(be(raw, 0)?) as i64)
        }
        Type::FLOAT4 => PhpValue::Float(f32::from_be_bytes(be(raw, 0)?) as f64),
        Type::FLOAT8 => PhpValue::Float(f64::from_be_bytes(be(raw, 0)?)),
        Type::NUMERIC => PhpValue::from_string(fmt_numeric(raw)?),
        Type::MONEY => {
            let cents = i64::from_be_bytes(be(raw, 0)?);
            PhpValue::from_string(format!(
                "{}{}.{:02}",
                if cents < 0 { "-" } else { "" },
                (cents / 100).abs(),
                (cents % 100).abs()
            ))
        }
        Type::UUID => {
            let h = hex::encode(raw);
            if h.len() != 32 {
                return Err("invalid uuid".into());
            }
            PhpValue::from_string(format!(
                "{}-{}-{}-{}-{}",
                &h[0..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..32]
            ))
        }
        Type::DATE => PhpValue::from_string(fmt_date(i32::from_be_bytes(be(raw, 0)?))),
        Type::TIMESTAMP => {
            PhpValue::from_string(fmt_timestamp(i64::from_be_bytes(be(raw, 0)?), None))
        }
        Type::TIMESTAMPTZ => return Ok(Cell::TsTz(i64::from_be_bytes(be(raw, 0)?))),
        Type::TIME => PhpValue::from_string(fmt_time(i64::from_be_bytes(be(raw, 0)?))),
        Type::TIMETZ => {
            let us = i64::from_be_bytes(be(raw, 0)?);
            let west = i32::from_be_bytes(be(raw, 8)?);
            PhpValue::from_string(format!("{}{}", fmt_time(us), fmt_offset(-west)))
        }
        Type::INTERVAL => {
            let us = i64::from_be_bytes(be(raw, 0)?);
            let days = i32::from_be_bytes(be(raw, 8)?);
            let months = i32::from_be_bytes(be(raw, 12)?);
            PhpValue::from_string(fmt_interval(us, days, months))
        }
        Type::JSONB => text(raw.get(1..).unwrap_or_default()),
        Type::INET => PhpValue::from_string(fmt_inet(raw, false)?),
        Type::CIDR => PhpValue::from_string(fmt_inet(raw, true)?),
        Type::VOID => PhpValue::Null,
        Type::BYTEA => PhpValue::from_string(raw),
        _ => text(raw),
    };
    Ok(Cell::Value(v))
}

impl PgConn {
    fn client(&mut self) -> Result<&mut postgres::Client, DbError> {
        self.client
            .as_mut()
            .ok_or_else(|| DbError::new("08006", 7, "no connection to the server"))
    }

    fn exec_batch(&mut self, sql: &str) -> Result<i64, DbError> {
        let msgs = self.client()?.simple_query(sql).map_err(pg_err)?;
        if sql.to_ascii_uppercase().contains("TIME ZONE") {
            let tz = session_zone(self.client()?);
            self.tz = tz;
        }
        Ok(msgs
            .iter()
            .rev()
            .find_map(|m| match m {
                postgres::SimpleQueryMessage::CommandComplete(n) => Some(*n as i64),
                _ => None,
            })
            .unwrap_or(0))
    }

    fn statement(&mut self, sql: &str) -> Result<postgres::Statement, DbError> {
        if let Some(s) = self.stmts.get(sql) {
            return Ok(s.clone());
        }
        let s = self.client()?.prepare(sql).map_err(pg_err)?;
        if self.stmts.len() >= 256 {
            self.stmts.clear();
        }
        self.stmts.insert(sql.to_string(), s.clone());
        Ok(s)
    }

    fn run(
        &mut self,
        sql: &str,
        params: Vec<ParamVal>,
        max_bytes: usize,
    ) -> Result<ResultSet, DbError> {
        match self.run_once(sql, params.clone(), max_bytes) {
            // A cached plan is stale after a schema change: re-prepare once.
            Err(e) if e.sqlstate == "0A000" && self.stmts.remove(sql).is_some() => {
                self.run_once(sql, params, max_bytes)
            }
            other => other,
        }
    }

    fn run_once(
        &mut self,
        sql: &str,
        params: Vec<ParamVal>,
        max_bytes: usize,
    ) -> Result<ResultSet, DbError> {
        let stmt = self.statement(sql)?;
        if stmt.params().len() != params.len() {
            return Err(DbError::new(
                "HY093",
                0,
                "Invalid parameter number: number of bound variables does not match number of tokens",
            ));
        }
        let encoded: Vec<PgParam> = params
            .into_iter()
            .zip(stmt.params())
            .map(|(p, t)| encode_param(p, t))
            .collect();
        let columns: Vec<Column> = stmt
            .columns()
            .iter()
            .map(|c| Column {
                name: c.name().to_string(),
                native_type: c.type_().name().to_string(),
            })
            .collect();
        let tz = self.tz;
        let client = self.client()?;
        let mut it = client
            .query_raw(&stmt, encoded.iter().map(|p| p as &dyn ToSql))
            .map_err(pg_err)?;
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        while let Some(row) = it.next().map_err(pg_err)? {
            let mut out = Vec::with_capacity(row.len());
            for i in 0..row.len() {
                let cell: PgCell = row.try_get(i).map_err(|e| {
                    DbError::new("HY000", 7, format!("could not decode column {i}: {e}"))
                })?;
                out.push(match cell.0 {
                    Cell::Value(v) => v,
                    Cell::TsTz(us) => {
                        let off = match &tz {
                            Some(z) => {
                                z.offset_at(us.div_euclid(1_000_000) + PG_EPOCH_DAYS * 86400)
                            }
                            None => 0,
                        };
                        PhpValue::from_string(fmt_timestamp(us, Some(off)))
                    }
                });
            }
            bytes += row.as_ref_len_hint() + 16 * out.len();
            if bytes > max_bytes {
                return Err(DbError::new(
                    "HY000",
                    0,
                    "result set exceeds the PHC memory limit",
                ));
            }
            rows.push(out);
        }
        let affected = it.rows_affected().unwrap_or(0) as i64;
        Ok(ResultSet {
            columns,
            rows,
            affected,
        })
    }
}

trait RowLen {
    fn as_ref_len_hint(&self) -> usize;
}

impl RowLen for postgres::Row {
    fn as_ref_len_hint(&self) -> usize {
        (0..self.len())
            .map(|i| {
                self.try_get::<_, Option<RawLen>>(i)
                    .ok()
                    .flatten()
                    .map(|r| r.0)
                    .unwrap_or(0)
            })
            .sum()
    }
}

struct RawLen(usize);

impl<'a> FromSql<'a> for RawLen {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, BoxErr> {
        Ok(RawLen(raw.len()))
    }
    fn accepts(_ty: &Type) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_capacity_is_bounded_under_contention() {
        let active = AtomicUsize::new(63);
        let admitted = AtomicUsize::new(0);
        let start = std::sync::Barrier::new(16);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    start.wait();
                    if reserve_pg_slot(&active).is_ok() {
                        admitted.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(admitted.load(Ordering::Relaxed), 1);
        assert_eq!(active.load(Ordering::Relaxed), 64);
        let error = reserve_pg_slot(&active).unwrap_err();
        assert_eq!(error.sqlstate, "08004");
        assert_eq!(error.code, 7);
        active.fetch_sub(1, Ordering::Release);
        assert!(reserve_pg_slot(&active).is_ok());
        assert_eq!(active.load(Ordering::Relaxed), 64);
    }

    #[test]
    fn rewrites_placeholders_outside_literals() {
        let r = rewrite_placeholders(
            "SELECT '?', \":x\", $$ ? $$, a::text FROM t WHERE a = ? AND b = ? -- ?\n",
            true,
        )
        .unwrap();
        assert_eq!(
            r.sql,
            "SELECT '?', \":x\", $$ ? $$, a::text FROM t WHERE a = $1 AND b = $2 -- ?\n"
        );
        assert_eq!(r.params, vec![ParamRef::Pos(0), ParamRef::Pos(1)]);
        let n = rewrite_placeholders(
            "UPDATE t SET a = :a, b = :b WHERE a = :a AND j ?? 'k'",
            true,
        )
        .unwrap();
        assert_eq!(
            n.sql,
            "UPDATE t SET a = $1, b = $2 WHERE a = $1 AND j ? 'k'"
        );
        assert_eq!(
            n.params,
            vec![ParamRef::Named("a".into()), ParamRef::Named("b".into())]
        );
        assert!(rewrite_placeholders("SELECT ? , :a", true).is_err());
        let s = rewrite_placeholders("SELECT 'it''s ?' , ?", false).unwrap();
        assert_eq!(s.sql, "SELECT 'it''s ?' , ?1");
    }

    #[test]
    fn numeric_and_time_formatting() {
        // 12345.678 → ndigits 3, weight 1, dscale 3: [1, 2345, 6780]
        let raw: Vec<u8> = [3i16, 1, 0, 3, 1, 2345, 6780]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        assert_eq!(fmt_numeric(&raw).unwrap(), "12345.678");
        let zero: Vec<u8> = [0i16, 0, 0, 2]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        assert_eq!(fmt_numeric(&zero).unwrap(), "0.00");
        let small: Vec<u8> = [1i16, -1, 0x4000u16 as i16, 4, 500]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        assert_eq!(fmt_numeric(&small).unwrap(), "-0.0500");
        assert_eq!(fmt_timestamp(0, Some(0)), "2000-01-01 00:00:00+00");
        assert_eq!(
            fmt_timestamp(1_500_000, Some(36000)),
            "2000-01-01 10:00:01.5+10"
        );
        assert_eq!(
            fmt_interval(3_600_000_000 * 4, 3, 14),
            "1 year 2 mons 3 days 04:00:00"
        );
        assert_eq!(fmt_date(0), "2000-01-01");
    }
}
