//! Specialization of verified straight-line methods over integer arguments and
//! one declared field. No callbacks, branches, allocation or externally visible
//! writes until Return. A guard miss can safely restart at ordinary dispatch.
use crate::bytecode::{Op, VerifiedChunk};
use crate::registry::ClassDef;
use phc_syntax::{MethodDecl, Visibility};
use phc_value::PhpValue;

#[derive(Debug)]
pub(crate) struct IntegerLeaf {
    key: String,
    code: Vec<Instruction>,
    arity: usize,
}

#[derive(Debug)]
enum Instruction {
    Arg(usize),
    Literal(i64),
    Read,
    Write,
    Binary(Op),
}

const CAPACITY: usize = 16;

impl IntegerLeaf {
    pub fn lower(class: &ClassDef, method: &MethodDecl, verified: &VerifiedChunk) -> Option<Self> {
        if method.is_static
            || method.visibility != Visibility::Public
            || method.return_type.as_deref() != Some("int")
            || method
                .params
                .iter()
                .any(|p| p.type_hint.as_deref() != Some("int") || p.promoted_visibility.is_some())
        {
            return None;
        }
        let chunk = verified.chunk();
        let mut code = Vec::new();
        let mut field = None;
        // true denotes the receiver, false denotes an integer. Receiver loads
        // disappear from the specialized instruction stream.
        let mut types = Vec::new();
        let mut ops = chunk.code.iter().copied();
        while let Some(op) = ops.next() {
            let ins = match op {
                Op::LoadLocal(i) if chunk.local_names.get(i as usize)? == "this" => {
                    types.push(true);
                    continue;
                }
                Op::LoadLocal(i) if i < chunk.param_count => Instruction::Arg(i as usize),
                Op::PushInt(v) => Instruction::Literal(v),
                Op::GetProperty(idx) | Op::SetProperty(idx) => {
                    let PhpValue::String(name) = chunk.constants.get(idx as usize)? else {
                        return None;
                    };
                    if field.replace(name).is_some_and(|other| other != name) {
                        return None;
                    }
                    if matches!(op, Op::SetProperty(_)) {
                        if types.pop()? || !types.pop()? {
                            return None;
                        }
                        if ops.next() != Some(Op::Pop) {
                            return None;
                        }
                        code.push(Instruction::Write);
                        continue;
                    } else {
                        if !types.pop()? {
                            return None;
                        }
                        Instruction::Read
                    }
                }
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr => {
                    if types.pop()? || types.pop()? {
                        return None;
                    }
                    Instruction::Binary(op)
                }
                Op::Return if types == [false] => {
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
                        code,
                        arity: method.params.len(),
                    });
                }
                _ => return None,
            };
            types.push(false);
            if types.len() > CAPACITY {
                return None;
            }
            code.push(ins);
        }
        None
    }

    pub fn execute(&self, object: &mut crate::arena::PhpObject, args: &[PhpValue]) -> Option<i64> {
        if args.len() != self.arity
            || !args.iter().all(|v| matches!(v, PhpValue::Int(_)))
            || !object.unset_properties.is_empty()
        {
            return None;
        }
        let PhpValue::Int(slot) = object.properties.get_mut(&self.key)? else {
            return None;
        };
        let mut field = *slot;
        let mut stack = [0i64; CAPACITY];
        let mut depth = 0usize;
        for ins in &self.code {
            let value = match *ins {
                Instruction::Literal(v) => v,
                Instruction::Arg(index) => {
                    let PhpValue::Int(n) = args[index] else {
                        return None;
                    };
                    n
                }
                Instruction::Read => field,
                Instruction::Write => {
                    depth -= 1;
                    field = stack[depth];
                    continue;
                }
                Instruction::Binary(op) => {
                    depth -= 2;
                    let (a, b) = (stack[depth], stack[depth + 1]);
                    match op {
                        Op::Add => a.checked_add(b)?,
                        Op::Sub => a.checked_sub(b)?,
                        Op::Mul => a.checked_mul(b)?,
                        Op::BitAnd => a & b,
                        Op::BitOr => a | b,
                        Op::BitXor => a ^ b,
                        Op::Shl => a.checked_shl(u32::try_from(b).ok()?)?,
                        Op::Shr => a.checked_shr(u32::try_from(b).ok()?)?,
                        _ => return None,
                    }
                }
            };
            stack[depth] = value;
            depth += 1;
        }
        *slot = field;
        Some(stack[0])
    }
}

// A cache entry lives for one invocation of a chunk. The instruction fixes
// the method name and the generational arena key fixes the receiver class.
#[derive(Default)]
pub(crate) struct LeafCache(Option<(usize, phc_value::ObjectId, std::sync::Arc<IntegerLeaf>)>);

impl LeafCache {
    pub fn call(
        &mut self,
        iso: &mut crate::eval::RequestIsolate,
        pc: usize,
        id: phc_value::ObjectId,
        name: &str,
        args: &[PhpValue],
    ) -> Option<i64> {
        if !iso.property_refs.is_empty()
            || iso.frames.len() >= iso.limits.max_call_depth
            || iso.limits.stack_exhausted()
        {
            return None;
        }
        let obj = iso.arena.get_mut(id)?;
        if !matches!(&self.0,Some((site,receiver,_)) if *site==pc && *receiver==id) {
            let class = iso.classes.get(&obj.class_name.to_ascii_lowercase())?;
            let method = class.methods.get(&name.to_ascii_lowercase())?;
            if class.name != obj.class_name
                || class.is_trait
                || !class.traits.is_empty()
                || method.owner != class.name
            {
                return None;
            }
            self.0 = Some((pc, id, method.integer_leaf.clone()?));
        }
        self.0.as_ref()?.2.execute(obj, args)
    }
}
