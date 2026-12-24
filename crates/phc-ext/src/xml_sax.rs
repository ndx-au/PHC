//! PHP XMLParser / SAX API (extension `xml`), backed by bounded quick-xml parsing.
//!
//! Advertising `extension_loaded('xml')` requires these functions to work. External
//! entities, oversized documents and unbounded nesting are rejected with hard budgets
//! even when a caller sets `XML_OPTION_PARSE_HUGE`.

use crate::{NativeResult, arg_int, arg_str, arr_val, str_val};
use indexmap::IndexMap;
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::any::Any;

const MAX_SAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAX_EVENTS: usize = 65536;
const MAX_SAX_DEPTH: usize = 128;

const XML_ERROR_NONE: i64 = 0;
const XML_ERROR_NO_MEMORY: i64 = 1;
const XML_ERROR_SYNTAX: i64 = 2;
const XML_ERROR_NO_ELEMENTS: i64 = 3;
const XML_ERROR_INVALID_TOKEN: i64 = 4;
const XML_ERROR_TAG_MISMATCH: i64 = 7;
const XML_ERROR_DUPLICATE_ATTRIBUTE: i64 = 8;
const XML_ERROR_JUNK_AFTER_DOC_ELEMENT: i64 = 9;
const XML_ERROR_UNDEFINED_ENTITY: i64 = 11;
const XML_ERROR_MISPLACED_XML_PI: i64 = 17;

const XML_OPTION_CASE_FOLDING: i64 = 1;
const XML_OPTION_TARGET_ENCODING: i64 = 2;
const XML_OPTION_SKIP_TAGSTART: i64 = 3;
const XML_OPTION_SKIP_WHITE: i64 = 4;
const XML_OPTION_PARSE_HUGE: i64 = 5;

#[derive(Clone)]
struct XmlParserState {
    encoding: String,
    ns_sep: Option<String>,
    case_folding: bool,
    skip_tagstart: i64,
    skip_white: bool,
    /// Accepted for API compatibility; hard budgets still apply.
    parse_huge: bool,
    error_code: i64,
    line: i64,
    column: i64,
    byte_index: i64,
    buffer: Vec<u8>,
    start_element: Option<PhpValue>,
    end_element: Option<PhpValue>,
    character_data: Option<PhpValue>,
    default_handler: Option<PhpValue>,
    pi_handler: Option<PhpValue>,
    object: Option<ObjectId>,
    finished: bool,
}

impl Default for XmlParserState {
    fn default() -> Self {
        Self {
            encoding: "UTF-8".into(),
            ns_sep: None,
            case_folding: true,
            skip_tagstart: 0,
            skip_white: false,
            parse_huge: false,
            error_code: XML_ERROR_NONE,
            line: 1,
            column: 1,
            byte_index: 0,
            buffer: Vec::new(),
            start_element: None,
            end_element: None,
            character_data: None,
            default_handler: None,
            pi_handler: None,
            object: None,
            finished: false,
        }
    }
}

