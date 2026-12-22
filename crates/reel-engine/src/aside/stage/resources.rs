//! Current native identities for the shared logical data graph.
use super::*;
use crate::aside::activity::Activities;
use crate::aside::data::{CaptureReferences, LogicalReference, RestoreReferences, TypedDataError};
use crate::aside::{dialogue, rich_text, scopes};
use crate::reading::ReadingId;
use std::borrow::Cow;
mod connections;
mod curve;
mod random;
pub(super) use connections::Restoring;

/// A candidate stage adapter. The typed graph owns every allocated native value;
/// the stage stores weak handles and never mounts a restored node automatically.
pub(in crate::aside) struct SceneRestore<'a> {
    pub stage: &'a mut StageBinding,
    pub activities: &'a mut Activities,
    pub media: &'a mut crate::aside::media::Media,
    pub owner: RootOwner,
    pub limit: usize,
}

/// Read-only capture borrows the stage independently from the VM heap.
pub(in crate::aside) struct SceneCapture<'a> {
    pub stage: &'a StageBinding,
    pub activities: &'a Activities,
    pub default_owner: Value,
    pub reading: ReadingId,
    pub media: &'a crate::aside::media::MediaCapture,
}

/// Keep author nodes as graph edges and reconnect the current Root's scope on adoption.
pub(in crate::aside) fn logical_owner(
    heap: &Heap,
    stage: &StageBinding,
    owner: Value,
    default_owner: Value,
) -> Result<(Value, bool), TypedDataError> {
    if owner.tag() == ValueTag::Null || stage.id(heap, owner).is_ok() {
        return Ok((owner, false));
    }
    if owner.same_bits(default_owner) && scopes::is_scope(heap, owner) {
        return Ok((Value::NULL, true));
    }
    Err(TypedDataError::Contract(
        "logical resource owner must be a Node, the current Root scope or null",
    ))
}
fn saved_kind(shape: shape::Shape) -> Option<&'static str> {
    registry::NODE_CONSTRUCTORS
        .iter()
        .find(|node| node.shape == shape)?
        .saved_kind
}
// Only capture needs to inspect a live host. Every later step already has
// its saved identity. Unknown node kinds are rejected during allocation.
enum Resource {
    Node,
    Character,
    Speech,
    RichText,
    Curve,
    Random,
    Media,
    Activity,
}

fn resource(reference: &LogicalReference) -> Resource {
    match reference.kind.as_str() {
        dialogue::CHARACTER_KIND => Resource::Character,
        dialogue::SPEECH_KIND => Resource::Speech,
        rich_text::RESOURCE_KIND => Resource::RichText,
        curve::KIND => Resource::Curve,
        random::KIND => Resource::Random,
        kind if kind.starts_with("reel.media.") => Resource::Media,
        kind if kind.starts_with("reel.action.") || kind.starts_with("reel.activity.") => {
            Resource::Activity
        }
        _ => Resource::Node,
    }
}

