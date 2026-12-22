//! Stage node shape identity, projection and live host property validators.
use super::*;
use crate::aside::pages::{PageField, TabField};

// A node stores its own fields first, followed by common layout and interaction
// properties. Nodes with additional state or cross-field rules validate separately.
fn validate_fields<P: PropertySchema>(
    heap: &aside_vm::PropertyRead<'_>,
    host: Value,
    index: u32,
    value: Value,
) -> Result<(), HeapError> {
    let prefix = P::PROPERTIES.len() as u32;
    if index < prefix {
        P::validate_host(heap, host, index, value)
    } else {
        validate_layout_property(heap, index - prefix, value)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::aside) enum Shape {
    Text,
    TextInput,
    Button,
    Slider,
    Switch,
    Checkbox,
    Radio,
    Input,
    Image,
    Video,
    Particles,
    Camera,
    Scroll,
    Row,
    Column,
    Stack,
    VirtualList,
    Cursor,
    TextArea,
    Grid,
    Popup,
    PageStack,
    TabBar,
    ScrollBar,
    ProgressBar,
    Tooltip,
    CameraPlane,
    LayeredImage,
}

pub(in crate::aside) struct Fields {
    names: &'static [&'static str],
    pub properties: &'static [aside_host::Property],
    pub(super) documentation: fn(usize) -> &'static str,
}

impl Fields {
    pub(super) const EMPTY: Self = Self {
        names: &[],
        properties: &[],
        documentation: |_| "",
    };

    pub(super) const fn of<S: PropertySchema>() -> Self {
        Self {
            names: S::NAMES,
            properties: S::PROPERTIES,
            documentation: S::documentation,
        }
    }
}

const TOOLTIP_FIELDS: Fields = Fields {
    names: popup::TOOLTIP_NAMES,
    properties: popup::TOOLTIP_PROPERTIES,
    documentation: popup::PopupField::documentation,
};

impl Shape {
    /// One schema supplies constructor storage, source tooling and logical saves.
    pub(in crate::aside) fn fields(self) -> Fields {
        match self {
            Self::Text => Fields::of::<appearance::TextField>(),
            Self::TextInput | Self::TextArea => Fields::of::<text_input::TextInputField>(),
            Self::Image | Self::Video => Fields::of::<appearance::ImageField>(),
            Self::LayeredImage => Fields {
                names: appearance::ImageField::COLOR_NAMES,
                properties: appearance::ImageField::COLOR_PROPERTIES,
                documentation: |index| {
                    appearance::ImageField::documentation(
                        appearance::ImageField::COLORS.start + index,
                    )
                },
            },
            Self::Particles => Fields::of::<super::super::particles::ParticleField>(),
            Self::Row | Self::Column => Fields::of::<flow::FlowField>(),
            Self::Grid => Fields::of::<flow::GridField>(),
            Self::Stack | Self::Cursor | Self::VirtualList => Fields::EMPTY,
            Self::PageStack => Fields::of::<PageField>(),
            Self::TabBar => Fields::of::<TabField>(),
            Self::Button => Fields::of::<appearance::ButtonField>(),
            Self::Input => Fields::of::<input::InputField>(),
            Self::Slider => Fields::of::<controls::SliderField>(),
            Self::ProgressBar => Fields::of::<controls::ProgressField>(),
            Self::Switch | Self::Checkbox => Fields::of::<controls::ToggleField>(),
            Self::Radio => Fields::of::<controls::RadioField>(),
            Self::Scroll => Fields::of::<scroll::ScrollField>(),
            Self::ScrollBar => Fields::of::<scrollbar::ScrollBarField>(),
            Self::Popup => Fields::of::<popup::PopupField>(),
            Self::Tooltip => TOOLTIP_FIELDS,
            Self::Camera => Fields::of::<camera::CameraField>(),
            Self::CameraPlane => Fields::of::<camera::PlaneField>(),
        }
    }

    pub(super) fn prefix(self) -> usize {
        self.fields().properties.len()
    }

    pub(super) fn field_count(self) -> usize {
        self.prefix() + NodeProperty::PROPERTIES.len()
    }

    // Video shares the image layout, but its asset path is fixed at construction.
    pub(super) fn is_video_source(self, index: usize) -> bool {
        self == Self::Video && index == appearance::ImageField::Source.index()
    }