impl PhpResource for XmlParserState {
    fn estimated_bytes(&self) -> usize {
        self.buffer.len()
            + self.encoding.len()
            + self.ns_sep.as_ref().map(String::len).unwrap_or(0)
            + 256
    }
    fn resource_type(&self) -> &'static str {
        "xml-parser"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_class(ClassDef::new("XMLParser"));
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("xml_parser_create", xml_parser_create),
        ("xml_parser_create_ns", xml_parser_create_ns),
        ("xml_parser_free", xml_parser_free),
        ("xml_parser_set_option", xml_parser_set_option),
        ("xml_parser_get_option", xml_parser_get_option),
        ("xml_set_object", xml_set_object),
        ("xml_set_element_handler", xml_set_element_handler),
        (
            "xml_set_character_data_handler",
            xml_set_character_data_handler,
        ),
        (
            "xml_set_processing_instruction_handler",
            xml_set_processing_instruction_handler,
        ),
        ("xml_set_default_handler", xml_set_default_handler),
        ("xml_set_unparsed_entity_decl_handler", xml_set_noop_handler),
        ("xml_set_notation_decl_handler", xml_set_noop_handler),
        ("xml_set_external_entity_ref_handler", xml_set_noop_handler),
        ("xml_set_start_namespace_decl_handler", xml_set_noop_handler),
        ("xml_set_end_namespace_decl_handler", xml_set_noop_handler),
        ("xml_parse", xml_parse),
        ("xml_parse_into_struct", xml_parse_into_struct),
        ("xml_get_error_code", xml_get_error_code),
        ("xml_error_string", xml_error_string),
        ("xml_get_current_line_number", xml_get_current_line_number),
        (
            "xml_get_current_column_number",
            xml_get_current_column_number,
        ),
        ("xml_get_current_byte_index", xml_get_current_byte_index),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }
    for (name, value) in [
        ("XML_ERROR_NONE", XML_ERROR_NONE),
        ("XML_ERROR_NO_MEMORY", XML_ERROR_NO_MEMORY),
        ("XML_ERROR_SYNTAX", XML_ERROR_SYNTAX),
        ("XML_ERROR_NO_ELEMENTS", XML_ERROR_NO_ELEMENTS),
        ("XML_ERROR_INVALID_TOKEN", XML_ERROR_INVALID_TOKEN),
        ("XML_ERROR_UNCLOSED_TOKEN", 5),
        ("XML_ERROR_PARTIAL_CHAR", 6),
        ("XML_ERROR_TAG_MISMATCH", XML_ERROR_TAG_MISMATCH),
        (
            "XML_ERROR_DUPLICATE_ATTRIBUTE",
            XML_ERROR_DUPLICATE_ATTRIBUTE,
        ),
        (
            "XML_ERROR_JUNK_AFTER_DOC_ELEMENT",
            XML_ERROR_JUNK_AFTER_DOC_ELEMENT,
        ),
        ("XML_ERROR_PARAM_ENTITY_REF", 10),
        ("XML_ERROR_UNDEFINED_ENTITY", XML_ERROR_UNDEFINED_ENTITY),
        ("XML_ERROR_RECURSIVE_ENTITY_REF", 12),
        ("XML_ERROR_ASYNC_ENTITY", 13),
        ("XML_ERROR_BAD_CHAR_REF", 14),
        ("XML_ERROR_BINARY_ENTITY_REF", 15),
        ("XML_ERROR_ATTRIBUTE_EXTERNAL_ENTITY_REF", 16),
        ("XML_ERROR_MISPLACED_XML_PI", XML_ERROR_MISPLACED_XML_PI),
        ("XML_ERROR_UNKNOWN_ENCODING", 18),
        ("XML_ERROR_INCORRECT_ENCODING", 19),
        ("XML_ERROR_UNCLOSED_CDATA_SECTION", 20),
        ("XML_ERROR_EXTERNAL_ENTITY_HANDLING", 21),
        ("XML_OPTION_CASE_FOLDING", XML_OPTION_CASE_FOLDING),
        ("XML_OPTION_TARGET_ENCODING", XML_OPTION_TARGET_ENCODING),
        ("XML_OPTION_SKIP_TAGSTART", XML_OPTION_SKIP_TAGSTART),
        ("XML_OPTION_SKIP_WHITE", XML_OPTION_SKIP_WHITE),
        ("XML_OPTION_PARSE_HUGE", XML_OPTION_PARSE_HUGE),
    ] {
        reg.register_constant(name, PhpValue::Int(value));
    }
    reg.register_constant("XML_SAX_IMPL", str_val("phc-quick-xml"));
}

fn parser_id(iso: &RequestIsolate, ctx: &CallContext) -> Option<ObjectId> {
    match ctx.arg(0)? {
        PhpValue::Object(id) => {
            let class = iso.arena.get(*id)?.class_name.to_ascii_lowercase();
            (class == "xmlparser").then_some(*id)
        }
        _ => None,
    }
}

fn parser_state(iso: &RequestIsolate, id: ObjectId) -> Option<&XmlParserState> {
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast::<XmlParserState>(rid)
}

fn parser_state_mut(iso: &mut RequestIsolate, id: ObjectId) -> Option<&mut XmlParserState> {
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<XmlParserState>(rid)
}

fn create_parser(
    iso: &mut RequestIsolate,
    encoding: String,
    ns_sep: Option<String>,
) -> NativeResult {
    iso.reserve_native(256)?;
    let id = iso.create_object("xmlparser")?;
    let rid = iso.resources.insert(XmlParserState {
        encoding: if encoding.is_empty() {
            "UTF-8".into()
        } else {
            encoding
        },
        ns_sep,
        ..Default::default()
    });
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Object(id))
}

fn xml_parser_create(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let encoding = match ctx.arg(0) {
        None | Some(PhpValue::Null) => "UTF-8".into(),
        Some(_) => arg_str(iso, ctx, 0)?,
    };
    create_parser(iso, encoding, None)
}

fn xml_parser_create_ns(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let encoding = match ctx.arg(0) {
        None | Some(PhpValue::Null) => "UTF-8".into(),
        Some(_) => arg_str(iso, ctx, 0)?,
    };
    let sep = match ctx.arg(1) {
        None | Some(PhpValue::Null) => ":".into(),
        Some(_) => arg_str(iso, ctx, 1)?,
    };
    create_parser(iso, encoding, Some(sep))
}

