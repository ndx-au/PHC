#![forbid(unsafe_code)]

use crate::arena::VarSlot;
use crate::eval::{RequestIsolate, VmSignal};
use crate::registry::{ClassDef, FileCtx, UserFunctionDef, UserMethod};
use phc_syntax::{Expr, Stmt, TraitAdaptation, TraitUse};
use phc_value::PhpValue;
use std::collections::HashSet;
use std::sync::Arc;

impl RequestIsolate {
    pub fn throw_value(&mut self, v: PhpValue) -> VmSignal {
        match v {
            PhpValue::Object(id) => {
                let class = self
                    .arena
                    .get(id)
                    .map(|o| o.class_name.to_ascii_lowercase())
                    .unwrap_or_default();
                if self.instance_of(&class, "throwable") {
                    VmSignal::Throw(id)
                } else {
                    self.throw_error(
                        "Error",
                        "Cannot throw objects that do not implement Throwable",
                    )
                }
            }
            _ => self.throw_error("Error", "Can only throw objects"),
        }
    }

    pub(crate) fn resolve_catch_type(&self, raw: &str) -> String {
        self.current_ctx().resolve_class(raw).to_ascii_lowercase()
    }

    pub fn hoist_declarations(&mut self, stmts: &[Stmt]) {
        let ctx = self.current_ctx();
        for stmt in stmts {
            match stmt {
                Stmt::FunctionDecl { .. } => self.declare_function(stmt, &ctx),
                Stmt::Declare { body: Some(b), .. } => self.hoist_declarations(b),
                _ => {}
            }
        }
        for stmt in stmts {
            if let Stmt::ClassDecl {
                name,
                extends,
                implements,
                used_traits,
                ..
            } = stmt
            {
                let fq = qualify(&ctx, name).to_ascii_lowercase();
                if self.class_def(&fq).is_some() {
                    continue;
                }
                let deps_ready = extends
                    .iter()
                    .chain(implements.iter())
                    .chain(used_traits.iter().flat_map(|u| u.traits.iter()))
                    .all(|d| {
                        let dep = ctx.resolve_class(d).to_ascii_lowercase();
                        self.class_def(&self.canonical_class_key(&dep)).is_some()
                    });
                if deps_ready {
                    let _ = self.declare_class(stmt, &ctx, false);
                }
            }
        }
    }

    pub fn declare_function(&mut self, stmt: &Stmt, ctx: &Arc<FileCtx>) {
        let Stmt::FunctionDecl {
            returns_reference,
            name,
            params,
            return_type,
            body,
            ..
        } = stmt
        else {
            return;
        };
        let fq = qualify(ctx, name);
        let key = fq.to_ascii_lowercase();
        if self.functions.contains_key(&key) {
            return;
        }
        let template = ctx
            .unit
            .compiled()
            .and_then(|u| u.function(body))
            .unwrap_or_else(|| {
                let code = uncached_code(ctx, params, body, *returns_reference);
                function_template(ctx, fq, params, body, *returns_reference, return_type, code)
            });
        let def = UserFunctionDef {
            template,
            ctx: ctx.clone(),
        };
        self.declared_functions.push(def.clone());
        self.functions.insert(key, def);
    }

