//! Scope-owned property override layers applied dynamically over base node properties.
use super::*;

const TAG: i64 = crate::aside::host_tag::HostTag::Override as i64;
const TARGET: u32 = 1;
const INDICES: u32 = 2;
const REFERENCES: u32 = 3;
const KIND: u32 = 4;
const SELECTED: u32 = 0;
const LAYERS: u32 = 1;
const OFFSETS: u32 = 2;
const COUNT: usize = NodeProperty::PROPERTIES.len();

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Override = 0,
    Offset = 1,
}
enum Properties {
    Override(Value),
    Offset([Value; 2]),
}
impl Properties {
    fn kind(&self) -> Kind {
        match self {
            Self::Override(_) => Kind::Override,
            Self::Offset(_) => Kind::Offset,
        }
    }
    fn count(&self, heap: &Heap) -> Result<u32, HeapError> {
        match self {
            Self::Override(value) => heap.dict_len(*value),
            Self::Offset(_) => Ok(2),
        }
    }
    fn raw(&self, heap: &Heap, field: u32) -> Result<Value, HeapError> {
        match self {
            Self::Override(value) => Ok(heap.dict_entry(*value, field)?.1),
            Self::Offset(values) => Ok(values[field as usize]),
        }
    }
}

pub(in crate::aside) fn is_token(heap: &Heap, value: Value) -> bool {
    heap.host_payload(value, 0)
        .is_ok_and(|v| v.as_int() == Some(TAG))
}

pub(super) static VALIDATOR: aside_vm::HostPropertyValidator =
    aside_vm::HostPropertyValidator::new(validate);

pub(super) fn validate(
    heap: &aside_vm::PropertyRead<'_>,
    host: Value,
    field: u32,
    value: Value,
) -> Result<(), HeapError> {
    let indices = heap.host_payload(host, INDICES)?;
    if field >= heap.sequence_len(indices)? {
        return Err(HeapError::ReadOnly);
    }
    NodeProperty::validate(
        heap,
        heap.sequence_get(indices, field)?.as_int().unwrap() as u32,
        value,
    )
}

pub(super) fn visit_dependencies(
    heap: &mut Heap,
    node: Value,
    mut visit: impl FnMut(&mut Heap, Value, u32, usize) -> Result<(), AdapterError>,
) -> Result<(), AdapterError> {
    let state = heap.host_payload(node, node_payload::OVERRIDES)?;
    let selected = heap.sequence_get(state, SELECTED)?;
    if heap.sequence_len(heap.sequence_get(state, LAYERS)?)? != 0 {
        for index in 0..COUNT as u32 {
            let reference = heap.sequence_get(selected, index)?;
            if reference.tag() != ValueTag::Null {
                let property = heap.property_ref(reference)?.0;
                visit(
                    heap,
                    heap.host_fields(property.host)?,
                    property.field,
                    index as usize,
                )?;
            }
        }
    }
    let offsets = heap.sequence_get(state, OFFSETS)?;
    for index in 0..heap.sequence_len(offsets)? {
        let fields = heap.host_fields(heap.sequence_get(offsets, index)?)?;
        visit(heap, fields, 0, NodeProperty::X.index())?;
        visit(heap, fields, 1, NodeProperty::Y.index())?;
    }
    Ok(())
}
pub(super) fn apply_offsets(
    heap: &Heap,
    node: Value,
    props: &mut NodeProps,
    dirty: u128,
) -> Result<(), AdapterError> {
    let state = heap.host_payload(node, node_payload::OVERRIDES)?;
    if state.tag() != ValueTag::Null {
        let offsets = heap.sequence_get(state, OFFSETS)?;
        for index in 0..heap.sequence_len(offsets)? {
            let fields = heap.host_fields(heap.sequence_get(offsets, index)?)?;
            if dirty & NodeProperty::X.bit() != 0 {
                props.x += number(heap, heap.dict_entry(fields, 0)?.1)?;
            }
            if dirty & NodeProperty::Y.bit() != 0 {
                props.y += number(heap, heap.dict_entry(fields, 1)?.1)?;
            }
        }
    }
    Ok(())
}
pub(super) fn selection(heap: &Heap, node: Value) -> Result<Value, HeapError> {
    let state = heap.host_payload(node, node_payload::OVERRIDES)?;
    if state.tag() == ValueTag::Null {
        Ok(Value::NULL)
    } else {
        heap.sequence_get(state, SELECTED)
    }
}
pub(super) fn get(
    heap: &Heap,
    fields: Value,
    offset: usize,
    selected: Value,
    index: usize,
) -> Result<Value, HeapError> {
    Ok(match selected_value(heap, selected, index)? {
        Some(value) => value,
        None => heap.dict_entry(fields, (offset + index) as u32)?.1,
    })
}

pub(super) fn selected_value(
    heap: &Heap,
    selected: Value,
    index: usize,
) -> Result<Option<Value>, HeapError> {
    if selected.tag() != ValueTag::Null {
        let reference = heap.sequence_get(selected, index as u32)?;
        if reference.tag() != ValueTag::Null {
            return heap.property_argument(reference).map(Some);
        }
    }
    Ok(None)
}