fn xml_parser_free(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    if let Some(o) = iso.arena.get_mut(id)
        && let Some(rid) = o.set_native_resource(None)
    {
        iso.resources.remove(rid);
        return Ok(PhpValue::Bool(true));
    }
    Ok(PhpValue::Bool(false))
}

fn xml_parser_set_option(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let opt = arg_int(ctx, 1, 0);
    let value = ctx.arg_or_null(2);
    let Some(st) = parser_state_mut(iso, id) else {
        return Ok(PhpValue::Bool(false));
    };
    match opt {
        XML_OPTION_CASE_FOLDING => st.case_folding = value.is_truthy(),
        XML_OPTION_TARGET_ENCODING => st.encoding = value.to_php_string(),
        XML_OPTION_SKIP_TAGSTART => st.skip_tagstart = value.to_int().max(0),
        XML_OPTION_SKIP_WHITE => st.skip_white = value.is_truthy(),
        XML_OPTION_PARSE_HUGE => st.parse_huge = value.is_truthy(),
        _ => return Ok(PhpValue::Bool(false)),
    }
    Ok(PhpValue::Bool(true))
}

fn xml_parser_get_option(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let opt = arg_int(ctx, 1, 0);
    let Some(st) = parser_state(iso, id) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(match opt {
        XML_OPTION_CASE_FOLDING => PhpValue::Bool(st.case_folding),
        XML_OPTION_TARGET_ENCODING => str_val(&st.encoding),
        XML_OPTION_SKIP_TAGSTART => PhpValue::Int(st.skip_tagstart),
        XML_OPTION_SKIP_WHITE => PhpValue::Bool(st.skip_white),
        XML_OPTION_PARSE_HUGE => PhpValue::Bool(st.parse_huge),
        _ => PhpValue::Bool(false),
    })
}

fn xml_set_object(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let PhpValue::Object(oid) = ctx.arg_or_null(1) else {
        return Ok(PhpValue::Bool(false));
    };
    if let Some(st) = parser_state_mut(iso, id) {
        st.object = Some(oid);
        return Ok(PhpValue::Bool(true));
    }
    Ok(PhpValue::Bool(false))
}

fn store_handler(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
    which: fn(&mut XmlParserState) -> &mut Option<PhpValue>,
) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let cb = ctx.arg_or_null(1);
    let handler = if matches!(cb, PhpValue::Null) {
        None
    } else {
        Some(cb)
    };
    if let Some(st) = parser_state_mut(iso, id) {
        *which(st) = handler;
        return Ok(PhpValue::Bool(true));
    }
    Ok(PhpValue::Bool(false))
}

fn xml_set_element_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let start = ctx.arg_or_null(1);
    let end = ctx.arg_or_null(2);
    let Some(st) = parser_state_mut(iso, id) else {
        return Ok(PhpValue::Bool(false));
    };
    st.start_element = (!matches!(start, PhpValue::Null)).then_some(start);
    st.end_element = (!matches!(end, PhpValue::Null)).then_some(end);
    Ok(PhpValue::Bool(true))
}

fn xml_set_character_data_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    store_handler(iso, ctx, |st| &mut st.character_data)
}

fn xml_set_processing_instruction_handler(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
) -> NativeResult {
    store_handler(iso, ctx, |st| &mut st.pi_handler)
}

fn xml_set_default_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    store_handler(iso, ctx, |st| &mut st.default_handler)
}

fn xml_set_noop_handler(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(_) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Bool(true))
}

fn fold_name(name: &str, case_folding: bool) -> String {
    if case_folding {
        name.to_ascii_uppercase()
    } else {
        name.to_string()
    }
}

fn apply_skip_tagstart(name: &str, skip: i64) -> String {
    if skip <= 0 {
        return name.to_string();
    }
    let skip = skip as usize;
    if name.len() <= skip {
        String::new()
    } else {
        name[skip..].to_string()
    }
}

fn display_tag(name: &str, case_folding: bool, skip: i64) -> String {
    apply_skip_tagstart(&fold_name(name, case_folding), skip)
}

fn attrs_to_php(attrs: &IndexMap<String, String>, case_folding: bool) -> PhpValue {
    let mut out = PhpArray::new();
    for (k, v) in attrs {
        out.insert(
            ArrayKey::from(fold_name(k, case_folding)),
            PhpValue::from_string(v),
        );
    }
    arr_val(out)
}