impl CaptureReferences for SceneCapture<'_> {
    fn property_name(
        &self,
        heap: &Heap,
        property: PropertyId,
    ) -> Result<Option<Cow<'static, str>>, TypedDataError> {
        if let Some(name) = self.stage.resource_property_name(heap, property)? {
            return Ok(Some(name));
        }
        Ok(Activities::resource_property_name(heap, property)?.map(Cow::Borrowed))
    }
    fn capture(
        &self,
        heap: &Heap,
        value: Value,
    ) -> Option<Result<LogicalReference, TypedDataError>> {
        let stage = self.stage;
        let Ok(id) = stage.id(heap, value) else {
            if dialogue::is_character(heap, value) {
                return Some(Ok(LogicalReference::v1(dialogue::CHARACTER_KIND, 2)));
            }
            if rich_text::is_rich(heap, value).unwrap_or(false) {
                return Some(Ok(LogicalReference::v1(rich_text::RESOURCE_KIND, 2)));
            }
            if let Some(header) = self.media.resource_header(heap, value) {
                return Some(header);
            }
            if dialogue::is_speech(heap, value) {
                return Some(Ok(LogicalReference::v1(dialogue::SPEECH_KIND, 1)));
            }
            if curve::recognizes(heap, value) {
                return Some(Ok(LogicalReference::v1(curve::KIND, 3)));
            }
            if random::recognizes(heap, value) {
                return Some(Ok(LogicalReference::v1(random::KIND, 1)));
            }
            return self.activities.resource_header(heap, value);
        };
        let shape = stage.handles[&id].shape;
        let Some(kind) = saved_kind(shape) else {
            return Some(Err(TypedDataError::Contract(
                "this scene node requires the current view factory",
            )));
        };
        Some(
            connections::binding_count(heap, value, shape).map(|bindings| {
                let fields = (shape.field_count() + 1) as u32 + bindings;
                LogicalReference::v1(kind, fields)
            }),
        )
    }
    fn capture_field(
        &self,
        heap: &Heap,
        value: Value,
        reference: &LogicalReference,
        index: u32,
    ) -> Result<(Cow<'static, str>, Value), TypedDataError> {
        let stage = self.stage;
        let id = match resource(reference) {
            Resource::Node => stage.id(heap, value)?,
            Resource::Character => return dialogue::character_resource_field(heap, value, index),
            Resource::Speech => return dialogue::speech_resource_field(heap, value, index),
            Resource::RichText => return rich_text::resource_field(heap, value, index),
            Resource::Curve => return curve::field(heap, value, index),
            Resource::Random => {
                return random::field(aside_std::random_resource_state(heap, value)?, index);
            }
            Resource::Media => {
                return self
                    .media
                    .resource_field(heap, stage, value, index, self.default_owner);
            }
            Resource::Activity => {
                return self.activities.resource_field(
                    heap,
                    stage,
                    value,
                    index,
                    self.default_owner,
                    self.reading,
                );
            }
        };
        let shape = stage.handles[&id].shape;
        if index as usize == shape.field_count() {
            return Ok((
                "children".into(),
                heap.host_payload(value, node_payload::CHILDREN)?,
            ));
        }
        if index as usize > shape.field_count() {
            return connections::capture_binding(
                heap,
                value,
                shape,
                index - (shape.field_count() + 1) as u32,
            );
        }
        let name = shape
            .names()
            .nth(index as usize)
            .ok_or(TypedDataError::Contract("invalid scene resource field"))?;
        let property = PropertyId {
            host: value,
            field: index,
        };
        let raw = heap.host_property(property)?;
        if heap.info(raw).is_ok_and(|info| {
            matches!(
                info.kind,
                ObjectKind::Closure
                    | ObjectKind::BoundBuiltin
                    | ObjectKind::BoundNative
                    | ObjectKind::BoundScript
            )
        }) {
            return Err(TypedDataError::Field {
                path: format!("node.{name}"),
                reason: "callback must be rebuilt by the current view factory".into(),
            });
        }
        let binding = heap.property_binding(property)?;
        if binding.tag() != ValueTag::Null {
            let (source, _) = heap.property_ref(binding)?;
            if heap.is_derived(source.host)? {
                return Err(TypedDataError::Field {
                    path: format!("node.{}", name),
                    reason: "derive must be rebuilt by the current view factory".into(),
                });
            }
        }
        Ok((name.into(), raw))
    }
}

