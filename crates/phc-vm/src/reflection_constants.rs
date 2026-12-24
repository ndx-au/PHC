//! Class constant reflection, including lazy values and declaration provenance.
use super::*;
use crate::registry::ClassConstantMetadata;

fn entries(iso: &RequestIsolate, class: &str) -> Vec<(String, String)> {
    let root = iso.canonical_class_key(&class.trim_start_matches('\\').to_ascii_lowercase());
    let mut pending = vec![root.clone()];
    let mut seen_classes = std::collections::HashSet::new();
    let mut names = std::collections::HashSet::new();
    let mut out = Vec::new();
    while let Some(owner) = pending.pop() {
        if !seen_classes.insert(owner.clone()) {
            continue;
        }
        let Some(def) = iso.classes.get(&owner) else {
            continue;
        };
        for name in def
            .constant_metadata
            .keys()
            .chain(def.constants.keys())
            .chain(def.pending_constants.keys())
        {
            let visibility = def
                .constant_visibilities
                .get(name)
                .copied()
                .unwrap_or(Visibility::Public);
            if owner != root && visibility == Visibility::Private {
                continue;
            }
            if names.insert(name.clone()) {
                out.push((owner.clone(), name.clone()));
            }
        }
        pending.extend(
            def.interfaces
                .iter()
                .rev()
                .map(|i| iso.canonical_class_key(&i.to_ascii_lowercase())),
        );
        if let Some(parent) = &def.parent {
            pending.push(iso.canonical_class_key(&parent.to_ascii_lowercase()));
        }
    }
    out
}

