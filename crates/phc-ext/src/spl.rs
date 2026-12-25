//! SPL iterators and array objects. Drupal module discovery walks the filesystem
//! with RecursiveDirectoryIterator + RecursiveIteratorIterator; Symfony Finder
//! does the same. Implement the iterator family rather than a Drupal-specific walk.

use crate::{NativeResult, arg_int, arg_str, arr_val};
use indexmap::IndexMap;
use phc_value::{ArrayKey, ObjectId, PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate, VmSignal};
use std::any::Any;
use std::path::{Path, PathBuf};

const SKIP_DOTS: i64 = 4096;
const CURRENT_AS_FILEINFO: i64 = 0;
const CURRENT_AS_SELF: i64 = 16;
const CURRENT_AS_PATHNAME: i64 = 32;
const CURRENT_MODE_MASK: i64 = 240;
const KEY_AS_PATHNAME: i64 = 0;
const KEY_AS_FILENAME: i64 = 256;
const KEY_MODE_MASK: i64 = 3840;
const NEW_CURRENT_AND_KEY: i64 = 256;
const FOLLOW_SYMLINKS: i64 = 16384;
const UNIX_PATHS: i64 = 8192;
const OTHER_MODE_MASK: i64 = 28672;
const LEAVES_ONLY: i64 = 0;
const SELF_FIRST: i64 = 1;
const CHILD_FIRST: i64 = 2;
const CATCH_GET_CHILD: i64 = 16;
const EXTR_DATA: i64 = 1;
const EXTR_PRIORITY: i64 = 2;
const EXTR_BOTH: i64 = 3;
const REGEX_MATCH: i64 = 0;
const REGEX_GET_MATCH: i64 = 1;
const REGEX_ALL_MATCHES: i64 = 2;
const REGEX_SPLIT: i64 = 3;
const REGEX_REPLACE: i64 = 4;
const REGEX_USE_KEY: i64 = 1;
const REGEX_INVERT_MATCH: i64 = 2;

struct DirWalk {
    entries: Vec<PathBuf>,
    pos: i64,
}

impl PhpResource for DirWalk {
    fn estimated_bytes(&self) -> usize {
        self.entries.iter().map(|p| p.as_os_str().len()).sum()
    }
    fn resource_type(&self) -> &'static str {
        "spl-dir"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeapKind {
    Priority,
    Max,
    Min,
}

struct HeapStore {
    items: Vec<(PhpValue, PhpValue)>,
    flags: i64,
    kind: HeapKind,
    iter_key: i64,
}

impl PhpResource for HeapStore {
    fn estimated_bytes(&self) -> usize {
        self.items.len() * 64
    }
    fn resource_type(&self) -> &'static str {
        "spl-heap"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    crate::spl_list::register(reg);
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("iterator_to_array", iterator_to_array),
        ("iterator_count", iterator_count),
        ("class_implements", class_implements),
        ("class_parents", class_parents),
        ("spl_object_id", spl_object_id),
        ("spl_object_hash", spl_object_hash),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }

