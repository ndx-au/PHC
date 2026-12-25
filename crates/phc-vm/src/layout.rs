//! Immutable links belong to the parsed script. The reverse edge from
//! FileCtx is weak, so evicting a script releases even recursive methods.
use crate::RequestIsolate;
use crate::registry::{ClassDef, ClassTemplate, FileCtx};
use crate::symbols::{ClassId, PropertySlot, UnitId};
use indexmap::IndexMap;
use phc_syntax::{PropertyDecl, Visibility};
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug)]
pub struct ResolvedProperty {
    pub key: String,
    pub owner: String,
    pub decl: PropertyDecl,
    pub ctx: Arc<FileCtx>,
}

#[derive(Debug, Eq, PartialEq, Hash)]
pub(crate) struct LinkKey {
    pub unit: UnitId,
    // The script owns both the AST and this table for its entire lifetime.
    pub declaration: ClassId,
    pub parent: Option<ClassId>,
    pub traits: Vec<ClassId>,
    pub interfaces: Vec<ClassId>,
}

#[derive(Debug, Default)]
pub(crate) struct Links {
    declarations: RwLock<std::collections::HashMap<usize, ClassId>>,
    layouts: RwLock<std::collections::HashMap<LinkKey, Arc<ClassLayout>>>,
}
impl Links {
    /// Only named AST declarations resident in this parsed script are eligible.
    pub fn declaration(&self, stmt: &phc_syntax::Stmt, fallback: ClassId) -> ClassId {
        let address = std::ptr::from_ref(stmt) as usize;
        if let Some(id) = self.declarations.read().unwrap().get(&address) {
            return *id;
        }
        let mut declarations = self.declarations.write().unwrap();
        if declarations.len() >= 4096 {
            return fallback;
        }
        *declarations.entry(address).or_insert(fallback)
    }

    pub fn get(&self, key: &LinkKey) -> Option<Arc<ClassLayout>> {
        self.layouts.read().unwrap().get(key).cloned()
    }
    pub fn publish(&self, key: LinkKey, layout: Arc<ClassLayout>) -> Arc<ClassLayout> {
        let mut links = self.layouts.write().unwrap();
        // Bound polymorphic sites even when a new dependency appears on every request.
        if links.len() >= 4096 {
            return layout;
        }
        links.entry(key).or_insert(layout).clone()
    }
}

#[derive(Debug)]
pub struct ClassLayout {
    pub identity: ClassId,
    pub parent: Option<ClassId>,
    pub template: Arc<ClassTemplate>,
    pub properties: Box<[ResolvedProperty]>,
    pub lookup: IndexMap<String, PropertySlot>,
    // Resolve to the declaring table, respecting trait adaptations and overrides.
    pub methods: IndexMap<String, String>,
    pub throwable: bool,
}

impl RequestIsolate {
    pub(crate) fn dependency_id(&self, name: &str) -> Option<ClassId> {
        let def = self.class_def(&self.canonical_class_key(name))?;
        Some(def.layout.as_ref().map_or(def.identity, |l| l.identity))
    }

    pub(crate) fn link(&self, def: &ClassDef, parent: Option<ClassId>) -> Arc<ClassLayout> {
        let mut chain = vec![def];
        let mut current = def;
        while let Some(name) = &current.parent
            && chain.len() < 64
        {
            let Some(next) = self.class_def(&self.canonical_class_key(name)) else {
                break;
            };
            chain.push(next);
            current = next;
        }
        let mut properties = IndexMap::new();
        let mut methods = IndexMap::new();
        let mut throwable = false;
        for class in chain.into_iter().rev() {
            throwable |= class.lower_name == "throwable"
                || class
                    .interfaces
                    .iter()
                    .any(|i| i.eq_ignore_ascii_case("Throwable"));
            for method in class.methods.keys().chain(class.native_methods.keys()) {
                methods.insert(method.clone(), class.lower_name.clone());
            }
            for p in class.properties.values().filter(|p| !p.is_static) {
                let key = if p.visibility == Visibility::Private {
                    format!("\0{}\0{}", class.name, p.name)
                } else {
                    p.name.clone()
                };
                properties.insert(
                    key.clone(),
                    ResolvedProperty {
                        key,
                        owner: class.name.clone(),
                        decl: p.clone(),
                        ctx: class
                            .property_contexts
                            .get(&p.name)
                            .unwrap_or(&class.ctx)
                            .clone(),
                    },
                );
            }
        }
        let lookup = properties
            .keys()
            .enumerate()
            .map(|(i, k)| {
                (
                    k.clone(),
                    PropertySlot(u32::try_from(i).expect("property limit")),
                )
            })
            .collect();
        Arc::new(ClassLayout {
            identity: ClassId::fresh(),
            parent,
            template: def.template.clone(),
            properties: properties.into_values().collect(),
            lookup,
            methods,
            throwable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry};
    use phc_value::PhpValue;
    #[test]
    fn conditional_parent_alias_is_linked_per_dependency() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("classes.php");
        std::fs::write(
            &path,
            r#"<?php
            if ($choice) { class ParentImpl {public $a=1;function val(){return $this->a;}} }
            else { class ParentImpl {public $b=2;function val(){return $this->b;}} }
            class_alias('ParentImpl','AliasBase');
            class Child extends AliasBase {public static $count=0;}
            $c=new Child;
            echo $c->val(),Child::$count++;
        "#,
        )
        .unwrap();
        let cache = ScriptCache::with_limits(4 * 1024 * 1024, 60_000);
        let registry = Arc::new(core_registry());
        let sandbox = crate::SandboxPolicy::default();
        sandbox.roots().unwrap();
        let run = |choice| {
            let mut iso = RequestIsolate::new(registry.clone(), cache.clone());
            iso.sandbox = sandbox.clone();
            iso.set_var("choice", PhpValue::Bool(choice));
            iso.include_file(path.to_str().unwrap(), phc_syntax::IncludeKind::Require)
                .unwrap();
            assert_eq!(iso.take_output(), if choice { b"10" } else { b"20" });
            iso.classes["child"].layout.clone().unwrap()
        };
        let first = run(true);
        let second = run(false);
        assert_eq!(first.template.identity, second.template.identity);
        assert_ne!(first.identity, second.identity);
        assert_ne!(first.parent, second.parent);
        assert!(Arc::ptr_eq(&first, &run(true)));
    }
}
