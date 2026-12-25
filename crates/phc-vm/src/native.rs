//! Native call state survives PHP re-entry. Extension code stores intermediate
//! PHP values in the context so that the collector can see them.
use crate::{CallContext, RequestIsolate, VmSignal, call::CallResult, references::ArgumentPath};
use indexmap::IndexMap;
use phc_value::PhpValue;

type ResultValue = Result<PhpValue, VmSignal>;
pub enum NativeOutcome {
    Return(PhpValue),
    InvokePhp(Box<CallbackRequest>),
    Throw(VmSignal),
}

pub type Continuation =
    Box<dyn FnOnce(&mut RequestIsolate, &mut CallContext, CallResult) -> ResultValue + Send>;

pub struct CallbackRequest {
    pub callable: PhpValue,
    pub args: Vec<PhpValue>,
    pub named: IndexMap<String, PhpValue>,
    pub paths: Vec<ArgumentPath>,
    pub resume: Continuation,
}

pub(crate) struct NativeFrame {
    pub depth: usize,
    pub resume: usize,
    pub dst: usize,
    pub ctx: CallContext,
    pub request: Box<CallbackRequest>,
}

impl CallContext {
    pub fn invoke(
        &mut self,
        callable: PhpValue,
        args: Vec<PhpValue>,
        resume: impl FnOnce(&mut RequestIsolate, &mut Self, CallResult) -> ResultValue + Send + 'static,
    ) -> ResultValue {
        self.pending = Some(Box::new(CallbackRequest {
            callable,
            args,
            named: IndexMap::new(),
            paths: vec![],
            resume: Box::new(resume),
        }));
        Ok(PhpValue::Null)
    }

    pub(crate) fn outcome(&mut self, result: ResultValue) -> NativeOutcome {
        match result {
            Err(error) => NativeOutcome::Throw(error),
            Ok(value) => match self.pending.take() {
                Some(request) => NativeOutcome::InvokePhp(request),
                None => NativeOutcome::Return(value),
            },
        }
    }
}

impl RequestIsolate {
    // Embedders can also call native functions outside a register window.
    pub(crate) fn drive_native(
        &mut self,
        ctx: &mut CallContext,
        mut result: ResultValue,
    ) -> ResultValue {
        loop {
            match ctx.outcome(result) {
                NativeOutcome::Return(value) => return Ok(value),
                NativeOutcome::Throw(signal) => return Err(signal),
                NativeOutcome::InvokePhp(request) => {
                    self.check_native_budget()?;
                    let request = *request;
                    let answer = self.with_argument_paths(request.paths, |iso| {
                        iso.call_value(&request.callable, request.args, request.named)
                    });
                    result = (request.resume)(self, ctx, answer);
                }
            }
        }
    }
}
