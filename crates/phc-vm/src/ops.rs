#![forbid(unsafe_code)]

use crate::eval::{RequestIsolate, VmSignal};
use phc_syntax::BinaryOp;
use phc_value::{PhpArray, PhpValue};
use std::cmp::Ordering;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn to_value(self) -> PhpValue {
        match self {
            Num::Int(i) => PhpValue::Int(i),
            Num::Float(f) => PhpValue::Float(f),
        }
    }

    pub fn compare(self, other: Self) -> Ordering {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a.cmp(&b),
            (a, b) => a
                .as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(Ordering::Equal),
        }
    }

    pub fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

/// Parses a PHP numeric string. Returns (number, is_fully_numeric).
pub fn parse_numeric_prefix(s: &str) -> Option<(Num, bool)> {
    let trimmed = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let digits_start = end;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let mut is_float = false;
    let int_digits = end - digits_start;
    if end < bytes.len() && bytes[end] == b'.' {
        let mut frac_end = end + 1;
        while frac_end < bytes.len() && bytes[frac_end].is_ascii_digit() {
            frac_end += 1;
        }
        if frac_end > end + 1 || int_digits > 0 {
            is_float = true;
            end = frac_end;
        }
    }
    if int_digits == 0 && !is_float {
        return None;
    }
    if end < bytes.len() && (bytes[end] == b'e' || bytes[end] == b'E') {
        let mut exp_end = end + 1;
        if exp_end < bytes.len() && (bytes[exp_end] == b'+' || bytes[exp_end] == b'-') {
            exp_end += 1;
        }
        let exp_digits_start = exp_end;
        while exp_end < bytes.len() && bytes[exp_end].is_ascii_digit() {
            exp_end += 1;
        }
        if exp_end > exp_digits_start {
            is_float = true;
            end = exp_end;
        }
    }
    let numeric_part = &trimmed[..end];
    let rest = trimmed[end..].trim_end_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let fully = rest.is_empty();
    let num = if is_float {
        Num::Float(numeric_part.parse::<f64>().ok()?)
    } else {
        match numeric_part.parse::<i64>() {
            Ok(i) => Num::Int(i),
            Err(_) => Num::Float(numeric_part.parse::<f64>().ok()?),
        }
    };
    Some((num, fully))
}

pub fn is_numeric_str(s: &str) -> bool {
    matches!(parse_numeric_prefix(s), Some((_, true)))
}

fn op_symbol(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
        BinaryOp::Pow => "**",
        BinaryOp::BitwiseAnd => "&",
        BinaryOp::BitwiseOr => "|",
        BinaryOp::BitwiseXor => "^",
        BinaryOp::ShiftLeft => "<<",
        BinaryOp::ShiftRight => ">>",
        _ => "?",
    }
}

fn operand_type_name(iso: &RequestIsolate, v: &PhpValue) -> String {
    match v {
        PhpValue::Object(id) => iso
            .arena
            .get(*id)
            .map(|o| o.class_name.clone())
            .unwrap_or_else(|| "object".into()),
        PhpValue::Closure(_) => "Closure".into(),
        other => other.type_name().into(),
    }
}

