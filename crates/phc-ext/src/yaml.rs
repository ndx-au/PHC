//! ext-yaml plus a native Symfony YAML parser. Drupal/Symfony load large
//! `*.services.yml` trees; walking the PHP parser on those files is too slow
//! for an AST VM, so parse YAML in Rust and expose the same `Parser` / `Yaml`
//! / `TaggedValue` types Composer would autoload.

use crate::{NativeResult, arg_int, arg_str, arr_val};
use base64::Engine;
use indexmap::IndexMap;
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};
use saphyr::{Mapping, Scalar, Yaml, YamlEmitter};
use saphyr_parser::{Event, Parser, Tag};
use std::borrow::Cow;
use std::path::Path;

const MAX_YAML_DEPTH: usize = 64;
const MAX_YAML_INPUT: usize = 4 * 1024 * 1024;
// The scanner can look ahead through an entire flow collection to distinguish a
// simple key. Bound that work BEFORE asking for the first event, even when the
// input is malformed. This conservative charge intentionally limits large input
// under small request budgets; it is not a hard process allocator quota.
const YAML_SCANNER_BYTES_PER_INPUT_BYTE: usize = 256;
fn input_budget(iso: &RequestIsolate) -> usize {
    MAX_YAML_INPUT.min(iso.remaining_memory() / YAML_SCANNER_BYTES_PER_INPUT_BYTE)
}

struct YamlBudget {
    nodes: usize,
    bytes: usize,
}
impl YamlBudget {
    fn new(iso: &RequestIsolate) -> Self {
        Self {
            nodes: 65536,
            bytes: iso
                .remaining_memory()
                .saturating_div(8)
                .min(16 * 1024 * 1024),
        }
    }
    fn charge(&mut self, bytes: usize) -> Result<(), &'static str> {
        self.nodes = self
            .nodes
            .checked_sub(1)
            .ok_or("YAML node budget exceeded")?;
        self.bytes = self
            .bytes
            .checked_sub(bytes.saturating_add(256))
            .ok_or("YAML allocation budget exceeded")?;
        Ok(())
    }
}

