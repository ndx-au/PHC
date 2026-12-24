#![forbid(unsafe_code)]

mod string;
pub use string::PhpString;
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<PhpString>() == 16);
    assert!(std::mem::size_of::<PhpValue>() == 16);
    assert!(std::mem::size_of::<ArrayKey>() == 16);
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use slotmap::new_key_type;
use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;
use thiserror::Error;

new_key_type! {
    pub struct ObjectId;
    pub struct ResourceId;
    pub struct ClosureId;
    pub struct RefId;
}

/// Stable merge sort that never panics, even when `cmp` is not a total order (user `usort`
/// callbacks, NaN, PHP 8 mixed-type comparisons). The first comparator error aborts the sort.
pub fn merge_sort_by<T, E, F>(items: Vec<T>, mut cmp: F) -> Result<Vec<T>, E>
where
    F: FnMut(&T, &T) -> Result<Ordering, E>,
{
    fn go<T, E, F: FnMut(&T, &T) -> Result<Ordering, E>>(
        mut items: Vec<T>,
        cmp: &mut F,
    ) -> Result<Vec<T>, E> {
        if items.len() <= 1 {
            return Ok(items);
        }
        let right = items.split_off(items.len() / 2);
        let left = go(items, cmp)?;
        let right = go(right, cmp)?;
        let mut out = Vec::with_capacity(left.len() + right.len());
        let mut l = left.into_iter().peekable();
        let mut r = right.into_iter().peekable();
        while let (Some(a), Some(b)) = (l.peek(), r.peek()) {
            if cmp(b, a)? == Ordering::Less {
                out.extend(r.next());
            } else {
                out.extend(l.next());
            }
        }
        out.extend(l);
        out.extend(r);
        Ok(out)
    }
    go(items, &mut cmp)
}

// ----- binary-safe strings -----
//
// PHP strings are byte strings, PHC strings are UTF-8. Bytes that are not part of valid UTF-8
// are carried as code points U+10FF00 + byte (inside Supplementary Private Use Area-B), which
// round-trips losslessly through `php_bytes` / `string_from_bytes`.

const BYTE_ESCAPE_BASE: u32 = 0x10_FF00;

fn escaped_byte(c: char) -> Option<u8> {
    let cp = c as u32;
    if (BYTE_ESCAPE_BASE + 0x80..=BYTE_ESCAPE_BASE + 0xFF).contains(&cp) {
        Some((cp - BYTE_ESCAPE_BASE) as u8)
    } else {
        None
    }
}

/// The PHP byte sequence a PHC string represents.
pub fn php_bytes(s: &str) -> std::borrow::Cow<'_, [u8]> {
    // Escaped bytes encode as F4 8F BE/BF xx in UTF-8; F4 never appears otherwise in practice.
    if !s.as_bytes().contains(&0xF4) {
        return std::borrow::Cow::Borrowed(s.as_bytes());
    }
    let mut out = Vec::with_capacity(s.len());
    let mut buf = [0u8; 4];
    for c in s.chars() {
        match escaped_byte(c) {
            Some(b) => out.push(b),
            None => out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Builds a PHC string from arbitrary PHP bytes (lossless; see `php_bytes`).
pub fn string_from_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) if !s.as_bytes().contains(&0xF4) => s.to_string(),
        _ => {
            let mut out = String::with_capacity(bytes.len());
            let mut rest = bytes;
            while !rest.is_empty() {
                match std::str::from_utf8(rest) {
                    Ok(valid) => {
                        push_unescaped(&mut out, valid);
                        break;
                    }
                    Err(e) => {
                        let (valid, after) = rest.split_at(e.valid_up_to());
                        push_unescaped(&mut out, std::str::from_utf8(valid).unwrap_or_default());
                        let bad = e.error_len().unwrap_or(after.len()).max(1);
                        for &b in &after[..bad] {
                            out.push(
                                char::from_u32(BYTE_ESCAPE_BASE + b as u32).unwrap_or('\u{FFFD}'),
                            );
                        }
                        rest = &after[bad..];
                    }
                }
            }
            out
        }
    }
}

fn push_unescaped(out: &mut String, valid: &str) {
    // A literal escape-range code point in input bytes must itself be escaped byte-by-byte.
    for c in valid.chars() {
        if escaped_byte(c).is_some() {
            let mut buf = [0u8; 4];
            for &b in c.encode_utf8(&mut buf).as_bytes() {
                out.push(char::from_u32(BYTE_ESCAPE_BASE + b as u32).unwrap_or('\u{FFFD}'));
            }
        } else {
            out.push(c);
        }
    }
}