fn owner_of(iso: &RequestIsolate, class: &str, name: &str) -> Option<String> {
    entries(iso, class)
        .into_iter()
        .find(|(_, n)| n == name)
        .map(|(owner, _)| owner)
}
fn metadata(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<ClassConstantMetadata> {
    let class = prop_str(iso, this, "class").to_ascii_lowercase();
    let key = iso.canonical_class_key(&class);
    iso.classes
        .get(&key)?
        .constant_metadata
        .get(&prop_str(iso, this, "name"))
        .cloned()
}
fn modifiers(iso: &RequestIsolate, owner: &str, name: &str) -> i64 {
    let visibility = iso
        .classes
        .get(owner)
        .and_then(|c| c.constant_visibilities.get(name))
        .copied()
        .unwrap_or(Visibility::Public);
    let bits = match visibility {
        Visibility::Public => 1,
        Visibility::Protected => 2,
        Visibility::Private => 4,
    };
    bits | if iso
        .classes
        .get(owner)
        .and_then(|c| c.constant_metadata.get(name))
        .is_some_and(|m| m.is_final)
    {
        32
    } else {
        0
    }
}
fn object_modifiers(iso: &RequestIsolate, this: Option<ObjectId>) -> i64 {
    let key = iso.canonical_class_key(&prop_str(iso, this, "class").to_ascii_lowercase());
    modifiers(iso, &key, &prop_str(iso, this, "name"))
}
fn make_constant(iso: &mut RequestIsolate, owner: &str, name: &str) -> R {
    let id = iso.create_object("reflectionclassconstant")?;
    iso.set_prop(
        id,
        "class",
        PhpValue::from_string(iso.class_display_name(owner)),
    );
    iso.set_prop(id, "name", PhpValue::from_string(name));
    Ok(PhpValue::Object(id))
}
fn value(iso: &mut RequestIsolate, owner: &str, name: &str) -> R {
    Ok(iso
        .reflect_class_constant_value(owner, name)?
        .unwrap_or(PhpValue::Bool(false)))
}
fn selected(iso: &RequestIsolate, owner: &str, name: &str, filter: Option<&PhpValue>) -> bool {
    filter.is_none_or(|f| f.is_null() || modifiers(iso, owner, name) & f.to_int() != 0)
}

pub(super) fn class_has_constant(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    Ok(PhpValue::Bool(
        owner_of(
            iso,
            &prop_str(iso, this, "name"),
            &ctx.arg_or_null(0).to_php_string(),
        )
        .is_some(),
    ))
}
pub(super) fn class_get_constant(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let Some(owner) = owner_of(iso, &prop_str(iso, this, "name"), &name) else {
        return Ok(PhpValue::Bool(false));
    };
    value(iso, &owner, &name)
}
pub(super) fn class_get_constants(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let mut out = PhpArray::new();
    for (owner, name) in entries(iso, &prop_str(iso, this, "name")) {
        if selected(iso, &owner, &name, ctx.arg(0)) {
            out.insert(name.clone(), value(iso, &owner, &name)?);
        }
    }
    Ok(PhpValue::from_array(out))
}
pub(super) fn class_get_reflection_constant(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    let Some(owner) = owner_of(iso, &prop_str(iso, this, "name"), &name) else {
        return Ok(PhpValue::Bool(false));
    };
    make_constant(iso, &owner, &name)
}
pub(super) fn class_get_reflection_constants(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let mut out = PhpArray::new();
    for (owner, name) in entries(iso, &prop_str(iso, this, "name")) {
        if selected(iso, &owner, &name, ctx.arg(0)) {
            out.push(make_constant(iso, &owner, &name)?);
        }
    }
    Ok(PhpValue::from_array(out))
}

pub(super) fn register(reg: &mut ExtensionRegistry) {
    let mut class = ClassDef::new("ReflectionClassConstant").with_interface("Reflector");
    for (name, bits) in [
        ("IS_PUBLIC", 1),
        ("IS_PROTECTED", 2),
        ("IS_PRIVATE", 4),
        ("IS_FINAL", 32),
    ] {
        class.add_constant(name, PhpValue::Int(bits));
    }
    class.add_native_method("__construct", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        let class = match ctx.arg_or_null(0) {
            PhpValue::Object(id) => iso.object_class_lower(id),
            other => other.to_php_string(),
        };
        let Some(key) = iso.ensure_class(&class)? else {
            return Err(iso.throw_error("ReflectionException", "Class does not exist"));
        };
        let name = ctx.arg_or_null(1).to_php_string();
        let Some(owner) = owner_of(iso, &key, &name) else {
            return Err(iso.throw_error(
                "ReflectionException",
                &format!("Constant {class}::{name} does not exist"),
            ));
        };
        iso.set_prop(
            id,
            "class",
            PhpValue::from_string(iso.class_display_name(&owner)),
        );
        iso.set_prop(id, "name", PhpValue::from_string(name));
        Ok(PhpValue::Null)
    });
    class.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    class.add_native_method("getDeclaringClass", |iso, this, _| {
        make_class(iso, &prop_str(iso, this, "class"))
    });
    class.add_native_method("getValue", |iso, this, _| {
        let owner = iso.canonical_class_key(&prop_str(iso, this, "class").to_ascii_lowercase());
        value(iso, &owner, &prop_str(iso, this, "name"))
    });
    class.add_native_method("getModifiers", |iso, this, _| {
        Ok(PhpValue::Int(object_modifiers(iso, this)))
    });
    class.add_native_method("isPublic", |iso, this, _| {
        Ok(PhpValue::Bool(object_modifiers(iso, this) & 1 != 0))
    });
    class.add_native_method("isProtected", |iso, this, _| {
        Ok(PhpValue::Bool(object_modifiers(iso, this) & 2 != 0))
    });
    class.add_native_method("isPrivate", |iso, this, _| {
        Ok(PhpValue::Bool(object_modifiers(iso, this) & 4 != 0))
    });
    class.add_native_method("isFinal", |iso, this, _| {
        Ok(PhpValue::Bool(object_modifiers(iso, this) & 32 != 0))
    });
    class.add_native_method("isEnumCase", |iso, this, _| {
        Ok(PhpValue::Bool(
            metadata(iso, this).is_some_and(|m| m.is_enum_case),
        ))
    });
    class.add_native_method("hasType", |iso, this, _| {
        Ok(PhpValue::Bool(
            metadata(iso, this).is_some_and(|m| m.type_hint.is_some()),
        ))
    });
    class.add_native_method("getType", |iso, this, _| {
        let (hint, ctx) = metadata(iso, this)
            .map(|m| (m.type_hint, m.ctx))
            .unwrap_or_default();
        make_type(iso, hint, &ctx)
    });
    class.add_native_method("getAttributes", |iso, this, ctx| {
        let (attrs, declaration_ctx) = metadata(iso, this)
            .map(|m| (m.attributes, m.ctx))
            .unwrap_or_default();
        filter_attributes(
            iso,
            attrs,
            ctx,
            &declaration_ctx,
            &prop_str(iso, this, "class"),
        )
    });
    class.add_native_method("isDeprecated", |iso, this, _| {
        Ok(PhpValue::Bool(metadata(iso, this).is_some_and(|m| {
            m.attributes.iter().any(|a| {
                m.ctx
                    .resolve_class(&a.name)
                    .eq_ignore_ascii_case("Deprecated")
            })
        })))
    });
    class.add_native_method("getDocComment", |_, _, _| Ok(PhpValue::Bool(false)));
    class.add_native_method("__toString", |iso, this, _| {
        let owner = prop_str(iso, this, "class").to_ascii_lowercase();
        let name = prop_str(iso, this, "name");
        let val = value(iso, &owner, &name)?;
        let bits = object_modifiers(iso, this);
        let visibility = if bits & 4 != 0 {
            "private"
        } else if bits & 2 != 0 {
            "protected"
        } else {
            "public"
        };
        let ty = metadata(iso, this)
            .and_then(|m| m.type_hint)
            .unwrap_or_else(|| {
                match &val {
                    PhpValue::Int(_) => "int",
                    PhpValue::Bool(_) => "bool",
                    PhpValue::Float(_) => "float",
                    PhpValue::String(_) => "string",
                    PhpValue::Array(_) => "array",
                    PhpValue::Null => "null",
                    _ => "object",
                }
                .to_string()
            });
        let display = match &val {
            PhpValue::Array(_) => "Array".to_string(),
            PhpValue::Object(_) => "Object".to_string(),
            _ => val.to_php_string(),
        };
        Ok(PhpValue::from_string(format!(
            "Constant [ {}{visibility} {ty} {name} ] {{ {display} }}\n",
            if bits & 32 != 0 { "final " } else { "" }
        )))
    });
    reg.register_class(class);
}
