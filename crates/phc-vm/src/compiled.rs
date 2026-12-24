//! One immutable generation per authorized source. AST addresses are only
//! meaningful inside the generation that owns the corresponding allocations.
use crate::{
    bytecode::{self, CompileError, VerifiedChunk, VerifyError},
    eval::scan_file_ctx,
    exec::{compile_method, function_template, qualify},
    layout::Links,
    registry::{ClassDef, ClassTemplate, FileCtx, FunctionTemplate, UserMethod},
    symbols::{Capture, SymbolTable, UnitId},
};
use phc_syntax::{Expr, MethodDecl, Param, Program, Stmt};
use phc_value::FrozenValue;
use std::{collections::HashMap, sync::Arc};

type Result<T> = std::result::Result<T, VerifyError>;
type Code = Arc<VerifiedChunk>;
fn address<T>(value: &T) -> usize {
    std::ptr::from_ref(value) as usize
}

#[derive(Debug)]
pub enum CompiledBody {
    Verified(Code),
    // The owner retains the AST, including the original statement addresses.
    Fallback,
}
impl CompiledBody {
    fn from_code(code: Option<Code>) -> Self {
        code.map_or(Self::Fallback, Self::Verified)
    }
    fn code(&self) -> Option<Code> {
        match self {
            Self::Verified(code) => Some(code.clone()),
            Self::Fallback => None,
        }
    }
}

#[derive(Debug)]
struct CompiledFunction {
    template: Arc<FunctionTemplate>,
    body: CompiledBody,
}
#[derive(Debug)]
struct CompiledClass {
    template: Arc<ClassTemplate>,
    bodies: Box<[CompiledBody]>,
}
#[derive(Debug)]
struct CompiledClosure {
    capture: Arc<Capture>,
    body: CompiledBody,
}

#[derive(Default, Debug)]
struct Sites {
    functions: HashMap<usize, usize>,
    classes: HashMap<usize, usize>,
    methods: HashMap<usize, (usize, usize)>,
    closures: HashMap<usize, usize>,
    namespaces: HashMap<usize, Arc<FileCtx>>,
    loops: HashMap<usize, Code>,
}

#[derive(Debug)]
pub struct CompiledUnit {
    unit_id: UnitId,
    pub(crate) program: Arc<Program>,
    pub(crate) ctx: Arc<FileCtx>,
    symbols: SymbolTable,
    constants: Box<[FrozenValue]>,
    offsets: HashMap<usize, usize>,
    pub(crate) entry: CompiledBody,
    functions: Box<[CompiledFunction]>,
    classes: Box<[CompiledClass]>,
    closures: Box<[CompiledClosure]>,
    sites: Sites,
    compiled_count: usize,
    fallback_count: usize,
    retained_bytes: u64,
}
const _: () = {
    const fn share<T: Send + Sync>() {}
    share::<CompiledUnit>();
};

fn checked(result: std::result::Result<VerifiedChunk, CompileError>) -> Result<Option<Code>> {
    match result {
        Ok(code) => Ok(Some(Arc::new(code))),
        Err(CompileError::Verification(e)) => Err(e),
        Err(_) => Ok(None),
    }
}

fn lower(params: &[Param], body: &[Stmt], by_ref: bool) -> Result<Option<Code>> {
    checked(bytecode::compile_function(params, body, by_ref))
}

impl CompiledUnit {
    pub(crate) fn pool(&self, code: &VerifiedChunk) -> Option<&[FrozenValue]> {
        let start = *self.offsets.get(&address(code))?;
        self.constants
            .get(start..start + code.chunk().constants.len())
    }