fn resolve_callable(_iso: &RequestIsolate, st: &XmlParserState, cb: &PhpValue) -> PhpValue {
    if let (Some(oid), PhpValue::String(name)) = (st.object, cb) {
        let mut pair = PhpArray::new();
        pair.push(PhpValue::Object(oid));
        pair.push(PhpValue::String(name.clone()));
        return arr_val(pair);
    }
    cb.clone()
}

fn bump_position(st: &mut XmlParserState, chunk: &str) {
    for ch in chunk.chars() {
        st.byte_index += ch.len_utf8() as i64;
        if ch == '\n' {
            st.line += 1;
            st.column = 1;
        } else {
            st.column += 1;
        }
    }
}

fn reject_external_dtd(data: &str) -> Option<i64> {
    let lower = data.to_ascii_lowercase();
    if lower.contains("<!entity") && (lower.contains("system") || lower.contains("public")) {
        return Some(XML_ERROR_SYNTAX);
    }
    if lower.contains("<!doctype") && lower.contains("system") {
        return Some(XML_ERROR_SYNTAX);
    }
    None
}

#[derive(Clone)]
enum SaxEvent {
    Start {
        name: String,
        attrs: IndexMap<String, String>,
        empty: bool,
    },
    End {
        name: String,
    },
    Text(String),
    Pi {
        target: String,
        data: String,
    },
}

fn expand_ns_name(name: &str, ns_map: &IndexMap<String, String>, sep: &str) -> String {
    if let Some((prefix, local)) = name.split_once(':') {
        if let Some(uri) = ns_map.get(prefix) {
            return format!("{uri}{sep}{local}");
        }
    } else if let Some(uri) = ns_map.get("")
        && !uri.is_empty()
    {
        return format!("{uri}{sep}{name}");
    }
    name.to_string()
}

fn start_payload(
    e: &quick_xml::events::BytesStart<'_>,
    ns_sep: Option<&str>,
    ns_stack: &mut Vec<IndexMap<String, String>>,
) -> Result<(String, IndexMap<String, String>), i64> {
    let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = IndexMap::new();
    let mut ns_map = ns_stack.last().cloned().unwrap_or_default();
    for a in e.attributes() {
        let a = a.map_err(|_| XML_ERROR_SYNTAX)?;
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let value = a
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|_| XML_ERROR_UNDEFINED_ENTITY)?
            .into_owned();
        if key == "xmlns" {
            ns_map.insert(String::new(), value.clone());
        } else if let Some(prefix) = key.strip_prefix("xmlns:") {
            ns_map.insert(prefix.to_string(), value.clone());
        }
        if attrs.insert(key, value).is_some() {
            return Err(XML_ERROR_DUPLICATE_ATTRIBUTE);
        }
    }
    ns_stack.push(ns_map.clone());
    let name = if let Some(sep) = ns_sep {
        expand_ns_name(&raw_name, &ns_map, sep)
    } else {
        raw_name
    };
    Ok((name, attrs))
}

struct ParseOutcome {
    events: Vec<SaxEvent>,
    error: Option<i64>,
}