impl StageBinding {
    pub(in crate::aside) fn effective_property(
        &self,
        heap: &Heap,
        node: Value,
        property: NodeProperty,
    ) -> Result<Value, AdapterError> {
        let offset = self.property_offset(heap, node)? as usize;
        Ok(get(
            heap,
            heap.host_fields(node)?,
            offset,
            selection(heap, node)?,
            property.index(),
        )?)
    }
    pub(in crate::aside) fn motion_target(
        &self,
        heap: &Heap,
        target: Value,
    ) -> Result<(), AdapterError> {
        if heap.is_model_dict(target)? {
            return Ok(());
        }
        self.animation_target(heap, target)
    }
    pub(in crate::aside) fn animation_target(
        &self,
        heap: &Heap,
        target: Value,
    ) -> Result<(), AdapterError> {
        if is_token(heap, target) {
            heap.host_fields(target)?;
            self.id(heap, heap.host_payload(target, TARGET)?)?;
        } else {
            self.id(heap, target)?;
        }
        Ok(())
    }
    pub(in crate::aside) fn animation_field(
        &self,
        heap: &Heap,
        target: Value,
        index: usize,
    ) -> Result<u32, AdapterError> {
        if is_token(heap, target) {
            let indices = heap.host_payload(target, INDICES)?;
            for field in 0..heap.sequence_len(indices)? {
                if heap.sequence_get(indices, field)?.as_int() == Some(index as i64) {
                    return Ok(field);
                }
            }
            return Err(AdapterError::Input(
                "animation property is not present in this scope layer",
            ));
        }
        Ok(self.property_offset(heap, target)? + index as u32)
    }
    pub(in crate::aside) fn animation_property_name(
        &self,
        heap: &Heap,
        target: Value,
        field: u32,
    ) -> Result<Option<&'static str>, AdapterError> {
        if heap.is_model_dict(target)? {
            return Ok(None);
        }
        if is_token(heap, target) {
            let indices = heap.host_payload(target, INDICES)?;
            let prop_index = heap.sequence_get(indices, field)?.as_int().unwrap() as usize;
            return Ok(NodeProperty::PROPERTIES.get(prop_index).map(|p| p.name));
        }
        let offset = self.property_offset(heap, target)?;
        if field >= offset {
            let prop_index = (field - offset) as usize;
            return Ok(NodeProperty::PROPERTIES.get(prop_index).map(|p| p.name));
        }
        let id = self.id(heap, target)?;
        let kind = &self.scene.node(id).unwrap().kind;
        let fields = match kind {
            NodeKind::Image { .. } => appearance::ImageField::PROPERTIES,
            _ => return Ok(None),
        };
        Ok(fields.get(field as usize).map(|p| p.name))
    }
    pub(in crate::aside) fn create_override(
        &mut self,
        heap: &mut Heap,
        arguments: [Value; 3],
    ) -> Result<Value, AdapterError> {
        let [scope, node, properties] = arguments;
        self.create_layer(heap, scope, node, Properties::Override(properties))
    }
    pub(in crate::aside) fn create_offset(
        &mut self,
        heap: &mut Heap,
        arguments: [Value; 4],
    ) -> Result<Value, AdapterError> {
        let [scope, node, x, y] = arguments;
        self.create_layer(heap, scope, node, Properties::Offset([x, y]))
    }
    fn create_layer(
        &mut self,
        heap: &mut Heap,
        scope: Value,
        node: Value,
        properties: Properties,
    ) -> Result<Value, AdapterError> {
        let id = self.id(heap, node)?;
        let kind = properties.kind();
        let count = properties.count(heap)?;
        let fields = heap.alloc_dict()?;
        let indices = heap.alloc_array(&[])?;
        for field in 0..count {
            let (key, index) = match properties {
                Properties::Override(properties) => {
                    let key = heap.dict_entry(properties, field)?.0;
                    let name = text::read_string(heap, key)?;
                    let index = NodeProperty::PROPERTIES
                        .iter()
                        .position(|p| p.name == name)
                        .filter(|&i| i != NodeProperty::OnInteraction.index())
                        .ok_or(AdapterError::Input(
                            "override requires common layout or appearance properties",
                        ))?;
                    (key, index)
                }
                Properties::Offset(_) => {
                    let index = [NodeProperty::X.index(), NodeProperty::Y.index()][field as usize];
                    (
                        self.property_key(heap, NodeProperty::PROPERTIES[index].name)?,
                        index,
                    )
                }
            };
            let raw = properties.raw(heap, field)?;
            let value = heap.property_argument(raw)?;
            NodeProperty::validate(heap, index as u32, value)?;
            heap.dict_store(fields, field, key, value)?;
            heap.array_push(indices, Value::int(index as i64))?;
        }
        let references = if kind == Kind::Override {
            heap.alloc_array(&[])?
        } else {
            Value::NULL
        };
        let token = heap.alloc_host(
            fields,
            &[
                Value::int(TAG),
                node,
                indices,
                references,
                Value::int(kind as i64),
            ],
            Some(&VALIDATOR),
        )?;
        set_host_type(heap, token, "reel::types::Override")?;
        heap.observe_host_properties(token, count, 0)?;
        for field in 0..count {
            let raw = properties.raw(heap, field)?;
            if heap.is_property_ref(raw) {
                heap.bind_host_property(PropertyId { host: token, field }, raw)?;
            }
            if kind == Kind::Override {
                let reference =
                    heap.alloc_property_ref(PropertyId { host: token, field }, false)?;
                heap.array_push(references, reference)?;
            }
        }
        let mut state = heap.host_payload(node, node_payload::OVERRIDES)?;
        if state.tag() == ValueTag::Null {
            let selected = heap.alloc_array(&[Value::NULL; COUNT])?;
            let layers = heap.alloc_array(&[])?;
            let offsets = heap.alloc_array(&[])?;
            state = heap.alloc_array(&[selected, layers, offsets])?;
        }
        let mut owned = heap.host_payload(scope, 3)?;
        if owned.tag() == ValueTag::Null {
            owned = heap.alloc_array(&[])?;
            heap.set_host_payload(scope, 3, owned)?;
        }
        let layers = heap.sequence_get(
            state,
            if kind == Kind::Offset {
                OFFSETS
            } else {
                LAYERS
            },
        )?;
        // All allocation precedes publication. On admission failure the old
        // selection and scope ownership remain intact.
        heap.array_push(owned, token)?;
        if let Err(error) = heap.array_push(layers, token) {
            heap.array_pop(owned)?;
            return Err(error.into());
        }
        if kind == Kind::Override {
            let selected = heap.sequence_get(state, SELECTED)?;
            for field in 0..count {
                heap.set_field(
                    selected,
                    heap.sequence_get(indices, field)?.as_int().unwrap() as u32,
                    heap.sequence_get(references, field)?,
                )?;
            }
        }
        heap.set_host_payload(node, node_payload::OVERRIDES, state)?;
        self.handles.get_mut(&id).unwrap().overrides = true;
        self.invalidate_dependencies(id);
        Ok(token)
    }
    pub(in crate::aside) fn remove_layer(
        &mut self,
        heap: &mut Heap,
        token: Value,
    ) -> Result<(), AdapterError> {
        if matches!(heap.host_fields(token), Err(HeapError::RetiredHost)) {
            return Ok(());
        }
        if !is_token(heap, token) {
            return Err(AdapterError::Input("expected a scope property layer"));
        }
        let node = heap.host_payload(token, TARGET)?;
        let id = self.id(heap, node)?;
        let state = heap.host_payload(node, node_payload::OVERRIDES)?;
        let selected = heap.sequence_get(state, SELECTED)?;
        let is_offset = heap.host_payload(token, KIND)?.as_int() == Some(Kind::Offset as i64);
        let layers = heap.sequence_get(state, if is_offset { OFFSETS } else { LAYERS })?;
        let len = heap.sequence_len(layers)?;
        let index = (0..len)
            .rev()
            .find(|&i| heap.sequence_get(layers, i).unwrap().same_bits(token))
            .unwrap();
        for i in index..len - 1 {
            heap.set_field(layers, i, heap.sequence_get(layers, i + 1)?)?;
        }
        heap.array_pop(layers)?;
        if !is_offset {
            let indices = heap.host_payload(token, INDICES)?;
            for field in 0..heap.sequence_len(indices)? {
                let property = heap.sequence_get(indices, field)?.as_int().unwrap();
                let mut reference = Value::NULL;
                'layers: for i in (0..len - 1).rev() {
                    let other = heap.sequence_get(layers, i)?;
                    let other_indices = heap.host_payload(other, INDICES)?;
                    for j in 0..heap.sequence_len(other_indices)? {
                        if heap.sequence_get(other_indices, j)?.as_int() == Some(property) {
                            reference =
                                heap.sequence_get(heap.host_payload(other, REFERENCES)?, j)?;
                            break 'layers;
                        }
                    }
                }
                heap.set_field(selected, property as u32, reference)?;
            }
        }
        let binding = self.handles.get_mut(&id).unwrap();
        if heap.sequence_len(heap.sequence_get(state, LAYERS)?)? == 0
            && heap.sequence_len(heap.sequence_get(state, OFFSETS)?)? == 0
        {
            heap.set_host_payload(node, node_payload::OVERRIDES, Value::NULL)?;
            binding.overrides = false;
        }
        self.invalidate_dependencies(id);
        heap.retire_host(token)?;
        Ok(())
    }
}

pub(super) fn retire(heap: &mut Heap, node: Value) -> Result<(), HeapError> {
    let state = heap.host_payload(node, node_payload::OVERRIDES)?;
    if state.tag() != ValueTag::Null {
        for slot in [LAYERS, OFFSETS] {
            let layers = heap.sequence_get(state, slot)?;
            for index in (0..heap.sequence_len(layers)?).rev() {
                let token = heap.sequence_get(layers, index)?;
                if heap.host_fields(token).is_ok() {
                    heap.retire_host(token)?;
                }
            }
        }
    }
    Ok(())
}