    pub fn unit_id(&self) -> UnitId {
        self.unit_id
    }
    pub fn compiled_count(&self) -> usize {
        self.compiled_count
    }
    pub fn fallback_count(&self) -> usize {
        self.fallback_count
    }
    pub fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }
    pub(crate) fn namespace(&self, stmt: &Stmt) -> Option<Arc<FileCtx>> {
        self.sites.namespaces.get(&address(stmt)).cloned()
    }
    pub(crate) fn function(&self, body: &Arc<Vec<Stmt>>) -> Option<Arc<FunctionTemplate>> {
        Some(
            self.functions[*self.sites.functions.get(&address(&**body))?]
                .template
                .clone(),
        )
    }
    pub(crate) fn method(&self, m: &MethodDecl) -> Option<UserMethod> {
        let &(class, method) = self.sites.methods.get(&address(&*m.params))?;
        Some(
            self.classes[class]
                .template
                .methods
                .get_index(method)?
                .1
                .clone(),
        )
    }
    fn closure(&self, body: &Arc<Vec<Stmt>>) -> Option<&CompiledClosure> {
        self.closures
            .get(*self.sites.closures.get(&address(&**body))?)
    }
    pub(crate) fn capture(&self, body: &Arc<Vec<Stmt>>) -> Option<Arc<Capture>> {
        Some(self.closure(body)?.capture.clone())
    }
    pub(crate) fn closure_code(&self, body: &Arc<Vec<Stmt>>) -> Option<Code> {
        self.closure(body)?.body.code()
    }
    pub(crate) fn loop_code(&self, stmt: &Stmt) -> Option<Code> {
        self.sites.loops.get(&address(stmt)).cloned()
    }

    pub(crate) fn build(
        program: Arc<Program>,
        links: &Arc<Links>,
        source_bytes: u64,
    ) -> Result<Arc<Self>> {
        let _unmetered = phc_value::quota::Quota::default().enter();
        let mut ctx = scan_file_ctx(
            &program.statements,
            program.file_path.clone(),
            program.strict_types,
            None,
        );
        ctx.links = Arc::downgrade(links);
        let ctx = Arc::new(ctx);
        let entry = CompiledBody::from_code(checked(bytecode::compile_entry(&program.statements))?);
        let mut builder = Builder::default();
        builder.block(
            &ctx,
            &program.statements,
            matches!(entry, CompiledBody::Fallback),
        )?;
        let mut unit = Self {
            unit_id: ctx.unit.id,
            symbols: ctx.unit.snapshot(),
            ctx,
            program,
            entry,
            functions: builder.functions.into(),
            classes: builder.classes.into(),
            closures: builder.closures.into(),
            sites: builder.sites,
            constants: Box::default(),
            offsets: HashMap::new(),
            compiled_count: 0,
            fallback_count: 0,
            retained_bytes: 0,
        };
        let mut pool = Vec::new();
        let mut offsets = HashMap::new();
        let mut compiled = 0;
        let mut fallback = 0;
        let mut bytes = size_of::<Self>()
            + builder.ast_bytes
            + size_of_val(&*unit.functions)
            + size_of_val(&*unit.classes)
            + size_of_val(&*unit.closures);
        for body in unit.bodies() {
            if matches!(body, CompiledBody::Fallback) {
                fallback += 1;
            }
        }
        for code in unit.chunks() {
            compiled += 1;
            let chunk = code.chunk();
            offsets.insert(address(&**code), pool.len());
            for value in &chunk.constants {
                pool.push(
                    FrozenValue::try_from(value).map_err(|_| VerifyError::BadReference {
                        table: "request value",
                        index: pool.len(),
                    })?,
                );
            }
            bytes += size_of::<VerifiedChunk>()
                + size_of_val(&*code.instructions)
                + size_of_val(&*code.handlers)
                + size_of_val(&*code.declarations)
                + size_of_val(&*code.closures)
                + chunk.code.capacity() * size_of::<bytecode::Op>()
                + chunk.lines.capacity() * size_of::<u32>()
                + chunk.constants.capacity() * size_of::<phc_value::PhpValue>()
                + chunk.local_names.capacity() * size_of::<String>()
                + chunk
                    .local_names
                    .iter()
                    .map(String::capacity)
                    .sum::<usize>();
        }
        unit.constants = pool.into();
        unit.offsets = offsets;
        bytes += map_bytes(&unit.offsets)
            + map_bytes(&unit.sites.functions)
            + map_bytes(&unit.sites.classes)
            + map_bytes(&unit.sites.methods)
            + map_bytes(&unit.sites.closures)
            + map_bytes(&unit.sites.loops)
            + map_bytes(&unit.sites.namespaces)
            + size_of::<FileCtx>() * (1 + unit.sites.namespaces.len());
        unit.compiled_count = compiled;
        unit.fallback_count = fallback;
        // Charge a source allowance for variable strings and the recent-source
        // guard in addition to syntax nodes, templates and actual code storage.
        unit.retained_bytes = source_bytes * 2
            + (bytes
                + size_of_val(&*unit.constants)
                + unit
                    .symbols
                    .iter()
                    .map(|s| s.capacity() + size_of::<String>())
                    .sum::<usize>()) as u64;
        verify_unit(&unit)?;
        let unit = Arc::new(unit);
        unit.ctx.unit.compiled.set(Arc::downgrade(&unit)).unwrap();
        Ok(unit)
    }
    fn bodies(&self) -> impl Iterator<Item = &CompiledBody> {
        std::iter::once(&self.entry)
            .chain(self.functions.iter().map(|f| &f.body))
            .chain(self.classes.iter().flat_map(|c| c.bodies.iter()))
            .chain(self.closures.iter().map(|c| &c.body))
    }
    fn chunks(&self) -> impl Iterator<Item = &Code> {
        self.bodies()
            .filter_map(|body| match body {
                CompiledBody::Verified(code) => Some(code),
                _ => None,
            })
            .chain(self.sites.loops.values())
    }
}