    pub fn declare_class(
        &mut self,
        stmt: &Stmt,
        ctx: &Arc<FileCtx>,
        allow_autoload: bool,
    ) -> Result<(), VmSignal> {
        let Stmt::ClassDecl {
            name,
            is_abstract,
            is_final,
            is_interface,
            is_trait,
            is_enum,
            enum_backing,
            extends,
            implements,
            used_traits,
            constants,
            properties,
            methods,
            enum_cases,
            attributes,
            ..
        } = stmt
        else {
            return Ok(());
        };
        let fq = qualify(ctx, name);
        let lower = fq.to_ascii_lowercase();

        let resolve_dep = |iso: &mut Self, raw: &str| -> Result<String, VmSignal> {
            let resolved = ctx.resolve_class(raw);
            let found = if allow_autoload {
                iso.ensure_class(&resolved)?
            } else {
                iso.class_def(&resolved.to_ascii_lowercase())
                    .is_some()
                    .then(|| resolved.to_ascii_lowercase())
            };
            if let Some(l) = found {
                return Ok(iso
                    .class_def(&l)
                    .map(|c| c.name.clone())
                    .unwrap_or(resolved));
            }
            Err(iso.throw_error("Error", &format!("Class \"{resolved}\" not found")))
        };

        let mut def = ClassDef::new(fq.clone());
        def.symbol = ctx.unit.symbol(&lower);
        def.is_abstract = *is_abstract;
        def.is_final = *is_final;
        def.is_interface = *is_interface;
        def.is_trait = *is_trait;
        def.is_enum = *is_enum;
        def.enum_backing = enum_backing.clone();
        def.ctx = Arc::clone(ctx);
        if *is_enum {
            def.is_final = true;
            if enum_backing.is_some() {
                def.interfaces.push("BackedEnum".into());
            }
            def.interfaces.push("UnitEnum".into());
        }
        if let Some(p) = extends {
            def.parent = Some(resolve_dep(self, p)?);
        }
        for i in implements {
            def.interfaces.push(resolve_dep(self, i)?);
        }

        // Anonymous statements are temporary copies. Enums install request-specific cases.
        let links = ctx
            .links
            .upgrade()
            .filter(|_| !*is_enum && !name.starts_with("class@anonymous"));
        if let Some(links) = &links {
            def.identity = links.declaration(stmt, def.identity);
        }
        let mut trait_ids = Vec::new();
        for raw in used_traits.iter().flat_map(|t| &t.traits) {
            let name = resolve_dep(self, raw)?;
            if let Some(id) = self.dependency_id(&name) {
                trait_ids.push(id);
            }
        }
        let key = crate::layout::LinkKey {
            unit: ctx.unit.id,
            declaration: def.identity,
            parent: def.parent.as_deref().and_then(|n| self.dependency_id(n)),
            traits: trait_ids,
            interfaces: def
                .interfaces
                .iter()
                .filter_map(|n| self.dependency_id(n))
                .collect(),
        };
        if let Some(layout) = links.as_ref().and_then(|links| links.get(&key)) {
            def.template = layout.template.clone();
            def.layout = Some(layout);
            for t in &def.template.traits {
                if let Some(td) = self.class_def(&t.to_ascii_lowercase()) {
                    def.static_properties.extend(td.static_properties.clone());
                    def.constants.extend(td.constants.clone());
                }
            }
        } else {
            def.attributes = attributes.clone();
            // Trait members are copied in first so the class's own members override them.
            for trait_use in used_traits {
                apply_trait_use(self, &mut def, trait_use, &fq, resolve_dep)?;
            }

            for c in constants {
                def.constant_metadata.insert(
                    c.name.clone(),
                    crate::registry::ClassConstantMetadata {
                        is_final: c.is_final,
                        type_hint: c.type_hint.clone(),
                        attributes: c.attributes.clone(),
                        ctx: Arc::clone(ctx),
                        is_enum_case: false,
                    },
                );
                def.constant_visibilities
                    .insert(c.name.clone(), c.visibility);
                def.pending_constants
                    .insert(c.name.clone(), c.value.clone());
            }
            // PHP places members imported from traits after the class's own declarations.
            let imported = std::mem::take(&mut def.properties);
            for p in properties {
                def.property_contexts.insert(p.name.clone(), ctx.clone());
                def.properties.insert(p.name.clone(), p.clone());
            }
            for m in methods {
                if m.name.eq_ignore_ascii_case("__construct") {
                    for parameter in m.params.iter() {
                        if let Some(visibility) = parameter.promoted_visibility {
                            def.property_contexts
                                .insert(parameter.name.clone(), Arc::clone(ctx));
                            def.properties.insert(
                                parameter.name.clone(),
                                phc_syntax::PropertyDecl {
                                    name: parameter.name.clone(),
                                    visibility,
                                    is_static: false,
                                    is_readonly: parameter.readonly,
                                    type_hint: parameter.type_hint.clone(),
                                    default: None,
                                    attributes: parameter.attributes.clone(),
                                },
                            );
                        }
                    }
                }
                let mut method = ctx
                    .unit
                    .compiled()
                    .and_then(|u| u.method(m))
                    .unwrap_or_else(|| {
                        let code = m.body.as_ref().and_then(|body| {
                            uncached_code(ctx, &m.params, body, m.returns_reference)
                        });
                        compile_method(&def, m, ctx, code)
                    });
                method.owner = fq.clone();
                def.methods.insert(m.name.to_ascii_lowercase(), method);
            }

            for (name, property) in imported {
                def.properties.entry(name).or_insert(property);
            }
            let layout = self.link(&def, key.parent);
            let layout = match links {
                Some(links) => links.publish(key, layout),
                None => layout,
            };
            def.template = layout.template.clone();
            def.layout = Some(layout);
        }
        let mut static_inits = Vec::new();
        for p in properties.iter().filter(|p| p.is_static) {
            if p.type_hint.is_none() || p.default.is_some() {
                def.static_properties.insert(p.name.clone(), PhpValue::Null);
            }
            if let Some(expr) = &p.default {
                static_inits.push((p.name.clone(), expr));
            }
        }
        self.classes.insert(lower.clone(), def);
        for (prop, expr) in static_inits {
            let v = self.eval_in_class_context(expr, &fq, ctx)?;
            if let Some(c) = self.classes.get_mut(&lower) {
                c.static_properties.insert(prop, v);
            }
        }
        if *is_enum {
            self.finish_enum_class(&lower, enum_cases, enum_backing.as_deref(), ctx, &fq)?;
        }
        if self.capturing_declarations
            && let Some(snapshot) = self.class_def(&lower).cloned()
        {
            self.declared_classes.push(snapshot);
        }
        Ok(())
    }

