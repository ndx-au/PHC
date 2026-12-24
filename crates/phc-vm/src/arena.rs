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
pub struct PhpObject {
    pub class_name: String,
    pub(crate) properties: IndexMap<String, PhpValue>,
    extras: Option<Box<ObjectExtras>>,
}

#[derive(Debug, Clone, Default)]
struct ObjectExtras {
    native_resource: Option<ResourceId>,
    unset: std::collections::HashSet<String>,
    guards: [std::collections::HashSet<String>; 3],
}

#[derive(Clone, Copy)]
pub(crate) enum Magic {
    Get,
    Set,
    Isset,
}

impl PhpObject {
    fn extras_mut(&mut self) -> &mut ObjectExtras {
        self.extras.get_or_insert_with(Default::default)
    }
    pub(crate) fn enter_magic(&mut self, kind: Magic, key: String) -> bool {
        self.extras_mut().guards[kind as usize].insert(key)
    }
    pub(crate) fn inside_magic(&self, kind: Magic, key: &str) -> bool {
        self.extras
            .as_ref()
            .is_some_and(|e| e.guards[kind as usize].contains(key))
    }
    pub(crate) fn leave_magic(&mut self, kind: Magic, key: &str) {
        self.extras_mut().guards[kind as usize].remove(key);
    }
    pub(crate) fn reset_magic(&mut self) {
        if let Some(e) = self.extras.as_mut() {
            e.guards = Default::default();
        }
    }
    pub(crate) fn was_unset(&self, key: &str) -> bool {
        self.extras.as_ref().is_some_and(|e| e.unset.contains(key))
    }
    pub(crate) fn mark_unset(&mut self, key: String) {
        self.extras_mut().unset.insert(key);
    }
    pub(crate) fn clear_unset(&mut self, key: &str) {
        if let Some(e) = self.extras.as_mut() {
            e.unset.remove(key);
        }
    }
    pub(crate) fn extras_bytes(&self) -> usize {
        self.extras.as_ref().map_or(0, |e| {
            std::mem::size_of::<ObjectExtras>()
                + e.unset
                    .iter()
                    .chain(e.guards.iter().flatten())
                    .map(|k| k.len() + 48)
                    .sum::<usize>()
        })
    }
    pub fn native_resource(&self) -> Option<ResourceId> {
        self.extras.as_ref()?.native_resource
    }
    pub fn set_native_resource(&mut self, id: Option<ResourceId>) -> Option<ResourceId> {
        std::mem::replace(&mut self.extras_mut().native_resource, id)
    }
    pub fn has_property(&self, key: &str) -> bool {
        self.properties.contains_key(key)
    }
    pub fn property_count(&self) -> usize {
        self.properties.len()
    }
    /// Insert a storage key during construction, before the object escapes.
    pub fn initialize_property(&mut self, key: String, value: PhpValue) -> bool {
        self.properties.insert(key, value).is_none()
    }
    pub fn remove_property(&mut self, key: &str) {
        self.properties.shift_remove(key);
    }

    pub fn new(class_name: impl Into<String>) -> Self {
        Self {
            class_name: class_name.into(),
            properties: IndexMap::new(),
            extras: None,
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
}

impl Clone for ResourceArena {
    fn clone(&self) -> Self {
        // Native handles are never shared between requests, including warm worker snapshots.
        Self {
            inner: SlotMap::with_key(),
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
        self.inner.values().map(|r| r.estimated_bytes()).sum()
    }
    pub fn new() -> Self {
        Self {
            inner: SlotMap::with_key(),
        }
    }

    pub fn insert<R: PhpResource + 'static>(&mut self, resource: R) -> ResourceId {
        self.inner.insert(Box::new(resource))
    }

    pub fn get(&self, id: ResourceId) -> Option<&dyn PhpResource> {
        self.inner.get(id).map(|b| b.as_ref())
    }

    pub fn get_downcast<T: 'static>(&self, id: ResourceId) -> Option<&T> {
        self.inner.get(id)?.as_any().downcast_ref::<T>()
    }

    pub fn get_downcast_mut<T: 'static>(&mut self, id: ResourceId) -> Option<&mut T> {
        self.inner.get_mut(id)?.as_any_mut().downcast_mut::<T>()
    }

    pub fn remove(&mut self, id: ResourceId) -> Option<Box<dyn PhpResource>> {
        self.inner.remove(id)
    }

    pub fn clear(&mut self) {
        self.inner.clear();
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
    pub(crate) growth: usize,
}

impl ObjectArena {
    pub fn insert(&mut self, object: PhpObject) -> ObjectId {
        let base = std::mem::size_of::<PhpObject>() + object.class_name.len();
        self.growth = self.growth.saturating_add(base);
        for value in object.properties.values() {
            let payload = match value {
                PhpValue::String(text) => 24 + text.len(),
                PhpValue::Array(array) => 48 + array.len() * 32,
                _ => 16,
            };
            self.growth = self.growth.saturating_add(48 + payload);
        }
        self.slots.insert(object)
    }
}

impl std::ops::Deref for ObjectArena {
    type Target = SlotMap<ObjectId, PhpObject>;
    fn deref(&self) -> &Self::Target {
        &self.slots
    }
}

impl std::ops::DerefMut for ObjectArena {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.slots
    }
}
pub type ClosureArena = SlotMap<ClosureId, PhpClosure>;
pub type RefArena = SlotMap<RefId, PhpValue>;

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VarSlot>() == 16);