    let mut info = ClassDef::new("SplFileInfo");
    info.add_native_method("__construct", fileinfo_construct);
    info.add_native_method("getPathname", |iso, this, _| strp(iso, this, "pathname"));
    info.add_native_method("getFilename", |iso, this, _| {
        let p = prop(iso, this, "pathname");
        Ok(PhpValue::from_string(
            Path::new(&p)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(p),
        ))
    });
    info.add_native_method("getPath", |iso, this, _| {
        let p = prop(iso, this, "pathname");
        Ok(PhpValue::from_string(
            Path::new(&p)
                .parent()
                .map(|s| s.display().to_string())
                .unwrap_or_default(),
        ))
    });
    info.add_native_method("getBasename", |iso, this, ctx| {
        let p = prop(iso, this, "pathname");
        let mut name = Path::new(&p)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(p);
        let suffix = arg_str(iso, ctx, 0).unwrap_or_default();
        if !suffix.is_empty() && name.ends_with(&suffix) {
            name.truncate(name.len() - suffix.len());
        }
        Ok(PhpValue::from_string(name))
    });
    info.add_native_method("getExtension", |iso, this, _| {
        let p = prop(iso, this, "pathname");
        Ok(PhpValue::from_string(
            Path::new(&p)
                .extension()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ))
    });
    info.add_native_method("getRealPath", |iso, this, _| {
        let p = prop(iso, this, "pathname");
        Ok(crate::fs::realpath_value(iso, &p))
    });
    info.add_native_method("isFile", |iso, this, _| {
        Ok(PhpValue::Bool(
            iso.sandbox
                .fs_metadata(&crate::fs::absolute(iso, &prop(iso, this, "pathname")))
                .map(|m| m.is_file())
                .unwrap_or(false),
        ))
    });
    info.add_native_method("isDir", |iso, this, _| {
        Ok(PhpValue::Bool(
            iso.sandbox
                .fs_metadata(&crate::fs::absolute(iso, &prop(iso, this, "pathname")))
                .map(|m| m.is_dir())
                .unwrap_or(false),
        ))
    });
    info.add_native_method("isLink", |iso, this, _| {
        Ok(PhpValue::Bool(iso.sandbox.fs_is_symlink(
            &crate::fs::absolute(iso, &prop(iso, this, "pathname")),
        )))
    });
    info.add_native_method("isReadable", |iso, this, _| {
        Ok(PhpValue::Bool(
            iso.sandbox
                .fs_metadata(&crate::fs::absolute(iso, &prop(iso, this, "pathname")))
                .is_ok(),
        ))
    });
    info.add_native_method("getSize", |iso, this, _| {
        Ok(iso
            .sandbox
            .fs_metadata(&crate::fs::absolute(iso, &prop(iso, this, "pathname")))
            .map(|m| PhpValue::Int(m.len() as i64))
            .unwrap_or(PhpValue::Bool(false)))
    });
    info.add_native_method("getMTime", |iso, this, _| {
        Ok(iso
            .sandbox
            .fs_metadata(&crate::fs::absolute(iso, &prop(iso, this, "pathname")))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| PhpValue::Int(d.as_secs() as i64))
            .unwrap_or(PhpValue::Bool(false)))
    });
    info.add_native_method("__toString", |iso, this, _| strp(iso, this, "pathname"));
    info.add_native_method("getSubPath", |iso, this, _| strp(iso, this, "subpath"));
    info.add_native_method("getSubPathname", |iso, this, _| {
        let sub = prop(iso, this, "subpath");
        let name = current_name(iso, this);
        Ok(PhpValue::from_string(if sub.is_empty() {
            name
        } else {
            format!("{sub}/{name}")
        }))
    });
    info.add_native_method("openFile", fileinfo_open_file);
    reg.register_class(info);

    let mut fo = ClassDef::new("SplFileObject")
        .with_parent("SplFileInfo")
        .with_interface("Iterator");
    fo.add_native_method("__construct", fileobj_construct);
    fo.add_native_method("eof", fileobj_eof);
    fo.add_native_method("fgets", fileobj_fgets);
    fo.add_native_method("rewind", fileobj_rewind);
    fo.add_native_method("valid", |iso, this, ctx| {
        Ok(PhpValue::Bool(!fileobj_eof(iso, this, ctx)?.is_truthy()))
    });
    fo.add_native_method("current", fileobj_fgets);
    fo.add_native_method(
        "key",
        |iso, this, _| Ok(iso.get_prop(this.unwrap(), "line")),
    );
    fo.add_native_method("next", fileobj_fgets);
    fo.add_native_method("flock", |iso, this, ctx| {
        let (ok, blocked) =
            crate::fs::lock_stream(iso, fileobj_handle(iso, this), ctx.arg_or_null(0).to_int());
        ctx.set_out_arg(1, PhpValue::Int(i64::from(blocked)));
        Ok(PhpValue::Bool(ok))
    });
    reg.register_class(fo);

    let mut fs = ClassDef::new("FilesystemIterator")
        .with_parent("SplFileInfo")
        .with_interface("Iterator");
    fs.add_constant("CURRENT_AS_FILEINFO", PhpValue::Int(CURRENT_AS_FILEINFO));
    fs.add_constant("CURRENT_AS_SELF", PhpValue::Int(CURRENT_AS_SELF));
    fs.add_constant("CURRENT_AS_PATHNAME", PhpValue::Int(CURRENT_AS_PATHNAME));
    fs.add_constant("CURRENT_MODE_MASK", PhpValue::Int(CURRENT_MODE_MASK));
    fs.add_constant("KEY_AS_PATHNAME", PhpValue::Int(KEY_AS_PATHNAME));
    fs.add_constant("KEY_AS_FILENAME", PhpValue::Int(KEY_AS_FILENAME));
    fs.add_constant("KEY_MODE_MASK", PhpValue::Int(KEY_MODE_MASK));
    fs.add_constant("NEW_CURRENT_AND_KEY", PhpValue::Int(NEW_CURRENT_AND_KEY));
    fs.add_constant("SKIP_DOTS", PhpValue::Int(SKIP_DOTS));
    fs.add_constant("FOLLOW_SYMLINKS", PhpValue::Int(FOLLOW_SYMLINKS));
    fs.add_constant("UNIX_PATHS", PhpValue::Int(UNIX_PATHS));
    fs.add_constant("OTHER_MODE_MASK", PhpValue::Int(OTHER_MODE_MASK));
    fs.add_native_method("__construct", dir_construct);
    attach_iterator(&mut fs);
    reg.register_class(fs);

    let mut di = ClassDef::new("DirectoryIterator")
        .with_parent("SplFileInfo")
        .with_interface("Iterator");
    di.add_native_method("__construct", dir_construct);
    attach_iterator(&mut di);
    di.add_native_method("isDot", |iso, this, _| {
        let name = current_name(iso, this);
        Ok(PhpValue::Bool(name == "." || name == ".."))
    });
    reg.register_class(di);

    let mut rdi = ClassDef::new("RecursiveDirectoryIterator")
        .with_parent("FilesystemIterator")
        .with_interface("RecursiveIterator");
    rdi.add_native_method("__construct", dir_construct);
    attach_iterator(&mut rdi);
    rdi.add_native_method("hasChildren", |iso, this, _| {
        let name = current_name(iso, this);
        if name == "." || name == ".." {
            return Ok(PhpValue::Bool(false));
        }
        Ok(PhpValue::Bool(current_path(iso, this).is_some_and(|p| {
            iso.sandbox
                .fs_metadata(&crate::fs::absolute(iso, &p.to_string_lossy()))
                .is_ok_and(|m| m.is_dir())
                && !iso
                    .sandbox
                    .fs_is_symlink(&crate::fs::absolute(iso, &p.to_string_lossy()))
        })))
    });
    rdi.add_native_method("getChildren", |iso, this, _| {
        let Some(path) = current_path(iso, this) else {
            return Ok(PhpValue::Null);
        };
        let flags = this
            .map(|id| iso.get_prop(id, "flags"))
            .unwrap_or(PhpValue::Int(SKIP_DOTS));
        let parent_sub = prop(iso, this, "subpath");
        let name = current_name(iso, this);
        let child_sub = if parent_sub.is_empty() {
            name
        } else {
            format!("{parent_sub}/{name}")
        };
        let id = iso.instantiate(
            "recursivedirectoryiterator",
            vec![PhpValue::from_string(path.display().to_string()), flags],
            IndexMap::new(),
        )?;
        iso.set_prop(id, "subpath", PhpValue::from_string(child_sub));
        Ok(PhpValue::Object(id))
    });
    rdi.add_native_method("getSubPath", |iso, this, _| strp(iso, this, "subpath"));
    rdi.add_native_method("getSubPathname", |iso, this, _| {
        let sub = prop(iso, this, "subpath");
        let name = current_name(iso, this);
        Ok(PhpValue::from_string(if sub.is_empty() {
            name
        } else {
            format!("{sub}/{name}")
        }))
    });
    reg.register_class(rdi);

    reg.register_class(ClassDef::interface("OuterIterator").with_interface("Iterator"));
    let mut itit = ClassDef::new("IteratorIterator").with_interface("OuterIterator");
    itit.add_native_method("__construct", filter_construct);
    attach_filter_iterator(&mut itit);
    reg.register_class(itit);

    let mut fi = ClassDef::new("FilterIterator").with_parent("IteratorIterator");
    fi.is_abstract = true;
    fi.add_native_method("accept", |iso, _, _| {
        Err(iso.throw_error(
            "Error",
            "Cannot call abstract method FilterIterator::accept()",
        ))
    });
    fi.add_native_method("__construct", filter_construct);
    attach_filter_iterator(&mut fi);
    reg.register_class(fi);

    let mut rfi = ClassDef::new("RecursiveFilterIterator")
        .with_parent("FilterIterator")
        .with_interface("RecursiveIterator");
    rfi.is_abstract = true;
    rfi.add_native_method("__construct", filter_construct);
    rfi.add_native_method("hasChildren", filter_has_children);
    rfi.add_native_method("getChildren", filter_get_children);
    reg.register_class(rfi);

    let mut cfi = ClassDef::new("CallbackFilterIterator").with_parent("FilterIterator");
    cfi.add_native_method("accept", callback_filter_accept);
    cfi.add_native_method("__construct", filter_construct);
    attach_filter_iterator(&mut cfi);
    reg.register_class(cfi);

    let mut rcfi = ClassDef::new("RecursiveCallbackFilterIterator")
        .with_parent("CallbackFilterIterator")
        .with_interface("RecursiveIterator");
    rcfi.add_native_method("__construct", filter_construct);
    attach_filter_iterator(&mut rcfi);
    rcfi.add_native_method("hasChildren", filter_has_children);
    rcfi.add_native_method("getChildren", filter_get_children);
    reg.register_class(rcfi);

    let mut ri = ClassDef::new("RegexIterator").with_parent("FilterIterator");
    ri.add_constant("USE_KEY", PhpValue::Int(REGEX_USE_KEY));
    ri.add_constant("INVERT_MATCH", PhpValue::Int(REGEX_INVERT_MATCH));
    ri.add_constant("MATCH", PhpValue::Int(REGEX_MATCH));
    ri.add_constant("GET_MATCH", PhpValue::Int(REGEX_GET_MATCH));
    ri.add_constant("ALL_MATCHES", PhpValue::Int(REGEX_ALL_MATCHES));
    ri.add_constant("SPLIT", PhpValue::Int(REGEX_SPLIT));
    ri.add_constant("REPLACE", PhpValue::Int(REGEX_REPLACE));
    ri.add_native_method("__construct", regex_construct);
    ri.add_native_method("accept", regex_accept);
    attach_filter_iterator(&mut ri);
    ri.add_native_method("current", regex_current);
    ri.add_native_method("key", regex_key);
    ri.add_native_method("getRegex", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "regex"))
            .unwrap_or(PhpValue::Null))
    });
    ri.add_native_method("getMode", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "regex_mode"))
            .unwrap_or(PhpValue::Int(REGEX_MATCH)))
    });
    ri.add_native_method("setMode", regex_set_mode);
    ri.add_native_method("getFlags", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "regex_flags"))
            .unwrap_or(PhpValue::Int(0)))
    });
    ri.add_native_method("setFlags", |iso, this, ctx| {
        if let Some(id) = this {
            iso.set_prop(id, "regex_flags", PhpValue::Int(arg_int(ctx, 0, 0)));
        }
        Ok(PhpValue::Null)
    });
    ri.add_native_method("getPregFlags", |iso, this, _| {
        Ok(this
            .map(|id| iso.get_prop(id, "regex_preg_flags"))
            .unwrap_or(PhpValue::Int(0)))
    });
    ri.add_native_method("setPregFlags", |iso, this, ctx| {
        if let Some(id) = this {
            iso.set_prop(id, "regex_preg_flags", PhpValue::Int(arg_int(ctx, 0, 0)));
        }
        Ok(PhpValue::Null)
    });
    reg.register_class(ri);

    let mut rri = ClassDef::new("RecursiveRegexIterator")
        .with_parent("RegexIterator")
        .with_interface("RecursiveIterator");
    rri.add_native_method("__construct", regex_construct);
    rri.add_native_method("accept", recursive_regex_accept);
    attach_filter_iterator(&mut rri);
    rri.add_native_method("current", regex_current);
    rri.add_native_method("key", regex_key);
    rri.add_native_method("hasChildren", filter_has_children);
    rri.add_native_method("getChildren", regex_get_children);
    reg.register_class(rri);

    let mut rii = ClassDef::new("RecursiveIteratorIterator").with_interface("OuterIterator");
    rii.add_constant("LEAVES_ONLY", PhpValue::Int(LEAVES_ONLY));
    rii.add_constant("SELF_FIRST", PhpValue::Int(SELF_FIRST));
    rii.add_constant("CHILD_FIRST", PhpValue::Int(CHILD_FIRST));
    rii.add_constant("CATCH_GET_CHILD", PhpValue::Int(CATCH_GET_CHILD));
    rii.add_native_method("__construct", rii_construct);
    rii.add_native_method("rewind", rii_rewind);
    rii.add_native_method("valid", rii_valid);
    rii.add_native_method("current", rii_current);
    rii.add_native_method("key", rii_key);
    rii.add_native_method("next", rii_next);
    rii.add_native_method("setMaxDepth", |iso, this, ctx| {
        if let Some(id) = this
            && let Some(w) = flat_mut(iso, id)
        {
            w.max_depth = match ctx.arg(0) {
                None | Some(PhpValue::Null) => -1,
                Some(v) => v.to_int(),
            };
        }
        Ok(PhpValue::Null)
    });
    rii.add_native_method("getMaxDepth", |iso, this, _| {
        Ok(PhpValue::Int(
            this.and_then(|id| flat_mut(iso, id))
                .map_or(-1, |w| w.max_depth),
        ))
    });
    rii.add_native_method("getDepth", |iso, this, _| {
        let depth = this
            .and_then(|id| flat_mut(iso, id))
            .map_or(0, |w| w.stack.len().saturating_sub(1));
        Ok(PhpValue::Int(depth as i64))
    });
    rii.add_native_method("getSubIterator", |iso, this, ctx| {
        let Some(w) = this.and_then(|id| flat_mut(iso, id)) else {
            return Ok(PhpValue::Null);
        };
        let depth = ctx
            .arg(0)
            .filter(|v| !v.is_null())
            .map(PhpValue::to_int)
            .unwrap_or(w.stack.len() as i64 - 1);
        Ok(usize::try_from(depth)
            .ok()
            .and_then(|i| w.stack.get(i))
            .map(|f| PhpValue::Object(f.id))
            .unwrap_or(PhpValue::Null))
    });
    rii.add_native_method("getInnerIterator", |iso, this, _| {
        Ok(this
            .and_then(|id| flat_mut(iso, id))
            .map(|w| PhpValue::Object(w.root))
            .unwrap_or(PhpValue::Null))
    });
    rii.add_native_method("__call", |iso, this, ctx| {
        let Some(inner) = this
            .and_then(|id| flat_mut(iso, id))
            .and_then(|w| w.stack.last().map(|f| f.id).or(Some(w.root)))
        else {
            return Err(iso.throw_error("Error", "Recursive iterator is not initialized"));
        };
        forward_iterator_call(iso, inner, ctx)
    });
    reg.register_class(rii);

    let ri = ClassDef::interface("RecursiveIterator").with_interface("Iterator");
    reg.register_class(ri);

    let mut ao = ClassDef::new("ArrayObject")
        .with_interface("IteratorAggregate")
        .with_interface("ArrayAccess")
        .with_interface("Countable");
    ao.add_constant("STD_PROP_LIST", PhpValue::Int(1));
    ao.add_constant("ARRAY_AS_PROPS", PhpValue::Int(2));
    ao.add_native_method("__construct", array_object_construct);
    ao.add_native_method("getIterator", |iso, this, _| {
        let storage = iso.get_prop(this.unwrap(), "storage");
        let id = iso.instantiate("arrayiterator", vec![storage], IndexMap::new())?;
        Ok(PhpValue::Object(id))
    });
    ao.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(array_len(
            &iso.get_prop(this.unwrap(), "storage"),
        )))
    });
    ao.add_native_method("getArrayCopy", |iso, this, _| {
        Ok(iso.get_prop(this.unwrap(), "storage"))
    });
    ao.add_native_method("offsetGet", array_object_offset_get);
    ao.add_native_method("offsetSet", array_object_offset_set);
    ao.add_native_method("offsetExists", |iso, this, ctx| {
        Ok(PhpValue::Bool(array_has(
            &iso.get_prop(this.unwrap(), "storage"),
            &ctx.arg_or_null(0),
        )))
    });
    ao.add_native_method("offsetUnset", array_object_offset_unset);
    ao.add_native_method("append", array_object_append);
    ao.add_native_method("exchangeArray", |iso, this, ctx| {
        let old = iso.get_prop(this.unwrap(), "storage");
        iso.set_prop(this.unwrap(), "storage", ctx.arg_or_null(0));
        Ok(old)
    });
    reg.register_class(ao);

    let mut ai = ClassDef::new("ArrayIterator")
        .with_interface("Iterator")
        .with_interface("ArrayAccess")
        .with_interface("Countable");
    ai.add_native_method("__construct", array_iterator_construct);
    ai.add_native_method("rewind", |iso, this, _| {
        iso.set_prop(this.unwrap(), "pos", PhpValue::Int(0));
        Ok(PhpValue::Null)
    });
    ai.add_native_method("valid", |iso, this, _| {
        let pos = iso.get_prop(this.unwrap(), "pos").to_int();
        Ok(PhpValue::Bool(
            pos >= 0 && pos < array_len(&array_iterator_storage(iso, this.unwrap())),
        ))
    });
    ai.add_native_method("current", |iso, this, _| {
        Ok(array_at(
            &array_iterator_storage(iso, this.unwrap()),
            iso.get_prop(this.unwrap(), "pos").to_int(),
        )
        .1)
    });
    ai.add_native_method("key", |iso, this, _| {
        Ok(array_at(
            &array_iterator_storage(iso, this.unwrap()),
            iso.get_prop(this.unwrap(), "pos").to_int(),
        )
        .0)
    });
    ai.add_native_method("next", |iso, this, _| {
        let pos = iso.get_prop(this.unwrap(), "pos").to_int() + 1;
        iso.set_prop(this.unwrap(), "pos", PhpValue::Int(pos));
        Ok(PhpValue::Null)
    });
    ai.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(array_len(&array_iterator_storage(
            iso,
            this.unwrap(),
        ))))
    });
    ai.add_native_method("offsetGet", array_object_offset_get);
    ai.add_native_method("offsetSet", |iso, this, ctx| {
        array_object_offset_set(iso, this, ctx)
    });
    ai.add_native_method("offsetExists", |iso, this, ctx| {
        Ok(PhpValue::Bool(array_has(
            &array_iterator_storage(iso, this.unwrap()),
            &ctx.arg_or_null(0),
        )))
    });
    ai.add_native_method("offsetUnset", |iso, this, ctx| {
        array_object_offset_unset(iso, this, ctx)
    });
    ai.add_native_method("getArrayCopy", |iso, this, _| {
        Ok(array_iterator_storage(iso, this.unwrap()))
    });
    reg.register_class(ai);

    let mut rai = ClassDef::new("RecursiveArrayIterator")
        .with_parent("ArrayIterator")
        .with_interface("RecursiveIterator");
    rai.add_constant("CHILD_ARRAYS_ONLY", PhpValue::Int(4));
    rai.add_native_method("hasChildren", |iso, this, _| {
        let id = this.unwrap();
        let value = array_at(
            &array_iterator_storage(iso, id),
            iso.get_prop(id, "pos").to_int(),
        )
        .1;
        Ok(PhpValue::Bool(
            matches!(value, PhpValue::Array(_))
                || (matches!(value, PhpValue::Object(_))
                    && iso.get_prop(id, "flags").to_int() & 4 == 0),
        ))
    });
    rai.add_native_method("getChildren", |iso, this, _| {
        let id = this.unwrap();
        let value = array_at(
            &array_iterator_storage(iso, id),
            iso.get_prop(id, "pos").to_int(),
        )
        .1;
        if !matches!(value, PhpValue::Array(_) | PhpValue::Object(_)) {
            return Ok(PhpValue::Null);
        }
        let flags = iso.get_prop(id, "flags");
        let class = iso.object_class_lower(id);
        iso.instantiate(&class, vec![value, flags], IndexMap::new())
            .map(PhpValue::Object)
    });
    reg.register_class(rai);

    let mut heap = ClassDef::new("SplHeap")
        .with_interface("Iterator")
        .with_interface("Countable");
    heap.is_abstract = true;
    attach_heap_methods(&mut heap, false);
    heap.add_native_method("compare", |iso, _, _| {
        Err(iso.throw_error(
            "RuntimeException",
            "SplHeap::compare() must be implemented by a subclass",
        ))
    });
    reg.register_class(heap);

    let mut maxh = ClassDef::new("SplMaxHeap").with_parent("SplHeap");
    attach_heap_methods(&mut maxh, false);
    maxh.add_native_method("compare", heap_compare_max);
    reg.register_class(maxh);

    let mut minh = ClassDef::new("SplMinHeap").with_parent("SplHeap");
    attach_heap_methods(&mut minh, false);
    minh.add_native_method("compare", heap_compare_min);
    reg.register_class(minh);

    let mut pq = ClassDef::new("SplPriorityQueue")
        .with_interface("Iterator")
        .with_interface("Countable");
    pq.add_constant("EXTR_DATA", PhpValue::Int(EXTR_DATA));
    pq.add_constant("EXTR_PRIORITY", PhpValue::Int(EXTR_PRIORITY));
    pq.add_constant("EXTR_BOTH", PhpValue::Int(EXTR_BOTH));
    attach_heap_methods(&mut pq, true);
    pq.add_native_method("compare", heap_compare_max);
    pq.add_native_method("setExtractFlags", |iso, this, ctx| {
        let flags = ctx.arg_or_null(0).to_int();
        if let Some(h) = heap_of(iso, this) {
            h.flags = flags;
        }
        Ok(PhpValue::Int(flags))
    });
    pq.add_native_method("getExtractFlags", |iso, this, _| {
        Ok(PhpValue::Int(
            heap_of(iso, this).map(|h| h.flags).unwrap_or(EXTR_DATA),
        ))
    });
    reg.register_class(pq);

    let mut sos = ClassDef::new("SplObjectStorage")
        .with_interface("Iterator")
        .with_interface("Countable")
        .with_interface("ArrayAccess");
    sos.add_native_method("__construct", |iso, this, _| {
        iso.set_prop(this.unwrap(), "storage", PhpValue::empty_array());
        iso.set_prop(this.unwrap(), "info", PhpValue::empty_array());
        iso.set_prop(this.unwrap(), "pos", PhpValue::Int(0));
        Ok(PhpValue::Null)
    });
    sos.add_native_method("attach", spl_object_attach);
    sos.add_native_method("detach", spl_object_detach);
    sos.add_native_method("contains", |iso, this, ctx| {
        Ok(PhpValue::Bool(
            spl_index(&iso.get_prop(this.unwrap(), "storage"), &ctx.arg_or_null(0)).is_some(),
        ))
    });
    sos.add_native_method("count", |iso, this, _| {
        Ok(PhpValue::Int(array_len(
            &iso.get_prop(this.unwrap(), "storage"),
        )))
    });
    sos.add_native_method("rewind", |iso, this, _| {
        iso.set_prop(this.unwrap(), "pos", PhpValue::Int(0));
        Ok(PhpValue::Null)
    });
    sos.add_native_method("valid", |iso, this, _| {
        let pos = iso.get_prop(this.unwrap(), "pos").to_int();
        Ok(PhpValue::Bool(
            pos < array_len(&iso.get_prop(this.unwrap(), "storage")),
        ))
    });
    sos.add_native_method("current", |iso, this, _| {
        Ok(array_at(
            &iso.get_prop(this.unwrap(), "storage"),
            iso.get_prop(this.unwrap(), "pos").to_int(),
        )
        .1)
    });
    sos.add_native_method("key", |iso, this, _| Ok(iso.get_prop(this.unwrap(), "pos")));
    sos.add_native_method("next", |iso, this, _| {
        let pos = iso.get_prop(this.unwrap(), "pos").to_int() + 1;
        iso.set_prop(this.unwrap(), "pos", PhpValue::Int(pos));
        Ok(PhpValue::Null)
    });
    sos.add_native_method("offsetGet", |iso, this, ctx| {
        let id = this.unwrap();
        let storage = iso.get_prop(id, "storage");
        let Some(index) = spl_index(&storage, &ctx.arg_or_null(0)) else {
            return Err(iso.throw_error("UnexpectedValueException", "Object not found"));
        };
        let key = array_at(&storage, index as i64).0;
        Ok(array_get(&iso.get_prop(id, "info"), &key))
    });
    sos.add_native_method("getInfo", |iso, this, _| {
        let id = this.unwrap();
        let key = array_at(
            &iso.get_prop(id, "storage"),
            iso.get_prop(id, "pos").to_int(),
        )
        .0;
        Ok(array_get(&iso.get_prop(id, "info"), &key))
    });
    sos.add_native_method("setInfo", |iso, this, ctx| {
        let id = this.unwrap();
        let storage = iso.get_prop(id, "storage");
        let pos = iso.get_prop(id, "pos").to_int();
        if pos < 0 || pos >= array_len(&storage) {
            return Err(iso.throw_error("RuntimeException", "Called on invalid iterator"));
        }
        let key = array_at(&storage, pos).0;
        let mut data = match iso.get_prop(id, "info") {
            PhpValue::Array(a) => (*a).clone(),
            _ => PhpArray::new(),
        };
        data.insert(ArrayKey::from_value(&key), ctx.arg_or_null(0));
        iso.set_prop(id, "info", arr_val(data));
        Ok(PhpValue::Null)
    });
    sos.add_native_method("offsetSet", spl_object_attach);
    sos.add_native_method("offsetExists", |iso, this, ctx| {
        Ok(PhpValue::Bool(
            spl_index(&iso.get_prop(this.unwrap(), "storage"), &ctx.arg_or_null(0)).is_some(),
        ))
    });
    sos.add_native_method("offsetUnset", spl_object_detach);
    reg.register_class(sos);
}

