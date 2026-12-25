//! `phc check`: static readiness report for running a codebase on PHC.

use indexmap::{IndexMap, IndexSet};
use phc_syntax::{CallArg, Expr, Stmt};
use phc_vm::FileCtx;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Default)]
struct Report {
    files: usize,
    parse_errors: Vec<(PathBuf, String)>,
    declared_functions: IndexSet<String>,
    declared_classes: IndexSet<String>,
    /// lower FQ name -> (display name, uses, first location)
    function_refs: IndexMap<String, (String, Option<String>, usize, String)>,
    class_refs: IndexMap<String, (String, usize, String)>,
}

struct Walker<'a> {
    report: &'a mut Report,
    file: String,
    ctx: FileCtx,
}

const SPECIAL_CLASSES: &[&str] = &["self", "static", "parent"];
/// Language constructs the parser surfaces as calls.
const CONSTRUCTS: &[&str] = &["die", "exit", "isset", "empty", "unset", "list", "array"];

impl Walker<'_> {
    fn class_ref(&mut self, raw: &str, line: u32) {
        if raw.is_empty() || SPECIAL_CLASSES.iter().any(|s| s.eq_ignore_ascii_case(raw)) {
            return;
        }
        let fq = self.ctx.resolve_class(raw);
        let e = self
            .report
            .class_refs
            .entry(fq.to_ascii_lowercase())
            .or_insert_with(|| (fq.clone(), 0, format!("{}:{line}", self.file)));
        e.1 += 1;
    }

    fn type_refs(&mut self, hint: &Option<String>, line: u32) {
        let Some(h) = hint else { return };
        for part in h.split(['|', '&', '(', ')']) {
            let t = part.trim().trim_start_matches('?');
            let builtin = matches!(
                t.to_ascii_lowercase().as_str(),
                "" | "int"
                    | "float"
                    | "string"
                    | "bool"
                    | "array"
                    | "callable"
                    | "iterable"
                    | "object"
                    | "mixed"
                    | "void"
                    | "null"
                    | "never"
                    | "false"
                    | "true"
                    | "self"
                    | "static"
                    | "parent"
            );
            if !builtin {
                self.class_ref(t, line);
            }
        }
    }

    fn stmts(&mut self, list: &[Stmt]) {
        for s in list {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::InlineHtml(_)
            | Stmt::Noop
            | Stmt::Global { .. }
            | Stmt::Goto { .. }
            | Stmt::Label { .. } => {}
            Stmt::Echo(es) => es.iter().for_each(|e| self.expr(e, 0)),
            Stmt::Expr { expr, line } => self.expr(expr, *line),
            Stmt::Block(b) => self.stmts(b),
            Stmt::Declare { body, .. } => {
                if let Some(b) = body {
                    self.stmts(b);
                }
            }
            Stmt::Namespace { name, body } => {
                self.ctx.namespace = name.clone().filter(|n| !n.is_empty());
                self.ctx.imports.clear();
                self.ctx.function_imports.clear();
                self.ctx.constant_imports.clear();
                if let Some(b) = body {
                    self.stmts(b);
                    self.ctx.namespace = None;
                    self.ctx.imports.clear();
                    self.ctx.function_imports.clear();
                    self.ctx.constant_imports.clear();
                }
            }
            Stmt::Use { imports } => {
                for (kind, full, alias) in imports {
                    self.ctx.add_import(*kind, full, alias);
                }
            }
            Stmt::ConstDecl { constants } => constants.iter().for_each(|(_, e)| self.expr(e, 0)),
            Stmt::StaticVar { vars } => vars
                .iter()
                .filter_map(|(_, e)| e.as_ref())
                .for_each(|e| self.expr(e, 0)),
            Stmt::Unset { targets } => targets.iter().for_each(|e| self.expr(e, 0)),
            Stmt::If {
                condition,
                then_branch,
                elseif_branches,
                else_branch,
            } => {
                self.expr(condition, 0);
                self.stmts(then_branch);
                for (c, b) in elseif_branches {
                    self.expr(c, 0);
                    self.stmts(b);
                }
                if let Some(b) = else_branch {
                    self.stmts(b);
                }
            }
            Stmt::While { condition, body } | Stmt::DoWhile { body, condition } => {
                self.expr(condition, 0);
                self.stmts(body);
            }
            Stmt::For {
                init,
                condition,
                update,
                body,
            } => {
                init.iter()
                    .chain(condition)
                    .chain(update)
                    .for_each(|e| self.expr(e, 0));
                self.stmts(body);
            }
            Stmt::Foreach {
                iterable,
                key_var,
                value_var,
                body,
                ..
            } => {
                self.expr(iterable, 0);
                if let Some(k) = key_var {
                    self.expr(k, 0);
                }
                self.expr(value_var, 0);
                self.stmts(body);
            }
            Stmt::Switch { expr, cases } => {
                self.expr(expr, 0);
                for c in cases {
                    if let Some(e) = &c.condition {
                        self.expr(e, 0);
                    }
                    self.stmts(&c.body);
                }
            }
            Stmt::Try {
                body,
                catches,
                finally_body,
            } => {
                self.stmts(body);
                for c in catches {
                    for t in &c.types {
                        self.class_ref(t, 0);
                    }
                    self.stmts(&c.body);
                }
                if let Some(b) = finally_body {
                    self.stmts(b);
                }
            }
            Stmt::Return(e) | Stmt::Break(e) | Stmt::Continue(e) => {
                if let Some(e) = e {
                    self.expr(e, 0);
                }
            }
            Stmt::Throw(e) => self.expr(e, 0),
            Stmt::FunctionDecl {
                name,
                params,
                return_type,
                body,
                line,
                ..
            } => {
                let fq = match &self.ctx.namespace {
                    Some(ns) => format!("{ns}\\{name}"),
                    None => name.clone(),
                };
                self.report
                    .declared_functions
                    .insert(fq.to_ascii_lowercase());
                self.params(params, *line);
                self.type_refs(return_type, *line);
                self.stmts(body);
            }
            Stmt::ClassDecl {
                name,
                extends,
                implements,
                used_traits,
                constants,
                properties,
                methods,
                line,
                ..
            } => {
                let fq = match &self.ctx.namespace {
                    Some(ns) => format!("{ns}\\{name}"),
                    None => name.clone(),
                };
                self.report.declared_classes.insert(fq.to_ascii_lowercase());
                if let Some(p) = extends {
                    self.class_ref(p, *line);
                }
                for i in implements
                    .iter()
                    .chain(used_traits.iter().flat_map(|u| u.traits.iter()))
                {
                    self.class_ref(i, *line);
                }
                constants.iter().for_each(|c| self.expr(&c.value, *line));
                for p in properties {
                    self.type_refs(&p.type_hint, *line);
                    if let Some(d) = &p.default {
                        self.expr(d, *line);
                    }
                }
                for m in methods {
                    self.params(&m.params, m.line);
                    self.type_refs(&m.return_type, m.line);
                    if let Some(b) = &m.body {
                        self.stmts(b);
                    }
                }
            }
        }
    }

    fn params(&mut self, params: &[phc_syntax::Param], line: u32) {
        for p in params {
            self.type_refs(&p.type_hint, line);
            if let Some(d) = &p.default {
                self.expr(d, line);
            }
        }
    }

    fn args(&mut self, args: &[CallArg], line: u32) {
        args.iter().for_each(|a| self.expr(&a.value, line));
    }

    fn class_expr(&mut self, e: &Expr, line: u32) {
        match e {
            Expr::Constant(n) => self.class_ref(n, line),
            other => self.expr(other, line),
        }
    }

    fn expr(&mut self, e: &Expr, line: u32) {
        match e {
            Expr::Null
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::String(_)
            | Expr::MagicConst(_)
            | Expr::Constant(_)
            | Expr::Variable(_) => {}
            Expr::InterpolatedString(parts) => parts.iter().for_each(|p| self.expr(p, line)),
            Expr::DynamicClassConstant { class, name } => {
                self.class_expr(class, line);
                self.expr(name, line);
            }
            Expr::ClassConstant { class, .. } | Expr::StaticProperty { class, .. } => {
                self.class_expr(class, line)
            }
            Expr::VariableVariable(e)
            | Expr::Eval(e)
            | Expr::Clone(e)
            | Expr::Empty(e)
            | Expr::Print(e)
            | Expr::Throw(e) => self.expr(e, line),
            Expr::Unary { expr, .. } | Expr::Cast { expr, .. } => self.expr(expr, line),
            Expr::PropertyFetch {
                target, property, ..
            } => {
                self.expr(target, line);
                self.expr(property, line);
            }
            Expr::ArrayDimFetch { target, index } => {
                self.expr(target, line);
                if let Some(i) = index {
                    self.expr(i, line);
                }
            }
            Expr::ArrayLiteral(els) => {
                for el in els {
                    if let Some(k) = &el.key {
                        self.expr(k, line);
                    }
                    self.expr(&el.value, line);
                }
            }
            Expr::ListDestructure(items) => {
                for (k, v) in items.iter().flatten() {
                    if let Some(k) = k {
                        self.expr(k, line);
                    }
                    self.expr(v, line);
                }
            }
            Expr::Binary { op, left, right } => {
                self.expr(left, line);
                if *op == phc_syntax::BinaryOp::Instanceof {
                    self.class_expr(right, line);
                } else {
                    self.expr(right, line);
                }
            }
            Expr::Assign { target, value, .. } => {
                self.expr(target, line);
                self.expr(value, line);
            }
            Expr::Ternary {
                condition,
                then_expr,
                else_expr,
            } => {
                self.expr(condition, line);
                if let Some(t) = then_expr {
                    self.expr(t, line);
                }
                self.expr(else_expr, line);
            }
            Expr::Match { subject, arms } => {
                self.expr(subject, line);
                for a in arms {
                    a.conditions
                        .iter()
                        .flatten()
                        .for_each(|c| self.expr(c, line));
                    self.expr(&a.body, line);
                }
            }
            Expr::FunctionCall { callee, args, line } => {
                if let Expr::Constant(name) = callee.as_ref() {
                    if !CONSTRUCTS.iter().any(|c| c.eq_ignore_ascii_case(name)) {
                        let (primary, fallback) = self.ctx.resolve_function(name);
                        let e = self
                            .report
                            .function_refs
                            .entry(primary.to_ascii_lowercase())
                            .or_insert_with(|| {
                                (
                                    primary.clone(),
                                    fallback.map(|f| f.to_ascii_lowercase()),
                                    0,
                                    format!("{}:{line}", self.file),
                                )
                            });
                        e.2 += 1;
                    }
                } else {
                    self.expr(callee, *line);
                }
                self.args(args, *line);
            }
            Expr::MethodCall {
                target,
                method,
                args,
                line,
                ..
            } => {
                self.expr(target, *line);
                self.expr(method, *line);
                self.args(args, *line);
            }
            Expr::StaticCall {
                class,
                method,
                args,
                line,
            } => {
                self.class_expr(class, *line);
                self.expr(method, *line);
                self.args(args, *line);
            }
            Expr::New { class, args, line } => {
                self.class_expr(class, *line);
                self.args(args, *line);
            }
            Expr::AnonymousClass { decl, args, line } => {
                self.stmt(decl);
                self.args(args, *line);
            }
            Expr::FirstClassCallable { target, line } => self.expr(target, *line),
            Expr::Yield { key, value, .. } => {
                if let Some(k) = key {
                    self.expr(k, line);
                }
                if let Some(v) = value {
                    self.expr(v, line);
                }
            }
            Expr::Closure {
                params,
                body,
                return_type,
                ..
            } => {
                self.params(params, line);
                self.type_refs(return_type, line);
                self.stmts(body);
            }
            Expr::Isset(es) => es.iter().for_each(|e| self.expr(e, line)),
            Expr::Exit(e) => {
                if let Some(e) = e {
                    self.expr(e, line);
                }
            }
            Expr::Include { path, line, .. } => self.expr(path, *line),
        }
    }
}

