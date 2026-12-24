//! Reflection as a first-class subsystem: metadata is read from `ClassDef` /
//! `UserFunctionDef`, including PHP 8 attributes. Symfony DI and Drupal plugin
//! discovery both require this, so stubs that return empty method lists are not
//! enough.

use crate::eval::{RequestIsolate, VmSignal};
use crate::registry::{CallContext, ClassDef, ExtensionRegistry, FileCtx, UserMethod};
use indexmap::IndexMap;
use phc_syntax::{Attribute, Expr, Visibility};
use phc_value::{ClosureId, ObjectId, PhpArray, PhpValue};
use std::sync::Arc;

type R = Result<PhpValue, VmSignal>;

const IS_INSTANCEOF: i64 = 2;

#[path = "reflection_constants.rs"]
mod constants;

pub fn register(reg: &mut ExtensionRegistry) {
    let mut attr = ClassDef::new("Attribute");
    attr.add_constant("TARGET_CLASS", PhpValue::Int(1));
    attr.add_constant("TARGET_FUNCTION", PhpValue::Int(2));
    attr.add_constant("TARGET_METHOD", PhpValue::Int(4));
    attr.add_constant("TARGET_PROPERTY", PhpValue::Int(8));
    attr.add_constant("TARGET_CLASS_CONSTANT", PhpValue::Int(16));
    attr.add_constant("TARGET_PARAMETER", PhpValue::Int(32));
    attr.add_constant("TARGET_ALL", PhpValue::Int(63));
    attr.add_constant("IS_REPEATABLE", PhpValue::Int(64));
    attr.add_native_method("__construct", |_, _, _| Ok(PhpValue::Null));
    reg.register_class(attr);

    let mut rc = ClassDef::new("ReflectionClass").with_interface("Reflector");
    for (name, value) in [
        ("IS_IMPLICIT_ABSTRACT", 16),
        ("IS_EXPLICIT_ABSTRACT", 64),
        ("IS_FINAL", 32),
        ("IS_READONLY", 65536),
    ] {
        rc.add_constant(name, PhpValue::Int(value));
    }
    rc.add_native_method("getModifiers", |iso, this, _| {
        Ok(PhpValue::Int(
            class_of(iso, this)
                .map(|c| {
                    (if c.is_interface {
                        16
                    } else if c.is_abstract {
                        64
                    } else {
                        0
                    }) | if c.is_final { 32 } else { 0 }
                })
                .unwrap_or(0),
        ))
    });
    rc.add_native_method("__construct", reflection_class_construct);
    rc.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rc.add_native_method("getShortName", |iso, this, _| {
        let n = prop_str(iso, this, "name");
        Ok(PhpValue::from_string(n.rsplit('\\').next().unwrap_or(&n)))
    });
    rc.add_native_method("getNamespaceName", |iso, this, _| {
        let n = prop_str(iso, this, "name");
        Ok(PhpValue::from_string(match n.rsplit_once('\\') {
            Some((ns, _)) => ns,
            None => "",
        }))
    });
    rc.add_native_method("isInterface", |iso, this, _| {
        flag(iso, this, |c| c.is_interface)
    });
    rc.add_native_method("isTrait", |iso, this, _| flag(iso, this, |c| c.is_trait));
    rc.add_native_method("isAbstract", |iso, this, _| {
        flag(iso, this, |c| c.is_abstract)
    });
    rc.add_native_method("isFinal", |iso, this, _| flag(iso, this, |c| c.is_final));
    rc.add_native_method("isEnum", |iso, this, _| flag(iso, this, |c| c.is_enum));
    rc.add_native_method("isInstantiable", |iso, this, _| {
        flag(iso, this, |c| {
            !c.is_abstract && !c.is_interface && !c.is_trait && !c.is_enum
        })
    });
    rc.add_native_method("isInternal", |iso, this, _| {
        let n = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(
            iso.extensions.classes.contains_key(&n.to_ascii_lowercase()),
        ))
    });
    rc.add_native_method("isUserDefined", |iso, this, _| {
        let n = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(
            !iso.extensions.classes.contains_key(&n.to_ascii_lowercase()),
        ))
    });
    rc.add_native_method("getFileName", |iso, this, _| {
        let Some(def) = class_of(iso, this) else {
            return Ok(PhpValue::Bool(false));
        };
        Ok(def
            .ctx
            .file_path
            .as_ref()
            .map(|p| PhpValue::from_string(p.display().to_string()))
            .unwrap_or(PhpValue::Bool(false)))
    });
    rc.add_native_method("getDocComment", |_, _, _| Ok(PhpValue::Bool(false)));
    rc.add_native_method("getStartLine", |_, _, _| Ok(PhpValue::Int(1)));
    rc.add_native_method("getEndLine", |_, _, _| Ok(PhpValue::Int(1)));
    rc.add_native_method("inNamespace", |iso, this, _| {
        Ok(PhpValue::Bool(prop_str(iso, this, "name").contains('\\')))
    });
    rc.add_native_method("isCloneable", |iso, this, _| {
        flag(iso, this, |c| {
            !c.is_abstract && !c.is_interface && !c.is_trait && !c.is_enum
        })
    });
    rc.add_native_method("getTraitNames", |iso, this, _| {
        let names = class_of(iso, this)
            .map(|c| c.traits.clone())
            .unwrap_or_default();
        Ok(PhpValue::from_array(PhpArray::from_vec(
            names.into_iter().map(PhpValue::from_string).collect(),
        )))
    });
    rc.add_native_method("getTraits", |iso, this, _| {
        let names = class_of(iso, this)
            .map(|c| c.traits.clone())
            .unwrap_or_default();
        let mut result = PhpArray::new();
        for name in names {
            result.insert(name.clone(), make_class(iso, &name)?);
        }
        Ok(PhpValue::from_array(result))
    });
    rc.add_native_method("getDefaultProperties", |iso, this, _| {
        let mut arr = PhpArray::new();
        if let Some(c) = class_of(iso, this) {
            for (k, v) in &c.static_properties {
                arr.insert(k.clone(), v.clone());
            }
        }
        Ok(PhpValue::from_array(arr))
    });
    rc.add_native_method("getParentClass", reflection_get_parent);
    rc.add_native_method("getInterfaceNames", |iso, this, _| {
        let class = prop_str(iso, this, "name");
        let names = collect_class_interfaces(iso, &class);
        Ok(PhpValue::from_array(PhpArray::from_vec(
            names.into_iter().map(PhpValue::from_string).collect(),
        )))
    });
    rc.add_native_method("getInterfaces", |iso, this, _| {
        let class = prop_str(iso, this, "name");
        let names = collect_class_interfaces(iso, &class);
        let mut arr = PhpArray::new();
        for n in names {
            arr.insert(n.clone(), make_class(iso, &n)?);
        }
        Ok(PhpValue::from_array(arr))
    });
    rc.add_native_method("implementsInterface", |iso, this, ctx| {
        let iface = ctx.arg_or_null(0).to_php_string().to_ascii_lowercase();
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        Ok(PhpValue::Bool(iso.instance_of(&class, &iface)))
    });
    rc.add_native_method("isSubclassOf", |iso, this, ctx| {
        let other = ctx.arg_or_null(0).to_php_string().to_ascii_lowercase();
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        Ok(PhpValue::Bool(
            iso.instance_of(&class, &other) && class != iso.canonical_class_key(&other),
        ))
    });
    rc.add_native_method("isInstance", |iso, this, ctx| {
        let PhpValue::Object(oid) = ctx.arg_or_null(0) else {
            return Err(iso.throw_error(
                "TypeError",
                "ReflectionClass::isInstance(): Argument #1 ($object) must be of type object",
            ));
        };
        let obj_class = iso
            .arena
            .get(oid)
            .map(|o| o.class_name.clone())
            .unwrap_or_default();
        let class = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(iso.instance_of(&obj_class, &class)))
    });
    rc.add_native_method("hasMethod", |iso, this, ctx| {
        let m = ctx.arg_or_null(0).to_php_string().to_ascii_lowercase();
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        Ok(PhpValue::Bool(iso.find_method(&class, &m).is_some()))
    });
    rc.add_native_method("getMethod", reflection_get_method);
    rc.add_native_method("getMethods", reflection_get_methods);
    rc.add_native_method("getConstructor", |iso, this, _| {
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        if iso.find_method(&class, "__construct").is_none() {
            return Ok(PhpValue::Null);
        }
        make_method(iso, this, "__construct")
    });
    rc.add_native_method("hasProperty", |iso, this, ctx| {
        let p = ctx.arg_or_null(0).to_php_string();
        let class = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(class_has_property(iso, &class, &p)))
    });
    rc.add_native_method("getProperty", reflection_get_property);
    rc.add_native_method("getProperties", reflection_get_properties);
    rc.add_native_method("hasConstant", constants::class_has_constant);
    rc.add_native_method("getConstant", constants::class_get_constant);
    rc.add_native_method("getConstants", constants::class_get_constants);
    rc.add_native_method(
        "getReflectionConstant",
        constants::class_get_reflection_constant,
    );
    rc.add_native_method(
        "getReflectionConstants",
        constants::class_get_reflection_constants,
    );
    rc.add_native_method("getAttributes", |iso, this, ctx| {
        let declaration_ctx = class_of(iso, this)
            .map(|c| Arc::clone(&c.ctx))
            .unwrap_or_default();
        let owner = prop_str(iso, this, "name");
        let attrs = class_of(iso, this)
            .map(|c| c.attributes.clone())
            .unwrap_or_default();
        filter_attributes(iso, attrs, ctx, &declaration_ctx, &owner)
    });
    rc.add_native_method("newInstanceWithoutConstructor", |iso, this, _| {
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        iso.create_object(&class).map(PhpValue::Object)
    });
    rc.add_native_method("newInstance", |iso, this, ctx| {
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        iso.instantiate(&class, ctx.args.clone(), ctx.named_args.clone())
            .map(PhpValue::Object)
    });
    rc.add_native_method("newInstanceArgs", |iso, this, ctx| {
        let class = prop_str(iso, this, "name").to_ascii_lowercase();
        let mut positional = Vec::new();
        if let PhpValue::Array(a) = ctx.arg_or_null(0) {
            for (_, v) in a.iter() {
                positional.push(v.clone());
            }
        }
        iso.instantiate(&class, positional, IndexMap::new())
            .map(PhpValue::Object)
    });
    rc.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(format!(
            "Class [ {} ]",
            prop_str(iso, this, "name")
        )))
    });
    reg.register_class(rc);
    reg.register_class(ClassDef::new("ReflectionObject").with_parent("ReflectionClass"));

    let mut rfa = ClassDef::new("ReflectionFunctionAbstract").with_interface("Reflector");
    rfa.is_abstract = true;
    rfa.add_native_method("getReturnType", |iso, this, _| {
        let (hint, ctx) = function_or_method_return_type(iso, this);
        make_type(iso, hint, &ctx)
    });
    rfa.add_native_method("hasReturnType", |iso, this, _| {
        Ok(PhpValue::Bool(
            function_or_method_return_type(iso, this).0.is_some(),
        ))
    });
    rfa.add_native_method("isVariadic", |iso, this, _| {
        Ok(PhpValue::Bool(
            function_or_method_params(iso, this)
                .iter()
                .any(|p| p.variadic),
        ))
    });
    rfa.add_native_method("isGenerator", |iso, this, _| {
        Ok(PhpValue::Bool(function_or_method_is_generator(iso, this)))
    });
    rfa.add_native_method("returnsReference", |iso, this, _| {
        let class = prop_str(iso, this, "class");
        let by_ref = if class.is_empty() {
            let name = prop_str(iso, this, "name").to_ascii_lowercase();
            iso.functions
                .get(&name)
                .is_some_and(|f| f.returns_reference)
        } else {
            method_of(iso, this).is_some_and(|m| m.decl.returns_reference)
        };
        Ok(PhpValue::Bool(by_ref))
    });
    rfa.add_native_method("isDeprecated", |_, _, _| Ok(PhpValue::Bool(false)));
    rfa.add_native_method("isClosure", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "\0is_closure"))
            .unwrap_or(PhpValue::Bool(false)))
    });
    rfa.add_native_method("getClosure", reflection_get_closure);
    rfa.add_native_method("getClosureThis", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "\0closure_this"))
            .unwrap_or(PhpValue::Null))
    });
    rfa.add_native_method("getClosureCalledClass", |iso, this, _| {
        reflection_closure_class(iso, this, "\0called_class")
    });
    rfa.add_native_method("getClosureScopeClass", |iso, this, _| {
        let scope = prop_str(iso, this, "\0scope_class");
        if scope.is_empty() {
            reflection_closure_class(iso, this, "\0called_class")
        } else {
            make_class(iso, &scope)
        }
    });
    rfa.add_native_method("isInternal", |iso, this, _| {
        Ok(PhpValue::Bool(function_or_method_is_internal(iso, this)))
    });
    rfa.add_native_method("isUserDefined", |iso, this, _| {
        Ok(PhpValue::Bool(!function_or_method_is_internal(iso, this)))
    });
    rfa.add_native_method("inNamespace", |iso, this, _| {
        Ok(PhpValue::Bool(
            function_or_method_name(iso, this).contains('\\'),
        ))
    });
    rfa.add_native_method("getNamespaceName", |iso, this, _| {
        let n = function_or_method_name(iso, this);
        Ok(PhpValue::from_string(match n.rsplit_once('\\') {
            Some((ns, _)) => ns,
            None => "",
        }))
    });
    rfa.add_native_method("getShortName", |iso, this, _| {
        let n = function_or_method_name(iso, this);
        Ok(PhpValue::from_string(n.rsplit('\\').next().unwrap_or(&n)))
    });
    rfa.add_native_method("getNumberOfRequiredParameters", |iso, this, _| {
        let params = function_or_method_params(iso, this);
        // Defaults before a required parameter do not make that position optional.
        let required = params
            .iter()
            .rposition(|p| p.default.is_none() && !p.variadic)
            .map_or(0, |index| index + 1);
        Ok(PhpValue::Int(required as i64))
    });
    reg.register_class(rfa);

    let mut rm = ClassDef::new("ReflectionMethod").with_parent("ReflectionFunctionAbstract");
    for (name, value) in [
        ("IS_PUBLIC", 1),
        ("IS_PROTECTED", 2),
        ("IS_PRIVATE", 4),
        ("IS_STATIC", 16),
        ("IS_FINAL", 32),
        ("IS_ABSTRACT", 64),
    ] {
        rm.add_constant(name, PhpValue::Int(value));
    }
    rm.add_native_method("getModifiers", |iso, this, _| {
        Ok(PhpValue::Int(method_modifiers(iso, this)))
    });
    rm.add_native_method("__construct", reflection_method_construct);
    rm.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rm.add_native_method("getDeclaringClass", |iso, this, _| {
        let class = prop_str(iso, this, "class");
        make_class(iso, &class)
    });
    rm.add_native_method("isStatic", |iso, this, _| {
        Ok(PhpValue::Bool(method_flag(iso, this, |m| m.decl.is_static)))
    });
    rm.add_native_method("isAbstract", |iso, this, _| {
        Ok(PhpValue::Bool(method_flag(iso, this, |m| {
            m.decl.is_abstract
        })))
    });
    rm.add_native_method("isPublic", |iso, this, _| {
        Ok(PhpValue::Bool(method_modifiers(iso, this) & 1 != 0))
    });
    rm.add_native_method("isProtected", |iso, this, _| {
        Ok(PhpValue::Bool(method_modifiers(iso, this) & 2 != 0))
    });
    rm.add_native_method("isPrivate", |iso, this, _| {
        Ok(PhpValue::Bool(method_modifiers(iso, this) & 4 != 0))
    });
    rm.add_native_method("isConstructor", |iso, this, _| {
        Ok(PhpValue::Bool(
            prop_str(iso, this, "name").eq_ignore_ascii_case("__construct"),
        ))
    });
    rm.add_native_method("isDestructor", |iso, this, _| {
        Ok(PhpValue::Bool(
            prop_str(iso, this, "name").eq_ignore_ascii_case("__destruct"),
        ))
    });
    rm.add_native_method("isFinal", |iso, this, _| {
        Ok(PhpValue::Bool(method_modifiers(iso, this) & 32 != 0))
    });
    rm.add_native_method("hasPrototype", |iso, this, _| {
        let hops = this
            .map(|id| iso.get_prop(id, "\0proto_hops").to_int())
            .unwrap_or(0);
        if hops >= 16 {
            return Ok(PhpValue::Bool(false));
        }
        let class = prop_str(iso, this, "class");
        let name = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(
            prototype_owner(iso, &class, &name).is_some(),
        ))
    });
    rm.add_native_method("getPrototype", |iso, this, _| {
        let class = prop_str(iso, this, "class");
        let name = prop_str(iso, this, "name");
        let hops = this
            .map(|id| iso.get_prop(id, "\0proto_hops").to_int())
            .unwrap_or(0);
        let Some(owner) = prototype_owner(iso, &class, &name) else {
            return Err(iso.throw_error("ReflectionException", "Method does not have a prototype"));
        };
        if owner.trim_start_matches('\\').eq_ignore_ascii_case(&class) {
            return Err(iso.throw_error("ReflectionException", "Method does not have a prototype"));
        }
        let id = iso.create_object("reflectionmethod")?;
        iso.set_prop(id, "class", PhpValue::from_string(owner));
        iso.set_prop(id, "name", PhpValue::from_string(name));
        iso.set_prop(id, "\0proto_hops", PhpValue::Int(hops + 1));
        Ok(PhpValue::Object(id))
    });
    rm.add_native_method("getNumberOfParameters", |iso, this, _| {
        Ok(PhpValue::Int(method_params(iso, this).len() as i64))
    });
    rm.add_native_method("getParameters", reflection_method_parameters);
    rm.add_native_method("getAttributes", |iso, this, ctx| {
        let declaration_ctx = method_of(iso, this)
            .map(|m| Arc::clone(&m.ctx))
            .unwrap_or_default();
        let owner = method_of(iso, this)
            .map(|m| m.owner.clone())
            .unwrap_or_default();
        let attrs = method_of(iso, this)
            .map(|m| m.decl.attributes.clone())
            .unwrap_or_default();
        filter_attributes(iso, attrs, ctx, &declaration_ctx, &owner)
    });
    rm.add_native_method("getDocComment", |_, _, _| Ok(PhpValue::Bool(false)));
    rm.add_native_method("getFileName", |iso, this, _| {
        let class = prop_str(iso, this, "class").to_ascii_lowercase();
        Ok(iso
            .classes
            .get(&class)
            .and_then(|c| c.ctx.file_path.as_ref())
            .map(|p| PhpValue::from_string(p.display().to_string()))
            .unwrap_or(PhpValue::Bool(false)))
    });
    rm.add_native_method("getStartLine", |_, _, _| Ok(PhpValue::Int(1)));
    rm.add_native_method("getEndLine", |_, _, _| Ok(PhpValue::Int(1)));
    rm.add_native_method("invoke", |iso, this, ctx| {
        let class = method_invocation_class(iso, this);
        let name = prop_str(iso, this, "name");
        let obj = ctx.arg_or_null(0);
        let args: Vec<PhpValue> = ctx.args.iter().skip(1).cloned().collect();
        match obj {
            PhpValue::Object(id) => iso.call_method(id, &name, args),
            _ => iso
                .call_static_method(
                    &class.to_ascii_lowercase(),
                    &name,
                    args,
                    Default::default(),
                    false,
                )
                .map(|(v, _)| v),
        }
    });
    rm.add_native_method("invokeArgs", |iso, this, ctx| {
        let class = method_invocation_class(iso, this);
        let name = prop_str(iso, this, "name");
        let obj = ctx.arg_or_null(0);
        let mut args = Vec::new();
        if let PhpValue::Array(a) = ctx.arg_or_null(1) {
            for (_, v) in a.iter() {
                args.push(v.clone());
            }
        }
        match obj {
            PhpValue::Object(id) => iso.call_method(id, &name, args),
            _ => iso
                .call_static_method(
                    &class.to_ascii_lowercase(),
                    &name,
                    args,
                    Default::default(),
                    false,
                )
                .map(|(v, _)| v),
        }
    });
    rm.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(format!(
            "Method [ public method {} ] {{ }}",
            prop_str(iso, this, "name")
        )))
    });
    reg.register_class(rm);

    let mut rp = ClassDef::new("ReflectionProperty");
    for (name, value) in [
        ("IS_PUBLIC", 1),
        ("IS_PROTECTED", 2),
        ("IS_PRIVATE", 4),
        ("IS_STATIC", 16),
        ("IS_READONLY", 128),
    ] {
        rp.add_constant(name, PhpValue::Int(value));
    }
    rp.add_native_method("__construct", reflection_property_construct);
    rp.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rp.add_native_method("getDeclaringClass", |iso, this, _| {
        make_class(iso, &prop_str(iso, this, "class"))
    });
    rp.add_native_method("isPublic", |iso, this, _| {
        Ok(PhpValue::Bool(property_contract_of(iso, this).is_none_or(
            |(_, p, _)| p.visibility == Visibility::Public,
        )))
    });
    rp.add_native_method("isPrivate", |iso, this, _| {
        Ok(PhpValue::Bool(property_contract_of(iso, this).is_some_and(
            |(_, p, _)| p.visibility == Visibility::Private,
        )))
    });
    rp.add_native_method("isProtected", |iso, this, _| {
        Ok(PhpValue::Bool(property_contract_of(iso, this).is_some_and(
            |(_, p, _)| p.visibility == Visibility::Protected,
        )))
    });
    rp.add_native_method("isStatic", |iso, this, _| {
        let class = prop_str(iso, this, "class").to_ascii_lowercase();
        let name = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(iso.classes.get(&class).is_some_and(|c| {
            c.properties.get(&name).is_some_and(|p| p.is_static)
        })))
    });
    rp.add_native_method("isReadOnly", |iso, this, _| {
        let class = prop_str(iso, this, "class").to_ascii_lowercase();
        let name = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(iso.classes.get(&class).is_some_and(|c| {
            c.properties.get(&name).is_some_and(|p| p.is_readonly)
        })))
    });
    rp.add_native_method("hasType", |iso, this, _| {
        Ok(PhpValue::Bool(property_type(iso, this).is_some()))
    });
    rp.add_native_method("getType", |iso, this, _| {
        let (hint, ctx) = property_contract_of(iso, this)
            .map(|(_, p, ctx)| (p.type_hint, ctx))
            .unwrap_or_default();
        make_type(iso, hint, &ctx)
    });
    rp.add_native_method("getValue", |iso, this, ctx| {
        let name = prop_str(iso, this, "name");
        match ctx.arg(0) {
            Some(PhpValue::Object(id)) => {
                let class = prop_str(iso, this, "class");
                let key = iso.property_key_for_owner(&class, &name);
                Ok(iso.get_prop(*id, &key))
            }
            _ => {
                let class = prop_str(iso, this, "class").to_ascii_lowercase();
                Ok(iso
                    .classes
                    .get(&class)
                    .and_then(|c| c.static_properties.get(&name).cloned())
                    .unwrap_or(PhpValue::Null))
            }
        }
    });
    rp.add_native_method("setValue", |iso, this, ctx| {
        let name = prop_str(iso, this, "name");
        match ctx.arg(0) {
            Some(PhpValue::Object(id)) => {
                let class = prop_str(iso, this, "class");
                let key = iso.property_key_for_owner(&class, &name);
                iso.hydrate_prop(*id, &key, ctx.arg_or_null(1))?;
                Ok(PhpValue::Null)
            }
            _ => Ok(PhpValue::Null),
        }
    });
    rp.add_native_method("getAttributes", |iso, this, ctx| {
        let (owner, attrs, declaration_ctx) = property_contract_of(iso, this)
            .map(|(owner, property, ctx)| (owner, property.attributes, ctx))
            .unwrap_or_default();
        filter_attributes(iso, attrs, ctx, &declaration_ctx, &owner)
    });
    rp.add_native_method("getDocComment", |_, _, _| Ok(PhpValue::Bool(false)));
    rp.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(format!(
            "Property [ public ${} ]",
            prop_str(iso, this, "name")
        )))
    });
    reg.register_class(rp);

    let mut rparam = ClassDef::new("ReflectionParameter");
    rparam.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rparam.add_native_method("getDeclaringClass", |iso, this, _| {
        let class = prop_str(iso, this, "class");
        if class.is_empty() {
            return Ok(PhpValue::Null);
        }
        let method = prop_str(iso, this, "method");
        let owner = find_user_method(iso, &class, &method)
            .map(|m| m.owner.clone())
            .unwrap_or(class);
        make_class(iso, &owner)
    });
    rparam.add_native_method("getDeclaringFunction", |iso, this, _| {
        let class = prop_str(iso, this, "class");
        let method = prop_str(iso, this, "method");
        if class.is_empty() {
            iso.instantiate(
                "reflectionfunction",
                vec![PhpValue::from_string(method)],
                IndexMap::new(),
            )
            .map(PhpValue::Object)
        } else {
            let id = iso.create_object("reflectionmethod")?;
            init_method(iso, id, &class, &method)?;
            Ok(PhpValue::Object(id))
        }
    });
    rparam.add_native_method("getPosition", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "position"))
            .unwrap_or(PhpValue::Int(0)))
    });
    rparam.add_native_method("isOptional", |iso, this, _| {
        Ok(PhpValue::Bool(
            this.map(|id| iso.get_prop(id, "optional").is_truthy())
                .unwrap_or(false),
        ))
    });
    rparam.add_native_method("isVariadic", |iso, this, _| {
        Ok(PhpValue::Bool(
            this.map(|id| iso.get_prop(id, "variadic").is_truthy())
                .unwrap_or(false),
        ))
    });
    rparam.add_native_method("isPassedByReference", |iso, this, _| {
        Ok(PhpValue::Bool(
            this.map(|id| iso.get_prop(id, "byRef").is_truthy())
                .unwrap_or(false),
        ))
    });
    rparam.add_native_method("allowsNull", |iso, this, _| {
        let hint = prop_str(iso, this, "type");
        Ok(PhpValue::Bool(
            hint.is_empty() || hint.starts_with('?') || hint.contains("null"),
        ))
    });
    rparam.add_native_method("hasType", |iso, this, _| {
        Ok(PhpValue::Bool(!prop_str(iso, this, "type").is_empty()))
    });
    rparam.add_native_method("getType", |iso, this, _| {
        let hint = prop_str(iso, this, "type");
        let class = prop_str(iso, this, "class");
        let method = prop_str(iso, this, "method");
        let ctx = ctx_of_method(iso, &class, &method);
        make_type(iso, if hint.is_empty() { None } else { Some(hint) }, &ctx)
    });
    rparam.add_native_method("isDefaultValueAvailable", |iso, this, _| {
        Ok(PhpValue::Bool(
            param_of(iso, this).is_some_and(|p| p.default.is_some()),
        ))
    });
    rparam.add_native_method("getDefaultValue", |iso, this, _| {
        let Some(p) = param_of(iso, this) else {
            return Err(iso.throw_error(
                "ReflectionException",
                "The parameter does not have a default value",
            ));
        };
        let Some(expr) = p.default else {
            return Err(iso.throw_error(
                "ReflectionException",
                "Internal error: Failed to retrieve the default value",
            ));
        };
        let class = prop_str(iso, this, "class");
        let method = prop_str(iso, this, "method");
        let ctx = ctx_of_method(iso, &class, &method);
        iso.eval_in_class_context(&expr, &class, &ctx)
    });
    rparam.add_native_method("isDefaultValueConstant", |iso, this, _| {
        Ok(PhpValue::Bool(
            param_of(iso, this)
                .and_then(|p| p.default)
                .is_some_and(|e| default_constant_name(&e).is_some()),
        ))
    });
    rparam.add_native_method("getDefaultValueConstantName", |iso, this, _| {
        Ok(param_of(iso, this)
            .and_then(|p| p.default)
            .and_then(|e| default_constant_name(&e))
            .map(PhpValue::from_string)
            .unwrap_or(PhpValue::Null))
    });
    rparam.add_native_method("isPromoted", |iso, this, _| {
        Ok(PhpValue::Bool(
            param_of(iso, this).is_some_and(|p| p.promoted_visibility.is_some()),
        ))
    });
    rparam.add_native_method("getAttributes", |iso, this, ctx| {
        let class = prop_str(iso, this, "class");
        let method = prop_str(iso, this, "method");
        let declaration_ctx = ctx_of_method(iso, &class, &method);
        let owner = find_user_method(iso, &class, &method)
            .map(|m| m.owner.clone())
            .unwrap_or(class);
        let attrs = param_of(iso, this)
            .map(|p| p.attributes)
            .unwrap_or_default();
        filter_attributes(iso, attrs, ctx, &declaration_ctx, &owner)
    });
    rparam.add_native_method("__toString", reflection_parameter_to_string);
    reg.register_class(rparam);

    let mut rtype = ClassDef::new("ReflectionType");
    rtype.is_abstract = true;
    rtype.add_native_method("__toString", |iso, this, _| str_prop(iso, this, "name"));
    reg.register_class(rtype);

    let mut ra = ClassDef::new("ReflectionAttribute");
    ra.add_constant("IS_INSTANCEOF", PhpValue::Int(IS_INSTANCEOF));
    ra.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    ra.add_native_method("getArguments", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "arguments"))
            .unwrap_or_else(PhpValue::empty_array))
    });
    ra.add_native_method("newInstance", reflection_attr_new_instance);
    reg.register_class(ra);

    let mut rt = ClassDef::new("ReflectionNamedType").with_parent("ReflectionType");
    rt.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rt.add_native_method("allowsNull", |iso, this, _| {
        let name = prop_str(iso, this, "name");
        Ok(PhpValue::Bool(
            matches!(name.as_str(), "mixed" | "null")
                || this.is_some_and(|id| iso.get_prop(id, "nullable").is_truthy()),
        ))
    });
    rt.add_native_method("isBuiltin", |iso, this, _| {
        let n = prop_str(iso, this, "name").to_ascii_lowercase();
        Ok(PhpValue::Bool(matches!(
            n.as_str(),
            "int"
                | "float"
                | "string"
                | "bool"
                | "array"
                | "object"
                | "mixed"
                | "void"
                | "never"
                | "null"
                | "false"
                | "true"
                | "callable"
                | "iterable"
        )))
    });
    rt.add_native_method("__toString", |iso, this, _| {
        let name = prop_str(iso, this, "name");
        let nullable = this
            .map(|id| iso.get_prop(id, "nullable").is_truthy())
            .unwrap_or(false);
        Ok(PhpValue::from_string(if nullable {
            format!("?{name}")
        } else {
            name
        }))
    });
    reg.register_class(rt);

    let mut ru = ClassDef::new("ReflectionUnionType").with_parent("ReflectionType");
    ru.add_native_method("getTypes", reflection_composite_get_types);
    ru.add_native_method("allowsNull", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "nullable"))
            .unwrap_or(PhpValue::Bool(false)))
    });
    ru.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(prop_str(iso, this, "string")))
    });
    reg.register_class(ru);

    let mut ri = ClassDef::new("ReflectionIntersectionType").with_parent("ReflectionType");
    ri.add_native_method("getTypes", reflection_composite_get_types);
    ri.add_native_method("allowsNull", |_, _, _| Ok(PhpValue::Bool(false)));
    ri.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(prop_str(iso, this, "string")))
    });
    reg.register_class(ri);

    let mut rf = ClassDef::new("ReflectionFunction").with_parent("ReflectionFunctionAbstract");
    rf.add_native_method("__construct", reflection_function_construct);
    rf.add_native_method("getName", |iso, this, _| str_prop(iso, this, "name"));
    rf.add_native_method("isAnonymous", |iso, this, _| {
        let anonymous = this.is_some_and(|id| match iso.get_prop(id, "\0closure") {
            PhpValue::Closure(cid) => iso.closures.get(cid).is_some_and(|c| c.target.is_none()),
            _ => false,
        });
        Ok(PhpValue::Bool(anonymous))
    });
    rf.add_native_method("getParameters", |iso, this, _| {
        let name = prop_str(iso, this, "name");
        let params = function_params_for_reflection(iso, this);
        let class = prop_str(iso, this, "\0called_class");
        make_parameters(
            iso,
            &class,
            &name,
            params.as_deref().map(|p| p.as_slice()).unwrap_or(&[]),
        )
    });
    rf.add_native_method("getNumberOfParameters", |iso, this, _| {
        Ok(PhpValue::Int(
            function_params_for_reflection(iso, this)
                .map(|p| p.len() as i64)
                .unwrap_or(0),
        ))
    });
    rf.add_native_method("invoke", |iso, this, ctx| {
        if let Some(cid) = reflected_closure(iso, this) {
            return iso
                .call_closure(cid, ctx.args.clone(), ctx.named_args.clone())
                .map(|(v, _)| v);
        }
        let name = prop_str(iso, this, "name");
        iso.call_function_named(&name, ctx.args.clone(), ctx.named_args.clone())
            .map(|(v, _)| v)
    });
    rf.add_native_method("getDocComment", |_, _, _| Ok(PhpValue::Bool(false)));
    rf.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(format!(
            "Function [ function {} ] {{ }}",
            prop_str(iso, this, "name")
        )))
    });
    reg.register_class(rf);

    reg.register_class(ClassDef::interface("Reflector").with_interface("Stringable"));
    constants::register(reg);
    reg.register_class(ClassDef::new("ReflectionException").with_parent("Exception"));
}

