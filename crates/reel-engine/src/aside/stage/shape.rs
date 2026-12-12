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

impl Shape {
    pub(super) fn from_symbol(symbol: &str) -> Self {
        match symbol {
            "reel::page_stack" => Self::PageStack,
            "reel::tab_bar" => Self::TabBar,
            "reel::scrollbar" => Self::ScrollBar,
            "reel::text" => Self::Text,
            "reel::text_input" => Self::TextInput,
            "reel::text_area" => Self::TextArea,
            "reel::button" => Self::Button,
            "reel::slider" => Self::Slider,
            "reel::progress_bar" => Self::ProgressBar,
            "reel::toggle" => Self::Switch,
            "reel::checkbox" => Self::Checkbox,
            "reel::radio" => Self::Radio,
            "reel::input" => Self::Input,
            "reel::image" => Self::Image,
            "reel::layered_image" => Self::LayeredImage,
            "reel::video" => Self::Video,
            "reel::particles" => Self::Particles,
            "reel::camera" => Self::Camera,
            "reel::camera_plane" => Self::CameraPlane,
            "reel::scroll" => Self::Scroll,
            "reel::popup" => Self::Popup,
            "reel::tooltip" => Self::Tooltip,
            "reel::grid" => Self::Grid,
            "reel::row" => Self::Row,
            "reel::column" => Self::Column,
            "reel::stack" => Self::Stack,
            "reel::cursor" => Self::Cursor,
            _ => unreachable!("registered stage constructor"),
        }
    }
    pub(super) fn prefix(self) -> usize {
        match self {
            Self::PageStack => PageField::PROPERTIES.len(),
            Self::TabBar => TabField::PROPERTIES.len(),
            Self::ScrollBar => scrollbar::ScrollBarField::PROPERTIES.len(),
            Self::Text => appearance::TextField::PROPERTIES.len(),
            Self::Button => appearance::ButtonField::PROPERTIES.len(),
            Self::Image | Self::Video => registry::IMAGE_PREFIX.len(),
            Self::LayeredImage => appearance::ImageField::COLOR_COUNT,
            Self::TextInput | Self::TextArea => text_input::TextInputField::PROPERTIES.len(),
            Self::Slider => controls::SliderField::PROPERTIES.len(),
            Self::ProgressBar => controls::ProgressField::PROPERTIES.len(),
            Self::Switch | Self::Checkbox => controls::ToggleField::PROPERTIES.len(),
            Self::Radio => controls::RadioField::PROPERTIES.len(),
            Self::Input => input::InputField::PROPERTIES.len(),
            Self::Particles => super::super::particles::PREFIX.len(),
            Self::Camera => camera::CameraField::PROPERTIES.len(),
            Self::CameraPlane => camera::PlaneField::PROPERTIES.len(),
            Self::Scroll => scroll::ScrollField::PROPERTIES.len(),
            Self::Popup => popup::PopupField::PROPERTIES.len(),
            Self::Tooltip => popup::TOOLTIP_PROPERTIES.len(),
            Self::Row | Self::Column => flow::FlowField::PROPERTIES.len(),
            Self::Grid => flow::GridField::PROPERTIES.len(),
            Self::Stack | Self::VirtualList | Self::Cursor => 0,
        }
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
                if i == 0 {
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
