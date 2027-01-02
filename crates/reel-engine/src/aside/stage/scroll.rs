//! Authored offsets and measured scroll geometry share the normal property graph.
use super::*;
use reel_ui::{
    kurbo::Vec2,
    stage::NodeScroll,
    widgets::{ScrollAlign, ScrollAxis, ScrollOverscroll},
};
mod reveal;

#[derive(aside_host::Properties)]
pub(in crate::aside) enum ScrollField {
    /// Scroll along `"vertical"`, `"horizontal"`, or `"both"` axes.
    #[aside(name = "axis", ty = String, default = "vertical", validate = validate_axis)]
    Axis,
    /// Boundary behavior: `clamp` keeps direct touch panning bounded; `bounce`
    /// adds a damped edge pull and native return animation. Logical offsets stay
    /// bounded in both modes. Wheel and programmatic positioning remain clamped.
    #[aside(name = "overscroll", ty = String, default = "clamp", validate = validate_overscroll)]
    Overscroll,
    /// Follow new content while the viewport is already at the end.
    #[aside(name = "follow_end", ty = Bool, default = false)]
    FollowEnd,
    /// Place content smaller than the viewport at the `"start"`, `"center"`, or `"end"`.
    #[aside(name = "content_align", ty = String, default = "start", validate = validate_align)]
    ContentAlign,
    /// Logical horizontal offset. Layout feedback preserves an owning activity;
    /// user scrolling or an explicit assignment takes over that activity.
    #[aside(name = "scroll_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    X,
    /// Logical vertical offset. Layout feedback preserves an owning activity;
    /// user scrolling or an explicit assignment takes over that activity.
    #[aside(name = "scroll_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Y,
    /// Vertical spacing between user scroll stops in canvas units.
    #[aside(name = "snap_y", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, readonly, validate = validate_snap)]
    SnapY,
}
pub(super) fn snap(heap: &Heap, value: Value) -> Result<Option<f64>, AdapterError> {
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    let step = number(heap, value)?;
    if step <= 0. {
        return Err(AdapterError::Input("scroll snap_y must be positive"));
    }
    Ok(Some(step))
}
fn validate_snap(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(snap(heap, value))
}
pub(super) const METRICS: [(&str, &str); 6] = [
    (
        "viewport_width",
        "The accepted viewport width in logical pixels.",
    ),
    (
        "viewport_height",
        "The accepted viewport height in logical pixels.",
    ),
    (
        "content_width",
        "The accepted content width in logical pixels.",
    ),
    (
        "content_height",
        "The accepted content height in logical pixels.",
    ),
    (
        "max_scroll_x",
        "The accepted rightmost scroll offset in logical pixels. Zero when horizontal scrolling is unavailable.",
    ),
    (
        "max_scroll_y",
        "The accepted bottom scroll offset in logical pixels. Zero when vertical scrolling is unavailable.",
    ),
];
text::word_options! {
    AXIS_CHOICES, axis_word, pub(super) fn axis -> ScrollAxis {
        b"horizontal" => ScrollAxis::Horizontal,
        b"vertical" => ScrollAxis::Vertical,
        b"both" => ScrollAxis::Both,
    }
}
text::word_options! {
    ALIGN_CHOICES, align_word, fn align -> ScrollAlign {
        b"start" => ScrollAlign::Start,
        b"center" => ScrollAlign::Center,
        b"end" => ScrollAlign::End,
    }
}
fn validate_axis(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        axis(heap, value),
        "scroll axis must be horizontal, vertical or both",
    ))
}
text::word_options! {
    OVERSCROLL_CHOICES, overscroll_word, fn overscroll -> ScrollOverscroll {
        b"clamp" => ScrollOverscroll::Clamp,
        b"bounce" => ScrollOverscroll::Bounce,
    }
}
fn validate_overscroll(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        overscroll(heap, value),
        "overscroll must be clamp or bounce",
    ))
}
fn validate_align(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        align(heap, value),
        "content_align must be start, center or end",
    ))
}
pub(super) fn kind(heap: &Heap, fields: Value) -> Result<NodeKind, AdapterError> {
    let get =
        |field: ScrollField| Ok::<_, HeapError>(heap.dict_entry(fields, field.index() as u32)?.1);
    Ok(NodeKind::Scroll {
        axis: axis(heap, get(ScrollField::Axis)?)?,
        overscroll: overscroll(heap, get(ScrollField::Overscroll)?)?,
        follow_end: boolean(get(ScrollField::FollowEnd)?)?,
        align: align(heap, get(ScrollField::ContentAlign)?)?,
        offset: Vec2::new(
            number(heap, get(ScrollField::X)?)?,
            number(heap, get(ScrollField::Y)?)?,
        ),
        snap_y: snap(heap, get(ScrollField::SnapY)?)?,
    })
}
pub(super) fn validate(heap: &Heap, index: u32, value: Value) -> Result<(), HeapError> {
    let prefix = ScrollField::PROPERTIES.len() as u32;
    let metrics =
        prefix + NodeProperty::PROPERTIES.len() as u32 + interaction::Field::NAMES.len() as u32;
    if index < prefix {
        ScrollField::validate(heap, index, value)
    } else if (metrics..metrics + METRICS.len() as u32).contains(&index) {
        validate_nonnegative(heap, value)
    } else {
        validate_layout_property(heap, index - prefix, value)
    }
}

