//! Stable Aside host nodes projected into Reel's one shared stage model.
use std::collections::BTreeMap;

use std::sync::Arc;
pub(super) mod appearance;
pub(super) mod camera;
pub(super) mod configure;
pub(super) mod controls;
pub(super) mod defaults;
pub(super) mod flow;
pub(in crate::aside) mod image;
pub(in crate::aside) mod image_skin;
mod image_strip;
pub(super) mod input;
mod interaction;
pub(in crate::aside) mod interaction_appearance;
pub(super) mod overrides;
pub(super) mod popup;
pub(super) mod scroll;
pub(super) mod scrollbar;
pub(super) mod shape;
pub(super) mod source;
pub(super) mod text_input;
pub(super) mod warp;

/// Specific numeric fields share one registration and dispatch order.
pub(in crate::aside) fn animation_prefixes() -> [(&'static str, &'static [aside_host::Property]); 8]
{
    [
        ("camera", camera::CameraField::PROPERTIES),
        ("camera_plane", camera::PlaneField::PROPERTIES),
        ("scroll", scroll::ScrollField::PROPERTIES),
        ("flow", flow::FlowField::PROPERTIES),
        ("grid", flow::GridField::PROPERTIES),
        ("popup", popup::PopupField::PROPERTIES),
        ("particles", super::particles::ParticleField::PROPERTIES),
        ("image", appearance::ImageField::PROPERTIES),
    ]
}

use aside_vm::{
    Heap, HeapError, RootHandle, ObjectKind, PropertyId, RootKind, RootOwner, RootToken, Value,
    ValueTag,
};
use reel_ui::stage::{NodeId, NodeKind, NodeProps, Stage};

use super::{AdapterError, registry, set_host_type, text};
use aside_host::PropertySchema;
use aside_host::{CallContext, NativeBinding};
use aside_vm::bytecode::Effects;

