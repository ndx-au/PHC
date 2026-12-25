//! DOM and SimpleXML as a real XML tree (quick-xml), not empty class stubs.
//! Drupal config, services YAML-adjacent XML, and Symfony serializers all load documents.

use crate::{NativeResult, arg_str, arr_val};
use indexmap::IndexMap;
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::any::Any;
use xee_xpath::{Atomic, Documents, Item, Queries, Query, context::StaticContextBuilder};
use xot::Xot;

#[derive(Clone, Default)]
struct XmlNode {
    name: String,
    attributes: IndexMap<String, String>,
    children: Vec<XmlNode>,
    text: String,
}

impl PhpResource for XmlNode {
    fn estimated_bytes(&self) -> usize {
        self.name.len()
            + self.text.len()
            + self
                .attributes
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
            + self
                .children
                .iter()
                .map(|c| c.estimated_bytes())
                .sum::<usize>()
    }
    fn resource_type(&self) -> &'static str {
        "xml-node"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::new("LibXMLError"));
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("simplexml_load_string", simplexml_load_string),
        ("simplexml_load_file", simplexml_load_file),
        ("simplexml_import_dom", simplexml_import_dom),
        ("libxml_use_internal_errors", libxml_use_internal_errors),
        ("libxml_clear_errors", libxml_clear_errors),
        ("libxml_get_errors", libxml_get_errors),
        ("libxml_get_last_error", libxml_get_last_error),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }

    let mut doc = ClassDef::new("DOMDocument").with_parent("DOMNode");
    doc.add_native_method("__construct", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.set_prop(id, "version", ctx.arg_or_null(0).and_nonempty("1.0"));
        iso.set_prop(id, "encoding", ctx.arg_or_null(1).and_nonempty("UTF-8"));
        attach_node(
            iso,
            id,
            XmlNode {
                name: "#document".into(),
                ..Default::default()
            },
        );
        apply_dom_view(iso, id)?;
        Ok(PhpValue::Null)
    });
    doc.add_native_method("loadXML", load_xml);
    doc.add_native_method("loadHTML", load_html);
    doc.add_native_method("load", load_xml_file);
    doc.add_native_method("saveXML", save_xml);
    doc.add_native_method("saveHTML", save_html);
    doc.add_native_method("createElement", create_element);
    doc.add_native_method("createElementNS", create_element_ns);
    doc.add_native_method("createTextNode", create_text_node);
    doc.add_native_method("createComment", create_comment);
    doc.add_native_method("createCDATASection", create_cdata_section);
    doc.add_native_method("createDocumentFragment", |iso, this, _| {
        wrap_for_doc(
            iso,
            "domdocumentfragment",
            XmlNode {
                name: "#document-fragment".into(),
                ..Default::default()
            },
            this,
        )
    });
    doc.add_native_method("createProcessingInstruction", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0).unwrap_or_else(|_| "xml".into());
        let text = arg_str(iso, ctx, 1).unwrap_or_default();
        wrap_for_doc(
            iso,
            "domprocessinginstruction",
            XmlNode {
                name,
                text,
                ..Default::default()
            },
            this,
        )
    });
    doc.add_native_method("appendChild", append_child);
    doc.add_native_method("importNode", import_node);
    doc.add_native_method("getElementsByTagName", get_elements);
    doc.add_native_method("getElementsByTagNameNS", get_elements_ns);
    doc.add_native_method("getElementById", |iso, this, ctx| {
        let target = arg_str(iso, ctx, 0)?;
        let mut nodes = PhpArray::new();
        collect_php_tag(iso, this, "*", &mut nodes, true)?;
        for value in nodes.values() {
            if let PhpValue::Object(id) = value
                && let Some(resource) = resource_mut(iso, *id)
                && resource
                    .id_attributes
                    .iter()
                    .any(|key| resource.node.attributes.get(key) == Some(&target))
            {
                return Ok(value.clone());
            }
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(doc);

    let mut node = ClassDef::new("DOMNode");
    node.add_native_method("__get", dom_property);
    node.add_native_method("__isset", |iso, this, ctx| {
        Ok(PhpValue::Bool(!dom_property(iso, this, ctx)?.is_null()))
    });
    node.add_native_method("appendChild", append_child);
    node.add_native_method("removeChild", remove_child);
    node.add_native_method("hasChildNodes", |iso, this, _| {
        Ok(PhpValue::Bool(match this {
            Some(id) => match iso.get_prop(id, "childNodes") {
                PhpValue::Object(lid) => match iso.get_prop(lid, "length") {
                    PhpValue::Int(n) => n > 0,
                    _ => false,
                },
                _ => node_of(iso, this).is_some_and(|n| !n.children.is_empty()),
            },
            None => false,
        }))
    });
    node.add_native_method("hasAttributes", |iso, this, _| {
        Ok(PhpValue::Bool(
            node_of(iso, this).is_some_and(|n| !n.attributes.is_empty()),
        ))
    });
    node.add_native_method("cloneNode", |iso, this, ctx| {
        let deep = ctx.arg_or_null(0).is_truthy();
        let class = this
            .and_then(|id| iso.arena.get(id).map(|o| o.class_name.clone()))
            .unwrap_or_else(|| "domnode".into());
        let Some(mut cloned) = node_of(iso, this).cloned() else {
            return Ok(PhpValue::Null);
        };
        if !deep {
            cloned.children.clear();
        }
        wrap(iso, &class, cloned)
    });
    node.add_native_method("C14N", node_c14n);
    reg.register_class(node);

    let mut el = ClassDef::new("DOMElement").with_parent("DOMNode");
    el.add_native_method("setAttribute", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0)?;
        let value = arg_str(iso, ctx, 1)?;
        if let Some(id) = this {
            publish_ancestors(iso, id)?;
        }
        if let Some(n) = node_of_mut(iso, this) {
            n.attributes.insert(name, value);
        }
        if let Some(id) = this {
            refresh_attributes(iso, id)?;
        }
        Ok(PhpValue::Bool(true))
    });
    el.add_native_method("setAttributeNS", |iso, this, ctx| {
        ctx.args.remove(0);
        let name = arg_str(iso, ctx, 0)?;
        let value = arg_str(iso, ctx, 1)?;
        if let Some(id) = this {
            publish_ancestors(iso, id)?;
        }
        if let Some(n) = node_of_mut(iso, this) {
            n.attributes.insert(name, value);
        }
        if let Some(id) = this {
            refresh_attributes(iso, id)?;
        }
        Ok(PhpValue::Null)
    });
    el.add_native_method("getAttribute", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0)?;
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .and_then(|n| n.attributes.get(&name).cloned())
                .unwrap_or_default(),
        ))
    });
    el.add_native_method("hasAttribute", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0)?;
        Ok(PhpValue::Bool(
            node_of(iso, this).is_some_and(|n| n.attributes.contains_key(&name)),
        ))
    });
    el.add_native_method("setIdAttribute", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0)?;
        let enable = crate::arg_bool(ctx, 1, false);
        let Some(resource) = this.and_then(|id| resource_mut(iso, id)) else {
            return Err(iso.throw_error("Error", "Invalid DOM element"));
        };
        if !resource.node.attributes.contains_key(&name) {
            return Err(iso.throw_error("Error", "Attribute does not exist"));
        }
        if enable {
            resource.id_attributes.insert(name);
        } else {
            resource.id_attributes.remove(&name);
        }
        Ok(PhpValue::Null)
    });
    el.add_native_method("getElementsByTagName", get_descendant_elements);
    el.add_native_method("getElementsByTagNameNS", get_descendant_elements_ns);
    el.add_native_method("textContent", |iso, this, _| {
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .map(|n| n.text.clone())
                .unwrap_or_default(),
        ))
    });
    reg.register_class(el);
    for (name, parent) in [
        ("DOMCharacterData", "DOMNode"),
        ("DOMText", "DOMCharacterData"),
        ("DOMComment", "DOMCharacterData"),
        ("DOMCdataSection", "DOMCharacterData"),
        ("DOMAttr", "DOMNode"),
        ("DOMDocumentType", "DOMNode"),
        ("DOMProcessingInstruction", "DOMNode"),
    ] {
        reg.register_class(ClassDef::new(name).with_parent(parent));
    }
    let mut frag = ClassDef::new("DOMDocumentFragment").with_parent("DOMNode");
    frag.add_native_method("appendXML", append_xml);
    reg.register_class(frag);

    let mut list = ClassDef::new("DOMNodeList")
        .with_interface("Iterator")
        .with_interface("Countable");
    list.add_native_method("item", |iso, this, ctx| {
        Ok(list_item(iso, this, ctx.arg_or_null(0).to_int()))
    });
    list.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(list_len(iso, this)))
    });
    list.add_native_method("rewind", |iso, this, _| {
        if let Some(id) = this {
            iso.set_prop(id, "pos", PhpValue::Int(0));
        }
        Ok(PhpValue::Null)
    });
    list.add_native_method("valid", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let pos = iso.get_prop(id, "pos").to_int();
        Ok(PhpValue::Bool(pos >= 0 && pos < list_len(iso, this)))
    });
    list.add_native_method("current", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        Ok(list_item(iso, this, iso.get_prop(id, "pos").to_int()))
    });
    list.add_native_method("key", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Int(0));
        };
        Ok(iso.get_prop(id, "pos"))
    });
    list.add_native_method("next", |iso, this, _| {
        if let Some(id) = this {
            let pos = iso.get_prop(id, "pos").to_int();
            iso.set_prop(id, "pos", PhpValue::Int(pos.saturating_add(1)));
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(list);

    // Iterator so `foreach ($node->attributes as $name => $attr)` matches PHP
    // (FilterHtml / CKEditor5 HTMLRestrictions). Without it, foreach walks the
    // object's `nodes`/`length` properties and corrupts allowed-attribute maps.
    let mut attrs = ClassDef::new("DOMNamedNodeMap")
        .with_interface("Iterator")
        .with_interface("Countable");
    attrs.add_native_method("item", |iso, this, ctx| {
        Ok(list_item(iso, this, ctx.arg_or_null(0).to_int()))
    });
    attrs.add_native_method("getNamedItem", |iso, this, ctx| {
        let want = arg_str(iso, ctx, 0).unwrap_or_default();
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        Ok(match iso.get_prop(id, "nodes") {
            PhpValue::Array(a) => a
                .iter()
                .map(|(_, v)| v.clone())
                .find(|v| match v {
                    PhpValue::Object(aid) => iso.get_prop(*aid, "name").to_php_string() == want,
                    _ => false,
                })
                .unwrap_or(PhpValue::Null),
            _ => PhpValue::Null,
        })
    });
    attrs.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(list_len(iso, this)))
    });
    attrs.add_native_method("rewind", |iso, this, _| {
        if let Some(id) = this {
            iso.set_prop(id, "pos", PhpValue::Int(0));
        }
        Ok(PhpValue::Null)
    });
    attrs.add_native_method("valid", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let pos = iso.get_prop(id, "pos").to_int();
        Ok(PhpValue::Bool(pos >= 0 && pos < list_len(iso, this)))
    });
    attrs.add_native_method("current", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        Ok(list_item(iso, this, iso.get_prop(id, "pos").to_int()))
    });
    attrs.add_native_method("key", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        let pos = iso.get_prop(id, "pos").to_int();
        Ok(match list_item(iso, this, pos) {
            PhpValue::Object(aid) => iso.get_prop(aid, "name"),
            _ => PhpValue::Int(pos),
        })
    });
    attrs.add_native_method("next", |iso, this, _| {
        if let Some(id) = this {
            let pos = iso.get_prop(id, "pos").to_int();
            iso.set_prop(id, "pos", PhpValue::Int(pos.saturating_add(1)));
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(attrs);

    let mut xpath = ClassDef::new("DOMXPath");
    xpath.add_native_method("__construct", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        iso.set_prop(id, "document", ctx.arg_or_null(0));
        iso.set_prop(id, "__namespaces", PhpValue::from_array(PhpArray::new()));
        Ok(PhpValue::Null)
    });
    xpath.add_native_method("registerNamespace", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let prefix = arg_str(iso, ctx, 0)?;
        let uri = arg_str(iso, ctx, 1)?;
        if prefix.is_empty() {
            return Ok(PhpValue::Bool(false));
        }
        let mut map = match iso.get_prop(id, "__namespaces") {
            PhpValue::Array(a) => (*a).clone(),
            _ => PhpArray::new(),
        };
        map.insert(prefix, PhpValue::from_string(uri));
        iso.set_prop(id, "__namespaces", PhpValue::from_array(map));
        Ok(PhpValue::Bool(true))
    });
    xpath.add_native_method("query", xpath_query);
    xpath.add_native_method("evaluate", xpath_evaluate);
    reg.register_class(xpath);

    let mut implementation = ClassDef::new("DOMImplementation");
    implementation.add_native_method("createDocumentType", |iso, _, ctx| {
        let name = arg_str(iso, ctx, 0).unwrap_or_else(|_| "html".into());
        wrap(
            iso,
            "domdocumenttype",
            XmlNode {
                name,
                ..Default::default()
            },
        )
    });
    implementation.add_native_method("createDocument", |iso, _, ctx| {
        let qualified = arg_str(iso, ctx, 1).unwrap_or_default();
        let mut doc = XmlNode {
            name: "#document".into(),
            ..Default::default()
        };
        if !qualified.is_empty() {
            doc.children.push(XmlNode {
                name: qualified,
                ..Default::default()
            });
        }
        let wrapped = wrap(iso, "domdocument", doc)?;
        if let PhpValue::Object(id) = &wrapped {
            iso.set_prop(*id, "encoding", PhpValue::from_string("UTF-8"));
            iso.set_prop(*id, "version", PhpValue::from_string("1.0"));
        }
        Ok(wrapped)
    });
    reg.register_class(implementation);

    let mut sxe = ClassDef::new("SimpleXMLElement")
        .with_interface("ArrayAccess")
        .with_interface("Iterator");
    sxe.add_native_method("__construct", |iso, this, ctx| {
        let xml = arg_str(iso, ctx, 0)?;
        let node = parse_xml(&xml).unwrap_or_default();
        let name = node.name.clone();
        if let Some(id) = this {
            attach_node(iso, id, node);
            iso.set_prop(id, "name", PhpValue::from_string(name));
        }
        Ok(PhpValue::Null)
    });
    sxe.add_native_method("asXML", |iso, this, _| {
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .map(|node| node_to_xml(node, false))
                .unwrap_or_default(),
        ))
    });
    sxe.add_native_method("getName", |iso, this, _| {
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .map(|n| n.name.clone())
                .unwrap_or_default(),
        ))
    });
    sxe.add_native_method("children", simplexml_children);
    sxe.add_native_method("attributes", simplexml_attributes);
    sxe.add_native_method("xpath", simplexml_xpath);
    sxe.add_native_method("registerXPathNamespace", |iso, this, ctx| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let prefix = arg_str(iso, ctx, 0)?;
        let uri = arg_str(iso, ctx, 1)?;
        if prefix.is_empty() {
            return Ok(PhpValue::Bool(false));
        }
        let mut map = match iso.get_prop(id, "__xpath_namespaces") {
            PhpValue::Array(a) => (*a).clone(),
            _ => PhpArray::new(),
        };
        map.insert(prefix, PhpValue::from_string(uri));
        iso.set_prop(id, "__xpath_namespaces", PhpValue::from_array(map));
        Ok(PhpValue::Bool(true))
    });
    sxe.add_native_method("addChild", simplexml_add_child);
    sxe.add_native_method("addAttribute", |iso, this, ctx| {
        let name = arg_str(iso, ctx, 0)?;
        let value = arg_str(iso, ctx, 1)?;
        if let Some(n) = node_of_mut(iso, this) {
            n.attributes.insert(name, value);
        }
        Ok(PhpValue::Null)
    });
    sxe.add_native_method("__toString", |iso, this, _| {
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .map(|n| n.text.clone())
                .unwrap_or_default(),
        ))
    });
    sxe.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(
            node_of(iso, this)
                .map(|n| n.children.len() as i64)
                .unwrap_or(0),
        ))
    });
    sxe.add_native_method("__get", simplexml_get);
    sxe.add_native_method("__isset", simplexml_isset);
    sxe.add_native_method("offsetGet", simplexml_offset_get);
    sxe.add_native_method("offsetExists", simplexml_offset_exists);
    sxe.add_native_method("offsetSet", |iso, this, ctx| {
        let name = ctx.arg_or_null(0).to_php_string();
        let value = ctx.arg_or_null(1).to_php_string();
        if let Some(n) = node_of_mut(iso, this) {
            n.attributes.insert(name, value);
        }
        Ok(PhpValue::Null)
    });
    sxe.add_native_method("offsetUnset", |iso, this, ctx| {
        let name = ctx.arg_or_null(0).to_php_string();
        if let Some(n) = node_of_mut(iso, this) {
            n.attributes.shift_remove(&name);
        }
        Ok(PhpValue::Null)
    });
    sxe.add_native_method("rewind", |iso, this, _| {
        if let Some(id) = this {
            iso.set_prop(id, "pos", PhpValue::Int(0));
        }
        Ok(PhpValue::Null)
    });
    sxe.add_native_method("valid", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Bool(false));
        };
        let pos = iso.get_prop(id, "pos").to_int();
        let n = node_of(iso, this)
            .map(|n| n.children.len() as i64)
            .unwrap_or(0);
        Ok(PhpValue::Bool(pos >= 0 && pos < n))
    });
    sxe.add_native_method("current", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::Null);
        };
        sxe_child_at(iso, this, iso.get_prop(id, "pos").to_int())
    });
    sxe.add_native_method("key", |iso, this, _| {
        let Some(id) = this else {
            return Ok(PhpValue::from_string(""));
        };
        let pos = iso.get_prop(id, "pos").to_int();
        Ok(PhpValue::from_string(
            node_of(iso, this)
                .and_then(|n| n.children.get(pos.max(0) as usize).map(|c| c.name.clone()))
                .unwrap_or_default(),
        ))
    });
    sxe.add_native_method("next", |iso, this, _| {
        if let Some(id) = this {
            let pos = iso.get_prop(id, "pos").to_int();
            iso.set_prop(id, "pos", PhpValue::Int(pos.saturating_add(1)));
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(sxe);

    reg.register_class(ClassDef::new("DOMException").with_parent("Exception"));
    reg.register_class(ClassDef::new("LibXMLError"));
}

trait ArgExt {
    fn and_nonempty(self, fallback: &str) -> PhpValue;
}
impl ArgExt for PhpValue {
    fn and_nonempty(self, fallback: &str) -> PhpValue {
        if self.is_null() || self.to_php_string().is_empty() {
            PhpValue::from_string(fallback)
        } else {
            self
        }
    }
}

// Documents contains thread-local state. Retain only its movable Xot arena
// and root handle between calls, scoped to the owning PHP resource.
struct XPathTree {
    xot: Xot,
    root: xot::Node,
    bytes: usize,
}

struct XmlResource {
    node: XmlNode,
    id_attributes: std::collections::HashSet<String>,
    size: std::cell::OnceCell<usize>,
    xpath: Option<XPathTree>,
    // Weak handles for XPath hits before a full child list is requested.
    hits: IndexMap<usize, ObjectId>,
}

impl PhpResource for XmlResource {
    fn estimated_bytes(&self) -> usize {
        *self.size.get_or_init(|| self.node.estimated_bytes())
            + self
                .id_attributes
                .iter()
                .map(String::capacity)
                .sum::<usize>()
            + self.xpath.as_ref().map_or(0, |tree| tree.bytes)
    }
    fn resource_type(&self) -> &'static str {
        "xml-node"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn attach_node(iso: &mut RequestIsolate, id: ObjectId, node: XmlNode) {
    let rid = iso.resources.insert(XmlResource {
        node,
        id_attributes: Default::default(),
        size: Default::default(),
        xpath: None,
        hits: IndexMap::new(),
    });
    if let Some(o) = iso.arena.get_mut(id)
        && let Some(old) = o.set_native_resource(Some(rid))
    {
        iso.resources.remove(old);
    }
}

fn node_of(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<&XmlNode> {
    let rid = iso.arena.get(this?)?.native_resource()?;
    Some(&iso.resources.get_downcast::<XmlResource>(rid)?.node)
}

fn resource_mut(iso: &mut RequestIsolate, id: ObjectId) -> Option<&mut XmlResource> {
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<XmlResource>(rid)
}

fn invalidate_xpath(iso: &mut RequestIsolate, mut id: ObjectId) {
    for _ in 0..=128 {
        if let Some(resource) = resource_mut(iso, id) {
            resource.xpath = None;
        }
        let PhpValue::Object(parent) = iso.get_prop(id, "parentNode") else {
            break;
        };
        id = parent;
    }
}

fn node_of_mut(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<&mut XmlNode> {
    let id = this?;
    invalidate_xpath(iso, id);
    let resource = resource_mut(iso, id)?;
    resource.size.take();
    Some(&mut resource.node)
}

fn node_type_of(name: &str) -> i64 {
    match name {
        "#text" => 3,
        "#cdata-section" => 4,
        "#comment" => 8,
        "#document" => 9,
        "#document-fragment" => 11,
        _ => 1,
    }
}

fn wrap(iso: &mut RequestIsolate, class: &str, node: XmlNode) -> NativeResult {
    let id = iso.create_object(class)?;
    attach_node(iso, id, node);
    apply_dom_view(iso, id)?;
    Ok(PhpValue::Object(id))
}

fn wrap_sxe(iso: &mut RequestIsolate, node: XmlNode) -> NativeResult {
    let name = node.name.clone();
    let id = iso.create_object("simplexmlelement")?;
    attach_node(iso, id, node);
    iso.set_prop(id, "name", PhpValue::from_string(name));
    Ok(PhpValue::Object(id))
}

fn wrap_for_doc(
    iso: &mut RequestIsolate,
    class: &str,
    node: XmlNode,
    owner: Option<ObjectId>,
) -> NativeResult {
    let wrapped = wrap(iso, class, node)?;
    if let (Some(doc), PhpValue::Object(id)) = (owner, &wrapped) {
        iso.set_prop(*id, "ownerDocument", PhpValue::Object(doc));
    }
    Ok(wrapped)
}

fn collect_node_text(node: &XmlNode) -> String {
    if node.children.is_empty() {
        return node.text.clone();
    }
    let mut out = node.text.clone();
    for child in &node.children {
        if child.name != "#comment" {
            out.push_str(&collect_node_text(child));
        }
    }
    out
}

fn apply_dom_view(iso: &mut RequestIsolate, id: ObjectId) -> Result<(), VmSignal> {
    let Some(node) = node_of(iso, Some(id)) else {
        return Ok(());
    };
    let name = node.name.clone();
    let text = node.text.clone();
    let node_type = node_type_of(&name);
    if let Some(obj) = iso.arena.get_mut(id) {
        for key in [
            "firstChild",
            "lastChild",
            "childNodes",
            "documentElement",
            "attributes",
            "textContent",
        ] {
            obj.remove_property(key);
        }
    }
    iso.set_prop(id, "nodeName", PhpValue::from_string(&name));
    iso.set_prop(id, "tagName", PhpValue::from_string(&name));
    iso.set_prop(id, "localName", PhpValue::from_string(&name));
    iso.set_prop(id, "nodeType", PhpValue::Int(node_type));
    iso.set_prop(id, "namespaceURI", PhpValue::Null);

    iso.set_prop(id, "parentNode", PhpValue::Null);
    iso.set_prop(id, "nextSibling", PhpValue::Null);
    iso.set_prop(id, "previousSibling", PhpValue::Null);
    if matches!(node_type, 3 | 4 | 8) {
        iso.set_prop(id, "data", PhpValue::from_string(&text));
        iso.set_prop(id, "nodeValue", PhpValue::from_string(&text));
    }
    Ok(())
}

fn dom_property(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let name = arg_str(iso, ctx, 0)?;
    match name.as_str() {
        "textContent" => {
            return Ok(materialize_live_xml_node(iso, id, 0)
                .map(|n| PhpValue::from_string(collect_node_text(&n)))
                .unwrap_or_default());
        }
        "attributes" => refresh_attributes(iso, id)?,
        "childNodes" | "firstChild" | "lastChild" | "documentElement" => ensure_children(iso, id)?,
        _ => return Ok(PhpValue::Null),
    }
    Ok(iso.get_prop(id, &name))
}

fn ensure_children(iso: &mut RequestIsolate, id: ObjectId) -> Result<(), VmSignal> {
    if !iso.get_prop(id, "childNodes").is_null() {
        return Ok(());
    }
    let Some(node) = node_of(iso, Some(id)) else {
        return Ok(());
    };
    let node_type = node_type_of(&node.name);
    let children = node.children.clone();
    let mut list = PhpArray::new();
    let mut first = PhpValue::Null;
    let mut last = PhpValue::Null;
    let mut document_element = PhpValue::Null;
    let mut prev: Option<ObjectId> = None;
    let hits = resource_mut(iso, id)
        .map(|r| std::mem::take(&mut r.hits))
        .unwrap_or_default();
    for (index, child) in children.into_iter().enumerate() {
        let is_el = node_type_of(&child.name) == 1;
        let wrapped = match hits.get(&index) {
            Some(cid) if iso.arena.contains_key(*cid) => PhpValue::Object(*cid),
            _ => wrap(iso, element_class(&child.name), child)?,
        };
        if let PhpValue::Object(cid) = &wrapped {
            iso.set_prop(*cid, "parentNode", PhpValue::Object(id));
            if let Some(pid) = prev {
                iso.set_prop(pid, "nextSibling", wrapped.clone());
                iso.set_prop(*cid, "previousSibling", PhpValue::Object(pid));
            }
            prev = Some(*cid);
        }
        if first.is_null() {
            first = wrapped.clone();
        }
        last = wrapped.clone();
        if document_element.is_null() && is_el && node_type == 9 {
            document_element = wrapped.clone();
        }
        list.push(wrapped);
    }
    iso.set_prop(id, "firstChild", first);
    iso.set_prop(id, "lastChild", last);
    if node_type == 9 {
        iso.set_prop(id, "documentElement", document_element);
    }
    let child_nodes = node_list(iso, list)?;
    iso.set_prop(id, "childNodes", child_nodes);
    Ok(())
}

fn node_list(iso: &mut RequestIsolate, nodes: PhpArray) -> NativeResult {
    let len = nodes.len() as i64;
    let id = iso.create_object("domnodelist")?;
    iso.set_prop(id, "nodes", PhpValue::from_array(nodes));
    iso.set_prop(id, "length", PhpValue::Int(len));
    iso.set_prop(id, "pos", PhpValue::Int(0));
    Ok(PhpValue::Object(id))
}

fn named_node_map(
    iso: &mut RequestIsolate,
    owner: ObjectId,
    attrs: &indexmap::IndexMap<String, String>,
) -> NativeResult {
    let mut nodes = PhpArray::new();
    for (name, value) in attrs {
        let id = iso.create_object("domattr")?;
        iso.set_prop(id, "name", PhpValue::from_string(name));
        iso.set_prop(id, "nodeName", PhpValue::from_string(name));
        iso.set_prop(id, "value", PhpValue::from_string(value));
        iso.set_prop(id, "nodeValue", PhpValue::from_string(value));
        iso.set_prop(id, "ownerElement", PhpValue::Object(owner));
        nodes.push(PhpValue::Object(id));
    }
    let len = nodes.len() as i64;
    let id = iso.create_object("domnamednodemap")?;
    iso.set_prop(id, "nodes", PhpValue::from_array(nodes));
    iso.set_prop(id, "length", PhpValue::Int(len));
    iso.set_prop(id, "pos", PhpValue::Int(0));
    Ok(PhpValue::Object(id))
}

fn refresh_attributes(iso: &mut RequestIsolate, id: ObjectId) -> Result<(), VmSignal> {
    let attrs = node_of(iso, Some(id))
        .map(|n| n.attributes.clone())
        .unwrap_or_default();
    let map = named_node_map(iso, id, &attrs)?;
    iso.set_prop(id, "attributes", map);
    Ok(())
}

fn list_len(iso: &RequestIsolate, this: Option<ObjectId>) -> i64 {
    let Some(id) = this else {
        return 0;
    };
    match iso.get_prop(id, "nodes") {
        PhpValue::Array(a) => a.len() as i64,
        _ => 0,
    }
}

fn list_item(iso: &RequestIsolate, this: Option<ObjectId>, i: i64) -> PhpValue {
    if i < 0 {
        return PhpValue::Null;
    }
    let Some(id) = this else {
        return PhpValue::Null;
    };
    match iso.get_prop(id, "nodes") {
        PhpValue::Array(a) => a
            .iter()
            .nth(i as usize)
            .map(|(_, v)| v.clone())
            .unwrap_or(PhpValue::Null),
        _ => PhpValue::Null,
    }
}

fn element_class(name: &str) -> &'static str {
    match name {
        "#text" => "domtext",
        "#cdata-section" => "domcdatasection",
        "#comment" => "domcomment",
        "#document-fragment" => "domdocumentfragment",
        "#document" => "domdocument",
        _ => "domelement",
    }
}

fn xml_name(e: &quick_xml::events::BytesStart<'_>) -> String {
    String::from_utf8_lossy(e.name().as_ref()).into_owned()
}

fn xml_attrs(e: &quick_xml::events::BytesStart<'_>) -> Option<IndexMap<String, String>> {
    let mut attributes = IndexMap::new();
    for a in e.attributes() {
        let a = a.ok()?;
        attributes.insert(
            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()?
                .into_owned(),
        );
    }
    Some(attributes)
}

fn flush_xml_text(parent: &mut XmlNode) {
    if !parent.text.is_empty() {
        let text = std::mem::take(&mut parent.text);
        parent.children.push(XmlNode {
            name: "#text".into(),
            text,
            ..Default::default()
        });
    }
}

fn push_xml_text(node: &mut XmlNode, segment: &str) {
    if segment.is_empty() {
        return;
    }
    if node.children.is_empty() {
        node.text.push_str(segment);
    } else if let Some(last) = node.children.last_mut()
        && last.name == "#text"
    {
        last.text.push_str(segment);
    } else {
        node.children.push(XmlNode {
            name: "#text".into(),
            text: segment.to_string(),
            ..Default::default()
        });
    }
}

fn preserves_xml_space(stack: &[XmlNode]) -> bool {
    for n in stack.iter().rev() {
        if let Some(val) = n.attributes.get("xml:space") {
            return val == "preserve";
        }
    }
    false
}

fn parse_xml(src: &str) -> Option<XmlNode> {
    // Bound tree recursion (clone/drop/render) as well as the input allocation.
    if src.len() > 16 * 1024 * 1024 {
        return None;
    }
    let mut reader = Reader::from_str(src);
    let mut stack: Vec<XmlNode> = vec![XmlNode {
        name: "#document".into(),
        ..Default::default()
    }];
    let mut buf = Vec::new();
    let mut nodes = 0usize;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                nodes += 1;
                if nodes > MAX_XML_NODES || stack.len() >= 128 {
                    return None;
                }
                stack.push(XmlNode {
                    name: xml_name(&e),
                    attributes: xml_attrs(&e)?,
                    ..Default::default()
                });
            }
            Ok(Event::Empty(e)) => {
                nodes += 1;
                if nodes > MAX_XML_NODES {
                    return None;
                }
                let node = XmlNode {
                    name: xml_name(&e),
                    attributes: xml_attrs(&e)?,
                    ..Default::default()
                };
                let is_doc = stack.len() <= 1;
                if let Some(parent) = stack.last_mut() {
                    if !is_doc {
                        flush_xml_text(parent);
                    }
                    parent.children.push(node);
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    let preserve_child = preserves_xml_space(&stack);
                    let mut child = stack.pop().unwrap();
                    if child.children.is_empty() && !preserve_child {
                        let trimmed = child.text.trim();
                        if trimmed.len() != child.text.len() {
                            child.text = trimmed.to_string();
                        }
                    }
                    let is_doc = stack.len() <= 1;
                    if let Some(parent) = stack.last_mut() {
                        if !is_doc {
                            flush_xml_text(parent);
                        }
                        parent.children.push(child);
                    }
                }
            }
            Ok(Event::Text(t)) => {
                let text = t.decode().ok()?;
                let is_doc = stack.len() <= 1;
                let preserve = preserves_xml_space(&stack);
                if let Some(n) = stack.last_mut() {
                    if is_doc {
                        n.text.push_str(&text);
                    } else if preserve
                        || !text.trim().is_empty()
                        || (!text.contains('\n') && !text.contains('\r'))
                    {
                        push_xml_text(n, &text);
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                let is_doc = stack.len() <= 1;
                let n = stack.last_mut()?;
                if let Some(c) = r.resolve_char_ref().ok()? {
                    let mut tmp = [0u8; 4];
                    let s = c.encode_utf8(&mut tmp);
                    if is_doc {
                        n.text.push_str(s);
                    } else {
                        push_xml_text(n, s);
                    }
                } else {
                    let name = r.decode().ok()?;
                    let resolved = quick_xml::escape::resolve_predefined_entity(&name)?;
                    if is_doc {
                        n.text.push_str(resolved);
                    } else {
                        push_xml_text(n, resolved);
                    }
                }
            }
            // No DTD/entity loader: never resolve external or custom entities.
            Ok(Event::DocType(_)) => return None,
            Ok(Event::CData(t)) => {
                let is_doc = stack.len() <= 1;
                if let Some(n) = stack.last_mut() {
                    let s = String::from_utf8_lossy(&t.into_inner()).into_owned();
                    if is_doc {
                        n.text.push_str(&s);
                    } else {
                        push_xml_text(n, &s);
                    }
                }
            }
            Ok(Event::Comment(c)) => {
                if stack.len() > 1
                    && let Some(n) = stack.last_mut()
                {
                    nodes += 1;
                    if nodes > MAX_XML_NODES {
                        return None;
                    }
                    flush_xml_text(n);
                    n.children.push(XmlNode {
                        name: "#comment".into(),
                        text: String::from_utf8_lossy(&c.into_inner()).into_owned(),
                        ..Default::default()
                    });
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
        buf.clear();
    }
    if stack.len() != 1 {
        return None;
    }
    let mut doc = stack.pop()?;
    if doc.children.len() != 1 || !doc.text.trim().is_empty() {
        return None;
    }
    Some(doc.children.remove(0))
}

fn node_to_xml(node: &XmlNode, expand_empty: bool) -> String {
    if node.name == "#comment" {
        return format!("<!--{}-->", node.text);
    }
    if node.name == "#text" {
        return xml_escape(&node.text);
    }
    let mut attrs = String::new();
    for (k, v) in &node.attributes {
        attrs.push_str(&format!(" {k}=\"{}\"", xml_escape(v)));
    }
    if !expand_empty && node.children.is_empty() && node.text.is_empty() {
        return format!("<{}{attrs}/>", node.name);
    }
    let mut inner = xml_escape(&node.text);
    for c in &node.children {
        inner.push_str(&node_to_xml(c, expand_empty));
    }
    format!("<{0}{attrs}>{inner}</{0}>", node.name)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn decode_html_entities(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find(';') {
            let name = &after[..end];
            let decoded = if let Some(digits) = name.strip_prefix('#') {
                let code = if let Some(hex) = digits
                    .strip_prefix('x')
                    .or_else(|| digits.strip_prefix('X'))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    digits.parse::<u32>().ok()
                };
                code.and_then(char::from_u32).map(|c| c.to_string())
            } else {
                match name {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" => Some("'".to_string()),
                    _ => None,
                }
            };
            if let Some(text) = decoded {
                out.push_str(&text);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[start + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_html(src: &str) -> Option<XmlNode> {
    if src.len() > 16 * 1024 * 1024 {
        return None;
    }
    let s = src.as_bytes();
    let mut i = 0;
    let mut stack = vec![XmlNode {
        name: "#document".into(),
        ..Default::default()
    }];
    let mut nodes = 0usize;
    while i < s.len() {
        if s[i] != b'<' {
            let start = i;
            while i < s.len() && s[i] != b'<' {
                i += 1;
            }
            let text = std::str::from_utf8(&s[start..i]).ok()?;
            if !text.is_empty() {
                stack.last_mut()?.text.push_str(text);
            }
            continue;
        }
        if s[i..].starts_with(b"<!--") {
            let rel = s[i + 4..].windows(3).position(|w| w == b"-->")?;
            i += 4 + rel + 3;
            continue;
        }
        if s[i..].starts_with(b"<!") || s[i..].starts_with(b"<?") {
            let rel = s[i..].iter().position(|c| *c == b'>')?;
            i += rel + 1;
            continue;
        }
        let closing = s.get(i + 1) == Some(&b'/');
        let name_at = if closing { i + 2 } else { i + 1 };
        if name_at >= s.len() {
            return None;
        }
        let name_len = s[name_at..]
            .iter()
            .position(|c| !c.is_ascii_alphanumeric() && *c != b':' && *c != b'-')
            .unwrap_or(s.len() - name_at);
        if name_len == 0 {
            return None;
        }
        let name = std::str::from_utf8(&s[name_at..name_at + name_len])
            .ok()?
            .to_ascii_lowercase();
        let mut j = name_at + name_len;
        if closing {
            let rel = s[j..].iter().position(|c| *c == b'>')?;
            i = j + rel + 1;
            while stack.len() > 1 {
                let top = stack.last()?.name.clone();
                let child = stack.pop()?;
                stack.last_mut()?.children.push(child);
                if top == name {
                    break;
                }
            }
            continue;
        }
        let mut attributes = IndexMap::new();
        let mut self_closing = false;
        while j < s.len() && s[j] != b'>' {
            while j < s.len() && s[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= s.len() || s[j] == b'>' {
                break;
            }
            if s[j] == b'/' {
                self_closing = true;
                j += 1;
                continue;
            }
            let attr_at = j;
            while j < s.len()
                && (s[j].is_ascii_alphanumeric() || matches!(s[j], b':' | b'-' | b'_'))
            {
                j += 1;
            }
            let attr = std::str::from_utf8(&s[attr_at..j])
                .ok()?
                .to_ascii_lowercase();
            if attr.is_empty() {
                j += 1;
                continue;
            }
            while j < s.len() && s[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value = String::new();
            if j < s.len() && s[j] == b'=' {
                j += 1;
                while j < s.len() && s[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < s.len() && matches!(s[j], b'"' | b'\'') {
                    let quote = s[j];
                    j += 1;
                    let value_at = j;
                    while j < s.len() && s[j] != quote {
                        j += 1;
                    }
                    value = decode_html_entities(std::str::from_utf8(&s[value_at..j]).ok()?);
                    if j < s.len() {
                        j += 1;
                    }
                } else {
                    let value_at = j;
                    while j < s.len() && !s[j].is_ascii_whitespace() && s[j] != b'>' {
                        j += 1;
                    }
                    value = decode_html_entities(std::str::from_utf8(&s[value_at..j]).ok()?);
                }
            }
            if !attr.is_empty() {
                attributes.insert(attr, value);
            }
        }
        if j >= s.len() || s[j] != b'>' {
            return None;
        }
        i = j + 1;
        nodes += 1;
        if nodes > MAX_XML_NODES || stack.len() >= 128 {
            return None;
        }
        let node = XmlNode {
            name: name.clone(),
            attributes,
            ..Default::default()
        };
        let void = matches!(
            name.as_str(),
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "param"
                | "source"
                | "track"
                | "wbr"
        );
        if self_closing || void {
            stack.last_mut()?.children.push(node);
        } else {
            stack.push(node);
        }
    }
    while stack.len() > 1 {
        let child = stack.pop()?;
        stack.last_mut()?.children.push(child);
    }
    stack.pop()
}

fn load_html(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let html = arg_str(iso, ctx, 0)?;
    match parse_html(&html) {
        Some(node) => {
            if let Some(id) = this {
                attach_node(iso, id, node);
                apply_dom_view(iso, id)?;
            }
            Ok(PhpValue::Bool(true))
        }
        None => Ok(PhpValue::Bool(false)),
    }
}

fn load_xml(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let bytes = crate::arg_bytes(iso, ctx, 0)?;
    let Ok(xml) = std::str::from_utf8(&bytes) else {
        push_libxml_error(iso, "Invalid XML encoding");
        return Ok(PhpValue::Bool(false));
    };
    if xml.len() > 16 * 1024 * 1024 {
        return Ok(PhpValue::Bool(false));
    }
    iso.reserve_native(xml.len().saturating_mul(4).max(256))?;
    match parse_xml(xml) {
        Some(node) => {
            if let Some(id) = this {
                attach_node(
                    iso,
                    id,
                    XmlNode {
                        name: "#document".into(),
                        children: vec![node],
                        ..Default::default()
                    },
                );
                apply_dom_view(iso, id)?;
            }
            Ok(PhpValue::Bool(true))
        }
        None => Ok(PhpValue::Bool(false)),
    }
}

fn load_xml_file(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let bytes = iso
        .sandbox
        .fs_read(std::path::Path::new(&path), 8 * 1024 * 1024)
        .unwrap_or_default();
    let xml = String::from_utf8_lossy(&bytes).into_owned();
    ctx.args.insert(0, PhpValue::from_string(xml));
    load_xml(iso, this, ctx)
}

fn save_xml(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let expand_empty = ctx.arg(1).is_some_and(|v| v.to_int() & 4 != 0);
    let node = match ctx.arg(0) {
        Some(PhpValue::Object(id)) => materialize_live_xml_node(iso, *id, 0),
        _ => this.and_then(|id| materialize_live_xml_node(iso, id, 0)),
    };
    let body = node
        .as_ref()
        .map(|n| {
            if n.name == "#document" {
                n.children
                    .iter()
                    .map(|child| node_to_xml(child, expand_empty))
                    .collect::<String>()
            } else {
                node_to_xml(n, expand_empty)
            }
        })
        .unwrap_or_default();
    let text = if matches!(ctx.arg(0), Some(PhpValue::Object(_))) {
        body
    } else {
        format!("<?xml version=\"1.0\"?>\n{body}")
    };
    Ok(PhpValue::from_string(text))
}

fn save_html(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    // Enough for Drupal/Masterminds diagnostics; FilterHtml uses XPath, not this.
    let node = match ctx.arg(0) {
        Some(PhpValue::Object(id)) => materialize_live_xml_node(iso, *id, 0),
        _ => this.and_then(|id| materialize_live_xml_node(iso, id, 0)),
    };
    let html = node
        .as_ref()
        .map(|n| {
            if n.name == "#document" {
                n.children
                    .iter()
                    .map(|child| node_to_xml(child, true))
                    .collect::<String>()
            } else {
                node_to_xml(n, true)
            }
        })
        .unwrap_or_default();
    Ok(PhpValue::from_string(html))
}

fn xot_name_qname(xot: &Xot, name: xot::NameId, scope_node: xot::Node) -> String {
    let local = xot.local_name_str(name);
    let ns = xot.namespace_for_name(name);
    if ns == xot.no_namespace() {
        return local.to_string();
    }
    if let Some(prefix) = xot.prefix_for_namespace(scope_node, ns) {
        let p = xot.prefix_str(prefix);
        if !p.is_empty() {
            return format!("{p}:{local}");
        }
    }
    local.to_string()
}

fn xot_node_to_xml_node(xot: &Xot, node: xot::Node) -> Option<(XmlNode, &'static str)> {
    match xot.value(node) {
        xot::Value::Document => {
            let mut children = Vec::new();
            for child in xot.children(node) {
                if let Some((c, _)) = xot_node_to_xml_node(xot, child) {
                    children.push(c);
                }
            }
            Some((
                XmlNode {
                    name: "#document".into(),
                    children,
                    ..Default::default()
                },
                "domdocument",
            ))
        }
        xot::Value::Element(el) => {
            let qname = xot_name_qname(xot, el.name(), node);
            let mut attributes = IndexMap::new();
            for (prefix_id, ns_id) in xot.namespaces(node).iter() {
                let p = xot.prefix_str(prefix_id);
                let uri = xot.namespace_str(*ns_id);
                if p.is_empty() {
                    attributes.insert("xmlns".to_string(), uri.to_string());
                } else {
                    attributes.insert(format!("xmlns:{p}"), uri.to_string());
                }
            }
            for (attr_name, attr_val) in xot.attributes(node).iter() {
                let aname = xot_name_qname(xot, attr_name, node);
                attributes.insert(aname, attr_val.to_string());
            }
            let mut children = Vec::new();
            let mut text = String::new();
            for child in xot.children(node) {
                match xot.value(child) {
                    xot::Value::Text(t) => {
                        text.push_str(t.get());
                    }
                    _ => {
                        if let Some((c, _)) = xot_node_to_xml_node(xot, child) {
                            children.push(c);
                        }
                    }
                }
            }
            Some((
                XmlNode {
                    name: qname,
                    attributes,
                    children,
                    text,
                },
                "domelement",
            ))
        }
        xot::Value::Attribute(attr) => {
            let scope = xot.parent(node).unwrap_or(node);
            let qname = xot_name_qname(xot, attr.name(), scope);
            Some((
                XmlNode {
                    name: qname,
                    text: attr.value().to_string(),
                    ..Default::default()
                },
                "domattr",
            ))
        }
        xot::Value::Text(t) => Some((
            XmlNode {
                name: "#text".into(),
                text: t.get().to_string(),
                ..Default::default()
            },
            "domtext",
        )),
        xot::Value::Comment(c) => Some((
            XmlNode {
                name: "#comment".into(),
                text: c.get().to_string(),
                ..Default::default()
            },
            "domcomment",
        )),
        xot::Value::ProcessingInstruction(pi) => {
            let target = xot.local_name_str(pi.target()).to_string();
            let data = pi.data().unwrap_or_default().to_string();
            Some((
                XmlNode {
                    name: target,
                    text: data,
                    ..Default::default()
                },
                "domprocessinginstruction",
            ))
        }
        xot::Value::Namespace(_) => None,
    }
}

fn atomic_to_php_value(atomic: &Atomic) -> PhpValue {
    match atomic {
        Atomic::Boolean(b) => PhpValue::Bool(*b),
        Atomic::Double(d) => PhpValue::Float(d.into_inner()),
        Atomic::Float(f) => PhpValue::Float(f64::from(f.into_inner())),
        Atomic::Integer(_, i) => PhpValue::Float(i.to_string().parse::<f64>().unwrap_or(0.0)),
        Atomic::Decimal(d) => PhpValue::Float(d.to_string().parse::<f64>().unwrap_or(0.0)),
        Atomic::String(_, s) | Atomic::Untyped(s) => PhpValue::from_string(s.as_ref()),
        other => PhpValue::from_string(
            String::try_from(other.clone()).unwrap_or_else(|_| format!("{other:?}")),
        ),
    }
}

fn serialize_node_for_xpath(node: &XmlNode) -> String {
    if node.name == "#document" || node.name.is_empty() {
        node.children
            .iter()
            .map(|child| node_to_xml(child, false))
            .collect::<String>()
    } else {
        node_to_xml(node, false)
    }
}

fn materialize_live_xml_node(iso: &RequestIsolate, id: ObjectId, depth: usize) -> Option<XmlNode> {
    if depth > 128 {
        return None;
    }
    let original = node_of(iso, Some(id))?;
    if let PhpValue::Object(lid) = iso.get_prop(id, "childNodes")
        && let PhpValue::Array(arr) = iso.get_prop(lid, "nodes")
    {
        let mut live_children = Vec::with_capacity(arr.len());
        for (_, v) in arr.iter() {
            if let PhpValue::Object(cid) = v
                && let Some(child) = materialize_live_xml_node(iso, *cid, depth + 1)
            {
                live_children.push(child);
            }
        }
        Some(XmlNode {
            name: original.name.clone(),
            text: original.text.clone(),
            attributes: original.attributes.clone(),
            children: live_children,
        })
    } else {
        Some(original.clone())
    }
}

fn extract_ns_map(iso: &RequestIsolate, id: ObjectId, prop: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let PhpValue::Array(arr) = iso.get_prop(id, prop) {
        for (k, v) in arr.iter() {
            if let ArrayKey::Str(prefix) = k {
                out.push((prefix.to_string(), v.to_php_string()));
            }
        }
    }
    out
}

fn collect_in_scope_ns(node: &XmlNode, out: &mut Vec<(String, String)>) {
    let target = if node.name == "#document" {
        node.children
            .iter()
            .find(|c| !c.name.starts_with('#'))
            .unwrap_or(node)
    } else {
        node
    };
    for (k, v) in &target.attributes {
        if let Some(prefix) = k.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && !out.iter().any(|(p, _)| p == prefix)
        {
            out.push((prefix.to_string(), v.clone()));
        }
    }
}

// Resolve only the ancestors of selected elements. On mutation, publish
// their child lists so changed nodes remain reachable after the result drops.
fn publish_ancestors(iso: &mut RequestIsolate, mut id: ObjectId) -> Result<(), VmSignal> {
    for _ in 0..128 {
        let PhpValue::Object(parent) = iso.get_prop(id, "parentNode") else {
            break;
        };
        ensure_children(iso, parent)?;
        id = parent;
    }
    Ok(())
}

fn live_element(
    iso: &mut RequestIsolate,
    mut parent: ObjectId,
    path: &[usize],
    doc: ObjectId,
) -> Result<Option<PhpValue>, VmSignal> {
    for &index in path {
        if let PhpValue::Object(list) = iso.get_prop(parent, "childNodes") {
            let PhpValue::Array(items) = iso.get_prop(list, "nodes") else {
                return Ok(None);
            };
            let Some(PhpValue::Object(id)) = items.get_index(index).map(|(_, v)| v) else {
                return Ok(None);
            };
            parent = *id;
            continue;
        }
        let Some(resource) = resource_mut(iso, parent) else {
            return Ok(None);
        };
        if let Some(id) = resource.hits.get(&index).copied()
            && iso.arena.contains_key(id)
        {
            parent = id;
            continue;
        }
        let Some(child) = node_of(iso, Some(parent))
            .and_then(|n| n.children.get(index))
            .cloned()
        else {
            return Ok(None);
        };
        let PhpValue::Object(id) = wrap_for_doc(iso, "domelement", child, Some(doc))? else {
            return Ok(None);
        };
        iso.set_prop(id, "parentNode", PhpValue::Object(parent));
        if let Some(resource) = resource_mut(iso, parent) {
            resource.hits.insert(index, id);
        }
        parent = id;
    }
    Ok(Some(PhpValue::Object(parent)))
}

struct XPathHit {
    node: XmlNode,
    class: &'static str,
    path: Option<Vec<usize>>,
}

enum XPathEvalOutcome {
    Nodes(Vec<XPathHit>),
    Scalar(PhpValue),
    Error(String),
}

// Bound recursive query parsing before entering Xee. Delimiters in literals
// and nested XPath comments do not close an enclosing predicate or call.
fn xpath_nesting_ok(expr: &str) -> bool {
    let mut depth = 0usize;
    let mut comments = 0usize;
    let mut quote = None;
    let mut bytes = expr.bytes().peekable();
    while let Some(b) = bytes.next() {
        if let Some(q) = quote {
            if b == q && bytes.next_if_eq(&q).is_none() {
                quote = None;
            }
        } else if b == b'(' && bytes.next_if_eq(&b':').is_some() {
            comments += 1;
        } else if comments > 0 {
            if b == b':' && bytes.next_if_eq(&b')').is_some() {
                comments -= 1;
            }
        } else {
            match b {
                b'\'' | b'"' => quote = Some(b),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        if depth + comments > 32 {
            return false;
        }
    }
    true
}

fn eval_xpath_with_xee(
    iso: &mut RequestIsolate,
    target: Option<ObjectId>,
    xml: &str,
    expr: &str,
    namespaces: &[(String, String)],
    context_is_root_element: bool,
    allow_scalar: bool,
) -> Result<XPathEvalOutcome, VmSignal> {
    if expr.trim().is_empty() || !xpath_nesting_ok(expr) {
        return Ok(XPathEvalOutcome::Error("Invalid XPath expression".into()));
    }
    let upper = xml.to_ascii_uppercase();
    if upper.contains("<!ENTITY")
        || (upper.contains("<!DOCTYPE") && (upper.contains("SYSTEM") || upper.contains("PUBLIC")))
    {
        return Ok(XPathEvalOutcome::Error(
            "External entities are disabled".into(),
        ));
    }

    // Account for input XML + XPath expression buffers in isolate memory budget.
    let budget = xml
        .len()
        .saturating_mul(4)
        .saturating_add(expr.len().saturating_mul(2))
        .max(256);
    iso.reserve_native(budget)?;

    let cached = target.and_then(|id| resource_mut(iso, id)?.xpath.take());
    let mut documents = Documents::new();
    let (root, bytes) = if let Some(tree) = cached {
        *documents.xot_mut() = tree.xot;
        (tree.root, tree.bytes)
    } else {
        let root = match documents.xot_mut().parse(xml) {
            Ok(root) => root,
            Err(e) => {
                return Ok(XPathEvalOutcome::Error(format!(
                    "XML parse error in XPath evaluation: {e}"
                )));
            }
        };
        (root, xml.len().saturating_mul(4))
    };
    let result = execute_xpath(
        iso,
        &mut documents,
        root,
        expr,
        namespaces,
        context_is_root_element,
        allow_scalar,
    );
    if let Some(resource) = target.and_then(|id| resource_mut(iso, id)) {
        resource.xpath = Some(XPathTree {
            xot: std::mem::take(documents.xot_mut()),
            root,
            bytes,
        });
    }
    result
}

/// A validated, unqualified descendant name test with one literal
/// attribute predicate needs only a document-order scan of interned names.
/// Delegate all other XPath semantics to the general evaluator.
fn descendant_matches(xot: &Xot, root: xot::Node, expr: &str) -> Option<Vec<Item>> {
    let (element, predicate) = expr
        .strip_prefix("//")?
        .strip_suffix(']')?
        .split_once("[@")?;
    let (attr, literal) = predicate.split_once('=')?;
    if ![element, attr].iter().all(|name| {
        name.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    }) {
        return None;
    }
    let quote = literal.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let value = literal.strip_prefix(quote)?.strip_suffix(quote)?;
    if value.contains([quote, '&', '\r', '\n']) {
        return None;
    }
    let (Some(tag), Some(key)) = (xot.name(element), xot.name(attr)) else {
        return Some(Vec::new());
    };
    Some(
        xot.descendants(root)
            .filter(|&n| {
                matches!(xot.value(n),xot::Value::Element(el) if el.name() == tag)
                    && xot
                        .attributes(n)
                        .iter()
                        .any(|(k, v)| k == key && v == value)
            })
            .map(Item::Node)
            .collect(),
    )
}

fn execute_xpath(
    iso: &mut RequestIsolate,
    documents: &mut Documents,
    root: xot::Node,
    expr: &str,
    namespaces: &[(String, String)],
    context_is_root_element: bool,
    allow_scalar: bool,
) -> Result<XPathEvalOutcome, VmSignal> {
    let mut builder = StaticContextBuilder::default();
    for (prefix, uri) in namespaces {
        builder.add_namespace(prefix.as_str(), uri.as_str());
    }
    let queries = Queries::new(builder);
    let query = match queries.sequence(expr) {
        Ok(q) => q,
        Err(e) => {
            return Ok(XPathEvalOutcome::Error(format!(
                "Invalid XPath expression: {e}"
            )));
        }
    };

    let context_item = if context_is_root_element {
        Item::Node(documents.xot().document_element(root).unwrap_or(root))
    } else {
        Item::Node(root)
    };
    let items: Vec<Item> = if let Some(matches) = descendant_matches(documents.xot(), root, expr) {
        matches
    } else {
        match query.execute(documents, &context_item) {
            Ok(seq) => seq.iter().collect(),
            Err(e) => {
                return Ok(XPathEvalOutcome::Error(format!(
                    "XPath evaluation error: {e}"
                )));
            }
        }
    };
    if items.len() == 1
        && let Item::Atomic(atomic) = &items[0]
    {
        if !allow_scalar {
            return Ok(XPathEvalOutcome::Error(
                "XPath query did not return a node-set".into(),
            ));
        }
        let val = atomic_to_php_value(atomic);
        if let PhpValue::String(ref s) = val {
            iso.reserve_native(s.len())?;
        }
        return Ok(XPathEvalOutcome::Scalar(val));
    }

    let xot = documents.xot();
    let mut positions = std::collections::HashMap::new();
    let mut nodes = Vec::with_capacity(items.len());
    let mut result_bytes: usize = 0;
    for item in items {
        match item {
            Item::Node(n) => {
                if let Some((xnode, class)) = xot_node_to_xml_node(xot, n) {
                    result_bytes = result_bytes.saturating_add(xnode.estimated_bytes().max(64));
                    let path = if class == "domelement" {
                        let mut path = Vec::new();
                        let mut cursor = n;
                        while let Some(parent) = xot.parent(cursor) {
                            if parent == root && context_is_root_element {
                                break;
                            }
                            if !positions.contains_key(&cursor) {
                                positions
                                    .extend(xot.children(parent).enumerate().map(|(i, c)| (c, i)));
                            }
                            let Some(&index) = positions.get(&cursor) else {
                                break;
                            };
                            path.push(index);
                            cursor = parent;
                        }
                        path.reverse();
                        Some(path)
                    } else {
                        None
                    };
                    nodes.push(XPathHit {
                        node: xnode,
                        class,
                        path,
                    });
                }
            }
            Item::Atomic(_) | Item::Function(_) => {
                if !allow_scalar {
                    return Ok(XPathEvalOutcome::Error(
                        "XPath query did not return a node-set".into(),
                    ));
                }
            }
        }
    }
    if result_bytes > 0 {
        iso.reserve_native(result_bytes)?;
    }
    Ok(XPathEvalOutcome::Nodes(nodes))
}

fn xpath_exec(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
    allow_scalar: bool,
) -> NativeResult {
    let expr = arg_str(iso, ctx, 0)?;
    let Some(xpath_id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let PhpValue::Object(doc_id) = iso.get_prop(xpath_id, "document") else {
        return Ok(PhpValue::Bool(false));
    };

    let (target_id, context_is_root_element) = match ctx.arg(1) {
        Some(PhpValue::Object(ctx_id)) => {
            let is_doc = node_of(iso, Some(*ctx_id)).is_some_and(|n| n.name == "#document");
            (*ctx_id, !is_doc)
        }
        _ => (doc_id, false),
    };
    let register_node_ns = ctx.arg(2).is_none_or(|v| v.is_truthy());

    let Some(target_node) = node_of(iso, Some(target_id)) else {
        return Ok(PhpValue::Bool(false));
    };
    let mut namespaces = extract_ns_map(iso, xpath_id, "__namespaces");
    if register_node_ns {
        collect_in_scope_ns(target_node, &mut namespaces);
    }
    let mut xml = String::new();
    if iso
        .arena
        .get(target_id)
        .and_then(|o| o.native_resource())
        .and_then(|rid| iso.resources.get_downcast::<XmlResource>(rid))
        .is_none_or(|r| r.xpath.is_none())
    {
        xml = if iso.get_prop(target_id, "childNodes").is_null() {
            serialize_node_for_xpath(target_node)
        } else {
            let Some(live) = materialize_live_xml_node(iso, target_id, 0) else {
                return Ok(PhpValue::Bool(false));
            };
            serialize_node_for_xpath(&live)
        };
        if xml.trim().is_empty() {
            return node_list(iso, PhpArray::new());
        }
    }

    match eval_xpath_with_xee(
        iso,
        Some(target_id),
        &xml,
        &expr,
        &namespaces,
        context_is_root_element,
        allow_scalar,
    )? {
        XPathEvalOutcome::Error(msg) => {
            push_libxml_error(iso, msg);
            Ok(PhpValue::Bool(false))
        }
        XPathEvalOutcome::Scalar(val) => Ok(val),
        XPathEvalOutcome::Nodes(nodes) => {
            let mut out = PhpArray::new();
            for XPathHit {
                node: xnode,
                class,
                path,
            } in nodes
            {
                if let Some(path) = path
                    && let Some(live) = live_element(iso, target_id, &path, doc_id)?
                {
                    out.push(live);
                    continue;
                }
                let is_attr = class == "domattr";
                let attr_name = if is_attr {
                    Some(xnode.name.clone())
                } else {
                    None
                };
                let attr_val = if is_attr {
                    Some(xnode.text.clone())
                } else {
                    None
                };
                let wrapped = wrap_for_doc(iso, class, xnode, Some(doc_id))?;
                if is_attr && let PhpValue::Object(aid) = wrapped {
                    if let Some(n) = attr_name {
                        iso.set_prop(aid, "name", PhpValue::from_string(n));
                    }
                    if let Some(v) = attr_val {
                        iso.set_prop(aid, "value", PhpValue::from_string(v));
                    }
                }
                out.push(wrapped);
            }
            node_list(iso, out)
        }
    }
}

fn xpath_query(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    xpath_exec(iso, this, ctx, false)
}

fn xpath_evaluate(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    xpath_exec(iso, this, ctx, true)
}

fn is_valid_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic()
        || first == '_'
        || (!first.is_ascii() && first.is_alphabetic()))
    {
        return false;
    }
    chars.all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '-' | '.')
            || (!c.is_ascii() && c.is_alphanumeric())
    })
}

fn validate_qname_and_ns(ns: Option<&str>, qname: &str) -> Result<(String, String), &'static str> {
    if qname.is_empty() {
        return Err("Invalid Character Error: empty qualified name");
    }
    let parts: Vec<&str> = qname.split(':').collect();
    if parts.len() > 2 {
        return Err("Namespace Error: qualified name contains multiple colons");
    }
    let (prefix, local) = if parts.len() == 2 {
        (parts[0], parts[1])
    } else {
        ("", parts[0])
    };
    if !is_valid_ncname(local) {
        return Err("Invalid Character Error: invalid local name");
    }
    if !prefix.is_empty() && !is_valid_ncname(prefix) {
        return Err("Invalid Character Error: invalid namespace prefix");
    }
    let ns_str = ns.unwrap_or("");
    if !prefix.is_empty() && ns_str.is_empty() {
        return Err("Namespace Error: prefixed qualified name requires a non-empty namespace URI");
    }
    if prefix == "xmlns" || qname == "xmlns" {
        return Err("Namespace Error: reserved prefix xmlns");
    }
    if prefix == "xml" && ns_str != "http://www.w3.org/XML/1998/namespace" {
        return Err("Namespace Error: prefix xml must use http://www.w3.org/XML/1998/namespace");
    }
    Ok((prefix.to_string(), local.to_string()))
}

fn set_element_ns_props(
    iso: &mut RequestIsolate,
    id: ObjectId,
    ns_uri: Option<&str>,
    prefix: &str,
    local: &str,
) {
    iso.set_prop(
        id,
        "namespaceURI",
        match ns_uri {
            Some(u) if !u.is_empty() => PhpValue::from_string(u),
            _ => PhpValue::Null,
        },
    );
    iso.set_prop(id, "prefix", PhpValue::from_string(prefix));
    iso.set_prop(id, "localName", PhpValue::from_string(local));
}

fn create_element_ns(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    if let Some(doc) = this {
        invalidate_xpath(iso, doc);
    }
    let ns_arg = match ctx.arg(0) {
        Some(PhpValue::Null) | None => None,
        Some(_) => Some(arg_str(iso, ctx, 0)?),
    };
    let qname = arg_str(iso, ctx, 1)?;
    let value = arg_str(iso, ctx, 2).unwrap_or_default();

    let (prefix, local) = match validate_qname_and_ns(ns_arg.as_deref(), &qname) {
        Ok(pair) => pair,
        Err(msg) => {
            push_libxml_error(iso, msg);
            return Ok(PhpValue::Bool(false));
        }
    };

    let mut attributes = IndexMap::new();
    if let Some(ref uri) = ns_arg
        && !uri.is_empty()
    {
        if prefix.is_empty() {
            attributes.insert("xmlns".to_string(), uri.clone());
        } else {
            attributes.insert(format!("xmlns:{prefix}"), uri.clone());
        }
    }

    let node = XmlNode {
        name: qname,
        attributes,
        children: Vec::new(),
        text: value,
    };
    iso.reserve_native(node.estimated_bytes().max(64))?;
    let wrapped = wrap_for_doc(iso, "domelement", node, this)?;
    if let PhpValue::Object(id) = wrapped {
        set_element_ns_props(iso, id, ns_arg.as_deref(), &prefix, &local);
    }
    Ok(wrapped)
}

fn create_element(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    if let Some(doc) = this {
        invalidate_xpath(iso, doc);
    }
    let name = arg_str(iso, ctx, 0)?;
    let text = arg_str(iso, ctx, 1).unwrap_or_default();
    wrap_for_doc(
        iso,
        "domelement",
        XmlNode {
            name,
            text,
            ..Default::default()
        },
        this,
    )
}

fn create_text_node(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let text = arg_str(iso, ctx, 0).unwrap_or_default();
    wrap_for_doc(
        iso,
        "domtext",
        XmlNode {
            name: "#text".into(),
            text,
            ..Default::default()
        },
        this,
    )
}

fn create_comment(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let text = arg_str(iso, ctx, 0).unwrap_or_default();
    wrap_for_doc(
        iso,
        "domcomment",
        XmlNode {
            name: "#comment".into(),
            text,
            ..Default::default()
        },
        this,
    )
}

fn create_cdata_section(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let text = arg_str(iso, ctx, 0).unwrap_or_default();
    wrap_for_doc(
        iso,
        "domcdatasection",
        XmlNode {
            name: "#cdata-section".into(),
            text,
            ..Default::default()
        },
        this,
    )
}

fn remove_child(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let PhpValue::Object(cid) = ctx.arg_or_null(0) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(parent_id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    publish_ancestors(iso, parent_id)?;
    ensure_children(iso, parent_id)?;
    if let PhpValue::Object(lid) = iso.get_prop(parent_id, "childNodes")
        && let PhpValue::Array(a) = iso.get_prop(lid, "nodes")
    {
        let mut next = PhpArray::new();
        let mut first = PhpValue::Null;
        let mut last = PhpValue::Null;
        for (_, v) in a.iter() {
            if !v.strict_eq(&PhpValue::Object(cid)) {
                if first.is_null() {
                    first = v.clone();
                }
                last = v.clone();
                next.push(v.clone());
            }
        }
        let len = next.len() as i64;
        iso.set_prop(lid, "nodes", PhpValue::from_array(next));
        iso.set_prop(lid, "length", PhpValue::Int(len));
        iso.set_prop(parent_id, "firstChild", first);
        iso.set_prop(parent_id, "lastChild", last);
    }
    iso.set_prop(cid, "parentNode", PhpValue::Null);
    iso.set_prop(cid, "nextSibling", PhpValue::Null);
    iso.set_prop(cid, "previousSibling", PhpValue::Null);
    let child_name = node_of(iso, Some(cid)).map(|n| n.name.clone());
    if let Some(name) = child_name
        && let Some(parent) = node_of_mut(iso, Some(parent_id))
        && let Some(i) = parent.children.iter().position(|c| c.name == name)
    {
        parent.children.remove(i);
    }
    Ok(PhpValue::Object(cid))
}

fn append_xml(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let xml = arg_str(iso, ctx, 0)?;
    let wrapped = wrap_for_doc(
        iso,
        "domtext",
        XmlNode {
            name: "#text".into(),
            text: xml,
            ..Default::default()
        },
        None,
    )?;
    ctx.args.clear();
    ctx.args.push(wrapped);
    append_child(iso, this, ctx)
}

fn import_node(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let PhpValue::Object(cid) = ctx.arg_or_null(0) else {
        return Ok(PhpValue::Bool(false));
    };
    let deep = ctx.arg_or_null(1).is_truthy();
    let class = iso
        .arena
        .get(cid)
        .map(|o| o.class_name.clone())
        .unwrap_or_else(|| "domelement".into());
    let Some(mut node) = node_of(iso, Some(cid)).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    if !deep {
        node.children.clear();
        if class.eq_ignore_ascii_case("domelement") {
            node.text.clear();
        }
    }
    let Some((_, _, bytes)) = tree_stats(&node) else {
        push_libxml_error(iso, "importNode exceeded XML tree bounds");
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(bytes.saturating_mul(2))?;

    // Preserve namespace metadata from the source node (and via xot if element).
    let src_ns = match iso.get_prop(cid, "namespaceURI") {
        PhpValue::String(s) if !s.is_empty() => Some(s.to_string()),
        _ => None,
    };
    let (prefix, local) = match node.name.split_once(':') {
        Some((p, l)) => (p.to_string(), l.to_string()),
        None => (String::new(), node.name.clone()),
    };
    if let Some(ref uri) = src_ns {
        let xmlns_key = if prefix.is_empty() {
            "xmlns".to_string()
        } else {
            format!("xmlns:{prefix}")
        };
        node.attributes
            .entry(xmlns_key)
            .or_insert_with(|| uri.clone());
    }

    let wrapped = wrap_for_doc(iso, &class, node, this)?;
    if let PhpValue::Object(new_id) = wrapped
        && class.eq_ignore_ascii_case("domelement")
    {
        set_element_ns_props(iso, new_id, src_ns.as_deref(), &prefix, &local);
    }
    Ok(wrapped)
}

fn get_elements_ns_impl(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
    include_root: bool,
) -> NativeResult {
    let want_ns = match ctx.arg(0) {
        Some(PhpValue::Null) | None => String::new(),
        Some(_) => arg_str(iso, ctx, 0)?,
    };
    let want_local = arg_str(iso, ctx, 1)?;
    let Some(root_node) = this.and_then(|id| materialize_live_xml_node(iso, id, 0)) else {
        return node_list(iso, PhpArray::new());
    };
    let xml = serialize_node_for_xpath(&root_node);
    if xml.trim().is_empty() {
        return node_list(iso, PhpArray::new());
    }
    let upper = xml.to_ascii_uppercase();
    if upper.contains("<!ENTITY")
        || (upper.contains("<!DOCTYPE") && (upper.contains("SYSTEM") || upper.contains("PUBLIC")))
    {
        push_libxml_error(iso, "External entities are disabled");
        return node_list(iso, PhpArray::new());
    }
    iso.reserve_native(xml.len().saturating_mul(4).max(256))?;

    let mut xot = Xot::new();
    let doc_node = match xot.parse(&xml) {
        Ok(n) => n,
        Err(e) => {
            push_libxml_error(
                iso,
                format!("XML parse error in getElementsByTagNameNS: {e}"),
            );
            return node_list(iso, PhpArray::new());
        }
    };

    let start_node = if include_root {
        doc_node
    } else {
        match xot.document_element(doc_node) {
            Ok(el) => el,
            Err(_) => return node_list(iso, PhpArray::new()),
        }
    };

    let mut matched = Vec::new();
    let mut result_bytes: usize = 0;
    for node in xot.descendants(start_node) {
        if !include_root && node == start_node {
            continue;
        }
        if let xot::Value::Element(el) = xot.value(node) {
            let ns_id = xot.namespace_for_name(el.name());
            let el_ns = xot.namespace_str(ns_id);
            let el_local = xot.local_name_str(el.name());
            let ns_ok = want_ns == "*" || want_ns == el_ns;
            let local_ok = want_local == "*" || want_local == el_local;
            if ns_ok
                && local_ok
                && let Some((xnode, _)) = xot_node_to_xml_node(&xot, node)
            {
                result_bytes = result_bytes.saturating_add(xnode.estimated_bytes().max(64));
                let prefix = if ns_id != xot.no_namespace() {
                    xot.prefix_for_namespace(node, ns_id)
                        .map(|p| xot.prefix_str(p).to_string())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                matched.push((xnode, el_ns.to_string(), prefix, el_local.to_string()));
            }
        }
    }
    if result_bytes > 0 {
        iso.reserve_native(result_bytes)?;
    }

    let doc_id = this.map(|id| match iso.get_prop(id, "ownerDocument") {
        PhpValue::Object(did) => did,
        _ => id,
    });
    let mut out = PhpArray::new();
    for (xnode, el_ns, prefix, el_local) in matched {
        let wrapped = wrap_for_doc(iso, "domelement", xnode, doc_id)?;
        if let PhpValue::Object(eid) = wrapped {
            let ns_opt = if el_ns.is_empty() {
                None
            } else {
                Some(el_ns.as_str())
            };
            set_element_ns_props(iso, eid, ns_opt, &prefix, &el_local);
        }
        out.push(wrapped);
    }
    node_list(iso, out)
}

fn get_elements_ns(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    get_elements_ns_impl(iso, this, ctx, true)
}

fn get_descendant_elements_ns(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    get_elements_ns_impl(iso, this, ctx, false)
}

fn c14n_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(ch),
        }
    }
    out
}

fn c14n_escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(ch),
        }
    }
    out
}

fn serialize_c14n_node(
    xot: &Xot,
    node: xot::Node,
    with_comments: bool,
    in_scope_ns: &std::collections::BTreeMap<String, String>,
    out: &mut String,
) {
    match xot.value(node) {
        xot::Value::Document => {
            for child in xot.children(node) {
                serialize_c14n_node(xot, child, with_comments, in_scope_ns, out);
            }
        }
        xot::Value::Element(el) => {
            let qname = xot_name_qname(xot, el.name(), node);
            out.push('<');
            out.push_str(&qname);

            // Collect and sort namespace declarations lexicographically by prefix.
            let mut next_scope = in_scope_ns.clone();
            let mut ns_decls: Vec<(String, String)> = Vec::new();
            for (prefix_id, ns_id) in xot.namespaces(node).iter() {
                let p = xot.prefix_str(prefix_id).to_string();
                let uri = xot.namespace_str(*ns_id).to_string();
                if in_scope_ns.get(&p).map(String::as_str) != Some(uri.as_str()) {
                    next_scope.insert(p.clone(), uri.clone());
                    ns_decls.push((p, uri));
                }
            }
            ns_decls.sort_by(|a, b| a.0.cmp(&b.0));
            for (p, uri) in ns_decls {
                if p.is_empty() {
                    out.push_str(" xmlns=\"");
                } else {
                    out.push_str(" xmlns:");
                    out.push_str(&p);
                    out.push_str("=\"");
                }
                out.push_str(&c14n_escape_attr(&uri));
                out.push('"');
            }

            // Collect and sort attributes by (namespace_uri, local_name).
            let mut attrs: Vec<(String, String, String, String)> = Vec::new();
            for (attr_name, attr_val) in xot.attributes(node).iter() {
                let ns_id = xot.namespace_for_name(attr_name);
                let ns_uri = xot.namespace_str(ns_id).to_string();
                let local = xot.local_name_str(attr_name).to_string();
                let aqname = xot_name_qname(xot, attr_name, node);
                attrs.push((ns_uri, local, aqname, attr_val.to_string()));
            }
            attrs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, _, aqname, aval) in attrs {
                out.push(' ');
                out.push_str(&aqname);
                out.push_str("=\"");
                out.push_str(&c14n_escape_attr(&aval));
                out.push('"');
            }
            out.push('>');

            for child in xot.children(node) {
                serialize_c14n_node(xot, child, with_comments, &next_scope, out);
            }

            out.push_str("</");
            out.push_str(&qname);
            out.push('>');
        }
        xot::Value::Text(t) => {
            out.push_str(&c14n_escape_text(t.get()));
        }
        xot::Value::Comment(c) => {
            if with_comments {
                out.push_str("<!--");
                out.push_str(c.get());
                out.push_str("-->");
            }
        }
        xot::Value::ProcessingInstruction(pi) => {
            let target = xot.local_name_str(pi.target());
            out.push_str("<?");
            out.push_str(target);
            if let Some(data) = pi.data()
                && !data.is_empty()
            {
                out.push(' ');
                out.push_str(data);
            }
            out.push_str("?>");
        }
        xot::Value::Attribute(_) | xot::Value::Namespace(_) => {}
    }
}

fn node_c14n(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    if ctx.arg(0).is_some_and(PhpValue::is_truthy) || ctx.args.iter().skip(2).any(|v| !v.is_null())
    {
        return Ok(PhpValue::Bool(false));
    }
    let with_comments = ctx.arg(1).is_some_and(|v| v.is_truthy());
    let Some(node) = this.and_then(|id| materialize_live_xml_node(iso, id, 0)) else {
        return Ok(PhpValue::Bool(false));
    };
    let xml = serialize_node_for_xpath(&node);
    if xml.trim().is_empty() {
        return Ok(PhpValue::from_string(""));
    }
    let upper = xml.to_ascii_uppercase();
    if upper.contains("<!ENTITY")
        || (upper.contains("<!DOCTYPE") && (upper.contains("SYSTEM") || upper.contains("PUBLIC")))
    {
        push_libxml_error(iso, "External entities are disabled");
        return Ok(PhpValue::Bool(false));
    }
    iso.reserve_native(xml.len().saturating_mul(4).max(256))?;

    let mut xot = Xot::new();
    let doc_node = match xot.parse(&xml) {
        Ok(n) => n,
        Err(e) => {
            push_libxml_error(iso, format!("XML parse error in C14N: {e}"));
            return Ok(PhpValue::Bool(false));
        }
    };

    let mut out = String::with_capacity(xml.len());
    let scope = std::collections::BTreeMap::new();
    serialize_c14n_node(&xot, doc_node, with_comments, &scope, &mut out);
    iso.reserve_native(out.len())?;
    Ok(PhpValue::from_string(out))
}

const MAX_XML_NODES: usize = 65536;
fn tree_stats(node: &XmlNode) -> Option<(usize, usize, usize)> {
    let mut work = vec![(node, 1usize)];
    let (mut depth, mut nodes, mut bytes) = (0, 0usize, 0usize);
    while let Some((node, level)) = work.pop() {
        depth = depth.max(level);
        nodes += 1;
        bytes = bytes
            .checked_add(node.name.len())?
            .checked_add(node.text.len())?
            .checked_add(128)?;
        for (k, v) in &node.attributes {
            bytes = bytes
                .checked_add(k.len())?
                .checked_add(v.len())?
                .checked_add(64)?;
        }
        if depth > 128 || nodes > MAX_XML_NODES || bytes > 16 * 1024 * 1024 {
            return None;
        }
        if work.len().saturating_add(node.children.len()) > MAX_XML_NODES {
            return None;
        }
        work.extend(node.children.iter().map(|c| (c, level + 1)));
    }
    Some((depth, nodes, bytes))
}
fn can_append(iso: &RequestIsolate, parent: Option<ObjectId>, child: &XmlNode) -> Option<usize> {
    let (_, pn, pb) = tree_stats(node_of(iso, parent)?)?;
    let (cd, cn, cb) = tree_stats(child)?;
    (cd < 128
        && pn.checked_add(cn)? <= MAX_XML_NODES
        && pb.checked_add(cb)?
            <= iso
                .remaining_memory()
                .saturating_div(4)
                .min(16 * 1024 * 1024))
    .then_some(cb)
}

fn append_child(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let child = ctx.arg_or_null(0);
    let PhpValue::Object(cid) = child else {
        return Ok(PhpValue::Bool(false));
    };
    if this == Some(cid) {
        return Ok(PhpValue::Bool(false));
    }
    let Some(source) = node_of(iso, Some(cid)) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(bytes) = can_append(iso, this, source) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(bytes.saturating_mul(2))?;
    let cloned = node_of(iso, Some(cid)).cloned();
    let Some(node) = cloned else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(parent_id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    publish_ancestors(iso, parent_id)?;
    ensure_children(iso, parent_id)?;
    {
        let Some(parent) = node_of_mut(iso, Some(parent_id)) else {
            return Ok(PhpValue::Bool(false));
        };
        parent.children.push(node);
    }
    iso.set_prop(cid, "parentNode", PhpValue::Object(parent_id));
    if iso.get_prop(parent_id, "firstChild").is_null() {
        iso.set_prop(parent_id, "firstChild", child.clone());
    } else if let PhpValue::Object(last_id) = iso.get_prop(parent_id, "lastChild") {
        iso.set_prop(last_id, "nextSibling", child.clone());
        iso.set_prop(cid, "previousSibling", PhpValue::Object(last_id));
    }
    iso.set_prop(parent_id, "lastChild", child.clone());
    match iso.get_prop(parent_id, "childNodes") {
        PhpValue::Object(lid) => {
            let mut nodes = match iso.get_prop(lid, "nodes") {
                PhpValue::Array(a) => (*a).clone(),
                _ => PhpArray::new(),
            };
            nodes.push(child.clone());
            let len = nodes.len() as i64;
            iso.set_prop(lid, "nodes", PhpValue::from_array(nodes));
            iso.set_prop(lid, "length", PhpValue::Int(len));
        }
        _ => {
            let mut nodes = PhpArray::new();
            nodes.push(child.clone());
            let child_nodes = node_list(iso, nodes)?;
            iso.set_prop(parent_id, "childNodes", child_nodes);
        }
    }
    if iso.get_prop(parent_id, "nodeType").to_int() == 9
        && iso.get_prop(cid, "nodeType").to_int() == 1
        && iso.get_prop(parent_id, "documentElement").is_null()
    {
        iso.set_prop(parent_id, "documentElement", child.clone());
    }
    Ok(child)
}

fn get_elements(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let tag = arg_str(iso, ctx, 0)?;
    let mut nodes = PhpArray::new();
    collect_php_tag(iso, this, &tag, &mut nodes, true)?;
    node_list(iso, nodes)
}

fn get_descendant_elements(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let tag = arg_str(iso, ctx, 0)?;
    let mut nodes = PhpArray::new();
    collect_php_tag(iso, this, &tag, &mut nodes, false)?;
    node_list(iso, nodes)
}

fn collect_php_tag(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    tag: &str,
    out: &mut PhpArray,
    include_self: bool,
) -> Result<(), VmSignal> {
    let Some(id) = this else {
        return Ok(());
    };
    ensure_children(iso, id)?;
    let node_type = iso.get_prop(id, "nodeType").to_int();
    let name = iso.get_prop(id, "tagName").to_php_string();
    if include_self && node_type == 1 && (tag == "*" || name.eq_ignore_ascii_case(tag)) {
        out.push(PhpValue::Object(id));
    }
    let children = match iso.get_prop(id, "childNodes") {
        PhpValue::Object(lid) => match iso.get_prop(lid, "nodes") {
            PhpValue::Array(a) => a
                .iter()
                .filter_map(|(_, v)| match v {
                    PhpValue::Object(cid) => Some(*cid),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        },
        _ => {
            if let Some(root) = node_of(iso, this).cloned() {
                collect_tag(iso, &root, tag, out)?;
            }
            return Ok(());
        }
    };
    for cid in children {
        collect_php_tag(iso, Some(cid), tag, out, true)?;
    }
    Ok(())
}

fn collect_tag(
    iso: &mut RequestIsolate,
    node: &XmlNode,
    tag: &str,
    out: &mut PhpArray,
) -> Result<(), VmSignal> {
    if tag == "*" || node.name == tag {
        out.push(wrap(iso, "domelement", node.clone())?);
    }
    for c in &node.children {
        collect_tag(iso, c, tag, out)?;
    }
    Ok(())
}

#[derive(Default, Clone)]
struct LibXmlErrorEntry {
    level: i64,
    code: i64,
    column: i64,
    message: String,
    file: String,
    line: i64,
}

#[derive(Default)]
struct LibXmlState {
    use_internal_errors: bool,
    errors: Vec<LibXmlErrorEntry>,
}

fn push_libxml_error(iso: &mut RequestIsolate, message: impl Into<String>) {
    let st = iso.ext_state.get_mut::<LibXmlState>();
    if st.use_internal_errors {
        st.errors.push(LibXmlErrorEntry {
            level: 3, // LIBXML_ERR_FATAL
            code: 76,
            column: 1,
            message: message.into(),
            file: String::new(),
            line: 1,
        });
    }
}

fn make_libxml_error_obj(
    iso: &mut RequestIsolate,
    entry: &LibXmlErrorEntry,
) -> Result<PhpValue, phc_vm::VmSignal> {
    let id = iso.create_object("libxmlerror")?;
    iso.set_prop(id, "level", PhpValue::Int(entry.level));
    iso.set_prop(id, "code", PhpValue::Int(entry.code));
    iso.set_prop(id, "column", PhpValue::Int(entry.column));
    iso.set_prop(id, "message", PhpValue::from_string(entry.message.clone()));
    iso.set_prop(id, "file", PhpValue::from_string(entry.file.clone()));
    iso.set_prop(id, "line", PhpValue::Int(entry.line));
    Ok(PhpValue::Object(id))
}

fn libxml_use_internal_errors(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let st = iso.ext_state.get_mut::<LibXmlState>();
    let prev = st.use_internal_errors;
    if let Some(v) = ctx.arg(0)
        && !matches!(v, PhpValue::Null)
    {
        st.use_internal_errors = v.to_bool();
    }
    Ok(PhpValue::Bool(prev))
}

fn libxml_clear_errors(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    iso.ext_state.get_mut::<LibXmlState>().errors.clear();
    Ok(PhpValue::Null)
}

fn libxml_get_errors(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let entries = iso.ext_state.get_mut::<LibXmlState>().errors.clone();
    let mut arr = PhpArray::new();
    for entry in &entries {
        arr.push(make_libxml_error_obj(iso, entry)?);
    }
    Ok(arr_val(arr))
}

fn libxml_get_last_error(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let last = iso
        .ext_state
        .get_mut::<LibXmlState>()
        .errors
        .last()
        .cloned();
    match last {
        Some(entry) => make_libxml_error_obj(iso, &entry),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn simplexml_import_dom(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(PhpValue::Object(oid)) = ctx.arg(0).cloned() else {
        return Ok(PhpValue::Null);
    };
    let Some(rid) = iso.object_resource(oid) else {
        return Ok(PhpValue::Null);
    };
    let Some(node) = iso
        .resources
        .get_downcast::<XmlResource>(rid)
        .map(|r| r.node.clone())
    else {
        return Ok(PhpValue::Null);
    };
    // If DOMDocument root wrapper has a single child element, unwrap to the root element.
    let target = if (node.name.is_empty() || node.name == "#document") && !node.children.is_empty()
    {
        node.children[0].clone()
    } else {
        node
    };
    wrap_sxe(iso, target)
}

fn simplexml_load_string(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let bytes = crate::arg_bytes(iso, ctx, 0)?;
    let Ok(xml) = std::str::from_utf8(&bytes) else {
        push_libxml_error(iso, "Invalid XML encoding");
        return Ok(PhpValue::Bool(false));
    };
    match parse_xml(xml) {
        Some(node) => wrap_sxe(iso, node),
        None => {
            push_libxml_error(iso, "Failed to parse XML string");
            Ok(PhpValue::Bool(false))
        }
    }
}

fn simplexml_load_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let bytes = iso
        .sandbox
        .fs_read(std::path::Path::new(&path), 8 * 1024 * 1024)
        .unwrap_or_default();
    let xml = String::from_utf8_lossy(&bytes).into_owned();
    ctx.args.insert(0, PhpValue::from_string(xml));
    simplexml_load_string(iso, ctx)
}

fn sxe_child_at(iso: &mut RequestIsolate, this: Option<ObjectId>, i: i64) -> NativeResult {
    if i < 0 {
        return Ok(PhpValue::Null);
    }
    let Some(child) = node_of(iso, this).and_then(|n| n.children.get(i as usize).cloned()) else {
        return Ok(PhpValue::Null);
    };
    wrap_sxe(iso, child)
}

fn simplexml_children(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let filter = arg_str(iso, ctx, 0).unwrap_or_default();
    let mut out = PhpArray::new();
    if let Some(n) = node_of(iso, this).cloned() {
        for c in n.children {
            if filter.is_empty() || c.name == filter {
                out.push(wrap_sxe(iso, c)?);
            }
        }
    }
    Ok(arr_val(out))
}

fn simplexml_attributes(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let mut out = PhpArray::new();
    if let Some(n) = node_of(iso, this) {
        for (k, v) in &n.attributes {
            out.insert(k.clone(), PhpValue::from_string(v.clone()));
        }
    }
    Ok(arr_val(out))
}

fn simplexml_xpath(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let expr = arg_str(iso, ctx, 0)?;
    let Some(sxe_id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(root) = node_of(iso, Some(sxe_id)).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let xml = serialize_node_for_xpath(&root);
    if xml.trim().is_empty() {
        return Ok(arr_val(PhpArray::new()));
    }
    let mut namespaces = extract_ns_map(iso, sxe_id, "__xpath_namespaces");
    collect_in_scope_ns(&root, &mut namespaces);

    match eval_xpath_with_xee(iso, None, &xml, &expr, &namespaces, true, false)? {
        XPathEvalOutcome::Error(msg) => {
            push_libxml_error(iso, msg);
            Ok(PhpValue::Bool(false))
        }
        XPathEvalOutcome::Scalar(_) => Ok(PhpValue::Bool(false)),
        XPathEvalOutcome::Nodes(nodes) => {
            let mut out = PhpArray::new();
            for XPathHit { node: xnode, .. } in nodes {
                out.push(wrap_sxe(iso, xnode)?);
            }
            Ok(arr_val(out))
        }
    }
}

fn simplexml_get(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = ctx.arg_or_null(0).to_php_string();
    let child =
        node_of(iso, this).and_then(|n| n.children.iter().find(|c| c.name == name).cloned());
    match child {
        Some(c) => wrap_sxe(iso, c),
        None => Ok(PhpValue::Null),
    }
}

fn simplexml_isset(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = ctx.arg_or_null(0).to_php_string();
    Ok(PhpValue::Bool(node_of(iso, this).is_some_and(|n| {
        n.children.iter().any(|c| c.name == name)
    })))
}

fn simplexml_offset_get(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = ctx.arg_or_null(0).to_php_string();
    Ok(PhpValue::from_string(
        node_of(iso, this)
            .and_then(|n| n.attributes.get(&name).cloned())
            .unwrap_or_default(),
    ))
}

fn simplexml_offset_exists(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = ctx.arg_or_null(0).to_php_string();
    Ok(PhpValue::Bool(
        node_of(iso, this).is_some_and(|n| n.attributes.contains_key(&name)),
    ))
}

fn simplexml_add_child(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = arg_str(iso, ctx, 0)?;
    let text = arg_str(iso, ctx, 1).unwrap_or_default();
    let child = XmlNode {
        name,
        text,
        ..Default::default()
    };
    let Some(bytes) = can_append(iso, this, &child) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(bytes.saturating_mul(2))?;
    if let Some(n) = node_of_mut(iso, this) {
        n.children.push(child.clone());
    }
    wrap_sxe(iso, child)
}

#[cfg(feature = "xsl3")]
pub(crate) fn serialize_xml_object(iso: &RequestIsolate, id: ObjectId) -> Option<String> {
    let node = node_of(iso, Some(id))?;
    let body = if node.name == "#document" {
        node.children
            .iter()
            .map(|child| node_to_xml(child, false))
            .collect::<String>()
    } else {
        node_to_xml(node, false)
    };
    Some(body)
}

#[cfg(any(feature = "xsl3", feature = "markdown-xml"))]
pub(crate) fn new_dom_document_from_xml(
    iso: &mut RequestIsolate,
    xml: &str,
    return_class: Option<&str>,
) -> Result<PhpValue, VmSignal> {
    let node = match parse_xml(xml) {
        Some(n) => n,
        None => return Ok(PhpValue::Bool(false)),
    };
    let class_name = return_class
        .filter(|c| !c.is_empty())
        .unwrap_or("domdocument");
    let wrapped = wrap(iso, class_name, node)?;
    if let PhpValue::Object(id) = wrapped {
        iso.set_prop(id, "version", PhpValue::from_string("1.0"));
        iso.set_prop(id, "encoding", PhpValue::from_string("UTF-8"));
        apply_dom_view(iso, id)?;
    }
    Ok(wrapped)
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn xml_rejects_deep_trees_duplicate_attributes_and_external_entities() {
        let deep = format!("{}{}", "<x>".repeat(1024), "</x>".repeat(1024));
        assert!(parse_xml(&deep).is_none());
        assert!(parse_xml("<x a='1' a='2'/>").is_none());
        assert!(parse_xml("<x>").is_none());
        assert!(parse_xml("<x/><y/>").is_none());
        assert!(parse_xml("stray<x/>").is_none());
        assert!(
            parse_xml("<!DOCTYPE x [<!ENTITY e SYSTEM 'file:///nonexistent'>]><x>&e;</x>")
                .is_none()
        );
        assert!(parse_xml("<x>&unknown;</x>").is_none());
        assert!(parse_xml(&"x".repeat(16 * 1024 * 1024 + 1)).is_none());
        let node = parse_xml("<x a='&amp;'>A&amp;B&#33;<![CDATA[<C>]]></x>").unwrap();
        assert_eq!(node.text, "A&B!<C>");
        assert_eq!(node.attributes["a"], "&");
    }

    #[test]
    fn xml_accepts_large_distinct_attribute_sets_with_patched_dependency() {
        let attrs: String = (0..8192).map(|i| format!(" a{i}='{i}'")).collect();
        assert_eq!(
            parse_xml(&format!("<x{attrs}/>")).unwrap().attributes.len(),
            8192
        );
    }
}
