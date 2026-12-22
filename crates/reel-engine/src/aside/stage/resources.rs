//! Current native identities for the shared logical data graph.
use super::*;
use crate::aside::data::{LogicalReference, LogicalReferences, TypedDataError};
use crate::reading::ReadingId;
use std::{borrow::Cow, cell::RefCell};
mod connections;
mod curve;
mod random;
pub(super) use connections::Restoring;

/// A candidate stage adapter. The typed graph owns every allocated native value;
/// the stage stores weak handles and never mounts a restored node automatically.
pub(in crate::aside) struct SceneRestore<'a> {
    stage: RefCell<&'a mut StageBinding>,
    activities: RefCell<&'a mut crate::aside::activity::Activities>,
    media: Option<RefCell<&'a mut crate::aside::media::Media>>,
    owner: RootOwner,
    limit: usize,
}
impl<'a> SceneRestore<'a> {
    pub(in crate::aside) fn new(
        stage: &'a mut StageBinding,
        activities: &'a mut crate::aside::activity::Activities,
        owner: RootOwner,
        limit: usize,
    ) -> Self {
        Self {
            stage: RefCell::new(stage),
            activities: RefCell::new(activities),
            media: None,
            owner,
            limit,
        }
    }
    pub(in crate::aside) fn with_media(
        mut self,
        media: &'a mut crate::aside::media::Media,
    ) -> Self {
        self.media = Some(RefCell::new(media));
        self
    }
}
/// Read-only capture borrows the stage independently from the VM heap.
pub(in crate::aside) struct SceneCapture<'a> {
    stage: &'a StageBinding,
    activities: &'a crate::aside::activity::Activities,
    default_owner: Value,
    reading: ReadingId,
    media: Option<&'a crate::aside::media::MediaCapture>,
}
impl<'a> SceneCapture<'a> {
    pub(in crate::aside) fn new(
        stage: &'a StageBinding,
        activities: &'a crate::aside::activity::Activities,
        _: usize,
    ) -> Self {
        Self {
            stage,
            activities,
            default_owner: Value::NULL,
            reading: ReadingId::default(),
            media: None,
        }
    }
    pub(in crate::aside) fn with_default_owner(mut self, owner: Value) -> Self {
        self.default_owner = owner;
        self
    }
    pub(in crate::aside) fn with_reading(mut self, reading: ReadingId) -> Self {
        self.reading = reading;
        self
    }
    pub(in crate::aside) fn with_media(
        mut self,
        media: &'a crate::aside::media::MediaCapture,
    ) -> Self {
        self.media = Some(media);
        self
    }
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
    if owner.same_bits(default_owner) && super::super::scopes::is_scope(heap, owner) {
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
impl LogicalReferences for SceneCapture<'_> {
    fn property_name(
        &self,
        heap: &Heap,
        property: PropertyId,
    ) -> Result<Option<Cow<'static, str>>, TypedDataError> {
        if let Some(name) = self.stage.resource_property_name(heap, property)? {
            return Ok(Some(name));
        }
        Ok(
            crate::aside::activity::Activities::resource_property_name(heap, property)?
                .map(Cow::Borrowed),
        )
    }
    fn capture(
        &self,
        heap: &Heap,
        value: Value,
    ) -> Option<Result<LogicalReference, TypedDataError>> {
        let stage = self.stage;
        let Ok(id) = stage.id(heap, value) else {
            if let Some(header) = super::super::dialogue::character_resource_header(heap, value) {
                return Some(Ok(header));
            }
            if let Some(header) = super::super::rich_text::resource_header(heap, value) {
                return Some(Ok(header));
            }
            if let Some(header) = self
                .media
                .and_then(|media| media.resource_header(heap, value))
            {
                return Some(header);
            }
            if let Some(header) = super::super::dialogue::speech_resource_header(heap, value) {
                return Some(Ok(header));
            }
            if let Some(header) = curve::header(heap, value) {
                return Some(Ok(header));
            }
            if let Some(header) = random::header(heap, value) {
                return Some(Ok(header));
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
            connections::binding_count(heap, value, shape).map(|bindings| LogicalReference {
                payload: Vec::new(),
                kind: kind.into(),
                version: 1,
                fields: (shape.field_count() + 1) as u32 + bindings,
            }),
        )
    }
    fn capture_field(
        &self,
        heap: &Heap,
        value: Value,
        index: u32,
    ) -> Result<(Cow<'static, str>, Value), TypedDataError> {
        let stage = self.stage;
        if stage.id(heap, value).is_err() {
            if super::super::dialogue::character_resource_header(heap, value).is_some() {
                return super::super::dialogue::character_resource_field(heap, value, index);
            }
            if super::super::rich_text::resource_header(heap, value).is_some() {
                return super::super::rich_text::resource_field(heap, value, index);
            }
            if super::super::media::is_media(heap, value)
                || super::super::media::is_cue(heap, value)
            {
                return self
                    .media
                    .ok_or(TypedDataError::Contract("media capture adapter is missing"))?
                    .resource_field(heap, stage, value, index, self.default_owner);
            }
            if super::super::dialogue::speech_resource_header(heap, value).is_some() {
                return super::super::dialogue::speech_resource_field(heap, value, index);
            }
            if curve::header(heap, value).is_some() {
                return curve::field(heap, value, index);
            }
            if let Ok(state) = aside_std::random_resource_state(heap, value) {
                return random::field(state, index);
            }
            return self.activities.resource_field(
                heap,
                stage,
                value,
                index,
                self.default_owner,
                self.reading,
            );
        }
        let id = stage.id(heap, value)?;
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
    fn allocate(
        &self,
        _: &mut Heap,
        _: u32,
        _: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        Err(TypedDataError::Contract(
            "capture adapter cannot allocate resources",
        ))
    }
    fn connect(&self, _: &mut Heap, _: Value, _: &str, _: Value) -> Result<(), TypedDataError> {
        Err(TypedDataError::Contract(
            "capture adapter cannot connect resources",
        ))
    }
    fn finish(&self, _: &mut Heap, _: Value, _: &mut u32) -> Result<bool, TypedDataError> {
        Err(TypedDataError::Contract(
            "capture adapter cannot finish resources",
        ))
    }
}
impl LogicalReferences for SceneRestore<'_> {
    fn property_index(&self, heap: &Heap, value: Value, name: &str) -> Result<u32, TypedDataError> {
        let stage = self.stage.borrow();
        if !heap.is_model_table(value)? && stage.id(heap, value).is_err() {
            return match name {
                "ticks" => Ok(0),
                "elapsed" => Ok(1),
                _ => Err(TypedDataError::Contract("unknown activity property")),
            };
        }
        Ok(stage.resource_property_index(heap, value, name)?)
    }
    fn capture(&self, _: &Heap, _: Value) -> Option<Result<LogicalReference, TypedDataError>> {
        None
    }
    fn capture_field(
        &self,
        _: &Heap,
        _: Value,
        _: u32,
    ) -> Result<(Cow<'static, str>, Value), TypedDataError> {
        Err(TypedDataError::Contract(
            "restore adapter cannot capture resources",
        ))
    }
    fn allocate(
        &self,
        heap: &mut Heap,
        _: u32,
        reference: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        if reference.version != 1 {
            return Err(TypedDataError::Contract(
                "unsupported scene resource version",
            ));
        }
        if reference.kind == "std.math.curve" {
            return Ok(aside_std::allocate_curve_resource(heap)?);
        }
        if reference.kind == random::KIND {
            return random::allocate(heap, reference);
        }
        if reference.kind == "reel.speech" {
            return super::super::dialogue::allocate_speech_resource(heap);
        }
        if reference.kind == "reel.character" {
            return Ok(super::super::dialogue::allocate_character_resource(heap)?);
        }
        if reference.kind == super::super::rich_text::RESOURCE_KIND {
            return super::super::rich_text::allocate_resource(heap);
        }
        if reference.kind.starts_with("reel.media.") {
            return self
                .media
                .as_ref()
                .ok_or(TypedDataError::Contract("media restore adapter is missing"))?
                .borrow_mut()
                .resource_allocate(heap, reference);
        }
        if reference.kind.starts_with("reel.action.")
            || reference.kind.starts_with("reel.activity.")
        {
            return self.activities.borrow_mut().resource_allocate(
                heap,
                &self.stage.borrow(),
                self.owner,
                reference,
            );
        }
        let constructor = registry::NODE_CONSTRUCTORS
            .iter()
            .find(|node| node.saved_kind == Some(reference.kind.as_str()))
            .ok_or(TypedDataError::Contract(
                "unsupported logical scene resource kind",
            ))?;
        self.stage
            .borrow_mut()
            .resource_shell(heap, constructor)
            .map_err(|error| TypedDataError::Field {
                path: reference.kind.clone(),
                reason: error.to_string(),
            })
    }
    fn connect(
        &self,
        heap: &mut Heap,
        value: Value,
        name: &str,
        field: Value,
    ) -> Result<(), TypedDataError> {
        let stage = self.stage.borrow();
        if super::super::dialogue::character_resource_header(heap, value).is_some() {
            return Ok(super::super::dialogue::connect_character_resource(
                heap, value, name, field,
            )?);
        }
        if super::super::rich_text::resource_header(heap, value).is_some() {
            return super::super::rich_text::connect_resource(heap, value, name, field);
        }
        if super::super::media::is_media(heap, value) || super::super::media::is_cue(heap, value) {
            return self
                .media
                .as_ref()
                .ok_or(TypedDataError::Contract("media restore adapter is missing"))?
                .borrow_mut()
                .resource_connect(heap, &stage, value, name, field);
        }
        if super::super::dialogue::speech_resource_header(heap, value).is_some() {
            return super::super::dialogue::connect_speech_resource(heap, value, name, field);
        }
        if curve::header(heap, value).is_some() {
            return curve::connect(heap, value, name, field);
        }
        if random::recognizes(heap, value) {
            return random::connect(heap, value, name, field);
        }
        if stage.id(heap, value).is_err() {
            return self
                .activities
                .borrow_mut()
                .resource_connect(heap, &stage, value, name, field);
        }
        let id = stage.id(heap, value)?;
        if name == "children" {
            heap.sequence_len(field)?;
            heap.set_host_payload(value, node_payload::CHILDREN, field)?;
            return Ok(());
        }
        if let Some(name) = name.strip_prefix("binding.") {
            let field_index = stage.handles[&id]
                .shape
                .names()
                .position(|n| n == name)
                .ok_or(TypedDataError::Contract("unknown bound scene property"))?
                as u32;
            return connections::connect_binding(heap, value, field_index, field);
        }
        let index = stage.handles[&id]
            .shape
            .names()
            .position(|n| n == name)
            .ok_or(TypedDataError::Contract("unknown scene resource property"))?;
        let fields = heap.host_fields(value)?;
        let key = heap.table_entry(fields, index as u32)?.0;
        heap.table_store(fields, index as u32, key, field)
            .map_err(|error| TypedDataError::Field {
                path: format!("{}.{name}", saved_kind(stage.handles[&id].shape).unwrap()),
                reason: error.to_string(),
            })?;
        Ok(())
    }
    fn finish(
        &self,
        heap: &mut Heap,
        value: Value,
        cursor: &mut u32,
    ) -> Result<bool, TypedDataError> {
        let mut stage = self.stage.borrow_mut();
        let stage = &mut **stage;
        if !connections::finish_step(heap, stage)? {
            return Ok(false);
        }
        if super::super::dialogue::character_resource_header(heap, value).is_some() {
            super::super::dialogue::finish_character_resource(heap, value)?;
            return Ok(true);
        }
        if super::super::rich_text::resource_header(heap, value).is_some() {
            super::super::rich_text::finish_resource(heap, value)?;
            return Ok(true);
        }
        if super::super::media::is_media(heap, value) || super::super::media::is_cue(heap, value) {
            return self
                .media
                .as_ref()
                .ok_or(TypedDataError::Contract("media restore adapter is missing"))?
                .borrow_mut()
                .resource_finish(heap, value);
        }
        if super::super::dialogue::speech_resource_header(heap, value).is_some() {
            super::super::dialogue::finish_speech_resource(heap, value)?;
            return Ok(true);
        }
        if curve::header(heap, value).is_some() {
            return Ok(aside_std::validate_curve_resource_step(
                heap, value, cursor,
            )?);
        }
        if random::recognizes(heap, value) {
            return Ok(true);
        }
        if stage.id(heap, value).is_err() {
            return self
                .activities
                .borrow_mut()
                .resource_finish(heap, stage, self.owner, value, cursor);
        }
        let id = stage.id(heap, value)?;
        if *cursor == 0 {
            let shape = stage.handles[&id].shape;
            let fields = heap.host_fields(value)?;
            let ((mut kind, warp_source), input) = if shape == shape::Shape::Input {
                let (kind, declaration) = input::prepare(heap, fields)?;
                (
                    (kind, None),
                    Some(input::initialize(heap, value, fields, declaration)?),
                )
            } else {
                (
                    shape.project(heap, fields, None, self.limit, &stage.projection_pool)?,
                    None,
                )
            };
            controls::project_group(heap, value, &mut kind)?;
            text_input::project(heap, value, &mut kind)?;
            let (props, properties) = read_props(
                heap,
                fields,
                shape.prefix(),
                Value::NULL,
                self.limit,
                property_values::PropertyContext {
                    previous: None,
                    appearance_origin: None,
                    effects: &stage.effect_products,
                    effect_projection: &mut stage.effect_projection,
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
            let binding = stage.handles.get_mut(&id).unwrap();
            binding.input = input;
            binding.properties = properties;
            binding.radio_option = (shape == shape::Shape::Radio)
                .then(|| {
                    heap.table_entry(fields, controls::RadioField::Option.index() as u32)
                        .map(|(_, v)| v)
                })
                .transpose()?;
            binding.image_skin = image_skin::binding(heap, shape, fields)?;
            binding.warp_source = warp_source;
            binding.text_source = if binding.image_skin.is_none()
                && matches!(
                    shape,
                    shape::Shape::Text
                        | shape::Shape::TextInput
                        | shape::Shape::TextArea
                        | shape::Shape::Image
                        | shape::Shape::Video
                ) {
                Some(heap.handle(heap.table_entry(fields, 0)?.1)?)
            } else {
                None
            };
            binding.text_listening = shape == shape::Shape::Text
                && heap.table_entry(fields, 1)?.1.tag() != ValueTag::Null;
            stage
                .scene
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
        let child_id = stage.id(heap, child)?;
        stage
            .scene
            .add(id, child_id, index as usize)
            .map_err(AdapterError::from)?;
        heap.set_host_payload(child, node_payload::PARENT, value)?;
        *cursor += 1;
        Ok(false)
    }
}
impl StageBinding {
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
            .names()
            .position(|p| p == name)
            .map(|p| p as u32)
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
        self.types.mark(heap, value, type_name)?;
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
                text_source: None,
                image_skin: None,
                warp_source: None,
                text_listening: false,
                radio_option: None,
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