/// One host schema feeds construction, writes and animation; NodeProps remains in reel-ui.
#[derive(aside_host::Properties, Clone, Copy)]
pub(super) enum NodeProperty {
    /// Share the remaining row/column space by weight. Zero keeps natural or explicit
    /// sizing; a positive weight starts at zero on the flow axis and honors max size.
    #[aside(name = "flex", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    Flex,
    /// Horizontal position in the parent's logical coordinate space.
    #[aside(name = "x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    X,
    /// Vertical position in the parent's logical coordinate space.
    #[aside(name = "y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Y,
    /// Explicit logical width; null uses the node's measured width.
    #[aside(name = "width", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, validate = validate_dimension, animatable)]
    Width,
    /// Explicit logical height; null uses the node's measured height.
    #[aside(name = "height", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, validate = validate_dimension, animatable)]
    Height,
    /// Opacity of the node and its subtree, from 0 (transparent) to 1 (opaque).
    #[aside(name = "opacity", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_opacity, animatable)]
    Opacity,
    /// Color inversion strength, from 0 to 1.
    #[aside(name = "invert", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_invert, animatable)]
    Invert,
    /// Blend the completed subtree: normal, add, subtract, multiply, screen,
    /// overlay, hard_light, color_dodge, lighten, difference, soft_light, or linear_burn.
    /// The separable modes blend straight linear RGB, then compose source-over.
    /// Linear burn uses max(source + backdrop - 1, 0) per straight color channel.
    /// Subtract clamps linear premultiplied backdrop RGB minus source RGB to zero
    /// and preserves backdrop alpha. Opacity and masks scale the source once.
    #[aside(name = "blend", ty = String, default = "normal", validate = validate_blend)]
    Blend,
    /// Show this subtree and include it in input hit testing.
    #[aside(name = "visible", ty = Bool, default = true)]
    Visible,
    /// Allow this subtree to receive input while retaining its presentation.
    #[aside(name = "enabled", ty = Bool, default = true)]
    Enabled,
    /// Capture input above lower scene layers while the node is visible.
    #[aside(name = "modal", ty = Bool, default = false)]
    Modal,
    /// Clip child drawing and hit testing to this node's bounds.
    #[aside(name = "clip", ty = Bool, default = false)]
    Clip,
    /// Space between adjacent children in row and column layouts.
    #[aside(name = "gap", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    Gap,
    /// Inset between this node's bounds and its content.
    #[aside(name = "padding", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    Padding,
    /// Text size in logical pixels.
    #[aside(name = "font_size", ty = Any, doc_type = aside_host::source::number(), default = 24, validate = validate_nonnegative, animatable)]
    FontSize,
    /// Family name registered through game.configure fonts.
    #[aside(name = "font", ty = String, default = "system-ui")]
    Font,
    /// Foreground text color as a CSS hex color.
    #[aside(name = "color", ty = String, default = "#ffffff", validate = validate_color)]
    Color,
    /// Optional two-color paint for text and control captions. Explicit rich-text
    /// colors override it. Changing paint retains the shaped layout.
    #[aside(name = "text_gradient", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::named("reel::types::LinearGradient")), default = null, validate = super::gradients::validate)]
    TextGradient,
    /// Node background color; null leaves the background transparent.
    #[aside(name = "background", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::String), default = null, validate = validate_background)]
    Background,
    /// Inside-border width in logical pixels. Finite, nonnegative and animatable; defaults to 0.
    /// Painting clamps the thickness to half the node's short edge. Layout and hit testing
    /// retain the node rectangle; use padding to inset content independently of the border.
    #[aside(name = "border_width", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    BorderWidth,
    /// Solid border color as a CSS hex color; defaults to white (#ffffff).
    /// The border is drawn inside the node and is invisible when border_width is 0.
    #[aside(name = "border_color", ty = String, default = "#ffffff", validate = validate_color)]
    BorderColor,
    /// Background and border corner radius in logical pixels; defaults to 0.
    /// Finite, nonnegative and animatable. Changes repaint the same layout and hit rectangle.
    #[aside(name = "corner_radius", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    CornerRadius,
    /// Rotation in degrees around the node's anchor.
    #[aside(name = "rotation", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    Rotation,
    /// Horizontal scale around the node's anchor.
    #[aside(name = "scale_x", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_number, animatable)]
    ScaleX,
    /// Vertical scale around the node's anchor.
    #[aside(name = "scale_y", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_number, animatable)]
    ScaleY,
    /// Horizontal transform anchor as a fraction of the node width.
    #[aside(name = "anchor_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    AnchorX,
    /// Vertical transform anchor as a fraction of the node height.
    #[aside(name = "anchor_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    AnchorY,
    /// Draw the control's built-in decoration. Input and bindings stay active.
    #[aside(name = "decorated", ty = Bool, default = true)]
    Decorated,
    /// Visible UTF-8 byte prefix of a text node; null reveals the whole text.
    #[aside(name = "reveal", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Int), default = null, validate = validate_reveal)]
    Reveal,
    /// Soft reveal progress. Grapheme k uses clamp(progress - k * step, 0, 1).
    /// Null disables soft reveal; the hard reveal prefix still applies.
    #[aside(name = "reveal_fade", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, validate = validate_optional_number, animatable)]
    RevealFade,
    /// UTF-8 byte offset where soft reveal begins. Earlier text stays opaque.
    #[aside(name = "reveal_fade_from", ty = Any, doc_type = aside_compiler::semantic::TypeHint::Int, default = 0, validate = validate_byte_index)]
    RevealFadeFrom,
    /// Nonnegative delay between successive graphemes in soft reveal progress units.
    #[aside(name = "reveal_fade_step", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    RevealFadeStep,
    /// Horizontal text alignment: start, end, left, right, center or justify.
    #[aside(name = "text_align", ty = String, default = "start", validate = validate_text_align)]
    TextAlign,
    /// Soft-wrap text and text_area at the available line length, retaining explicit newlines.
    /// Vertical text uses the available height. text_input remains single-line.
    #[aside(name = "text_wrap", ty = Bool, default = true)]
    TextWrap,
    /// Line-height multiplier relative to the font size.
    #[aside(name = "line_height", ty = Any, doc_type = aside_host::source::number(), default = 1.2, validate = validate_nonnegative, animatable)]
    LineHeight,
    /// `"none"` keeps the authored size. `"shrink"` fits the longest explicit line without soft wrapping.
    /// `"wrap_shrink"` follows text_wrap first, then reduces the whole paragraph only if it overflows.
    /// Set width and height for a fixed box. With automatic height, horizontal text can grow downwards.
    /// Rich spans and ruby scale together. Revealing text keeps the same size and line breaks.
    #[aside(name = "text_fit", ty = String, default = "none", validate = validate_text_fit)]
    TextFit,
    /// Minimum base font size for `"shrink"` and `"wrap_shrink"` in logical pixels.
    /// Fitting never enlarges text. At the minimum all text is retained and clip still controls overflow.
    #[aside(name = "min_font_size", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative)]
    MinFontSize,
    /// Text outline width in logical pixels.
    #[aside(name = "text_outline", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_nonnegative, animatable)]
    TextOutline,
    /// Color of the text outline.
    #[aside(name = "text_outline_color", ty = String, default = "#000000", validate = validate_color)]
    TextOutlineColor,
    /// Image or composed mask applied to this subtree; null disables masking.
    #[aside(name = "mask", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Union(vec![aside_compiler::semantic::TypeHint::String,aside_host::source::number(),aside_host::source::named("reel::types::Mask"),aside_host::source::named("reel::types::Effect")])), default = null, validate = validate_mask)]
    Mask,
    /// Reveal threshold for the subtree mask.
    #[aside(name = "mask_progress", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_mask_progress, animatable)]
    MaskProgress,
    /// Softness of the mask threshold transition.
    #[aside(name = "mask_softness", ty = Any, doc_type = aside_host::source::number(), default = 0.06, validate = validate_nonnegative, animatable)]
    MaskSoftness,
    /// Reverse the mask's coverage.
    #[aside(name = "mask_invert", ty = Bool, default = false)]
    MaskInvert,
    /// Horizontal mask sampling offset in local coordinates.
    #[aside(name = "mask_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_mask_offset, animatable)]
    MaskX,
    /// Vertical mask sampling offset in local coordinates.
    #[aside(name = "mask_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_mask_offset, animatable)]
    MaskY,
    /// Fill available layout space along none, x, y or both axes.
    #[aside(name = "stretch", ty = String, default = "none", validate = validate_stretch)]
    Stretch,
    /// Upper bound on measured logical width; null leaves it unconstrained.
    #[aside(name = "max_width", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, validate = validate_dimension, animatable)]
    MaxWidth,
    /// Upper bound on measured logical height; null leaves it unconstrained.
    #[aside(name = "max_height", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::number()), default = null, validate = validate_dimension, animatable)]
    MaxHeight,
    /// Horizontal alignment within available space: 0 starts, 1 ends.
    #[aside(name = "align_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_opacity, animatable)]
    AlignX,
    /// Vertical alignment within available space: 0 starts, 1 ends.
    #[aside(name = "align_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_opacity, animatable)]
    AlignY,
    /// Callback for hover, press and focus interaction changes.
    /// State-driven appearance retains an ongoing press across callback scheduling
    /// and image loading. Replacing application content cancels the old press.
    #[aside(name = "on_interaction", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Closure), default = null, validate = validate_callback)]
    OnInteraction,
    /// Requested font weight; 400 selects normal text.
    #[aside(name = "font_weight", ty = Any, doc_type = aside_host::source::number(), default = 400, validate = validate_font_weight)]
    FontWeight,
    /// Extra spacing between text glyphs in logical pixels.
    #[aside(name = "letter_spacing", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_text_spacing)]
    LetterSpacing,
    /// Extra spacing at word boundaries in logical pixels.
    #[aside(name = "word_spacing", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_text_spacing)]
    WordSpacing,
    /// Include this subtree in stage.capture images. Normal presentation is unchanged.
    #[aside(name = "capture_included", ty = Bool, default = true)]
    CaptureIncluded,
    /// Horizontal shadow offset in logical pixels. Two zero offsets disable the shadow.
    #[aside(name = "text_shadow_x", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    TextShadowX,
    /// Vertical shadow offset in logical pixels. Reuses the text's shaped layout.
    #[aside(name = "text_shadow_y", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_number, animatable)]
    TextShadowY,
    /// Uniform shadow color, independent of rich span colors and subject to text reveal.
    #[aside(name = "text_shadow_color", ty = String, default = "#000000", validate = validate_color)]
    TextShadowColor,
    /// Paragraph flow: horizontal-tb (default), vertical-rl or vertical-lr.
    /// Vertical text wraps at height, uses line_height for column spacing and
    /// keeps source-order reveal, right-side ruby and link geometry. CJK glyphs
    /// stay upright; Latin words rotate clockwise. text_align follows the inline
    /// axis. text_input and text_area accept only horizontal-tb.
    #[aside(name = "writing_mode", ty = String, default = "horizontal-tb", validate = validate_writing_mode)]
    WritingMode,
    /// Apply a compiled drawing function to this node's completed subtree, before
    /// opacity, mask and blend. Null preserves the subtree's original colors.
    #[aside(name = "effect", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::named("reel::types::Effect")), default = null, validate = super::effects::validate)]
    Effect,
    /// Immutable interaction paint created by appearance. Selection overlays ordinary
    /// values without writing bindings or replacing this node. Scope overrides win.
    #[aside(name = "appearance", ty = Any, doc_type = aside_host::source::nullable(aside_host::source::named("reel::types::Appearance")), default = null, validate = interaction_appearance::validate)]
    Appearance,
    /// Linear resolution multiplier for this node's effect output, in (0, 1].
    /// The reduced output is bilinearly enlarged; Fragment coordinates, the
    /// input subtree and independent mask keep their original resolution.
    #[aside(name = "effect_resolution_scale", ty = Any, doc_type = aside_host::source::number(), default = 1, validate = validate_effect_resolution_scale)]
    EffectResolutionScale,
    /// Independent soft-reveal ranges in plain-text UTF-8 byte coordinates.
    /// Null or [] disables them. At most 32 records are accepted, each with
    /// {from: int, to: int, progress: number, step: number}; bounds are half-open,
    /// ordered and within the text at scalar boundaries. Step is nonnegative.
    /// Grapheme k in a range uses clamp(progress-k*step, 0, 1). Overlaps and
    /// reveal_fade combine by minimum opacity; the hard reveal prefix still clips.
    /// Whole-property bind/derive is supported; nested bindings are not. Replace
    /// the collection to update it. Opacity changes repaint without reshaping.
    #[aside(name = "reveal_fades", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Array), default = null, validate = text_fades::validate)]
    RevealFades,
    /// Composite the previous feedback output over the current subtree after its
    /// color effect and inversion, before opacity, masks and blending. Finite 0..1;
    /// zero disables feedback and releases its transient one-output history.
    /// Native sampling is 60 Hz; repeated draws and captures do not advance it.
    /// Pixel history is transient. Replayed subtrees start with a fresh frame.
    /// Captures reject an included feedback group while its current output or
    /// history can contain excluded pixels. Exclude the whole group or place
    /// screenshot-excluded UI outside this subtree.
    #[aside(name = "feedback_alpha", ty = Any, doc_type = aside_host::source::number(), default = 0, validate = validate_opacity, animatable)]
    FeedbackAlpha,
    /// Freeze this node's feedback clock while retaining its history. Resume by
    /// assigning false. This does not pause child activities or change input.
    #[aside(name = "feedback_paused", ty = Bool, default = false)]
    FeedbackPaused,
}

