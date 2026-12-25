//! Resolve evaluated register operands exactly once. Paths and reference
//! cells exist only in the isolate, never in the instruction stream.
use crate::{
    RequestIsolate,
    bytecode::{Access, Chunk, PathSpec, Root},
    eval::{LBase, LPath, VmSignal},
};
use phc_syntax::UnaryOp;
use phc_value::PhpValue;

impl RequestIsolate {
    fn register_path(
        &mut self,
        chunk: &Chunk,
        spec: PathSpec,
        inputs: &[PhpValue],
        action: Access,
    ) -> Result<Option<LPath>, VmSignal> {
        let base = match spec.root {
            Root::Local(i) => LBase::Var(chunk.local_names[usize::from(i)].clone()),
            Root::Dynamic => LBase::Var(self.to_str(&inputs[0])?),
            Root::Returned => LBase::Reference(
                self.returned_reference
                    .take()
                    .ok_or_else(|| self.throw_error("Error", "Call does not return a reference"))?,
            ),
            Root::Property => {
                let name = self.to_str(&inputs[1])?;
                if name.starts_with('\0') {
                    return Err(self
                        .throw_error("Error", "Cannot access property starting with a null byte"));
                }
                let PhpValue::Object(id) = inputs[0] else {
                    return Err(self.throw_error(
                        "Error",
                        &format!(
                            "Attempt to assign property \"{name}\" on {}",
                            inputs[0].type_name()
                        ),
                    ));
                };
                LBase::Prop(id, self.property_storage_key(id, &name))
            }
            Root::Static => {
                let class = inputs[0].to_php_string();
                let prop = inputs[1].to_php_string();
                let Some(owner) = self.find_static_owner(&class, &prop) else {
                    let name = self.class_display_name(&class);
                    return Err(self.throw_error(
                        "Error",
                        &format!("Access to undeclared static property {name}::${prop}"),
                    ));
                };
                LBase::StaticProp(owner, prop)
            }
        };
        let mut path = LPath { base, dims: vec![] };
        let keys = &inputs[spec.width() - usize::from(spec.dimensions)..spec.width()];
        let flags = spec
            .append_positions
            .and_then(|idx| match &chunk.constants[idx as usize] {
                PhpValue::String(flags) => Some(flags.as_bytes()),
                _ => None,
            })
            .unwrap_or_default();
        for (i, key) in keys.iter().enumerate() {
            if flags.get(i) == Some(&1) {
                path.dims.push(None);
                continue;
            }
            if let Some(PhpValue::Object(id)) = self.peek_path(&path) {
                let class = self.object_class_lower(id);
                if !self.instance_of(&class, "arrayaccess") {
                    return Err(self.throw_error("Error", "Cannot use object as array"));
                }
                if action == Access::Remove && i + 1 == keys.len() {
                    self.call_method(id, "offsetUnset", vec![key.clone()])?;
                    return Ok(None);
                }
                if action == Access::Write && i + 1 == keys.len() && !spec.append {
                    self.call_method(
                        id,
                        "offsetSet",
                        vec![key.clone(), inputs[spec.width()].clone()],
                    )?;
                    return Ok(None);
                }
                self.native_reference_requested = true;
                let result = self.call_method(id, "offsetGet", vec![key.clone()]);
                self.native_reference_requested = false;
                let value = result?;
                let reference = self
                    .returned_reference
                    .take()
                    .unwrap_or_else(|| self.refs.insert(value));
                path = LPath {
                    base: LBase::Reference(reference),
                    dims: vec![],
                };
            } else {
                let key = self.array_key(key)?;
                if matches!(&path.base,LBase::Var(n) if n=="GLOBALS") && path.dims.is_empty() {
                    path.base = LBase::Var(format!("\0g:{key}"));
                } else {
                    path.dims.push(Some(key));
                }
            }
        }
        if spec.append {
            path.dims.push(None);
        }
        Ok(Some(path))
    }

    pub(crate) fn access_registers(
        &mut self,
        chunk: &Chunk,
        spec: PathSpec,
        action: Access,
        inputs: &mut [PhpValue],
        argument: &mut Option<LPath>,
    ) -> Result<PhpValue, VmSignal> {
        let pos = if let Access::Element(keyed) = action {
            1 + usize::from(keyed)
        } else {
            0
        };
        let Some(path) = self.register_path(chunk, spec, &inputs[pos..], action)? else {
            return Ok(if action == Access::Remove {
                PhpValue::Null
            } else {
                std::mem::take(&mut inputs[spec.width()])
            });
        };
        let end = spec.width();
        match action {
            Access::Bind(target) => {
                let id = self.make_path_ref(&path)?;
                let dest = self
                    .register_path(chunk, target, &inputs[end..], Access::Read)?
                    .ok_or_else(|| self.fatal("Missing reference target"))?;
                self.bind_path_ref(&dest, id)?;
                Ok(self
                    .refs
                    .get(id)
                    .map(|v| self.reference_snapshot(v))
                    .unwrap_or_default())
            }
            Access::Return => {
                let id = self.make_path_ref(&path)?;
                self.frame_mut().returned_reference = Some(id);
                Ok(self
                    .refs
                    .get(id)
                    .map(|v| self.reference_snapshot(v))
                    .unwrap_or_default())
            }
            Access::Remove => {
                self.unset_path(&path)?;
                Ok(PhpValue::Null)
            }
            Access::Read | Access::Argument | Access::Quiet => {
                if action == Access::Quiet
                    && self
                        .property_contract(&path.base)
                        .is_some_and(|(owner, p, _)| !self.property_visible(&owner, p.visibility))
                {
                    return Ok(PhpValue::Null);
                }
                self.property_access(&path.base)?;
                let value = if action != Access::Quiet && matches!(path.base, LBase::StaticProp(..))
                {
                    self.read_initialized_property(&path)?
                } else {
                    self.read_path(&path).unwrap_or_default()
                };
                if action == Access::Argument {
                    *argument = Some(path);
                }
                Ok(value)
            }
            Access::Write => {
                let value = std::mem::take(&mut inputs[end]);
                self.write_path(&path, value.clone())?;
                Ok(value)
            }
            Access::Element(keyed) => {
                let mut value = std::mem::take(&mut inputs[0]);
                let arr = value
                    .as_array_mut()
                    .ok_or_else(|| self.fatal("Invalid array register"))?;
                let key = if keyed {
                    self.array_key(&inputs[1])?
                } else {
                    arr.append_key()
                        .map_err(|msg| self.throw_error("Error", msg))?
                };
                let id = self.make_path_ref(&path)?;
                arr.insert(key.clone(), self.refs.get(id).cloned().unwrap_or_default());
                arr.bind_reference(key, id);
                self.has_container_refs = true;
                Ok(value)
            }
            Access::Update(op) => {
                let old = self.read_path(&path).unwrap_or_default();
                let value =
                    self.increment_value(&old, matches!(op, UnaryOp::PreInc | UnaryOp::PostInc))?;
                self.write_path(&path, value.clone())?;
                Ok(if matches!(op, UnaryOp::PostInc | UnaryOp::PostDec) {
                    old
                } else {
                    value
                })
            }
            Access::Compound(op) => {
                let old = self.read_path(&path).unwrap_or_default();
                let value = self.binary_values(op, &old, &inputs[end])?;
                self.write_path(&path, value.clone())?;
                Ok(value)
            }
        }
    }
}