fn str_prop(iso: &RequestIsolate, this: Option<ObjectId>, name: &str) -> R {
    Ok(PhpValue::from_string(prop_str(iso, this, name)))
}

fn prop_str(iso: &RequestIsolate, this: Option<ObjectId>, name: &str) -> String {
    this.map(|id| iso.get_prop(id, name).to_php_string())
        .unwrap_or_default()
}

/// Interface closure shared by ReflectionClass and SPL introspection.
pub fn collect_class_interfaces(iso: &RequestIsolate, class: &str) -> Vec<String> {
    let root = iso.canonical_class_key(&class.trim_start_matches('\\').to_ascii_lowercase());
    let mut chain = Vec::new();
    let mut seen_classes = std::collections::HashSet::new();
    let mut current = Some(root);
    while let Some(key) = current {
        if !seen_classes.insert(key.clone()) {
            break;
        }
        let Some(def) = iso.classes.get(&key) else {
            break;
        };
        chain.push(key);
        current = if def.is_interface {
            None
        } else {
            def.parent
                .as_ref()
                .map(|p| iso.canonical_class_key(&p.to_ascii_lowercase()))
        };
    }
    let mut names = indexmap::IndexMap::new();
    let mut expanded = std::collections::HashSet::new();
    for key in chain.iter().rev() {
        let Some(def) = iso.classes.get(key) else {
            continue;
        };
        let mut direct = Vec::new();
        if def.is_interface {
            direct.extend(def.parent.iter().cloned());
        }
        direct.extend(def.interfaces.iter().cloned());
        for name in &direct {
            let key = iso.canonical_class_key(&name.to_ascii_lowercase());
            names.insert(key.clone(), iso.class_display_name(&key));
        }
        let mut pending: Vec<_> = direct.into_iter().rev().collect();
        while let Some(name) = pending.pop() {
            let key = iso.canonical_class_key(&name.to_ascii_lowercase());
            if !expanded.insert(key.clone()) {
                continue;
            }
            let Some(def) = iso.classes.get(&key) else {
                continue;
            };
            let mut parents = Vec::new();
            parents.extend(def.parent.iter().cloned());
            parents.extend(def.interfaces.iter().cloned());
            for parent in &parents {
                let key = iso.canonical_class_key(&parent.to_ascii_lowercase());
                names.insert(key.clone(), iso.class_display_name(&key));
            }
            pending.extend(parents.into_iter().rev());
        }
    }
    names.into_values().collect()
}

