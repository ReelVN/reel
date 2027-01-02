//! Author property decoding and validation.
use super::*;
use crate::aside::effects;
use reel_ui::{
    core::TextFit,
    frame::BlendMode,
    peniko::{Compose, Mix},
};

pub(in crate::aside) fn read_source(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::stage::ImageSource, AdapterError> {
    let info = heap.info(value)?;
    if info.kind == ObjectKind::Bytes {
        let length = info.len;
        if length == 0 {
            return Err(AdapterError::Input("image source must not be empty"));
        }
        let mut bytes = Vec::with_capacity(length as usize);
        while bytes.len() < length as usize {
            bytes.extend_from_slice(heap.byte_segment(value, bytes.len() as u32)?);
        }
        return Ok(reel_ui::stage::ImageSource::encoded(bytes));
    }
    let source = text::read_string(heap, value)?;
    if source.is_empty() {
        return Err(AdapterError::Input("image source must not be empty"));
    }
    Ok(source.into())
}

text::word_options! {
    FIT_CHOICES, fit_word, fn fit -> reel_ui::properties::ObjectFit {
        b"contain" => reel_ui::properties::ObjectFit::Contain,
        b"cover" => reel_ui::properties::ObjectFit::Cover,
        b"stretch" => reel_ui::properties::ObjectFit::Stretch,
    }
}
text::word_options! {
    SAMPLING_CHOICES, sampling_word, fn sampling -> reel_ui::peniko::ImageQuality {
        b"nearest" => reel_ui::peniko::ImageQuality::Low,
        b"linear" => reel_ui::peniko::ImageQuality::Medium,
    }
}
text::word_options! {
    ALPHA_LAYOUT_CHOICES, alpha_layout_word, fn alpha_layout -> reel_ui::frame::ImageAlphaLayout {
        b"native" => reel_ui::frame::ImageAlphaLayout::Native,
        b"top_bottom" => reel_ui::frame::ImageAlphaLayout::TopBottom,
    }
}

pub(in crate::aside) fn read_fit(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::properties::ObjectFit, AdapterError> {
    text::enum_input(
        fit(heap, value),
        "image fit requires contain, cover or stretch",
    )
}

pub(in crate::aside) fn read_sampling(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::peniko::ImageQuality, AdapterError> {
    text::enum_input(sampling(heap, value), "sampling must be nearest or linear")
}

pub(in crate::aside) fn read_alpha_layout(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::frame::ImageAlphaLayout, AdapterError> {
    text::enum_input(
        alpha_layout(heap, value),
        "alpha_layout must be native or top_bottom",
    )
}

pub(in crate::aside) fn read_source_rect(
    heap: &Heap,
    value: Value,
) -> Result<Option<reel_ui::kurbo::Rect>, AdapterError> {
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    let invalid = || {
        AdapterError::Input("source_rect needs null or positive (x, y, w, h) tuple")
    };
    let info = heap.info(value)?;
    if info.kind != ObjectKind::Tuple || info.len != 4 {
        return Err(invalid());
    }
    let mut values = [0.; 4];
    for (index, output) in values.iter_mut().enumerate() {
        let value = heap.sequence_get(value, index as u32)?;
        *output = heap.as_number(value).ok_or_else(invalid)?;
        if !(*output as f32).is_finite() {
            return Err(invalid());
        }
    }
    let [x, y, width, height] = values;
    let rect = reel_ui::kurbo::Rect::new(x, y, x + width, y + height);
    if width <= 0. || height <= 0. || !valid_source_rect(rect) {
        return Err(invalid());
    }
    Ok(Some(rect))
}

pub(in crate::aside) fn valid_source_rect(rect: reel_ui::kurbo::Rect) -> bool {
    (rect.width() as f32) > 0.
        && (rect.height() as f32) > 0.
        && [
            rect.x0,
            rect.y0,
            rect.x1,
            rect.y1,
            rect.width(),
            rect.height(),
        ]
        .iter()
        .all(|n| (*n as f32).is_finite())
}

pub(super) fn read_image_corners(
    heap: &Heap,
    value: Value,
) -> Result<Option<[reel_ui::kurbo::Point; 4]>, AdapterError> {
    use reel_ui::kurbo::Point;
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    let invalid =
        || AdapterError::Input("image corners need four finite (x, y) points");
    let info = heap.info(value)?;
    if info.kind != ObjectKind::Tuple || info.len != 4 {
        return Err(invalid());
    }
    let mut corners = [Point::ORIGIN; 4];
    for (index, corner) in corners.iter_mut().enumerate() {
        let pair = heap.sequence_get(value, index as u32)?;
        let info = heap.info(pair)?;
        if info.kind != ObjectKind::Tuple || info.len != 2 {
            return Err(invalid());
        }
        let component = |index| {
            let value = heap.sequence_get(pair, index)?;
            heap.as_number(value)
                .filter(|number| (*number as f32).is_finite())
                .ok_or_else(invalid)
        };
        *corner = Point::new(component(0)?, component(1)?);
    }
    let turns: [f64; 4] = std::array::from_fn(|i| {
        let a = corners[(i + 1) % 4] - corners[i];
        let b = corners[(i + 2) % 4] - corners[(i + 1) % 4];
        a.cross(b)
    });
    if turns.iter().any(|&turn| turn < 0.) && turns.iter().any(|&turn| turn > 0.) {
        return Err(invalid());
    }
    Ok(Some(corners))
}

pub(super) fn image_corners(
    heap: &Heap,
    value: Value,
    slice: Option<reel_ui::kurbo::Insets>,
    repeat: [bool; 2],
    previous: Option<&std::sync::Arc<[reel_ui::kurbo::Point; 4]>>,
) -> Result<Option<std::sync::Arc<[reel_ui::kurbo::Point; 4]>>, AdapterError> {
    let corners = read_image_corners(heap, value)?;
    if corners.is_some() && (slice.is_some() || repeat != [false; 2]) {
        return Err(AdapterError::Input(
            "image corners require ordinary image fit",
        ));
    }
    Ok(corners.map(|points| {
        previous
            .filter(|old| old.as_ref() == &points)
            .cloned()
            .unwrap_or_else(|| std::sync::Arc::new(points))
    }))
}

pub(in crate::aside) fn read_slice(
    heap: &Heap,
    value: Value,
) -> Result<Option<reel_ui::kurbo::Insets>, AdapterError> {
    use reel_ui::kurbo::Insets;
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    if matches!(value.tag(), ValueTag::Int | ValueTag::Float) {
        let border = nonnegative(heap, value)?;
        return Ok(Some(Insets::uniform(border)));
    }
    if heap.info(value)?.kind != ObjectKind::Tuple || heap.sequence_len(value)? != 4 {
        return Err(AdapterError::Input(
            "slice needs null, nonnegative number, or 4-tuple",
        ));
    }
    Ok(Some(Insets::new(
        nonnegative(heap, heap.sequence_get(value, 0)?)?,
        nonnegative(heap, heap.sequence_get(value, 1)?)?,
        nonnegative(heap, heap.sequence_get(value, 2)?)?,
        nonnegative(heap, heap.sequence_get(value, 3)?)?,
    )))
}

text::word_options! {
    REPEAT_CHOICES, repeat_word, fn repeat -> [bool; 2] {
        b"none" => [false, false],
        b"x" => [true, false],
        b"y" => [false, true],
        b"both" => [true, true],
    }
}
/// Mask samplers encode the same image axes in the two low bits.
pub(in crate::aside) fn mask_repeat(word: &str) -> Option<u8> {
    let [x, y] = repeat_word(word.as_bytes())?;
    Some(u8::from(x) | (u8::from(y) << 1))
}

pub(in crate::aside) fn read_repeat(heap: &Heap, value: Value) -> Result<[bool; 2], AdapterError> {
    text::enum_input(
        repeat(heap, value),
        "image repeat requires none, x, y or both",
    )
}

pub(in crate::aside) fn read_image_repeat(
    heap: &Heap,
    value: Value,
    slice: Value,
) -> Result<[bool; 2], AdapterError> {
    let repeat = read_repeat(heap, value)?;
    if repeat != [false; 2] && slice.tag() != ValueTag::Null {
        return Err(AdapterError::Input(
            "image repeat and slice are mutually exclusive",
        ));
    }
    Ok(repeat)
}

pub(in crate::aside) fn positive(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = nonnegative(heap, value)?;
    if value == 0. {
        return Err(AdapterError::Input("image tile_scale must be positive"));
    }
    Ok(value)
}

pub(in crate::aside) fn read_corner_colors(
    heap: &Heap,
    value: Value,
) -> Result<Option<[reel_ui::peniko::Color; 4]>, AdapterError> {
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    if heap.info(value)?.kind != ObjectKind::Tuple || heap.sequence_len(value)? != 4 {
        return Err(AdapterError::Input(
            "corner_colors needs null or 4-tuple of hex colors",
        ));
    }
    let mut colors = [reel_ui::peniko::Color::WHITE; 4];
    for (index, output) in colors.iter_mut().enumerate() {
        let [r, g, b, a] = color(heap, heap.sequence_get(value, index as u32)?)?;
        *output = reel_ui::peniko::Color::from_rgba8(r, g, b, a);
    }
    Ok(Some(colors))
}

pub(in crate::aside) fn drawing_component(
    heap: &Heap,
    value: Value,
    nonnegative: bool,
) -> Result<f32, AdapterError> {
    let value = heap.as_number(value).ok_or(AdapterError::Input(
        "image color adjustment requires numbers",
    ))?;
    let component = value as f32;
    if !component.is_finite() || nonnegative && value < 0. {
        return Err(AdapterError::Input(
            "color adjustment needs finite float32 values",
        ));
    }
    Ok(component)
}

pub(in crate::aside) fn drawing_rgb(
    heap: &Heap,
    value: Value,
    nonnegative: bool,
) -> Result<[f32; 3], AdapterError> {
    if matches!(value.tag(), ValueTag::Int | ValueTag::Float) {
        return Ok([drawing_component(heap, value, nonnegative)?; 3]);
    }
    if heap.info(value)?.kind != ObjectKind::Tuple || heap.sequence_len(value)? != 3 {
        return Err(AdapterError::Input(
            "color adjustment needs a number or (r, g, b) tuple",
        ));
    }
    let mut rgb = [0.; 3];
    for (index, component) in rgb.iter_mut().enumerate() {
        *component = drawing_component(heap, heap.sequence_get(value, index as u32)?, nonnegative)?;
    }
    Ok(rgb)
}

pub(in crate::aside) fn button_kind(
    heap: &Heap,
    label: Value,
    callback: Value,
    focus_on_pointer: Value,
    focusable: Value,
) -> Result<NodeKind, AdapterError> {
    validate_callback(heap, callback)?;
    Ok(NodeKind::Button {
        label: if label.tag() == ValueTag::Null {
            None
        } else {
            Some(text::read_string(heap, label)?)
        },
        listening: callback.tag() != ValueTag::Null,
        focus_on_pointer: focus_on_pointer
            .as_bool()
            .ok_or(AdapterError::Input("focus_on_pointer must be boolean"))?,
        focusable: focusable
            .as_bool()
            .ok_or(AdapterError::Input("focusable must be boolean"))?,
    })
}

pub(super) fn validate_label(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null
        || heap.accepts_builtin(aside_vm::bytecode::BuiltinType::String, value)?
    {
        Ok(())
    } else {
        Err(HeapError::PropertyInput("label must be null or string"))
    }
}

pub(in crate::aside) fn validate_callback(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null
        || heap.accepts_builtin(aside_vm::bytecode::BuiltinType::Closure, value)?
    {
        Ok(())
    } else {
        Err(HeapError::PropertyInput("callback must be null or closure"))
    }
}

pub(in crate::aside) fn number(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = heap
        .as_number(value)
        .ok_or(AdapterError::Input("node property requires a number"))?;
    if !value.is_finite() {
        return Err(AdapterError::Input("node geometry must be finite"));
    }
    Ok(value)
}
pub(in crate::aside) fn nonnegative(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = number(heap, value)?;
    if value < 0. {
        return Err(AdapterError::Input("node size must be nonnegative"));
    }
    Ok(value)
}
pub(in crate::aside) fn dimension(heap: &Heap, value: Value) -> Result<Option<f64>, AdapterError> {
    if value.tag() == ValueTag::Null {
        Ok(None)
    } else {
        nonnegative(heap, value).map(Some)
    }
}
pub(in crate::aside) fn opacity(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = number(heap, value)?;
    if !(0. ..=1.).contains(&value) {
        return Err(AdapterError::Input("opacity must be between zero and one"));
    }
    Ok(value)
}
pub(in crate::aside) fn boolean(value: Value) -> Result<bool, AdapterError> {
    value
        .as_bool()
        .ok_or(AdapterError::Input("node property requires bool"))
}
pub(in crate::aside) fn color(heap: &Heap, value: Value) -> Result<[u8; 4], AdapterError> {
    let info = heap.info(value)?;
    if info.kind != ObjectKind::String || !matches!(info.len, 7 | 9) {
        return Err(AdapterError::Input("color requires #rrggbb or #rrggbbaa"));
    }
    let mut bytes = [0; 9];
    text::read_fixed_bytes(heap, value, &mut bytes[..info.len as usize])?;
    if bytes[0] != b'#' {
        return Err(AdapterError::Input("color requires #rrggbb or #rrggbbaa"));
    }
    let mut result = [255; 4];
    for (channel, pair) in result
        .iter_mut()
        .zip(bytes[1..info.len as usize].as_chunks::<2>().0.iter())
    {
        let hex = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(AdapterError::Input("color requires hexadecimal channels")),
        };
        *channel = hex(pair[0])? * 16 + hex(pair[1])?;
    }
    Ok(result)
}
pub(super) fn validate_text_source(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(super::super::rich_text::source(heap, value))
}
pub(in crate::aside) fn validate_layout_property(
    heap: &Heap,
    index: u32,
    value: Value,
) -> Result<(), HeapError> {
    if index as usize >= NodeProperty::PROPERTIES.len() {
        return if (index as usize)
            < NodeProperty::PROPERTIES.len() + interaction::Field::NAMES.len()
            && value.as_bool().is_some()
        {
            Ok(())
        } else {
            Err(HeapError::TypeMismatch)
        };
    }
    NodeProperty::validate(heap, index, value)
}
pub(in crate::aside) fn validation<T>(result: Result<T, AdapterError>) -> Result<(), HeapError> {
    result.map(|_| ()).map_err(|error| match error {
        AdapterError::Input(message) => HeapError::PropertyInput(message),
        AdapterError::Heap(error) => error,
        _ => HeapError::TypeMismatch,
    })
}
pub(in crate::aside) fn validate_number(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(number(heap, value))
}
pub(in crate::aside) fn validate_dimension(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(dimension(heap, value))
}
pub(in crate::aside) fn invert(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = number(heap, value)?;
    if !(0. ..=1.).contains(&value) {
        return Err(AdapterError::Input("invert must be between zero and one"));
    }
    Ok(value)
}
pub(in crate::aside) fn validate_invert(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(invert(heap, value))
}
text::word_options! {
    BLEND_CHOICES, blend_word, pub(in crate::aside) fn blend -> BlendMode {
        b"normal" => BlendMode::default(),
        b"add" => reel_ui::peniko::BlendMode::new(Mix::Normal, Compose::PlusLighter).into(),
        b"subtract" => BlendMode::Subtract,
        b"multiply" => Mix::Multiply.into(),
        b"screen" => Mix::Screen.into(),
        b"overlay" => Mix::Overlay.into(),
        b"hard_light" => Mix::HardLight.into(),
        b"color_dodge" => Mix::ColorDodge.into(),
        b"lighten" => Mix::Lighten.into(),
        b"difference" => Mix::Difference.into(),
        b"soft_light" => Mix::SoftLight.into(),
        b"linear_burn" => BlendMode::LinearBurn,
    }
}
pub(in crate::aside) fn validate_blend(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        blend(heap, value),
        "blend must be a valid blend mode",
    ))
}
pub(in crate::aside) fn validate_opacity(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(opacity(heap, value))
}
pub(in crate::aside) fn mask_progress(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = number(heap, value)?;
    if !(0. ..=1.).contains(&value) {
        return Err(AdapterError::Input(
            "mask_progress must be between zero and one",
        ));
    }
    Ok(value)
}
pub(in crate::aside) fn mask_offset(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let value = number(heap, value)?;
    if !(value as f32).is_finite() {
        return Err(AdapterError::Input(
            "mask offset must be representable as finite f32",
        ));
    }
    Ok(value)
}
pub(in crate::aside) fn validate_mask_offset(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(mask_offset(heap, value))
}
pub(in crate::aside) fn validate_mask_progress(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(mask_progress(heap, value))
}
pub(in crate::aside) fn validate_mask(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null || effects::mask_effect(heap, value)? {
        return Ok(());
    }
    validate_fixed_mask(heap, value)
}

fn validate_fixed_mask(heap: &Heap, value: Value) -> Result<(), HeapError> {
    let info = heap.info(value)?;
    if info.kind == ObjectKind::String && info.len != 0 {
        Ok(())
    } else {
        super::super::masks::validate(heap, value)
    }
}
pub(in crate::aside) fn font_weight(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let weight = number(heap, value)?;
    if (1. ..=1000.).contains(&weight) {
        Ok(weight)
    } else {
        Err(AdapterError::Input(
            "font_weight must be between 1 and 1000",
        ))
    }
}
pub(in crate::aside) fn validate_font_weight(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(font_weight(heap, value))
}
pub(in crate::aside) fn validate_effect_resolution_scale(
    heap: &Heap,
    value: Value,
) -> Result<(), HeapError> {
    validation(effect_resolution_scale(heap, value).map(|_| ()))
}
fn effect_resolution_scale(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let scale = number(heap, value)?;
    if scale > 0. && scale <= 1. {
        Ok(scale)
    } else {
        Err(AdapterError::Input(
            "effect_resolution_scale must be in (0, 1]",
        ))
    }
}
pub(in crate::aside) fn text_spacing(heap: &Heap, value: Value) -> Result<f64, AdapterError> {
    let spacing = number(heap, value)?;
    if (spacing as f32).is_finite() {
        Ok(spacing)
    } else {
        Err(AdapterError::Input(
            "text spacing must be representable as finite f32",
        ))
    }
}
pub(in crate::aside) fn validate_text_spacing(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text_spacing(heap, value))
}
pub(super) fn validate_positive(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(positive(heap, value))
}
pub(in crate::aside) fn validate_nonnegative(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(nonnegative(heap, value))
}
pub(in crate::aside) fn read_padding(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::stage::EdgeInsets, AdapterError> {
    use reel_ui::stage::EdgeInsets;
    if matches!(value.tag(), ValueTag::Int | ValueTag::Float) {
        return Ok(EdgeInsets::all(nonnegative(heap, value)?));
    }
    let invalid = || AdapterError::Input("padding needs number, (v, h) or (t, r, b, l) tuple");
    let info = heap.info(value)?;
    if info.kind != ObjectKind::Tuple {
        return Err(invalid());
    }
    match info.len {
        2 => Ok(EdgeInsets::vh(
            nonnegative(heap, heap.sequence_get(value, 0)?)?,
            nonnegative(heap, heap.sequence_get(value, 1)?)?,
        )),
        4 => Ok(EdgeInsets::new(
            nonnegative(heap, heap.sequence_get(value, 0)?)?,
            nonnegative(heap, heap.sequence_get(value, 1)?)?,
            nonnegative(heap, heap.sequence_get(value, 2)?)?,
            nonnegative(heap, heap.sequence_get(value, 3)?)?,
        )),
        _ => Err(invalid()),
    }
}
pub(in crate::aside) fn validate_padding(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(read_padding(heap, value))
}
pub(in crate::aside) fn validate_color(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(color(heap, value))
}
pub(in crate::aside) fn validate_background(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null {
        Ok(())
    } else if super::super::gradients::is_gradient(heap, value)? {
        super::super::gradients::validate_background(heap, value)
    } else {
        validate_color(heap, value)
    }
}
pub(in crate::aside) fn validate_text_props(
    kind: &NodeKind,
    props: &NodeProps,
) -> Result<(), AdapterError> {
    if matches!(kind, NodeKind::TextInput { .. }) && props.text_gradient.is_some() {
        return Err(AdapterError::Input(
            "text_gradient for editable text must be null",
        ));
    }
    if matches!(kind, NodeKind::TextInput { .. }) && props.writing_mode.is_vertical() {
        return Err(AdapterError::Input(
            "writing_mode for editable text must be horizontal_tb",
        ));
    }
    let source = match kind {
        NodeKind::Text(text) => Some(text.as_ref()),
        NodeKind::Button { label, .. }
        | NodeKind::Toggle { label, .. }
        | NodeKind::Radio { label, .. } => label.as_deref(),
        _ => None,
    };
    if source.is_some_and(|text| {
        props.reveal_fade_from < text.len() && !text.is_char_boundary(props.reveal_fade_from)
    }) {
        return Err(AdapterError::Input(
            "reveal_fade_from must be a UTF-8 byte boundary",
        ));
    }
    if let Some(text) = source {
        super::text_fades::validate_text(text, &props.reveal_fades)?;
    } else if !props.reveal_fades.is_empty() {
        return Err(AdapterError::Input(
            "reveal_fades applies to text and control captions",
        ));
    }
    Ok(())
}

pub(in crate::aside) fn validate_optional_number(
    heap: &Heap,
    value: Value,
) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null {
        Ok(())
    } else {
        validate_number(heap, value)
    }
}
pub(in crate::aside) fn validate_byte_index(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if heap
        .as_int(value)
        .is_some_and(|n| usize::try_from(n).is_ok())
    {
        Ok(())
    } else {
        Err(HeapError::PropertyInput(
            "byte index must be a nonnegative integer",
        ))
    }
}
pub(in crate::aside) fn validate_reveal(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null
        || heap
            .as_int(value)
            .is_some_and(|n| usize::try_from(n).is_ok())
    {
        Ok(())
    } else {
        Err(HeapError::PropertyInput(
            "reveal must be null or a nonnegative integer",
        ))
    }
}