impl RequestIsolate {
    /// Compute the new value before the caller commits the mutation. A user error
    /// handler can throw, in which case the operand must remain untouched.
    pub(crate) fn increment_value(
        &mut self,
        v: &PhpValue,
        inc: bool,
    ) -> Result<PhpValue, VmSignal> {
        let delta = if inc { 1 } else { -1 };
        Ok(match v {
            PhpValue::Int(i) => i
                .checked_add(delta)
                .map(PhpValue::Int)
                .unwrap_or_else(|| PhpValue::Float(*i as f64 + delta as f64)),
            PhpValue::Float(f) => PhpValue::Float(*f + delta as f64),
            PhpValue::Null if inc => PhpValue::Int(1),
            PhpValue::Null | PhpValue::Bool(_) => {
                let msg = match (v, inc) {
                    (PhpValue::Null, _) => {
                        "Decrement on type null has no effect, this will change in the next major version of PHP"
                    }
                    (_, true) => {
                        "Increment on type bool has no effect, this will change in the next major version of PHP"
                    }
                    (_, false) => {
                        "Decrement on type bool has no effect, this will change in the next major version of PHP"
                    }
                };
                self.warn(msg)?;
                v.clone()
            }
            PhpValue::String(s) => match parse_numeric_prefix(&s.to_utf8_lossy()) {
                Some((n, true)) => self.increment_value(&n.to_value(), inc)?,
                _ if inc => {
                    if s.is_empty() || !s.as_bytes().iter().all(|b| b.is_ascii_alphanumeric()) {
                        self.deprecated("Increment on non-alphanumeric string is deprecated")?;
                    }
                    PhpValue::from_string(if s.is_empty() {
                        "1".into()
                    } else {
                        crate::expr::perl_increment(&s.to_utf8_lossy())
                    })
                }
                _ if s.is_empty() => {
                    self.deprecated("Decrement on empty string is deprecated as non-numeric")?;
                    PhpValue::Int(-1)
                }
                _ => {
                    self.deprecated(
                        "Decrement on non-numeric string has no effect and is deprecated",
                    )?;
                    v.clone()
                }
            },
            _ => {
                let verb = if inc { "increment" } else { "decrement" };
                let kind = operand_type_name(self, v);
                return Err(self.throw_error("TypeError", &format!("Cannot {verb} {kind}")));
            }
        })
    }

    pub fn to_number(
        &mut self,
        v: &PhpValue,
        op: BinaryOp,
        other: &PhpValue,
    ) -> Result<Num, VmSignal> {
        match v {
            PhpValue::Null => Ok(Num::Int(0)),
            PhpValue::Bool(b) => Ok(Num::Int(i64::from(*b))),
            PhpValue::Int(i) => Ok(Num::Int(*i)),
            PhpValue::Float(f) => Ok(Num::Float(*f)),
            PhpValue::String(s) => match parse_numeric_prefix(&s.to_utf8_lossy()) {
                Some((n, true)) => Ok(n),
                Some((n, false)) => {
                    self.warn("A non-numeric value encountered")?;
                    Ok(n)
                }
                None => Err(self.throw_error(
                    "TypeError",
                    &format!(
                        "Unsupported operand types: string {} {}",
                        op_symbol(op),
                        operand_type_name(self, other)
                    ),
                )),
            },
            _ => {
                let msg = format!(
                    "Unsupported operand types: {} {} {}",
                    operand_type_name(self, v),
                    op_symbol(op),
                    operand_type_name(self, other)
                );
                Err(self.throw_error("TypeError", &msg))
            }
        }
    }