impl RestoreReferences for SceneRestore<'_> {
    fn property_index(&self, heap: &Heap, value: Value, name: &str) -> Result<u32, TypedDataError> {
        let stage = &self.stage;
        if !heap.is_model_table(value)? && stage.id(heap, value).is_err() {
            return Activities::resource_property_index(name);
        }
        Ok(stage.resource_property_index(heap, value, name)?)
    }
    fn allocate(
        &mut self,
        heap: &mut Heap,
        _: u32,
        reference: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        if reference.version != 1 {
            return Err(TypedDataError::Contract(
                "unsupported scene resource version",
            ));
        }
        match resource(reference) {
            Resource::Node => {}
            Resource::Character => return Ok(dialogue::allocate_character_resource(heap)?),
            Resource::Speech => return Ok(dialogue::allocate_speech(heap, Value::NULL)?),
            Resource::RichText => return rich_text::allocate_resource(heap),
            Resource::Curve => return Ok(aside_std::allocate_curve_resource(heap)?),
            Resource::Random => return random::allocate(heap, reference),
            Resource::Media => return self.media.resource_allocate(heap, reference),
            Resource::Activity => return self.activities.resource_allocate(heap, reference),
        }
        let constructor = registry::NODE_CONSTRUCTORS
            .iter()
            .find(|node| node.saved_kind == Some(reference.kind.as_str()))
            .ok_or(TypedDataError::Contract(
                "unsupported logical scene resource kind",
            ))?;
        self.stage
            .resource_shell(heap, constructor)
            .map_err(|error| TypedDataError::Field {
                path: reference.kind.clone(),
                reason: error.to_string(),
            })
    }
    fn connect(
        &mut self,
        heap: &mut Heap,
        value: Value,
        reference: &LogicalReference,
        name: &str,
        field: Value,
    ) -> Result<(), TypedDataError> {
        let stage = &self.stage;
        let id = match resource(reference) {
            Resource::Node => stage.id(heap, value)?,
            Resource::Character => {
                return Ok(dialogue::connect_character_resource(
                    heap, value, name, field,
                )?);
            }
            Resource::Speech => return dialogue::connect_speech_resource(heap, value, name, field),
            Resource::RichText => return rich_text::connect_resource(heap, value, name, field),
            Resource::Curve => return curve::connect(heap, value, name, field),
            Resource::Random => return random::connect(heap, value, name, field),
            Resource::Media => return self.media.resource_connect(heap, stage, value, name, field),
            Resource::Activity => {
                return self
                    .activities
                    .resource_connect(heap, stage, value, name, field);
            }
        };
        if name == "children" {
            heap.sequence_len(field)?;
            heap.set_host_payload(value, node_payload::CHILDREN, field)?;
            return Ok(());
        }
        let shape = stage.handles[&id].shape;
        if let Some(name) = name.strip_prefix("binding.") {
            let field_index = shape
                .field_index(name)
                .ok_or(TypedDataError::Contract("unknown bound scene property"))?;
            return connections::connect_binding(heap, value, field_index, field);
        }
        let index = shape
            .field_index(name)
            .ok_or(TypedDataError::Contract("unknown scene resource property"))?;
        let fields = heap.host_fields(value)?;
        let key = heap.table_entry(fields, index)?.0;
        heap.table_store(fields, index, key, field)
            .map_err(|error| TypedDataError::Field {
                path: format!("{}.{name}", reference.kind),
                reason: error.to_string(),
            })?;
        Ok(())
    }
    fn finish(
        &mut self,
        heap: &mut Heap,
        value: Value,
        reference: &LogicalReference,
        cursor: &mut u32,
    ) -> Result<bool, TypedDataError> {
        let stage = &mut *self.stage;
        if !connections::finish_step(heap, stage)? {
            return Ok(false);
        }
        match resource(reference) {
            Resource::Node => return stage.finish_node(heap, value, cursor, self.limit),
            Resource::Character => dialogue::finish_character_resource(heap, value)?,
            Resource::Speech => dialogue::finish_speech_resource(heap, value)?,
            Resource::RichText => rich_text::finish_resource(heap, value)?,
            Resource::Curve => {
                return Ok(aside_std::validate_curve_resource_step(
                    heap, value, cursor,
                )?);
            }
            Resource::Random => {}
            Resource::Media => return self.media.resource_finish(heap, value),
            Resource::Activity => {
                return self
                    .activities
                    .resource_finish(heap, stage, self.owner, value, cursor);
            }
        }
        Ok(true)
    }
}

