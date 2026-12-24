//! Static eligibility and guards for a straight-line register method.
//! The verified instruction stream supplies all operands. Defer the field
//! write until return, so an unsuccessful guard has no visible effect.
use crate::bytecode::{Op, VerifiedChunk};
use crate::registry::ClassDef;
use crate::specialization::integer_binary;
use crate::symbols::PropertySlot;
use phc_syntax::{MethodDecl, Visibility};
use phc_value::PhpValue;

const CAPACITY: usize = 16;

#[derive(Debug)]
pub(crate) struct IntegerLeaf {
    pub key: String,
    arity: usize,
}

impl IntegerLeaf {
    pub fn lower(class: &ClassDef, method: &MethodDecl, verified: &VerifiedChunk) -> Option<Self> {
        if method.is_static
            || method.visibility != Visibility::Public
            || method.returns_reference
            || method.return_type.as_deref() != Some("int")
            || verified.frame_slots > CAPACITY
            || !verified.handlers.is_empty()
            || method.params.iter().any(|p| {
                p.by_ref
                    || p.variadic
                    || p.type_hint.as_deref() != Some("int")
                    || p.promoted_visibility.is_some()
            })
        {
            return None;
        }
        let chunk = verified.chunk();
        let mut receiver = [false; CAPACITY];
        let mut field = None;
        for ins in &verified.instructions {
            let (a, b, dst) = (ins.a as usize, ins.b as usize, ins.dst as usize);
            match ins.op {
                Op::LoadLocal(i) if chunk.local_names.get(i as usize)? == "this" => {
                    receiver[dst] = true;
                    continue;
                }
                Op::LoadLocal(i) if i < chunk.param_count => {}
                Op::PushInt(_) => {}
                Op::GetProperty(index) | Op::SetProperty(index) => {
                    if !receiver[a] || (matches!(ins.op, Op::SetProperty(_)) && receiver[b]) {
                        return None;
                    }
                    let PhpValue::String(name) = chunk.constants.get(index as usize)? else {
                        return None;
                    };
                    if field.replace(name).is_some_and(|other| other != name) {
                        return None;
                    }
                }
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                    if !receiver[a] && !receiver[b] => {}
                Op::Pop => continue,
                Op::Return if !receiver[a] => {
                    let prop = class.properties.get(field?.as_str()?)?;
                    if prop.is_static
                        || prop.is_readonly
                        || prop.type_hint.as_deref() != Some("int")
                    {
                        return None;
                    }
                    let key = if prop.visibility == Visibility::Private {
                        format!("\0{}\0{}", class.name, prop.name)
                    } else {
                        prop.name.clone()
                    };
                    return Some(Self {
                        key,
                        arity: method.params.len(),
                    });
                }
                _ => return None,
            }
            receiver[dst] = false;
        }
        None
    }

    pub fn execute(
        &self,
        code: &VerifiedChunk,
        object: &mut crate::arena::PhpObject,
        slot: PropertySlot,
        args: &[PhpValue],
    ) -> Option<i64> {
        if args.len() != self.arity {
            return None;
        }
        let mut regs = [0i64; CAPACITY];
        for (i, arg) in args.iter().enumerate() {
            let PhpValue::Int(n) = arg else { return None };
            regs[i] = *n;
        }
        let target = object.declared_int_mut(slot)?;
        let mut field = *target;
        for ins in &code.instructions {
            let (a, b, dst) = (ins.a as usize, ins.b as usize, ins.dst as usize);
            regs[dst] = match ins.op {
                Op::LoadLocal(i) => regs[i as usize],
                Op::PushInt(n) => n,
                Op::GetProperty(_) => field,
                Op::SetProperty(_) => {
                    field = regs[b];
                    field
                }
                Op::Pop => continue,
                Op::Return => {
                    *target = field;
                    return Some(regs[a]);
                }
                op => integer_binary(op, regs[a], regs[b])?,
            };
        }
        None
    }
}
