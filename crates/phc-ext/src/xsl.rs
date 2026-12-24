//! Optional XSLT 3.0 extension (`xsl`) backed by `xee-xslt-compiler` and `xot`.
//!
//! Compiled only when the `xsl3` Cargo feature is enabled. Preserves `#![forbid(unsafe_code)]`,
//! routes all external resource access through PHC's sandbox policy, and charges stylesheet,
//! input XML, and output buffers against `iso.reserve_native(...)`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use phc_value::{ArrayKey, ObjectId, PhpValue, ResourceId};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use xee_interpreter::context::StaticContext;
use xee_interpreter::sequence::Item;
use xee_name::{FN_NAMESPACE, Namespaces};
use xot::Xot;

use crate::{NativeResult, arg_str};

const MAX_INCLUDE_DEPTH: usize = 32;
const MAX_RESOURCE_BYTES: usize = 8 * 1024 * 1024;

const XSL_NAMESPACE: &str = "http://www.w3.org/1999/XSL/Transform";

const XSL_CLONE_AUTO: i64 = 0;
const XSL_CLONE_NEVER: i64 = -1;
const XSL_CLONE_ALWAYS: i64 = 1;

const XSL_SECPREF_NONE: i64 = 0;
const XSL_SECPREF_READ_FILE: i64 = 2;
const XSL_SECPREF_WRITE_FILE: i64 = 4;
const XSL_SECPREF_CREATE_DIRECTORY: i64 = 8;
const XSL_SECPREF_READ_NETWORK: i64 = 16;
const XSL_SECPREF_WRITE_NETWORK: i64 = 32;
const XSL_SECPREF_DEFAULT: i64 =
    XSL_SECPREF_WRITE_FILE | XSL_SECPREF_CREATE_DIRECTORY | XSL_SECPREF_WRITE_NETWORK;

#[derive(Debug, Clone)]
struct XsltProcessorState {
    stylesheet_xml: Option<String>,
    /// Parameters keyed by `(namespace, name)`.
    params: HashMap<(String, String), String>,
    security_prefs: i64,
}

impl Default for XsltProcessorState {
    fn default() -> Self {
        Self {
            stylesheet_xml: None,
            params: HashMap::new(),
            security_prefs: XSL_SECPREF_DEFAULT,
        }
    }
}

impl PhpResource for XsltProcessorState {
    fn resource_type(&self) -> &'static str {
        "XSLTProcessor"
    }

    fn as_any(&self) -> &(dyn std::any::Any + 'static) {
        self
    }

    fn as_any_mut(&mut self) -> &mut (dyn std::any::Any + 'static) {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    for (name, val) in [
        ("XSL_CLONE_AUTO", XSL_CLONE_AUTO),
        ("XSL_CLONE_NEVER", XSL_CLONE_NEVER),
        ("XSL_CLONE_ALWAYS", XSL_CLONE_ALWAYS),
        ("XSL_SECPREF_NONE", XSL_SECPREF_NONE),
        ("XSL_SECPREF_READ_FILE", XSL_SECPREF_READ_FILE),
        ("XSL_SECPREF_WRITE_FILE", XSL_SECPREF_WRITE_FILE),
        ("XSL_SECPREF_CREATE_DIRECTORY", XSL_SECPREF_CREATE_DIRECTORY),
        ("XSL_SECPREF_READ_NETWORK", XSL_SECPREF_READ_NETWORK),
        ("XSL_SECPREF_WRITE_NETWORK", XSL_SECPREF_WRITE_NETWORK),
        ("XSL_SECPREF_DEFAULT", XSL_SECPREF_DEFAULT),
    ] {
        reg.register_constant(name, PhpValue::Int(val));
    }

    let mut cls = ClassDef::new("XSLTProcessor");
    cls.add_native_method("__construct", |iso, this, _ctx| {
        if let Some(id) = this {
            attach_state(iso, id, XsltProcessorState::default());
        }
        Ok(PhpValue::Null)
    });
    cls.add_native_method("importStylesheet", import_stylesheet);
    cls.add_native_method("transformToXml", transform_to_xml);
    cls.add_native_method("transformToDoc", transform_to_doc);
    cls.add_native_method("setParameter", set_parameter);
    cls.add_native_method("getParameter", get_parameter);
    cls.add_native_method("removeParameter", remove_parameter);
    cls.add_native_method("hasExsltSupport", |_iso, _this, _ctx| {
        Ok(PhpValue::Bool(false))
    });
    cls.add_native_method("setSecurityPrefs", set_security_prefs);
    cls.add_native_method("getSecurityPrefs", get_security_prefs);
    reg.register_class(cls);
}

fn attach_state(iso: &mut RequestIsolate, id: ObjectId, state: XsltProcessorState) {
    let rid = iso.resources.insert(state);
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
}

