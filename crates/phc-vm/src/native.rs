//! A native suspension owns the next PHP call. The synchronous bridge drives
//! one request at a time. An iterative dispatcher can retain the descriptor
//! on its frame instead, including the continuation and writebacks.
use crate::{RequestIsolate, VmSignal, call::CallResult};
use indexmap::IndexMap;
use phc_value::PhpValue;

pub enum NativeOutcome {
    Return(PhpValue),
    InvokePhp(CallbackRequest),
    Throw(VmSignal),
}

pub type Continuation = Box<dyn FnOnce(&mut RequestIsolate, CallResult) -> NativeOutcome + Send>;

pub struct CallbackRequest {
    pub callable: PhpValue,
    pub args: Vec<PhpValue>,
    pub named: IndexMap<String, PhpValue>,
    pub resume: Continuation,
}

impl From<Result<PhpValue, VmSignal>> for NativeOutcome {
    fn from(result: Result<PhpValue, VmSignal>) -> Self {
        match result {
            Ok(value) => Self::Return(value),
            Err(signal) => Self::Throw(signal),
        }
    }
}

impl RequestIsolate {
    pub fn drive_native(
        &mut self,
        outcome: impl Into<NativeOutcome>,
    ) -> Result<PhpValue, VmSignal> {
        let mut next = outcome.into();
        loop {
            match next {
                NativeOutcome::Return(value) => return Ok(value),
                NativeOutcome::Throw(signal) => return Err(signal),
                NativeOutcome::InvokePhp(request) => {
                    self.check_native_budget()?;
                    let result = self.call_value(&request.callable, request.args, request.named);
                    next = (request.resume)(self, result);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScriptCache, core_registry};

    #[test]
    fn synchronous_bridge_preserves_values_and_signals() {
        let mut iso = RequestIsolate::new(core_registry().into(), ScriptCache::new());
        assert!(matches!(
            iso.drive_native(Ok(PhpValue::Int(7))),
            Ok(PhpValue::Int(7))
        ));
        assert!(matches!(
            iso.drive_native(NativeOutcome::Throw(VmSignal::Exit(23))),
            Err(VmSignal::Exit(23))
        ));
        iso.execute_source("<?php function inc($x){return $x+1;}", None);
        let request = CallbackRequest {
            callable: PhpValue::from_string("inc"),
            args: vec![PhpValue::Int(40)],
            named: IndexMap::new(),
            resume: Box::new(|_, result| result.map(|(v, _)| PhpValue::Int(v.to_int() + 1)).into()),
        };
        assert!(matches!(
            iso.drive_native(NativeOutcome::InvokePhp(request)),
            Ok(PhpValue::Int(42))
        ));
    }
}
