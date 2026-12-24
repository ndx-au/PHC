//! Math functions.

use crate::strings::round_half_away;
use crate::{NativeResult, arg_float, arg_int, arg_str, str_val, value_error};
use phc_syntax::BinaryOp;
use phc_value::PhpValue;
use phc_vm::{CallContext, ExtensionRegistry, RequestIsolate};
use rand::Rng;

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("abs", abs),
        ("ceil", ceil),
        ("floor", floor),
        ("round", round),
        ("sqrt", sqrt),
        ("pow", pow),
        ("intdiv", intdiv),
        ("fmod", fmod),
        ("fdiv", fdiv),
        ("exp", exp),
        ("log", log),
        ("log10", log10),
        ("log2", log2),
        ("sin", sin),
        ("cos", cos),
        ("tan", tan),
        ("atan", atan),
        ("atan2", atan2),
        ("pi", pi),
        ("is_nan", is_nan),
        ("is_finite", is_finite),
        ("is_infinite", is_infinite),
        ("rand", rand_fn),
        ("mt_rand", rand_fn),
        ("random_int", random_int),
        ("mt_srand", noop),
        ("srand", noop),
        ("mt_getrandmax", getrandmax),
        ("getrandmax", getrandmax),
        ("base_convert", base_convert),
        ("bindec", bindec),
        ("decbin", decbin),
        ("dechex", dechex),
        ("hexdec", hexdec),
        ("octdec", octdec),
        ("decoct", decoct),
        ("hypot", hypot),
        ("deg2rad", deg2rad),
        ("rad2deg", rad2deg),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
}

fn num(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    i: usize,
) -> Result<PhpValue, phc_vm::VmSignal> {
    let v = ctx.arg_or_null(i);
    Ok(match v {
        PhpValue::Int(_) | PhpValue::Float(_) => v,
        PhpValue::Null => PhpValue::Int(0),
        PhpValue::Bool(b) => PhpValue::Int(b as i64),
        PhpValue::String(ref s) => match phc_vm::ops::parse_numeric_prefix(&s.to_utf8_lossy()) {
            Some((n, true)) => n.to_value(),
            _ => {
                return Err(iso.throw_error(
                    "TypeError",
                    &format!(
                        "Argument #{} must be of type int|float, string given",
                        i + 1
                    ),
                ));
            }
        },
        _ => {
            let t = iso.value_type_for_error(&v);
            return Err(iso.throw_error(
                "TypeError",
                &format!("Argument #{} must be of type int|float, {t} given", i + 1),
            ));
        }
    })
}

fn abs(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(match num(iso, ctx, 0)? {
        PhpValue::Int(i) => i
            .checked_abs()
            .map(PhpValue::Int)
            .unwrap_or(PhpValue::Float((i as f64).abs())),
        v => PhpValue::Float(v.to_float().abs()),
    })
}

fn ceil(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(num(iso, ctx, 0)?.to_float().ceil()))
}

fn floor(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(num(iso, ctx, 0)?.to_float().floor()))
}

fn round(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let v = num(iso, ctx, 0)?;
    let p = arg_int(ctx, 1, 0);
    if let PhpValue::Int(i) = v
        && p >= 0
    {
        return Ok(PhpValue::Float(i as f64));
    }
    Ok(PhpValue::Float(round_half_away(
        v.to_float(),
        p.clamp(-308, 308) as i32,
    )))
}

fn sqrt(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(num(iso, ctx, 0)?.to_float().sqrt()))
}

fn pow(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = num(iso, ctx, 0)?;
    let b = num(iso, ctx, 1)?;
    iso.arith(BinaryOp::Pow, &a, &b)
}

fn intdiv(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let a = arg_int(ctx, 0, 0);
    let b = arg_int(ctx, 1, 0);
    if b == 0 {
        return Err(iso.throw_error("DivisionByZeroError", "Division by zero"));
    }
    match a.checked_div(b) {
        Some(v) => Ok(PhpValue::Int(v)),
        None => Err(iso.throw_error(
            "ArithmeticError",
            "Division of PHP_INT_MIN by -1 is not an integer",
        )),
    }
}

fn fmod(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(
        arg_float(ctx, 0, 0.0) % arg_float(ctx, 1, 0.0),
    ))
}

fn fdiv(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(
        arg_float(ctx, 0, 0.0) / arg_float(ctx, 1, 0.0),
    ))
}