/// A gesture or explicit position takes control even at the same offset.
/// Layout may correct only the position that was measured.
pub(in crate::aside) enum OffsetWrite {
    TakeOver(PropertyId),
    Correction { property: PropertyId, previous: f64 },
}

impl OffsetWrite {
    fn correction(property: PropertyId, current: f64, requested: f64) -> Option<Self> {
        (current == requested).then_some(Self::Correction {
            property,
            previous: current,
        })
    }

    /// Row remeasurement also yields to any activity controlling the final
    /// source of a bound scroll position.
    pub(in crate::aside) fn for_anchor(
        heap: &Heap,
        property: PropertyId,
        previous: f64,
    ) -> Result<Option<Self>, AdapterError> {
        let current = number(heap, heap.host_property(property)?)?;
        let Some(write) = Self::correction(property, current, previous) else {
            return Ok(None);
        };
        let source = heap.property_source(property)?.0;
        Ok((heap.property_claim(source)?.tag() == ValueTag::Null).then_some(write))
    }

    pub(in crate::aside) fn apply(self, heap: &mut Heap, offset: f64) -> Result<bool, HeapError> {
        let (property, take_over) = match self {
            Self::TakeOver(property) => (property, true),
            Self::Correction { previous, .. } if offset == previous => return Ok(false),
            Self::Correction { property, .. } => (property, false),
        };
        heap.write_host_property(property, Value::float(offset), take_over)?;
        Ok(true)
    }
}

impl StageBinding {
    pub(super) fn initialize_scroll_metrics(
        &mut self,
        heap: &mut Heap,
        host: Value,
        fields: Value,
        first: u32,
    ) -> Result<(), HeapError> {
        for (index, (name, _)) in METRICS.into_iter().enumerate() {
            let key = self.property_key(heap, name)?;
            heap.dict_store(fields, first + index as u32, key, Value::float(0.))?;
        }
        heap.observe_host_properties(host, first, METRICS.len() as u32)?;
        Ok(())
    }
    pub(in crate::aside) fn scroll(
        &mut self,
        heap: &mut Heap,
        event: &NodeScroll,
    ) -> Result<(bool, bool), AdapterError> {
        let Some(binding) = self.handles.get(&event.node) else {
            return Ok((false, false));
        };
        let Some(NodeKind::Scroll { axis, .. }) = self.scene.node(event.node).map(|n| &n.kind)
        else {
            return Ok((false, false));
        };
        let maximum = axis.maximum(event.viewport, event.content);
        let host = heap.import_handle(binding.handle)?;
        let offset_fields = [ScrollField::X.index() as u32, ScrollField::Y.index() as u32];
        let mut changed = false;
        let mut accepted_y = false;
        for ((field, requested), actual) in offset_fields
            .into_iter()
            .zip([event.requested.x, event.requested.y])
            .zip([event.offset.x, event.offset.y])
        {
            let property = PropertyId { host, field };
            let current = number(heap, heap.host_property(property)?)?;
            let write = if event.input {
                OffsetWrite::TakeOver(property)
            } else if let Some(write) = OffsetWrite::correction(property, current, requested) {
                write
            } else {
                continue;
            };
            if field == ScrollField::Y.index() as u32 {
                accepted_y = true;
            }
            changed |= write.apply(heap, actual)?;
        }
        let metrics = binding.interaction_offset + interaction::Field::NAMES.len() as u32;
        for (i, value) in [
            event.viewport.width,
            event.viewport.height,
            event.content.width,
            event.content.height,
            maximum.x,
            maximum.y,
        ]
        .into_iter()
        .enumerate()
        {
            let property = PropertyId {
                host,
                field: metrics + i as u32,
            };
            if number(heap, heap.host_property(property)?)? != value {
                heap.publish_host_property(property, Value::float(value))?;
                changed = true;
            }
        }
        Ok((changed, accepted_y))
    }
}