impl StageBinding {
    fn finish_node(
        &mut self,
        heap: &mut Heap,
        value: Value,
        cursor: &mut u32,
        limit: usize,
    ) -> Result<bool, TypedDataError> {
        let id = self.id(heap, value)?;
        if *cursor == 0 {
            let shape = self.handles[&id].shape;
            let fields = heap.host_fields(value)?;
            let shape::InitialProjection {
                mut kind,
                warp_source,
                input_declaration,
            } = shape.project_initial(heap, fields, None, limit, &self.projection_pool)?;
            let input = input::initialize(heap, value, fields, input_declaration)?;
            controls::project_group(heap, value, &mut kind)?;
            text_input::project(heap, value, &mut kind)?;
            let (props, properties) = read_props(
                heap,
                fields,
                shape.prefix(),
                Value::NULL,
                limit,
                property_values::PropertyContext {
                    previous: None,
                    appearance_origin: None,
                    effects: &self.effect_products,
                    effect_projection: &mut self.effect_projection,
                },
            )?;
            validate_text_props(&kind, &props)?;
            interaction::publish(
                heap,
                value,
                shape.field_count() as u32,
                reel_ui::stage::InteractionState {
                    disabled: !props.enabled,
                    ..Default::default()
                },
            )?;
            let binding = self.handles.get_mut(&id).unwrap();
            binding.input = input;
            binding.properties = properties;
            binding.source = NodeSource::initial(heap, shape, fields)?;
            binding.warp_source = warp_source;
            self.scene
                .update(id, kind, props)
                .map_err(AdapterError::from)?;
            *cursor += 1;
            return Ok(false);
        }
        let children = heap.host_payload(value, node_payload::CHILDREN)?;
        let index = *cursor - 1;
        if index == heap.sequence_len(children)? {
            return Ok(true);
        }
        let child = heap.sequence_get(children, index)?;
        let child_id = self.id(heap, child)?;
        self.scene
            .add(id, child_id, index as usize)
            .map_err(AdapterError::from)?;
        heap.set_host_payload(child, node_payload::PARENT, value)?;
        *cursor += 1;
        Ok(false)
    }