fn parse_events(data: &str, ns_sep: Option<&str>) -> ParseOutcome {
    if data.len() > MAX_SAX_BYTES {
        return ParseOutcome {
            events: Vec::new(),
            error: Some(XML_ERROR_NO_MEMORY),
        };
    }
    if let Some(code) = reject_external_dtd(data) {
        return ParseOutcome {
            events: Vec::new(),
            error: Some(code),
        };
    }

    let mut reader = Reader::from_str(data);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut events = Vec::new();
    let mut depth = 0usize;
    let mut ns_stack: Vec<IndexMap<String, String>> = vec![IndexMap::new()];
    let mut open_tags: Vec<String> = Vec::new();
    let mut root_closed = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if root_closed {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_JUNK_AFTER_DOC_ELEMENT),
                    };
                }
                if events.len() >= MAX_SAX_EVENTS || depth >= MAX_SAX_DEPTH {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_NO_MEMORY),
                    };
                }
                match start_payload(&e, ns_sep, &mut ns_stack) {
                    Ok((name, attrs)) => {
                        open_tags.push(name.clone());
                        depth += 1;
                        events.push(SaxEvent::Start {
                            name,
                            attrs,
                            empty: false,
                        });
                    }
                    Err(code) => {
                        return ParseOutcome {
                            events,
                            error: Some(code),
                        };
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if root_closed {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_JUNK_AFTER_DOC_ELEMENT),
                    };
                }
                if events.len() >= MAX_SAX_EVENTS || depth >= MAX_SAX_DEPTH {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_NO_MEMORY),
                    };
                }
                match start_payload(&e, ns_sep, &mut ns_stack) {
                    Ok((name, attrs)) => {
                        events.push(SaxEvent::Start {
                            name,
                            attrs,
                            empty: true,
                        });
                        ns_stack.pop();
                        if depth == 0 {
                            root_closed = true;
                        }
                    }
                    Err(code) => {
                        return ParseOutcome {
                            events,
                            error: Some(code),
                        };
                    }
                }
            }
            Ok(Event::End(e)) => {
                let raw = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let Some(expected) = open_tags.pop() else {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_TAG_MISMATCH),
                    };
                };
                let name = if let Some(sep) = ns_sep {
                    let ns_map = ns_stack.last().cloned().unwrap_or_default();
                    expand_ns_name(&raw, &ns_map, sep)
                } else {
                    raw
                };
                if name != expected
                    && name.rsplit([':', ' ']).next() != expected.rsplit([':', ' ']).next()
                {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_TAG_MISMATCH),
                    };
                }
                ns_stack.pop();
                depth = depth.saturating_sub(1);
                events.push(SaxEvent::End { name: expected });
                if depth == 0 {
                    root_closed = true;
                }
            }
            Ok(Event::Text(t)) => match t.decode() {
                Ok(text) => {
                    if !text.is_empty() {
                        if events.len() >= MAX_SAX_EVENTS {
                            return ParseOutcome {
                                events,
                                error: Some(XML_ERROR_NO_MEMORY),
                            };
                        }
                        events.push(SaxEvent::Text(text.into_owned()));
                    }
                }
                Err(_) => {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_UNDEFINED_ENTITY),
                    };
                }
            },
            Ok(Event::GeneralRef(r)) => {
                if events.len() >= MAX_SAX_EVENTS {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_NO_MEMORY),
                    };
                }
                let text = if let Ok(Some(c)) = r.resolve_char_ref() {
                    c.to_string()
                } else {
                    match r.decode() {
                        Ok(name) => match quick_xml::escape::resolve_predefined_entity(&name) {
                            Some(expanded) => expanded.to_string(),
                            None => {
                                return ParseOutcome {
                                    events,
                                    error: Some(XML_ERROR_UNDEFINED_ENTITY),
                                };
                            }
                        },
                        Err(_) => {
                            return ParseOutcome {
                                events,
                                error: Some(XML_ERROR_UNDEFINED_ENTITY),
                            };
                        }
                    }
                };
                events.push(SaxEvent::Text(text));
            }
            Ok(Event::CData(t)) => {
                if events.len() >= MAX_SAX_EVENTS {
                    return ParseOutcome {
                        events,
                        error: Some(XML_ERROR_NO_MEMORY),
                    };
                }
                events.push(SaxEvent::Text(
                    String::from_utf8_lossy(&t.into_inner()).into_owned(),
                ));
            }
            Ok(Event::PI(pi)) => {
                let target = String::from_utf8_lossy(pi.target()).into_owned();
                let content = String::from_utf8_lossy(&pi).into_owned();
                let data = content
                    .strip_prefix(&target)
                    .unwrap_or("")
                    .trim_start()
                    .to_string();
                events.push(SaxEvent::Pi { target, data });
            }
            Ok(Event::DocType(_)) | Ok(Event::Comment(_)) | Ok(Event::Decl(_)) => {}
            Ok(Event::Eof) => break,
            Err(_) => {
                return ParseOutcome {
                    events,
                    error: Some(XML_ERROR_SYNTAX),
                };
            }
        }
        buf.clear();
    }

    if !open_tags.is_empty() {
        return ParseOutcome {
            events,
            error: Some(XML_ERROR_SYNTAX),
        };
    }
    ParseOutcome {
        events,
        error: None,
    }
}