// Pull events one at a time. Never let a document loader build an unbounded
// event buffer before the node/depth/byte checks run. Anchors store bounded values;
// every alias is charged recursively *before* cloning its expanded representation.
struct BoundedYaml<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    anchors: std::collections::HashMap<usize, Yaml<'a>>,
    budget: YamlBudget,
    reject_aliases: bool,
}
impl<'a> BoundedYaml<'a> {
    fn event(&mut self, iso: &mut RequestIsolate) -> Result<Event<'a>, VmSignal> {
        iso.check_native_budget()?;
        self.parser
            .next_event()
            .ok_or_else(|| iso.throw_error(PARSE_EXC, "Unexpected YAML end"))?
            .map(|(event, _)| event)
            .map_err(|e| iso.throw_error(PARSE_EXC, &e.to_string()))
    }
    fn charge(&mut self, iso: &mut RequestIsolate, bytes: usize) -> Result<(), VmSignal> {
        self.budget
            .charge(bytes)
            .map_err(|e| iso.throw_error(PARSE_EXC, e))
    }
    fn charge_clone(
        iso: &mut RequestIsolate,
        budget: &mut YamlBudget,
        value: &Yaml<'_>,
        depth: usize,
    ) -> Result<(), VmSignal> {
        if depth > MAX_YAML_DEPTH || iso.limits.stack_exhausted() {
            return Err(iso.throw_error(PARSE_EXC, "YAML nesting limit exceeded"));
        }
        budget
            .charge(match value {
                Yaml::Value(Scalar::String(s)) => s.len(),
                _ => 0,
            })
            .map_err(|e| iso.throw_error(PARSE_EXC, e))?;
        match value {
            Yaml::Sequence(seq) => {
                for v in seq {
                    Self::charge_clone(iso, budget, v, depth + 1)?;
                }
            }
            Yaml::Mapping(map) => {
                for (k, v) in map {
                    Self::charge_clone(iso, budget, k, depth + 1)?;
                    Self::charge_clone(iso, budget, v, depth + 1)?;
                }
            }
            Yaml::Tagged(tag, v) => {
                budget
                    .charge(tag.handle.len().saturating_add(tag.suffix.len()))
                    .map_err(|e| iso.throw_error(PARSE_EXC, e))?;
                Self::charge_clone(iso, budget, v, depth + 1)?;
            }
            _ => {}
        }
        Ok(())
    }
    fn value(
        &mut self,
        iso: &mut RequestIsolate,
        event: Event<'a>,
        depth: usize,
    ) -> Result<Yaml<'a>, VmSignal> {
        if depth > MAX_YAML_DEPTH || iso.limits.stack_exhausted() {
            return Err(iso.throw_error(PARSE_EXC, "YAML nesting limit exceeded"));
        }
        self.charge(iso, 0)?;
        let (mut value, anchor, tag) = match event {
            Event::Scalar(raw, style, anchor, tag) => {
                self.charge(iso, raw.len())?;
                let scalar = if tag
                    .as_ref()
                    .is_some_and(|t| t.is_yaml_core_schema() && t.suffix == "binary")
                {
                    // Keep the tag through alias expansion and budget decoded storage.
                    self.charge(iso, raw.len().div_ceil(4).saturating_mul(3))?;
                    Scalar::String(raw)
                } else if tag.is_none() && style == saphyr_parser::ScalarStyle::Plain && {
                    let digits = raw.trim_start_matches(['+', '-']);
                    digits.len() > 1
                        && digits.starts_with('0')
                        && digits.bytes().all(|b| b.is_ascii_digit())
                } {
                    // Preserve the existing parser's string treatment of implicit
                    // leading-zero integers (and Symfony configuration identifiers).
                    Scalar::String(raw)
                } else {
                    Scalar::parse_from_cow_and_metadata(raw, style, tag.as_ref())
                        .ok_or_else(|| iso.throw_error(PARSE_EXC, "Invalid tagged YAML scalar"))?
                };
                (Yaml::Value(scalar), anchor, tag)
            }
            Event::SequenceStart(anchor, tag) => {
                let mut seq = Vec::new();
                loop {
                    let event = self.event(iso)?;
                    if event == Event::SequenceEnd {
                        break;
                    }
                    seq.push(self.value(iso, event, depth + 1)?);
                }
                (Yaml::Sequence(seq), anchor, tag)
            }
            Event::MappingStart(anchor, tag) => {
                let mut map = Mapping::new();
                loop {
                    let event = self.event(iso)?;
                    if event == Event::MappingEnd {
                        break;
                    }
                    let key = self.value(iso, event, depth + 1)?;
                    let event = self.event(iso)?;
                    let value = self.value(iso, event, depth + 1)?;
                    if map.insert(key, value).is_some() {
                        return Err(iso.throw_error(PARSE_EXC, "Duplicate YAML mapping key"));
                    }
                }
                (Yaml::Mapping(map), anchor, tag)
            }
            Event::Alias(id) => {
                if self.reject_aliases {
                    return Err(iso.throw_error(PARSE_EXC, "YAML aliases are disabled"));
                }
                let value = self
                    .anchors
                    .get(&id)
                    .ok_or_else(|| iso.throw_error(PARSE_EXC, "Unknown or recursive YAML alias"))?;
                Self::charge_clone(iso, &mut self.budget, value, depth)?;
                return Ok(value.clone());
            }
            _ => return Err(iso.throw_error(PARSE_EXC, "Expected a YAML value")),
        };
        if let Some(tag) = tag.filter(|t| !t.is_yaml_core_schema() || t.suffix == "binary") {
            self.charge(iso, tag.handle.len().saturating_add(tag.suffix.len()))?;
            value = Yaml::Tagged(tag, Box::new(value));
        }
        if anchor != 0 {
            Self::charge_clone(iso, &mut self.budget, &value, depth)?;
            self.anchors.insert(anchor, value.clone());
        }
        Ok(value)
    }
}

const PARSE_EXCEPTION_ON_INVALID_TYPE: i64 = 2;
const PARSE_OBJECT: i64 = 4;
const PARSE_OBJECT_FOR_MAP: i64 = 8;
const PARSE_DATETIME: i64 = 32;
const PARSE_CONSTANT: i64 = 256;
const PARSE_CUSTOM_TAGS: i64 = 512;
const PARSE_EXCEPTION_ON_ALIAS: i64 = 65536;