/// PHP `strlen`: byte length.
pub fn php_strlen(s: &str) -> usize {
    php_bytes(s).len()
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TypeError {
    #[error("TypeError: Cannot convert value of type {from} to {to}")]
    InvalidCoercion { from: &'static str, to: String },
    #[error(
        "TypeError: Argument #{arg_index} ({param_name}) must be of type {expected}, {given} given"
    )]
    ArgumentTypeMismatch {
        arg_index: usize,
        param_name: String,
        expected: String,
        given: String,
    },
    #[error("DivisionByZeroError: Division by zero")]
    DivisionByZero,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArrayKey {
    Int(i64),
    Str(PhpString),
}

impl ArrayKey {
    pub fn from_str_canonical(s: &str) -> Self {
        if let Some(int_key) = parse_canonical_php_int_key(s) {
            ArrayKey::Int(int_key)
        } else {
            ArrayKey::Str(PhpString::from(s))
        }
    }

    pub fn from_value(val: &PhpValue) -> Self {
        match val {
            PhpValue::Null => ArrayKey::Str(PhpString::from("")),
            PhpValue::Bool(b) => ArrayKey::Int(if *b { 1 } else { 0 }),
            PhpValue::Int(i) => ArrayKey::Int(*i),
            PhpValue::Float(f) => ArrayKey::Int(*f as i64),
            PhpValue::String(s) => s
                .as_str()
                .and_then(parse_canonical_php_int_key)
                .map(Self::Int)
                .unwrap_or_else(|| Self::Str(s.clone())),
            PhpValue::Array(_)
            | PhpValue::Object(_)
            | PhpValue::Closure(_)
            | PhpValue::Resource(_) => ArrayKey::Str(PhpString::from(val.to_php_string())),
        }
    }

    pub fn to_php_value(&self) -> PhpValue {
        match self {
            ArrayKey::Int(i) => PhpValue::Int(*i),
            ArrayKey::Str(s) => PhpValue::String(s.clone()),
        }
    }
}

impl fmt::Display for ArrayKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArrayKey::Int(i) => write!(f, "{i}"),
            ArrayKey::Str(s) => write!(f, "{s}"),
        }
    }
}

impl From<i64> for ArrayKey {
    fn from(v: i64) -> Self {
        ArrayKey::Int(v)
    }
}

impl From<&str> for ArrayKey {
    fn from(s: &str) -> Self {
        Self::from_str_canonical(s)
    }
}

impl From<String> for ArrayKey {
    fn from(s: String) -> Self {
        Self::from_str_canonical(&s)
    }
}

fn parse_canonical_php_int_key(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    if s == "0" {
        return Some(0);
    }
    let bytes = s.as_bytes();
    let start = if bytes[0] == b'-' {
        if bytes.len() < 2 || bytes[1] == b'0' {
            return None;
        }
        1
    } else {
        if bytes[0] == b'0' {
            return None;
        }
        0
    };
    if !bytes[start..].iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// Ordered hash map representing a PHP array with Copy-on-Write semantics when wrapped in `Arc<PhpArray>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhpArray {
    entries: IndexMap<ArrayKey, PhpValue>,
    next_int_key: i64,
    #[serde(skip)]
    cursor: usize,
    #[serde(skip)]
    references: IndexMap<ArrayKey, RefId>,
}

impl PartialEq for PhpArray {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.next_int_key == other.next_int_key
            && self.references == other.references
    }
}

/// Deeply nested arrays are released iteratively so dropping one cannot overflow the stack.
impl Drop for PhpArray {
    fn drop(&mut self) {
        fn uniquely_owned(v: &PhpValue) -> bool {
            matches!(v, PhpValue::Array(a) if Arc::strong_count(a) == 1)
        }
        if !self.entries.values().any(uniquely_owned) {
            return;
        }
        let mut pending: Vec<PhpArray> = Vec::new();
        let take = |entries: &mut IndexMap<ArrayKey, PhpValue>, pending: &mut Vec<PhpArray>| {
            for (_, v) in entries.drain(..) {
                if let PhpValue::Array(a) = v
                    && let Ok(inner) = Arc::try_unwrap(a)
                {
                    pending.push(inner);
                }
            }
        };
        take(&mut self.entries, &mut pending);
        while let Some(mut arr) = pending.pop() {
            take(&mut arr.entries, &mut pending);
        }
    }
}

impl PhpArray {
    pub fn new() -> Self {
        Self {
            entries: IndexMap::new(),
            next_int_key: 0,
            cursor: 0,
            references: IndexMap::new(),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: IndexMap::with_capacity(cap),
            next_int_key: 0,
            cursor: 0,
            references: IndexMap::new(),
        }
    }

