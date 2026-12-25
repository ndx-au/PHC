use super::{ArrayKey, PhpValue, RefId, merge_sort_by};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::{cmp::Ordering, sync::Arc};

/// Only mixed arrays pay for the ordered map header.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArrayStorage {
    Packed(Vec<PhpValue>),
    Mixed(Box<IndexMap<ArrayKey, PhpValue>>),
}

impl Default for ArrayStorage {
    fn default() -> Self {
        Self::Packed(Vec::new())
    }
}

#[derive(Debug, Default, Clone)]
struct Metadata {
    cursor: usize,
    references: Option<Box<IndexMap<ArrayKey, RefId>>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PhpArray {
    entries: ArrayStorage,
    // MIN distinguishes "no integer yet" from a real next key of zero.
    pub(crate) next_int_key: i64,
    #[serde(skip)]
    meta: Option<Box<Metadata>>,
    #[serde(skip)]
    owner: crate::quota::Quota,
    // A shared array cannot acquire new reference slots without a CoW write.
    #[serde(skip)]
    reference_free: AtomicBool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PhpArray>() <= 80);

impl PartialEq for PhpArray {
    fn eq(&self, other: &Self) -> bool {
        self.next_int_key == other.next_int_key
            && self.refs() == other.refs()
            && self.iter().eq(other.iter())
    }
}
impl Default for PhpArray {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for PhpArray {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            next_int_key: self.next_int_key,
            meta: self.meta.clone(),
            owner: crate::quota::Quota::current(),
            reference_free: AtomicBool::new(false),
        }
        .charge()
    }
}

impl Drop for PhpArray {
    fn drop(&mut self) {
        fn drain(array: &mut PhpArray, pending: &mut Vec<PhpArray>) {
            let mut take = |v| {
                if let PhpValue::Array(child) = v
                    && let Ok(inner) = Arc::try_unwrap(child)
                {
                    pending.push(inner);
                }
            };
            match &mut array.entries {
                ArrayStorage::Packed(v) => v.drain(..).for_each(take),
                ArrayStorage::Mixed(m) => m.drain(..).for_each(|(_, v)| take(v)),
            }
        }
        self.owner.resize(self.capacity_bytes(), 0);
        if self.is_empty() {
            return;
        }
        let mut pending = Vec::new();
        drain(self, &mut pending);
        while let Some(mut child) = pending.pop() {
            drain(&mut child, &mut pending);
        }
    }
}