fn map_bytes<K, V>(map: &HashMap<K, V>) -> usize {
    map.capacity() * (size_of::<(K, V)>() + 1)
}

pub fn verify_unit(unit: &CompiledUnit) -> Result<()> {
    let check = |table, index, len| {
        if index < len {
            Ok(())
        } else {
            Err(VerifyError::BadReference { table, index })
        }
    };
    for &index in unit.sites.functions.values() {
        check("function", index, unit.functions.len())?;
    }
    for &index in unit.sites.classes.values() {
        check("class", index, unit.classes.len())?;
    }
    for &(index, method) in unit.sites.methods.values() {
        check("class", index, unit.classes.len())?;
        check("method", method, unit.classes[index].template.methods.len())?;
    }
    for &index in unit.sites.closures.values() {
        check("closure", index, unit.closures.len())?;
    }
    for symbol in unit
        .functions
        .iter()
        .filter_map(|f| f.template.symbol)
        .chain(unit.classes.iter().filter_map(|c| c.template.symbol))
    {
        check("symbol", symbol.0 as usize, unit.symbols.len())?;
    }
    for code in unit.chunks() {
        code.check_window()?;
        for ins in &code.instructions {
            if let bytecode::Op::Namespace(index) = ins.op
                && !matches!(
                    unit.program.statements.get(index as usize),
                    Some(Stmt::Namespace { body: Some(_), .. })
                )
            {
                return Err(VerifyError::BadReference {
                    table: "namespace",
                    index: index as usize,
                });
            }
            if let bytecode::Op::DeclareClass(index) = ins.op
                && !matches!(
                    unit.program.statements.get(index as usize),
                    Some(Stmt::ClassDecl { .. })
                )
            {
                return Err(VerifyError::BadReference {
                    table: "class statement",
                    index: index as usize,
                });
            }
        }
        let pool = unit.pool(code).ok_or(VerifyError::BadReference {
            table: "constant range",
            index: code.chunk().constants.len(),
        })?;
        for (offset, value) in code.chunk().constants.iter().enumerate() {
            if !value.strict_eq(&pool[offset].to_php_value()) {
                return Err(VerifyError::BadReference {
                    table: "constant",
                    index: offset,
                });
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Builder {
    sites: Sites,
    functions: Vec<CompiledFunction>,
    classes: Vec<CompiledClass>,
    closures: Vec<CompiledClosure>,
    ast_bytes: usize,
}
impl Builder {
    fn defaults(&mut self, ctx: &Arc<FileCtx>, params: &[Param]) -> Result<()> {
        self.ast_bytes += size_of_val(params);
        for value in params.iter().filter_map(|p| p.default.as_ref()) {
            self.expr(ctx, value)?;
        }
        Ok(())
    }
    fn expr(&mut self, ctx: &Arc<FileCtx>, expr: &Expr) -> Result<()> {
        self.ast_bytes += size_of::<Expr>();
        if let Expr::Closure {
            params,
            body,
            is_arrow,
            uses,
            returns_reference,
            ..
        } = expr
        {
            self.defaults(ctx, params)?;
            let capture = ctx.unit.capture(params, body, *is_arrow, uses);
            let code = checked(bytecode::compile_function(params, body, *returns_reference))?;
            let fallback = code.is_none();
            self.sites
                .closures
                .insert(address(&**body), self.closures.len());
            self.closures.push(CompiledClosure {
                capture,
                body: CompiledBody::from_code(code),
            });
            self.block(ctx, body, fallback)?;
        }
        if let Expr::AnonymousClass { decl, .. } = expr {
            self.block(ctx, std::slice::from_ref(decl), true)?;
        }
        let mut result = Ok(());
        crate::language::any_child(expr, |child| {
            result = self.expr(ctx, child);
            result.is_err()
        });
        result
    }
    fn block(&mut self, ctx: &Arc<FileCtx>, stmts: &[Stmt], loops: bool) -> Result<()> {
        self.ast_bytes += size_of_val(stmts);
        for stmt in stmts {
            if loops
                && matches!(
                    stmt,
                    Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. }
                )
                && let Some(code) = checked(bytecode::compile_stmt(stmt))?
            {
                self.sites.loops.insert(address(stmt), code);
            }
            match stmt {
                Stmt::Namespace {
                    name,
                    body: Some(body),
                } => {
                    let mut ns = scan_file_ctx(
                        body,
                        ctx.file_path.clone(),
                        ctx.strict_types,
                        name.as_ref()
                            .map(|s| s.trim_start_matches('\\').to_owned())
                            .filter(|s| !s.is_empty()),
                    );
                    ns.unit = ctx.unit.clone();
                    ns.links = ctx.links.clone();
                    let ns = Arc::new(ns);
                    self.block(&ns, body, true)?;
                    self.sites.namespaces.insert(address(stmt), ns);
                }
                Stmt::FunctionDecl {
                    name,
                    params,
                    body,
                    returns_reference,
                    return_type,
                    ..
                } => {
                    self.defaults(ctx, params)?;
                    let code = lower(params, body, *returns_reference)?;
                    let template = function_template(
                        ctx,
                        qualify(ctx, name),
                        params,
                        body,
                        *returns_reference,
                        return_type,
                        code.clone(),
                    );
                    self.sites
                        .functions
                        .insert(address(&**body), self.functions.len());
                    self.functions.push(CompiledFunction {
                        template,
                        body: CompiledBody::from_code(code.clone()),
                    });
                    self.ast_bytes += size_of::<FunctionTemplate>();
                    self.block(ctx, body, code.is_none())?;
                }
                Stmt::ClassDecl {
                    name,
                    methods,
                    properties,
                    is_trait,
                    is_interface,
                    is_abstract,
                    is_final,
                    is_enum,
                    extends,
                    implements,
                    attributes,
                    constants,
                    enum_cases,
                    enum_backing,
                    ..
                } => {
                    let mut def = ClassDef::new(qualify(ctx, name));
                    def.ctx = ctx.clone();
                    def.symbol = ctx.unit.symbol(&def.lower_name);
                    def.is_trait = *is_trait;
                    def.is_interface = *is_interface;
                    def.is_enum = *is_enum;
                    def.is_final = *is_final;
                    def.is_abstract = *is_abstract;
                    def.attributes = attributes.clone();
                    def.enum_backing = enum_backing.clone();
                    for c in constants {
                        self.expr(ctx, &c.value)?;
                        def.pending_constants
                            .insert(c.name.clone(), c.value.clone());
                        def.constant_visibilities
                            .insert(c.name.clone(), c.visibility);
                    }
                    for e in enum_cases.iter().filter_map(|c| c.value.as_ref()) {
                        self.expr(ctx, e)?;
                    }

                    def.parent = extends.clone();
                    def.interfaces = implements.clone();
                    for p in properties {
                        if let Some(value) = &p.default {
                            self.expr(ctx, value)?;
                        }
                        def.property_contexts.insert(p.name.clone(), ctx.clone());
                        def.properties.insert(p.name.clone(), p.clone());
                    }
                    let mut bodies = Vec::new();
                    let index = self.classes.len();
                    self.sites.classes.insert(address(stmt), index);
                    for m in methods {
                        let code = match &m.body {
                            Some(body) => lower(&m.params, body, m.returns_reference)?,
                            None => None,
                        };
                        let method = compile_method(&def, m, ctx, code);
                        if m.body.is_some() {
                            bodies.push(CompiledBody::from_code(method.bytecode.clone()));
                        }
                        let (slot, _) =
                            def.methods.insert_full(m.name.to_ascii_lowercase(), method);
                        self.sites
                            .methods
                            .insert(address(&*m.params), (index, slot));
                    }
                    self.ast_bytes += size_of::<ClassTemplate>()
                        + size_of_val(&properties[..])
                        + size_of_val(&methods[..])
                        + methods.len() * size_of::<UserMethod>();
                    self.classes.push(CompiledClass {
                        template: def.template,
                        bodies: bodies.into(),
                    });
                    for m in methods {
                        self.defaults(ctx, &m.params)?;
                        if let Some(body) = &m.body {
                            self.block(ctx, body, self.method_fallback(m))?;
                        }
                    }
                }
                Stmt::Echo(es) | Stmt::Unset { targets: es } => {
                    for e in es {
                        self.expr(ctx, e)?;
                    }
                }
                Stmt::Expr { expr, .. }
                | Stmt::Throw(expr)
                | Stmt::Return(Some(expr))
                | Stmt::Break(Some(expr))
                | Stmt::Continue(Some(expr)) => self.expr(ctx, expr)?,
                Stmt::Block(b) | Stmt::Declare { body: Some(b), .. } => {
                    self.block(ctx, b, loops)?
                }
                Stmt::If {
                    condition,
                    then_branch,
                    elseif_branches,
                    else_branch,
                } => {
                    self.expr(ctx, condition)?;
                    self.block(ctx, then_branch, loops)?;
                    for (c, b) in elseif_branches {
                        self.expr(ctx, c)?;
                        self.block(ctx, b, loops)?;
                    }
                    if let Some(b) = else_branch {
                        self.block(ctx, b, loops)?;
                    }
                }
                Stmt::While { condition, body } | Stmt::DoWhile { condition, body } => {
                    self.expr(ctx, condition)?;
                    self.block(ctx, body, loops)?;
                }
                Stmt::For {
                    init,
                    condition,
                    update,
                    body,
                } => {
                    for e in init.iter().chain(condition).chain(update) {
                        self.expr(ctx, e)?;
                    }
                    self.block(ctx, body, loops)?;
                }
                Stmt::Foreach {
                    iterable,
                    key_var,
                    value_var,
                    body,
                    ..
                } => {
                    self.expr(ctx, iterable)?;
                    if let Some(e) = key_var {
                        self.expr(ctx, e)?;
                    }
                    self.expr(ctx, value_var)?;
                    self.block(ctx, body, loops)?;
                }
                Stmt::Switch { expr, cases } => {
                    self.expr(ctx, expr)?;
                    for c in cases {
                        if let Some(e) = &c.condition {
                            self.expr(ctx, e)?;
                        }
                        self.block(ctx, &c.body, loops)?;
                    }
                }
                Stmt::Try {
                    body,
                    catches,
                    finally_body,
                } => {
                    self.block(ctx, body, loops)?;
                    for c in catches {
                        self.block(ctx, &c.body, loops)?;
                    }
                    if let Some(b) = finally_body {
                        self.block(ctx, b, loops)?;
                    }
                }
                Stmt::StaticVar { vars } => {
                    for (_, e) in vars {
                        if let Some(e) = e {
                            self.expr(ctx, e)?;
                        }
                    }
                }
                Stmt::ConstDecl { constants } => {
                    for (_, e) in constants {
                        self.expr(ctx, e)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn method_fallback(&self, m: &MethodDecl) -> bool {
        let (class, slot) = self.sites.methods[&address(&*m.params)];
        self.classes[class].template.methods[slot]
            .bytecode
            .is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RequestIsolate, ScriptCache, core_registry, telemetry::attempts};
    use phc_value::PhpValue;

    #[test]
    fn phpt_files_lower_without_fallback() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/phpt");
        let mut count = 0;
        for dir in std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter(|p| p.path().is_dir())
        {
            for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
                let path = file.path();
                if path.extension().is_none_or(|ext| ext != "phpt") {
                    continue;
                }
                let data = std::fs::read_to_string(&path).unwrap();
                let (_, body) = data.split_once("--FILE--\n").unwrap();
                let source = body.split("\n--").next().unwrap();
                let program = phc_syntax::parse_php_source(source, None).unwrap();
                let unit =
                    CompiledUnit::build(Arc::new(program), &Arc::default(), source.len() as u64)
                        .unwrap();
                assert_eq!(unit.fallback_count(), 0, "{path:?}");
                count += 1;
            }
        }
        assert!(count >= 15);
    }

    #[test]
    fn invalid_table_indices_fail_before_admission() {
        let src = "<?php function f(){return 's';} class C {} $f=fn()=>1;";
        let program = Arc::new(phc_syntax::parse_php_source(src, None).unwrap());
        let unit =
            CompiledUnit::build(program, &Arc::new(Links::default()), src.len() as u64).unwrap();
        let mut unit = Arc::try_unwrap(unit).unwrap();
        macro_rules! corrupt {
            ($sites:ident,$table:literal) => {{
                let key = *unit.sites.$sites.keys().next().unwrap();
                let old = unit.sites.$sites.insert(key, usize::MAX).unwrap();
                assert_eq!(
                    verify_unit(&unit),
                    Err(VerifyError::BadReference {
                        table: $table,
                        index: usize::MAX
                    })
                );
                unit.sites.$sites.insert(key, old);
            }};
        }
        corrupt!(functions, "function");
        corrupt!(classes, "class");
        corrupt!(closures, "closure");
        let symbols = std::mem::take(&mut unit.symbols);
        assert!(matches!(
            verify_unit(&unit),
            Err(VerifyError::BadReference {
                table: "symbol",
                ..
            })
        ));
        unit.symbols = symbols;
        unit.constants = Box::default();
        assert!(matches!(
            verify_unit(&unit),
            Err(VerifyError::BadReference {
                table: "constant range",
                ..
            })
        ));
    }

    #[test]
    fn include_observes_callback_writes_without_creating_skipped_locals() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main.php");
        std::fs::write(
            &main,
            "<?php function mutate(){global $a;$a++;} include __DIR__.'/included.php';",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("included.php"),
            "<?php $a=3;if(false){$skipped=0;} mutate();echo $a;",
        )
        .unwrap();
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
        let outcome = iso.execute_main(&main);
        assert!(outcome.fatal.is_none() && outcome.uncaught.is_none());
        assert_eq!(iso.take_output(), b"4");
        assert_eq!(iso.read_var("skipped"), None);
    }

    #[test]
    fn verified_entry_returns_from_include_and_syncs_locals() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("entry.php");
        std::fs::write(
            &file,
            "<?php $a=2;$b=3;$b=$a+$b;echo 'value=', $b;return $b;",
        )
        .unwrap();
        let cache = ScriptCache::new();
        let mut iso = RequestIsolate::new(Arc::new(core_registry()), cache.clone());
        let unit = cache.load_script(&file, &iso.sandbox).unwrap();
        assert_eq!((unit.compiled_count(), unit.fallback_count()), (1, 0));
        let before = attempts();
        for _ in 0..2 {
            let result = iso
                .include_file(file.to_str().unwrap(), phc_syntax::IncludeKind::Require)
                .unwrap();
            assert_eq!(result, PhpValue::Int(5));
            assert_eq!(iso.read_var("b"), Some(PhpValue::Int(5)));
            assert_eq!(iso.take_output(), b"value=5");
        }
        assert_eq!(attempts(), before);
    }
}