    pub fn from_vec(values: Vec<PhpValue>) -> Self {
        let mut arr = Self::with_capacity(values.len());
        for v in values {
            arr.push(v);
        }
        arr
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, value: PhpValue) {
        let key = ArrayKey::Int(self.next_int_key);
        self.next_int_key = self.next_int_key.saturating_add(1);
        self.entries.insert(key, value);
    }

    pub fn insert(&mut self, key: impl Into<ArrayKey>, value: PhpValue) {
        let key = key.into();
        if let ArrayKey::Int(k) = key
            && k >= self.next_int_key
        {
            self.next_int_key = k.saturating_add(1);
        }
        self.entries.insert(key, value);
    }

    pub fn reference(&self, key: &ArrayKey) -> Option<RefId> {
        self.references.get(key).copied()
    }
    pub fn unbind_reference(&mut self, key: &ArrayKey) {
        self.references.shift_remove(key);
    }
    pub fn bind_reference(&mut self, key: ArrayKey, id: RefId) {
        self.references.insert(key, id);
    }
    pub fn reference_slots(&self) -> impl Iterator<Item = (&ArrayKey, &RefId)> {
        self.references.iter()
    }
    pub fn next_integer_key(&self) -> i64 {
        self.next_int_key
    }

    pub fn get(&self, key: &ArrayKey) -> Option<&PhpValue> {
        self.entries.get(key)
    }

    pub fn get_str(&self, key: &str) -> Option<&PhpValue> {
        self.entries.get(&ArrayKey::from_str_canonical(key))
    }

    pub fn get_int(&self, key: i64) -> Option<&PhpValue> {
        self.entries.get(&ArrayKey::Int(key))
    }

    pub fn get_mut(&mut self, key: &ArrayKey) -> Option<&mut PhpValue> {
        self.entries.get_mut(key)
    }

    /// Returns a mutable slot for `key`, inserting `null` when absent (PHP auto-vivification).
    pub fn get_or_insert_null(&mut self, key: ArrayKey) -> &mut PhpValue {
        if let ArrayKey::Int(k) = key
            && k >= self.next_int_key
        {
            self.next_int_key = k.saturating_add(1);
        }
        self.entries.entry(key).or_insert(PhpValue::Null)
    }

    /// Appends `null` with the next integer key and returns a mutable slot for it (`$a[] = ...`).
    pub fn push_get_mut(&mut self) -> &mut PhpValue {
        let key = ArrayKey::Int(self.next_int_key);
        self.next_int_key = self.next_int_key.saturating_add(1);
        self.entries.entry(key).or_insert(PhpValue::Null)
    }

    pub fn cursor_entry(&self) -> Option<(&ArrayKey, &PhpValue)> {
        self.entries.get_index(self.cursor)
    }

    pub fn reset_cursor(&mut self) {
        self.cursor = 0;
    }
    pub fn end_cursor(&mut self) {
        self.cursor = self.len().checked_sub(1).unwrap_or(usize::MAX);
    }
    pub fn advance_cursor(&mut self, forward: bool) {
        if self.cursor_entry().is_some() {
            self.cursor = if forward {
                self.cursor
                    .checked_add(1)
                    .filter(|i| *i < self.len())
                    .unwrap_or(usize::MAX)
            } else {
                self.cursor.checked_sub(1).unwrap_or(usize::MAX)
            };
        }
    }

    pub fn first(&self) -> Option<(&ArrayKey, &PhpValue)> {
        self.entries.first()
    }

    pub fn last(&self) -> Option<(&ArrayKey, &PhpValue)> {
        self.entries.last()
    }

    pub fn pop(&mut self) -> Option<PhpValue> {
        let v = self.entries.pop().map(|(k, v)| {
            self.references.shift_remove(&k);
            v
        });
        self.recompute_next_key();
        self.reset_cursor();
        v
    }

    pub fn shift(&mut self) -> Option<PhpValue> {
        if self.entries.is_empty() {
            return None;
        }
        let v = self.entries.shift_remove_index(0).map(|(_, v)| v);
        let mut rebuilt = PhpArray::with_capacity(self.entries.len());
        for (k, val) in std::mem::take(&mut self.entries) {
            match k {
                ArrayKey::Int(_) => rebuilt.push(val),
                ArrayKey::Str(_) => rebuilt.insert(k, val),
            }
        }
        *self = rebuilt;
        v
    }

    pub fn get_index(&self, idx: usize) -> Option<(&ArrayKey, &PhpValue)> {
        self.entries.get_index(idx)
    }