impl NodeProperty {
    const ALL: u128 = (1 << Self::PROPERTIES.len()) - 1;
    const INTERACTION: u128 = 1 << 126;
    const fn bit(self) -> u128 {
        1 << self.index()
    }
}
const _: () = assert!(NodeProperty::PROPERTIES.len() <= 126);

struct NodeFields {
    dict: Value,
    bindings: smallvec::SmallVec<[u32; 4]>,
}

pub(super) mod node_payload {
    pub const LEN: usize = 6;
    pub const ID: u32 = 0;
    pub const CHILDREN: u32 = 1;
    pub const PARENT: u32 = 2;
    // Derived output for views, lists, pages and layered images, or an input snapshot.
    pub const VIEW_OR_INPUT: u32 = 3;
    // Selection revision on editable text, emission sequence on particles.
    pub const COUNTER: u32 = 4;
    pub const OVERRIDES: u32 = 5;
}

pub(super) struct StageBinding {
    last_sync: Option<projection::Published>,
    pending_origin: Option<ProjectionOrigin>,
    checked_detached_roots: Option<u64>,
    projection_index: projection::Index,
    pub scene: Stage,
    pub(super) effect_products: Arc<super::source::EffectProducts>,
    effect_projection: super::effects::ProjectionCache,
    pub retirement_revision: u64,
    pub(super) virtual_scrolls: super::lists::virtualized::ScrollOwners,
    handles: BTreeMap<NodeId, NodeBinding>,
    pub(in crate::aside) page_stacks: std::collections::BTreeSet<NodeId>,
    root: Option<RootToken>,
    // Schema names are immutable and shared by live nodes. Weak handles let
    // unused schemas disappear with their last node and require no save roots.
    property_keys: super::observable::SchemaKeys,
    field_entries: Vec<(Value, Value)>,
    field_charge: aside_vm::HeapReservation,
    pub(super) editing_limits: reel_ui::widgets::TextInputEditingLimits,
}
pub(super) struct StageSnapshot {
    scene: Stage,
    effect_products: Arc<super::source::EffectProducts>,
    retirement_revision: u64,
    handles: BTreeMap<NodeId, NodeBindingSnapshot>,
    page_stacks: std::collections::BTreeSet<NodeId>,
    root: Option<RootToken>,
    property_keys: super::observable::SchemaKeys,
    editing_limits: reel_ui::widgets::TextInputEditingLimits,
}