macro_rules! unary_f {
    ($name:ident, $op:expr) => {
        fn $name(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
            let f: fn(f64) -> f64 = $op;
            Ok(PhpValue::Float(f(num(iso, ctx, 0)?.to_float())))
        }
    };
}

unary_f!(exp, f64::exp);
unary_f!(log10, f64::log10);
unary_f!(log2, f64::log2);
unary_f!(sin, f64::sin);
unary_f!(cos, f64::cos);
unary_f!(tan, f64::tan);
unary_f!(atan, f64::atan);
unary_f!(deg2rad, f64::to_radians);
unary_f!(rad2deg, f64::to_degrees);

fn log(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let x = num(iso, ctx, 0)?.to_float();
    Ok(PhpValue::Float(match ctx.arg(1) {
        Some(b) => x.ln() / b.to_float().ln(),
        None => x.ln(),
    }))
}

fn atan2(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(
        arg_float(ctx, 0, 0.0).atan2(arg_float(ctx, 1, 0.0)),
    ))
}

fn hypot(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(
        arg_float(ctx, 0, 0.0).hypot(arg_float(ctx, 1, 0.0)),
    ))
}

fn pi(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Float(std::f64::consts::PI))
}

fn is_nan(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(arg_float(ctx, 0, 0.0).is_nan()))
}

fn is_finite(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(arg_float(ctx, 0, 0.0).is_finite()))
}

fn is_infinite(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Bool(arg_float(ctx, 0, 0.0).is_infinite()))
}

fn rand_fn(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if ctx.len() < 2 {
        return Ok(PhpValue::Int(
            rand::thread_rng().gen_range(0..=i32::MAX as i64),
        ));
    }
    let (lo, hi) = (arg_int(ctx, 0, 0), arg_int(ctx, 1, 0));
    if hi < lo {
        return Err(value_error(
            iso,
            "mt_rand(): Argument #2 ($max) must be greater than or equal to argument #1 ($min)",
        ));
    }
    Ok(PhpValue::Int(rand::thread_rng().gen_range(lo..=hi)))
}

fn random_int(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    use rand::rngs::OsRng;
    let (lo, hi) = (arg_int(ctx, 0, 0), arg_int(ctx, 1, 0));
    if lo > hi {
        return Err(value_error(
            iso,
            "random_int(): Argument #1 ($min) must be less than or equal to argument #2 ($max)",
        ));
    }
    Ok(PhpValue::Int(OsRng.gen_range(lo..=hi)))
}

fn noop(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Null)
}

fn getrandmax(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(i32::MAX as i64))
}

fn parse_radix(s: &str, radix: u32) -> PhpValue {
    let digits: String = s.chars().filter(|c| c.is_digit(radix)).collect();
    match i64::from_str_radix(&digits, radix) {
        Ok(v) => PhpValue::Int(v),
        Err(_) => PhpValue::Float(digits.chars().fold(0f64, |acc, c| {
            acc * radix as f64 + c.to_digit(radix).unwrap_or(0) as f64
        })),
    }
}

fn base_convert(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let s = arg_str(iso, ctx, 0)?.to_ascii_lowercase();
    let from = arg_int(ctx, 1, 10).clamp(2, 36) as u32;
    let to = arg_int(ctx, 2, 10).clamp(2, 36) as u32;
    let v = parse_radix(&s, from).to_int() as u64;
    Ok(str_val(to_radix(v, to)))
}

fn to_radix(mut v: u64, radix: u32) -> String {
    if v == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while v > 0 {
        out.push(std::char::from_digit((v % radix as u64) as u32, radix).unwrap_or('0'));
        v /= radix as u64;
    }
    out.iter().rev().collect()
}

fn bindec(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(parse_radix(&arg_str(iso, ctx, 0)?, 2))
}

fn hexdec(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(parse_radix(&arg_str(iso, ctx, 0)?, 16))
}

fn octdec(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(parse_radix(&arg_str(iso, ctx, 0)?, 8))
}

fn decbin(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(to_radix(arg_int(ctx, 0, 0) as u64, 2)))
}

fn dechex(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(to_radix(arg_int(ctx, 0, 0) as u64, 16)))
}

fn decoct(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(to_radix(arg_int(ctx, 0, 0) as u64, 8)))
}