fn attach_iterator(class: &mut ClassDef) {
    class.add_native_method("rewind", dir_rewind);
    class.add_native_method("valid", dir_valid);
    class.add_native_method("current", dir_current);
    class.add_native_method("key", dir_key);
    class.add_native_method("next", dir_next);
}

fn forward_iterator_call(
    iso: &mut RequestIsolate,
    inner: ObjectId,
    ctx: &mut CallContext,
) -> NativeResult {
    let name = ctx.arg_or_null(0).to_php_string();
    let mut args = Vec::new();
    let mut named = IndexMap::new();
    if let PhpValue::Array(a) = ctx.arg_or_null(1) {
        for (key, value) in a.iter() {
            match key {
                ArrayKey::Int(_) => args.push(value.clone()),
                ArrayKey::Str(key) => {
                    named.insert(key.to_string(), value.clone());
                }
            }
        }
    }
    iso.call_method_full(inner, &name, args, named)
        .map(|(v, _)| v)
}

fn attach_filter_iterator(class: &mut ClassDef) {
    class.add_native_method("getInnerIterator", |iso, this, _| {
        Ok(filter_inner(iso, this)
            .map(PhpValue::Object)
            .unwrap_or(PhpValue::Null))
    });
    class.add_native_method("__call", |iso, this, ctx| {
        let Some(inner) = filter_inner(iso, this) else {
            return Err(iso.throw_error("Error", "Iterator is not initialized"));
        };
        forward_iterator_call(iso, inner, ctx)
    });
    class.add_native_method("rewind", filter_rewind);
    class.add_native_method("valid", filter_valid);
    class.add_native_method("current", filter_current);
    class.add_native_method("key", filter_key);
    class.add_native_method("next", filter_next);
}

