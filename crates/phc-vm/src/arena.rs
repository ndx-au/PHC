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
    pub properties: IndexMap<String, PhpValue>,
    pub native_resource: Option<ResourceId>,
    pub unset_properties: std::collections::HashSet<String>,
    pub magic_sets: std::collections::HashSet<String>,
    pub magic_gets: std::collections::HashSet<String>,
    /// Property names currently inside `__isset` for this object. Prevents
    /// `isset($this->$name)` from re-entering `__isset` (Zend semantics).
    pub magic_issets: std::collections::HashSet<String>,
}

impl PhpObject {
    pub fn new(class_name: impl Into<String>) -> Self {
        Self {
            class_name: class_name.into(),
            properties: IndexMap::new(),
            native_resource: None,
            unset_properties: Default::default(),
            magic_sets: Default::default(),
            magic_gets: Default::default(),
            magic_issets: Default::default(),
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
