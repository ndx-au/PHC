//! Request-local heap graph tracing and bounded diagnostics for the PHP value graph.

use crate::arena::VarSlot;
use crate::eval::{LBase, RequestIsolate};
use phc_value::{ArrayKey, ClosureId, ObjectId, PhpValue, RefId};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Arc;

pub(crate) const WEAK_KEYS_PROP: &str = "\0weak_keys";
pub(crate) const WEAK_VALUES_PROP: &str = "\0weak_values";
pub(crate) const WEAK_TARGET_PROP: &str = "\0weak_target";

#[derive(Debug, Clone)]
pub struct GcState {
    pub enabled: bool,
    pub running: bool,
    pub runs: u64,
    pub collected: u64,
    pub threshold: usize,
    pub buffer_size: usize,
    pub finalized_objects: HashSet<ObjectId>,
}

impl Default for GcState {
    fn default() -> Self {
        Self {
            enabled: true,
            running: false,
            runs: 0,
            collected: 0,
            threshold: 10_000,
            buffer_size: 10_000,
            finalized_objects: HashSet::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GcStatus {
    pub runs: u64,
    pub collected: u64,
    pub threshold: usize,
    pub roots: usize,
    pub running: bool,
    pub protected: bool,
    pub full: bool,
    pub buffer_size: usize,
}

#[derive(Debug, Default)]
pub struct ReachableGraph {
    pub objects: HashSet<ObjectId>,
    pub closures: HashSet<ClosureId>,
    pub references: HashSet<RefId>,
    pub arrays: HashSet<usize>,
    pub work: usize,
}

#[derive(Debug, Serialize)]
pub struct ArenaCensus {
    pub stored: usize,
    pub capacity: usize,
    /// Slots encountered in the observed graph. Absent if the work budget was exhausted.
    pub traced: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct HeapCensus {
    pub objects: ArenaCensus,
    pub closures: ArenaCensus,
    pub references: ArenaCensus,
    pub native_resources: usize,
    pub traced_arrays: Option<usize>,
    pub work: usize,
    pub work_limit: usize,
}

#[derive(Clone, Copy)]
enum Edge<'a> {
    Value(&'a PhpValue),
    Object(ObjectId),
    Reference(RefId),
}

pub(crate) struct Trace<'a> {
    pending: Vec<Edge<'a>>,
    objects: HashSet<ObjectId>,
    closures: HashSet<ClosureId>,
    references: HashSet<RefId>,
    arrays: HashSet<usize>,
    weak_maps: Vec<ObjectId>,
    traced_weak_entries: HashSet<(ObjectId, ArrayKey)>,
    work: usize,
    limit: Option<usize>,
}

type Budget = Result<(), ()>;

impl RequestIsolate {
    /// Trace all strongly reachable objects, closures, reference cells, and arrays from VM roots.
    ///
    /// `WeakReference` targets and `WeakMap` keys are NOT treated as strong roots.
    /// `WeakMap` values are traced ephemeron-style: only when both the `WeakMap` and the
    /// corresponding key object/closure are strongly reachable.
    ///
    /// Returns `None` if `work_limit` is `Some(limit)` and the work budget is exhausted.
    pub fn trace_reachable(&self, work_limit: Option<usize>) -> Option<ReachableGraph> {
        let mut trace = Trace::new(work_limit);
        trace.walk(self).ok()?;
        Some(ReachableGraph {
            objects: trace.objects,
            closures: trace.closures,
            references: trace.references,
            arrays: trace.arrays,
            work: trace.work,
        })
    }

    pub(crate) fn finalize_unset_object(
        &mut self,
        id: ObjectId,
        ctx: &mut crate::CallContext,
    ) -> Result<PhpValue, crate::VmSignal> {
        if crate::fiber::is_suspended(self, id) {
            if !self.trace_reachable(None).unwrap().objects.contains(&id) {
                crate::fiber::close(self, id)?;
            }
            return Ok(PhpValue::Null);
        }
        if self.gc.finalized_objects.contains(&id)
            || self
                .find_method(&self.object_class_lower(id), "__destruct")
                .is_none()
        {
            return Ok(PhpValue::Null);
        }
        // Trace the object's outgoing edges too. Cycles belong to the collector.
        let mut trace = Trace::new(None);
        if let Some(object) = self.arena.get(id) {
            trace
                .slots(object.slots().map(|(_, v)| v))
                .expect("unbounded trace");
        }
        trace.walk(self).expect("unbounded trace");
        if !trace.objects.contains(&id) {
            self.gc.finalized_objects.insert(id);
            return ctx.invoke(Self::destructor(id), vec![], |_, _, answer| {
                answer.map(|_| PhpValue::Null)
            });
        }
        Ok(PhpValue::Null)
    }

    pub fn gc_enable(&mut self) {
        self.gc.enabled = true;
    }

    pub fn gc_disable(&mut self) {
        self.gc.enabled = false;
    }

    pub fn gc_enabled(&self) -> bool {
        self.gc.enabled
    }

    pub fn gc_status(&self) -> GcStatus {
        GcStatus {
            runs: self.gc.runs,
            collected: self.gc.collected,
            threshold: self.gc.threshold,
            roots: self.arena.len() + self.closures.len() + self.refs.len(),
            running: self.gc.running,
            protected: self.gc.running,
            full: false,
            buffer_size: self.gc.buffer_size,
        }
    }

    /// Run a full request-local mark-and-sweep cycle collection with PHP 8.4 destructor timing
    /// and PEP 442-style resurrection recheck.
    ///
    /// Re-entrant calls (e.g. from inside `__destruct()`) return `Ok(0)` immediately without
    /// corrupting GC state or double-finalizing objects.
    pub fn collect_cycles(&mut self) -> Result<usize, crate::VmSignal> {
        let mut ctx = crate::CallContext::new(vec![], false, self.current_line);
        let outcome = self.collect_cycles_native(&mut ctx);
        self.drive_native(&mut ctx, outcome)
            .map(|value| value.to_int() as usize)
    }

    pub fn collect_cycles_native(
        &mut self,
        ctx: &mut crate::CallContext,
    ) -> Result<PhpValue, crate::VmSignal> {
        if self.gc.running {
            return Ok(PhpValue::Int(0));
        }
        self.gc.running = true;
        let result = self.prepare_collection(ctx);
        if ctx.pending.is_none() {
            self.gc.running = false;
        }
        result
    }

    fn prepare_collection(
        &mut self,
        ctx: &mut crate::CallContext,
    ) -> Result<PhpValue, crate::VmSignal> {
        let initial = self.trace_reachable(None).expect("unbounded trace");

        let abandoned: Vec<_> = self
            .arena
            .iter()
            .filter_map(|(id, _)| {
                (!initial.objects.contains(&id) && crate::fiber::is_suspended(self, id))
                    .then_some(id)
            })
            .collect();
        for id in &abandoned {
            crate::fiber::close(self, *id)?;
        }
        let initial = if abandoned.is_empty() {
            initial
        } else {
            self.trace_reachable(None).unwrap()
        };

        // Identify unreachable objects with `__destruct()` that have not yet been finalized.
        let to_finalize: Vec<ObjectId> = self
            .arena
            .iter()
            .filter_map(|(id, obj)| {
                if initial.objects.contains(&id) || self.gc.finalized_objects.contains(&id) {
                    return None;
                }
                let class_lower = obj.class_name.to_ascii_lowercase();
                self.find_method(&class_lower, "__destruct").map(|_| id)
            })
            .collect();

        if to_finalize.is_empty() {
            return Ok(self.sweep(initial));
        }
        self.resume_finalizers(ctx, to_finalize.into_iter())
    }

    fn resume_finalizers(
        &mut self,
        ctx: &mut crate::CallContext,
        mut pending: std::vec::IntoIter<ObjectId>,
    ) -> Result<PhpValue, crate::VmSignal> {
        let Some(id) = pending.next() else {
            // A destructor may resurrect any part of its outgoing graph.
            let live = self.trace_reachable(None).expect("unbounded trace");
            let count = self.sweep(live);
            self.gc.running = false;
            return Ok(count);
        };
        self.gc.finalized_objects.insert(id);
        ctx.invoke(Self::destructor(id), vec![], move |iso, ctx, answer| {
            if let Err(error) = answer {
                iso.gc.running = false;
                return Err(error);
            }
            iso.resume_finalizers(ctx, pending)
        })
    }

    fn destructor(id: ObjectId) -> PhpValue {
        PhpValue::from_array(phc_value::PhpArray::from_vec(vec![
            PhpValue::Object(id),
            PhpValue::from_string("__destruct"),
        ]))
    }

    fn sweep(&mut self, reachable: ReachableGraph) -> PhpValue {
        let garbage: Vec<_> = self
            .arena
            .iter()
            .filter(|(id, _)| !reachable.objects.contains(id))
            .filter_map(|(_, o)| o.native_resource())
            .filter(|&rid| {
                self.resources
                    .get_downcast::<crate::fiber::FiberState>(rid)
                    .is_some()
                    || self
                        .resources
                        .get_downcast::<crate::language::GeneratorState>(rid)
                        .is_some()
            })
            .collect();
        for rid in garbage {
            self.resources.remove(rid);
        }
        let obj_before = self.arena.len();
        self.arena.retain(|id, _| reachable.objects.contains(&id));
        let reclaimed_objects = obj_before.saturating_sub(self.arena.len());

        let clo_before = self.closures.len();
        self.closures
            .retain(|id, _| reachable.closures.contains(&id));
        let reclaimed_closures = clo_before.saturating_sub(self.closures.len());

        let ref_before = self.refs.len();
        self.refs.retain(|id, _| reachable.references.contains(&id));
        let reclaimed_refs = ref_before.saturating_sub(self.refs.len());

        self.reference_constraints.retain(|id, owners| {
            owners
                .retain(|base| !matches!(base,LBase::Prop(o,_) if !reachable.objects.contains(o)));
            reachable.references.contains(id) && !owners.is_empty()
        });
        self.gc
            .finalized_objects
            .retain(|id| self.arena.contains_key(*id));

        // Clear WeakReference targets and WeakMap entries pointing to reclaimed nodes.
        self.clear_dead_weak_entries();

        let reclaimed = reclaimed_objects + reclaimed_closures + reclaimed_refs;
        self.gc.runs = self.gc.runs.saturating_add(1);
        self.gc.collected = self.gc.collected.saturating_add(reclaimed as u64);
        self.reconcile_memory_accounting();
        PhpValue::Int(reclaimed as i64)
    }

    fn clear_dead_weak_entries(&mut self) {
        let weak_ids: Vec<(ObjectId, bool)> = self
            .arena
            .iter()
            .filter_map(|(id, obj)| {
                if obj.class_name.eq_ignore_ascii_case("WeakReference") {
                    Some((id, false))
                } else if obj.class_name.eq_ignore_ascii_case("WeakMap") {
                    Some((id, true))
                } else {
                    None
                }
            })
            .collect();

        for (id, is_map) in weak_ids {
            if !is_map {
                let target_dead = self
                    .arena
                    .get(id)
                    .and_then(|o| o.value(WEAK_TARGET_PROP))
                    .is_some_and(|v| match v {
                        PhpValue::Object(tid) => !self.arena.contains_key(*tid),
                        PhpValue::Closure(tid) => !self.closures.contains_key(*tid),
                        _ => false,
                    });
                if target_dead && let Some(obj) = self.arena.get_mut(id) {
                    obj.initialize_property(WEAK_TARGET_PROP.to_string(), PhpValue::Null);
                }
            } else {
                let dead_keys: Vec<ArrayKey> = self
                    .arena
                    .get(id)
                    .and_then(|o| o.value(WEAK_KEYS_PROP))
                    .and_then(|v| match v {
                        PhpValue::Array(a) => Some(a),
                        _ => None,
                    })
                    .map(|keys_arr| {
                        keys_arr
                            .iter()
                            .filter_map(|(k, v)| {
                                let dead = match v {
                                    PhpValue::Object(tid) => !self.arena.contains_key(*tid),
                                    PhpValue::Closure(tid) => !self.closures.contains_key(*tid),
                                    _ => false,
                                };
                                dead.then(|| k.clone())
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                if !dead_keys.is_empty()
                    && let Some(obj) = self.arena.get_mut(id)
                {
                    for prop in [WEAK_KEYS_PROP, WEAK_VALUES_PROP] {
                        if let Some(PhpValue::Array(arr)) = obj.value(prop).cloned() {
                            let mut next = (*arr).clone();
                            for k in &dead_keys {
                                next.remove(k);
                            }
                            obj.initialize_property(prop.to_string(), PhpValue::from_array(next));
                        }
                    }
                }
            }
        }
    }

    /// Experimental collection for plain objects in a CLI isolate using PHC's built-in
    /// extensions. Native integrations must keep this disabled until their roots are audited.
    pub fn enable_plain_object_gc(&mut self) {
        self.plain_object_gc_at = Some(1024);
    }

    pub(crate) fn maybe_reclaim_plain_objects(&mut self) -> Result<(), crate::VmSignal> {
        if !self.gc.enabled || self.gc.running {
            return Ok(());
        }
        let alloc_threshold = if self.limits.max_memory_bytes > 0 {
            // Keep the normal collection interval for roomy isolates and
            // shorten it for small quotas (2,048 objects at 16 MiB).
            self.gc
                .threshold
                .min((self.limits.max_memory_bytes / 8192).max(256))
        } else {
            self.gc.threshold
        };
        let near_memory_limit = self.limits.max_memory_bytes > 0
            && self.gc_alloc_count >= 256
            && self.current_estimated_bytes()
                >= self.limits.max_memory_bytes - self.limits.max_memory_bytes / 4;
        if self.gc_alloc_count >= alloc_threshold || near_memory_limit {
            self.collect_cycles()?;
        }
        Ok(())
    }

    /// Observe stored PHP values after the main entry point has returned and shutdown hooks
    /// have finished. Weak containers are traced with ephemeron semantics (weak targets/keys
    /// are not strong roots). Evaluator temporaries are outside this diagnostic's scope.
    pub fn end_request_heap_census(&self, work_limit: usize) -> HeapCensus {
        let mut trace = Trace::new(Some(work_limit));
        let complete = trace.walk(self).is_ok();
        let arena = |stored, capacity, traced| ArenaCensus {
            stored,
            capacity,
            traced: complete.then_some(traced),
        };
        HeapCensus {
            objects: arena(self.arena.len(), self.arena.capacity(), trace.objects.len()),
            closures: arena(
                self.closures.len(),
                self.closures.capacity(),
                trace.closures.len(),
            ),
            references: arena(
                self.refs.len(),
                self.refs.capacity(),
                trace.references.len(),
            ),
            native_resources: self.resources.len(),
            traced_arrays: complete.then_some(trace.arrays.len()),
            work: trace.work,
            work_limit,
        }
    }
}

impl<'a> Trace<'a> {
    fn new(work_limit: Option<usize>) -> Self {
        Self {
            pending: Vec::new(),
            objects: HashSet::new(),
            closures: HashSet::new(),
            references: HashSet::new(),
            arrays: HashSet::new(),
            weak_maps: Vec::new(),
            traced_weak_entries: HashSet::new(),
            work: 0,
            limit: work_limit,
        }
    }

    fn charge(&mut self) -> Budget {
        if let Some(limit) = self.limit
            && self.work == limit
        {
            return Err(());
        }
        self.work += 1;
        Ok(())
    }

    fn push(&mut self, edge: Edge<'a>) -> Budget {
        self.charge()?;
        self.pending.push(edge);
        Ok(())
    }

    pub(crate) fn values(&mut self, values: impl IntoIterator<Item = &'a PhpValue>) -> Budget {
        for value in values {
            self.push(Edge::Value(value))?;
        }
        Ok(())
    }

    pub(crate) fn reference_ids(&mut self, ids: impl IntoIterator<Item = RefId>) -> Budget {
        for id in ids {
            self.push(Edge::Reference(id))?;
        }
        Ok(())
    }

    pub(crate) fn slots(&mut self, slots: impl IntoIterator<Item = &'a VarSlot>) -> Budget {
        for slot in slots {
            self.push(match slot {
                VarSlot::Value(value) => Edge::Value(value),
                VarSlot::Ref(id) => Edge::Reference(*id),
            })?;
        }
        Ok(())
    }

    pub(crate) fn object(&mut self, id: ObjectId) -> Budget {
        self.push(Edge::Object(id))
    }
    pub(crate) fn execution(
        &mut self,
        frames: &'a [crate::eval::CallFrame],
        transfers: &'a [crate::vm_dispatch::Transfer],
        windows: &'a [VarSlot],
        registers: &'a [crate::vm_dispatch::BytecodeFrame],
        natives: &'a [crate::native::NativeFrame],
    ) -> Budget {
        for frame in frames {
            self.charge()?;
            self.slots(frame.vars.values())?;
            self.values(&frame.args)?;
            self.values(&frame.named_variadic)?;
            self.reference_ids(frame.returned_reference)?;
            if let Some(object) = frame.this_obj {
                self.push(Edge::Object(object))?;
            }
        }
        for transfer in transfers {
            use crate::vm_dispatch::Transfer;
            match transfer {
                Transfer::Throw(id) => self.push(Edge::Object(*id))?,
                Transfer::Return(Some(value)) => self.values([value])?,
                _ => {}
            }
        }
        self.slots(windows.iter())?;
        for bc_frame in registers {
            self.charge()?;
            self.values(&bc_frame.locals)?;
        }
        for native in natives {
            self.values(&native.ctx.args)?;
            self.values(&native.ctx.scratch)?;
            self.values(native.ctx.named_args.values())?;
            self.values(native.ctx.ref_writebacks.values())?;
            self.values([&native.request.callable])?;
            for arg in native
                .ctx
                .argument_paths
                .iter()
                .chain(&native.request.paths)
            {
                if let Some(path) = &arg.path {
                    self.path_root(&path.base)?;
                }
            }
        }
        Ok(())
    }

    fn roots(&mut self, iso: &'a RequestIsolate) -> Budget {
        self.execution(
            &iso.frames,
            &iso.unwinds,
            &iso.parked_registers,
            &iso.bytecode_frames,
            &iso.native_frames,
        )?;
        self.values(iso.superglobals.values())?;
        self.values(iso.constants.values())?;
        self.values(&iso.autoloaders)?;
        self.values(&iso.error_handlers)?;
        self.values(&iso.exception_handlers)?;
        self.reference_ids(iso.static_vars.values().copied())?;
        self.reference_ids(iso.global_refs.values().copied())?;
        self.reference_ids(iso.returned_reference)?;
        for resource in iso.resources.values() {
            self.charge()?;
            if let Some(f) = resource.as_any().downcast_ref::<crate::fiber::FiberState>() {
                if let Some(id) = f.running() {
                    self.object(id)?;
                }
            } else if let Some(g) = resource
                .as_any()
                .downcast_ref::<crate::language::GeneratorState>()
            {
                if let Some(id) = g.running() {
                    self.object(id)?;
                }
            } else {
                self.values(resource.php_values())?;
            }
        }
        for (callable, args) in &iso.shutdown_functions {
            self.push(Edge::Value(callable))?;
            self.values(args)?;
        }
        for values in iso.native_static_slots.values() {
            self.slots(values.values())?;
        }
        for class in iso.classes.values() {
            self.charge()?;
            self.values(class.static_properties.values())?;
            self.slots(class.static_slots.values())?;
            self.values(class.constants.values())?;
            if let Some(defaults) = &class.resolved_defaults {
                self.slots(
                    defaults
                        .iter()
                        .filter_map(crate::arena::PropertyValue::present),
                )?;
            }
        }
        if let Some(object) = iso.active_fiber {
            self.push(Edge::Object(object))?;
        }
        if let Some(paths) = &iso.argument_paths {
            for argument in paths {
                self.charge()?;
                if let Some(path) = &argument.path {
                    self.path_root(&path.base)?;
                }
            }
        }
        for values in iso.ext_roots.values() {
            self.values(values)?;
        }
        Ok(())
    }

    pub(crate) fn path_root(&mut self, base: &LBase) -> Budget {
        match base {
            LBase::Prop(id, _) => self.push(Edge::Object(*id)),
            LBase::Reference(id) => self.push(Edge::Reference(*id)),
            LBase::Var(_) | LBase::StaticProp(_, _) => Ok(()),
        }
    }

    fn walk(&mut self, iso: &'a RequestIsolate) -> Budget {
        self.roots(iso)?;
        loop {
            while let Some(edge) = self.pending.pop() {
                match edge {
                    Edge::Value(PhpValue::Object(id)) => self.push(Edge::Object(*id))?,
                    Edge::Object(id) => {
                        if let Some(object) = iso.arena.get(id)
                            && self.objects.insert(id)
                        {
                            if let Some(rid) = object.native_resource() {
                                if let Some(resource) = iso.resources.get(rid) {
                                    for child in resource.owned_objects() {
                                        self.object(child)?;
                                    }
                                }
                                if let Some(f) =
                                    iso.resources.get_downcast::<crate::fiber::FiberState>(rid)
                                {
                                    f.trace(self)?;
                                }
                                if let Some(g) = iso
                                    .resources
                                    .get_downcast::<crate::language::GeneratorState>(rid)
                                {
                                    g.trace(self)?;
                                }
                            }
                            let weak = object.class_name.eq_ignore_ascii_case("WeakReference");
                            let map = object.class_name.eq_ignore_ascii_case("WeakMap");
                            if map {
                                self.weak_maps.push(id);
                            }
                            self.slots(object.slots().filter_map(|(k, slot)| {
                                if weak && k == WEAK_TARGET_PROP
                                    || map && (k == WEAK_KEYS_PROP || k == WEAK_VALUES_PROP)
                                {
                                    None
                                } else {
                                    Some(slot)
                                }
                            }))?;
                        }
                    }
                    Edge::Reference(id) => {
                        if let Some(value) = iso.refs.get(id)
                            && self.references.insert(id)
                        {
                            self.push(Edge::Value(value))?;
                            // Type constraints do not keep the owning object alive.
                        }
                    }
                    Edge::Value(PhpValue::Array(array))
                        if self.arrays.insert(Arc::as_ptr(array) as usize) =>
                    {
                        self.values(array.values())?;
                        self.reference_ids(array.reference_slots().map(|(_, id)| *id))?;
                    }
                    Edge::Value(PhpValue::Closure(id)) => {
                        if let Some(closure) = iso.closures.get(*id)
                            && self.closures.insert(*id)
                        {
                            self.slots(closure.captured.values())?;
                            self.values(&closure.target)?;
                            if let Some(object) = closure.bound_this {
                                self.push(Edge::Object(object))?;
                            }
                        }
                    }
                    Edge::Value(_) => {}
                }
            }

            // Ephemeron fixed-point pass: for every reachable WeakMap, trace values whose
            // corresponding key object/closure is strongly reachable.
            let mut progressed = false;
            for wm_id in self.weak_maps.clone() {
                let Some(wm) = iso.arena.get(wm_id) else {
                    continue;
                };
                let Some(PhpValue::Array(keys_arr)) = wm.value(WEAK_KEYS_PROP) else {
                    continue;
                };
                let values_arr = match wm.value(WEAK_VALUES_PROP) {
                    Some(PhpValue::Array(a)) => Some(a),
                    _ => None,
                };
                for (array_key, key_val) in keys_arr.iter() {
                    let key_alive = match key_val {
                        PhpValue::Object(kid) => self.objects.contains(kid),
                        PhpValue::Closure(kid) => self.closures.contains(kid),
                        _ => false,
                    };
                    if key_alive && self.traced_weak_entries.insert((wm_id, array_key.clone())) {
                        progressed = true;
                        if let Some(vals) = values_arr {
                            if let Some(val) = vals.get(&array_key) {
                                self.push(Edge::Value(val))?;
                            }
                            if let Some(ref_id) = vals.reference(&array_key) {
                                self.push(Edge::Reference(ref_id))?;
                            }
                        }
                    }
                }
            }
            if !progressed {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclamation_preserves_unmodeled_object_graphs() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        isolate.enable_plain_object_gc();
        let outcome = isolate.execute_source(
            "<?php
            $object = new stdClass();
            $weak = WeakReference::create($object);
            unset($object);
            for ($i = 0; $i < 1200; ++$i) {
                $tmp = new stdClass();
                unset($tmp);
            }
            echo $weak->get() instanceof stdClass ? 'kept' : 'lost';",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        assert_eq!(isolate.take_output(), b"kept");
        assert_eq!(isolate.arena.len(), 1202);
    }

    #[test]
    fn dynamic_arrow_uses_snapshot_of_named_variable() {
        let mut iso =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let result = iso.execute_source(
            "<?php $x=42; $name='x'; $f=fn()=>$$name; $x=1; echo $f();",
            None,
        );
        assert_eq!(result.exit_code, 0, "{result:?}");
        assert_eq!(iso.take_output(), b"42");
    }

    #[test]
    fn arrow_leaves_unrelated_array_unique() {
        let mut iso =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = iso.execute_source(
            "<?php
            $large = [];
            for ($i=0; $i<4096; $i+=1) { $large[] = $i; }
            $f = fn($x) => $x+1;
            $g = fn() => fn($large) => $large;
            ",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        let Some(VarSlot::Value(PhpValue::Array(a))) = iso.frame().vars.get("large") else {
            panic!()
        };
        assert_eq!(Arc::strong_count(a), 1);
        let before = Arc::as_ptr(a);
        assert_eq!(
            iso.execute_source("<?php $large[0] = 42;", None).exit_code,
            0
        );
        let Some(VarSlot::Value(PhpValue::Array(a))) = iso.frame().vars.get("large") else {
            panic!()
        };
        assert_eq!(before, Arc::as_ptr(a));
        assert!(iso.closures.values().all(|c| c.captured.is_empty()));
    }

    #[test]
    fn census_follows_captures_and_leaves_discarded_cycles_stored() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = isolate.execute_source(
            "<?php
            $alive = new stdClass();
            $discarded = new stdClass();
            $discarded->cycle = $discarded;
            unset($discarded);
            $alias =& $alive;
            $keep = static function () use (&$alias) { return $alias; };
            unset($alive, $alias);",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        let snapshot = isolate.end_request_heap_census(10_000);
        assert_eq!(snapshot.objects.stored, 2);
        assert_eq!(snapshot.objects.traced, Some(1));
        assert_eq!(snapshot.closures.traced, Some(1));
        assert_eq!(snapshot.references.traced, Some(1));
        assert_eq!(isolate.arena.len(), 2);

        let limited = isolate.end_request_heap_census(1);
        assert_eq!(limited.objects.stored, 2);
        assert_eq!(limited.objects.traced, None);
        assert_eq!(limited.work, 1);
    }

    #[test]
    fn trace_covers_roots_containers_cycles_and_deep_nesting() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = isolate.execute_source(
            "<?php
            class Node {
                public $next = null;
                public static $rooted = null;
            }
            Node::$rooted = new Node();
            $GLOBALS['g'] = new Node();
            $bound = new Node();
            $closure = (function () { return $this; })->bindTo($bound);
            unset($bound);

            // Unreachable cycles of every shape: object-object, object-array-object, closure-object, ref-cycle
            $a = new Node();
            $b = new Node();
            $a->next = $b;
            $b->next = $a;
            unset($a, $b);

            $c = new Node();
            $arr = [$c];
            $c->next = $arr;
            unset($c, $arr);

            $d = new Node();
            $d->next = static function () use ($d) { return $d; };
            unset($d);

            $r1 = new Node();
            $r2 =& $r1;
            $r1->next =& $r2;
            unset($r1, $r2);

            // Deeply nested live chain (tests iterative non-recursive traversal)
            $head = new Node();
            $cur = $head;
            for ($i = 0; $i < 400; ++$i) {
                $cur->next = new Node();
                $cur = $cur->next;
            }
            unset($cur);",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        let graph = isolate.trace_reachable(None).expect("unbounded trace");
        // Live: Node::$rooted (1), $GLOBALS['g'] (1), $bound via $closure (1), $head chain (401) = 404
        // Dead: $a, $b, $c, $d, $r1 = 5
        assert_eq!(isolate.arena.len(), 409);
        assert_eq!(graph.objects.len(), 404);
        // Closures: original unbound (dead), bound $closure (live), $d->next (dead) = 3 total, 1 live
        assert_eq!(isolate.closures.len(), 3);
        assert_eq!(graph.closures.len(), 1);
    }

    #[test]
    fn trace_weak_reference_and_weak_map_ephemeron_semantics() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = isolate.execute_source(
            "<?php
            $deadTarget = new stdClass();
            $wrDead = WeakReference::create($deadTarget);
            unset($deadTarget);

            $liveTarget = new stdClass();
            $wrLive = WeakReference::create($liveTarget);

            $wm = new WeakMap();
            $deadKey = new stdClass();
            $deadVal = new stdClass();
            $wm[$deadKey] = $deadVal;
            unset($deadKey, $deadVal);

            $liveKey = new stdClass();
            $ephemeronVal = new stdClass();
            $wm[$liveKey] = $ephemeronVal;
            unset($ephemeronVal);",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        let graph = isolate.trace_reachable(None).expect("unbounded trace");
        // Stored objects: deadTarget, wrDead, liveTarget, wrLive, wm, deadKey, deadVal, liveKey, ephemeronVal = 9
        // Reachable: wrDead, liveTarget, wrLive, wm, liveKey, ephemeronVal = 6
        // Unreachable: deadTarget, deadKey, deadVal = 3
        assert_eq!(isolate.arena.len(), 9);
        assert_eq!(graph.objects.len(), 6);
    }

    #[test]
    fn trace_includes_ext_roots() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let id = isolate.create_object("stdclass").expect("create object");
        // Before registering as ext root, object is unreachable.
        let before = isolate.trace_reachable(None).expect("trace");
        assert!(!before.objects.contains(&id));
        // After registering as ext root, object is strongly reachable.
        isolate.set_ext_roots("test.root", vec![PhpValue::Object(id)]);
        let after = isolate.trace_reachable(None).expect("trace");
        assert!(after.objects.contains(&id));
    }

    #[test]
    fn collect_cycles_reclaims_cycles_and_clears_weak_containers() {
        for is_cli in [true, false] {
            let mut isolate =
                RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
            isolate.is_cli = is_cli;
            let outcome = isolate.execute_source(
                "<?php
                class BoxNode { public $peer = null; }
                $a = new BoxNode();
                $b = new BoxNode();
                $a->peer = $b;
                $b->peer = $a;
                $wr = WeakReference::create($a);
                $wm = new WeakMap();
                $wm[$a] = 'secret';
                unset($a, $b);

                $c = new BoxNode();
                $c->peer = static function () use ($c) { return $c; };
                unset($c);",
                None,
            );
            assert_eq!(outcome.exit_code, 0, "{outcome:?}");
            let reclaimed = isolate.collect_cycles().expect("collect_cycles");
            assert!(
                reclaimed >= 4,
                "expected >=4 reclaimed nodes, got {reclaimed}"
            );

            let check = isolate.execute_source(
                "<?php
                echo ($wr->get() === null ? 'wr:null' : 'wr:alive') . '|wm:' . count($wm);",
                None,
            );
            assert_eq!(check.exit_code, 0, "{check:?}");
            assert_eq!(isolate.take_output(), b"wr:null|wm:0");
        }
    }

    #[test]
    fn collect_cycles_runs_destructor_once_and_honors_resurrection() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let outcome = isolate.execute_source(
            "<?php
            class Payload {
                public string $tag = 'alive';
            }
            class Phoenix {
                public $selfRef = null;
                public $dep = null;
                public static int $destructs = 0;
                public function __destruct() {
                    self::$destructs++;
                    $GLOBALS['saved'] = $this;
                }
            }
            $p = new Phoenix();
            $p->selfRef = $p;
            $p->dep = new Payload();
            unset($p);",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");

        // First collection runs __destruct(), which resurrects $p and its transitive dep.
        let reclaimed_first = isolate.collect_cycles().expect("first collect");
        assert_eq!(reclaimed_first, 0);

        let verify = isolate.execute_source(
            "<?php
            echo Phoenix::$destructs . ':' . $GLOBALS['saved']->dep->tag;
            $GLOBALS['saved'] = null;",
            None,
        );
        assert_eq!(verify.exit_code, 0, "{verify:?}");
        assert_eq!(isolate.take_output(), b"1:alive");

        // Second collection reclaims the now-unreachable Phoenix + Payload without double-destruct.
        let reclaimed_second = isolate.collect_cycles().expect("second collect");
        assert_eq!(reclaimed_second, 2);

        let verify2 = isolate.execute_source("<?php echo Phoenix::$destructs;", None);
        assert_eq!(verify2.exit_code, 0, "{verify2:?}");
        assert_eq!(isolate.take_output(), b"1");
    }

    #[test]
    fn collect_cycles_guards_reentrant_collection_inside_destructor() {
        let mut reg = crate::core_registry();
        reg.register_function("test_gc_collect", |iso, _| {
            let n = iso.collect_cycles()?;
            Ok(PhpValue::Int(n as i64))
        });
        let mut isolate = RequestIsolate::new(Arc::new(reg), crate::ScriptCache::new());
        let outcome = isolate.execute_source(
            "<?php
            class Reentrant {
                public $selfRef = null;
                public static int $runs = 0;
                public static int $nested = -1;
                public function __destruct() {
                    self::$runs++;
                    self::$nested = test_gc_collect();
                }
            }
            $r = new Reentrant();
            $r->selfRef = $r;
            unset($r);
            $collected = test_gc_collect();
            echo Reentrant::$runs . ':' . Reentrant::$nested . ':' . $collected;",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        assert_eq!(isolate.take_output(), b"1:0:1");
    }

    #[test]
    fn cyclic_allocation_probe_20k_objects_completes_within_16mib() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        isolate.limits.max_memory_bytes = 16 * 1024 * 1024;
        let outcome = isolate.execute_source(
            "<?php
            class CycleItem {
                public $selfRef = null;
                public string $payload = '';
            }
            $kb = 'a';
            for ($j = 0; $j < 10; ++$j) { $kb .= $kb; }
            for ($i = 0; $i < 20000; ++$i) {
                $o = new CycleItem();
                $o->selfRef = $o;
                $o->payload = $kb . $i;
                unset($o);
            }
            echo 'ok';",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        assert_eq!(isolate.take_output(), b"ok");
        assert!(
            isolate.gc_status().runs >= 1,
            "expected paced GC to run at least once"
        );
        assert!(
            isolate.arena.len() < 4096,
            "expected arena to stay bounded, got {}",
            isolate.arena.len()
        );
    }

    #[test]
    fn live_growing_object_graph_hits_memory_limit_deterministically() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        isolate.limits.max_memory_bytes = 4 * 1024 * 1024;
        let outcome = isolate.execute_source(
            "<?php
            $kb = 'x';
            for ($j = 0; $j < 10; ++$j) { $kb .= $kb; }
            $keep = [];
            for ($i = 0; $i < 10000; ++$i) {
                $o = new stdClass();
                $o->data = $kb . $i;
                $keep[] = $o;
            }
            echo 'should_not_reach';",
            None,
        );
        assert_ne!(outcome.exit_code, 0, "live growing graph must hit OOM");
        assert!(
            outcome
                .fatal
                .as_deref()
                .is_some_and(|m| m.to_ascii_lowercase().contains("memory")),
            "expected memory limit fatal, got {:?}",
            outcome.fatal
        );
    }

    #[test]
    fn incremental_memory_usage_and_peak_are_o1_and_monotonic() {
        let mut isolate =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let start = isolate.reported_memory_usage();
        let outcome = isolate.execute_source(
            "<?php
            $big = 'z';
            for ($j = 0; $j < 16; ++$j) { $big .= $big; }
            $o = new stdClass();
            $o->buf = $big;",
            None,
        );
        assert_eq!(outcome.exit_code, 0, "{outcome:?}");
        let mid = isolate.reported_memory_usage();
        let peak_mid = isolate.reported_peak_memory_usage();
        assert!(mid > start + 65536, "mid={mid}, start={start}");
        assert!(peak_mid >= mid);

        let clear = isolate.execute_source("<?php unset($big, $o);", None);
        assert_eq!(clear.exit_code, 0, "{clear:?}");
        isolate.collect_cycles().expect("collect");
        let after = isolate.reported_memory_usage();
        let peak_after = isolate.reported_peak_memory_usage();
        assert!(after < mid, "after={after} should drop below mid={mid}");
        assert!(peak_after >= peak_mid, "peak must remain monotonic");
    }
}