#[derive(Clone, Copy)]
struct NodeBindingSnapshot {
    shape: shape::Shape,
    handle: RootHandle,
    interaction_offset: u32,
    properties: property_values::PropertyState,
    overrides: bool,
    source: NodeSource,
}

struct NodeBinding {
    shape: shape::Shape,
    handle: RootHandle,
    interaction_offset: u32,
    properties: property_values::PropertyState,
    fields_version: u64,
    projection_dirty: bool,
    overrides: bool,
    input: Option<Box<input::State>>,
    editor: Option<Box<text_input::Editor>>,
    source: NodeSource,
    warp_source: Option<Box<warp::Stamp>>,
}

impl NodeBinding {
    fn retire(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        let Ok(node) = heap.import_handle(self.handle) else {
            // This detached node has already been collected.
            return Ok(());
        };
        if self.input.is_some() {
            heap.set_host_payload(node, node_payload::VIEW_OR_INPUT, Value::NULL)?;
        } else {
            let view = heap.host_payload(node, node_payload::VIEW_OR_INPUT)?;
            if view.tag() != ValueTag::Null {
                heap.disconnect_derived(view)?;
            }
        }
        if self.overrides {
            overrides::retire(heap, node)?;
        }
        // Subscribers keep the final value when a host is retired.
        interaction::publish(
            heap,
            node,
            self.interaction_offset,
            reel_ui::stage::InteractionState::default(),
        )?;
        heap.retire_host(node)?;
        Ok(())
    }

    fn properties_changed(&self, heap: &Heap, version: u64) -> Result<bool, HeapError> {
        if self.projection_dirty || version != self.fields_version {
            return Ok(true);
        }
        for effect in self.properties.effects().into_iter().flatten() {
            if super::effects::changed(heap, effect)? {
                return Ok(true);
            }
        }
        Ok(self.overrides)
    }
}

mod projection;
use projection::NodeSource;
pub(super) use projection::ProjectionOrigin;

