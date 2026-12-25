//! The current allocation owner is scoped to PHP execution. Each backing
//! allocation retains its own meter so drops also work after a worker move.
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Clone, Debug, Default)]
pub struct Quota(Option<Arc<AtomicUsize>>);
thread_local! {static CURRENT:RefCell<Quota>=const{RefCell::new(Quota(None))};}

#[must_use]
pub struct Scope(Quota, std::marker::PhantomData<std::rc::Rc<()>>);
impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.replace(std::mem::take(&mut self.0));
    }
}
impl Quota {
    pub fn new() -> Self {
        Self(Some(Arc::default()))
    }
    pub fn enter(&self) -> Scope {
        Scope(CURRENT.replace(self.clone()), std::marker::PhantomData)
    }
    pub(crate) fn active(&self) -> bool {
        self.0.is_some()
    }
    pub fn bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |q| q.load(Ordering::Relaxed))
    }
    pub(crate) fn current() -> Self {
        CURRENT.with_borrow(Clone::clone)
    }
    pub(crate) fn resize(&self, old: usize, new: usize) {
        if old != new
            && let Some(q) = &self.0
        {
            q.fetch_add(new.wrapping_sub(old), Ordering::Relaxed);
        }
    }
}
impl Quota {
    pub fn reservation(&self) -> Reservation {
        Reservation(self.clone(), 0)
    }
}
pub struct Reservation(Quota, usize);
impl Reservation {
    pub fn set(&mut self, bytes: usize) {
        self.0.resize(self.1, bytes);
        self.1 = bytes;
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhpArray, PhpValue};
    #[test]
    fn backing_charges_follow_cow_and_release_after_scope() {
        let meter = Quota::new();
        let values = {
            let _scope = meter.enter();
            let mut a = PhpArray::with_capacity(4096);
            assert!(meter.bytes() >= 4096 * size_of::<PhpValue>());
            a.push(PhpValue::from_string("x".repeat(8192)));
            let v = PhpValue::from_array(a);
            let before = meter.bytes();
            let mut alias = v.clone();
            assert_eq!(meter.bytes(), before);
            alias
                .as_array_mut()
                .unwrap()
                .insert("key", PhpValue::Int(2));
            assert!(meter.bytes() > before);
            drop(alias);
            assert_eq!(meter.bytes(), before);
            v
        };
        drop(values);
        assert_eq!(meter.bytes(), 0);
    }
}