text::word_options! {
    WRITING_MODE_CHOICES, writing_mode_word, pub(in crate::aside) fn writing_mode -> reel_ui::WritingMode {
        b"horizontal_tb" => reel_ui::WritingMode::HorizontalTb,
        b"vertical_rl" => reel_ui::WritingMode::VerticalRl,
        b"vertical_lr" => reel_ui::WritingMode::VerticalLr,
    }
}
pub(in crate::aside) fn validate_writing_mode(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        writing_mode(heap, value),
        "writing_mode must be horizontal_tb, vertical_rl or vertical_lr",
    ))
}

text::word_options! {
    TEXT_ALIGN_CHOICES, text_align_word, pub(in crate::aside) fn text_align -> reel_ui::TextAlign {
        b"start" => reel_ui::TextAlign::Start,
        b"end" => reel_ui::TextAlign::End,
        b"left" => reel_ui::TextAlign::Left,
        b"right" => reel_ui::TextAlign::Right,
        b"center" => reel_ui::TextAlign::Center,
        b"justify" => reel_ui::TextAlign::Justify,
    }
}
pub(in crate::aside) fn validate_text_align(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        text_align(heap, value),
        "text_align must be start, end, left, right, center or justify",
    ))
}
// Only the two shrinking modes need to read min_font_size from the stage.
type ShrinkMode = fn(f32) -> TextFit;
text::word_options! {
    TEXT_FIT_CHOICES, text_fit_word, fn text_fit -> Option<ShrinkMode> {
        b"none" => None,
        b"shrink" => Some(|min_font_size| TextFit::Shrink { min_font_size }),
        b"wrap_shrink" => Some(|min_font_size| TextFit::WrapShrink { min_font_size }),
    }
}
pub(in crate::aside) fn validate_text_fit(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        text_fit(heap, value),
        "text_fit must be none, shrink or wrap_shrink",
    ))
}
text::word_options! {
    POINTER_EVENTS_CHOICES, pointer_events_word, pub(in crate::aside) fn pointer_events -> reel_ui::stage::PointerEvents {
        b"auto" => reel_ui::stage::PointerEvents::Auto,
        b"none" => reel_ui::stage::PointerEvents::None,
    }
}
pub(in crate::aside) fn validate_pointer_events(
    heap: &Heap,
    value: Value,
) -> Result<(), HeapError> {
    validation(text::enum_input(
        pointer_events(heap, value),
        "pointer_events must be auto or none",
    ))
}
text::word_options! {
    STRETCH_CHOICES, stretch_word, pub(in crate::aside) fn stretch -> reel_ui::stage::Stretch {
        b"none" => reel_ui::stage::Stretch::None,
        b"x" => reel_ui::stage::Stretch::X,
        b"y" => reel_ui::stage::Stretch::Y,
        b"both" => reel_ui::stage::Stretch::Both,
    }
}
pub(in crate::aside) fn validate_stretch(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation(text::enum_input(
        stretch(heap, value),
        "stretch must be none, x, y or both",
    ))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum MaskSource {
    Fixed(RootHandle),
    Effect(effects::InstanceKey),
}

/// Dependencies observed while decoding the node's effective properties.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct PropertyState {
    mask: Option<MaskSource>,
    appearance: bool,
    active_paint: u128,
    listens: bool,
    effect: Option<effects::InstanceKey>,
    pub interaction_listening: bool,
}