const DUMP_OBJECT: i64 = 1;
const DUMP_EXCEPTION_ON_INVALID_TYPE: i64 = 16;
const DUMP_OBJECT_AS_MAP: i64 = 64;
const DUMP_MULTI_LINE_LITERAL_BLOCK: i64 = 128;
const DUMP_EMPTY_ARRAY_AS_SEQUENCE: i64 = 1024;
const DUMP_NULL_AS_TILDE: i64 = 2048;
const DUMP_NUMERIC_KEY_AS_STRING: i64 = 4096;
const DUMP_NULL_AS_EMPTY: i64 = 8192;
const DUMP_COMPACT_NESTED_MAPPING: i64 = 16384;
const DUMP_FORCE_DOUBLE_QUOTES_ON_VALUES: i64 = 32768;

const TAGGED_CLASS: &str = "symfony\\component\\yaml\\tag\\taggedvalue";
const PARSE_EXC: &str = "Symfony\\Component\\Yaml\\Exception\\ParseException";

pub fn register(reg: &mut ExtensionRegistry) {
    reg.register_function("yaml_parse", yaml_parse);
    reg.register_function("yaml_parse_file", yaml_parse_file);
    reg.register_function("yaml_emit", yaml_emit);

    let mut tagged = ClassDef::new("Symfony\\Component\\Yaml\\Tag\\TaggedValue");
    tagged.is_final = true;
    tagged.add_native_method("__construct", tagged_construct);
    tagged.add_native_method("getTag", |iso, this, _| {
        Ok(iso.get_prop(this.unwrap(), "tag"))
    });
    tagged.add_native_method("getValue", |iso, this, _| {
        Ok(iso.get_prop(this.unwrap(), "value"))
    });
    reg.register_class(tagged);

    let mut parse_exc = ClassDef::new("Symfony\\Component\\Yaml\\Exception\\ParseException")
        .with_parent("Exception");
    parse_exc.add_native_method("__construct", parse_exception_construct);
    reg.register_class(parse_exc);
    reg.register_class(
        ClassDef::new("Symfony\\Component\\Yaml\\Exception\\RuntimeException")
            .with_parent("Exception"),
    );
    reg.register_class(
        ClassDef::new("Symfony\\Component\\Yaml\\Exception\\DumpException")
            .with_parent("Exception"),
    );

    let mut parser = ClassDef::new("Symfony\\Component\\Yaml\\Parser");
    parser.is_final = true;
    parser.add_constant("DEFAULT_MAX_NESTING_LEVEL", PhpValue::Int(128));
    parser.add_constant("DEFAULT_MAX_ALIASES_FOR_COLLECTIONS", PhpValue::Int(128));
    parser.add_native_method("__construct", |_, _, _| Ok(PhpValue::Null));
    parser.add_native_method("parse", parser_parse);
    parser.add_native_method("parseFile", parser_parse_file);
    reg.register_class(parser);

    let mut yaml = ClassDef::new("Symfony\\Component\\Yaml\\Yaml");
    yaml.is_final = true;
    yaml.add_constant("DUMP_OBJECT", PhpValue::Int(DUMP_OBJECT));
    yaml.add_constant(
        "PARSE_EXCEPTION_ON_INVALID_TYPE",
        PhpValue::Int(PARSE_EXCEPTION_ON_INVALID_TYPE),
    );
    yaml.add_constant("PARSE_OBJECT", PhpValue::Int(PARSE_OBJECT));
    yaml.add_constant("PARSE_OBJECT_FOR_MAP", PhpValue::Int(PARSE_OBJECT_FOR_MAP));
    yaml.add_constant(
        "DUMP_EXCEPTION_ON_INVALID_TYPE",
        PhpValue::Int(DUMP_EXCEPTION_ON_INVALID_TYPE),
    );
    yaml.add_constant("PARSE_DATETIME", PhpValue::Int(PARSE_DATETIME));
    yaml.add_constant("DUMP_OBJECT_AS_MAP", PhpValue::Int(DUMP_OBJECT_AS_MAP));
    yaml.add_constant(
        "DUMP_MULTI_LINE_LITERAL_BLOCK",
        PhpValue::Int(DUMP_MULTI_LINE_LITERAL_BLOCK),
    );
    yaml.add_constant("PARSE_CONSTANT", PhpValue::Int(PARSE_CONSTANT));
    yaml.add_constant("PARSE_CUSTOM_TAGS", PhpValue::Int(PARSE_CUSTOM_TAGS));
    yaml.add_constant(
        "DUMP_EMPTY_ARRAY_AS_SEQUENCE",
        PhpValue::Int(DUMP_EMPTY_ARRAY_AS_SEQUENCE),
    );
    yaml.add_constant("DUMP_NULL_AS_TILDE", PhpValue::Int(DUMP_NULL_AS_TILDE));
    yaml.add_constant(
        "DUMP_NUMERIC_KEY_AS_STRING",
        PhpValue::Int(DUMP_NUMERIC_KEY_AS_STRING),
    );
    yaml.add_constant("DUMP_NULL_AS_EMPTY", PhpValue::Int(DUMP_NULL_AS_EMPTY));
    yaml.add_constant(
        "DUMP_COMPACT_NESTED_MAPPING",
        PhpValue::Int(DUMP_COMPACT_NESTED_MAPPING),
    );
    yaml.add_constant(
        "DUMP_FORCE_DOUBLE_QUOTES_ON_VALUES",
        PhpValue::Int(DUMP_FORCE_DOUBLE_QUOTES_ON_VALUES),
    );
    yaml.add_constant(
        "PARSE_EXCEPTION_ON_ALIAS",
        PhpValue::Int(PARSE_EXCEPTION_ON_ALIAS),
    );
    yaml.add_static_native_method("parse", parser_parse);
    yaml.add_static_native_method("parseFile", parser_parse_file);
    yaml.add_static_native_method("dump", yaml_dump);
    reg.register_class(yaml);

    let mut dumper = ClassDef::new("Symfony\\Component\\Yaml\\Dumper");
    dumper.add_native_method("__construct", dumper_construct);
    dumper.add_native_method("dump", |iso, this, ctx| {
        let _ = this;
        yaml_dump(iso, None, ctx)
    });
    reg.register_class(dumper);
}

