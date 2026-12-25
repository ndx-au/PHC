//! IDs are never recycled. Only counters are process wide. Names live with
//! the parsed file context and disappear when that generation is evicted.
use indexmap::IndexSet;
use phc_syntax::{Param, Stmt, UseCapture};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU32, AtomicU64, Ordering},
};

macro_rules! identity {
    ($name:ident, $int:ty, $atomic:ty) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub struct $name($int);
        impl $name {
            pub(crate) fn fresh() -> Self {
                static NEXT: $atomic = <$atomic>::new(0);
                let mut current = NEXT.load(Ordering::Relaxed);
                loop {
                    let next = current
                        .checked_add(1)
                        .expect("declaration identity space exhausted");
                    match NEXT.compare_exchange_weak(
                        current,
                        next,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(id) => return Self(id),
                        Err(actual) => current = actual,
                    }
                }
            }
        }
    };
}
identity!(UnitId, u32, AtomicU32);
identity!(ClassId, u64, AtomicU64);
identity!(FunctionId, u64, AtomicU64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SymbolId(pub(crate) u32);
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PropertySlot(pub(crate) u32);

#[derive(Debug)]
pub enum ClosureCaptureSpec {
    Named(Box<[String]>),
    Dynamic,
    Explicit(Box<[UseCapture]>),
}

#[derive(Debug)]
pub(crate) struct Capture {
    // Retain the AST while using its allocation identity as a cache key.
    body: Arc<Vec<Stmt>>,
    pub spec: ClosureCaptureSpec,
    pub yields: bool,
}

const LIMIT: usize = 4096;
#[derive(Debug)]
pub(crate) struct Unit {
    pub id: UnitId,
    names: RwLock<IndexSet<String>>,
    captures: RwLock<std::collections::HashMap<usize, Arc<Capture>>>,
    pub compiled: std::sync::OnceLock<std::sync::Weak<crate::compiled::CompiledUnit>>,
}

impl Default for Unit {
    fn default() -> Self {
        Self {
            id: UnitId::fresh(),
            names: Default::default(),
            captures: Default::default(),
            compiled: Default::default(),
        }
    }
}

pub type SymbolTable = IndexSet<String>;
impl Unit {
    pub fn compiled(&self) -> Option<Arc<crate::compiled::CompiledUnit>> {
        self.compiled.get()?.upgrade()
    }
    pub fn snapshot(&self) -> SymbolTable {
        self.names.read().unwrap().clone()
    }

    // Overflow falls back to the spelling already held by the declaration.
    pub fn symbol(&self, name: &str) -> Option<SymbolId> {
        if let Some(index) = self.names.read().unwrap().get_index_of(name) {
            return Some(SymbolId(index as u32));
        }
        if self.compiled.get().is_some() {
            return None;
        }
        let mut names = self.names.write().unwrap();
        (names.len() < LIMIT).then(|| SymbolId(names.insert_full(name.to_owned()).0 as u32))
    }

    pub fn capture(
        &self,
        params: &[Param],
        body: &Arc<Vec<Stmt>>,
        arrow: bool,
        uses: &[UseCapture],
    ) -> Arc<Capture> {
        if let Some(capture) = self.compiled().and_then(|u| u.capture(body)) {
            return capture;
        }
        let key = Arc::as_ptr(body) as usize;
        if let Some(found) = self.captures.read().unwrap().get(&key)
            && Arc::ptr_eq(&found.body, body)
        {
            return found.clone();
        }
        let spec = if arrow {
            crate::language::arrow_captures(params, body)
                .map_or(ClosureCaptureSpec::Dynamic, |names| {
                    ClosureCaptureSpec::Named(names.into_iter().collect())
                })
        } else {
            ClosureCaptureSpec::Explicit(uses.into())
        };
        let capture = Arc::new(Capture {
            spec,
            body: body.clone(),
            yields: crate::language::contains_yield_stmts(body),
        });
        let mut cache = self.captures.write().unwrap();
        if cache.len() < LIMIT {
            cache.insert(key, capture.clone());
        }
        capture
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_and_shareable() {
        fn share<T: Send + Sync>() {}
        share::<crate::registry::ClassTemplate>();
        share::<crate::registry::FunctionTemplate>();
        share::<ClosureCaptureSpec>();
        let unit = Unit::default();
        for i in 0..LIMIT {
            assert!(unit.symbol(&i.to_string()).is_some());
        }
        assert_eq!(unit.symbol("overflow"), None);
        assert_eq!(unit.symbol("0"), Some(SymbolId(0)));
        assert_ne!(unit.id, Unit::default().id);
    }
}
