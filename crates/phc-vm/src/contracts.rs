//! Shared property contracts for direct, compound and indirect writes.
use crate::eval::{LBase, LPath, RequestIsolate, VmSignal};
use crate::registry::FileCtx;
use phc_syntax::{PropertyDecl, Visibility};
use phc_value::PhpValue;
use std::sync::Arc;

impl RequestIsolate {
    pub(crate) fn read_initialized_property(&mut self, path: &LPath) -> Result<PhpValue, VmSignal> {
        if let Some(value) = self.read_path(path) {
            return Ok(value);
        }
        if let Some((owner, p, _)) = self.property_contract(&path.base)
            && p.type_hint.is_some()
        {
            return Err(self.throw_error(
                "Error",
                &format!(
                    "Typed property {owner}::${} must not be accessed before initialization",
                    p.name
                ),
            ));
        }
        Ok(PhpValue::Null)
    }

    pub(crate) fn property_contract(
        &self,
        base: &LBase,
    ) -> Option<(String, PropertyDecl, Arc<FileCtx>)> {
        match base {
            LBase::Prop(id, name) => self.instance_property_contract(*id, name, true),
            LBase::StaticProp(class, name) => self.declared_property_contract(class, name),
            _ => None,
        }
    }

    pub(crate) fn property_visible(&self, owner: &str, visibility: Visibility) -> bool {
        let scope = self.frame().class.as_ref().map(|c| c.to_ascii_lowercase());
        match visibility {
            Visibility::Public => true,
            Visibility::Private => scope.as_deref() == Some(owner),
            Visibility::Protected => {
                scope.is_some_and(|c| self.instance_of(&c, owner) || self.instance_of(owner, &c))
            }
        }
    }

    pub(crate) fn property_access(&mut self, base: &LBase) -> Result<(), VmSignal> {
        if let Some((owner, p, _)) = self.property_contract(base)
            && !self.property_visible(&owner, p.visibility)
        {
            return Err(self.throw_error(
                "Error",
                &format!("Cannot access non-public property {owner}::${}", p.name),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_property_write(
        &mut self,
        path: &LPath,
        value: PhpValue,
    ) -> Result<PhpValue, VmSignal> {
        self.validate_property_write_inner(path, value, true, false)
    }

    pub(crate) fn validate_property_reference(
        &mut self,
        path: &LPath,
        value: PhpValue,
    ) -> Result<PhpValue, VmSignal> {
        self.validate_property_write_inner(path, value, false, false)
    }

    pub fn hydrate_prop(
        &mut self,
        id: phc_value::ObjectId,
        name: &str,
        value: PhpValue,
    ) -> Result<(), VmSignal> {
        let key = self.hydrated_property_key(id, name);
        let path = LPath {
            base: LBase::Prop(id, key.clone()),
            dims: vec![],
        };
        let value = self.validate_property_write_inner(&path, value, false, true)?;
        let normalized = self.reference_path(&path);
        if matches!(normalized.base, LBase::Reference(_)) {
            self.write_path(&normalized, value)
        } else {
            self.set_prop(id, &key, value);
            Ok(())
        }
    }

    fn validate_property_write_inner(
        &mut self,
        path: &LPath,
        value: PhpValue,
        check_visibility: bool,
        hydration: bool,
    ) -> Result<PhpValue, VmSignal> {
        if check_visibility {
            self.property_access(&path.base)?;
        }
        let Some((owner, p, ctx)) = self.property_contract(&path.base) else {
            return Ok(value);
        };
        if p.is_readonly {
            let initialized = self
                .read_path(&LPath {
                    base: path.base.clone(),
                    dims: vec![],
                })
                .is_some();
            if initialized || (!hydration && !self.property_visible(&owner, Visibility::Protected))
            {
                return Err(self.throw_error(
                    "Error",
                    &format!("Cannot modify readonly property {owner}::${}", p.name),
                ));
            }
        }
        if path.dims.is_empty()
            && let Some(hint) = p.type_hint
        {
            let hint = hint
                .split('|')
                .map(|part| {
                    let nullable = part.starts_with('?');
                    let part = part.trim_start_matches('?');
                    let lower = part.to_ascii_lowercase();
                    let resolved = if matches!(
                        lower.as_str(),
                        "int"
                            | "float"
                            | "string"
                            | "bool"
                            | "mixed"
                            | "array"
                            | "object"
                            | "callable"
                            | "iterable"
                            | "null"
                            | "false"
                            | "true"
                    ) {
                        part.to_string()
                    } else if lower == "self" {
                        owner.clone()
                    } else if lower == "parent" {
                        self.classes
                            .get(&owner)
                            .and_then(|c| c.parent.clone())
                            .unwrap_or_default()
                    } else {
                        ctx.resolve_class(part)
                    };
                    format!("{}{resolved}", if nullable { "?" } else { "" })
                })
                .collect::<Vec<_>>()
                .join("|");
            if let Some(v) =
                self.checked_type_value(&value, &hint, self.current_ctx().strict_types)?
            {
                return Ok(v);
            }
            return Err(self.throw_error(
                "TypeError",
                &format!(
                    "Cannot assign {} to property {owner}::${} of type {hint}",
                    self.value_type_for_error(&value),
                    p.name
                ),
            ));
        }
        Ok(value)
    }
}
