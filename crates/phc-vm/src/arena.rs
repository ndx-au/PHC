#![forbid(unsafe_code)]

use crate::registry::FileCtx;
use indexmap::IndexMap;
use phc_syntax::{Param, Stmt};
pub use phc_value::RefId;
use phc_value::{ClosureId, ObjectId, PhpValue, ResourceId};
use slotmap::SlotMap;
use std::any::Any;
use std::sync::Arc;

/// A variable slot: either an owned value or a shared reference cell (`&$x`, `global`, `static`, `use (&$x)`).
#[derive(Debug, Clone, PartialEq)]
pub enum VarSlot {
    Value(PhpValue),
    Ref(RefId),
}

#[derive(Debug, Clone)]
pub(crate) enum PropertyValue {
    Uninitialized,
    Unset,
    Present(VarSlot),
}

impl PropertyValue {
    pub(crate) fn present(&self) -> Option<&VarSlot> {
        match self {
            Self::Present(slot) => Some(slot),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhpObject {
    pub class_name: String,
    layout: Option<Arc<crate::layout::ClassLayout>>,
    fixed: Box<[PropertyValue]>,
    extras: Option<Box<ObjectExtras>>,
}

const _: () = assert!(std::mem::size_of::<PhpObject>() <= 80);

#[derive(Debug, Clone, Default)]
struct ObjectExtras {
    key_bytes: usize,
    dynamic: IndexMap<String, VarSlot>,
    native_resource: Option<ResourceId>,
    guards: Option<Box<[std::collections::HashSet<String>; 4]>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Magic {
    Get,
    Set,
    Isset,
    Unset,
}

impl PhpObject {
    pub fn new(class_name: impl Into<String>) -> Self {
        Self {
            class_name: class_name.into(),
            layout: None,
            fixed: Box::default(),
            extras: None,
        }
    }
    pub(crate) fn linked(
        layout: Arc<crate::layout::ClassLayout>,
        fixed: Box<[PropertyValue]>,
    ) -> Self {
        debug_assert_eq!(layout.properties.len(), fixed.len());
        Self {
            class_name: layout.template.name.clone(),
            layout: Some(layout),
            fixed,
            extras: None,
        }
    }
    fn extras_mut(&mut self) -> &mut ObjectExtras {
        self.extras.get_or_insert_with(Default::default)
    }
    pub(crate) fn enter_magic(&mut self, kind: Magic, key: String) -> bool {
        self.extras_mut()
            .guards
            .get_or_insert_with(Default::default)[kind as usize]
            .insert(key)
    }
    pub(crate) fn inside_magic(&self, kind: Magic, key: &str) -> bool {
        self.extras
            .as_ref()
            .and_then(|e| e.guards.as_ref())
            .is_some_and(|g| g[kind as usize].contains(key))
    }
    pub(crate) fn leave_magic(&mut self, kind: Magic, key: &str) {
        if let Some(g) = self.extras.as_mut().and_then(|e| e.guards.as_mut()) {
            g[kind as usize].remove(key);
        }
    }
    pub(crate) fn reset_magic(&mut self) {
        if let Some(e) = self.extras.as_mut() {
            e.guards = None;
        }
    }
    pub(crate) fn was_unset(&self, key: &str) -> bool {
        self.index(key)
            .is_some_and(|i| matches!(self.fixed[i], PropertyValue::Unset))
    }
    pub(crate) fn storage_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.fixed)
            + self.extras.as_ref().map_or(0, |e| {
                std::mem::size_of::<ObjectExtras>()
                    + e.dynamic.capacity() * 64
                    + e.key_bytes
                    + e.guards.as_ref().map_or(0, |g| {
                        std::mem::size_of_val(&**g)
                            + g.iter().map(|set| set.capacity() * 48).sum::<usize>()
                    })
            })
    }
    pub fn native_resource(&self) -> Option<ResourceId> {
        self.extras.as_ref()?.native_resource
    }
    pub fn set_native_resource(&mut self, id: Option<ResourceId>) -> Option<ResourceId> {
        std::mem::replace(&mut self.extras_mut().native_resource, id)
    }
    pub(crate) fn is_plain_key(&self, key: &str) -> bool {
        self.index(key).is_some() || self.class_name.eq_ignore_ascii_case("stdClass")
    }
    pub(crate) fn declared_int_mut(
        &mut self,
        slot: crate::symbols::PropertySlot,
    ) -> Option<&mut i64> {
        match self.fixed.get_mut(slot.0 as usize)? {
            PropertyValue::Present(VarSlot::Value(PhpValue::Int(value))) => Some(value),
            _ => None,
        }
    }
    pub(crate) fn class_layout(&self) -> Option<&crate::layout::ClassLayout> {
        self.layout.as_deref()
    }
    pub(crate) fn declared_slot(&self, slot: crate::symbols::PropertySlot) -> Option<&VarSlot> {
        self.fixed.get(slot.0 as usize)?.present()
    }
    fn index(&self, key: &str) -> Option<usize> {
        Some(self.layout.as_ref()?.lookup.get(key)?.0 as usize)
    }
    pub(crate) fn slot(&self, key: &str) -> Option<&VarSlot> {
        if let Some(i) = self.index(key) {
            self.fixed[i].present()
        } else {
            self.extras.as_ref()?.dynamic.get(key)
        }
    }
    pub(crate) fn reference(&self, key: &str) -> Option<RefId> {
        match self.slot(key)? {
            VarSlot::Ref(id) => Some(*id),
            _ => None,
        }
    }
    pub(crate) fn value(&self, key: &str) -> Option<&PhpValue> {
        match self.slot(key)? {
            VarSlot::Value(v) => Some(v),
            _ => None,
        }
    }
    pub(crate) fn value_mut(&mut self, key: &str) -> Option<&mut PhpValue> {
        let slot = if let Some(i) = self.index(key) {
            let PropertyValue::Present(slot) = &mut self.fixed[i] else {
                return None;
            };
            slot
        } else {
            self.extras.as_mut()?.dynamic.get_mut(key)?
        };
        match slot {
            VarSlot::Value(v) => Some(v),
            _ => None,
        }
    }
    pub(crate) fn ensure_value(&mut self, key: &str) -> Option<&mut PhpValue> {
        if !self.has_property(key) {
            self.initialize_property(key.to_string(), PhpValue::Null);
        }
        self.value_mut(key)
    }
    pub fn has_property(&self, key: &str) -> bool {
        self.slot(key).is_some()
    }
    pub fn property_count(&self) -> usize {
        self.slots().count()
    }
    /// Includes holes so encoders can index without rescanning preceding slots.
    pub fn property_span(&self) -> usize {
        self.fixed.len() + self.extras.as_ref().map_or(0, |e| e.dynamic.len())
    }
    pub(crate) fn key_at(&self, i: usize) -> Option<&String> {
        if i < self.fixed.len() {
            self.fixed[i].present()?;
            Some(&self.layout.as_ref()?.properties[i].key)
        } else {
            Some(
                self.extras
                    .as_ref()?
                    .dynamic
                    .get_index(i - self.fixed.len())?
                    .0,
            )
        }
    }
    pub(crate) fn debug_keys(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        let declared = self
            .layout
            .iter()
            .flat_map(|l| l.properties.iter())
            .zip(&self.fixed)
            .filter_map(|(p, v)| match v {
                PropertyValue::Unset => None,
                PropertyValue::Uninitialized => Some((p.key.as_str(), p.decl.type_hint.as_deref())),
                PropertyValue::Present(_) => Some((p.key.as_str(), None)),
            });
        declared.chain(
            self.extras
                .iter()
                .flat_map(|e| e.dynamic.keys())
                .filter(|k| !k.starts_with('\0'))
                .map(|k| (k.as_str(), None)),
        )
    }
    pub(crate) fn slots(&self) -> impl Iterator<Item = (&String, &VarSlot)> {
        let declared = self
            .layout
            .iter()
            .flat_map(|l| l.properties.iter())
            .zip(&self.fixed)
            .filter_map(|(p, v)| Some((&p.key, v.present()?)));
        declared.chain(self.extras.iter().flat_map(|e| e.dynamic.iter()))
    }
    pub(crate) fn put_slot(&mut self, key: String, slot: VarSlot) -> bool {
        if let Some(i) = self.index(&key) {
            let new = self.fixed[i].present().is_none();
            self.fixed[i] = PropertyValue::Present(slot);
            new
        } else {
            let extras = self.extras_mut();
            let bytes = key.capacity();
            let new = extras.dynamic.insert(key, slot).is_none();
            if new {
                extras.key_bytes += bytes;
            }
            new
        }
    }
    pub fn initialize_property(&mut self, key: String, value: PhpValue) -> bool {
        self.put_slot(key, VarSlot::Value(value))
    }
    pub fn remove_property(&mut self, key: &str) {
        if let Some(i) = self.index(key) {
            self.fixed[i] = PropertyValue::Unset;
        } else if let Some(e) = self.extras.as_mut()
            && let Some((key, _)) = e.dynamic.shift_remove_entry(key)
        {
            e.key_bytes -= key.capacity();
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhpClosure {
    pub yields: bool,
    pub returns_reference: bool,
    pub params: Arc<Vec<Param>>,
    pub captured: IndexMap<String, VarSlot>,
    pub return_type: Option<String>,
    pub body: Arc<Vec<Stmt>>,
    pub bound_this: Option<ObjectId>,
    pub bound_class: Option<String>,
    pub static_class: Option<String>,
    pub ctx: Arc<FileCtx>,
    /// Set when the closure wraps a named callable (`Closure::fromCallable`, first-class callables).
    pub target: Option<PhpValue>,
}

pub trait PhpResource: Send + Any {
    /// Strong edges followed only while the PHP object owning this handle is live.
    fn owned_objects(&self) -> Vec<ObjectId> {
        Vec::new()
    }
    /// PHP values retained by native state, included in the isolate's shared heap walk.
    fn php_values(&self) -> Vec<&PhpValue> {
        Vec::new()
    }
    fn estimated_bytes(&self) -> usize {
        0
    }
    fn resource_type(&self) -> &'static str;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Request-scoped native handles (PDO connections, statements, file streams).
/// Dropping the arena releases every handle deterministically when the request ends.
#[derive(Default)]
pub struct ResourceArena {
    inner: SlotMap<ResourceId, Box<dyn PhpResource>>,
    settled: usize,
    dirty: Option<ResourceId>,
}

impl Clone for ResourceArena {
    fn clone(&self) -> Self {
        // Native handles are never shared between requests.
        Self {
            inner: SlotMap::with_key(),
            settled: 0,
            dirty: None,
        }
    }
}

impl std::fmt::Debug for ResourceArena {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceArena")
            .field("len", &self.inner.len())
            .finish()
    }
}

impl ResourceArena {
    pub fn php_values(&self) -> impl Iterator<Item = &PhpValue> {
        self.values().flat_map(|resource| resource.php_values())
    }
    pub(crate) fn values(&self) -> impl Iterator<Item = &dyn PhpResource> {
        self.inner.values().map(|resource| resource.as_ref())
    }
    pub fn estimated_bytes(&self) -> usize {
        self.settled.saturating_add(
            self.dirty
                .and_then(|id| self.get(id))
                .map_or(0, PhpResource::estimated_bytes),
        )
    }
    // A mutable borrow excludes every other arena operation. At most one
    // resource can therefore have changed since the last settlement.
    fn settle(&mut self) {
        self.settled = self.estimated_bytes();
        self.dirty = None;
    }
    pub fn new() -> Self {
        Self {
            inner: SlotMap::with_key(),
            settled: 0,
            dirty: None,
        }
    }

    pub fn insert<R: PhpResource + 'static>(&mut self, resource: R) -> ResourceId {
        self.settled = self.settled.saturating_add(resource.estimated_bytes());
        self.inner.insert(Box::new(resource))
    }

    pub fn get(&self, id: ResourceId) -> Option<&dyn PhpResource> {
        self.inner.get(id).map(|b| b.as_ref())
    }

    pub fn get_downcast<T: 'static>(&self, id: ResourceId) -> Option<&T> {
        self.inner.get(id)?.as_any().downcast_ref::<T>()
    }

    pub fn get_downcast_mut<T: 'static>(&mut self, id: ResourceId) -> Option<&mut T> {
        self.settle();
        let r = self.inner.get_mut(id)?;
        self.settled = self.settled.saturating_sub(r.estimated_bytes());
        self.dirty = Some(id);
        r.as_any_mut().downcast_mut::<T>()
    }

    pub fn remove(&mut self, id: ResourceId) -> Option<Box<dyn PhpResource>> {
        self.settle();
        let r = self.inner.remove(id)?;
        self.settled = self.settled.saturating_sub(r.estimated_bytes());
        Some(r)
    }

    pub fn clear(&mut self) {
        self.inner.clear();
        self.settled = 0;
        self.dirty = None;
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// Account at insertion so native extensions and VM-created objects use
/// the same meter, including objects populated before insertion.
#[derive(Debug, Clone, Default)]
pub struct ObjectArena {
    slots: SlotMap<ObjectId, PhpObject>,
    settled: usize,
    dirty: Option<ObjectId>,
}

impl ObjectArena {
    fn bytes(o: &PhpObject) -> usize {
        size_of::<PhpObject>() + o.class_name.capacity() + o.storage_bytes()
    }
    pub fn estimated_bytes(&self) -> usize {
        self.settled
            + self
                .dirty
                .and_then(|id| self.slots.get(id))
                .map_or(0, Self::bytes)
    }
    pub fn insert(&mut self, object: PhpObject) -> ObjectId {
        self.settled += Self::bytes(&object);
        self.slots.insert(object)
    }
    pub fn get_mut(&mut self, id: ObjectId) -> Option<&mut PhpObject> {
        if self.dirty != Some(id) {
            self.settled = self.estimated_bytes();
            self.dirty = None;
            self.settled -= Self::bytes(self.slots.get(id)?);
            self.dirty = Some(id);
        }
        self.slots.get_mut(id)
    }
    pub fn retain(&mut self, mut keep: impl FnMut(ObjectId, &PhpObject) -> bool) {
        self.dirty = None;
        self.settled = 0;
        self.slots.retain(|id, o| {
            if !keep(id, o) {
                return false;
            }
            self.settled += Self::bytes(o);
            true
        })
    }
}

impl std::ops::Deref for ObjectArena {
    type Target = SlotMap<ObjectId, PhpObject>;
    fn deref(&self) -> &Self::Target {
        &self.slots
    }
}

pub type ClosureArena = SlotMap<ClosureId, PhpClosure>;
pub type RefArena = SlotMap<RefId, PhpValue>;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VarSlot>() == 16);