fn filter_inner(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<ObjectId> {
    match this.map(|id| iso.get_prop(id, "inner")) {
        Some(PhpValue::Object(id)) => Some(id),
        _ => None,
    }
}

fn filter_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let class = iso.object_class_lower(id);
    let recursive = iso.instance_of(&class, "recursivefilteriterator")
        || iso.instance_of(&class, "recursivecallbackfilteriterator");
    let filtered = iso.instance_of(&class, "filteriterator");
    let callback = iso.instance_of(&class, "callbackfilteriterator");
    let PhpValue::Object(mut inner) = ctx.arg_or_null(0) else {
        return Err(iso.throw_error(
            "TypeError",
            "Iterator constructor requires an iterator object",
        ));
    };
    if !filtered && iso.instance_of(&iso.object_class_lower(inner), "iteratoraggregate") {
        let PhpValue::Object(iterator) = iso.call_method(inner, "getIterator", vec![])? else {
            return Err(iso.throw_error(
                "UnexpectedValueException",
                "IteratorAggregate must return an iterator",
            ));
        };
        inner = iterator;
    }
    let required = if recursive {
        "recursiveiterator"
    } else {
        "iterator"
    };
    if !iso.instance_of(&iso.object_class_lower(inner), required) {
        return Err(iso.throw_error(
            "TypeError",
            "Iterator constructor received an incompatible iterator",
        ));
    }
    let cb = ctx.arg_or_null(1);
    if callback && !iso.prepare_callable(&cb)? {
        return Err(iso.throw_error(
            "TypeError",
            "CallbackFilterIterator requires a valid callback",
        ));
    }
    iso.set_prop(id, "inner", PhpValue::Object(inner));
    iso.set_prop(id, "callback", cb);
    Ok(PhpValue::Null)
}

fn callback_filter_accept(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(inner) = filter_inner(iso, this) else {
        return Err(iso.throw_error("Error", "Iterator is not initialized"));
    };
    let cb = iso.get_prop(id, "callback");
    let current = iso.call_method(inner, "current", vec![])?;
    let key = iso.call_method(inner, "key", vec![])?;
    iso.call_callable(&cb, vec![current, key, PhpValue::Object(inner)])
        .map(|v| PhpValue::Bool(v.is_truthy()))
}

fn filter_accept(
    iso: &mut RequestIsolate,
    this: ObjectId,
    _inner: ObjectId,
) -> Result<bool, VmSignal> {
    if !iso.instance_of(&iso.object_class_lower(this), "filteriterator") {
        return Ok(true);
    }
    iso.call_method(this, "accept", vec![])
        .map(|v| v.is_truthy())
}

fn filter_skip_rejected(iso: &mut RequestIsolate, this: ObjectId) -> Result<(), VmSignal> {
    let Some(inner) = filter_inner(iso, Some(this)) else {
        return Ok(());
    };
    while iso.call_method(inner, "valid", vec![])?.is_truthy() {
        iso.reserve_native(0)?;
        if filter_accept(iso, this, inner)? {
            break;
        }
        iso.call_method(inner, "next", vec![])?;
    }
    Ok(())
}

fn filter_rewind(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if let Some(inner) = filter_inner(iso, this) {
        iso.call_method(inner, "rewind", vec![])?;
        filter_skip_rejected(iso, id)?;
    }
    Ok(PhpValue::Null)
}

fn filter_valid(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.call_method(inner, "valid", vec![])
}

fn filter_current(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Null);
    };
    iso.call_method(inner, "current", vec![])
}

fn filter_key(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Null);
    };
    iso.call_method(inner, "key", vec![])
}

fn filter_next(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if let Some(inner) = filter_inner(iso, this) {
        iso.call_method(inner, "next", vec![])?;
        filter_skip_rejected(iso, id)?;
    }
    Ok(PhpValue::Null)
}

fn filter_has_children(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.call_method(inner, "hasChildren", vec![])
}