    pub fn arith(
        &mut self,
        op: BinaryOp,
        a: &PhpValue,
        b: &PhpValue,
    ) -> Result<PhpValue, VmSignal> {
        if op == BinaryOp::Add
            && let (PhpValue::Array(x), PhpValue::Array(y)) = (a, b)
        {
            let mut out: PhpArray = (**x).clone();
            for (k, v) in y.iter() {
                if !out.contains_key(&k) {
                    out.insert(k, v.clone());
                }
            }
            return Ok(PhpValue::Array(Arc::new(out)));
        }
        let x = self.to_number(a, op, b)?;
        let y = self.to_number(b, op, a)?;
        let result = match op {
            BinaryOp::Add => match (x, y) {
                (Num::Int(i), Num::Int(j)) => i
                    .checked_add(j)
                    .map(Num::Int)
                    .unwrap_or(Num::Float(i as f64 + j as f64)),
                _ => Num::Float(x.as_f64() + y.as_f64()),
            },
            BinaryOp::Sub => match (x, y) {
                (Num::Int(i), Num::Int(j)) => i
                    .checked_sub(j)
                    .map(Num::Int)
                    .unwrap_or(Num::Float(i as f64 - j as f64)),
                _ => Num::Float(x.as_f64() - y.as_f64()),
            },
            BinaryOp::Mul => match (x, y) {
                (Num::Int(i), Num::Int(j)) => i
                    .checked_mul(j)
                    .map(Num::Int)
                    .unwrap_or(Num::Float(i as f64 * j as f64)),
                _ => Num::Float(x.as_f64() * y.as_f64()),
            },
            BinaryOp::Div => {
                if y.as_f64() == 0.0 {
                    return Err(self.throw_error("DivisionByZeroError", "Division by zero"));
                }
                match (x, y) {
                    (Num::Int(i), Num::Int(j)) if i.checked_rem(j) == Some(0) => i
                        .checked_div(j)
                        .map(Num::Int)
                        .unwrap_or(Num::Float(i as f64 / j as f64)),
                    _ => Num::Float(x.as_f64() / y.as_f64()),
                }
            }
            BinaryOp::Mod => {
                let i = num_to_int(x);
                let j = num_to_int(y);
                if j == 0 {
                    return Err(self.throw_error("DivisionByZeroError", "Modulo by zero"));
                }
                Num::Int(i.checked_rem(j).unwrap_or(0))
            }
            BinaryOp::Pow => match (x, y) {
                (Num::Int(i), Num::Int(j)) if j >= 0 => {
                    match u32::try_from(j).ok().and_then(|e| i.checked_pow(e)) {
                        Some(r) => Num::Int(r),
                        None => Num::Float((i as f64).powf(j as f64)),
                    }
                }
                _ => Num::Float(x.as_f64().powf(y.as_f64())),
            },
            BinaryOp::BitwiseAnd => Num::Int(num_to_int(x) & num_to_int(y)),
            BinaryOp::BitwiseOr => Num::Int(num_to_int(x) | num_to_int(y)),
            BinaryOp::BitwiseXor => Num::Int(num_to_int(x) ^ num_to_int(y)),
            BinaryOp::ShiftLeft => {
                let s = num_to_int(y);
                if s < 0 {
                    return Err(self.throw_error("ArithmeticError", "Bit shift by negative number"));
                }
                Num::Int(if s >= 64 { 0 } else { num_to_int(x) << s })
            }
            BinaryOp::ShiftRight => {
                let s = num_to_int(y);
                if s < 0 {
                    return Err(self.throw_error("ArithmeticError", "Bit shift by negative number"));
                }
                let v = num_to_int(x);
                Num::Int(if s >= 64 {
                    if v < 0 { -1 } else { 0 }
                } else {
                    v >> s
                })
            }
            _ => return Err(self.fatal("unsupported arithmetic operator")),
        };
        Ok(result.to_value())
    }