fn class_of(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<&ClassDef> {
    let n = prop_str(iso, this, "name");
    iso.classes
        .get(&iso.canonical_class_key(&n.to_ascii_lowercase()))
}

fn flag(iso: &RequestIsolate, this: Option<ObjectId>, f: impl Fn(&ClassDef) -> bool) -> R {
    Ok(PhpValue::Bool(class_of(iso, this).is_some_and(f)))
}

fn class_has_property(iso: &RequestIsolate, class: &str, name: &str) -> bool {
    let mut class = iso.canonical_class_key(&class.to_ascii_lowercase());
    let mut own = true;
    for _ in 0..64 {
        let Some(def) = iso.classes.get(&class) else {
            return false;
        };
        if let Some(property) = def.properties.get(name)
            && (own || property.visibility != Visibility::Private)
        {
            return true;
        }
        let Some(parent) = def.parent.as_ref() else {
            return false;
        };
        class = parent.to_ascii_lowercase();
        own = false;
    }
    false
}

fn find_user_method<'a>(
    iso: &'a RequestIsolate,
    class: &str,
    method: &str,
) -> Option<&'a UserMethod> {
    let method = method.to_ascii_lowercase();
    let mut cur = class.trim_start_matches('\\').to_ascii_lowercase();
    for _ in 0..64 {
        let def = iso.classes.get(&cur)?;
        if let Some(m) = def.methods.get(&method) {
            return Some(m);
        }
        cur = def.parent.as_ref()?.to_ascii_lowercase();
    }
    None
}