    pub fn sort_by<F>(&mut self, mut cmp: F)
    where
        F: FnMut(&(ArrayKey, PhpValue), &(ArrayKey, PhpValue)) -> Ordering,
    {
        let items: Vec<(ArrayKey, PhpValue)> =
            std::mem::take(&mut self.entries).into_iter().collect();
        let sorted: Result<_, std::convert::Infallible> =
            merge_sort_by(items, |a, b| Ok(cmp(a, b)));
        let Ok(sorted) = sorted;
        self.entries = sorted.into_iter().collect();
    }

    fn recompute_next_key(&mut self) {
        self.next_int_key = self
            .entries
            .keys()
            .filter_map(|k| match k {
                ArrayKey::Int(i) => Some(i.saturating_add(1)),
                ArrayKey::Str(_) => None,
            })
            .max()
            .unwrap_or(0)
            .max(0);
    }

    pub fn contains_key(&self, key: &ArrayKey) -> bool {
        self.entries.contains_key(key)
    }

    pub fn remove(&mut self, key: &ArrayKey) -> Option<PhpValue> {
        self.references.shift_remove(key);
        if let Some(index) = self.entries.get_index_of(key) {
            if index < self.cursor && self.cursor != usize::MAX {
                self.cursor -= 1;
            } else if index == self.cursor && index + 1 == self.len() {
                self.cursor = usize::MAX;
            }
        }
        self.entries.shift_remove(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ArrayKey, &PhpValue)> {
        self.entries.iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = &ArrayKey> {
        self.entries.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &PhpValue> {
        self.entries.values()
    }

    pub fn is_list(&self) -> bool {
        for (idx, key) in self.entries.keys().enumerate() {
            match key {
                ArrayKey::Int(i) if *i == idx as i64 => {}
                _ => return false,
            }
        }
        true
    }

    pub fn reindex(&mut self) {
        let values: Vec<PhpValue> = self.entries.values().cloned().collect();
        self.entries.clear();
        self.next_int_key = 0;
        for v in values {
            self.push(v);
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum PhpValue {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(PhpString),
    Array(Arc<PhpArray>),
    #[serde(skip)]
    Object(ObjectId),
    #[serde(skip)]
    Closure(ClosureId),
    #[serde(skip)]
    Resource(ResourceId),
}

impl PartialEq for PhpValue {
    fn eq(&self, other: &Self) -> bool {
        self.strict_eq(other)
    }
}

impl PhpValue {
    pub fn from_string(s: impl AsRef<[u8]>) -> Self {
        PhpValue::String(PhpString::from_bytes(s.as_ref()))
    }

    pub fn from_array(arr: PhpArray) -> Self {
        PhpValue::Array(Arc::new(arr))
    }

    pub fn empty_array() -> Self {
        PhpValue::Array(Arc::new(PhpArray::new()))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            PhpValue::Null => "null",
            PhpValue::Bool(_) => "bool",
            PhpValue::Int(_) => "int",
            PhpValue::Float(_) => "float",
            PhpValue::String(_) => "string",
            PhpValue::Array(_) => "array",
            PhpValue::Object(_) => "object",
            PhpValue::Closure(_) => "Closure",
            PhpValue::Resource(_) => "resource",
        }
    }

    pub fn gettype_str(&self) -> &'static str {
        match self {
            PhpValue::Null => "NULL",
            PhpValue::Bool(_) => "boolean",
            PhpValue::Int(_) => "integer",
            PhpValue::Float(_) => "double",
            PhpValue::String(_) => "string",
            PhpValue::Array(_) => "array",
            PhpValue::Object(_) | PhpValue::Closure(_) => "object",
            PhpValue::Resource(_) => "resource",
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, PhpValue::Null)
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            PhpValue::Null => false,
            PhpValue::Bool(b) => *b,
            PhpValue::Int(i) => *i != 0,
            PhpValue::Float(f) => *f != 0.0 && !f.is_nan(),
            PhpValue::String(s) => !s.is_empty() && s.as_bytes() != b"0",
            PhpValue::Array(arr) => !arr.is_empty(),
            PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => true,
        }
    }

    pub fn is_empty_php(&self) -> bool {
        !self.is_truthy()
    }

    pub fn to_bool(&self) -> bool {
        self.is_truthy()
    }

    pub fn to_int(&self) -> i64 {
        match self {
            PhpValue::Null => 0,
            PhpValue::Bool(b) => i64::from(*b),
            PhpValue::Int(i) => *i,
            PhpValue::Float(f) => *f as i64,
            PhpValue::String(s) => parse_leading_int(&s.to_utf8_lossy()),
            PhpValue::Array(a) => i64::from(!a.is_empty()),
            PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => 1,
        }
    }

    pub fn to_float(&self) -> f64 {
        match self {
            PhpValue::Null => 0.0,
            PhpValue::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            PhpValue::Int(i) => *i as f64,
            PhpValue::Float(f) => *f,
            PhpValue::String(s) => parse_leading_float(&s.to_utf8_lossy()),
            PhpValue::Array(a) => {
                if a.is_empty() {
                    0.0
                } else {
                    1.0
                }
            }
            PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => 1.0,
        }
    }

    pub fn to_php_string(&self) -> String {
        match self {
            PhpValue::Null => String::new(),
            PhpValue::Bool(b) => {
                if *b {
                    "1".to_string()
                } else {
                    String::new()
                }
            }
            PhpValue::Int(i) => i.to_string(),
            PhpValue::Float(f) => format_php_float(*f),
            PhpValue::String(s) => s.to_string(),
            PhpValue::Array(_) => "Array".to_string(),
            PhpValue::Object(_) => "Object".to_string(),
            PhpValue::Closure(_) => "Closure".to_string(),
            PhpValue::Resource(_) => "Resource".to_string(),
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut PhpArray> {
        if let PhpValue::Array(arc_arr) = self {
            Some(Arc::make_mut(arc_arr))
        } else {
            None
        }
    }

    /// Strict equality (`===`)
    pub fn strict_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (PhpValue::Null, PhpValue::Null) => true,
            (PhpValue::Bool(a), PhpValue::Bool(b)) => a == b,
            (PhpValue::Int(a), PhpValue::Int(b)) => a == b,
            (PhpValue::Float(a), PhpValue::Float(b)) => a == b,
            (PhpValue::String(a), PhpValue::String(b)) => a == b,
            (PhpValue::Array(a), PhpValue::Array(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|((ka, va), (kb, vb))| ka == kb && va.strict_eq(vb))
            }
            (PhpValue::Object(a), PhpValue::Object(b)) => a == b,
            (PhpValue::Closure(a), PhpValue::Closure(b)) => a == b,
            (PhpValue::Resource(a), PhpValue::Resource(b)) => a == b,
            _ => false,
        }
    }

    /// PHP 8.0+ non-strict equality (`==`)
    pub fn loose_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (PhpValue::Null, PhpValue::Null) => true,
            (PhpValue::Null, PhpValue::String(s)) | (PhpValue::String(s), PhpValue::Null) => {
                s.is_empty()
            }
            (PhpValue::Null, PhpValue::Array(a)) | (PhpValue::Array(a), PhpValue::Null) => {
                a.is_empty()
            }
            (PhpValue::Null, b) | (b, PhpValue::Null) => !b.is_truthy(),
            (PhpValue::Bool(a), b) => *a == b.is_truthy(),
            (a, PhpValue::Bool(b)) => a.is_truthy() == *b,
            (PhpValue::Int(a), PhpValue::Int(b)) => a == b,
            (PhpValue::Float(a), PhpValue::Float(b)) => a == b,
            (PhpValue::Int(a), PhpValue::Float(b)) => (*a as f64) == *b,
            (PhpValue::Float(a), PhpValue::Int(b)) => *a == (*b as f64),
            (PhpValue::String(a), PhpValue::String(b)) => {
                if let Some(order) = a
                    .as_str()
                    .zip(b.as_str())
                    .and_then(|(a, b)| numeric_string_compare(a, b))
                {
                    order == Ordering::Equal
                } else {
                    a == b
                }
            }
            (PhpValue::Int(a), PhpValue::String(s)) | (PhpValue::String(s), PhpValue::Int(a)) => {
                // PHP 8.0+: 0 == "foo" is FALSE; numeric string compared numerically
                if let Ok(integer) = s.as_str().unwrap_or_default().trim().parse::<i64>() {
                    *a == integer
                } else if let Some(ns) = s.as_str().and_then(parse_strict_numeric) {
                    (*a as f64) == ns
                } else {
                    false
                }
            }
            (PhpValue::Float(a), PhpValue::String(s))
            | (PhpValue::String(s), PhpValue::Float(a)) => {
                if let Some(ns) = s.as_str().and_then(parse_strict_numeric) {
                    *a == ns
                } else {
                    false
                }
            }
            (PhpValue::Array(a), PhpValue::Array(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                for (k, v) in a.iter() {
                    match b.get(k) {
                        Some(bv) if v.loose_eq(bv) => {}
                        _ => return false,
                    }
                }
                true
            }
            (PhpValue::Object(a), PhpValue::Object(b)) => a == b,
            (PhpValue::Closure(a), PhpValue::Closure(b)) => a == b,
            (PhpValue::Resource(a), PhpValue::Resource(b)) => a == b,
            _ => false,
        }
    }

    /// Spaceship comparison (`<=>`)
    pub fn compare(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (PhpValue::Int(a), PhpValue::Int(b)) => Some(a.cmp(b)),
            (PhpValue::Float(a), PhpValue::Float(b)) => a.partial_cmp(b),
            (PhpValue::Int(a), PhpValue::Float(b)) => (*a as f64).partial_cmp(b),
            (PhpValue::Float(a), PhpValue::Int(b)) => a.partial_cmp(&(*b as f64)),
            (PhpValue::String(a), PhpValue::String(b)) => {
                if let Some(order) = a
                    .as_str()
                    .zip(b.as_str())
                    .and_then(|(a, b)| numeric_string_compare(a, b))
                {
                    Some(order)
                } else {
                    Some(a.cmp(b))
                }
            }
            (PhpValue::Bool(a), b) => Some(a.cmp(&b.is_truthy())),
            (a, PhpValue::Bool(b)) => Some(a.is_truthy().cmp(b)),
            (PhpValue::Null, b) => {
                if b.is_null() {
                    Some(Ordering::Equal)
                } else {
                    Some(false.cmp(&b.is_truthy()))
                }
            }
            (a, PhpValue::Null) => Some(a.is_truthy().cmp(&false)),
            _ => self.to_float().partial_cmp(&other.to_float()),
        }
    }

    /// Coerce value according to PHP 8 type hint (`strict_types=1` vs weak coercion)
    pub fn coerce_to_type(&self, target_type: &str, strict: bool) -> Result<PhpValue, TypeError> {
        let raw = target_type.trim();
        if raw.eq_ignore_ascii_case("mixed") || raw.is_empty() {
            return Ok(self.clone());
        }
        if let Some(stripped) = raw.strip_prefix('?') {
            if self.is_null() {
                return Ok(PhpValue::Null);
            }
            return self.coerce_to_type(stripped, strict);
        }
        if raw.contains('|') {
            let parts: Vec<&str> = raw.split('|').map(str::trim).collect();
            if parts.iter().any(|p| p.eq_ignore_ascii_case("null")) && self.is_null() {
                return Ok(PhpValue::Null);
            }
            // First try strict match across union variants
            for part in &parts {
                if let Ok(v) = self.coerce_to_single_type(part, true) {
                    return Ok(v);
                }
            }
            if !strict {
                for part in &parts {
                    if let Ok(v) = self.coerce_to_single_type(part, false) {
                        return Ok(v);
                    }
                }
            }
            return Err(TypeError::InvalidCoercion {
                from: self.type_name(),
                to: raw.to_string(),
            });
        }
        self.coerce_to_single_type(raw, strict)
    }

    fn coerce_to_single_type(&self, target: &str, strict: bool) -> Result<PhpValue, TypeError> {
        let lower = target.to_ascii_lowercase();
        match lower.as_str() {
            "null" => {
                if self.is_null() {
                    Ok(PhpValue::Null)
                } else {
                    Err(TypeError::InvalidCoercion {
                        from: self.type_name(),
                        to: target.to_string(),
                    })
                }
            }
            "void" | "never" => Ok(self.clone()),
            "false" | "true" => match self {
                PhpValue::Bool(b) if *b == (lower == "true") => Ok(self.clone()),
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: target.to_string(),
                }),
            },
            "bool" | "boolean" => match self {
                PhpValue::Bool(_) => Ok(self.clone()),
                _ if !strict && !matches!(self, PhpValue::Array(_) | PhpValue::Object(_)) => {
                    Ok(PhpValue::Bool(self.to_bool()))
                }
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "bool".to_string(),
                }),
            },
            "int" | "integer" => match self {
                PhpValue::Int(_) => Ok(self.clone()),
                PhpValue::Float(f) if !strict => Ok(PhpValue::Int(*f as i64)),
                PhpValue::Bool(b) if !strict => Ok(PhpValue::Int(i64::from(*b))),
                PhpValue::String(s) if !strict => {
                    if let Ok(i) = s.as_str().unwrap_or_default().trim().parse::<i64>() {
                        Ok(PhpValue::Int(i))
                    } else if let Ok(f) = s.as_str().unwrap_or_default().trim().parse::<f64>() {
                        Ok(PhpValue::Int(f as i64))
                    } else {
                        Err(TypeError::InvalidCoercion {
                            from: "string",
                            to: "int".to_string(),
                        })
                    }
                }
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "int".to_string(),
                }),
            },
            "float" | "double" => match self {
                PhpValue::Float(_) => Ok(self.clone()),
                PhpValue::Int(i) => Ok(PhpValue::Float(*i as f64)), // Int -> Float allowed even in strict_types=1!
                PhpValue::Bool(b) if !strict => Ok(PhpValue::Float(if *b { 1.0 } else { 0.0 })),
                PhpValue::String(s) if !strict => {
                    if let Ok(f) = s.as_str().unwrap_or_default().trim().parse::<f64>() {
                        Ok(PhpValue::Float(f))
                    } else {
                        Err(TypeError::InvalidCoercion {
                            from: "string",
                            to: "float".to_string(),
                        })
                    }
                }
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "float".to_string(),
                }),
            },
            "string" => match self {
                PhpValue::String(_) => Ok(self.clone()),
                PhpValue::Int(_) | PhpValue::Float(_) | PhpValue::Bool(_) | PhpValue::Null
                    if !strict =>
                {
                    Ok(PhpValue::from_string(self.to_php_string()))
                }
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "string".to_string(),
                }),
            },
            "array" | "iterable" => match self {
                PhpValue::Array(_) => Ok(self.clone()),
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "array".to_string(),
                }),
            },
            "callable" | "closure" => match self {
                PhpValue::Closure(_) | PhpValue::String(_) | PhpValue::Array(_) => Ok(self.clone()),
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "callable".to_string(),
                }),
            },
            "object" => match self {
                PhpValue::Object(_) | PhpValue::Closure(_) => Ok(self.clone()),
                _ => Err(TypeError::InvalidCoercion {
                    from: self.type_name(),
                    to: "object".to_string(),
                }),
            },
            _ => {
                // Class or interface type hint (validated by VM with class registry, allow Object pass-through here)
                match self {
                    PhpValue::Object(_) | PhpValue::Closure(_) => Ok(self.clone()),
                    _ => Err(TypeError::InvalidCoercion {
                        from: self.type_name(),
                        to: target.to_string(),
                    }),
                }
            }
        }
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        match self {
            PhpValue::Null => serde_json::Value::Null,
            PhpValue::Bool(b) => serde_json::Value::Bool(*b),
            PhpValue::Int(i) => serde_json::Value::Number((*i).into()),
            PhpValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            PhpValue::String(s) => serde_json::Value::String(s.to_string()),
            PhpValue::Array(arr) => {
                if arr.is_list() {
                    serde_json::Value::Array(arr.values().map(PhpValue::to_json_value).collect())
                } else {
                    let mut map = serde_json::Map::with_capacity(arr.len());
                    for (k, v) in arr.iter() {
                        map.insert(k.to_string(), v.to_json_value());
                    }
                    serde_json::Value::Object(map)
                }
            }
            PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => {
                serde_json::Value::Object(serde_json::Map::new())
            }
        }
    }

    pub fn from_json_value(val: serde_json::Value) -> Self {
        match val {
            serde_json::Value::Null => PhpValue::Null,
            serde_json::Value::Bool(b) => PhpValue::Bool(b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    PhpValue::Int(i)
                } else if let Some(f) = n.as_f64() {
                    PhpValue::Float(f)
                } else {
                    PhpValue::Int(0)
                }
            }
            serde_json::Value::String(s) => PhpValue::from_string(s),
            serde_json::Value::Array(items) => PhpValue::from_array(PhpArray::from_vec(
                items.into_iter().map(PhpValue::from_json_value).collect(),
            )),
            serde_json::Value::Object(map) => {
                let mut arr = PhpArray::with_capacity(map.len());
                for (k, v) in map {
                    arr.insert(k, PhpValue::from_json_value(v));
                }
                PhpValue::from_array(arr)
            }
        }
    }
}

