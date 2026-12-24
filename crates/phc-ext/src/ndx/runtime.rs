use super::{BrokerClient, Call, Failure, NdxPolicy};
use crate::{NativeResult, arr_val, bytes_val, str_val};
use base64::{Engine, engine::general_purpose::STANDARD};
use phc_value::{ArrayKey, PhpArray, PhpValue};
use phc_vm::{CallContext, RequestIsolate, VmError};
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::sync::Notify;

pub struct NdxRequestContext {
    pub policy: Arc<NdxPolicy>,
    pub client: Arc<BrokerClient>,
    pub server_deadline: Instant,
    pub cancel: Arc<Notify>,
}
#[derive(Default)]
struct NdxRequestUsage {
    calls: usize,
    bytes: usize,
}

fn arguments(ctx: &CallContext, policy: &NdxPolicy, write: bool) -> Result<Call, Failure> {
    let deny = Failure::new("policy");
    let params_index = if write { 3 } else { 1 };
    if ctx.len() > params_index + 1
        || ctx.named_args.keys().any(|k| match k.as_str() {
            "operation" => ctx.arg(0).is_some(),
            "operationId" if write => ctx.arg(1).is_some(),
            "jsonBody" if write => ctx.arg(2).is_some(),
            "params" => ctx.arg(params_index).is_some(),
            _ => true,
        })
    {
        return Err(deny);
    }
    let Some(PhpValue::String(operation)) = ctx.arg_named(0, "operation") else {
        return Err(deny);
    };
    let Some(operation) = operation.as_str() else {
        return Err(deny);
    };
    let entries;
    let mut params = HashMap::new();
    if let Some(value) = ctx.arg_named(params_index, "params") {
        let PhpValue::Array(array) = value else {
            return Err(deny);
        };
        if array.len() > 8 {
            return Err(deny);
        }
        entries = array.iter().collect::<Vec<_>>();
        for (k, v) in &entries {
            let (ArrayKey::Str(k), PhpValue::String(v)) = (k, v) else {
                return Err(deny);
            };
            if k.len() > 32 || v.len() > 255 {
                return Err(deny);
            }
            let (Some(k), Some(v)) = (k.as_str(), v.as_str()) else {
                return Err(deny);
            };
            params.insert(k, v);
        }
    }
    let mut call = policy.render(operation, &params)?;
    if write != (call.consequence == 2) {
        return Err(deny);
    }
    if write {
        let (Some(PhpValue::String(id)), Some(PhpValue::String(body)), Some(limit)) = (
            ctx.arg_named(1, "operationId"),
            ctx.arg_named(2, "jsonBody"),
            policy.request_limit(operation),
        ) else {
            return Err(deny);
        };
        if !(1..=128).contains(&id.len())
            || !id
                .as_bytes()
                .iter()
                .copied()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            || body.len() > 4 * limit
        {
            return Err(deny);
        }
        // Validate the original
        // bytes, then transmit them verbatim (including JSON whitespace).
        let bytes = body.as_bytes();
        if bytes.len() > limit
            || std::str::from_utf8(bytes).is_err()
            || serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_err()
        {
            return Err(deny);
        }
        call.operation_id = Some(id.to_string());
        call.content_type = Some("application/json".into());
        call.body = Some(STANDARD.encode(bytes));
    }
    Ok(call)
}

pub(super) fn call(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    execute(iso, ctx, false)
}

pub(super) fn invoke(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    execute(iso, ctx, true)
}

fn execute(iso: &mut RequestIsolate, ctx: &CallContext, write: bool) -> NativeResult {
    let started = Instant::now();
    let Some(host) = iso.service::<NdxRequestContext>() else {
        return Err(Failure::new("policy").throw(iso));
    };
    let policy = &host.policy;
    let operation = match ctx.arg_named(0, "operation") {
        Some(PhpValue::String(name)) => name
            .as_str()
            .filter(|n| policy.configured(n))
            .unwrap_or("_unknown"),
        _ => "_unknown",
    };
    let record = |error: Option<&Failure>| {
        policy
            .metrics()
            .observe(operation, write, started.elapsed(), error)
    };
    let reject = |error: Failure| {
        record(Some(&error));
        error
    };
    let call = arguments(ctx, policy, write).map_err(|e| reject(e).throw(iso))?;
    let usage = iso.ext_state.get_mut::<NdxRequestUsage>();
    if usage.calls >= policy.max_calls() {
        return Err(reject(Failure::new("policy")).throw(iso));
    }
    usage.calls += 1;
    let deadline = host
        .server_deadline
        .min(iso.limits.deadline.unwrap_or(host.server_deadline))
        .min(Instant::now() + policy.timeout());
    // Budget for HTTP framing, JSON/header storage, base64, decoded bytes
    // and PHP's binary string representation, before opening the socket.
    const FIXED: usize = 768 * 1024;
    const FACTOR: usize = 12;
    let fixed = FIXED + call.body.as_ref().map_or(0, |b| b.len() * 4);
    iso.reserve_native(fixed)?;
    let max = policy
        .max_bytes()
        .min(iso.remaining_memory().saturating_sub(fixed) / FACTOR);
    iso.reserve_native(fixed + max * FACTOR)?;
    let mut stages = [None; 4];
    let result = host
        .client
        .call_timed(&call, max, deadline, &host.cancel, &mut stages);
    policy.metrics().observe_stages(stages);
    record(result.as_ref().err());
    iso.check_native_budget()?;
    if Instant::now() >= host.server_deadline {
        return Err(VmError::ExecutionLimitExceeded {
            line: iso.current_line,
        }
        .into());
    }
    let reply = match result {
        Err(e) if e.category == "response_limit" && max < policy.max_bytes() => {
            return Err(VmError::MemoryLimitExceeded {
                line: iso.current_line,
            }
            .into());
        }
        Err(e) => return Err(e.throw(iso)),
        Ok(r) => r,
    };
    iso.ext_state.get_mut::<NdxRequestUsage>().bytes += reply.body.len();
    let mut headers = PhpArray::new();
    for (k, v) in reply.headers {
        headers.insert(k, str_val(v));
    }
    let mut result = PhpArray::new();
    result.insert("status", PhpValue::Int(reply.status.into()));
    result.insert("headers", arr_val(headers));
    result.insert("body", bytes_val(&reply.body));
    iso.check_native_budget()?;
    Ok(arr_val(result))
}