    /// PHP `==`, including object property comparison.
    pub fn loose_equals(&self, a: &PhpValue, b: &PhpValue) -> bool {
        // Self-referencing object graphs would otherwise recurse without bound.
        if matches!(a, PhpValue::Object(_) | PhpValue::Array(_)) && self.limits.stack_exhausted() {
            return false;
        }
        match (a, b) {
            (PhpValue::Object(x), PhpValue::Object(y)) => {
                if x == y {
                    return true;
                }
                if let (Some(p), Some(q)) = (self.instant_key(*x), self.instant_key(*y)) {
                    return p == q;
                }
                match (self.arena.get(*x), self.arena.get(*y)) {
                    (Some(ox), Some(oy)) => {
                        ox.class_name == oy.class_name
                            && ox.property_count() == oy.property_count()
                            && self.iter_properties(*x).all(|(k, v)| {
                                oy.has_property(k)
                                    && self.loose_equals(&v, &self.stored_property_value(*y, k))
                            })
                    }
                    _ => false,
                }
            }
            (PhpValue::Array(x), PhpValue::Array(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .all(|(k, v)| y.get(&k).is_some_and(|w| self.loose_equals(v, w)))
            }
            _ => a.loose_eq(b),
        }
    }

    pub fn compare_values(&self, a: &PhpValue, b: &PhpValue) -> Ordering {
        if matches!(a, PhpValue::Object(_) | PhpValue::Array(_)) && self.limits.stack_exhausted() {
            return Ordering::Equal;
        }
        match (a, b) {
            (PhpValue::String(x), PhpValue::String(y)) => {
                match (
                    x.as_str().and_then(parse_numeric_prefix),
                    y.as_str().and_then(parse_numeric_prefix),
                ) {
                    (Some((nx, true)), Some((ny, true))) => nx.compare(ny),
                    _ => x.as_bytes().cmp(y.as_bytes()),
                }
            }
            (PhpValue::String(s), PhpValue::Int(_) | PhpValue::Float(_)) => {
                match parse_numeric_prefix(&s.to_utf8_lossy()) {
                    Some((n, true)) => n.compare(match b {
                        PhpValue::Int(i) => Num::Int(*i),
                        _ => Num::Float(b.to_float()),
                    }),
                    _ => s.as_bytes().cmp(b.to_php_string().as_bytes()),
                }
            }
            (PhpValue::Int(_) | PhpValue::Float(_), PhpValue::String(s)) => {
                match parse_numeric_prefix(&s.to_utf8_lossy()) {
                    Some((n, true)) => (match a {
                        PhpValue::Int(i) => Num::Int(*i),
                        _ => Num::Float(a.to_float()),
                    })
                    .compare(n),
                    _ => a.to_php_string().as_bytes().cmp(s.as_bytes()),
                }
            }
            (PhpValue::Array(x), PhpValue::Array(y)) => {
                if x.len() != y.len() {
                    return x.len().cmp(&y.len());
                }
                for (k, v) in x.iter() {
                    match y.get(&k) {
                        Some(w) => {
                            let c = self.compare_values(v, w);
                            if c != Ordering::Equal {
                                return c;
                            }
                        }
                        None => return Ordering::Greater,
                    }
                }
                Ordering::Equal
            }
            (PhpValue::Object(x), PhpValue::Object(y)) => {
                if let (Some(p), Some(q)) = (self.instant_key(*x), self.instant_key(*y)) {
                    return p.cmp(&q);
                }
                match (self.arena.get(*x), self.arena.get(*y)) {
                    (Some(ox), Some(oy)) if x != y && ox.class_name == oy.class_name => {
                        for (k, v) in self.iter_properties(*x) {
                            match oy.slot(k) {
                                Some(_) => {
                                    let c =
                                        self.compare_values(&v, &self.stored_property_value(*y, k));
                                    if c != Ordering::Equal {
                                        return c;
                                    }
                                }
                                None => return Ordering::Greater,
                            }
                        }
                        Ordering::Equal
                    }
                    (Some(_), Some(_)) if x != y => Ordering::Greater,
                    _ => Ordering::Equal,
                }
            }
            _ => a.compare(b).unwrap_or(Ordering::Equal),
        }
    }

    /// `DateTimeInterface` objects (phc-ext stores the instant in `"\0ts"`/`"\0us"`) compare by
    /// instant regardless of class or time zone.
    fn instant_key(&self, id: phc_value::ObjectId) -> Option<(i64, i64)> {
        let o = self.arena.get(id)?;
        match (o.value("\0ts"), o.value("\0us")) {
            (Some(PhpValue::Int(ts)), Some(us)) => Some((*ts, us.to_int())),
            _ => None,
        }
    }
}

fn num_to_int(n: Num) -> i64 {
    match n {
        Num::Int(i) => i,
        Num::Float(f) => {
            if f.is_finite() {
                f as i64
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_handles_integer_overflow_and_zero() {
        let mut iso =
            RequestIsolate::new(Arc::new(crate::core_registry()), crate::ScriptCache::new());
        let min = PhpValue::Int(i64::MIN);
        assert_eq!(
            iso.arith(BinaryOp::Div, &min, &PhpValue::Int(-1)).unwrap(),
            PhpValue::Float(-(i64::MIN as f64))
        );
        assert!(iso.arith(BinaryOp::Div, &min, &PhpValue::Int(0)).is_err());
    }
    #[test]
    fn numeric_prefix_parsing() {
        assert_eq!(parse_numeric_prefix("42"), Some((Num::Int(42), true)));
        assert_eq!(parse_numeric_prefix(" 1.5 "), Some((Num::Float(1.5), true)));
        assert_eq!(parse_numeric_prefix("12abc"), Some((Num::Int(12), false)));
        assert_eq!(parse_numeric_prefix("abc"), None);
        assert_eq!(
            parse_numeric_prefix("1e3"),
            Some((Num::Float(1000.0), true))
        );
    }
}
