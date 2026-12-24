//! Image and video share the same geometry and paint fields. Constructors validate
//! geometry before loading a source. Live updates can reuse an already selected source.
use super::appearance::ImageField;
use super::property_values::{
    drawing_component, drawing_rgb, image_corners, read_alpha_layout, read_corner_colors, read_fit,
    read_image_corners, read_image_repeat, read_repeat, read_sampling, read_slice,
};
use super::*;
use aside_vm::DictRead;
use reel_ui::{
    frame::{ImageColorAdjustment, ImageWarp},
    kurbo::{Insets, Point},
    stage::ImageSource,
};

pub(super) struct Geometry {
    slice: Option<Insets>,
    repeat: [bool; 2],
    corners: Option<Arc<[Point; 4]>>,
    warp: Option<ImageWarp>,
}

impl Geometry {
    pub(super) fn read(
        heap: &Heap,
        fields: &DictRead<'_>,
        pool: &BudgetPool,
        previous_corners: Option<&Arc<[Point; 4]>>,
        previous_warp: Option<(&ImageWarp, &warp::Stamp)>,
    ) -> Result<(Self, Option<warp::Stamp>), AdapterError> {
        let get = |field: ImageField| fields.value(field.index() as u32);
        let borders = get(ImageField::Slice)?;
        let slice = read_slice(heap, borders)?;
        let repeat = read_image_repeat(heap, get(ImageField::Repeat)?, borders)?;
        let corners = image_corners(
            heap,
            get(ImageField::Corners)?,
            slice,
            repeat,
            previous_corners,
        )?;
        let (warp, stamp) = warp::project(
            heap,
            pool,
            get(ImageField::Warp)?,
            get(ImageField::WarpWeight)?,
            slice.is_none() && repeat == [false; 2] && corners.is_none(),
            previous_warp,
        )?;
        Ok((
            Self {
                slice,
                repeat,
                corners,
                warp,
            },
            stamp,
        ))
    }

    pub(super) fn into_kind(
        self,
        heap: &Heap,
        fields: &DictRead<'_>,
        source: ImageSource,
        rect: Value,
        origin: Option<Arc<str>>,
    ) -> Result<NodeKind, AdapterError> {
        let get = |field: ImageField| fields.value(field.index() as u32);
        Ok(NodeKind::Image {
            source,
            fit: read_fit(heap, get(ImageField::Fit)?)?,
            slice: self.slice,
            slice_scale: nonnegative(heap, get(ImageField::SliceScale)?)?,
            repeat: self.repeat,
            tile_scale: positive(heap, get(ImageField::TileScale)?)?,
            corner_colors: read_corner_colors(heap, get(ImageField::CornerColors)?)?,
            corners: self.corners,
            warp: self.warp,
            slice_center: boolean(get(ImageField::SliceCenter)?)?,
            adjustment: ImageColorAdjustment {
                saturation: drawing_component(heap, get(ImageField::Saturation)?, true)?,
                gain: drawing_rgb(heap, get(ImageField::Brightness)?, true)?,
                offset: drawing_rgb(heap, get(ImageField::ColorOffset)?, false)?,
            },
            source_rect: read_source_rect(heap, rect)?,
            alpha_layout: read_alpha_layout(heap, get(ImageField::AlphaLayout)?)?,
            sampling: read_sampling(heap, get(ImageField::Sampling)?)?,
            origin,
        })
    }
}

// Only a live image may reference an image skin. Skin variants and layered
// image entries need a concrete asset.
pub(super) fn validate_asset(heap: &Heap, value: Value) -> Result<(), HeapError> {
    let info = heap.info(value)?;
    if matches!(info.kind, ObjectKind::String | ObjectKind::Bytes) && info.len != 0 {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
}

pub(super) fn validate_fit(heap: &Heap, value: Value) -> Result<(), HeapError> {
    read_fit(heap, value)
        .map(|_| ())
        .map_err(|error| match error {
            AdapterError::Input(message) => HeapError::PropertyInput(message),
            AdapterError::Heap(error) => error,
            _ => HeapError::TypeMismatch,
        })
}

fn check_type<T>(decoded: Result<T, AdapterError>) -> Result<(), HeapError> {
    decoded.map(|_| ()).map_err(|_| HeapError::TypeMismatch)
}

pub(super) fn validate_slice(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_slice(heap, value))
}

pub(super) fn validate_repeat(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_repeat(heap, value))
}

pub(super) fn validate_corner_colors(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_corner_colors(heap, value))
}

pub(super) fn validate_saturation(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(drawing_component(heap, value, true))
}

pub(super) fn validate_brightness(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(drawing_rgb(heap, value, true))
}

pub(super) fn validate_color_offset(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(drawing_rgb(heap, value, false))
}

pub(super) fn validate_source_rect(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_source_rect(heap, value))
}

pub(super) fn validate_alpha_layout(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_alpha_layout(heap, value))
}

pub(super) fn validate_sampling(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_sampling(heap, value))
}

pub(super) fn validate_corners(heap: &Heap, value: Value) -> Result<(), HeapError> {
    check_type(read_image_corners(heap, value))
}

pub(in crate::aside) fn validate_property(
    heap: &Heap,
    index: u32,
    value: Value,
) -> Result<(), HeapError> {
    let prefix = ImageField::PROPERTIES.len() as u32;
    if index < prefix {
        ImageField::validate(heap, index, value)
    } else {
        validate_layout_property(heap, index - prefix, value)
    }
}

pub(super) fn validate_update(
    heap: &aside_vm::PropertyRead<'_>,
    host: Value,
    index: u32,
    value: Value,
) -> Result<(), HeapError> {
    const FIT_FIELDS: [usize; 4] = [
        ImageField::Slice.index(),
        ImageField::Repeat.index(),
        ImageField::Corners.index(),
        ImageField::Warp.index(),
    ];
    validate_property(heap, index, value)?;
    if !FIT_FIELDS.contains(&(index as usize)) {
        return Ok(());
    }
    // Read sibling fields through the complete proposal so a single .with()
    // can switch fitting modes in either argument order.
    let get = |field: ImageField| {
        let field = field.index() as u32;
        if index == field {
            Ok(value)
        } else {
            heap.host_property(PropertyId { host, field })
        }
    };
    if get(ImageField::Warp)?.tag() == ValueTag::Null {
        return Ok(());
    }
    let repeat =
        read_repeat(heap, get(ImageField::Repeat)?).map_err(|_| HeapError::TypeMismatch)?;
    if get(ImageField::Slice)?.tag() != ValueTag::Null
        || get(ImageField::Corners)?.tag() != ValueTag::Null
        || repeat != [false; 2]
    {
        return Err(HeapError::PropertyInput(warp::FIT_MESSAGE));
    }
    Ok(())
}