fn filter_get_children(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Null);
    };
    let child = iso.call_method(inner, "getChildren", vec![])?;
    let Some(this) = this else {
        return Ok(PhpValue::Null);
    };
    let class = iso.object_class_lower(this);
    let mut args = vec![child];
    if iso.instance_of(&class, "recursivecallbackfilteriterator") {
        args.push(iso.get_prop(this, "callback"));
    }
    let id = iso.instantiate(&class, args, IndexMap::new())?;
    Ok(PhpValue::Object(id))
}

fn regex_mode_error(iso: &mut RequestIsolate, where_: &str, arg: u32) -> VmSignal {
    iso.throw_error(
        "ValueError",
        &format!(
            "{where_}(): Argument #{arg} ($mode) must be RegexIterator::MATCH, RegexIterator::GET_MATCH, RegexIterator::ALL_MATCHES, RegexIterator::SPLIT, or RegexIterator::REPLACE"
        ),
    )
}

fn regex_validate_mode(
    iso: &mut RequestIsolate,
    where_: &str,
    arg: u32,
    mode: i64,
) -> Result<(), VmSignal> {
    if (REGEX_MATCH..=REGEX_REPLACE).contains(&mode) {
        Ok(())
    } else {
        Err(regex_mode_error(iso, where_, arg))
    }
}

fn regex_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let class = iso.object_class_lower(id);
    let recursive = iso.instance_of(&class, "recursiveregexiterator");
    let PhpValue::Object(inner) = ctx.arg_or_null(0) else {
        return Err(iso.throw_error(
            "TypeError",
            "RegexIterator::__construct(): Argument #1 ($iterator) must be of type Iterator, null given",
        ));
    };
    let required = if recursive {
        "recursiveiterator"
    } else {
        "iterator"
    };
    if !iso.instance_of(&iso.object_class_lower(inner), required) {
        return Err(iso.throw_error(
            "TypeError",
            "RegexIterator::__construct(): Argument #1 ($iterator) must be of type Iterator",
        ));
    }
    let pattern = arg_str(iso, ctx, 1)?;
    let mode = arg_int(ctx, 2, REGEX_MATCH);
    let flags = arg_int(ctx, 3, 0);
    let preg_flags = arg_int(ctx, 4, 0);
    let display = iso.class_display_name(&class);
    regex_validate_mode(iso, &format!("{display}::__construct"), 3, mode)?;
    if let Err(e) = crate::regex::compile(&pattern) {
        return Err(iso.throw_error(
            "InvalidArgumentException",
            &format!("{display}::__construct(): {e}"),
        ));
    }
    iso.set_prop(id, "inner", PhpValue::Object(inner));
    iso.set_prop(id, "regex", PhpValue::from_string(pattern));
    iso.set_prop(id, "regex_mode", PhpValue::Int(mode));
    iso.set_prop(id, "regex_flags", PhpValue::Int(flags));
    iso.set_prop(id, "regex_preg_flags", PhpValue::Int(preg_flags));
    iso.set_prop(id, "replacement", PhpValue::Null);
    iso.set_prop(id, "regex_has_result", PhpValue::Bool(false));
    iso.set_prop(id, "regex_result", PhpValue::Null);
    iso.set_prop(id, "regex_key_override", PhpValue::Bool(false));
    iso.set_prop(id, "regex_key", PhpValue::Null);
    Ok(PhpValue::Null)
}

fn regex_set_mode(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let mode = arg_int(ctx, 0, REGEX_MATCH);
    regex_validate_mode(iso, "RegexIterator::setMode", 1, mode)?;
    if let Some(id) = this {
        iso.set_prop(id, "regex_mode", PhpValue::Int(mode));
    }
    Ok(PhpValue::Null)
}

fn regex_clear_result(iso: &mut RequestIsolate, id: ObjectId) {
    iso.set_prop(id, "regex_has_result", PhpValue::Bool(false));
    iso.set_prop(id, "regex_result", PhpValue::Null);
    iso.set_prop(id, "regex_key_override", PhpValue::Bool(false));
    iso.set_prop(id, "regex_key", PhpValue::Null);
}

fn regex_store_result(iso: &mut RequestIsolate, id: ObjectId, value: PhpValue) {
    iso.set_prop(id, "regex_has_result", PhpValue::Bool(true));
    iso.set_prop(id, "regex_result", value);
}

fn regex_store_key(iso: &mut RequestIsolate, id: ObjectId, value: PhpValue) {
    iso.set_prop(id, "regex_key_override", PhpValue::Bool(true));
    iso.set_prop(id, "regex_key", value);
}

fn regex_accept(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    regex_clear_result(iso, id);
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let current = iso.call_method(inner, "current", vec![])?;
    let key = iso.call_method(inner, "key", vec![])?;
    let flags = iso.get_prop(id, "regex_flags").to_int();
    let mode = iso.get_prop(id, "regex_mode").to_int();
    let preg_flags = iso.get_prop(id, "regex_preg_flags").to_int();
    let pattern = iso.get_prop(id, "regex");
    let use_key = flags & REGEX_USE_KEY != 0;
    let subject_value = if use_key {
        key.clone()
    } else if matches!(current, PhpValue::Array(_)) {
        return Ok(PhpValue::Bool(false));
    } else {
        current.clone()
    };
    let subject = iso.to_str(&subject_value)?;
    let subject_val = PhpValue::from_string(&subject);
    let matched = match mode {
        REGEX_MATCH => {
            let (count, _) = iso.call_function_named(
                "preg_match",
                vec![pattern.clone(), subject_val],
                IndexMap::new(),
            )?;
            count.to_int() > 0
        }
        REGEX_GET_MATCH => {
            let (count, writebacks) = iso.call_function_named(
                "preg_match",
                vec![
                    pattern.clone(),
                    subject_val,
                    PhpValue::Null,
                    PhpValue::Int(preg_flags),
                ],
                IndexMap::new(),
            )?;
            let matches = writebacks
                .get(&2)
                .cloned()
                .unwrap_or_else(PhpValue::empty_array);
            regex_store_result(iso, id, matches);
            count.to_int() > 0
        }
        REGEX_ALL_MATCHES => {
            let (count, writebacks) = iso.call_function_named(
                "preg_match_all",
                vec![
                    pattern.clone(),
                    subject_val,
                    PhpValue::Null,
                    PhpValue::Int(preg_flags),
                ],
                IndexMap::new(),
            )?;
            let matches = writebacks
                .get(&2)
                .cloned()
                .unwrap_or_else(PhpValue::empty_array);
            regex_store_result(iso, id, matches);
            count.to_int() > 0
        }
        REGEX_SPLIT => {
            let (parts, _) = iso.call_function_named(
                "preg_split",
                vec![
                    pattern.clone(),
                    subject_val,
                    PhpValue::Int(-1),
                    PhpValue::Int(preg_flags),
                ],
                IndexMap::new(),
            )?;
            let count = match &parts {
                PhpValue::Array(a) => a.len(),
                _ => 0,
            };
            regex_store_result(iso, id, parts);
            count > 1
        }
        REGEX_REPLACE => {
            let replacement = iso.get_prop(id, "replacement");
            let (replaced, writebacks) = iso.call_function_named(
                "preg_replace",
                vec![
                    pattern.clone(),
                    replacement,
                    subject_val,
                    PhpValue::Int(-1),
                    PhpValue::Null,
                ],
                IndexMap::new(),
            )?;
            let count = writebacks.get(&4).map(PhpValue::to_int).unwrap_or(0);
            if use_key {
                regex_store_key(iso, id, replaced);
            } else {
                regex_store_result(iso, id, replaced);
            }
            count > 0
        }
        _ => return Err(regex_mode_error(iso, "RegexIterator::accept", 1)),
    };
    let matched = if flags & REGEX_INVERT_MATCH != 0 {
        !matched
    } else {
        matched
    };
    Ok(PhpValue::Bool(matched))
}

fn recursive_regex_accept(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let current = iso.call_method(inner, "current", vec![])?;
    if let PhpValue::Array(a) = &current {
        regex_clear_result(iso, id);
        return Ok(PhpValue::Bool(!a.is_empty()));
    }
    regex_accept(iso, Some(id), ctx)
}

fn regex_current(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if iso.get_prop(id, "regex_has_result").is_truthy() {
        return Ok(iso.get_prop(id, "regex_result"));
    }
    filter_current(iso, this, ctx)
}

fn regex_key(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if iso.get_prop(id, "regex_key_override").is_truthy() {
        return Ok(iso.get_prop(id, "regex_key"));
    }
    filter_key(iso, this, ctx)
}

fn regex_get_children(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(inner) = filter_inner(iso, this) else {
        return Ok(PhpValue::Null);
    };
    let child = iso.call_method(inner, "getChildren", vec![])?;
    let Some(this) = this else {
        return Ok(PhpValue::Null);
    };
    let class = iso.object_class_lower(this);
    let args = vec![
        child,
        iso.get_prop(this, "regex"),
        iso.get_prop(this, "regex_mode"),
        iso.get_prop(this, "regex_flags"),
        iso.get_prop(this, "regex_preg_flags"),
    ];
    let id = iso.instantiate(&class, args, IndexMap::new())?;
    let replacement = iso.get_prop(this, "replacement");
    iso.set_prop(id, "replacement", replacement);
    Ok(PhpValue::Object(id))
}

