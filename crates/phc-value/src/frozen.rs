//! Request-independent values. Conversion uses postorder traversal so neither
//! freezing nor materializing consumes stack proportional to PHP nesting depth.
use super::{ArrayKey, PhpArray, PhpString, PhpValue};
use std::{collections::HashMap, sync::Arc};
use thiserror::Error;

pub type FrozenString = PhpString;

#[derive(Clone, Debug)]
pub enum FrozenValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(FrozenString),
    Array(Arc<FrozenArray>),
}

#[derive(Debug)]
pub struct FrozenArray {
    entries: Vec<(ArrayKey, FrozenValue)>,
    next_int_key: i64,
    cursor: usize,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FreezeError {
    #[error("Cannot freeze request-local {0}")]
    RequestLocal(&'static str),
    #[error("Cannot freeze an array containing references")]
    Reference,
}

const _: () = {
    const fn check<T: Send + Sync + 'static>() {}
    check::<FrozenValue>();
};

impl Drop for FrozenArray {
    fn drop(&mut self) {
        fn drain(array: &mut FrozenArray, pending: &mut Vec<FrozenArray>) {
            for (_, value) in array.entries.drain(..) {
                if let FrozenValue::Array(child) = value
                    && let Ok(inner) = Arc::try_unwrap(child)
                {
                    pending.push(inner);
                }
            }
        }
        let mut pending = Vec::new();
        drain(self, &mut pending);
        while let Some(mut child) = pending.pop() {
            drain(&mut child, &mut pending);
        }
    }
}

impl TryFrom<&PhpValue> for FrozenValue {
    type Error = FreezeError;
    fn try_from(value: &PhpValue) -> Result<Self, Self::Error> {
        let mut arrays = HashMap::new();
        let mut pending = vec![(value, false)];
        while let Some((v, visited)) = pending.pop() {
            let PhpValue::Array(a) = v else { continue };
            if a.reference_slots().next().is_some() {
                return Err(FreezeError::Reference);
            }
            if arrays.contains_key(&Arc::as_ptr(a)) {
                continue;
            }
            if !visited {
                pending.push((v, true));
                pending.extend(
                    a.values()
                        .filter(|v| matches!(v, PhpValue::Array(_)))
                        .map(|v| (v, false)),
                );
                continue;
            }
            let entries = a
                .iter()
                .map(|(k, v)| Ok((k, Self::freeze_one(v, &arrays)?)))
                .collect::<Result<_, FreezeError>>()?;
            arrays.insert(
                Arc::as_ptr(a),
                Arc::new(FrozenArray {
                    entries,
                    next_int_key: a.next_int_key,
                    cursor: a.cursor(),
                }),
            );
        }
        Self::freeze_one(value, &arrays)
    }
}

impl FrozenValue {
    fn freeze_one(
        v: &PhpValue,
        arrays: &HashMap<*const PhpArray, Arc<FrozenArray>>,
    ) -> Result<Self, FreezeError> {
        Ok(match v {
            PhpValue::Null => Self::Null,
            PhpValue::Bool(b) => Self::Bool(*b),
            PhpValue::Int(i) => Self::Int(*i),
            PhpValue::Float(f) => Self::Float(*f),
            PhpValue::String(s) => Self::String(s.clone()),
            PhpValue::Array(a) => Self::Array(arrays[&Arc::as_ptr(a)].clone()),
            PhpValue::Object(_) | PhpValue::Closure(_) | PhpValue::Resource(_) => {
                return Err(FreezeError::RequestLocal(v.type_name()));
            }
        })
    }
    fn materialize(&self, arrays: &HashMap<*const FrozenArray, Arc<PhpArray>>) -> PhpValue {
        match self {
            Self::Null => PhpValue::Null,
            Self::Bool(b) => PhpValue::Bool(*b),
            Self::Int(i) => PhpValue::Int(*i),
            Self::Float(f) => PhpValue::Float(*f),
            Self::String(s) => PhpValue::String(s.clone()),
            Self::Array(a) => PhpValue::Array(arrays[&Arc::as_ptr(a)].clone()),
        }
    }
    pub fn to_php_value(&self) -> PhpValue {
        let mut arrays = HashMap::new();
        let Self::Array(root) = self else {
            return self.materialize(&arrays);
        };
        let mut pending = vec![(root, false)];
        while let Some((a, visited)) = pending.pop() {
            if arrays.contains_key(&Arc::as_ptr(a)) {
                continue;
            }
            if !visited {
                pending.push((a, true));
                for (_, v) in &a.entries {
                    if let Self::Array(child) = v {
                        pending.push((child, false));
                    }
                }
                continue;
            }
            let mut array = PhpArray::with_capacity(a.entries.len());
            for (k, v) in &a.entries {
                array.insert(k.clone(), v.materialize(&arrays));
            }
            array.next_int_key = a.next_int_key;
            array.set_cursor(a.cursor);
            arrays.insert(Arc::as_ptr(a), Arc::new(array));
        }
        self.materialize(&arrays)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClosureId, ObjectId, RefId, ResourceId};

    #[test]
    fn rejects_request_handles_and_nested_references() {
        for v in [
            PhpValue::Object(ObjectId::default()),
            PhpValue::Closure(ClosureId::default()),
            PhpValue::Resource(ResourceId::default()),
        ] {
            assert!(matches!(
                FrozenValue::try_from(&v),
                Err(FreezeError::RequestLocal(_))
            ));
        }
        let mut a = PhpArray::from_vec(vec![PhpValue::Null]);
        a.bind_reference(0.into(), RefId::default());
        let v = PhpValue::from_array(PhpArray::from_vec(vec![PhpValue::from_array(a)]));
        assert_eq!(
            FrozenValue::try_from(&v).unwrap_err(),
            FreezeError::Reference
        );
    }

    #[test]
    fn preserves_keys_cursor_append_position_and_cow() {
        let mut a = PhpArray::from_vec(vec![PhpValue::Null, PhpValue::Int(42)]);
        a.remove(&1.into());
        a.insert("x", PhpValue::from_string([255; 32]));
        a.end_cursor();
        let frozen = FrozenValue::try_from(&PhpValue::from_array(a)).unwrap();
        let mut first = frozen.to_php_value();
        let a = first.as_array_mut().unwrap();
        assert_eq!(a.cursor_entry().unwrap().0, ArrayKey::from("x"));
        a.push(PhpValue::Bool(true));
        assert_eq!(a.get_int(2), Some(&PhpValue::Bool(true)));
        let PhpValue::Array(second) = frozen.to_php_value() else {
            panic!()
        };
        assert_eq!(second.len(), 2);
        assert_eq!(second.get_str("x"), Some(&PhpValue::from_string([255; 32])));
    }

    #[test]
    fn deep_packed_and_mixed_values_on_four_mib_stack() {
        std::thread::Builder::new()
            .stack_size(4 * 1024 * 1024)
            .spawn(|| {
                for mixed in [false, true] {
                    let mut v = PhpValue::Null;
                    for _ in 0..15_000 {
                        let mut a = PhpArray::new();
                        if mixed {
                            a.insert("child", v);
                        } else {
                            a.push(v);
                        }
                        assert_eq!(a.is_packed(), !mixed);
                        v = PhpValue::from_array(a);
                    }
                    let frozen = FrozenValue::try_from(&v).unwrap();
                    drop(v);
                    drop(frozen.to_php_value());
                    drop(frozen);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