impl PhpArray {
    pub fn new() -> Self {
        Self::from_vec(Vec::new())
    }
    pub fn with_capacity(cap: usize) -> Self {
        Self::from_vec(Vec::with_capacity(cap))
    }
    pub fn from_vec(values: Vec<PhpValue>) -> Self {
        Self {
            next_int_key: if values.is_empty() {
                i64::MIN
            } else {
                values.len() as i64
            },
            entries: ArrayStorage::Packed(values),
            meta: None,
            owner: crate::quota::Quota::current(),
            reference_free: AtomicBool::new(false),
        }
        .charge()
    }
    fn capacity_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.entries {
                ArrayStorage::Packed(v) => v.capacity() * size_of::<PhpValue>(),
                ArrayStorage::Mixed(m) => {
                    size_of_val(&**m) + m.capacity() * size_of::<(ArrayKey, PhpValue, usize)>()
                }
            }
            + self.meta.as_ref().map_or(0, |meta| {
                size_of::<Metadata>()
                    + meta.references.as_ref().map_or(0, |m| {
                        size_of_val(&**m) + m.capacity() * size_of::<(ArrayKey, RefId, usize)>()
                    })
            })
    }
    fn charge(self) -> Self {
        self.owner.resize(0, self.capacity_bytes());
        self
    }
    fn refs(&self) -> Option<&IndexMap<ArrayKey, RefId>> {
        self.meta.as_ref()?.references.as_deref()
    }
    pub(crate) fn cursor(&self) -> usize {
        self.meta.as_ref().map_or(0, |m| m.cursor)
    }
    pub(crate) fn set_cursor(&mut self, i: usize) {
        if self.cursor() != i {
            let old = self.capacity_bytes();
            self.meta.get_or_insert_with(Default::default).cursor = i;
            self.owner.resize(old, self.capacity_bytes());
        }
    }
    pub fn is_packed(&self) -> bool {
        matches!(self.entries, ArrayStorage::Packed(_))
    }
    pub fn len(&self) -> usize {
        match &self.entries {
            ArrayStorage::Packed(v) => v.len(),
            ArrayStorage::Mixed(m) => m.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn next_integer_key(&self) -> i64 {
        if self.next_int_key == i64::MIN {
            0
        } else {
            self.next_int_key
        }
    }
    /// PHP cannot auto-increment past an occupied PHP_INT_MAX.
    pub fn append_key(&self) -> Result<ArrayKey, &'static str> {
        let i = self.next_integer_key();
        if i == i64::MAX && self.get_int(i).is_some() {
            Err("Cannot add element to the array as the next element is already occupied")
        } else {
            Ok(ArrayKey::Int(i))
        }
    }
    pub fn push(&mut self, value: PhpValue) {
        self.insert(self.next_integer_key(), value);
    }
    pub fn insert(&mut self, key: impl Into<ArrayKey>, value: PhpValue) {
        *self.get_or_insert_null(key.into()) = value;
    }
    /// Cache only proven absence. Mutable access invalidates the proof before
    /// exposing a child, and deep trees fall back to the bounded snapshot walk.
    pub fn is_reference_free(&self) -> bool {
        fn check(array: &PhpArray, remaining: usize) -> bool {
            if array.reference_free.load(AtomicOrdering::Relaxed) {
                return true;
            }
            if remaining == 0 || array.refs().is_some() {
                return false;
            }
            for value in array.values() {
                if let PhpValue::Array(child) = value
                    && !check(child, remaining - 1)
                {
                    return false;
                }
            }
            array.reference_free.store(true, AtomicOrdering::Relaxed);
            true
        }
        check(self, 64)
    }

    pub fn reference(&self, key: &ArrayKey) -> Option<RefId> {
        self.refs()?.get(key).copied()
    }
    pub fn unbind_reference(&mut self, key: &ArrayKey) {
        let old = self.capacity_bytes();
        if let Some(meta) = &mut self.meta
            && let Some(refs) = &mut meta.references
        {
            refs.shift_remove(key);
            if refs.is_empty() {
                meta.references = None;
            }
            self.owner.resize(old, self.capacity_bytes());
        }
    }
    pub fn bind_reference(&mut self, key: ArrayKey, id: RefId) {
        *self.reference_free.get_mut() = false;
        let old = self.capacity_bytes();
        self.meta
            .get_or_insert_with(Default::default)
            .references
            .get_or_insert_with(Default::default)
            .insert(key, id);
        self.owner.resize(old, self.capacity_bytes());
    }
    pub fn reference_slots(&self) -> impl Iterator<Item = (&ArrayKey, &RefId)> {
        self.refs().into_iter().flat_map(|m| m.iter())
    }

    pub fn get(&self, key: &ArrayKey) -> Option<&PhpValue> {
        match (&self.entries, key) {
            (ArrayStorage::Packed(v), ArrayKey::Int(i)) => v.get(usize::try_from(*i).ok()?),
            (ArrayStorage::Packed(_), _) => None,
            (ArrayStorage::Mixed(m), _) => m.get(key),
        }
    }
    pub fn get_mut(&mut self, key: &ArrayKey) -> Option<&mut PhpValue> {
        *self.reference_free.get_mut() = false;
        match (&mut self.entries, key) {
            (ArrayStorage::Packed(v), ArrayKey::Int(i)) => v.get_mut(usize::try_from(*i).ok()?),
            (ArrayStorage::Packed(_), _) => None,
            (ArrayStorage::Mixed(m), _) => m.get_mut(key),
        }
    }
    pub fn get_int(&self, key: i64) -> Option<&PhpValue> {
        self.get(&ArrayKey::Int(key))
    }
    pub fn get_str(&self, key: &str) -> Option<&PhpValue> {
        self.get(&ArrayKey::from_str_canonical(key))
    }
    pub fn contains_key(&self, key: &ArrayKey) -> bool {
        self.get(key).is_some()
    }

    fn promote(&mut self) {
        if let ArrayStorage::Packed(v) = &mut self.entries {
            let old = v.capacity() * size_of::<PhpValue>();
            let mut map = IndexMap::with_capacity(v.len() + 1);
            map.extend(
                v.drain(..)
                    .enumerate()
                    .map(|(i, v)| (ArrayKey::Int(i as i64), v)),
            );
            self.owner.resize(
                old,
                size_of_val(&map) + map.capacity() * size_of::<(ArrayKey, PhpValue, usize)>(),
            );
            self.entries = ArrayStorage::Mixed(Box::new(map));
        }
    }
    pub fn get_or_insert_null(&mut self, key: ArrayKey) -> &mut PhpValue {
        *self.reference_free.get_mut() = false;
        let len = self.len();
        let index = if let ArrayKey::Int(i) = key {
            if i >= self.next_int_key {
                self.next_int_key = i.saturating_add(1);
            }
            usize::try_from(i).ok()
        } else {
            None
        };
        if self.is_packed() && index.is_none_or(|i| i > len) {
            self.promote();
        }
        // An exhausted internal pointer moves to the next newly inserted item.
        if self.cursor() > len {
            self.set_cursor(len);
        }
        match &mut self.entries {
            ArrayStorage::Packed(v) => {
                let i = index.expect("dense integer key");
                if i == len {
                    let old = v.capacity();
                    v.push(PhpValue::Null);
                    self.owner.resize(
                        old * size_of::<PhpValue>(),
                        v.capacity() * size_of::<PhpValue>(),
                    );
                }
                &mut v[i]
            }
            ArrayStorage::Mixed(m) => {
                let old = m.capacity();
                let index = match m.entry(key) {
                    indexmap::map::Entry::Occupied(e) => e.index(),
                    indexmap::map::Entry::Vacant(e) => {
                        let i = e.index();
                        e.insert(PhpValue::Null);
                        i
                    }
                };
                let unit = size_of::<(ArrayKey, PhpValue, usize)>();
                self.owner.resize(old * unit, m.capacity() * unit);
                m.get_index_mut(index).unwrap().1
            }
        }
    }
    pub fn push_get_mut(&mut self) -> &mut PhpValue {
        self.get_or_insert_null(ArrayKey::Int(self.next_integer_key()))
    }

    pub fn cursor_entry(&self) -> Option<(ArrayKey, &PhpValue)> {
        self.get_index(self.cursor())
    }
    pub fn reset_cursor(&mut self) {
        self.set_cursor(0);
    }
    pub fn end_cursor(&mut self) {
        self.set_cursor(self.len().saturating_sub(1));
    }
    pub fn advance_cursor(&mut self, forward: bool) {
        if self.cursor() < self.len() {
            self.set_cursor(if forward {
                self.cursor() + 1
            } else {
                self.cursor().checked_sub(1).unwrap_or(self.len())
            });
        }
    }
    pub fn first(&self) -> Option<(ArrayKey, &PhpValue)> {
        self.get_index(0)
    }
    pub fn last(&self) -> Option<(ArrayKey, &PhpValue)> {
        self.get_index(self.len().checked_sub(1)?)
    }
    pub fn get_index(&self, index: usize) -> Option<(ArrayKey, &PhpValue)> {
        match &self.entries {
            ArrayStorage::Packed(v) => Some((ArrayKey::Int(index as i64), v.get(index)?)),
            ArrayStorage::Mixed(m) => m.get_index(index).map(|(k, v)| (k.clone(), v)),
        }
    }

    pub fn pop(&mut self) -> Option<PhpValue> {
        let (key, v) = match &mut self.entries {
            ArrayStorage::Packed(v) => {
                let item = v.pop()?;
                (ArrayKey::Int(v.len() as i64), item)
            }
            ArrayStorage::Mixed(m) => m.pop()?,
        };
        self.unbind_reference(&key);
        if let ArrayKey::Int(i) = key
            && i.saturating_add(1) == self.next_int_key
        {
            self.next_int_key = i;
        }
        self.reset_cursor();
        Some(v)
    }
    pub fn remove(&mut self, key: &ArrayKey) -> Option<PhpValue> {
        let index = match &self.entries {
            ArrayStorage::Packed(v) => {
                let ArrayKey::Int(i) = key else { return None };
                let index = usize::try_from(*i).ok()?;
                if index >= v.len() {
                    return None;
                }
                if index + 1 < v.len() {
                    self.promote();
                }
                index
            }
            ArrayStorage::Mixed(m) => m.get_index_of(key)?,
        };
        self.unbind_reference(key);
        if index < self.cursor() {
            self.set_cursor(self.cursor() - 1);
        }
        // Unlike pop, unset never rewinds the next free integer.
        match &mut self.entries {
            ArrayStorage::Packed(v) => v.pop(),
            ArrayStorage::Mixed(m) => m.shift_remove_index(index).map(|(_, v)| v),
        }
    }
    fn take_items(&mut self) -> Vec<(ArrayKey, PhpValue)> {
        let old = self.capacity_bytes();
        let entries = std::mem::take(&mut self.entries);
        self.owner.resize(old, self.capacity_bytes());
        match entries {
            ArrayStorage::Packed(v) => v
                .into_iter()
                .enumerate()
                .map(|(i, v)| (ArrayKey::Int(i as i64), v))
                .collect(),
            ArrayStorage::Mixed(m) => m.into_iter().collect(),
        }
    }
    fn renumber(&mut self, keep_strings: bool) {
        let mut rebuilt = Self::with_capacity(self.len());
        for (key, v) in self.take_items() {
            let id = self.reference(&key);
            let dest = if keep_strings && matches!(key, ArrayKey::Str(_)) {
                key
            } else {
                ArrayKey::Int(rebuilt.next_integer_key())
            };
            if let Some(id) = id {
                rebuilt.bind_reference(dest.clone(), id);
            }
            rebuilt.insert(dest, v);
        }
        *self = rebuilt;
    }
    pub fn shift(&mut self) -> Option<PhpValue> {
        let key = self.first()?.0;
        let value = self.remove(&key);
        self.renumber(true);
        value
    }
    pub fn reindex(&mut self) {
        self.renumber(false);
    }
    pub fn sort_by<F>(&mut self, mut cmp: F)
    where
        F: FnMut(&(ArrayKey, PhpValue), &(ArrayKey, PhpValue)) -> Ordering,
    {
        let sorted: Result<_, std::convert::Infallible> =
            merge_sort_by(self.take_items(), |a, b| Ok(cmp(a, b)));
        let Ok(sorted) = sorted;
        for (k, v) in sorted {
            self.insert(k, v);
        }
        self.reset_cursor();
    }
    /// Dense keys are synthesized on demand, so iteration never allocates a key table.
    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (ArrayKey, &PhpValue)> + DoubleEndedIterator {
        (0..self.len()).map(|i| self.get_index(i).expect("index in bounds"))
    }
    pub fn keys(&self) -> impl Iterator<Item = ArrayKey> + '_ {
        self.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl Iterator<Item = &PhpValue> {
        let (packed, mixed) = match &self.entries {
            ArrayStorage::Packed(v) => (Some(v), None),
            ArrayStorage::Mixed(m) => (None, Some(m)),
        };
        packed
            .into_iter()
            .flatten()
            .chain(mixed.into_iter().flat_map(|m| m.values()))
    }
    pub fn is_list(&self) -> bool {
        self.is_packed()
            || self
                .keys()
                .enumerate()
                .all(|(i, k)| k == ArrayKey::Int(i as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutable_access_invalidates_nested_reference_checks() {
        let mut parent = PhpArray::from_vec(vec![PhpValue::empty_array()]);
        assert!(parent.is_reference_free());
        let copy = parent.clone();
        let child = parent.get_mut(&0.into()).unwrap().as_array_mut().unwrap();
        child.push(PhpValue::Int(1));
        assert!(child.is_reference_free());
        child.bind_reference(0.into(), RefId::default());
        assert!(!parent.is_reference_free());
        assert!(copy.is_reference_free());

        let mut mixed = PhpArray::new();
        assert!(mixed.is_reference_free());
        mixed.insert("key", PhpValue::from_array(parent));
        assert!(!mixed.is_reference_free());
    }

    #[test]
    fn packed_until_a_hole_and_lazy_metadata() {
        let mut a = PhpArray::new();
        a.push(PhpValue::Int(10));
        a.insert("1", PhpValue::Int(20));
        a.insert(0, PhpValue::Int(42));
        assert!(a.is_packed() && a.refs().is_none());
        a.bind_reference(0.into(), RefId::default());
        assert!(a.refs().is_some());
        a.unbind_reference(&0.into());
        assert!(a.refs().is_none());
        a.remove(&1.into());
        assert!(a.is_packed());
        a.push(PhpValue::Int(30));
        assert!(!a.is_packed());
        assert_eq!(a.keys().collect::<Vec<_>>(), vec![0.into(), 2.into()]);
        a.pop();
        assert_eq!(a.next_integer_key(), 2);
        a.reindex();
        assert!(a.is_packed());
        a.push(PhpValue::Int(7));
        a.remove(&0.into());
        assert!(!a.is_packed());
        assert_eq!(a.first().unwrap().0, 1.into());
    }
}