fn prop(iso: &RequestIsolate, this: Option<ObjectId>, name: &str) -> String {
    this.map(|id| iso.get_prop(id, name).to_php_string())
        .unwrap_or_default()
}

fn strp(iso: &RequestIsolate, this: Option<ObjectId>, name: &str) -> NativeResult {
    Ok(PhpValue::from_string(prop(iso, this, name)))
}

fn fileinfo_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    iso.set_prop(id, "pathname", ctx.arg_or_null(0));
    Ok(PhpValue::Null)
}

fn fileinfo_open_file(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let path = PhpValue::from_string(prop(iso, this, "pathname"));
    let mode = ctx.arg(0).cloned().unwrap_or(PhpValue::from_string("r"));
    let id = iso.instantiate("splfileobject", vec![path, mode], IndexMap::new())?;
    if let Some(src) = this {
        iso.set_prop(id, "subpath", iso.get_prop(src, "subpath"));
    }
    Ok(PhpValue::Object(id))
}

fn fileobj_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let path = ctx.arg_or_null(0);
    let mode = ctx.arg(1).cloned().unwrap_or(PhpValue::from_string("r"));
    iso.set_prop(id, "pathname", path.clone());
    iso.set_prop(id, "line", PhpValue::Int(0));
    let (handle, _) = iso.call_function_named("fopen", vec![path, mode], IndexMap::new())?;
    iso.set_prop(id, "handle", handle);
    Ok(PhpValue::Null)
}

fn fileobj_handle(iso: &RequestIsolate, this: Option<ObjectId>) -> PhpValue {
    this.map(|id| iso.get_prop(id, "handle"))
        .unwrap_or(PhpValue::Bool(false))
}

fn fileobj_eof(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let (v, _) =
        iso.call_function_named("feof", vec![fileobj_handle(iso, this)], IndexMap::new())?;
    Ok(v)
}

fn fileobj_fgets(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let (line, _) =
        iso.call_function_named("fgets", vec![fileobj_handle(iso, this)], IndexMap::new())?;
    if let Some(id) = this {
        let n = iso.get_prop(id, "line").to_int() + 1;
        iso.set_prop(id, "line", PhpValue::Int(n));
    }
    Ok(line)
}

fn fileobj_rewind(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let _ = iso.call_function_named("rewind", vec![fileobj_handle(iso, this)], IndexMap::new())?;
    if let Some(id) = this {
        iso.set_prop(id, "line", PhpValue::Int(0));
    }
    Ok(PhpValue::Null)
}

fn dir_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let path = arg_str(iso, ctx, 0)?;
    let flags = arg_int(ctx, 1, SKIP_DOTS);
    iso.set_prop(id, "pathname", PhpValue::from_string(&path));
    iso.set_prop(id, "flags", PhpValue::Int(flags));
    iso.set_prop(id, "subpath", PhpValue::from_string(""));
    let skip_dots = flags & SKIP_DOTS != 0 || flags == 0;
    let mut entries = Vec::new();
    if let Ok(rd) = iso.sandbox.fs_read_dir(&crate::fs::absolute(iso, &path)) {
        for ent in rd.flatten() {
            let name = ent.file_name();
            let name = name.to_string_lossy();
            if skip_dots && (name == "." || name == "..") {
                continue;
            }
            entries.push(Path::new(&path).join(name.as_ref()));
        }
    }
    entries.sort();
    let rid = iso.resources.insert(DirWalk { entries, pos: 0 });
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    dir_sync_current(iso, id);
    Ok(PhpValue::Null)
}

fn walk_mut(iso: &mut RequestIsolate, id: ObjectId) -> Option<&mut DirWalk> {
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<DirWalk>(rid)
}

fn dir_sync_current(iso: &mut RequestIsolate, id: ObjectId) {
    let path = walk_mut(iso, id).and_then(|w| {
        w.entries
            .get(w.pos.max(0) as usize)
            .map(|p| p.display().to_string())
    });
    if let Some(p) = path {
        iso.set_prop(id, "pathname", PhpValue::from_string(p));
    }
}

fn dir_rewind(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if let Some(w) = walk_mut(iso, id) {
        w.pos = 0;
    }
    dir_sync_current(iso, id);
    Ok(PhpValue::Null)
}

fn dir_valid(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Bool(false));
    };
    let ok = walk_mut(iso, id).is_some_and(|w| w.pos >= 0 && (w.pos as usize) < w.entries.len());
    Ok(PhpValue::Bool(ok))
}

fn dir_current(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    dir_sync_current(iso, id);
    let flags = iso.get_prop(id, "flags").to_int();
    if flags & CURRENT_AS_SELF != 0 {
        return Ok(PhpValue::Object(id));
    }
    if flags & CURRENT_AS_PATHNAME != 0 {
        return strp(iso, this, "pathname");
    }
    let class = iso.object_class_lower(id);
    if iso.instance_of(&class, "filesystemiterator") {
        let path = iso.get_prop(id, "pathname");
        let info = iso.instantiate("splfileinfo", vec![path], IndexMap::new())?;
        return Ok(PhpValue::Object(info));
    }
    Ok(PhpValue::Object(id))
}

fn dir_key(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    dir_sync_current(iso, id);
    strp(iso, this, "pathname")
}

fn dir_next(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    if let Some(w) = walk_mut(iso, id) {
        w.pos += 1;
    }
    dir_sync_current(iso, id);
    Ok(PhpValue::Null)
}

fn current_path(iso: &RequestIsolate, this: Option<ObjectId>) -> Option<PathBuf> {
    let p = prop(iso, this, "pathname");
    if p.is_empty() {
        None
    } else {
        Some(PathBuf::from(p))
    }
}

fn current_name(iso: &RequestIsolate, this: Option<ObjectId>) -> String {
    current_path(iso, this)
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

#[derive(Clone)]
struct WalkFrame {
    id: ObjectId,
    phase: u8,
    children: bool,
}
struct FlatWalk {
    root: ObjectId,
    mode: i64,
    /// PHP `setMaxDepth()`: `-1` means unlimited.
    max_depth: i64,
    stack: Vec<WalkFrame>,
    ready: bool,
}
impl PhpResource for FlatWalk {
    fn owned_objects(&self) -> Vec<ObjectId> {
        std::iter::once(self.root)
            .chain(self.stack.iter().map(|frame| frame.id))
            .collect()
    }
    fn estimated_bytes(&self) -> usize {
        self.stack.len() * 32
    }
    fn resource_type(&self) -> &'static str {
        "recursive-iterator"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
fn flat_mut(iso: &mut RequestIsolate, id: ObjectId) -> Option<&mut FlatWalk> {
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<FlatWalk>(rid)
}
fn rii_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let PhpValue::Object(root) = ctx.arg_or_null(0) else {
        return Err(iso.throw_error(
            "TypeError",
            "RecursiveIteratorIterator requires a RecursiveIterator",
        ));
    };
    if !iso.instance_of(&iso.object_class_lower(root), "recursiveiterator") {
        return Err(iso.throw_error(
            "InvalidArgumentException",
            "An instance of RecursiveIterator is required",
        ));
    }
    let mode = arg_int(ctx, 1, LEAVES_ONLY);
    if !(LEAVES_ONLY..=CHILD_FIRST).contains(&mode) {
        return Err(iso.throw_error("ValueError", "Invalid recursive iterator mode"));
    }
    let rid = iso.resources.insert(FlatWalk {
        root,
        mode,
        max_depth: -1,
        stack: Vec::new(),
        ready: false,
    });
    iso.arena
        .get_mut(id)
        .unwrap()
        .set_native_resource(Some(rid));
    rii_rewind(iso, this, ctx)
}
// Keep the actual iterator chain alive and positioned. Eager flattening loses
// subiterator state, keys, lazy side effects, and user iterator exceptions.
fn rii_seek(iso: &mut RequestIsolate, id: ObjectId) -> Result<(), VmSignal> {
    let (mut stack, mode, max_depth) = {
        let w = flat_mut(iso, id).unwrap();
        w.ready = false;
        // Callbacks may collect cycles. Leave the ancestor chain visible to
        // the heap walker and publish each new child before calling rewind.
        (w.stack.clone(), w.mode, w.max_depth)
    };
    let result = (|| {
        loop {
            let depth = stack.len() as i64;
            let Some(frame) = stack.last_mut() else {
                break;
            };
            if !iso.call_method(frame.id, "valid", vec![])?.is_truthy() {
                stack.pop();
                continue;
            }
            if frame.phase == 0 {
                let at_limit = max_depth >= 0 && depth > max_depth;
                frame.children = !at_limit
                    && iso
                        .call_method(frame.id, "hasChildren", vec![])?
                        .is_truthy();
                frame.phase = 1;
                if mode == SELF_FIRST || !frame.children {
                    return Ok(true);
                }
            }
            if frame.phase == 1 {
                frame.phase = 2;
                if frame.children {
                    if stack.len() >= 128 {
                        return Err(iso.throw_error(
                            "RuntimeException",
                            "Recursive iterator depth limit exceeded",
                        ));
                    }
                    let parent = stack.last().unwrap().id;
                    let child = iso.call_method(parent, "getChildren", vec![])?;
                    let PhpValue::Object(child) = child else {
                        return Err(iso.throw_error(
                            "UnexpectedValueException",
                            "getChildren() must return a RecursiveIterator",
                        ));
                    };
                    stack.push(WalkFrame {
                        id: child,
                        phase: 0,
                        children: false,
                    });
                    flat_mut(iso, id).unwrap().stack.clone_from(&stack);
                    iso.call_method(child, "rewind", vec![])?;
                    continue;
                }
            }
            let frame = stack.last_mut().unwrap();
            if frame.phase == 2 {
                frame.phase = 3;
                if mode == CHILD_FIRST && frame.children {
                    return Ok(true);
                }
            }
            iso.call_method(frame.id, "next", vec![])?;
            frame.phase = 0;
        }
        Ok(false)
    })();
    let w = flat_mut(iso, id).unwrap();
    w.stack = stack;
    w.ready = result.as_ref().copied().unwrap_or(false);
    result.map(|_| ())
}
fn rii_rewind(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let root = flat_mut(iso, id).unwrap().root;
    iso.call_method(root, "rewind", vec![])?;
    flat_mut(iso, id).unwrap().stack = vec![WalkFrame {
        id: root,
        phase: 0,
        children: false,
    }];
    rii_seek(iso, id)?;
    Ok(PhpValue::Null)
}
fn rii_valid(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Bool(
        this.and_then(|id| flat_mut(iso, id))
            .is_some_and(|w| w.ready),
    ))
}
fn rii_current(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    match this
        .and_then(|id| flat_mut(iso, id))
        .filter(|w| w.ready)
        .and_then(|w| w.stack.last())
        .map(|f| f.id)
    {
        Some(id) => iso.call_method(id, "current", vec![]),
        None => Ok(PhpValue::Null),
    }
}
fn rii_key(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    match this
        .and_then(|id| flat_mut(iso, id))
        .filter(|w| w.ready)
        .and_then(|w| w.stack.last())
        .map(|f| f.id)
    {
        Some(id) => iso.call_method(id, "key", vec![]),
        None => Ok(PhpValue::Null),
    }
}
fn rii_next(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    if let Some(id) = this {
        rii_seek(iso, id)?;
    }
    Ok(PhpValue::Null)
}