    /// Evaluates a constant expression (property default, class constant) with `self::` bound.
    pub fn eval_in_class_context(
        &mut self,
        expr: &Expr,
        class: &str,
        ctx: &Arc<FileCtx>,
    ) -> Result<PhpValue, VmSignal> {
        if let Some(v) = simple_literal(expr) {
            return Ok(v);
        }
        let frame = crate::eval::CallFrame {
            class: Some(class.to_string()),
            static_class: Some(class.to_string()),
            ..Default::default()
        };
        self.frames.push(frame);
        self.ctx_stack.push(Arc::clone(ctx));
        let r = self.initializer(expr);
        self.ctx_stack.pop();
        self.frames.pop();
        r
    }

    pub fn current_frame_var_slot(&self, name: &str) -> Option<&VarSlot> {
        self.frame().vars.get(name)
    }
}

fn apply_trait_use(
    iso: &mut RequestIsolate,
    def: &mut ClassDef,
    trait_use: &TraitUse,
    owner: &str,
    resolve: impl Fn(&mut RequestIsolate, &str) -> Result<String, VmSignal>,
) -> Result<(), VmSignal> {
    let mut skip = HashSet::new();
    for ad in &trait_use.adaptations {
        if let TraitAdaptation::InsteadOf {
            instead_of, method, ..
        } = ad
        {
            for ex in instead_of {
                let name = resolve(iso, ex)?;
                skip.insert((name.to_ascii_lowercase(), method.to_ascii_lowercase()));
            }
        }
    }
    for t in &trait_use.traits {
        let trait_name = resolve(iso, t)?;
        let Some(trait_def) = iso.class_def(&trait_name.to_ascii_lowercase()).cloned() else {
            continue;
        };
        let trait_lower = trait_name.to_ascii_lowercase();
        if !def
            .traits
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&trait_def.name))
        {
            def.traits.push(trait_def.name.clone());
        }
        for (k, m) in &trait_def.methods {
            if skip.contains(&(trait_lower.clone(), k.clone())) {
                continue;
            }
            if m.decl.is_abstract {
                let local_concrete = def
                    .methods
                    .get(k)
                    .is_some_and(|existing| !existing.decl.is_abstract);
                let inherited_concrete = def
                    .parent
                    .as_ref()
                    .and_then(|parent| iso.find_method(&parent.to_ascii_lowercase(), k))
                    .is_some_and(|(method, _)| match method {
                        crate::call::MethodRef::User(method) => !method.decl.is_abstract,
                        crate::call::MethodRef::Native(_) => true,
                    });
                if local_concrete || inherited_concrete {
                    continue;
                }
            }
            let mut copied = m.clone();
            copied.owner = owner.to_string();
            def.methods.insert(k.clone(), copied);
        }
        for (k, p) in &trait_def.properties {
            def.properties.insert(k.clone(), p.clone());
            def.property_contexts.insert(
                k.clone(),
                trait_def
                    .property_contexts
                    .get(k)
                    .cloned()
                    .unwrap_or_else(|| Arc::clone(&trait_def.ctx)),
            );
        }
        for (k, v) in &trait_def.static_properties {
            def.static_properties.insert(k.clone(), v.clone());
        }
        for (k, v) in &trait_def.constants {
            def.constants.insert(k.clone(), v.clone());
        }
        def.constant_visibilities
            .extend(trait_def.constant_visibilities.clone());
        def.constant_metadata
            .extend(trait_def.constant_metadata.clone());
        for (k, v) in &trait_def.pending_constants {
            def.pending_constants.insert(k.clone(), v.clone());
        }
        def.interfaces.extend(trait_def.interfaces.iter().cloned());

        for ad in &trait_use.adaptations {
            let TraitAdaptation::Alias {
                trait_name: qualified,
                method,
                alias,
                visibility,
            } = ad
            else {
                continue;
            };
            if let Some(q) = qualified {
                let resolved = resolve(iso, q)?;
                if !resolved.eq_ignore_ascii_case(&trait_name) {
                    continue;
                }
            }
            let Some(src) = trait_def.methods.get(&method.to_ascii_lowercase()) else {
                continue;
            };
            if alias.is_none() {
                if let Some(vis) = visibility
                    && let Some(existing) = def.methods.get_mut(&method.to_ascii_lowercase())
                {
                    let mut decl = (*existing.decl).clone();
                    decl.visibility = *vis;
                    existing.decl = Arc::new(decl);
                }
                continue;
            }
            let alias = alias.as_ref().expect("alias present");
            let mut copied = src.clone();
            copied.owner = owner.to_string();
            let mut decl = (*copied.decl).clone();
            decl.name = alias.clone();
            if let Some(vis) = visibility {
                decl.visibility = *vis;
            }
            copied.decl = Arc::new(decl);
            def.methods.insert(alias.to_ascii_lowercase(), copied);
        }
    }
    Ok(())
}