fn collect_files(dir: &Path, exclude: &[String]) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for entry in walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0
                || !(name.starts_with('.')
                    || name == "node_modules"
                    || exclude.iter().any(|x| x == name.as_ref()))
        })
    {
        match entry {
            Ok(e)
                if e.file_type().is_file()
                    && e.path()
                        .extension()
                        .is_some_and(|x| x == "php" || x == "phtml") =>
            {
                out.push(e.into_path())
            }
            Ok(_) => {}
            Err(e) => errors.push((e.path().unwrap_or(dir).to_path_buf(), e.to_string())),
        }
    }
    out.sort();
    (out, errors)
}

pub fn run(dir: &Path, json: bool, exclude: &[String]) -> ExitCode {
    if !dir.is_dir() {
        eprintln!("phc check: {} is not a directory", dir.display());
        return ExitCode::from(64);
    }
    let registry = phc_ext::default_registry();
    let mut report = Report::default();
    let (files, errors) = collect_files(dir, exclude);
    report.parse_errors.extend(errors);
    for path in files {
        report.files += 1;
        let rel = path
            .strip_prefix(dir)
            .unwrap_or(&path)
            .display()
            .to_string();
        let src = match std::fs::read(&path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                report.parse_errors.push((path.clone(), e.to_string()));
                continue;
            }
        };
        match phc_syntax::parse_php_source(&src, Some(path.clone())) {
            Ok(program) => {
                let mut w = Walker {
                    report: &mut report,
                    file: rel,
                    ctx: FileCtx::default(),
                };
                w.stmts(&program.statements);
            }
            Err(e) => report
                .parse_errors
                .push((PathBuf::from(rel), e.to_string())),
        }
    }

    let fn_known = |lower: &str| {
        report.declared_functions.contains(lower) || registry.functions.contains_key(lower)
    };
    let missing_functions: Vec<_> = report
        .function_refs
        .iter()
        .filter(|(lower, (_, fallback, _, _))| {
            !fn_known(lower) && !fallback.as_deref().is_some_and(fn_known)
        })
        .map(|(_, (name, fallback, n, at))| {
            let shown = if fallback.is_some() {
                name.rsplit('\\').next().unwrap_or(name).to_string()
            } else {
                name.clone()
            };
            (shown, *n, at.clone())
        })
        .collect();
    let mut merged: IndexMap<String, (usize, String)> = IndexMap::new();
    for (name, n, at) in missing_functions {
        let e = merged.entry(name).or_insert((0, at));
        e.0 += n;
    }
    let missing_classes: Vec<_> = report
        .class_refs
        .iter()
        .filter(|(lower, _)| {
            !report.declared_classes.contains(*lower) && !registry.classes.contains_key(*lower)
        })
        .map(|(_, (name, n, at))| (name.clone(), *n, at.clone()))
        .collect();

    if json {
        let v = serde_json::json!({
            "files": report.files,
            "scope": "static symbol inventory; dynamic behavior and semantic compatibility require execution tests",
            "parse_errors": report.parse_errors.iter().map(|(p, e)| serde_json::json!({"file": p.display().to_string(), "error": e})).collect::<Vec<_>>(),
            "unsupported_functions": merged.iter().map(|(n, (c, at))| serde_json::json!({"name": n, "uses": c, "first": at})).collect::<Vec<_>>(),
            "unresolved_classes": missing_classes.iter().map(|(n, c, at)| serde_json::json!({"name": n, "uses": c, "first": at})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        println!(
            "phc check: {} PHP files under {}",
            report.files,
            dir.display()
        );
        println!("  scope: static symbol inventory; not a semantic compatibility guarantee");
        println!(
            "  declared: {} functions, {} classes/interfaces/traits",
            report.declared_functions.len(),
            report.declared_classes.len()
        );
        if report.parse_errors.is_empty() {
            println!("  parse: all files parsed");
        } else {
            println!("  parse errors ({}):", report.parse_errors.len());
            for (p, e) in &report.parse_errors {
                println!("    {}: {e}", p.display());
            }
        }
        if merged.is_empty() {
            println!("  functions: every called function is available");
        } else {
            println!("  functions not available in PHC ({}):", merged.len());
            for (n, (c, at)) in &merged {
                println!("    {n}()  x{c}  first at {at}");
            }
        }
        if missing_classes.is_empty() {
            println!("  classes: every referenced class is available");
        } else {
            println!(
                "  classes not declared in the project or PHC ({}):",
                missing_classes.len()
            );
            for (n, c, at) in &missing_classes {
                println!("    {n}  x{c}  first at {at}");
            }
        }
    }
    if report.parse_errors.is_empty() && merged.is_empty() && missing_classes.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