fn prototype_owner(iso: &RequestIsolate, class: &str, method: &str) -> Option<String> {
    let class = class.trim_start_matches('\\').to_ascii_lowercase();
    let method = method.to_ascii_lowercase();
    let def = iso.classes.get(&class)?;
    let parent = def.parent.clone();
    let interfaces = def.interfaces.clone();
    if let Some(parent) = parent {
        let pl = parent.to_ascii_lowercase();
        if pl != class && find_user_method(iso, &pl, &method).is_some() {
            return iso
                .classes
                .get(&pl)
                .map(|c| c.name.clone())
                .or(Some(parent));
        }
    }
    for iface in interfaces {
        let il = iface.to_ascii_lowercase();
        if il == class {
            continue;
        }
        if find_user_method(iso, &il, &method).is_some() {
            return iso.classes.get(&il).map(|c| c.name.clone()).or(Some(iface));
        }
    }
    None
}

fn method_of(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<&UserMethod> {
    let class = prop_str(iso, this, "class");
    let name = prop_str(iso, this, "name");
    find_user_method(iso, &class, &name)
}

fn ctx_of_method(iso: &RequestIsolate, class: &str, method: &str) -> Arc<FileCtx> {
    if class.is_empty()
        && let Some(f) = iso.functions.get(&method.to_ascii_lowercase())
    {
        return Arc::clone(&f.ctx);
    }
    find_user_method(iso, class, method)
        .map(|m| Arc::clone(&m.ctx))
        .unwrap_or_else(|| ctx_of_class(iso, class))
}

fn method_flag(
    iso: &RequestIsolate,
    this: Option<ObjectId>,
    f: impl Fn(&UserMethod) -> bool,
) -> bool {
    method_of(iso, this).is_some_and(f)
}

fn method_modifiers(iso: &RequestIsolate, this: Option<ObjectId>) -> i64 {
    method_of(iso, this)
        .map(|m| {
            visibility_modifier(m.decl.visibility)
                | if m.decl.is_static { 16 } else { 0 }
                | if m.decl.is_final { 32 } else { 0 }
                | if m.decl.is_abstract { 64 } else { 0 }
        })
        .unwrap_or(1)
}

fn visibility_modifier(visibility: Visibility) -> i64 {
    match visibility {
        Visibility::Public => 1,
        Visibility::Protected => 2,
        Visibility::Private => 4,
    }
}

fn method_params(iso: &RequestIsolate, this: Option<ObjectId>) -> Vec<phc_syntax::Param> {
    method_of(iso, this)
        .map(|m| (*m.params).clone())
        .unwrap_or_default()
}

fn param_of(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<phc_syntax::Param> {
    let class = prop_str(iso, this, "class");
    let method = prop_str(iso, this, "method");
    let pos = this
        .map(|id| iso.get_prop(id, "position").to_int())
        .unwrap_or(0) as usize;
    if class.is_empty() {
        iso.functions
            .get(&method.to_ascii_lowercase())?
            .params
            .get(pos)
            .cloned()
    } else {
        find_user_method(iso, &class, &method)?
            .params
            .get(pos)
            .cloned()
    }
}

fn reflection_parameter_to_string(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> R {
    let name = prop_str(iso, this, "name");
    let pos = this
        .map(|id| iso.get_prop(id, "position").to_int())
        .unwrap_or(0);
    let optional = this
        .map(|id| iso.get_prop(id, "optional").is_truthy())
        .unwrap_or(false);
    let hint = prop_str(iso, this, "type");
    let kind = if optional { "<optional>" } else { "<required>" };
    let mut s = format!("Parameter #{pos} [ {kind} ");
    if !hint.is_empty() {
        s.push_str(&hint);
        s.push(' ');
    }
    s.push('$');
    s.push_str(&name);
    if let Some(def) = parameter_default_export(iso, this) {
        s.push_str(" = ");
        s.push_str(&def);
    }
    s.push_str(" ]");
    Ok(PhpValue::from_string(s))
}

fn parameter_default_export(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<String> {
    let p = param_of(iso, this)?;
    let expr = p.default?;
    if let Some(name) = default_constant_name(&expr) {
        return Some(name);
    }
    let class = prop_str(iso, this, "class");
    let method = prop_str(iso, this, "method");
    let ctx = ctx_of_method(iso, &class, &method);
    match iso.eval_in_class_context(&expr, &class, &ctx) {
        Ok(v) => Some(php_debug_export(&v)),
        Err(_) => Some("<default>".into()),
    }
}

fn php_debug_export(v: &PhpValue) -> String {
    match v {
        PhpValue::Null => "NULL".into(),
        PhpValue::Bool(true) => "true".into(),
        PhpValue::Bool(false) => "false".into(),
        PhpValue::Int(i) => i.to_string(),
        PhpValue::Float(f) => {
            if f.fract() == 0.0 {
                format!("{f:.1}")
            } else {
                f.to_string()
            }
        }
        PhpValue::String(s) => {
            format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
        }
        PhpValue::Array(a) if a.is_empty() => "[]".into(),
        PhpValue::Array(_) => "Array".into(),
        _ => "<default>".into(),
    }
}

fn default_constant_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Constant(s)
            if !matches!(s.to_ascii_lowercase().as_str(), "null" | "true" | "false") =>
        {
            Some(s.clone())
        }
        Expr::ClassConstant { class, name } => {
            let owner = match class.as_ref() {
                Expr::Constant(s) => s.clone(),
                Expr::String(s) => s.to_string(),
                _ => return None,
            };
            Some(format!("{owner}::{name}"))
        }
        _ => None,
    }
}

fn function_or_method_params(
    iso: &RequestIsolate,
    this: Option<ObjectId>,
) -> Vec<phc_syntax::Param> {
    if let Some(params) = function_params_for_reflection(iso, this) {
        return (*params).clone();
    }
    let class = prop_str(iso, this, "class");
    if class.is_empty() {
        let name = prop_str(iso, this, "name").to_ascii_lowercase();
        iso.functions
            .get(&name)
            .map(|f| (*f.params).clone())
            .unwrap_or_default()
    } else {
        method_params(iso, this)
    }
}

fn function_or_method_return_type(
    iso: &RequestIsolate,
    this: Option<ObjectId>,
) -> (Option<String>, Arc<FileCtx>) {
    // Ordinary closures own their declaration context. First-class callable
    // wrappers reflect the target function/method instead of their wrapper body.
    if let Some(mut cid) = reflected_closure(iso, this) {
        for _ in 0..=8 {
            let Some(closure) = iso.closures.get(cid) else {
                break;
            };
            match &closure.target {
                None => return (closure.return_type.clone(), Arc::clone(&closure.ctx)),
                Some(PhpValue::Closure(inner)) => cid = *inner,
                Some(_) => break,
            }
        }
    }
    let name = prop_str(iso, this, "name");
    let class = prop_str(iso, this, "class");
    let class = if class.is_empty() {
        prop_str(iso, this, "\0called_class")
    } else {
        class
    };
    if class.is_empty() {
        if let Some(def) = iso
            .functions
            .get(&name.trim_start_matches('\\').to_ascii_lowercase())
        {
            return (def.return_type.clone(), Arc::clone(&def.ctx));
        }
    } else if let Some((crate::call::MethodRef::User(method), _)) =
        iso.find_method(&class.to_ascii_lowercase(), &name.to_ascii_lowercase())
    {
        return (method.decl.return_type.clone(), Arc::clone(&method.ctx));
    }
    (None, Arc::new(FileCtx::default()))
}

fn reflected_closure(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<ClosureId> {
    match this.map(|id| iso.get_prop(id, "\0closure"))? {
        PhpValue::Closure(cid) => Some(cid),
        _ => None,
    }
}

fn function_params_for_reflection(
    iso: &RequestIsolate,
    this: Option<ObjectId>,
) -> Option<Arc<Vec<phc_syntax::Param>>> {
    if let Some(cid) = reflected_closure(iso, this) {
        return iso.callable_parameters(&PhpValue::Closure(cid));
    }
    let name = prop_str(iso, this, "name");
    if name.contains("{closure") {
        return Some(Arc::new(Vec::new()));
    }
    iso.functions
        .get(&name.to_ascii_lowercase())
        .map(|f| Arc::clone(&f.params))
}

fn reflection_get_closure(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> R {
    match this.map(|id| iso.get_prop(id, "\0closure")) {
        Some(v @ PhpValue::Closure(_)) => Ok(v),
        _ => Ok(PhpValue::Null),
    }
}

fn reflection_closure_class(iso: &mut RequestIsolate, this: Option<ObjectId>, prop: &str) -> R {
    let name = prop_str(iso, this, prop);
    if name.is_empty() {
        Ok(PhpValue::Null)
    } else {
        make_class(iso, &name)
    }
}

fn closure_reflect(
    iso: &RequestIsolate,
    cid: ClosureId,
    depth: usize,
) -> (String, Option<PhpValue>, Option<String>, Option<String>) {
    if depth > 8 {
        return ("{closure}".into(), None, None, None);
    }
    let Some(c) = iso.closures.get(cid) else {
        return ("{closure}".into(), None, None, None);
    };
    if let Some(target) = &c.target {
        match target {
            PhpValue::String(s) => {
                if let Some((class, method)) = s.split_once("::") {
                    return (
                        method.to_string(),
                        None,
                        Some(class.to_string()),
                        Some(class.to_string()),
                    );
                }
                return (s.to_string(), None, None, None);
            }
            PhpValue::Array(a) => {
                let method = a
                    .get_int(1)
                    .map(PhpValue::to_php_string)
                    .unwrap_or_default();
                match a.get_int(0) {
                    Some(PhpValue::Object(oid)) => {
                        let class = iso.arena.get(*oid).map(|o| o.class_name.clone());
                        return (method, Some(PhpValue::Object(*oid)), class.clone(), class);
                    }
                    Some(PhpValue::String(cls)) => {
                        return (method, None, Some(cls.to_string()), Some(cls.to_string()));
                    }
                    _ => {}
                }
            }
            PhpValue::Closure(inner) => return closure_reflect(iso, *inner, depth + 1),
            PhpValue::Object(oid) => {
                let class = iso.arena.get(*oid).map(|o| o.class_name.clone());
                return (
                    "__invoke".into(),
                    Some(PhpValue::Object(*oid)),
                    class.clone(),
                    class,
                );
            }
            _ => {}
        }
    }
    let this_obj = c.bound_this.map(PhpValue::Object);
    let scope = c.bound_class.clone();
    let called = c.static_class.clone().or_else(|| c.bound_class.clone());
    ("{closure}".into(), this_obj, called, scope)
}

fn function_or_method_name(iso: &RequestIsolate, this: Option<ObjectId>) -> String {
    prop_str(iso, this, "name")
}

fn function_or_method_is_internal(iso: &RequestIsolate, this: Option<ObjectId>) -> bool {
    let class = prop_str(iso, this, "class");
    if class.is_empty() {
        let name = prop_str(iso, this, "name").to_ascii_lowercase();
        iso.extensions.functions.contains_key(&name) && !iso.functions.contains_key(&name)
    } else {
        iso.extensions
            .classes
            .contains_key(&class.to_ascii_lowercase())
    }
}

fn function_or_method_is_generator(iso: &RequestIsolate, this: Option<ObjectId>) -> bool {
    let class = prop_str(iso, this, "class");
    if class.is_empty() {
        let name = prop_str(iso, this, "name").to_ascii_lowercase();
        iso.functions.get(&name).is_some_and(|f| f.yields)
    } else {
        method_of(iso, this).is_some_and(|m| m.yields)
    }
}

fn property_contract_of(
    iso: &RequestIsolate,
    this: Option<ObjectId>,
) -> Option<(String, phc_syntax::PropertyDecl, Arc<FileCtx>)> {
    let class = prop_str(iso, this, "class").to_ascii_lowercase();
    let name = prop_str(iso, this, "name");
    iso.property_contract(&crate::eval::LBase::StaticProp(class, name))
}

fn property_type(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<String> {
    property_contract_of(iso, this)?.1.type_hint
}

fn reflection_class_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let arg = ctx.arg_or_null(0);
    let name = match arg {
        PhpValue::Object(oid) => iso
            .arena
            .get(oid)
            .map(|o| o.class_name.clone())
            .unwrap_or_default(),
        other => other.to_php_string(),
    };
    let Some(key) = iso.ensure_class(&name)? else {
        return Err(iso.throw_error(
            "ReflectionException",
            &format!("Class \"{name}\" does not exist"),
        ));
    };
    let display = iso
        .classes
        .get(&key)
        .map(|c| c.name.clone())
        .unwrap_or(name);
    iso.set_prop(id, "name", PhpValue::from_string(display));
    Ok(PhpValue::Null)
}

fn reflection_method_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let (class, method) = match ctx.arg_or_null(0) {
        PhpValue::Object(oid) => (
            iso.arena
                .get(oid)
                .map(|o| o.class_name.clone())
                .unwrap_or_default(),
            ctx.arg_or_null(1).to_php_string(),
        ),
        other => {
            let s = other.to_php_string();
            if let Some((c, m)) = s.split_once("::") {
                (c.to_string(), m.to_string())
            } else {
                (s, ctx.arg_or_null(1).to_php_string())
            }
        }
    };
    init_method(iso, id, &class, &method)?;
    Ok(PhpValue::Null)
}

fn reflection_property_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let class = match ctx.arg_or_null(0) {
        PhpValue::Object(oid) => iso
            .arena
            .get(oid)
            .map(|o| o.class_name.clone())
            .unwrap_or_default(),
        other => other.to_php_string(),
    };
    iso.set_prop(id, "class", PhpValue::from_string(class));
    iso.set_prop(id, "name", ctx.arg_or_null(1));
    Ok(PhpValue::Null)
}

fn reflection_function_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    match ctx.arg_or_null(0) {
        PhpValue::Closure(cid) => {
            let (name, bound_this, called, scope) = closure_reflect(iso, cid, 0);
            iso.set_prop(id, "name", PhpValue::from_string(name));
            iso.set_prop(id, "\0closure", PhpValue::Closure(cid));
            iso.set_prop(id, "\0is_closure", PhpValue::Bool(true));
            if let Some(bound) = bound_this {
                iso.set_prop(id, "\0closure_this", bound);
            }
            if let Some(class) = called {
                iso.set_prop(id, "\0called_class", PhpValue::from_string(class));
            }
            if let Some(class) = scope {
                iso.set_prop(id, "\0scope_class", PhpValue::from_string(class));
            }
        }
        other => {
            iso.set_prop(id, "name", PhpValue::from_string(other.to_php_string()));
            iso.set_prop(id, "\0is_closure", PhpValue::Bool(false));
        }
    }
    Ok(PhpValue::Null)
}

fn reflection_get_parent(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> R {
    let parent = class_of(iso, this).and_then(|c| c.parent.clone());
    match parent {
        Some(p) => make_class(iso, &p),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn reflection_get_method(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let name = ctx.arg_or_null(0).to_php_string();
    make_method(iso, this, &name)
}

fn reflection_get_methods(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let class = prop_str(iso, this, "name").to_ascii_lowercase();
    let mut method_names: Vec<String> = Vec::new();
    let mut cur = Some(class);
    let mut seen = std::collections::HashSet::new();
    while let Some(c) = cur {
        if !seen.insert(c.clone()) {
            break;
        }
        if let Some(def) = iso.classes.get(&c) {
            for (k, m) in &def.methods {
                if !method_names
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(k))
                {
                    method_names.push(m.decl.name.clone());
                }
            }
            cur = def.parent.as_ref().map(|p| p.to_ascii_lowercase());
        } else {
            break;
        }
    }
    let mut out = PhpArray::new();
    for n in method_names {
        let method = make_method(iso, this, &n)?;
        let filter = ctx.arg(0).filter(|v| !v.is_null()).map(PhpValue::to_int);
        let PhpValue::Object(id) = method else {
            unreachable!()
        };
        if filter.is_none_or(|f| method_modifiers(iso, Some(id)) & f != 0) {
            out.push(method);
        }
    }
    Ok(PhpValue::from_array(out))
}

fn reflection_get_property(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> R {
    let class = prop_str(iso, this, "name");
    let name = ctx.arg_or_null(0).to_php_string();
    make_property(iso, &class, &name)
}

fn reflection_get_properties(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> R {
    let class = prop_str(iso, this, "name");
    let names: Vec<String> = class_of(iso, this)
        .map(|c| c.properties.keys().cloned().collect())
        .unwrap_or_default();
    let mut out = PhpArray::new();
    for n in names {
        out.push(make_property(iso, &class, &n)?);
    }
    Ok(PhpValue::from_array(out))
}

fn reflection_method_parameters(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> R {
    let class = prop_str(iso, this, "class");
    let method = prop_str(iso, this, "name");
    let params = method_params(iso, this);
    make_parameters(iso, &class, &method, &params)
}

fn reflection_attr_new_instance(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> R {
    let name = prop_str(iso, this, "name");
    let args_v = this
        .map(|id| iso.get_prop(id, "arguments"))
        .unwrap_or_else(PhpValue::empty_array);
    let mut positional = Vec::new();
    let mut named = IndexMap::new();
    if let PhpValue::Array(a) = args_v {
        for (k, v) in a.iter() {
            match k {
                phc_value::ArrayKey::Int(_) => positional.push(v.clone()),
                phc_value::ArrayKey::Str(s) => {
                    named.insert(s.to_string(), v.clone());
                }
            }
        }
    }
    let Some(key) = iso.ensure_class(&name)? else {
        return Err(iso.throw_error("Error", &format!("Attribute class \"{name}\" not found")));
    };
    iso.instantiate(&key, positional, named)
        .map(PhpValue::Object)
}

fn make_class(iso: &mut RequestIsolate, name: &str) -> R {
    let id = iso.instantiate(
        "reflectionclass",
        vec![PhpValue::from_string(name)],
        IndexMap::new(),
    )?;
    Ok(PhpValue::Object(id))
}

fn make_method(iso: &mut RequestIsolate, class_obj: Option<ObjectId>, method: &str) -> R {
    let class = prop_str(iso, class_obj, "name");
    let id = iso.create_object("reflectionmethod")?;
    init_method(iso, id, &class, method)?;
    Ok(PhpValue::Object(id))
}

fn init_method(
    iso: &mut RequestIsolate,
    id: ObjectId,
    class: &str,
    method: &str,
) -> Result<(), VmSignal> {
    let Some(key) = iso.ensure_class(class)? else {
        return Err(iso.throw_error("ReflectionException", "Class does not exist"));
    };
    let Some((definition, owner)) = iso.find_method(&key, &method.to_ascii_lowercase()) else {
        return Err(iso.throw_error("ReflectionException", "Method does not exist"));
    };
    let name = match definition {
        crate::call::MethodRef::User(m) => m.decl.name.clone(),
        _ => method.to_string(),
    };
    let owner = iso.class_display_name(&owner);
    iso.set_prop(id, "class", PhpValue::from_string(owner));
    iso.set_prop(id, "name", PhpValue::from_string(name));
    iso.set_prop(id, "\0called_class", PhpValue::from_string(class));
    Ok(())
}

fn method_invocation_class(iso: &RequestIsolate, this: Option<ObjectId>) -> String {
    let called = prop_str(iso, this, "\0called_class");
    if called.is_empty() {
        prop_str(iso, this, "class")
    } else {
        called
    }
}

fn make_property(iso: &mut RequestIsolate, class: &str, name: &str) -> R {
    let id = iso.create_object("reflectionproperty")?;
    iso.set_prop(id, "class", PhpValue::from_string(class));
    iso.set_prop(id, "name", PhpValue::from_string(name));
    Ok(PhpValue::Object(id))
}

fn ctx_of_class(iso: &RequestIsolate, class: &str) -> Arc<FileCtx> {
    iso.classes
        .get(&class.to_ascii_lowercase())
        .map(|c| Arc::clone(&c.ctx))
        .unwrap_or_else(|| Arc::new(FileCtx::default()))
}

fn is_builtin_type_name(name: &str) -> bool {
    matches!(
        name.trim_start_matches('\\').to_ascii_lowercase().as_str(),
        "int"
            | "float"
            | "string"
            | "bool"
            | "array"
            | "object"
            | "mixed"
            | "void"
            | "never"
            | "null"
            | "false"
            | "true"
            | "callable"
            | "iterable"
            | "self"
            | "static"
            | "parent"
    )
}

fn resolve_named_type(ctx: &FileCtx, name: &str) -> String {
    let trimmed = name.trim();
    if is_builtin_type_name(trimmed) {
        return trimmed.trim_start_matches('\\').to_string();
    }
    ctx.resolve_class(trimmed)
}

fn make_type(iso: &mut RequestIsolate, hint: Option<String>, ctx: &FileCtx) -> R {
    let Some(raw) = hint.filter(|h| !h.is_empty()) else {
        return Ok(PhpValue::Null);
    };
    make_type_from_str(iso, &raw, ctx)
}

fn unwrap_outer_parens(raw: &str) -> &str {
    let t = raw.trim();
    if t.starts_with('(') && t.ends_with(')') {
        let inner = &t[1..t.len() - 1];
        if parens_balanced(inner) {
            return unwrap_outer_parens(inner);
        }
    }
    t
}

fn parens_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn split_type_hint(raw: &str, sep: char) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in raw.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if c == sep && depth == 0 => {
                parts.push(raw[start..i].trim().to_string());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(raw[start..].trim().to_string());
    Some(parts)
}

fn make_type_from_str(iso: &mut RequestIsolate, raw: &str, ctx: &FileCtx) -> R {
    let raw = unwrap_outer_parens(raw);
    if let Some(parts) = split_type_hint(raw, '|') {
        return make_composite_type(iso, "reflectionuniontype", "|", parts, ctx);
    }
    if let Some(parts) = split_type_hint(raw, '&') {
        return make_composite_type(iso, "reflectionintersectiontype", "&", parts, ctx);
    }
    let nullable = raw.starts_with('?');
    let name = resolve_named_type(ctx, raw.trim_start_matches('?'));
    let id = iso.create_object("reflectionnamedtype")?;
    iso.set_prop(id, "name", PhpValue::from_string(name));
    iso.set_prop(id, "nullable", PhpValue::Bool(nullable));
    Ok(PhpValue::Object(id))
}

fn make_composite_type(
    iso: &mut RequestIsolate,
    class: &str,
    sep: &str,
    parts: Vec<String>,
    ctx: &FileCtx,
) -> R {
    let mut types = PhpArray::new();
    let mut names = Vec::new();
    let mut nullable = false;
    for part in parts {
        if part.eq_ignore_ascii_case("null") || part.eq_ignore_ascii_case("?null") {
            nullable = true;
        }
        if part.starts_with('?') {
            nullable = true;
        }
        let t = make_type_from_str(iso, &part, ctx)?;
        if let PhpValue::Object(id) = &t {
            names.push(iso.get_prop(*id, "name").to_php_string());
        }
        types.push(t);
    }
    let id = iso.create_object(class)?;
    iso.set_prop(id, "types", PhpValue::from_array(types));
    iso.set_prop(id, "nullable", PhpValue::Bool(nullable));
    iso.set_prop(id, "string", PhpValue::from_string(names.join(sep)));
    Ok(PhpValue::Object(id))
}

fn reflection_composite_get_types(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> R {
    Ok(this
        .map(|id| iso.get_prop(id, "types"))
        .unwrap_or_else(PhpValue::empty_array))
}

fn make_parameters(
    iso: &mut RequestIsolate,
    class: &str,
    method: &str,
    params: &[phc_syntax::Param],
) -> R {
    let mut out = PhpArray::new();
    for (i, p) in params.iter().enumerate() {
        let id = iso.create_object("reflectionparameter")?;
        iso.set_prop(id, "name", PhpValue::from_string(&p.name));
        iso.set_prop(id, "position", PhpValue::Int(i as i64));
        iso.set_prop(
            id,
            "optional",
            PhpValue::Bool(p.default.is_some() || p.variadic),
        );
        iso.set_prop(id, "variadic", PhpValue::Bool(p.variadic));
        iso.set_prop(id, "byRef", PhpValue::Bool(p.by_ref));
        iso.set_prop(
            id,
            "type",
            PhpValue::from_string(p.type_hint.clone().unwrap_or_default()),
        );
        iso.set_prop(id, "class", PhpValue::from_string(class));
        iso.set_prop(id, "method", PhpValue::from_string(method));
        out.push(PhpValue::Object(id));
    }
    Ok(PhpValue::from_array(out))
}

fn filter_attributes(
    iso: &mut RequestIsolate,
    attrs: Vec<Attribute>,
    ctx: &CallContext,
    declaration_ctx: &Arc<FileCtx>,
    owner: &str,
) -> R {
    let filter = ctx
        .arg(0)
        .map(PhpValue::to_php_string)
        .filter(|s| !s.is_empty());
    let flags = ctx.arg(1).map(PhpValue::to_int).unwrap_or(0);
    let mut out = PhpArray::new();
    for a in attrs {
        let have = declaration_ctx.resolve_class(&a.name);
        if let Some(f) = &filter {
            let want = f.trim_start_matches('\\');
            let match_name = have.eq_ignore_ascii_case(want);
            if flags & IS_INSTANCEOF != 0 {
                iso.ensure_class(&have)?;
            }
            let match_isa = flags & IS_INSTANCEOF != 0
                && iso.instance_of(&have.to_ascii_lowercase(), &want.to_ascii_lowercase());
            if !match_name && !match_isa {
                continue;
            }
        }
        let id = iso.create_object("reflectionattribute")?;
        iso.set_prop(id, "name", PhpValue::from_string(&have));
        let mut args = PhpArray::new();
        for (i, arg) in a.args.iter().enumerate() {
            let v = iso.eval_in_class_context(&arg.value, owner, declaration_ctx)?;
            if let Some(n) = &arg.name {
                args.insert(n.clone(), v);
            } else {
                args.insert(i as i64, v);
            }
        }
        iso.set_prop(id, "arguments", PhpValue::from_array(args));
        out.push(PhpValue::Object(id));
    }
    Ok(PhpValue::from_array(out))
}