fn run_handlers(
    iso: &mut RequestIsolate,
    parser: ObjectId,
    events: &[SaxEvent],
) -> Result<(), VmSignal> {
    for event in events {
        iso.check_native_budget()?;
        let (start_cb, end_cb, text_cb, pi_cb, default_cb, case_folding, skip) = {
            let Some(st) = parser_state(iso, parser) else {
                return Ok(());
            };
            (
                st.start_element.clone(),
                st.end_element.clone(),
                st.character_data.clone(),
                st.pi_handler.clone(),
                st.default_handler.clone(),
                st.case_folding,
                st.skip_tagstart,
            )
        };
        match event {
            SaxEvent::Start { name, attrs, empty } => {
                let display = display_tag(name, case_folding, skip);
                if let Some(cb) = start_cb.as_ref() {
                    let callable = parser_state(iso, parser)
                        .map(|s| resolve_callable(iso, s, cb))
                        .unwrap_or_else(|| cb.clone());
                    iso.call_callable(
                        &callable,
                        vec![
                            PhpValue::Object(parser),
                            PhpValue::from_string(&display),
                            attrs_to_php(attrs, case_folding),
                        ],
                    )?;
                }
                if *empty && let Some(cb) = end_cb.as_ref() {
                    let callable = parser_state(iso, parser)
                        .map(|s| resolve_callable(iso, s, cb))
                        .unwrap_or_else(|| cb.clone());
                    iso.call_callable(
                        &callable,
                        vec![PhpValue::Object(parser), PhpValue::from_string(&display)],
                    )?;
                }
            }
            SaxEvent::End { name } => {
                let display = display_tag(name, case_folding, skip);
                if let Some(cb) = end_cb.as_ref() {
                    let callable = parser_state(iso, parser)
                        .map(|s| resolve_callable(iso, s, cb))
                        .unwrap_or_else(|| cb.clone());
                    iso.call_callable(
                        &callable,
                        vec![PhpValue::Object(parser), PhpValue::from_string(&display)],
                    )?;
                }
            }
            SaxEvent::Text(text) => {
                let cb = text_cb.as_ref().or(default_cb.as_ref());
                if let Some(cb) = cb {
                    let callable = parser_state(iso, parser)
                        .map(|s| resolve_callable(iso, s, cb))
                        .unwrap_or_else(|| cb.clone());
                    iso.call_callable(
                        &callable,
                        vec![PhpValue::Object(parser), PhpValue::from_string(text)],
                    )?;
                }
            }
            SaxEvent::Pi { target, data } => {
                if let Some(cb) = pi_cb.as_ref() {
                    let callable = parser_state(iso, parser)
                        .map(|s| resolve_callable(iso, s, cb))
                        .unwrap_or_else(|| cb.clone());
                    iso.call_callable(
                        &callable,
                        vec![
                            PhpValue::Object(parser),
                            PhpValue::from_string(target),
                            PhpValue::from_string(data),
                        ],
                    )?;
                }
            }
        }
        if let Some(st) = parser_state_mut(iso, parser) {
            match event {
                SaxEvent::Text(t) => bump_position(st, t),
                SaxEvent::Start { name, .. } | SaxEvent::End { name } => bump_position(st, name),
                SaxEvent::Pi { target, data } => {
                    bump_position(st, target);
                    bump_position(st, data);
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
struct StructFrame {
    tag: String,
    level: i64,
    attrs: IndexMap<String, String>,
    value: String,
    had_child: bool,
    row_index: usize,
}

fn into_struct(
    events: &[SaxEvent],
    case_folding: bool,
    skip_white: bool,
    skip_tagstart: i64,
) -> (PhpArray, PhpArray) {
    let mut values = PhpArray::new();
    let mut index: IndexMap<String, Vec<i64>> = IndexMap::new();
    let mut stack: Vec<StructFrame> = Vec::new();
    let mut rows: Vec<PhpArray> = Vec::new();

    let push_index = |index: &mut IndexMap<String, Vec<i64>>, tag: &str, idx: i64| {
        index.entry(tag.to_string()).or_default().push(idx);
    };

    for event in events {
        match event {
            SaxEvent::Start { name, attrs, empty } => {
                let tag = display_tag(name, case_folding, skip_tagstart);
                let level = stack.len() as i64 + 1;
                if let Some(parent) = stack.last_mut() {
                    parent.had_child = true;
                }
                if *empty {
                    let mut row = PhpArray::new();
                    row.insert(ArrayKey::from("tag"), PhpValue::from_string(&tag));
                    row.insert(ArrayKey::from("type"), PhpValue::from_string("complete"));
                    row.insert(ArrayKey::from("level"), PhpValue::Int(level));
                    if !attrs.is_empty() {
                        row.insert(
                            ArrayKey::from("attributes"),
                            attrs_to_php(attrs, case_folding),
                        );
                    }
                    let idx = rows.len() as i64;
                    rows.push(row);
                    push_index(&mut index, &tag, idx);
                } else {
                    let mut row = PhpArray::new();
                    row.insert(ArrayKey::from("tag"), PhpValue::from_string(&tag));
                    row.insert(ArrayKey::from("type"), PhpValue::from_string("open"));
                    row.insert(ArrayKey::from("level"), PhpValue::Int(level));
                    if !attrs.is_empty() {
                        row.insert(
                            ArrayKey::from("attributes"),
                            attrs_to_php(attrs, case_folding),
                        );
                    }
                    let row_index = rows.len();
                    rows.push(row);
                    push_index(&mut index, &tag, row_index as i64);
                    stack.push(StructFrame {
                        tag,
                        level,
                        attrs: attrs.clone(),
                        value: String::new(),
                        had_child: false,
                        row_index,
                    });
                }
            }
            SaxEvent::End { name } => {
                let tag = display_tag(name, case_folding, skip_tagstart);
                let Some(frame) = stack.pop() else {
                    continue;
                };
                if !frame.had_child {
                    // Collapse open+text+close into a complete row.
                    let mut row = PhpArray::new();
                    row.insert(ArrayKey::from("tag"), PhpValue::from_string(&frame.tag));
                    row.insert(ArrayKey::from("type"), PhpValue::from_string("complete"));
                    row.insert(ArrayKey::from("level"), PhpValue::Int(frame.level));
                    if !frame.attrs.is_empty() {
                        row.insert(
                            ArrayKey::from("attributes"),
                            attrs_to_php(&frame.attrs, case_folding),
                        );
                    }
                    if !frame.value.is_empty() {
                        row.insert(ArrayKey::from("value"), PhpValue::from_string(&frame.value));
                    }
                    rows[frame.row_index] = row;
                } else {
                    if !frame.value.is_empty() {
                        // Text before first child stays on the open row.
                        rows[frame.row_index]
                            .insert(ArrayKey::from("value"), PhpValue::from_string(&frame.value));
                    }
                    let mut close = PhpArray::new();
                    close.insert(ArrayKey::from("tag"), PhpValue::from_string(&tag));
                    close.insert(ArrayKey::from("type"), PhpValue::from_string("close"));
                    close.insert(ArrayKey::from("level"), PhpValue::Int(frame.level));
                    let idx = rows.len() as i64;
                    rows.push(close);
                    push_index(&mut index, &tag, idx);
                }
            }
            SaxEvent::Text(text) => {
                if skip_white && text.chars().all(|c| c.is_whitespace()) {
                    continue;
                }
                if let Some(frame) = stack.last_mut() {
                    if frame.had_child {
                        let mut row = PhpArray::new();
                        row.insert(ArrayKey::from("tag"), PhpValue::from_string(&frame.tag));
                        row.insert(ArrayKey::from("value"), PhpValue::from_string(text));
                        row.insert(ArrayKey::from("type"), PhpValue::from_string("cdata"));
                        row.insert(ArrayKey::from("level"), PhpValue::Int(frame.level));
                        let idx = rows.len() as i64;
                        rows.push(row);
                        push_index(&mut index, &frame.tag, idx);
                    } else {
                        frame.value.push_str(text);
                    }
                }
            }
            SaxEvent::Pi { .. } => {}
        }
    }

    for row in rows {
        values.push(arr_val(row));
    }
    let mut index_arr = PhpArray::new();
    for (tag, idxs) in index {
        let mut list = PhpArray::new();
        for idx in idxs {
            list.push(PhpValue::Int(idx));
        }
        index_arr.insert(ArrayKey::from(tag), arr_val(list));
    }
    (values, index_arr)
}

fn xml_parse(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let data = arg_str(iso, ctx, 1)?;
    let is_final = match ctx.arg(2) {
        None => true,
        Some(v) => v.is_truthy(),
    };
    iso.reserve_native(data.len().saturating_mul(2))?;
    {
        let Some(st) = parser_state_mut(iso, id) else {
            return Ok(PhpValue::Bool(false));
        };
        if st.finished {
            st.error_code = XML_ERROR_NO_ELEMENTS;
            return Ok(PhpValue::Int(0));
        }
        if st.buffer.len().saturating_add(data.len()) > MAX_SAX_BYTES {
            st.error_code = XML_ERROR_NO_MEMORY;
            return Ok(PhpValue::Int(0));
        }
        st.buffer.extend_from_slice(data.as_bytes());
        if !is_final {
            return Ok(PhpValue::Int(1));
        }
        st.finished = true;
    }
    let (payload, ns_sep) = {
        let Some(st) = parser_state(iso, id) else {
            return Ok(PhpValue::Bool(false));
        };
        (
            String::from_utf8_lossy(&st.buffer).into_owned(),
            st.ns_sep.clone(),
        )
    };
    let outcome = parse_events(&payload, ns_sep.as_deref());
    if outcome.error.is_none()
        && !outcome
            .events
            .iter()
            .any(|e| matches!(e, SaxEvent::Start { .. }))
    {
        if let Some(st) = parser_state_mut(iso, id) {
            st.error_code = XML_ERROR_NO_ELEMENTS;
        }
        return Ok(PhpValue::Int(0));
    }
    run_handlers(iso, id, &outcome.events)?;
    if let Some(code) = outcome.error {
        if let Some(st) = parser_state_mut(iso, id) {
            st.error_code = code;
        }
        Ok(PhpValue::Int(0))
    } else {
        if let Some(st) = parser_state_mut(iso, id) {
            st.error_code = XML_ERROR_NONE;
        }
        Ok(PhpValue::Int(1))
    }
}

fn xml_parse_into_struct(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    let data = arg_str(iso, ctx, 1)?;
    iso.reserve_native(data.len().saturating_mul(2))?;
    let (case_folding, skip_white, skip_tagstart, ns_sep) = {
        let Some(st) = parser_state(iso, id) else {
            return Ok(PhpValue::Bool(false));
        };
        (
            st.case_folding,
            st.skip_white,
            st.skip_tagstart,
            st.ns_sep.clone(),
        )
    };
    let outcome = parse_events(&data, ns_sep.as_deref());
    let (values, index) = into_struct(&outcome.events, case_folding, skip_white, skip_tagstart);
    ctx.set_out_arg(2, arr_val(values));
    if ctx.len() >= 4 {
        ctx.set_out_arg(3, arr_val(index));
    }
    if let Some(st) = parser_state_mut(iso, id) {
        st.finished = true;
        st.error_code = outcome.error.unwrap_or(XML_ERROR_NONE);
    }
    Ok(PhpValue::Int(if outcome.error.is_some() { 0 } else { 1 }))
}

fn xml_get_error_code(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Int(
        parser_state(iso, id).map(|s| s.error_code).unwrap_or(0),
    ))
}

fn xml_error_string(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let code = arg_int(ctx, 0, 0);
    Ok(match code {
        XML_ERROR_NONE => PhpValue::Null,
        XML_ERROR_NO_MEMORY => str_val("No memory"),
        XML_ERROR_SYNTAX => str_val("syntax error"),
        XML_ERROR_NO_ELEMENTS => str_val("no element found"),
        XML_ERROR_INVALID_TOKEN => str_val("Invalid document end"),
        5 => str_val("Invalid character"),
        6 => str_val("partial character"),
        XML_ERROR_TAG_MISMATCH => str_val("Mismatched tag"),
        XML_ERROR_DUPLICATE_ATTRIBUTE => str_val("Duplicate attribute"),
        XML_ERROR_JUNK_AFTER_DOC_ELEMENT => str_val("Junk after document element"),
        XML_ERROR_UNDEFINED_ENTITY => str_val("Undefined entity"),
        XML_ERROR_MISPLACED_XML_PI => str_val("Misplaced XML processing instruction"),
        _ => PhpValue::Null,
    })
}

fn xml_get_current_line_number(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Int(
        parser_state(iso, id).map(|s| s.line).unwrap_or(0),
    ))
}

fn xml_get_current_column_number(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Int(
        parser_state(iso, id).map(|s| s.column).unwrap_or(0),
    ))
}

fn xml_get_current_byte_index(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(id) = parser_id(iso, ctx) else {
        return Ok(PhpValue::Bool(false));
    };
    Ok(PhpValue::Int(
        parser_state(iso, id).map(|s| s.byte_index).unwrap_or(-1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_into_struct_matches_simplepie_sanity_and_nested() {
        let outcome = parse_events("<foo>&amp;</foo>", None);
        assert!(outcome.error.is_none());
        let (values, index) = into_struct(&outcome.events, true, false, 0);
        assert_eq!(values.len(), 1);
        let PhpValue::Array(row) = values.values().next().unwrap() else {
            panic!("row");
        };
        assert_eq!(
            row.get(&ArrayKey::from("tag")).unwrap().to_php_string(),
            "FOO"
        );
        assert_eq!(
            row.get(&ArrayKey::from("type")).unwrap().to_php_string(),
            "complete"
        );
        assert_eq!(
            row.get(&ArrayKey::from("value")).unwrap().to_php_string(),
            "&"
        );
        assert!(index.get(&ArrayKey::from("FOO")).is_some());

        let outcome = parse_events("<root a='1'><child>text</child><child/></root>", None);
        assert!(outcome.error.is_none());
        let (values, _) = into_struct(&outcome.events, true, false, 0);
        assert_eq!(values.len(), 4);
    }

    #[test]
    fn rejects_external_entities_and_deep_trees() {
        assert!(
            parse_events(
                "<!DOCTYPE x [<!ENTITY e SYSTEM 'file:///nonexistent'>]><x>&e;</x>",
                None
            )
            .error
            .is_some()
        );
        let deep = format!("{}{}", "<x>".repeat(200), "</x>".repeat(200));
        assert_eq!(parse_events(&deep, None).error, Some(XML_ERROR_NO_MEMORY));
    }
}