fn tagged_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    iso.set_prop(id, "tag", ctx.arg_or_null(0));
    iso.set_prop(id, "value", ctx.arg_or_null(1));
    Ok(PhpValue::Null)
}

fn parse_exception_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    iso.set_prop(id, "message", ctx.arg_or_null(0));
    iso.set_prop(id, "code", ctx.arg_or_null(2));
    Ok(PhpValue::Null)
}

fn dumper_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    iso.set_prop(id, "indentation", PhpValue::Int(arg_int(ctx, 0, 4)));
    Ok(PhpValue::Null)
}

fn parser_parse(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    yaml_to_php(iso, &raw, arg_int(ctx, 1, 0))
}

fn parser_parse_file(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, 0);
    let raw = read_sandbox_file(iso, &path)?;
    yaml_to_php(iso, &raw, flags)
}

fn yaml_dump(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    yaml_emit_value(iso, &ctx.arg_or_null(0))
}

fn read_sandbox_file(iso: &mut RequestIsolate, path: &str) -> Result<String, VmSignal> {
    let max = input_budget(iso);
    match iso.sandbox.fs_read(Path::new(path), max) {
        Ok(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) => Err(iso.throw_error(PARSE_EXC, &format!("File \"{path}\" cannot be read: {e}"))),
    }
}

fn yaml_to_php(iso: &mut RequestIsolate, raw: &str, flags: i64) -> NativeResult {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(PhpValue::Null);
    }
    if raw.len() > input_budget(iso) {
        return Err(iso.throw_error(PARSE_EXC, "YAML input budget exceeded"));
    }
    // The input check limits scanner work to at most half the initial headroom.
    // Budget the tree separately from that reservation. Dividing the remaining
    // headroom again makes valid mapping capacity depend on scanner lookahead.
    let mut tree_budget = YamlBudget::new(iso);
    iso.reserve_native(
        raw.len()
            .saturating_mul(YAML_SCANNER_BYTES_PER_INPUT_BYTE / 2),
    )?;
    // Reserving can refresh the heap estimate. Respect that tighter headroom.
    tree_budget.bytes = tree_budget.bytes.min(iso.remaining_memory() / 4);
    let mut parser = BoundedYaml {
        parser: Parser::new_from_str(raw),
        anchors: Default::default(),
        budget: tree_budget,
        reject_aliases: flags & PARSE_EXCEPTION_ON_ALIAS != 0,
    };
    if parser.event(iso)? != Event::StreamStart {
        return Err(iso.throw_error(PARSE_EXC, "Expected YAML stream"));
    }
    let event = parser.event(iso)?;
    if event == Event::StreamEnd {
        return Ok(PhpValue::Null);
    }
    if !matches!(event, Event::DocumentStart(_)) {
        return Err(iso.throw_error(PARSE_EXC, "Expected YAML document"));
    }
    let event = parser.event(iso)?;
    let value = parser.value(iso, event, 0)?;
    if parser.event(iso)? != Event::DocumentEnd || parser.event(iso)? != Event::StreamEnd {
        return Err(iso.throw_error(PARSE_EXC, "Expected one YAML document"));
    }
    value_to_php(iso, &value, flags)
}