    pub(in crate::aside) fn resource_property_name(
        &self,
        heap: &Heap,
        property: PropertyId,
    ) -> Result<Option<Cow<'static, str>>, AdapterError> {
        if heap.is_model_table(property.host)? {
            let position = heap.model_position(property)?;
            let key = heap.table_entry(property.host, position)?.0;
            if !heap
                .info(key)
                .is_ok_and(|info| info.kind == ObjectKind::String)
            {
                return Ok(None);
            }
            return Ok(Some(Cow::Owned(text::read_string(heap, key, 256)?)));
        }
        let Ok(id) = self.id(heap, property.host) else {
            return Ok(None);
        };
        Ok(self.handles[&id]
            .shape
            .names()
            .nth(property.field as usize)
            .map(Cow::Borrowed))
    }
    pub(in crate::aside) fn resource_property_index(
        &self,
        heap: &Heap,
        value: Value,
        name: &str,
    ) -> Result<u32, AdapterError> {
        if heap.is_model_table(value)? {
            let table = heap.table_read(value)?;
            for position in 0..table.len() {
                let (key, _) = table.entry(position)?;
                if heap
                    .info(key)
                    .is_ok_and(|info| info.kind == ObjectKind::String)
                    && text::matches_string(heap, key, name, 256)?
                {
                    return Ok(heap.model_field(value, position)?);
                }
            }
            return Err(AdapterError::Input("unknown model field"));
        }
        let id = self.id(heap, value)?;
        self.handles[&id]
            .shape
            .field_index(name)
            .ok_or(AdapterError::Input("unknown public scene property"))
    }
    /// The ordinary constructor and logical restore share the same current native
    /// payload and validator. No saved code id or device handle enters this shell.
    pub(super) fn allocate_node_shell(
        &self,
        heap: &mut Heap,
        fields: Value,
        children: Value,
        shape: shape::Shape,
        type_name: &str,
    ) -> Result<(NodeId, Value), AdapterError> {
        let id = self.scene.next_identity()?;
        let mut payload = [Value::NULL; node_payload::LEN];
        payload[node_payload::ID as usize] = Value::int(id.0 as i64);
        payload[node_payload::CHILDREN as usize] = children;
        payload[node_payload::COUNTER as usize] = Value::int(0);
        let value = heap.alloc_composable_host(fields, &payload, Some(shape.validator()))?;
        set_host_type(heap, value, type_name)?;
        Ok((id, value))
    }
    pub(super) fn initialize_node_properties(
        &mut self,
        heap: &mut Heap,
        value: Value,
        fields: Value,
        shape: shape::Shape,
        offset: u32,
        enabled: bool,
    ) -> Result<(), AdapterError> {
        for (i, &name) in interaction::Field::NAMES.iter().enumerate() {
            let key = self.property_key(heap, name)?;
            let state = i == interaction::Field::Disabled.index() && !enabled;
            heap.table_store(fields, offset + i as u32, key, Value::bool(state))?;
        }
        heap.observe_host_properties(value, offset, interaction::Field::NAMES.len() as u32)?;
        if matches!(shape, shape::Shape::TextInput | shape::Shape::TextArea) {
            for (i, name) in text_input::METRICS.into_iter().enumerate() {
                let key = self.property_key(heap, name)?;
                heap.table_store(
                    fields,
                    text_input::metrics() + i as u32,
                    key,
                    if i < 2 {
                        Value::int(0)
                    } else {
                        Value::bool(false)
                    },
                )?;
            }
            heap.observe_host_properties(
                value,
                text_input::metrics(),
                text_input::METRICS.len() as u32,
            )?;
        }
        if shape == shape::Shape::Scroll {
            self.initialize_scroll_metrics(
                heap,
                value,
                fields,
                offset + interaction::Field::NAMES.len() as u32,
            )?;
        }
        for field in shape.writable_fields() {
            heap.require_writable_property(PropertyId { host: value, field })?;
        }
        Ok(())
    }
    fn resource_shell(
        &mut self,
        heap: &mut Heap,
        constructor: &registry::NodeConstructor,
    ) -> Result<Value, AdapterError> {
        let shape = constructor.shape;
        let mut values = shape
            .fields()
            .properties
            .iter()
            .map(|p| default_value(heap, p.parameter().default.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        values.extend(defaults::layout(heap)?);
        let fields = self.node_fields(heap, shape, &values)?.table;
        let children = heap.alloc_array(&[])?;
        let (id, value) =
            self.allocate_node_shell(heap, fields, children, shape, constructor.type_name)?;
        let offset = shape.field_count() as u32;
        self.initialize_node_properties(heap, value, fields, shape, offset, true)?;
        self.scene.create(
            NodeKind::Stack,
            reel_ui::stage::NodeProps::default(),
            Vec::new(),
        )?;
        self.handles.insert(
            id,
            NodeBinding {
                shape,
                handle: heap.handle(value)?,
                interaction_offset: offset,
                properties: Default::default(),
                fields_version: heap.info(fields)?.content_version,
                projection_dirty: true,
                overrides: None,
                input: None,
                text_history: None,
                source: NodeSource::None,
                warp_source: None,
            },
        );
        connections::admit(heap, self, value)?;
        Ok(value)
    }
}
fn default_value(
    heap: &mut Heap,
    value: Option<&aside_vm::bytecode::Const>,
) -> Result<Value, HeapError> {
    use aside_vm::bytecode::Const;
    Ok(match value {
        None | Some(Const::Null) => Value::NULL,
        Some(Const::Bool(v)) => Value::bool(*v),
        Some(Const::Int(v)) => Value::int(*v),
        Some(Const::FloatBits(v)) => Value::float(f64::from_bits(*v)),
        Some(Const::Utf8(v)) => heap.alloc_string(v)?,
        _ => return Err(HeapError::TypeMismatch),
    })
}