fn array_object_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let storage = match ctx.arg(0) {
        Some(PhpValue::Array(_)) => ctx.arg_or_null(0),
        Some(PhpValue::Object(_)) => ctx.arg_or_null(0),
        Some(other) => PhpValue::from_array({
            let mut a = PhpArray::new();
            a.push(other.clone());
            a
        }),
        None => PhpValue::empty_array(),
    };
    iso.set_prop(id, "storage", storage);
    Ok(PhpValue::Null)
}

fn array_iterator_storage(iso: &RequestIsolate, id: ObjectId) -> PhpValue {
    let value = iso.get_prop(id, "storage");
    if let PhpValue::Object(object) = value {
        let mut array = PhpArray::new();
        for (key, value) in iso.iter_properties(object) {
            if !key.starts_with('\0') {
                array.insert(key.as_str(), value);
            }
        }
        PhpValue::from_array(array)
    } else {
        value
    }
}

fn array_iterator_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    array_object_construct(iso, this, ctx)?;
    if let Some(id) = this {
        iso.set_prop(id, "pos", PhpValue::Int(0));
        iso.set_prop(id, "flags", PhpValue::Int(arg_int(ctx, 1, 0)));
    }
    Ok(PhpValue::Null)
}

fn array_object_offset_get(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this.unwrap();
    let key = iso.array_key(&ctx.arg_or_null(0))?;
    let path = phc_vm::eval::LPath {
        base: phc_vm::eval::LBase::Prop(id, "storage".into()),
        dims: vec![Some(key)],
    };
    if ctx.wants_reference {
        ctx.return_reference = Some(iso.make_path_ref(&path)?);
    }
    Ok(iso.read_path(&path).unwrap_or_default())
}
fn array_object_offset_set(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let key = ctx.arg_or_null(0);
    let key = if key.is_null() {
        None
    } else {
        Some(iso.array_key(&key)?)
    };
    iso.write_path(
        &phc_vm::eval::LPath {
            base: phc_vm::eval::LBase::Prop(this.unwrap(), "storage".into()),
            dims: vec![key],
        },
        ctx.arg_or_null(1),
    )?;
    Ok(PhpValue::Null)
}

fn array_object_offset_unset(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let mut arr = match iso.get_prop(id, "storage") {
        PhpValue::Array(a) => (*a).clone(),
        _ => return Ok(PhpValue::Null),
    };
    arr.remove(&ArrayKey::from_value(&ctx.arg_or_null(0)));
    iso.set_prop(id, "storage", PhpValue::from_array(arr));
    Ok(PhpValue::Null)
}

fn array_object_append(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let mut arr = match iso.get_prop(id, "storage") {
        PhpValue::Array(a) => (*a).clone(),
        _ => PhpArray::new(),
    };
    arr.push(ctx.arg_or_null(0));
    iso.set_prop(id, "storage", PhpValue::from_array(arr));
    Ok(PhpValue::Null)
}

fn array_len(v: &PhpValue) -> i64 {
    match v {
        PhpValue::Array(a) => a.len() as i64,
        _ => 0,
    }
}

fn array_get(v: &PhpValue, key: &PhpValue) -> PhpValue {
    match v {
        PhpValue::Array(a) => a
            .get(&ArrayKey::from_value(key))
            .cloned()
            .unwrap_or(PhpValue::Null),
        _ => PhpValue::Null,
    }
}

fn array_has(v: &PhpValue, key: &PhpValue) -> bool {
    match v {
        PhpValue::Array(a) => a.contains_key(&ArrayKey::from_value(key)),
        _ => false,
    }
}

fn array_at(v: &PhpValue, idx: i64) -> (PhpValue, PhpValue) {
    match v {
        PhpValue::Array(a) => a
            .iter()
            .nth(idx.max(0) as usize)
            .map(|(k, val)| (k.to_php_value(), val.clone()))
            .unwrap_or((PhpValue::Null, PhpValue::Null)),
        _ => (PhpValue::Null, PhpValue::Null),
    }
}

fn spl_index(storage: &PhpValue, obj: &PhpValue) -> Option<usize> {
    match storage {
        PhpValue::Array(a) => a.iter().position(|(_, v)| v.strict_eq(obj)),
        _ => None,
    }
}

fn spl_object_attach(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let obj = ctx.arg_or_null(0);
    let mut arr = match iso.get_prop(id, "storage") {
        PhpValue::Array(a) => (*a).clone(),
        _ => PhpArray::new(),
    };
    let key = if let Some(index) = spl_index(&PhpValue::from_array(arr.clone()), &obj) {
        arr.keys().nth(index).expect("stored index")
    } else {
        let key = ArrayKey::Int(arr.next_integer_key());
        arr.push(obj);
        iso.set_prop(id, "storage", PhpValue::from_array(arr));
        key
    };
    let mut data = match iso.get_prop(id, "info") {
        PhpValue::Array(a) => (*a).clone(),
        _ => PhpArray::new(),
    };
    data.insert(key, ctx.arg_or_null(1));
    iso.set_prop(id, "info", arr_val(data));
    Ok(PhpValue::Null)
}

fn spl_object_detach(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let obj = ctx.arg_or_null(0);
    let mut arr = match iso.get_prop(id, "storage") {
        PhpValue::Array(a) => (*a).clone(),
        _ => return Ok(PhpValue::Null),
    };
    if let Some(i) = spl_index(&PhpValue::from_array(arr.clone()), &obj) {
        let keys: Vec<_> = arr.keys().collect();
        if let Some(k) = keys.get(i) {
            arr.remove(k);
            if let PhpValue::Array(data) = iso.get_prop(id, "info") {
                let mut data = (*data).clone();
                data.remove(k);
                iso.set_prop(id, "info", arr_val(data));
            }
        }
        iso.set_prop(id, "storage", PhpValue::from_array(arr));
    }
    Ok(PhpValue::Null)
}

fn attach_heap_methods(def: &mut ClassDef, with_priority: bool) {
    def.add_native_method("__construct", heap_construct);
    def.add_native_method(
        "insert",
        if with_priority {
            pq_insert
        } else {
            heap_insert
        },
    );
    def.add_native_method("extract", heap_extract);
    def.add_native_method("top", heap_top);
    def.add_native_method("count", heap_count);
    def.add_native_method("isEmpty", heap_is_empty);
    def.add_native_method("rewind", heap_rewind);
    def.add_native_method("valid", heap_valid);
    def.add_native_method("current", heap_current);
    def.add_native_method("key", heap_key);
    def.add_native_method("next", heap_next);
}

fn heap_kind_for(class: &str) -> HeapKind {
    let c = class.to_ascii_lowercase();
    if c.contains("priorityqueue") {
        HeapKind::Priority
    } else if c.contains("minheap") {
        HeapKind::Min
    } else {
        HeapKind::Max
    }
}