fn value_to_php(iso: &mut RequestIsolate, v: &Yaml<'_>, flags: i64) -> NativeResult {
    Ok(match v {
        Yaml::Value(Scalar::Null) => PhpValue::Null,
        Yaml::Value(Scalar::Boolean(b)) => PhpValue::Bool(*b),
        Yaml::Value(Scalar::Integer(i)) => PhpValue::Int(*i),
        Yaml::Value(Scalar::FloatingPoint(f)) => PhpValue::Float(f.0),
        Yaml::Value(Scalar::String(s)) => PhpValue::from_string(s.as_ref()),
        Yaml::Sequence(items) => {
            let mut arr = PhpArray::new();
            for item in items {
                arr.push(value_to_php(iso, item, flags)?);
            }
            arr_val(arr)
        }
        Yaml::Mapping(map) => {
            let mut arr = PhpArray::new();
            for (k, item) in map {
                let key = match k {
                    Yaml::Value(Scalar::String(s)) => ArrayKey::from(s.as_ref()),
                    Yaml::Value(Scalar::Integer(i)) => ArrayKey::Int(*i),
                    Yaml::Value(Scalar::Boolean(b)) => ArrayKey::from(if *b { "1" } else { "" }),
                    other => ArrayKey::from(format!("{other:?}")),
                };
                arr.insert(key, value_to_php(iso, item, flags)?);
            }
            arr_val(arr)
        }
        Yaml::Tagged(tag, value) if tag.is_yaml_core_schema() && tag.suffix == "binary" => {
            let Yaml::Value(Scalar::String(raw)) = value.as_ref() else {
                return Err(iso.throw_error(PARSE_EXC, "Invalid binary scalar"));
            };
            let encoded: Vec<u8> = raw.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| iso.throw_error(PARSE_EXC, "Invalid base64 YAML binary scalar"))?;
            PhpValue::String(phc_value::PhpString::from_vec(decoded))
        }
        Yaml::Tagged(tag, value) => {
            let inner = value_to_php(iso, value, flags)?;
            return materialize_tag(iso, &tag.to_string(), inner, flags);
        }
        _ => return Err(iso.throw_error(PARSE_EXC, "Invalid YAML value")),
    })
}

fn materialize_tag(
    iso: &mut RequestIsolate,
    tag: &str,
    value: PhpValue,
    flags: i64,
) -> NativeResult {
    let tag = tag.trim_start_matches('!');
    if tag == "php/const" && flags & PARSE_CONSTANT != 0 {
        return resolve_php_const(iso, &value.to_php_string());
    }
    if flags & PARSE_CUSTOM_TAGS == 0 {
        return Err(iso.throw_error(
            PARSE_EXC,
            &format!("Tags support is not enabled. Enable the `Yaml::PARSE_CUSTOM_TAGS` flag to use \"!{tag}\"."),
        ));
    }
    let id = iso.instantiate(
        TAGGED_CLASS,
        vec![PhpValue::from_string(tag), value],
        IndexMap::new(),
    )?;
    Ok(PhpValue::Object(id))
}

fn resolve_php_const(iso: &mut RequestIsolate, name: &str) -> NativeResult {
    if let Some((class, cname)) = name.split_once("::") {
        let lower =
            iso.resolve_class_name_to_lower(&format!("\\{}", class.trim_start_matches('\\')))?;
        iso.class_constant(&lower, cname)
    } else {
        let name = name.trim_start_matches('\\');
        if let Some(v) = iso.constants.get(name).cloned().or_else(|| {
            iso.extensions
                .constants
                .get(name)
                .map(phc_value::FrozenValue::to_php_value)
        }) {
            Ok(v)
        } else {
            Err(iso.throw_error(
                PARSE_EXC,
                &format!("The string \"{name}\" could not be parsed as a constant."),
            ))
        }
    }
}