    pub(super) fn names(self) -> impl Iterator<Item = &'static str> {
        self.fields()
            .names
            .iter()
            .chain(NodeProperty::NAMES)
            .copied()
    }
    pub(super) fn writable_fields(self) -> impl Iterator<Item = u32> {
        let fields = match self {
            Self::Slider => [Some(controls::SliderField::Value.index() as u32), None],
            Self::Switch | Self::Checkbox => {
                [Some(controls::ToggleField::Value.index() as u32), None]
            }
            Self::Radio => [Some(controls::RadioField::Value.index() as u32), None],
            Self::TextInput | Self::TextArea => {
                [Some(text_input::TextInputField::Value.index() as u32), None]
            }
            Self::Scroll => [
                Some(scroll::ScrollField::X.index() as u32),
                Some(scroll::ScrollField::Y.index() as u32),
            ],
            _ => [None, None],
        };
        fields.into_iter().flatten()
    }
    pub(super) fn project(
        self,
        heap: &Heap,
        fields: Value,
        origin: Option<Arc<str>>,
        limit: usize,
        projection_pool: &BudgetPool,
    ) -> Result<(NodeKind, Option<Box<warp::Stamp>>), AdapterError> {
        let get = |index| Ok::<_, HeapError>(heap.table_entry(fields, index)?.1);
        let mut source_stamp = None;
        let kind = match self {
            Self::Text => NodeKind::Text(super::super::rich_text::read(heap, get(0)?, limit)?),
            Self::TextInput | Self::TextArea => {
                text_input::kind(heap, fields, limit, self == Self::TextArea)?
            }
            Self::Button => button_kind(heap, get(0)?, get(1)?, get(2)?, get(3)?, limit)?,
            Self::Slider => controls::slider_kind(heap, fields)?,
            Self::ProgressBar => controls::progress_kind(heap, fields)?,
            Self::Switch | Self::Checkbox => controls::toggle_kind(
                heap,
                fields,
                limit,
                if matches!(self, Self::Checkbox) {
                    reel_ui::stage::ToggleAppearance::Checkbox
                } else {
                    reel_ui::stage::ToggleAppearance::Switch
                },
            )?,
            Self::Radio => controls::radio_kind(heap, fields, 0, limit)?,
            Self::Input => input::kind(heap, fields, input::read_bindings(heap, fields)?)?,
            Self::Image | Self::Video => {
                let (image_source, source_rect) = if self == Self::Image {
                    image_skin::select(heap, get(0)?, get(11)?)?
                } else {
                    (get(0)?, get(11)?)
                };
                let slice = read_slice(heap, get(2)?)?;
                let repeat = read_image_repeat(heap, get(4)?, get(2)?)?;
                let corners = property_values::image_corners(heap, get(14)?, slice, repeat, None)?;
                let (warp, stamp) = warp::project(
                    heap,
                    projection_pool,
                    get(15)?,
                    get(16)?,
                    slice.is_none() && repeat == [false; 2] && corners.is_none(),
                    None,
                )?;
                source_stamp = stamp.map(Box::new);
                NodeKind::Image {
                    source: if self == Self::Video {
                        let source = text::read_string(heap, get(0)?, limit)?;
                        if source.is_empty() {
                            return Err(AdapterError::Input("video source must not be empty"));
                        }
                        reel_ui::stage::ImageSource::empty()
                    } else {
                        let mut source = read_source(heap, image_source, limit)?;
                        if image_skin::is_skin(heap, get(0)?) {
                            source.skin_paths = image_skin::paths(heap, get(0)?, limit)?;
                        }
                        source
                    },
                    fit: read_fit(heap, get(1)?)?,
                    slice,
                    slice_scale: nonnegative(get(3)?)?,
                    repeat,
                    tile_scale: positive(get(5)?)?,
                    corner_colors: read_corner_colors(heap, get(6)?)?,
                    corners,
                    warp,
                    slice_center: boolean(get(7)?)?,
                    adjustment: read_image_adjustment(heap, fields)?,
                    source_rect: read_source_rect(heap, source_rect)?,
                    alpha_layout: read_alpha_layout(heap, get(12)?)?,
                    sampling: read_sampling(heap, get(13)?)?,
                    origin,
                }
            }
            Self::Particles => {
                let args = (0..self.prefix() as u32)
                    .map(get)
                    .collect::<Result<Vec<_>, _>>()?;
                super::super::particles::kind(heap, &args, origin, limit)?
            }
            Self::Camera => camera::kind(heap, fields)?,
            Self::CameraPlane => camera::plane_kind(heap, fields)?,
            Self::Scroll => scroll::kind(heap, fields)?,
            Self::ScrollBar => scrollbar::kind(heap, fields)?,
            Self::Popup | Self::Tooltip => {
                popup::kind(heap, fields, (self == Self::Tooltip).then_some(false))?
            }
            Self::Row | Self::Column => flow::flow_kind(heap, fields, self == Self::Row)?,
            Self::Grid => flow::grid_kind(heap, fields)?,
            Self::Stack | Self::PageStack => NodeKind::Stack,
            Self::LayeredImage => {
                // Validate the container even when it has no visible slots.
                for (index, field) in appearance::ImageField::COLORS.enumerate() {
                    validate_image_property(heap, field as u32, get(index as u32)?)?;
                }
                NodeKind::Stack
            }
            Self::TabBar => super::super::pages::tab_kind(heap, fields, limit)?,
            Self::Cursor => NodeKind::Cursor,
            Self::VirtualList => unreachable!("virtual list projects its VM-owned state"),
        };
        Ok((kind, source_stamp))
    }
    pub(super) fn validator(self) -> &'static aside_vm::HostPropertyValidator {
        macro_rules! descriptor {
            ($name:literal, $callback:expr) => {{
                static VALIDATOR: aside_vm::HostPropertyValidator =
                    aside_vm::HostPropertyValidator::new($name, 1, $callback);
                &VALIDATOR
            }};
        }
        match self {
            Self::PageStack => descriptor!("reel.page_stack", validate_fields::<PageField>),
            Self::TabBar => descriptor!("reel.tab_bar", validate_fields::<TabField>),
            Self::Text => descriptor!("reel.text", validate_fields::<appearance::TextField>),
            Self::TextInput => descriptor!("reel.text_input", |h, _, i, v| text_input::validate(
                h, i, v, false
            )),
            Self::TextArea => descriptor!("reel.text_area", |h, _, i, v| text_input::validate(
                h, i, v, true
            )),
            Self::Button => descriptor!("reel.button", validate_fields::<appearance::ButtonField>),
            Self::Slider => descriptor!("reel.slider", controls::validate_slider),
            Self::ProgressBar => descriptor!(
                "reel.progress_bar",
                validate_fields::<controls::ProgressField>
            ),
            Self::ScrollBar => {
                descriptor!("reel.scrollbar", |h, _, i, v| scrollbar::validate(h, i, v))
            }
            Self::Switch | Self::Checkbox => {
                descriptor!("reel.toggle", validate_fields::<controls::ToggleField>)
            }
            Self::Radio => descriptor!("reel.radio", validate_fields::<controls::RadioField>),
            Self::Input => descriptor!("reel.input", |h, _, i, v| input::validate(h, i, v)),
            Self::Image => descriptor!("reel.image", |h, host, i, v| {
                if i == 0 && image_skin::is_skin(h, v) {
                    Ok(())
                } else {
                    property_values::validate_image_update(h, host, i, v)
                }
            }),
            Self::LayeredImage => descriptor!("reel.layered_image", |h, _, i, v| {
                let count = appearance::ImageField::COLOR_COUNT as u32;
                if i < count {
                    validate_image_property(h, appearance::ImageField::COLORS.start as u32 + i, v)
                } else {
                    validate_layout_property(h, i - count, v)
                }
            }),
            Self::Video => descriptor!("reel.video", |h, host, i, v| {
                if Shape::Video.is_video_source(i as usize) {
                    Err(HeapError::ReadOnly)
                } else {
                    property_values::validate_image_update(h, host, i, v)
                }
            }),
            Self::Particles => descriptor!("reel.particles", |h, host, i, v| {
                super::super::particles::validate(h, host, i, v)
            }),
            Self::Camera => descriptor!("reel.camera", validate_fields::<camera::CameraField>),
            Self::CameraPlane => {
                descriptor!("reel.camera_plane", validate_fields::<camera::PlaneField>)
            }
            Self::Scroll => descriptor!("reel.scroll", |h, _, i, v| scroll::validate(h, i, v)),
            Self::Popup => descriptor!("reel.popup", |h, _, i, v| popup::validate(h, i, v, false)),
            Self::Tooltip => {
                descriptor!("reel.tooltip", |h, _, i, v| popup::validate(h, i, v, true))
            }
            Self::Row | Self::Column => {
                descriptor!("reel.flow", validate_fields::<flow::FlowField>)
            }
            Self::Grid => descriptor!("reel.grid", validate_fields::<flow::GridField>),
            Self::Stack | Self::VirtualList | Self::Cursor => {
                descriptor!("reel.layout", |h, _, i, v| validate_layout_property(
                    h, i, v
                ))
            }
        }
    }
}