impl fmt::Display for PhpValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_php_string())
    }
}

fn numeric_string_compare(a: &str, b: &str) -> Option<Ordering> {
    let (na, nb) = (parse_strict_numeric(a)?, parse_strict_numeric(b)?);
    if let (Ok(a), Ok(b)) = (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
        Some(a.cmp(&b))
    } else {
        na.partial_cmp(&nb)
    }
}

fn parse_strict_numeric(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
        || !trimmed.bytes().any(|b| b.is_ascii_digit())
    {
        return None;
    }
    trimmed.parse::<f64>().ok()
}

fn parse_leading_int(s: &str) -> i64 {
    let trimmed = s.trim_start();
    let mut end = 0;
    for (idx, ch) in trimmed.char_indices() {
        if (idx == 0 && (ch == '+' || ch == '-')) || ch.is_ascii_digit() {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        0
    } else {
        trimmed[..end].parse::<i64>().unwrap_or(0)
    }
}

/// Leading numeric prefix as PHP reads it: `[+-]digits[.digits][e[+-]digits]`. Words such as
/// "inf" or "nan" are not numbers in PHP.
fn parse_leading_float(s: &str) -> f64 {
    let t = s
        .trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C'])
        .as_bytes();
    let mut i = 0;
    if matches!(t.first(), Some(b'+' | b'-')) {
        i = 1;
    }
    let int_start = i;
    while t.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let mut digits = i - int_start;
    if t.get(i) == Some(&b'.') {
        let frac_start = i + 1;
        let mut j = frac_start;
        while t.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if digits > 0 || j > frac_start {
            digits += j - frac_start;
            i = j;
        }
    }
    if digits == 0 {
        return 0.0;
    }
    if matches!(t.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(t.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if t.get(j).is_some_and(u8::is_ascii_digit) {
            while t.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            i = j;
        }
    }
    std::str::from_utf8(&t[..i])
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0.0)
}

/// String conversion of floats (`echo`, concatenation, `print_r`): PHP's `precision=14`.
fn format_php_float(f: f64) -> String {
    gcvt(f, Some(14))
}

/// Shortest round-trip form used by `var_dump`, `var_export`, `json_encode` and `serialize`
/// (`serialize_precision=-1`).
pub fn php_float_repr(f: f64) -> String {
    gcvt(f, None)
}

/// Port of `zend_gcvt` output rules. `precision: None` means shortest round-trip digits with
/// the 17-digit exponent threshold.
fn gcvt(f: f64, precision: Option<usize>) -> String {
    if f.is_nan() {
        return "NAN".to_string();
    }
    if f.is_infinite() {
        return if f.is_sign_positive() {
            "INF".to_string()
        } else {
            "-INF".to_string()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let abs = f.abs();
    let sci = match precision {
        Some(p) => format!("{:.*e}", p.max(1) - 1, abs),
        None => format!("{abs:e}"),
    };
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let mut digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let decpt = exp + 1;
    let ndigit = precision.unwrap_or(17) as i32;
    let mut out = String::new();
    if f < 0.0 {
        out.push('-');
    }
    if decpt < -3 || decpt > ndigit {
        out.push_str(&digits[..1]);
        out.push('.');
        out.push_str(if digits.len() > 1 { &digits[1..] } else { "0" });
        out.push('E');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&exp.abs().to_string());
    } else if decpt <= 0 {
        out.push_str("0.");
        out.push_str(&"0".repeat((-decpt) as usize));
        out.push_str(&digits);
    } else if digits.len() as i32 <= decpt {
        out.push_str(&digits);
        out.push_str(&"0".repeat((decpt - digits.len() as i32) as usize));
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cow_php_array_isolation() {
        let mut arr = PhpArray::new();
        arr.insert("name", PhpValue::from_string("Widget"));
        arr.push(PhpValue::Int(42));

        let mut val_a = PhpValue::from_array(arr);
        let mut val_b = val_a.clone(); // Copy-on-Write share via Arc

        // Mutating val_b must not mutate val_a
        val_b
            .as_array_mut()
            .unwrap()
            .insert("name", PhpValue::from_string("Modified"));

        if let PhpValue::Array(a) = &val_a {
            assert_eq!(a.get_str("name"), Some(&PhpValue::from_string("Widget")));
            assert_eq!(a.get_int(0), Some(&PhpValue::Int(42)));
        } else {
            panic!("Expected array");
        }

        // Mutating val_a works independently
        val_a.as_array_mut().unwrap().push(PhpValue::Bool(true));
        if let (PhpValue::Array(a), PhpValue::Array(b)) = (&val_a, &val_b) {
            assert_eq!(a.len(), 3);
            assert_eq!(b.len(), 2);
        }
    }

    #[test]
    fn test_php8_loose_and_strict_equality() {
        // PHP 8.0+ rule: 0 == "foo" is FALSE, 0 == "0" is TRUE, 0 == "" is FALSE
        assert!(!PhpValue::Int(0).loose_eq(&PhpValue::from_string("foo")));
        assert!(PhpValue::Int(0).loose_eq(&PhpValue::from_string("0")));
        assert!(!PhpValue::Int(0).loose_eq(&PhpValue::from_string("")));
        assert!(!PhpValue::Int(0).strict_eq(&PhpValue::from_string("0")));
    }

    #[test]
    fn test_strict_vs_weak_type_coercion() {
        let s = PhpValue::from_string("123");
        assert!(s.coerce_to_type("int", true).is_err());
        assert_eq!(s.coerce_to_type("int", false).unwrap(), PhpValue::Int(123));

        // Int -> float is allowed even in strict_types=1
        let i = PhpValue::Int(10);
        assert_eq!(
            i.coerce_to_type("float", true).unwrap(),
            PhpValue::Float(10.0)
        );

        // Union type float|int|string
        assert_eq!(
            s.coerce_to_type("float|int|string", true).unwrap(),
            PhpValue::from_string("123")
        );
    }
}