pub fn qualify(ctx: &FileCtx, name: &str) -> String {
    // Anonymous class names (`class@anonymous#N`) are unique per isolate. Prefixing the
    // enclosing namespace makes `new class` register one key and instantiate another.
    if name.contains("@anonymous") {
        return name.to_string();
    }
    match &ctx.namespace {
        Some(ns) if !ns.is_empty() => format!("{ns}\\{name}"),
        _ => name.to_string(),
    }
}

fn simple_literal(expr: &Expr) -> Option<PhpValue> {
    match expr {
        Expr::Null => Some(PhpValue::Null),
        Expr::Bool(b) => Some(PhpValue::Bool(*b)),
        Expr::Int(i) => Some(PhpValue::Int(*i)),
        Expr::String(s) => Some(PhpValue::String(s.clone())),
        Expr::Float(f) => f.parse::<f64>().ok().map(PhpValue::Float),
        Expr::ArrayLiteral(items) if items.is_empty() => Some(PhpValue::empty_array()),
        _ => None,
    }
}

// A sealed generation resolves code exclusively through its declaration table.
fn uncached_code(
    ctx: &FileCtx,
    params: &[phc_syntax::Param],
    body: &[Stmt],
    by_ref: bool,
) -> Option<Arc<crate::bytecode::VerifiedChunk>> {
    if ctx.unit.compiled.get().is_some() {
        return None;
    }
    crate::bytecode::compile_function(params, body, by_ref)
        .ok()
        .map(Arc::new)
}

pub(crate) fn function_template(
    ctx: &FileCtx,
    name: String,
    params: &Arc<Vec<phc_syntax::Param>>,
    body: &Arc<Vec<Stmt>>,
    returns_reference: bool,
    return_type: &Option<String>,
    bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
) -> Arc<crate::registry::FunctionTemplate> {
    let yields = crate::language::contains_yield_stmts(body);
    Arc::new(crate::registry::FunctionTemplate {
        identity: crate::symbols::FunctionId::fresh(),
        unit: ctx.unit.id,
        symbol: ctx.unit.symbol(&name.to_ascii_lowercase()),
        yields,
        returns_reference,
        name,
        params: params.clone(),
        return_type: return_type.clone(),
        body: body.clone(),
        bytecode,
    })
}

pub(crate) fn compile_method(
    def: &ClassDef,
    m: &phc_syntax::MethodDecl,
    ctx: &Arc<FileCtx>,
    bytecode: Option<Arc<crate::bytecode::VerifiedChunk>>,
) -> UserMethod {
    let yields = m
        .body
        .as_ref()
        .is_some_and(|body| crate::language::contains_yield_stmts(body));
    UserMethod {
        bytecode,
        yields,
        params: m.params.clone(),
        body: m.body.clone(),
        decl: Arc::new(m.clone()),
        owner: def.name.clone(),
        ctx: ctx.clone(),
    }
}