fn heap_construct(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = this else {
        return Ok(PhpValue::Null);
    };
    let kind = heap_kind_for(&iso.object_class_lower(id));
    let rid = iso.resources.insert(HeapStore {
        items: Vec::new(),
        flags: EXTR_DATA,
        kind,
        iter_key: 0,
    });
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Null)
}

fn heap_of(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<&mut HeapStore> {
    let id = this?;
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<HeapStore>(rid)
}

fn heap_ensure(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Option<ObjectId> {
    let id = this?;
    if heap_of(iso, Some(id)).is_none() {
        let _ = heap_construct(iso, Some(id), &mut CallContext::new(Vec::new(), false, 0));
    }
    Some(id)
}

fn heap_compare_max(
    iso: &mut RequestIsolate,
    _: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Int(
        match iso.compare_values(&ctx.arg_or_null(0), &ctx.arg_or_null(1)) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        },
    ))
}

fn heap_compare_min(
    iso: &mut RequestIsolate,
    _: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Int(
        match iso.compare_values(&ctx.arg_or_null(0), &ctx.arg_or_null(1)) {
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => -1,
        },
    ))
}

fn heap_insert(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = heap_ensure(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let value = ctx.arg_or_null(0);
    if let Some(h) = heap_of(iso, Some(id)) {
        h.items.push((value, PhpValue::Int(0)));
    }
    Ok(PhpValue::Bool(true))
}

fn pq_insert(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(id) = heap_ensure(iso, this) else {
        return Ok(PhpValue::Bool(false));
    };
    let value = ctx.arg_or_null(0);
    let priority = ctx.arg(1).cloned().unwrap_or(PhpValue::Int(0));
    if let Some(h) = heap_of(iso, Some(id)) {
        h.items.push((value, priority));
    }
    Ok(PhpValue::Bool(true))
}

fn heap_payload(
    iso: &RequestIsolate,
    id: ObjectId,
    value: PhpValue,
    priority: PhpValue,
) -> PhpValue {
    let flags = iso
        .arena
        .get(id)
        .and_then(|o| o.native_resource())
        .and_then(|rid| iso.resources.get_downcast::<HeapStore>(rid))
        .map(|h| h.flags)
        .unwrap_or(EXTR_DATA);
    let kind = iso
        .arena
        .get(id)
        .and_then(|o| o.native_resource())
        .and_then(|rid| iso.resources.get_downcast::<HeapStore>(rid))
        .map(|h| h.kind)
        .unwrap_or(HeapKind::Max);
    if kind != HeapKind::Priority {
        return value;
    }
    match flags {
        EXTR_PRIORITY => priority,
        EXTR_BOTH => {
            let mut arr = PhpArray::new();
            arr.insert("data", value);
            arr.insert("priority", priority);
            arr_val(arr)
        }
        _ => value,
    }
}

fn heap_best_index(iso: &mut RequestIsolate, id: ObjectId) -> Result<Option<usize>, VmSignal> {
    let (items, kind) = match heap_of(iso, Some(id)) {
        Some(h) if !h.items.is_empty() => (h.items.clone(), h.kind),
        _ => return Ok(None),
    };
    let mut best = 0usize;
    for i in 1..items.len() {
        let (a, b) = match kind {
            HeapKind::Priority => (items[best].1.clone(), items[i].1.clone()),
            _ => (items[best].0.clone(), items[i].0.clone()),
        };
        let c = iso.call_method(id, "compare", vec![a, b])?.to_int();
        if c < 0 {
            best = i;
        }
    }
    Ok(Some(best))
}

fn heap_extract(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    let Some(id) = heap_ensure(iso, this) else {
        return Ok(PhpValue::Null);
    };
    let Some(idx) = heap_best_index(iso, id)? else {
        return Err(iso.throw_error("RuntimeException", "Can't extract from an empty heap"));
    };
    let (value, priority) = {
        let h = heap_of(iso, Some(id)).expect("heap");
        h.iter_key += 1;
        h.items.remove(idx)
    };
    Ok(heap_payload(iso, id, value, priority))
}

fn heap_top(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    let Some(id) = heap_ensure(iso, this) else {
        return Ok(PhpValue::Null);
    };
    let Some(idx) = heap_best_index(iso, id)? else {
        return Err(iso.throw_error("RuntimeException", "Can't peek at an empty heap"));
    };
    let (value, priority) = heap_of(iso, Some(id))
        .and_then(|h| h.items.get(idx).cloned())
        .unwrap_or((PhpValue::Null, PhpValue::Null));
    Ok(heap_payload(iso, id, value, priority))
}

fn heap_count(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Int(
        heap_of(iso, this)
            .map(|h| h.items.len() as i64)
            .unwrap_or(0),
    ))
}

fn heap_is_empty(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Bool(
        heap_of(iso, this).is_none_or(|h| h.items.is_empty()),
    ))
}

fn heap_rewind(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    if let Some(h) = heap_of(iso, this) {
        h.iter_key = 0;
    }
    Ok(PhpValue::Null)
}

fn heap_valid(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    _: &mut CallContext,
) -> NativeResult {
    Ok(PhpValue::Bool(
        heap_of(iso, this).is_some_and(|h| !h.items.is_empty()),
    ))
}

fn heap_current(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    heap_top(iso, this, ctx)
}

fn heap_key(iso: &mut RequestIsolate, this: Option<ObjectId>, _: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(
        heap_of(iso, this).map(|h| h.iter_key).unwrap_or(0),
    ))
}

fn heap_next(
    iso: &mut RequestIsolate,
    this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let _ = heap_extract(iso, this, ctx)?;
    Ok(PhpValue::Null)
}

fn iterator_to_array(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let it = ctx.arg_or_null(0);
    let use_keys = ctx.arg(1).map(PhpValue::is_truthy).unwrap_or(true);
    let mut out = PhpArray::new();
    match it {
        PhpValue::Array(a) => {
            for (k, v) in a.iter() {
                if use_keys {
                    out.insert(k.clone(), v.clone());
                } else {
                    out.push(v.clone());
                }
            }
        }
        PhpValue::Object(id) => {
            iso.call_method(id, "rewind", vec![])?;
            while iso.call_method(id, "valid", vec![])?.is_truthy() {
                let v = iso.call_method(id, "current", vec![])?;
                if use_keys {
                    let k = iso.call_method(id, "key", vec![])?;
                    out.insert(ArrayKey::from_value(&k), v);
                } else {
                    out.push(v);
                }
                iso.call_method(id, "next", vec![])?;
            }
        }
        _ => {}
    }
    Ok(arr_val(out))
}

fn iterator_count(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let arr = iterator_to_array(iso, ctx)?;
    Ok(PhpValue::Int(array_len(&arr)))
}

fn introspection_class(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    function: &str,
) -> Result<Option<String>, VmSignal> {
    if let PhpValue::Object(id) = ctx.arg_or_null(0) {
        return Ok(Some(iso.object_class_lower(id)));
    }
    let name = ctx.arg_or_null(0).to_php_string();
    let key = iso.canonical_class_key(&name.trim_start_matches('\\').to_ascii_lowercase());
    if iso.class_def(&key).is_some() {
        return Ok(Some(key));
    }
    if ctx.arg(1).is_none_or(PhpValue::is_truthy)
        && let Some(key) = iso.ensure_class(&name)?
    {
        return Ok(Some(key));
    }
    iso.warn(&format!(
        "{function}(): Class {name} does not exist and could not be loaded"
    ))?;
    Ok(None)
}

fn class_implements(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(name) = introspection_class(iso, ctx, "class_implements")? else {
        return Ok(PhpValue::Bool(false));
    };
    let mut arr = PhpArray::new();
    for name in phc_vm::reflection::collect_class_interfaces(iso, &name) {
        arr.insert(name.clone(), PhpValue::from_string(name));
    }
    Ok(arr_val(arr))
}

fn class_parents(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(name) = introspection_class(iso, ctx, "class_parents")? else {
        return Ok(PhpValue::Bool(false));
    };
    let mut arr = PhpArray::new();
    let mut current = iso
        .class_def(&name)
        .filter(|c| !c.is_interface)
        .and_then(|c| c.parent.clone());
    let mut seen = std::collections::HashSet::new();
    while let Some(parent) = current {
        let key = iso.canonical_class_key(&parent.to_ascii_lowercase());
        if !seen.insert(key.clone()) {
            break;
        }
        let display = iso.class_display_name(&key);
        arr.insert(display.clone(), PhpValue::from_string(display));
        current = iso.class_def(&key).and_then(|c| c.parent.clone());
    }
    Ok(arr_val(arr))
}

fn spl_object_id(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    match ctx.arg_or_null(0) {
        PhpValue::Object(id) => Ok(PhpValue::Int(phc_vm::builtins::object_handle(id))),
        _ => Ok(PhpValue::Int(0)),
    }
}

fn spl_object_hash(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    match ctx.arg_or_null(0) {
        PhpValue::Object(id) => Ok(PhpValue::from_string(format!(
            "{:032x}",
            phc_vm::builtins::object_handle(id)
        ))),
        _ => Ok(PhpValue::from_string("")),
    }
}