fn yaml_parse(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let raw = arg_str(iso, ctx, 0)?;
    yaml_to_php(iso, &raw, PARSE_CUSTOM_TAGS | PARSE_CONSTANT)
}

fn yaml_parse_file(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let raw = match iso.sandbox.fs_read(Path::new(&path), input_budget(iso)) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(_) => return Ok(PhpValue::Bool(false)),
    };
    yaml_to_php(iso, &raw, PARSE_CUSTOM_TAGS | PARSE_CONSTANT)
}

fn yaml_emit(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    yaml_emit_value(iso, &ctx.arg_or_null(0))
}

fn yaml_emit_value(iso: &mut RequestIsolate, v: &PhpValue) -> NativeResult {
    let yaml = php_to_yaml(iso, v, &mut YamlBudget::new(iso), 0)?;
    let mut out = BoundedOutput {
        text: String::new(),
        remaining: iso
            .remaining_memory()
            .saturating_div(4)
            .min(16 * 1024 * 1024),
    };
    YamlEmitter::new(&mut out)
        .dump(&yaml)
        .map_err(|e| iso.throw_error("Error", &e.to_string()))?;
    out.text.push('\n');
    // The Symfony adapter and the previous emitter omit a document marker.
    let text = out.text.strip_prefix("---\n").unwrap_or(&out.text);
    Ok(PhpValue::from_string(text))
}

struct BoundedOutput {
    text: String,
    remaining: usize,
}
impl std::fmt::Write for BoundedOutput {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.remaining = self.remaining.checked_sub(s.len()).ok_or(std::fmt::Error)?;
        self.text.push_str(s);
        Ok(())
    }
}

fn php_to_yaml(
    iso: &mut RequestIsolate,
    v: &PhpValue,
    budget: &mut YamlBudget,
    depth: usize,
) -> Result<Yaml<'static>, VmSignal> {
    if depth > MAX_YAML_DEPTH || iso.limits.stack_exhausted() {
        return Err(iso.throw_error("Error", "YAML nesting budget exceeded"));
    }
    let bytes = match v {
        PhpValue::String(s) => s.len(),
        _ => 0,
    };
    budget
        .charge(bytes)
        .map_err(|e| iso.throw_error("Error", e))?;
    Ok(match v {
        PhpValue::Null => Yaml::Value(Scalar::Null),
        PhpValue::Bool(b) => Yaml::Value(Scalar::Boolean(*b)),
        PhpValue::Int(i) => Yaml::Value(Scalar::Integer(*i)),
        PhpValue::Float(f) => Yaml::Value(Scalar::FloatingPoint((*f).into())),
        PhpValue::String(s) => Yaml::Value(Scalar::String(s.to_string().into())),
        PhpValue::Array(a) => {
            if a.is_list() {
                let mut seq = Vec::new();
                for (_, item) in a.iter() {
                    seq.push(php_to_yaml(iso, item, budget, depth + 1)?);
                }
                Yaml::Sequence(seq)
            } else {
                let mut map = Mapping::new();
                for (k, item) in a.iter() {
                    if let ArrayKey::Str(s) = &k {
                        budget
                            .charge(s.len())
                            .map_err(|e| iso.throw_error("Error", e))?;
                    }
                    let key = match k {
                        ArrayKey::Int(i) => Yaml::Value(Scalar::Integer(i)),
                        ArrayKey::Str(s) => Yaml::Value(Scalar::String(s.to_string().into())),
                    };
                    map.insert(key, php_to_yaml(iso, item, budget, depth + 1)?);
                }
                Yaml::Mapping(map)
            }
        }
        PhpValue::Object(id) => {
            let class = iso.object_class_lower(*id);
            if class.contains("taggedvalue") {
                let tag = iso.get_prop(*id, "tag").to_php_string();
                let inner_v = iso.get_prop(*id, "value");
                let inner = php_to_yaml(iso, &inner_v, budget, depth + 1)?;
                budget
                    .charge(tag.len())
                    .map_err(|e| iso.throw_error("Error", e))?;
                Yaml::Tagged(
                    Cow::Owned(Tag {
                        handle: "!".into(),
                        suffix: tag,
                    }),
                    Box::new(inner),
                )
            } else {
                Yaml::Value(Scalar::String(v.to_php_string().into()))
            }
        }
        other => Yaml::Value(Scalar::String(other.to_php_string().into())),
    })
}