impl StageBinding {
    fn initialize_node_properties(
        &mut self,
        heap: &mut Heap,
        value: Value,
        fields: Value,
        shape: shape::Shape,
        offset: u32,
    ) -> Result<(), AdapterError> {
        heap.observe_host_properties(value, offset, interaction::Field::NAMES.len() as u32)?;
        if matches!(shape, shape::Shape::TextInput | shape::Shape::TextArea) {
            for (i, (name, _)) in text_input::METRICS.into_iter().enumerate() {
                let key = self.property_key(heap, name)?;
                heap.dict_store(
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
    pub(in crate::aside) fn discard_unmounted(
        &mut self,
        heap: &mut Heap,
        host: Value,
    ) -> Result<bool, AdapterError> {
        let id = self.id(heap, host)?;
        if self.scene.node(id).unwrap().parent.is_some() || self.scene.root() == Some(id) {
            return Ok(false);
        }
        let retired = self.scene.discard(id)?;
        self.retire(heap, retired)?;
        Ok(true)
    }

    pub(in crate::aside) fn publish_virtual(
        &mut self,
        heap: &Heap,
        host: Value,
    ) -> Result<(), AdapterError> {
        let id = self.id(heap, host)?;
        let props = self.scene.node(id).unwrap().props.clone();
        validate_virtual_props(&props)?;
        self.scene.update(
            id,
            NodeKind::VirtualList(super::lists::virtualized::project(heap, host)?),
            props,
        )?;
        Ok(())
    }
    pub fn new(heap: &Heap) -> Result<Self, AdapterError> {
        Self::empty(heap, Arc::default(), Default::default())
    }

    fn empty(
        heap: &Heap,
        effect_products: Arc<super::source::EffectProducts>,
        effect_projection: super::effects::ProjectionCache,
    ) -> Result<Self, AdapterError> {
        Ok(Self {
            last_sync: None,
            pending_origin: None,
            checked_detached_roots: None,
            projection_index: Default::default(),
            scene: Stage::default(),
            effect_products,
            effect_projection,
            retirement_revision: 0,
            virtual_scrolls: Default::default(),
            handles: BTreeMap::new(),
            page_stacks: Default::default(),
            root: None,
            property_keys: Default::default(),
            field_entries: Vec::new(),
            field_charge: heap.budget_usage().reserve(0)?,
            editing_limits: Default::default(),
        })
    }

    fn property_key(&mut self, heap: &mut Heap, name: &'static str) -> Result<Value, HeapError> {
        self.property_keys.key(heap, name)
    }
    fn node_fields(
        &mut self,
        heap: &mut Heap,
        shape: shape::Shape,
        args: &[Value],
    ) -> Result<NodeFields, AdapterError> {
        let count = shape.field_count() + interaction::Field::NAMES.len();
        if self.field_entries.capacity() < count {
            let bytes = size_of::<(Value, Value)>();
            let mut charge = heap.budget_usage().reserve((count * bytes) as u64)?;
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(count)
                .map_err(|_| AdapterError::Allocation)?;
            charge.resize((entries.capacity() * bytes) as u64)?;
            self.field_entries = entries;
            self.field_charge = charge;
        }
        self.field_entries.clear();
        // The call frame keeps references alive until the new host can subscribe.
        let mut bindings = smallvec::SmallVec::new();
        for (field, (name, &argument)) in shape.names().zip(args).enumerate() {
            let value = if let Some(resolved) = heap.resolve_binding(argument)? {
                bindings.push(field as u32);
                resolved
            } else {
                argument
            };
            let key = self.property_key(heap, name)?;
            self.field_entries.push((key, value));
        }
        // Include read-only interaction fields in the initial allocation. Appending
        // them to an exact-sized dictionary would grow every node immediately.
        let disabled = self.field_entries[shape.prefix() + NodeProperty::Enabled.index()]
            .1
            .as_bool()
            == Some(false);
        for (i, &name) in interaction::Field::NAMES.iter().enumerate() {
            let key = self.property_key(heap, name)?;
            let state = i == interaction::Field::Disabled.index() && disabled;
            self.field_entries.push((key, Value::bool(state)));
        }
        Ok(NodeFields {
            dict: heap.alloc_ordered_dict(&self.field_entries)?,
            bindings,
        })
    }
    pub(super) fn set_effect_products(
        &mut self,
        heap: &Heap,
        products: Arc<super::source::EffectProducts>,
    ) -> Result<(), AdapterError> {
        let projection = super::effects::ProjectionCache::admit(heap, &products)?;
        self.effect_products = products;
        self.effect_projection = projection;
        Ok(())
    }
    pub(super) fn replace_view(
        &mut self,
        heap: &mut Heap,
        container: Value,
        child: Value,
    ) -> Result<(), AdapterError> {
        let id = self.id(heap, container)?;
        let old = self.scene.node(id).unwrap().children.clone();
        let references = heap.alloc_array(&[])?;
        if child.tag() != ValueTag::Null {
            let child_id = self.id(heap, child)?;
            if old.as_slice() == [child_id] {
                return Ok(());
            }
            self.sync_tree(heap, child_id)?;
            heap.array_push(references, child)?;
            // Admission precedes retirement: a failed mount keeps the old tree.
            self.scene.add(id, child_id, old.len())?;
            heap.set_host_payload(child, node_payload::PARENT, container)?;
        }
        for child in old {
            let retired = self.scene.remove(child)?;
            self.retire(heap, retired)?;
        }
        heap.set_host_payload(container, node_payload::CHILDREN, references)?;
        Ok(())
    }

    pub(super) fn reconcile_list(
        &mut self,
        heap: &mut Heap,
        container: Value,
        references: Value,
    ) -> Result<(), AdapterError> {
        let parent = self.id(heap, container)?;
        let mut children = Vec::new();
        children
            .try_reserve_exact(heap.sequence_len(references)? as usize)
            .map_err(|_| AdapterError::Allocation)?;
        for i in 0..heap.sequence_len(references)? {
            children.push(self.id(heap, heap.sequence_get(references, i)?)?);
        }
        self.scene.validate_children(parent, &children)?;
        for &child in &children {
            if self.scene.node(child).unwrap().parent.is_none() {
                self.sync_tree(heap, child)?;
            }
        }
        let mut tooltip_added = false;
        for i in 0..heap.sequence_len(references)? {
            let child = heap.sequence_get(references, i)?;
            if !heap
                .host_payload(child, node_payload::PARENT)?
                .same_bits(container)
            {
                let id = self.id(heap, child)?;
                match self.handles[&id].shape {
                    shape::Shape::Radio => {
                        self.handles.get_mut(&id).unwrap().projection_dirty = true;
                    }
                    shape::Shape::Tooltip => tooltip_added = true,
                    _ => {}
                }
                heap.set_host_payload(child, node_payload::PARENT, container)?;
            }
        }
        heap.set_host_payload(container, node_payload::CHILDREN, references)?;
        let retired = self.scene.reconcile_children(parent, children)?;
        self.retire(heap, retired)?;
        if tooltip_added {
            self.sync_tooltips(heap, parent)?;
        }
        Ok(())
    }

    pub(super) fn id(&self, heap: &Heap, value: Value) -> Result<NodeId, AdapterError> {
        heap.host_fields(value)?;
        let id = NodeId(
            heap.host_payload(value, node_payload::ID)?
                .as_int()
                .ok_or(AdapterError::Input("expected stage node"))? as u64,
        );
        if self.handles.get(&id).map(|node| node.handle) != Some(heap.handle(value)?)
            || self.scene.node(id).is_none()
        {
            return Err(AdapterError::Input("node is not owned by this stage"));
        }
        Ok(id)
    }

    pub(super) fn mounted_properties_current(&self, heap: &Heap) -> Result<bool, AdapterError> {
        if self.last_sync.is_some()
            && self.scene.root().is_some()
            && let Some(current) = self.projection_index.is_current(heap, &self.scene)
        {
            return Ok(current);
        }
        fn visit(stage: &StageBinding, heap: &Heap, id: NodeId) -> Result<bool, AdapterError> {
            let binding = &stage.handles[&id];
            let value = heap.import_handle(binding.handle)?;
            let version = heap.info(heap.host_fields(value)?)?.content_version;
            if binding.source.skin().is_some()
                || binding.properties_changed(heap, version)?
                || warp::pose_changed(heap, binding.warp_source.as_deref())?
            {
                return Ok(false);
            }
            for child in &stage.scene.node(id).unwrap().children {
                if !visit(stage, heap, *child)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        self.scene
            .root()
            .map_or(Ok(false), |root| visit(self, heap, root))
    }

    pub(super) fn property_offset(&self, heap: &Heap, value: Value) -> Result<u32, AdapterError> {
        let id = self.id(heap, value)?;
        Ok(self.handles[&id].shape.prefix() as u32)
    }

    pub(super) fn replace(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        node: Value,
    ) -> Result<(), AdapterError> {
        let id = self.id(heap, node)?;
        self.sync_tree(heap, id)?;
        let root = heap.add_root(owner, RootKind::Host, node)?;
        let retired = match self.scene.replace(id) {
            Ok(retired) => retired,
            Err(error) => {
                heap.release_root(root)?;
                return Err(error.into());
            }
        };
        if let Some(old) = self.root.replace(root) {
            heap.release_root(old)?;
        }
        self.retire(heap, retired)
    }

    pub(super) fn create(
        &mut self,
        heap: &mut Heap,
        shape: shape::Shape,
        raw_args: &[Value],
        appearance_origin: Option<Arc<str>>,
    ) -> Result<Value, AdapterError> {
        let field_count = shape.field_count();
        let NodeFields {
            dict: fields,
            bindings,
        } = self.node_fields(heap, shape, raw_args)?;
        let shape::InitialProjection {
            mut kind,
            warp_source,
            input_declaration,
        } = shape.project_initial(heap, fields, appearance_origin.as_ref())?;
        let (mut props, properties) = read_props(
            heap,
            fields,
            shape.prefix(),
            Value::NULL,
            property_values::PropertyContext {
                previous: None,
                dirty: NodeProperty::ALL,
                appearance_origin,
                effects: &self.effect_products,
                effect_projection: &mut self.effect_projection,
            },
        )?;
        let source = NodeSource::initial(heap, shape, fields)?;
        super::pages::semantics(shape, &kind, &mut props);
        validate_text_props(&kind, &props)?;
        if shape == shape::Shape::VirtualList {
            validate_virtual_props(&props)?;
        }
        let mut children = Vec::new();
        let references = heap.alloc_array(&[])?;
        let slider_art = if let NodeKind::Slider { art, .. } = &kind {
            for field in [controls::SliderField::Track, controls::SliderField::Thumb] {
                let part = self.field_entries[field.index()].1;
                if part.tag() != ValueTag::Null {
                    children.push(self.id(heap, part)?);
                }
            }
            if art.track.is_some() && art.track == art.thumb {
                return Err(AdapterError::Input(
                    "slider track and thumb must be distinct nodes",
                ));
            }
            Some(*art)
        } else {
            None
        };
        // Constructors put the optional children argument after all fields.
        // Internal constructors can omit it when they build their own children.
        let input = match raw_args.get(field_count) {
            Some(&argument) => heap.property_argument(argument)?,
            None => Value::NULL,
        };
        if input.tag() != ValueTag::Null {
            let count = heap.sequence_len(input)?;
            children.reserve(count as usize);
            for index in 0..count {
                children.push(self.id(heap, heap.sequence_get(input, index)?)?);
            }
        }
        if !children.is_empty() {
            children = self.scene.composition_roots(&children)?;
        }
        if let Some(art) = slider_art
            && [art.track, art.thumb]
                .into_iter()
                .flatten()
                .any(|part| !children.contains(&part))
        {
            return Err(AdapterError::Input(
                "slider art must be a direct child of the slider",
            ));
        }
        for &child in &children {
            heap.array_push(references, self.value(heap, child)?)?;
        }
        let id = self.scene.next_identity()?;
        let mut payload = [Value::NULL; node_payload::LEN];
        payload[node_payload::ID as usize] = Value::int(id.0 as i64);
        payload[node_payload::CHILDREN as usize] = references;
        payload[node_payload::COUNTER as usize] = Value::int(0);
        let value = heap.alloc_composable_host(fields, &payload, Some(shape.validator()))?;
        set_host_type(heap, value, shape.type_name())?;
        self.initialize_node_properties(heap, value, fields, shape, field_count as u32)?;

        for field in bindings {
            heap.bind_host_property(PropertyId { host: value, field }, raw_args[field as usize])?;
        }
        let input = input::initialize(heap, value, fields, input_declaration)?;
        controls::project_group(heap, value, &mut kind)?;
        let editor = text_input::Editor::new(heap, value, &kind)?;
        self.scene.create(kind, props, children)?;
        if shape == shape::Shape::PageStack {
            self.page_stacks.insert(id);
        }
        // Keeping any part of a component keeps its ancestors and siblings
        // alive. Explicit retirement clears both directions of these edges.
        for index in 0..heap.sequence_len(references)? {
            let child = heap.sequence_get(references, index)?;
            heap.set_host_payload(child, node_payload::PARENT, value)?;
        }
        heap.watch_object(fields)?;
        self.handles.insert(
            id,
            NodeBinding {
                shape,
                handle: heap.handle(value)?,
                interaction_offset: field_count as u32,
                properties,
                fields_version: heap.info(fields)?.content_version,
                projection_dirty: false,
                overrides: false,
                input,
                editor,
                source,
                warp_source,
            },
        );
        Ok(value)
    }

    pub(super) fn video_id(&self, heap: &Heap, value: Value) -> Result<NodeId, AdapterError> {
        let id = self.id(heap, value)?;
        if self.handles[&id].shape != shape::Shape::Video {
            return Err(AdapterError::Input("expected video node"));
        }
        Ok(id)
    }
    pub(super) fn video_playback_source(
        &self,
        heap: &Heap,
        value: Value,
    ) -> Result<(NodeId, Value), AdapterError> {
        let id = self.video_id(heap, value)?;
        let fields = heap.host_fields(value)?;
        let source = heap
            .dict_entry(fields, appearance::ImageField::Source.index() as u32)?
            .1;
        Ok((id, source))
    }

    pub(super) fn set_video_frame(
        &mut self,
        id: NodeId,
        image: reel_ui::stage::ImageSource,
    ) -> Result<(), AdapterError> {
        let node = self
            .scene
            .node(id)
            .ok_or(AdapterError::Input("video node retired"))?;
        let mut kind = node.kind.clone();
        if let NodeKind::Image { source, .. } = &mut kind {
            *source = image;
        }
        let props = node.props.clone();
        self.scene.update(id, kind, props)?;
        Ok(())
    }

    fn retire(&mut self, heap: &mut Heap, nodes: Vec<NodeId>) -> Result<(), AdapterError> {
        if nodes.is_empty() {
            return Ok(());
        }
        self.retirement_revision = self.retirement_revision.wrapping_add(1);
        for id in nodes {
            self.page_stacks.remove(&id);
            self.virtual_scrolls.retire(id);
            if let Some(binding) = self.handles.get_mut(&id) {
                binding.retire(heap)?;
                self.handles.remove(&id);
            }
        }
        Ok(())
    }

    pub(super) fn retire_nodes(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        if let Some(root) = self.root {
            heap.release_root(root)?;
            self.root = None;
        }
        if !self.handles.is_empty() {
            self.retirement_revision = self.retirement_revision.wrapping_add(1);
            // The ordered map is also the retry cursor. A failed release keeps
            // that binding and its successors reachable for the next attempt.
            while let Some(mut entry) = self.handles.first_entry() {
                entry.get_mut().retire(heap)?;
                entry.remove();
            }
        }
        Ok(())
    }

    pub(super) fn fresh(&self, heap: &Heap) -> Result<Self, AdapterError> {
        let mut empty = Self::empty(
            heap,
            self.effect_products.clone(),
            self.effect_projection.fresh(),
        )?;
        empty.retirement_revision = self.retirement_revision;
        empty.editing_limits = self.editing_limits;
        Ok(empty)
    }

    pub(super) fn snapshot_if_clean(&self) -> Option<StageSnapshot> {
        if !self.virtual_scrolls.is_empty()
            || self
                .handles
                .values()
                .any(|h| h.input.is_some() || h.editor.is_some() || h.warp_source.is_some())
        {
            return None;
        }
        let handles = self
            .handles
            .iter()
            .map(|(&id, binding)| {
                (
                    id,
                    NodeBindingSnapshot {
                        shape: binding.shape,
                        handle: binding.handle,
                        interaction_offset: binding.interaction_offset,
                        properties: binding.properties,
                        overrides: binding.overrides,
                        source: binding.source,
                    },
                )
            })
            .collect();
        let mut scene = self.scene.clone();
        scene.clear_projected_effects();
        Some(StageSnapshot {
            scene,
            effect_products: self.effect_products.clone(),
            retirement_revision: self.retirement_revision,
            handles,
            page_stacks: self.page_stacks.clone(),
            root: self.root,
            property_keys: self.property_keys.clone(),
            editing_limits: self.editing_limits,
        })
    }

    pub(super) fn restore_snapshot(
        &self,
        snapshot: &StageSnapshot,
        heap: &Heap,
    ) -> Result<Self, AdapterError> {
        let handles = snapshot
            .handles
            .iter()
            .map(|(&id, node)| {
                (
                    id,
                    NodeBinding {
                        shape: node.shape,
                        handle: node.handle,
                        interaction_offset: node.interaction_offset,
                        properties: node.properties,
                        fields_version: 0,
                        projection_dirty: true,
                        overrides: node.overrides,
                        input: None,
                        editor: None,
                        source: node.source,
                        warp_source: None,
                    },
                )
            })
            .collect();
        Ok(Self {
            last_sync: None,
            pending_origin: Some(ProjectionOrigin::Authored),
            checked_detached_roots: None,
            projection_index: Default::default(),
            scene: snapshot.scene.clone(),
            effect_products: snapshot.effect_products.clone(),
            effect_projection: self.effect_projection.fresh(),
            retirement_revision: snapshot.retirement_revision,
            virtual_scrolls: Default::default(),
            handles,
            page_stacks: snapshot.page_stacks.clone(),
            root: snapshot.root,
            property_keys: snapshot.property_keys.clone(),
            field_entries: Vec::new(),
            field_charge: heap.budget_usage().reserve(0)?,
            editing_limits: snapshot.editing_limits,
        })
    }

    pub(super) fn retire_scene(
        &mut self,
        heap: &mut Heap,
        status: crate::SessionStatus,
    ) -> Result<(), AdapterError> {
        self.retire_nodes(heap)?;
        let mut empty = self.fresh(heap)?;
        // The final scene contains immutable UI values. No task or VM root survives with it.
        if status == crate::SessionStatus::Ended {
            std::mem::swap(&mut empty.scene, &mut self.scene);
        }
        *self = empty;
        Ok(())
    }

    pub fn value(&self, heap: &Heap, id: NodeId) -> Result<Value, AdapterError> {
        let node = self
            .handles
            .get(&id)
            .ok_or(AdapterError::Input("retired stage node"))?;
        Ok(heap.import_handle(node.handle)?)
    }

    /// Input has already been routed through accepted geometry. Check current
    /// ownership and script fields before retaining a callback task.
    fn activation_callback(
        &self,
        heap: &Heap,
        id: NodeId,
        field: usize,
    ) -> Result<Option<(Value, Value)>, AdapterError> {
        let target = self.value(heap, id)?;
        let callback = heap.dict_entry(heap.host_fields(target)?, field as u32)?.1;
        if callback.tag() == ValueTag::Null {
            return Ok(None);
        }
        Ok(self.permits_input(heap, id)?.then_some((target, callback)))
    }

    pub fn click(&self, heap: &Heap, id: NodeId) -> Result<Option<(Value, Value)>, AdapterError> {
        let Some(node) = self.scene.node(id) else {
            return Ok(None);
        };
        if !matches!(node.kind, NodeKind::Button { .. }) {
            return Ok(None);
        }
        self.activation_callback(heap, id, appearance::ButtonField::OnClick.index())
    }
    pub fn text_link(
        &self,
        heap: &Heap,
        link: &reel_ui::stage::NodeLink,
    ) -> Result<Option<(Value, Value)>, AdapterError> {
        let Some(node) = self.scene.node(link.node) else {
            return Ok(None);
        };
        let NodeKind::Text(text) = &node.kind else {
            return Ok(None);
        };
        if text != &link.text
            || !text.links().iter().any(|l| {
                l.id == link.id
                    && node.props.reveal.is_none_or(|end| l.range.end <= end)
                    && ((node.props.reveal_fade.is_none() && node.props.reveal_fades.is_empty())
                        || {
                            use unicode_segmentation::UnicodeSegmentation;
                            let graphemes: Vec<_> =
                                text.grapheme_indices(true).map(|(i, _)| i).collect();
                            let single =
                                node.props
                                    .reveal_fade
                                    .map(|progress| reel_ui::core::RevealFade {
                                        from: node.props.reveal_fade_from,
                                        progress,
                                        step: node.props.reveal_fade_step,
                                    });
                            reel_ui::core::reveal_fade_alpha(
                                single,
                                &node.props.reveal_fades,
                                &graphemes,
                                l.range.clone(),
                            ) > 0.
                        })
            })
        {
            return Ok(None);
        }
        let target = self.value(heap, link.node)?;
        let fields = heap.host_fields(target)?;
        let dict = heap.dict_read(fields)?;
        let current = heap.handle(dict.value(appearance::TextField::Value.index() as u32)?)?;
        if !self.handles[&link.node].source.shows_text(current) {
            return Ok(None);
        }
        let callback = dict.value(appearance::TextField::OnLink.index() as u32)?;
        if callback.tag() == ValueTag::Null {
            return Ok(None);
        }
        Ok(self
            .permits_input(heap, link.node)?
            .then_some((target, callback)))
    }

    pub(super) fn permits_input(&self, heap: &Heap, id: NodeId) -> Result<bool, AdapterError> {
        self.mounted_in_scope(heap, id, self.modal_scope(heap)?)
    }

    /// Read current script flags and scope overrides, including writes since presentation.
    fn input_flags(
        &self,
        heap: &Heap,
        id: NodeId,
    ) -> Result<impl Fn(NodeProperty) -> Result<bool, HeapError>, AdapterError> {
        let host = self.value(heap, id)?;
        let fields = heap.host_fields(host)?;
        let offset = self.property_offset(heap, host)? as usize;
        let selected = overrides::selection(heap, host)?;
        Ok(move |property: NodeProperty| {
            Ok(
                overrides::get(heap, fields, offset, selected, property.index())?.as_bool()
                    == Some(true),
            )
        })
    }

    fn mounted_in_scope(
        &self,
        heap: &Heap,
        id: NodeId,
        modal: Option<NodeId>,
    ) -> Result<bool, AdapterError> {
        let mut in_scope = modal.is_none();
        let mut current = Some(id);
        let mut root = id;
        while let Some(id) = current {
            let node = self.scene.node(id).unwrap();
            if matches!(node.kind, NodeKind::Popup(_)) && node.parent.is_none() {
                return Ok(false);
            }
            in_scope |= modal == Some(id);
            let flag = self.input_flags(heap, id)?;
            if !flag(NodeProperty::Visible)? || !flag(NodeProperty::Enabled)? {
                return Ok(false);
            }
            root = id;
            current = node.parent;
        }
        Ok(in_scope && self.scene.root() == Some(root))
    }

    /// Reverse paint order stops at the first visible modal; no strings or full
    /// node properties are copied on the activation path.
    fn modal_scope(&self, heap: &Heap) -> Result<Option<NodeId>, AdapterError> {
        if self.scene.has_popups()
            && let Some(modal) = self.popup_modal_scope(heap)?
        {
            return Ok(Some(modal));
        }
        let mut pending: Vec<_> = self
            .scene
            .root()
            .map(|id| (id, false))
            .into_iter()
            .collect();
        while let Some((id, children_visited)) = pending.pop() {
            let node = self.scene.node(id).unwrap();
            if matches!(node.kind, NodeKind::Popup(_)) {
                continue;
            }
            let flag = self.input_flags(heap, id)?;
            if !flag(NodeProperty::Visible)? {
                continue;
            }
            if children_visited {
                if flag(NodeProperty::Modal)? {
                    return Ok(Some(id));
                }
            } else {
                pending.push((id, true));
                pending.extend(node.children.iter().map(|&id| (id, false)));
            }
        }
        Ok(None)
    }

    pub fn has_handlers(&self) -> bool {
        let mut pending: Vec<_> = self.scene.root().into_iter().collect();
        while let Some(id) = pending.pop() {
            let node = self.scene.node(id).unwrap();
            if self.handles[&id].properties.interaction_listening
                || match &node.kind {
                    NodeKind::Text(_) => matches!(
                        self.handles[&id].source,
                        NodeSource::Text {
                            listening: true,
                            ..
                        }
                    ),
                    NodeKind::Slider { .. }
                    | NodeKind::ScrollBar(_)
                    | NodeKind::Toggle { .. }
                    | NodeKind::Radio { .. }
                    | NodeKind::TextInput { .. } => true,
                    NodeKind::Button { listening, .. } => *listening,
                    NodeKind::Popup(popup) => popup.listening || popup.hint.is_some(),
                    NodeKind::Input {
                        bindings,
                        keyboard,
                        pointer,
                        wheel,
                        ..
                    } => *keyboard || *pointer || *wheel || !bindings.is_empty(),
                    _ => false,
                }
            {
                return true;
            }
            pending.extend(node.children.iter().copied());
        }
        false
    }
}

fn validate_virtual_props(props: &NodeProps) -> Result<(), AdapterError> {
    if props.height.is_some()
        || props.max_height.is_some()
        || props.stretch.axis(reel_ui::kurbo::Axis::Vertical)
        || props.x != 0.
        || props.y != 0.
        || props.rotation != 0.
        || props.scale_x != 1.
        || props.scale_y != 1.
        || props.anchor_x != 0.
        || props.anchor_y != 0.
    {
        return Err(AdapterError::Input(
            "virtual list requires natural height and no local transform; transform its scroll instead",
        ));
    }
    Ok(())
}

mod transfer;
mod tree;

use input::{binding as input_binding, value as input_value};
use transfer::reparent;
use tree::{add, clear, move_child, remove};

pub(super) type Handler = aside_host::NativeHandler<StageBinding, AdapterError>;

// Each #[native] module supplies both the author contract and its handler.
// Link by symbol without constructing the declarations again for each session.
macro_rules! stage_natives {
    ($($native:ident),+ $(,)?) => {
        pub(super) fn bindings() -> impl Iterator<Item = NativeBinding<Handler>> {
            [$($native::binding()),+].into_iter()
        }
    };
}
stage_natives!(
    add,
    remove,
    clear,
    input_binding,
    input_value,
    move_child,
    reparent,
);

pub(super) mod property_values;
mod text_fades;
pub(super) use property_values::{
    boolean, button_kind, color, mask_offset, nonnegative, number, positive, read_source,
    read_source_rect, validate_background, validate_blend, validate_byte_index, validate_callback,
    validate_color, validate_dimension, validate_effect_resolution_scale, validate_font_weight,
    validate_invert, validate_layout_property, validate_mask, validate_mask_offset,
    validate_mask_progress, validate_nonnegative, validate_number, validate_opacity,
    validate_optional_number, validate_reveal, validate_stretch, validate_text_align,
    validate_text_fit, validate_text_props, validate_text_spacing, validate_writing_mode,
    validation, writing_mode,
};
use property_values::{read_props, validate_label, validate_positive};
