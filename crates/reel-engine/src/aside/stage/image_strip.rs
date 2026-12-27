//! Fixed image ordering and geometry do not require opening any page.
use super::*;
use reel_ui::{kurbo::Axis, stage::ImageStrip};
use aside_host::source::{nullable, number as numeric};

#[derive(aside_host::Properties)]
pub(in crate::aside) enum StripField {
    /// Nonempty asset paths in display order. The strip takes a snapshot at construction.
    #[aside(name="sources",ty=Array,readonly)]
    Sources,
    /// Stack pages top to bottom ("vertical") or left to right ("horizontal").
    #[aside(name="axis",ty=String,default="vertical",readonly)]
    Axis,
    /// Length of each full page along the axis in initial canvas units. The last
    /// page fills the remainder. Omit this to divide the strip into equal parts.
    #[aside(name="page_size",ty=Any,doc_type=nullable(numeric()),default=null,readonly)]
    PageSize,
}

pub(super) fn kind(
    heap: &Heap,
    fields: Value,
    origin: Option<Arc<str>>,
) -> Result<NodeKind, AdapterError> {
    let fields = heap.dict_read(fields)?;
    let get = |field: StripField| fields.value(field.index() as u32);
    let input = get(StripField::Sources)?;
    let info = heap.info(input)?;
    if info.kind != ObjectKind::Array || info.len == 0 {
        return Err(AdapterError::Input(
            "image_strip expects a nonempty array of asset paths",
        ));
    }
    let count = info.len;
    let axis = match scroll::axis(heap, get(StripField::Axis)?)? {
        reel_ui::widgets::ScrollAxis::Vertical => Axis::Vertical,
        reel_ui::widgets::ScrollAxis::Horizontal => Axis::Horizontal,
        _ => {
            return Err(AdapterError::Input(
                "image_strip axis must be vertical or horizontal",
            ));
        }
    };
    let extent = |field: NodeProperty| {
        let value = fields.value((StripField::PROPERTIES.len() + field.index()) as u32)?;
        heap.as_number(value)
            .filter(|v| v.is_finite() && *v > 0.)
            .ok_or(AdapterError::Input(
                "image_strip requires a positive width and height",
            ))
    };
    let width = extent(NodeProperty::Width)?;
    let height = extent(NodeProperty::Height)?;
    let page = get(StripField::PageSize)?;
    let step = if page.tag() == ValueTag::Null {
        1. / f64::from(count)
    } else {
        let length = if axis == Axis::Horizontal {
            width
        } else {
            height
        };
        let size = number(heap, page)?;
        if size * f64::from(count - 1) >= length || size * f64::from(count) < length {
            return Err(AdapterError::Input(
                "image_strip page_size must cover the strip with a nonempty final page",
            ));
        }
        if count == 1 { 1. } else { size / length }
    };
    let mut sources = Vec::with_capacity(count as usize);
    for i in 0..count {
        let name = text::read_string(heap, heap.sequence_get(input, i)?)?;
        if name.is_empty() {
            return Err(AdapterError::Input(
                "image_strip asset path cannot be empty",
            ));
        }
        sources.push(name);
    }
    Ok(NodeKind::ImageStrip(Arc::new(ImageStrip {
        sources: sources.into(),
        axis,
        step,
        origin,
    })))
}
