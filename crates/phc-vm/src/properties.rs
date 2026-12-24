//! Declaring-class storage for private properties and visibility-aware projections.
use crate::eval::{LBase, LPath, RequestIsolate};
use crate::registry::FileCtx;
use indexmap::IndexMap;
use phc_syntax::{PropertyDecl, Visibility};
use phc_value::{ObjectId, PhpValue};
use std::sync::Arc;
type Contract = (String, PropertyDecl, Arc<FileCtx>);
impl RequestIsolate {
    pub(crate) fn declared_property_contract(&self, class: &str, name: &str) -> Option<Contract> {
        let mut class = self.canonical_class_key(&class.to_ascii_lowercase());
        for _ in 0..64 {
            let def = self.class_def(&class)?;
            if let Some(property) = def.properties.get(name) {
                return Some((
                    class,
                    property.clone(),
                    def.property_contexts
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| Arc::clone(&def.ctx)),
                ));
            }
            class = def.parent.as_ref()?.to_ascii_lowercase();
        }
        None
    }
    pub(crate) fn instance_property_contract(
        &self,
        id: ObjectId,
        name: &str,
        scoped: bool,
    ) -> Option<Contract> {
        let class = self.object_class_lower(id);
        if let Some((owner, name)) = name.strip_prefix('\0').and_then(|n| n.split_once('\0')) {
            if owner == "*" {
                return self.declared_property_contract(&class, name);
            }
            let owner = self.canonical_class_key(&owner.to_ascii_lowercase());
            if !self.instance_of(&class, &owner) {
                return None;
            }
            let contract = self.declared_property_contract(&owner, name)?;
            return (contract.0 == owner && contract.1.visibility == Visibility::Private)
                .then_some(contract);
        }
        if scoped
            && let Some(scope) = self.frame().class.as_ref().map(|c| c.to_ascii_lowercase())
            && self.instance_of(&class, &scope)
            && let Some(contract) = self.declared_property_contract(&scope, name)
            && contract.0 == scope
            && contract.1.visibility == Visibility::Private
            && !contract.1.is_static
        {
            return Some(contract);
        }
        self.declared_property_contract(&class, name)
    }
    /// Exact slot name for a property declared by an explicit reflection owner.
    pub fn property_key_for_owner(&self, owner: &str, name: &str) -> String {
        if let Some((owner, p, _)) = self.declared_property_contract(owner, name)
            && p.visibility == Visibility::Private
            && !p.is_static
        {
            return format!("\0{}\0{}", self.class_display_name(&owner), p.name);
        }
        name.to_string()
    }
    pub(crate) fn property_storage_key(&self, id: ObjectId, name: &str) -> String {
        if name.starts_with('\0') {
            return name.to_string();
        }
        match self.instance_property_contract(id, name, true) {
            Some((owner, p, _)) if p.visibility == Visibility::Private && !p.is_static => {
                self.property_key_for_owner(&owner, &p.name)
            }
            _ => name.to_string(),
        }
    }
    pub(crate) fn property_path(&self, path: &LPath) -> LPath {
        let mut out = path.clone();
        if let LBase::Prop(id, name) = &path.base {
            out.base = LBase::Prop(*id, self.property_storage_key(*id, name));
        }
        out
    }
    pub(crate) fn property_display_name(name: &str) -> &str {
        name.rsplit('\0').next().unwrap_or(name)
    }
    pub fn iter_properties(&self, id: ObjectId) -> impl Iterator<Item = (&String, PhpValue)> {
        self.arena
            .get(id)
            .into_iter()
            .flat_map(|o| o.properties.keys())
            .map(move |k| (k, self.stored_property_value(id, k)))
    }
    fn stored_property_value(&self, id: ObjectId, key: &str) -> PhpValue {
        if let Some(reference) = self.property_refs.get(&(id, key.to_string())) {
            return self
                .refs
                .get(*reference)
                .map(|v| self.reference_snapshot(v))
                .unwrap_or_default();
        }
        self.arena
            .get(id)
            .and_then(|o| o.properties.get(key))
            .map(|v| self.reference_snapshot(v))
            .unwrap_or_default()
    }
    pub(crate) fn visible_property_keys(&self, id: ObjectId) -> Vec<String> {
        self.arena
            .get(id)
            .map(|object| {
                object
                    .properties
                    .keys()
                    .filter(
                        |key| match self.instance_property_contract(id, key, false) {
                            Some((owner, p, _)) => self.property_visible(&owner, p.visibility),
                            None => !key.starts_with('\0'),
                        },
                    )
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
    /// Borrow a public property name only until its value is ready to encode.
    pub fn public_property_at(&self, id: ObjectId, index: usize) -> Option<(&str, PhpValue)> {
        let (key, _) = self.arena.get(id)?.properties.get_index(index)?;
        let visible = match self.instance_property_contract(id, key, false) {
            Some((_, p, _)) => p.visibility == Visibility::Public,
            None => !key.starts_with('\0'),
        };
        visible.then(|| {
            (
                Self::property_display_name(key),
                self.stored_property_value(id, key),
            )
        })
    }

    /// PHP property names/values visible in caller scope, or public-only for encoders.
    pub fn object_properties(&self, id: ObjectId, public_only: bool) -> IndexMap<String, PhpValue> {
        let mut out = IndexMap::new();
        if let Some(object) = self.arena.get(id) {
            for key in object.properties.keys() {
                let visible = match self.instance_property_contract(id, key, false) {
                    Some((owner, p, _)) => {
                        if public_only {
                            p.visibility == Visibility::Public
                        } else {
                            self.property_visible(&owner, p.visibility)
                        }
                    }
                    None => !key.starts_with('\0'),
                };
                if visible {
                    out.insert(
                        Self::property_display_name(key).to_string(),
                        self.stored_property_value(id, key),
                    );
                }
            }
        }
        out
    }
    /// PHP's mangled private/protected names for serialization and object-to-array casts.
    pub fn wire_object_properties(&self, id: ObjectId) -> IndexMap<String, PhpValue> {
        let mut out = IndexMap::new();
        if let Some(object) = self.arena.get(id) {
            for key in object.properties.keys() {
                let name = match self.instance_property_contract(id, key, false) {
                    Some((owner, p, _)) => match p.visibility {
                        Visibility::Private => self.property_key_for_owner(&owner, &p.name),
                        Visibility::Protected => format!("\0*\0{}", p.name),
                        Visibility::Public => p.name,
                    },
                    None => key.clone(),
                };
                out.insert(name, self.stored_property_value(id, key));
            }
        }
        out
    }
    pub(crate) fn hydrated_property_key(&self, id: ObjectId, name: &str) -> String {
        if let Some((owner, field)) = name.strip_prefix('\0').and_then(|n| n.split_once('\0')) {
            if owner == "*" {
                return field.to_string();
            }
            if self.instance_of(&self.object_class_lower(id), &owner.to_ascii_lowercase()) {
                return self.property_key_for_owner(owner, field);
            }
        }
        self.property_storage_key(id, name)
    }
}