impl PropertyState {
    pub(super) fn effects(self) -> [Option<effects::InstanceKey>; 2] {
        let mask = match self.mask {
            Some(MaskSource::Effect(key)) => Some(key),
            _ => None,
        };
        [self.effect, mask]
    }

    pub(super) fn effect_handles(self) -> [Option<RootHandle>; 2] {
        self.effects().map(|key| key.map(|(handle, _)| handle))
    }
}

pub(super) struct PropertyContext<'a> {
    pub previous: Option<(&'a NodeProps, PropertyState)>,
    pub dirty: u128,
    pub appearance_origin: Option<Arc<str>>,
    pub effects: &'a crate::aside::source::EffectProducts,
    pub effect_projection: &'a mut crate::aside::effects::ProjectionCache,
}

pub(super) fn read_props(
    heap: &Heap,
    fields: Value,
    offset: usize,
    selected: Value,
    context: PropertyContext<'_>,
) -> Result<(NodeProps, PropertyState), AdapterError> {
    use NodeProperty as P;
    let PropertyContext {
        previous,
        mut dirty,
        appearance_origin,
        effects,
        effect_projection,
    } = context;
    let (mut props, mut state) = match previous {
        Some((props, state)) => (props.clone(), state),
        None => (
            NodeProps {
                appearance_origin,
                ..Default::default()
            },
            PropertyState::default(),
        ),
    };
    let refresh_appearance = dirty & P::Appearance.bit() != 0
        || state.appearance && dirty & (P::INTERACTION | P::Enabled.bit()) != 0;
    dirty &= P::ALL;
    if dirty == 0 && !refresh_appearance {
        return Ok((props, state));
    }
    let appearance = if refresh_appearance || dirty & state.active_paint != 0 {
        let next = interaction_appearance::Selection::new(heap, fields, offset, selected)?;
        if refresh_appearance {
            dirty |= state.active_paint | next.active | P::OnInteraction.bit();
            state.active_paint = next.active;
            state.appearance = next.enabled;
            state.listens = next.listens;
        }
        Some(next)
    } else {
        None
    };

    let dict = heap.dict_read(fields)?;
    let get = |property: P| -> Result<Value, AdapterError> {
        let index = property.index();
        if let Some(value) = overrides::selected_value(heap, selected, index)? {
            return Ok(value);
        }
        Ok(match appearance.as_ref().and_then(|s| s.get(index)) {
            Some(value) => value,
            None => dict.value((offset + index) as u32)?,
        })
    };
    // Appearance is resolved above. Text fit and its minimum form a single UI value.
    dirty &= !P::Appearance.bit();
    if dirty & P::MinFontSize.bit() != 0 {
        dirty = dirty & !P::MinFontSize.bit() | P::TextFit.bit();
    }
    let project_mask = dirty
        & (P::Mask.bit()
            | P::MaskProgress.bit()
            | P::MaskSoftness.bit()
            | P::MaskX.bit()
            | P::MaskY.bit())
        != 0;
    while dirty != 0 {
        let field = P::from_index(dirty.trailing_zeros() as usize).unwrap();
        dirty &= dirty - 1;
        let value = get(field)?;
        match field {
            P::EffectResolutionScale => {
                props.effect_resolution_scale = effect_resolution_scale(heap, value)?
            }
            P::Flex => props.flex = nonnegative(heap, value)?,
            P::X => props.x = number(heap, value)?,
            P::Y => props.y = number(heap, value)?,
            P::Width => props.width = dimension(heap, value)?,
            P::Height => props.height = dimension(heap, value)?,
            P::Stretch => props.stretch = stretch(heap, value)?,
            P::MaxWidth => props.max_width = dimension(heap, value)?,
            P::MaxHeight => props.max_height = dimension(heap, value)?,
            P::AlignX => props.align_x = opacity(heap, value)?,
            P::AlignY => props.align_y = opacity(heap, value)?,
            P::Opacity => props.opacity = opacity(heap, value)?,
            P::Invert => props.invert = invert(heap, value)?,
            P::FeedbackAlpha => props.feedback_alpha = opacity(heap, value)?,
            P::FeedbackPaused => props.feedback_paused = boolean(value)?,
            P::Blend => props.blend = blend(heap, value)?,
            P::Visible => props.visible = boolean(value)?,
            P::CaptureIncluded => props.capture_included = boolean(value)?,
            P::Enabled => props.enabled = boolean(value)?,
            P::Modal => props.modal = boolean(value)?,
            P::Clip => props.clip = boolean(value)?,
            P::Decorated => props.decorated = boolean(value)?,
            P::Reveal => props.reveal = heap.as_int(value).map(|v| v as usize),
            P::RevealFade => {
                props.reveal_fade = if value.tag() == ValueTag::Null {
                    None
                } else {
                    Some(number(heap, value)?)
                }
            }
            P::RevealFadeFrom => props.reveal_fade_from = heap.as_int(value).unwrap() as usize,
            P::RevealFadeStep => props.reveal_fade_step = nonnegative(heap, value)?,
            P::RevealFades => {
                props.reveal_fades = super::text_fades::project(
                    heap,
                    value,
                    previous.map(|(props, _)| &props.reveal_fades),
                )?
            }
            P::Gap => props.gap = nonnegative(heap, value)?,
            P::Padding => props.padding = read_padding(heap, value)?,
            P::FontSize => props.font_size = nonnegative(heap, value)?,
            P::FontWeight => props.font_weight = font_weight(heap, value)?,
            P::LetterSpacing => props.letter_spacing = text_spacing(heap, value)?,
            P::WordSpacing => props.word_spacing = text_spacing(heap, value)?,
            P::Font => props.font = text::read_shared_string(heap, value, &props.font)?,
            P::TextAlign => {
                props.text_align = text::enum_input(
                    text_align(heap, value),
                    "text_align must be start, end, left, right, center or justify",
                )?
            }
            P::WritingMode => {
                props.writing_mode = text::enum_input(
                    writing_mode(heap, value),
                    "writing_mode must be horizontal_tb, vertical_rl or vertical_lr",
                )?
            }
            P::TextWrap => props.text_wrap = boolean(value)?,
            P::LineHeight => props.line_height = nonnegative(heap, value)?,
            P::TextFit => {
                props.text_fit = match text::enum_input(
                    text_fit(heap, value),
                    "text_fit must be none, shrink or wrap_shrink",
                )? {
                    None => TextFit::None,
                    Some(fit) => fit(nonnegative(heap, get(NodeProperty::MinFontSize)?)? as f32),
                }
            }
            P::TextOutline => props.text_outline = nonnegative(heap, value)?,
            P::TextOutlineColor => props.text_outline_color = color(heap, value)?,
            P::TextShadowX => props.text_shadow_x = number(heap, value)?,
            P::TextShadowY => props.text_shadow_y = number(heap, value)?,
            P::TextShadowColor => props.text_shadow_color = color(heap, value)?,
            P::Color => props.color = color(heap, value)?,
            P::TextGradient => props.text_gradient = super::super::gradients::project(heap, value)?,
            P::Background => {
                props.background = if value.tag() == ValueTag::Null {
                    None
                } else if super::super::gradients::is_gradient(heap, value)? {
                    Some(super::super::gradients::project_background(heap, value)?)
                } else {
                    Some(reel_ui::stage::StageBackground::Solid(color(heap, value)?))
                }
            }
            P::BoxShadow => props.box_shadow = super::super::box_shadow::project(heap, value)?,
            P::PointerEvents => {
                props.pointer_events = text::enum_input(
                    pointer_events(heap, value),
                    "pointer_events must be auto or none",
                )?
            }
            P::BorderWidth => props.border_width = nonnegative(heap, value)?,
            P::BorderColor => props.border_color = color(heap, value)?,
            P::CornerRadius => props.corner_radius = nonnegative(heap, value)?,
            P::Rotation => props.rotation = number(heap, value)?,
            P::ScaleX => props.scale_x = number(heap, value)?,
            P::ScaleY => props.scale_y = number(heap, value)?,
            P::AnchorX => props.anchor_x = number(heap, value)?,
            P::AnchorY => props.anchor_y = number(heap, value)?,
            P::MaskProgress => props.mask_progress = mask_progress(heap, value)?,
            P::MaskSoftness => props.mask_softness = nonnegative(heap, value)?,
            P::MaskInvert => props.mask_invert = boolean(value)?,
            P::MaskX => props.mask_x = mask_offset(heap, value)?,
            P::MaskY => props.mask_y = mask_offset(heap, value)?,
            P::OnInteraction => {
                validate_callback(heap, value)?;
                state.interaction_listening = value.tag() != ValueTag::Null || state.listens;
            }
            P::Effect => {
                let source = if value.tag() == ValueTag::Null {
                    None
                } else {
                    effects::validate(heap, value)?;
                    Some(effects::stamp(heap, value)?)
                };
                if source != state.effect {
                    props.effect = source
                        .map(|key| effect_projection.project(heap, key, effects))
                        .transpose()?;
                    state.effect = source;
                }
            }
            P::Mask => {
                let mut mask = None;
                let mut mask_effect = None;
                state.mask = if value.tag() == ValueTag::Null {
                    None
                } else if let Some((props, state)) = previous
                    && let Some(MaskSource::Fixed(handle)) = state.mask
                    && handle == heap.handle(value)?
                {
                    mask = props.mask.clone();
                    state.mask
                } else if effects::mask_effect(heap, value)? {
                    let key = effects::stamp(heap, value)?;
                    let instance = effect_projection.project(heap, key, effects)?;
                    let program = instance.program();
                    if program.nodes()[program.output().0 as usize].ty
                        != reel_ui::stage::effect::EffectType::Float
                    {
                        return Err(AdapterError::Input("mask requires a scalar effect"));
                    }
                    mask_effect = Some(instance);
                    Some(MaskSource::Effect(key))
                } else {
                    validate_fixed_mask(heap, value)?;
                    mask = Some(super::super::masks::project(heap, value)?);
                    Some(MaskSource::Fixed(heap.handle(value)?))
                };
                props.mask = mask;
                props.mask_effect = mask_effect;
            }
            P::MinFontSize | P::Appearance => unreachable!(),
        }
    }
    if project_mask && let Some(mask) = &props.mask {
        let unchanged = previous.and_then(|(prior, _)| {
            prior
                .mask
                .as_ref()
                .filter(|old| Arc::ptr_eq(mask, old))
                .map(|_| prior)
        });
        let prior = unchanged.and_then(|prior| prior.mask_effect.as_ref());
        // A construction that did not match a prepared template stays dynamic;
        // animation changes never repeat the negative structural lookup.
        if unchanged.is_some() && prior.is_none() {
            return Ok((props, state));
        }
        props.mask_effect = effect_projection.project_mask(
            heap,
            mask,
            [
                props.mask_progress as f32,
                props.mask_softness.min(f32::MAX as f64) as f32,
                props.mask_x as f32,
                props.mask_y as f32,
            ],
            effects,
            prior,
        )?;
    }
    Ok((props, state))
}