fn ensure_state_rid(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<ResourceId> {
    let id = this?;
    if let Some(rid) = iso.arena.get(id).and_then(|o| o.native_resource()) {
        return Some(rid);
    }
    let rid = iso.resources.insert(XsltProcessorState::default());
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Some(rid)
}

fn state_clone(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<XsltProcessorState> {
    let rid = ensure_state_rid(iso, this)?;
    iso.resources
        .get_downcast::<XsltProcessorState>(rid)
        .cloned()
}

fn with_state_mut<R>(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    f: impl FnOnce(&mut XsltProcessorState) -> R,
) -> Option<R> {
    let rid = ensure_state_rid(iso, this)?;
    let state = iso.resources.get_downcast_mut::<XsltProcessorState>(rid)?;
    Some(f(state))
}

fn extract_xml_arg(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    idx: usize,
    method: &str,
) -> Result<String, VmSignal> {
    match ctx.arg(idx) {
        Some(PhpValue::Object(id)) => {
            if let Some(xml) = crate::xml::serialize_xml_object(iso, *id) {
                Ok(xml)
            } else {
                Err(iso.throw_error(
                    "TypeError",
                    &format!(
                        "XSLTProcessor::{method}(): Argument #{} must be an instance of DOMDocument or SimpleXMLElement",
                        idx + 1
                    ),
                ))
            }
        }
        _ => Err(iso.throw_error(
            "TypeError",
            &format!(
                "XSLTProcessor::{method}(): Argument #{} must be of type object",
                idx + 1
            ),
        )),
    }
}

fn import_stylesheet(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let xml = extract_xml_arg(iso, ctx, 0, "importStylesheet")?;
    iso.reserve_native(xml.len())?;

    // Validate that the stylesheet is well-formed XML immediately.
    let mut xot = Xot::new();
    if let Err(e) = xot.parse(&xml) {
        iso.warn(&format!("XSLTProcessor::importStylesheet(): {e}"))?;
        return Ok(PhpValue::Bool(false));
    }

    with_state_mut(iso, this, |st| {
        st.stylesheet_xml = Some(xml);
    });
    Ok(PhpValue::Bool(true))
}

fn set_parameter(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let ns = arg_str(iso, ctx, 0)?;
    match ctx.arg(1).cloned() {
        Some(PhpValue::Array(arr)) => {
            let entries: Vec<(String, String)> = arr
                .iter()
                .map(|(k, v)| {
                    let key = match k {
                        ArrayKey::Str(s) => s.to_string(),
                        ArrayKey::Int(i) => i.to_string(),
                    };
                    (key, v.to_php_string())
                })
                .collect();
            with_state_mut(iso, this, |st| {
                for (k, v) in entries {
                    st.params.insert((ns.clone(), k), v);
                }
            });
            Ok(PhpValue::Bool(true))
        }
        Some(name_val) => {
            let name = name_val.to_php_string();
            let value = ctx.arg(2).map(|v| v.to_php_string()).unwrap_or_default();
            with_state_mut(iso, this, |st| {
                st.params.insert((ns, name), value);
            });
            Ok(PhpValue::Bool(true))
        }
        None => Ok(PhpValue::Bool(false)),
    }
}

fn get_parameter(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let ns = arg_str(iso, ctx, 0)?;
    let name = arg_str(iso, ctx, 1)?;
    let val = state_clone(iso, this).and_then(|st| st.params.get(&(ns, name)).cloned());
    Ok(match val {
        Some(s) => PhpValue::from_string(s),
        None => PhpValue::Bool(false),
    })
}

fn remove_parameter(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let ns = arg_str(iso, ctx, 0)?;
    let name = arg_str(iso, ctx, 1)?;
    let removed =
        with_state_mut(iso, this, |st| st.params.remove(&(ns, name)).is_some()).unwrap_or(false);
    Ok(PhpValue::Bool(removed))
}

fn set_security_prefs(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let new_prefs = ctx
        .arg(0)
        .map(|v| v.to_int())
        .unwrap_or(XSL_SECPREF_DEFAULT);
    let old = with_state_mut(iso, this, |st| {
        let prev = st.security_prefs;
        st.security_prefs = new_prefs;
        prev
    })
    .unwrap_or(XSL_SECPREF_DEFAULT);
    Ok(PhpValue::Int(old))
}

fn get_security_prefs(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let prefs = state_clone(iso, this)
        .map(|st| st.security_prefs)
        .unwrap_or(XSL_SECPREF_DEFAULT);
    Ok(PhpValue::Int(prefs))
}

fn transform_to_xml(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let input_xml = extract_xml_arg(iso, ctx, 0, "transformToXml")?;
    let Some(state) = state_clone(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(stylesheet_xml) = state.stylesheet_xml.as_deref() else {
        iso.warn("XSLTProcessor::transformToXml(): No stylesheet associated to this object")?;
        return Ok(PhpValue::Bool(false));
    };

    match run_transform(
        iso,
        stylesheet_xml,
        &input_xml,
        &state.params,
        state.security_prefs,
    ) {
        Ok(output) => Ok(PhpValue::from_string(output)),
        Err(TransformError::Signal(sig)) => Err(sig),
        Err(TransformError::Message(msg)) => {
            iso.warn(&format!("XSLTProcessor::transformToXml(): {msg}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn transform_to_doc(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let input_xml = extract_xml_arg(iso, ctx, 0, "transformToDoc")?;
    let return_class = ctx.arg(1).and_then(|v| match v {
        PhpValue::Null => None,
        other => Some(other.to_php_string()),
    });
    let Some(state) = state_clone(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(stylesheet_xml) = state.stylesheet_xml.as_deref() else {
        iso.warn("XSLTProcessor::transformToDoc(): No stylesheet associated to this object")?;
        return Ok(PhpValue::Bool(false));
    };

    match run_transform(
        iso,
        stylesheet_xml,
        &input_xml,
        &state.params,
        state.security_prefs,
    ) {
        Ok(output) => crate::xml::new_dom_document_from_xml(iso, &output, return_class.as_deref()),
        Err(TransformError::Signal(sig)) => Err(sig),
        Err(TransformError::Message(msg)) => {
            iso.warn(&format!("XSLTProcessor::transformToDoc(): {msg}"))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

enum TransformError {
    Signal(VmSignal),
    Message(String),
}

impl From<VmSignal> for TransformError {
    fn from(sig: VmSignal) -> Self {
        Self::Signal(sig)
    }
}

struct PreparedStylesheet {
    xslt: String,
    omit_xml_declaration: bool,
    method: String,
    /// Sandboxed preloaded external XML documents keyed by internal `phc-doc://doc-N` IRI.
    preloaded_docs: Vec<(String, String)>,
}

/// Resolves a stylesheet or `document()` URI strictly within PHC's document-root
/// sandbox and network policy, returning `(canonical_path, raw_bytes)` and charging
/// the loaded bytes against `iso.reserve_native(...)`.
fn resolve_sandboxed_uri(
    iso: &mut RequestIsolate,
    base_dir: &Path,
    raw_uri: &str,
    security_prefs: i64,
) -> Result<(PathBuf, Vec<u8>), TransformError> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return Err(TransformError::Message(
            "XSLT URI resolution rejected empty URI".into(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(TransformError::Message(
            "XSLT URI resolution rejected null byte".into(),
        ));
    }

    // Check for explicit URI scheme.
    let local_path_str: &str = if let Some(scheme_end) = trimmed.find(':') {
        let scheme = &trimmed[..scheme_end];
        let is_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if is_scheme {
            if scheme.eq_ignore_ascii_case("file") {
                if trimmed[scheme_end + 1..].starts_with("///") {
                    // file:///path -> /path
                    &trimmed[scheme_end + 3..]
                } else if trimmed[scheme_end + 1..].starts_with("//localhost/") {
                    // file://localhost/path -> /path
                    &trimmed[scheme_end + 1 + "//localhost".len()..]
                } else {
                    return Err(TransformError::Message(format!(
                        "XSLT URI '{trimmed}' blocked: non-local file:// host is not permitted"
                    )));
                }
            } else if matches!(
                scheme.to_ascii_lowercase().as_str(),
                "http" | "https" | "ftp" | "ftps" | "gopher" | "ws" | "wss"
            ) {
                if !iso.sandbox.allow_network || (security_prefs & XSL_SECPREF_READ_NETWORK) != 0 {
                    return Err(TransformError::Message(format!(
                        "XSLT URI '{trimmed}' blocked by PHC network sandbox (allow_network=false)"
                    )));
                }
                return Err(TransformError::Message(format!(
                    "XSLT network URI '{trimmed}' is not supported"
                )));
            } else {
                return Err(TransformError::Message(format!(
                    "XSLT URI '{trimmed}' blocked: unsupported URI scheme '{scheme}'"
                )));
            }
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if (security_prefs & XSL_SECPREF_READ_FILE) != 0 {
        return Err(TransformError::Message(format!(
            "XSLT URI '{trimmed}' blocked by XSL_SECPREF_READ_FILE"
        )));
    }

    let candidate = if Path::new(local_path_str).is_absolute() {
        PathBuf::from(local_path_str)
    } else {
        base_dir.join(local_path_str)
    };

    let resolved = iso.sandbox.check_read_path(&candidate).map_err(|e| {
        TransformError::Message(format!(
            "XSLT URI '{trimmed}' blocked by PHC document-root sandbox: {e}"
        ))
    })?;

    let bytes = iso
        .sandbox
        .fs_read(&resolved, MAX_RESOURCE_BYTES)
        .map_err(|e| {
            TransformError::Message(format!("XSLT URI '{trimmed}' failed to read: {e}"))
        })?;
    iso.reserve_native(bytes.len())?;

    Ok((resolved, bytes))
}

#[allow(clippy::too_many_arguments)]
fn inline_includes_and_imports(
    iso: &mut RequestIsolate,
    xot: &mut Xot,
    doc: xot::Node,
    base_dir: &Path,
    security_prefs: i64,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    effective_params: &mut HashMap<String, String>,
    omit_xml_declaration: &mut bool,
    method: &mut String,
) -> Result<(), TransformError> {
    if depth > MAX_INCLUDE_DEPTH {
        return Err(TransformError::Message(
            "XSLT include/import nesting depth limit exceeded".into(),
        ));
    }

    let root = xot
        .document_element(doc)
        .map_err(|e| TransformError::Message(format!("stylesheet has no document element: {e}")))?;

    let xsl_ns = xot.add_namespace(XSL_NAMESPACE);
    let include_name = xot.add_name_ns("include", xsl_ns);
    let import_name = xot.add_name_ns("import", xsl_ns);
    let param_name = xot.add_name_ns("param", xsl_ns);
    let output_name = xot.add_name_ns("output", xsl_ns);
    let attr_href = xot.add_name("href");
    let attr_name = xot.add_name("name");
    let attr_select = xot.add_name("select");
    let attr_method = xot.add_name("method");
    let attr_omit = xot.add_name("omit-xml-declaration");

    let children: Vec<_> = xot
        .children(root)
        .filter(|&c| xot.element(c).is_some())
        .collect();
    for child in children {
        let Some(el) = xot.element(child) else {
            continue;
        };
        let el_name = el.name();
        if el_name == include_name || el_name == import_name {
            let is_import = el_name == import_name;
            let href = xot
                .attributes(child)
                .get(attr_href)
                .cloned()
                .ok_or_else(|| {
                    TransformError::Message("xsl:include/xsl:import missing href attribute".into())
                })?;

            let (resolved_path, bytes) =
                resolve_sandboxed_uri(iso, base_dir, &href, security_prefs)?;
            if !visited.insert(resolved_path.clone()) {
                return Err(TransformError::Message(format!(
                    "circular XSLT include/import detected for '{href}'"
                )));
            }

            let included_xml = String::from_utf8(bytes).map_err(|e| {
                TransformError::Message(format!(
                    "included stylesheet '{href}' is not valid UTF-8: {e}"
                ))
            })?;
            let sub_doc = xot.parse(&included_xml).map_err(|e| {
                TransformError::Message(format!(
                    "failed to parse included stylesheet '{href}': {e}"
                ))
            })?;
            let sub_base = resolved_path.parent().unwrap_or(base_dir);
            inline_includes_and_imports(
                iso,
                xot,
                sub_doc,
                sub_base,
                security_prefs,
                depth + 1,
                visited,
                effective_params,
                omit_xml_declaration,
                method,
            )?;

            let sub_root = xot.document_element(sub_doc).map_err(|e| {
                TransformError::Message(format!("included stylesheet '{href}' has no root: {e}"))
            })?;

            if is_import {
                // Imported declarations have lower precedence, so insert them at the beginning.
                let first_child = xot.first_child(root);
                while let Some(sc) = xot.first_child(sub_root) {
                    xot.detach(sc).map_err(|e| {
                        TransformError::Message(format!("failed to detach xsl:import node: {e}"))
                    })?;
                    if let Some(first) = first_child {
                        xot.insert_before(first, sc).map_err(|e| {
                            TransformError::Message(format!("failed to inline xsl:import: {e}"))
                        })?;
                    } else {
                        xot.append(root, sc).map_err(|e| {
                            TransformError::Message(format!("failed to inline xsl:import: {e}"))
                        })?;
                    }
                }
            } else {
                while let Some(sc) = xot.first_child(sub_root) {
                    xot.detach(sc).map_err(|e| {
                        TransformError::Message(format!("failed to detach xsl:include node: {e}"))
                    })?;
                    xot.insert_before(child, sc).map_err(|e| {
                        TransformError::Message(format!("failed to inline xsl:include: {e}"))
                    })?;
                }
            }

            xot.remove(child).map_err(|e| {
                TransformError::Message(format!("failed to remove xsl:include/import: {e}"))
            })?;
            visited.remove(&resolved_path);
        } else if el_name == output_name {
            if let Some(m) = xot.attributes(child).get(attr_method) {
                *method = m.to_string();
            }
            if let Some(omit) = xot.attributes(child).get(attr_omit) {
                *omit_xml_declaration = omit.eq_ignore_ascii_case("yes");
            }
            xot.remove(child)
                .map_err(|e| TransformError::Message(format!("failed to strip xsl:output: {e}")))?;
        } else if el_name == param_name {
            if let Some(pname) = xot.attributes(child).get(attr_name).cloned() {
                let default_val = if let Some(sel) = xot.attributes(child).get(attr_select) {
                    unquote_xpath_literal(sel)
                } else {
                    collect_text_content(xot, child)
                };
                effective_params.entry(pname).or_insert(default_val);
            }
            xot.remove(child)
                .map_err(|e| TransformError::Message(format!("failed to strip xsl:param: {e}")))?;
        }
    }

    Ok(())
}

/// Scans the stylesheet for `document('...')`, `document("...")`, `doc('...')`, and
/// `doc("...")` calls, resolves every referenced URI through PHC's document-root sandbox,
/// preloads the XML payload, and rewrites the call to `fn:doc('phc-doc://doc-N')`.
fn resolve_document_calls(
    iso: &mut RequestIsolate,
    base_dir: &Path,
    xslt: &str,
    security_prefs: i64,
) -> Result<(String, Vec<(String, String)>), TransformError> {
    let mut out = String::with_capacity(xslt.len());
    let mut preloaded: Vec<(String, String)> = Vec::new();
    let bytes = xslt.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &xslt[i..];
        let matched_prefix = if rest.starts_with("document(") {
            Some("document(")
        } else if rest.starts_with("fn:document(") {
            Some("fn:document(")
        } else if rest.starts_with("fn:doc(") {
            Some("fn:doc(")
        } else if rest.starts_with("doc(") {
            Some("doc(")
        } else {
            None
        };

        if let Some(prefix) = matched_prefix {
            let prev_is_ident = i > 0 && {
                let prev = bytes[i - 1];
                prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b':')
            };
            if !prev_is_ident {
                let arg_start = i + prefix.len();
                let after_ws = arg_start
                    + xslt[arg_start..]
                        .bytes()
                        .take_while(|b| b.is_ascii_whitespace())
                        .count();
                let quote_delim: Option<&str> = if xslt[after_ws..].starts_with('\'') {
                    Some("'")
                } else if xslt[after_ws..].starts_with('"') {
                    Some("\"")
                } else if xslt[after_ws..].starts_with("&apos;") {
                    Some("&apos;")
                } else if xslt[after_ws..].starts_with("&quot;") {
                    Some("&quot;")
                } else {
                    None
                };
                if let Some(q) = quote_delim {
                    let uri_start = after_ws + q.len();
                    if let Some(rel_end) = xslt[uri_start..].find(q) {
                        let uri = &xslt[uri_start..uri_start + rel_end];
                        let after_quote = uri_start + rel_end + q.len();
                        let after_close_ws = after_quote
                            + xslt[after_quote..]
                                .bytes()
                                .take_while(|b| b.is_ascii_whitespace())
                                .count();
                        if after_close_ws < bytes.len() && bytes[after_close_ws] == b')' {
                            let (_resolved, doc_bytes) =
                                resolve_sandboxed_uri(iso, base_dir, uri, security_prefs)?;
                            let doc_xml = String::from_utf8(doc_bytes).map_err(|e| {
                                TransformError::Message(format!(
                                    "document('{uri}') is not valid UTF-8: {e}"
                                ))
                            })?;
                            let internal_iri = format!("phc-doc://doc-{}", preloaded.len());
                            preloaded.push((internal_iri.clone(), doc_xml));
                            out.push_str(&format!("doc('{internal_iri}')"));
                            i = after_close_ws + 1;
                            continue;
                        }
                    }
                }
            }
        }

        let ch = xslt[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    Ok((out, preloaded))
}

fn prepare_stylesheet(
    iso: &mut RequestIsolate,
    stylesheet_xml: &str,
    params: &HashMap<(String, String), String>,
    security_prefs: i64,
) -> Result<PreparedStylesheet, TransformError> {
    let mut xot = Xot::new();
    let doc = xot
        .parse(stylesheet_xml)
        .map_err(|e| TransformError::Message(format!("failed to parse stylesheet XML: {e}")))?;

    let mut effective_params: HashMap<String, String> = HashMap::new();
    let mut omit_xml_declaration = false;
    let mut method = "xml".to_string();
    let mut visited = HashSet::new();
    let base_dir = iso.cwd.clone();

    inline_includes_and_imports(
        iso,
        &mut xot,
        doc,
        &base_dir,
        security_prefs,
        0,
        &mut visited,
        &mut effective_params,
        &mut omit_xml_declaration,
        &mut method,
    )?;

    // Apply runtime overrides from setParameter().
    for ((_ns, name), value) in params {
        effective_params.insert(name.clone(), value.clone());
    }

    let mut xslt = xot.to_string(doc).map_err(|e| {
        TransformError::Message(format!("failed to serialize normalized stylesheet: {e}"))
    })?;

    if !effective_params.is_empty() {
        xslt = substitute_params(&xslt, &effective_params);
    }

    let (xslt, preloaded_docs) = resolve_document_calls(iso, &base_dir, &xslt, security_prefs)?;

    Ok(PreparedStylesheet {
        xslt,
        omit_xml_declaration,
        method,
        preloaded_docs,
    })
}

fn collect_text_content(xot: &Xot, node: xot::Node) -> String {
    let mut out = String::new();
    for desc in xot.descendants(node) {
        if let Some(t) = xot.text_str(desc) {
            out.push_str(t);
        }
    }
    out
}

fn unquote_xpath_literal(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('"') && trimmed.ends_with('"')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn xpath_string_literal(value: &str) -> String {
    if !value.contains('\'') {
        format!("'{value}'")
    } else if !value.contains('"') {
        format!("\"{value}\"")
    } else {
        // XPath 2.0+/3.1 escaped single quotes inside single-quoted string literal.
        let escaped = value.replace('\'', "''");
        format!("'{escaped}'")
    }
}

fn xml_attr_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn substitute_params(xslt: &str, params: &HashMap<String, String>) -> String {
    // Sort longest names first so `$foo_bar` is substituted before `$foo`.
    let mut keys: Vec<&String> = params.keys().collect();
    keys.sort_by_key(|b| std::cmp::Reverse(b.len()));

    let mut result = xslt.to_string();
    for key in keys {
        let needle = format!("${key}");
        let replacement = xml_attr_escape(&xpath_string_literal(&params[key]));
        let mut out = String::with_capacity(result.len());
        let bytes = result.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if result[i..].starts_with(&needle) {
                let end = i + needle.len();
                let next_is_name_char = result[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.');
                if !next_is_name_char {
                    out.push_str(&replacement);
                    i = end;
                    continue;
                }
            }
            let ch = result[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        result = out;
    }
    result
}

fn run_transform(
    iso: &mut RequestIsolate,
    stylesheet_xml: &str,
    input_xml: &str,
    params: &HashMap<(String, String), String>,
    security_prefs: i64,
) -> Result<String, TransformError> {
    iso.reserve_native(stylesheet_xml.len().saturating_add(input_xml.len()))?;

    let prepared = prepare_stylesheet(iso, stylesheet_xml, params, security_prefs)?;
    iso.reserve_native(prepared.xslt.len())?;

    let mut xot = Xot::new();
    let root = xot
        .parse(input_xml)
        .map_err(|e| TransformError::Message(format!("failed to parse input XML: {e}")))?;

    let namespaces = Namespaces::new(
        Namespaces::default_namespaces(),
        String::new(),
        FN_NAMESPACE.to_string(),
    );
    let static_context = StaticContext::from_namespaces(namespaces);
    let program = xee_xslt_compiler::parse(static_context, &prepared.xslt)
        .map_err(|e| TransformError::Message(format!("XSLT compilation error: {e:?}")))?;

    let mut documents = xee_interpreter::xml::Documents::new();
    let handle = documents.add_root(None, root).map_err(|e| {
        TransformError::Message(format!("failed to register input document: {e:?}"))
    })?;
    let context_node = documents
        .get_node_by_handle(handle)
        .ok_or_else(|| TransformError::Message("missing input document handle".into()))?;

    for (iri, doc_xml) in &prepared.preloaded_docs {
        let uri = iri.as_str().try_into().map_err(|_| {
            TransformError::Message(format!("invalid internal document IRI: {iri}"))
        })?;
        documents
            .add_string(&mut xot, Some(uri), doc_xml)
            .map_err(|e| {
                TransformError::Message(format!("failed to parse external XML document: {e:?}"))
            })?;
    }

    let mut dynamic_context_builder = program.dynamic_context_builder();
    dynamic_context_builder.context_node(context_node);
    dynamic_context_builder.documents(documents);
    let context = dynamic_context_builder.build();
    let runnable = program.runnable(&context);
    let sequence = runnable
        .many(&mut xot)
        .map_err(|e| TransformError::Message(format!("XSLT runtime error: {e:?}")))?;

    let is_html = prepared.method.eq_ignore_ascii_case("html");
    let mut output = String::new();
    for item in sequence.iter() {
        match item {
            Item::Node(node) => {
                let s = if is_html
                    && (xot.element(node).is_some() || xot.document_element(node).is_ok())
                {
                    let is_html_doc = xot
                        .element(node)
                        .or_else(|| xot.document_element(node).ok().and_then(|e| xot.element(e)))
                        .is_some_and(|el| {
                            xot.local_name_str(el.name()).eq_ignore_ascii_case("html")
                        });
                    let serialized = xot.html5().to_string(node).map_err(|e| {
                        TransformError::Message(format!("serialization error: {e}"))
                    })?;
                    if is_html_doc && output.is_empty() {
                        serialized
                    } else {
                        serialized
                            .strip_prefix("<!DOCTYPE html>")
                            .unwrap_or(&serialized)
                            .to_string()
                    }
                } else {
                    xot.to_string(node)
                        .map_err(|e| TransformError::Message(format!("serialization error: {e}")))?
                };
                output.push_str(&s);
            }
            Item::Atomic(atomic) => {
                let s = atomic
                    .to_string()
                    .map_err(|e| TransformError::Message(format!("serialization error: {e:?}")))?;
                output.push_str(&s);
            }
            Item::Function(_) => {}
        }
    }

    if prepared.method.eq_ignore_ascii_case("xml")
        && !prepared.omit_xml_declaration
        && !output.is_empty()
        && !output.trim_start().starts_with("<?xml")
    {
        output = format!("<?xml version=\"1.0\"?>\n{output}\n");
    }

    iso.reserve_native(output.len())?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    fn isolate() -> phc_vm::RequestIsolate {
        let reg = Arc::new(crate::default_registry());
        let mut iso = phc_vm::RequestIsolate::new(reg, phc_vm::ScriptCache::new());
        iso.is_cli = true;
        iso.display_errors = false;
        iso
    }

    fn run_php(code: &str) -> String {
        let mut iso = isolate();
        let outcome = iso.execute_source(code, None);
        let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
        assert!(
            outcome.fatal.is_none(),
            "fatal: {:?}\noutput: {out}",
            outcome.fatal
        );
        assert!(
            outcome.uncaught.is_none(),
            "uncaught: {:?}\noutput: {out}",
            outcome.uncaught
        );
        out
    }

    #[test]
    fn xsl_extension_and_class_are_loaded_with_feature() {
        let out = run_php(
            r#"<?php
            echo extension_loaded('xsl') ? 'ext=1' : 'ext=0';
            echo ',';
            echo class_exists('XSLTProcessor') ? 'cls=1' : 'cls=0';
            echo ',';
            echo in_array('xsl', get_loaded_extensions(), true) ? 'list=1' : 'list=0';
            "#,
        );
        assert_eq!(out, "ext=1,cls=1,list=1");
    }

    #[test]
    fn xslt_processor_transforms_dom_and_simplexml_with_params() {
        let out = run_php(
            r#"<?php
            $xml = new DOMDocument();
            $xml->loadXML('<items><item>Alpha</item><item>Beta</item></items>');

            $xsl = new DOMDocument();
            $xsl->loadXML('<?xml version="1.0"?>
            <xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
              <xsl:output method="xml" omit-xml-declaration="yes"/>
              <xsl:param name="prefix" select="\'Default\'"/>
              <xsl:template match="/items">
                <list><xsl:apply-templates select="item"/></list>
              </xsl:template>
              <xsl:template match="item">
                <entry><xsl:value-of select="concat($prefix, \': \', .)"/></entry>
              </xsl:template>
            </xsl:stylesheet>');

            $proc = new XSLTProcessor();
            $proc->importStylesheet($xsl);
            $proc->setParameter('', 'prefix', 'Item');
            echo $proc->getParameter('', 'prefix'), '|';
            echo $proc->transformToXml($xml), '|';

            $sxe = new SimpleXMLElement('<items><item>Gamma</item></items>');
            $doc = $proc->transformToDoc($sxe);
            echo ($doc instanceof DOMDocument) ? 'dom=1|' : 'dom=0|';
            echo trim($doc->saveXML($doc->documentElement)), '|';

            $proc->setParameter('', ['prefix' => 'Bulk']);
            echo $proc->getParameter('', 'prefix'), '|';
            $proc->removeParameter('', 'prefix');
            echo $proc->getParameter('', 'prefix') === false ? 'removed=1|' : 'removed=0|';
            echo $proc->hasExsltSupport() ? 'exslt=1|' : 'exslt=0|';
            $old = $proc->setSecurityPrefs(XSL_SECPREF_NONE);
            echo $old, ',', $proc->getSecurityPrefs();
            "#,
        );
        assert_eq!(
            out,
            "Item|<list><entry>Item: Alpha</entry><entry>Item: Beta</entry></list>|dom=1|<?xml version=\"1.0\"?>\n<list><entry>Item: Gamma</entry></list>|Bulk|removed=1|exslt=0|44,0"
        );
    }

    #[test]
    fn xslt_processor_respects_memory_limit() {
        let mut iso = isolate();
        iso.limits.max_memory_bytes = 64 * 1024;
        let code = r#"<?php
        $big = str_repeat('<item>0123456789abcdef</item>', 4000);
        $xml = new DOMDocument();
        $xml->loadXML('<items>' . $big . '</items>');
        $xsl = new DOMDocument();
        $xsl->loadXML('<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:template match="/"><ok/></xsl:template></xsl:stylesheet>');
        $proc = new XSLTProcessor();
        $proc->importStylesheet($xsl);
        $proc->transformToXml($xml);
        "#;
        let outcome = iso.execute_source(code, None);
        assert!(
            outcome.fatal.is_some() || outcome.uncaught.is_some(),
            "oversized XSLT transform must trip memory_limit"
        );
    }

    #[test]
    fn xslt_sandbox_allows_in_root_include_import_and_document() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("docroot");
        std::fs::create_dir_all(&root).unwrap();

        std::fs::write(
            root.join("imported.xsl"),
            r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
                <xsl:template match="extra"><imported><xsl:value-of select="."/></imported></xsl:template>
            </xsl:stylesheet>"#,
        )
        .unwrap();

        std::fs::write(
            root.join("included.xsl"),
            r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
                <xsl:template match="item"><inc><xsl:value-of select="."/></inc></xsl:template>
            </xsl:stylesheet>"#,
        )
        .unwrap();

        std::fs::write(root.join("data.xml"), "<meta><label>EXTDATA</label></meta>").unwrap();

        let mut iso = isolate();
        iso.sandbox.allowed_roots = vec![root.clone()];
        iso.cwd = root;

        let code = r#"<?php
        $xml = new DOMDocument();
        $xml->loadXML('<root><item>One</item><extra>Two</extra></root>');
        $xsl = new DOMDocument();
        $xsl->loadXML('<?xml version="1.0"?>
        <xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
          <xsl:output method="xml" omit-xml-declaration="yes"/>
          <xsl:import href="imported.xsl"/>
          <xsl:include href="included.xsl"/>
          <xsl:template match="/root">
            <out><xsl:apply-templates select="item"/><xsl:apply-templates select="extra"/><ext><xsl:value-of select="document(\'data.xml\')/meta/label"/></ext></out>
          </xsl:template>
        </xsl:stylesheet>');
        $proc = new XSLTProcessor();
        $proc->importStylesheet($xsl);
        echo $proc->transformToXml($xml);
        "#;
        let outcome = iso.execute_source(code, None);
        let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
        assert!(outcome.fatal.is_none(), "fatal: {:?}", outcome.fatal);
        assert_eq!(
            out,
            "<out><inc>One</inc><imported>Two</imported><ext>EXTDATA</ext></out>"
        );
    }

    #[test]
    fn xslt_sandbox_blocks_out_of_root_traversal_abs_path_and_symlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("docroot");
        std::fs::create_dir_all(&root).unwrap();
        let secret = tmp.path().join("secret.xsl");
        std::fs::write(
            &secret,
            r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
                <xsl:template match="/"><leaked>TOP_SECRET_VALUE</leaked></xsl:template>
            </xsl:stylesheet>"#,
        )
        .unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, root.join("escape.xsl")).unwrap();

        let abs_secret = secret.to_string_lossy().replace('\\', "/");
        let cases = vec![
            ("include_traversal", "<xsl:include href=\"../secret.xsl\"/>".to_string()),
            ("import_traversal", "<xsl:import href=\"../secret.xsl\"/>".to_string()),
            ("include_abs", format!("<xsl:include href=\"{abs_secret}\"/>")),
            ("include_file_uri", format!("<xsl:include href=\"file://{abs_secret}\"/>")),
            #[cfg(unix)]
            ("include_symlink", "<xsl:include href=\"escape.xsl\"/>".to_string()),
            (
                "document_traversal",
                "<xsl:template match=\"/\"><x><xsl:value-of select=\"document(\\'../secret.xsl\\')\"/></x></xsl:template>"
                    .to_string(),
            ),
        ];

        for (label, snippet) in cases {
            let mut iso = isolate();
            iso.sandbox.allowed_roots = vec![root.clone()];
            iso.cwd = root.clone();
            let code = format!(
                r#"<?php
                $xml = new DOMDocument();
                $xml->loadXML('<root/>');
                $xsl = new DOMDocument();
                $xsl->loadXML('<?xml version="1.0"?><xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">{snippet}</xsl:stylesheet>');
                $proc = new XSLTProcessor();
                $proc->importStylesheet($xsl);
                $res = $proc->transformToXml($xml);
                echo $res === false ? 'BLOCKED' : $res;
                "#
            );
            let outcome = iso.execute_source(&code, None);
            let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
            assert!(outcome.fatal.is_none(), "{label}: unexpected fatal");
            assert_eq!(out, "BLOCKED", "{label}: expected BLOCKED, got {out}");
            assert!(!out.contains("TOP_SECRET_VALUE"), "{label}: leaked secret!");
        }
    }

    #[test]
    fn xslt_sandbox_blocks_network_uris_when_allow_network_false() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("docroot");
        std::fs::create_dir_all(&root).unwrap();

        let cases = [
            (
                "include_http",
                "<xsl:include href=\"http://127.0.0.1:9/evil.xsl\"/>",
            ),
            (
                "import_https",
                "<xsl:import href=\"https://127.0.0.1:9/evil.xsl\"/>",
            ),
            (
                "document_http",
                "<xsl:template match=\"/\"><x><xsl:value-of select=\"document(\\'http://127.0.0.1:9/evil.xml\\')\"/></x></xsl:template>",
            ),
        ];

        for (label, snippet) in cases {
            let mut iso = isolate();
            iso.sandbox.allowed_roots = vec![root.clone()];
            iso.sandbox.allow_network = false;
            iso.cwd = root.clone();
            let code = format!(
                r#"<?php
                $xml = new DOMDocument();
                $xml->loadXML('<root/>');
                $xsl = new DOMDocument();
                $xsl->loadXML('<?xml version="1.0"?><xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">{snippet}</xsl:stylesheet>');
                $proc = new XSLTProcessor();
                $proc->importStylesheet($xsl);
                $res = $proc->transformToXml($xml);
                echo $res === false ? 'BLOCKED' : $res;
                "#
            );
            let outcome = iso.execute_source(&code, None);
            let out = String::from_utf8_lossy(&iso.take_output()).into_owned();
            assert!(outcome.fatal.is_none(), "{label}: unexpected fatal");
            assert_eq!(out, "BLOCKED", "{label}: expected BLOCKED, got {out}");
        }
    }

    #[test]
    fn xslt_html_output_uses_html5_non_void_closing_tags() {
        let out = run_php(
            r#"<?php
            $xml = new DOMDocument();
            $xml->loadXML('<doc><title>Hello</title></doc>');

            $xslFull = new DOMDocument();
            $xslFull->loadXML('<?xml version="1.0"?>
            <xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
              <xsl:output method="html"/>
              <xsl:template match="/doc">
                <html lang="en">
                  <head>
                    <meta charset="utf-8"/>
                    <script src="/app.js" defer="defer"></script>
                  </head>
                  <body>
                    <div class="empty"></div>
                    <p><xsl:value-of select="title"/></p>
                  </body>
                </html>
              </xsl:template>
            </xsl:stylesheet>');

            $proc = new XSLTProcessor();
            $proc->importStylesheet($xslFull);
            $fullHtml = $proc->transformToXml($xml);
            echo (str_starts_with($fullHtml, '<!DOCTYPE html>') ? 'dt=1' : 'dt=0') . '|';
            echo (str_contains($fullHtml, '<script src="/app.js" defer></script>') ? 'script=1' : 'script=0') . '|';
            echo (str_contains($fullHtml, '<div class="empty"></div>') ? 'div=1' : 'div=0') . '|';
            echo (str_contains($fullHtml, '<meta charset="utf-8">') ? 'meta=1' : 'meta=0') . '|';

            $xslFrag = new DOMDocument();
            $xslFrag->loadXML('<?xml version="1.0"?>
            <xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
              <xsl:output method="html"/>
              <xsl:template match="/doc"><p>Hi</p></xsl:template>
            </xsl:stylesheet>');
            $procFrag = new XSLTProcessor();
            $procFrag->importStylesheet($xslFrag);
            $fragHtml = $procFrag->transformToXml($xml);
            echo (!str_contains($fragHtml, '<!DOCTYPE') ? 'frag=1' : 'frag=0');
            "#,
        );
        assert_eq!(out, "dt=1|script=1|div=1|meta=1|frag=1");
    }

    #[test]
    fn xslt_preserves_mixed_content_text_order_and_spaces() {
        let out = run_php(
            r#"<?php
            $xml = new DOMDocument();
            $xml->loadXML('<doc version="1.0.0-dev" repo="https://example.com" home="https://home.example"/>');

            $xsl = new DOMDocument();
            $xsl->loadXML('<?xml version="1.0"?>
            <xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" expand-text="yes">
              <xsl:output method="html"/>
              <xsl:template match="/doc">
                <footer><p>Built on <a href="{@repo}">Xao</a> ({@version}) + PHC · <a href="{@home}">xao.ndx.au</a> · Active theme: <strong>Atlas</strong></p></footer>
              </xsl:template>
            </xsl:stylesheet>');

            $proc = new XSLTProcessor();
            $proc->importStylesheet($xsl);
            echo trim($proc->transformToXml($xml));
            "#,
        );
        assert_eq!(
            out,
            r#"<footer><p>Built on <a href="https://example.com">Xao</a> (1.0.0-dev) + PHC · <a href="https://home.example">xao.ndx.au</a> · Active theme: <strong>Atlas</strong></p></footer>"#
        );
    }
}
