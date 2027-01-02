// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Author-owned scene composition, shared by the script host and presentation.
mod camera;
pub mod effect;
mod flow;
pub use flow::{FlowOptions, GridOptions, Justify};
mod image;
mod mask;
pub use camera::CameraView;
pub use image::{ImageSource, ImageStrip};
pub use mask::{MaskChannel, MaskOp, MaskProgram};
pub mod particles;
#[cfg(test)]
mod tests;

use crate::input::{ActionPhase, Binding};
use crate::kurbo::{Affine, Insets, Point, Size, Vec2};
use crate::peniko::Color;
use crate::properties::ObjectFit;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct ActionDefinition {
    pub name: Arc<str>,
    pub bindings: Vec<Binding>,
}

/// A validated immutable binding set. Replacing it starts a fresh input lifetime.
#[derive(Clone, Debug)]
pub struct InputBindings(Arc<[ActionDefinition]>);
impl PartialEq for InputBindings {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl std::ops::Deref for InputBindings {
    type Target = [ActionDefinition];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl InputBindings {
    pub fn new(actions: Vec<ActionDefinition>) -> Result<Self, crate::input::InvalidInput> {
        let mut names = BTreeSet::new();
        for action in &actions {
            if action.name.is_empty()
                || !names.insert(action.name.as_ref())
                || action.bindings.iter().any(|binding| !binding.is_valid())
            {
                return Err(crate::input::InvalidInput);
            }
        }
        Ok(Self(actions.into()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeAction {
    pub node: NodeId,
    pub action: Arc<str>,
    pub value: f32,
    pub phase: ActionPhase,
    /// Shared immutable mapping identifies events from a retired binding set.
    pub bindings: InputBindings,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeEvent {
    Link(NodeLink),
    Click(NodeClick),
    PopupDismiss(NodePopupDismiss),
    Action(NodeAction),
    Change(NodeChange),
    Interaction(NodeInteraction),
    Scroll(NodeScroll),
    VirtualList(NodeVirtualList),
    Pointer(NodePointer),
    Wheel(NodeWheel),
    Text(NodeText),
    Key(NodeKey),
}
#[derive(Clone, Debug, PartialEq)]
pub struct NodeLink {
    pub node: NodeId,
    pub id: Arc<str>,
    pub text: reel_core::text::Text,
}
/// A dismissal request routed through the popup's accepted presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodePopupDismiss {
    pub node: NodeId,
    pub reason: crate::widgets::PopupDismiss,
}

/// Floating presentation policy; the ordinary logical parent supplies the anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupView {
    pub placement: crate::widgets::PopupPlacement,
    pub offset: f64,
    pub listening: bool,
    /// Tooltip activation from the current anchor, or none for a regular popup.
    pub hint: Option<bool>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeScroll {
    /// True only for a newer user scroll or focus-navigation gesture.
    pub input: bool,
    pub node: NodeId,
    pub requested: Vec2,
    pub offset: Vec2,
    pub viewport: Size,
    pub content: Size,
}
/// A mounted row's place in the complete logical list. Offsets exclude list padding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualRow {
    pub node: NodeId,
    pub index: usize,
    pub offset: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualListNavigation {
    pub request: u64,
    pub ready: bool,
    /// Requested index identifies the UI gesture; resolved_index follows its key.
    pub index: usize,
    pub resolved_index: usize,
    pub forward: bool,
}
/// Compact author-stage projection; only these rows own mounted component trees.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualListView {
    pub revision: u64,
    pub total_height: f64,
    pub total_rows: usize,
    pub rows: Arc<[VirtualRow]>,
    pub navigation: Option<VirtualListNavigation>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualRowMeasurement {
    pub node: NodeId,
    pub height: f64,
}
/// Latest layout/input demand. Visible ranges and measurements use list content
/// coordinates; requested/offset/viewport belong to the nearest scroll owner.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeVirtualList {
    pub node: NodeId,
    pub scroll: NodeId,
    pub revision: u64,
    pub requested: Vec2,
    pub offset: Vec2,
    pub viewport: Size,
    /// Change in list-local vertical position per positive owner scroll pixel.
    pub scroll_scale: f64,
    /// Maximum legal vertical offset of the scroll owner after layout.
    pub scroll_limit: f64,
    pub width: f64,
    pub visible_start: f64,
    pub visible_end: f64,
    pub measurements: Arc<[VirtualRowMeasurement]>,
    pub retained: Arc<[NodeId]>,
    pub navigation: Option<VirtualListNavigation>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Pressed,
    Moved,
    Released,
    Cancelled,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodePointer {
    pub node: NodeId,
    pub position: Point,
    pub phase: PointerPhase,
    /// The node owns an active primary-button or touch drag after this event.
    pub dragging: bool,
}

/// Unconsumed wheel input: local accepted position and logical window-axis pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeWheel {
    pub node: NodeId,
    pub position: Point,
    pub delta: Vec2,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeKey {
    pub node: NodeId,
    pub event: crate::core::keyboard::KeyboardEvent,
    pub phase: ActionPhase,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeText {
    pub node: NodeId,
    pub event: crate::widgets::TextInputEvent,
}

/// Transient interaction shared by native input and author-owned visuals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractionState {
    pub hover: bool,
    pub pressed: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub disabled: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeInteraction {
    pub node: NodeId,
    pub state: InteractionState,
}

/// A user change to one stateful control. Range identifies the input configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeChange {
    pub node: NodeId,
    pub value: ControlValue,
    pub range: Option<crate::widgets::SliderRange>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlValue {
    Number(f64),
    Bool(bool),
    /// Activate the option from this accepted presentation revision.
    Selection(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleAppearance {
    Switch,
    Checkbox,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct NodeId(pub u64);

/// One activation routed by the UI through accepted presentation geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeClick {
    pub node: NodeId,
}

/// Text-editor-only display and input policy. Common typography remains in `NodeProps`.
#[derive(Clone, Debug, PartialEq)]
pub struct TextInputOptions {
    /// None represents an empty hint without allocating an empty string.
    pub placeholder: Option<Arc<str>>,
    pub read_only: bool,
    /// Display grapheme bullets while keeping value and selection in source UTF-8.
    pub password: bool,
    pub selection_color: [u8; 4],
    pub caret_color: Option<[u8; 4]>,
    pub selection: crate::widgets::TextSelection,
    /// Only authoritative selection changes advance this revision; local feedback does not.
    pub selection_revision: u64,
    pub pending_edit: bool,
    /// User commits require host filtering before subsequent edits can replay.
    pub filter_edits: bool,
    pub replay: Option<Arc<crate::widgets::TextInputReplay>>,
}
impl Default for TextInputOptions {
    fn default() -> Self {
        Self {
            placeholder: None,
            read_only: false,
            password: false,
            selection_color: [60, 120, 220, 95],
            caret_color: None,
            selection: Default::default(),
            selection_revision: 0,
            pending_edit: false,
            filter_edits: false,
            replay: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "image projection shares grid storage and updates the weight inline without allocating per frame"
)]
pub enum NodeKind {
    Particles(particles::ParticleNode),
    Text(reel_core::text::Text),
    TextInput {
        value: Arc<str>,
        multiline: bool,
        options: TextInputOptions,
    },
    Button {
        label: Option<String>,
        listening: bool,
        /// Request keyboard focus on pointer press; false preserves its current owner.
        /// Navigation and explicit focus participation follow focusable.
        focus_on_pointer: bool,
        /// Participate in navigation and explicit focus; pointer input remains enabled.
        focusable: bool,
    },
    Slider {
        value: f64,
        range: crate::widgets::SliderRange,
        listening: bool,
        art: SliderArt,
    },
    /// A determinate read-only progress display with optional overlay children.
    ProgressBar {
        value: f64,
        max: f64,
    },
    Toggle {
        label: Option<String>,
        value: bool,
        listening: bool,
        appearance: ToggleAppearance,
    },
    Radio {
        label: Option<String>,
        selected: bool,
        group: Option<crate::core::SelectionGroupId>,
        /// Changes only when the option's identity changes, not for hover/value updates.
        revision: u64,
        /// Tab controls reuse radio value proposals with an independent navigation group.
        tabs: Option<crate::core::TabNavigation>,
    },
    /// An ordered strip of ordinary images, drawn in a single layout rectangle.
    ImageStrip(Arc<ImageStrip>),
    Image {
        source: ImageSource,
        /// Native resource alpha or top-half color with bottom-half encoded red coverage.
        alpha_layout: crate::frame::ImageAlphaLayout,
        /// Visible-color pixel window; None selects the alpha layout's whole color region.
        source_rect: Option<crate::kurbo::Rect>,
        /// Per-draw filtering; nearest and linear share the same source resource.
        sampling: crate::peniko::ImageQuality,
        fit: ObjectFit,
        /// Nine-slice borders in source pixels, or ordinary object-fit drawing.
        slice: Option<Insets>,
        /// Logical border width per source pixel when nine-slice drawing is enabled.
        slice_scale: f64,
        repeat: [bool; 2],
        tile_scale: f64,
        corner_colors: Option<[Color; 4]>,
        /// Four local content points, ordered from top-left clockwise.
        corners: Option<std::sync::Arc<[crate::kurbo::Point; 4]>>,
        /// Optional weighted image grid. Only the painted vertices move.
        warp: Option<crate::frame::ImageWarp>,
        /// Shared-texture color adjustment applied after the image's tint colors.
        adjustment: crate::frame::ImageColorAdjustment,
        slice_center: bool,
        /// Author constructor location, retained through later source changes.
        origin: Option<Arc<str>>,
    },
    /// Author input scope with ordinary children. Keyboard callbacks or
    /// keyboard/gamepad bindings make the scope focusable and eligible as the
    /// unfocused input fallback. Pointer-only scopes preserve keyboard focus.
    Input {
        bindings: InputBindings,
        listening: bool,
        keyboard: bool,
        pointer: bool,
        wheel: bool,
    },
    Scroll {
        axis: crate::widgets::ScrollAxis,
        overscroll: crate::widgets::ScrollOverscroll,
        follow_end: bool,
        align: crate::widgets::ScrollAlign,
        offset: Vec2,
        snap_y: Option<f64>,
    },
    /// Native scrollbar over borrowed scroll metrics; children are visual wrappers.
    ScrollBar(crate::widgets::ScrollBarView),
    Camera(CameraView),
    CameraPlane {
        distance: f64,
    },
    Popup(PopupView),
    Row(FlowOptions),
    Column(FlowOptions),
    Grid(GridOptions),
    VirtualList(VirtualListView),
    Stack,
    /// Window-space pointer appearance, owned as an ordinary child subtree.
    Cursor,
}

/// Scene children that replace the slider's built-in visuals.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SliderArt {
    pub track: Option<NodeId>,
    pub thumb: Option<NodeId>,
    pub thumb_width: f64,
}

/// Axes filled from the parent's content box after its size has been measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stretch {
    #[default]
    None,
    X,
    Y,
    Both,
}
impl Stretch {
    pub fn axis(self, axis: crate::kurbo::Axis) -> bool {
        matches!(
            (self, axis),
            (Self::Both, _)
                | (Self::X, crate::kurbo::Axis::Horizontal)
                | (Self::Y, crate::kurbo::Axis::Vertical)
        )
    }
}

/// Four-sided layout padding in logical pixels, ordered `(top, right, bottom, left)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EdgeInsets {
    /// Top inset in logical pixels.
    pub top: f64,
    /// Right inset in logical pixels.
    pub right: f64,
    /// Bottom inset in logical pixels.
    pub bottom: f64,
    /// Left inset in logical pixels.
    pub left: f64,
}

impl EdgeInsets {
    /// Zero padding on all four sides.
    pub const ZERO: Self = Self::all(0.);

    /// Uniform padding on all four sides.
    pub const fn all(value: f64) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Symmetric vertical (`top`/`bottom`) and horizontal (`left`/`right`) padding.
    pub const fn vh(vertical: f64, horizontal: f64) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    /// Explicit padding ordered `(top, right, bottom, left)`.
    pub const fn new(top: f64, right: f64, bottom: f64, left: f64) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Total horizontal padding (`left + right`).
    pub fn horizontal(self) -> f64 {
        self.left + self.right
    }

    /// Total vertical padding (`top + bottom`).
    pub fn vertical(self) -> f64 {
        self.top + self.bottom
    }

    /// Total padding along the requested layout axis.
    pub fn axis_sum(self, axis: crate::kurbo::Axis) -> f64 {
        match axis {
            crate::kurbo::Axis::Horizontal => self.horizontal(),
            crate::kurbo::Axis::Vertical => self.vertical(),
        }
    }

    /// Top-left content origin offset `(left, top)`.
    pub fn origin(self) -> Vec2 {
        Vec2::new(self.left, self.top)
    }

    /// Shrink `size` by the horizontal and vertical padding, clamped to zero.
    pub fn size_down(self, size: Size) -> Size {
        Size::new(
            (size.width - self.horizontal()).max(0.),
            (size.height - self.vertical()).max(0.),
        )
    }

    /// Expand `size` by the horizontal and vertical padding.
    pub fn size_up(self, size: Size) -> Size {
        Size::new(
            size.width + self.horizontal(),
            size.height + self.vertical(),
        )
    }
}

/// Background paint for a stage node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StageBackground {
    /// Solid sRGB RGBA color.
    Solid([u8; 4]),
    /// Two-color linear gradient in the node's border box.
    LinearGradient {
        /// Starting stop color in sRGB RGBA.
        from: [u8; 4],
        /// Ending stop color in sRGB RGBA.
        to: [u8; 4],
        /// Direction in clockwise degrees.
        angle: f64,
    },
}

/// Drop shadow painted behind a stage node's border box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxShadow {
    /// Horizontal offset in logical pixels.
    pub x: f64,
    /// Vertical offset in logical pixels.
    pub y: f64,
    /// Nonnegative Gaussian blur radius in logical pixels.
    pub blur: f64,
    /// Spread expansion (positive) or contraction (negative) in logical pixels.
    pub spread: f64,
    /// Shadow color in sRGB RGBA.
    pub color: [u8; 4],
}

/// Pointer hit-testing participation policy for a stage node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerEvents {
    /// Participate in pointer hit-testing normally.
    #[default]
    Auto,
    /// Opt out of pointer hit-testing so underlying elements receive hover and clicks.
    None,
}

/// Accessibility identity supplied by a native composition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NodeSemantics {
    #[default]
    Generic,
    TabList,
    Tab,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeProps {
    /// Semantic role supplied by the owning native composition.
    pub semantics: NodeSemantics,
    /// Positive weights share the remaining row/column space. Zero keeps intrinsic sizing.
    pub flex: f64,
    pub x: f64,
    pub y: f64,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub max_width: Option<f64>,
    pub max_height: Option<f64>,
    pub align_x: f64,
    pub align_y: f64,
    pub stretch: Stretch,
    pub opacity: f64,
    /// Subtree inversion in encoded sRGB, preserving alpha.
    pub invert: f64,
    /// Previous completed feedback output over the current effect/inversion result.
    /// Finite 0..1; zero disables and releases transient history.
    pub feedback_alpha: f64,
    /// Freeze the native 60 Hz feedback clock, retaining its previous pixels.
    pub feedback_paused: bool,
    /// Blend the completed subtree with its backdrop.
    pub blend: crate::frame::BlendMode,
    pub visible: bool,
    /// Prepare mounted image/effect sources in spare capacity, including hidden descendants.
    /// Include this subtree in stage captures; ordinary presentation is unchanged.
    pub capture_included: bool,
    pub enabled: bool,
    /// Pointer hit-testing participation policy (`auto` or `none`).
    pub pointer_events: PointerEvents,
    /// A visible subtree owns input until hidden, removed, or superseded in paint order.
    pub modal: bool,
    pub clip: bool,
    /// Draw built-in control decorations; authored children are unaffected.
    pub decorated: bool,
    /// Visible UTF-8 byte prefix; full text is always used for layout.
    pub reveal: Option<usize>,
    /// Optional grapheme opacity wavefront; None disables fading.
    pub reveal_fade: Option<f64>,
    /// UTF-8 byte origin of the opacity wavefront.
    pub reveal_fade_from: usize,
    /// Opacity difference between adjacent logical graphemes.
    pub reveal_fade_step: f64,
    /// Independent main-text opacity ranges, intersected with the legacy wavefront.
    /// Author projection validates at most 32 ranges; progress changes only painting.
    pub reveal_fades: Arc<[crate::core::RevealFadeRange]>,
    pub gap: f64,
    pub padding: EdgeInsets,
    pub font_size: f64,
    pub font_weight: f64,
    pub letter_spacing: f64,
    pub word_spacing: f64,
    /// Shared font-family list; presentation clones retain the same immutable text.
    pub font: Arc<str>,
    pub text_align: crate::TextAlign,
    /// Physical paragraph axes; displayed text uses mixed Unicode orientation.
    pub writing_mode: crate::WritingMode,
    /// Soft wrapping for text and text-area nodes; explicit newlines are retained.
    /// Text-input nodes remain single-line.
    pub text_wrap: bool,
    pub line_height: f64,
    /// Fit the full caption before applying paint-only reveal.
    pub text_fit: crate::core::TextFit,
    pub text_outline: f64,
    pub text_outline_color: [u8; 4],
    /// Logical shadow offset. Two zero components disable the shadow.
    pub text_shadow_x: f64,
    pub text_shadow_y: f64,
    pub text_shadow_color: [u8; 4],
    pub color: [u8; 4],
    /// Immutable foreground paint; explicit inline colors take precedence.
    pub text_gradient: Option<crate::core::TextGradient>,
    /// Solid color or linear gradient background; `None` leaves the background transparent.
    pub background: Option<StageBackground>,
    /// Optional drop shadow painted behind the node's border box.
    pub box_shadow: Option<BoxShadow>,
    /// Nonnegative inside-border width in logical pixels; painting clamps it to half the short edge.
    /// Decorations retain the layout and hit rectangle; padding controls the content inset.
    pub border_width: f64,
    /// Solid border color; ignored when border_width is zero.
    pub border_color: [u8; 4],
    /// Nonnegative radius shared by the background and border, in logical pixels.
    pub corner_radius: f64,
    pub rotation: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub anchor_x: f64,
    pub anchor_y: f64,
    /// Whole-image threshold mask in the node's local layout rectangle.
    pub mask: Option<Arc<MaskProgram>>,
    /// Transform the completed subtree before its group opacity, mask and blend.
    /// Scalar results are coverage; RGBA results are linear premultiplied color.
    pub effect: Option<Arc<effect::EffectInstance>>,
    /// Linear output resolution multiplier in (0, 1]; bilinear reconstruction
    /// preserves the effect's logical coordinates and input subtree resolution.
    pub effect_resolution_scale: f64,
    /// A scalar compiled effect evaluated in the final group mask stage.
    pub mask_effect: Option<Arc<effect::EffectInstance>>,
    pub appearance_origin: Option<Arc<str>>,
    pub mask_progress: f64,
    pub mask_softness: f64,
    pub mask_invert: bool,
    pub mask_x: f64,
    pub mask_y: f64,
}
impl Default for NodeProps {
    fn default() -> Self {
        static FONT: std::sync::LazyLock<Arc<str>> =
            std::sync::LazyLock::new(|| Arc::from("system-ui"));
        Self {
            semantics: NodeSemantics::Generic,
            flex: 0.,
            x: 0.,
            y: 0.,
            width: None,
            height: None,
            max_width: None,
            max_height: None,
            align_x: 0.,
            align_y: 0.,
            stretch: Stretch::None,
            opacity: 1.,
            invert: 0.,
            feedback_alpha: 0.,
            feedback_paused: false,
            blend: Default::default(),
            visible: true,
            capture_included: true,
            enabled: true,
            pointer_events: PointerEvents::Auto,
            modal: false,
            clip: false,
            decorated: true,
            reveal: None,
            reveal_fade: None,
            reveal_fade_from: 0,
            reveal_fade_step: 0.,
            reveal_fades: Arc::default(),
            gap: 0.,
            padding: EdgeInsets::ZERO,
            font_size: 24.,
            font_weight: 400.,
            letter_spacing: 0.,
            word_spacing: 0.,
            font: FONT.clone(),
            text_align: crate::TextAlign::Start,
            writing_mode: crate::WritingMode::HorizontalTb,
            text_wrap: true,
            line_height: 1.2,
            text_fit: crate::core::TextFit::None,
            text_outline: 0.,
            text_outline_color: [0, 0, 0, 255],
            text_shadow_x: 0.,
            text_shadow_y: 0.,
            text_shadow_color: [0, 0, 0, 255],
            color: [255; 4],
            text_gradient: None,
            background: None,
            box_shadow: None,
            border_width: 0.,
            border_color: [255; 4],
            corner_radius: 0.,
            rotation: 0.,
            scale_x: 1.,
            scale_y: 1.,
            anchor_x: 0.,
            anchor_y: 0.,
            mask: None,
            effect: None,
            effect_resolution_scale: 1.,
            mask_effect: None,
            appearance_origin: None,
            mask_progress: 1.,
            mask_softness: 0.06,
            mask_invert: false,
            mask_x: 0.,
            mask_y: 0.,
        }
    }
}

impl NodeProps {
    /// Map the layout box's anchor to x/y in its parent's layout coordinates.
    /// The same affine is consumed by painting, clipping and presented geometry.
    pub fn transform(&self, size: Size) -> Affine {
        Affine::translate((self.x, self.y))
            * Affine::rotate(self.rotation.to_radians())
            * Affine::scale_non_uniform(self.scale_x, self.scale_y)
            * Affine::translate((-self.anchor_x * size.width, -self.anchor_y * size.height))
    }
}

impl NodeKind {
    fn is_container(&self) -> bool {
        matches!(
            self,
            Self::Camera(_)
                | Self::CameraPlane { .. }
                | Self::Popup(_)
                | Self::Row(_)
                | Self::Column(_)
                | Self::Grid(_)
                | Self::VirtualList(_)
                | Self::Scroll { .. }
                | Self::Stack
                | Self::Cursor
                | Self::Button { .. }
                | Self::Slider { .. }
                | Self::ProgressBar { .. }
                | Self::ScrollBar(_)
                | Self::Toggle { .. }
                | Self::Radio { .. }
                | Self::Input { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StageNode {
    pub id: NodeId,
    pub kind: NodeKind,
    pub props: NodeProps,
    pub children: Vec<NodeId>,
    pub parent: Option<NodeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageError {
    RetiredNode,
    AlreadyParented,
    NotParented,
    DuplicateChild,
    IdentityExhausted,
    NotContainer,
    Cycle,
    Index,
}
impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for StageError {}

/// Process-local projection identity; restoring a stage starts a new identity.
#[derive(Clone, Default, Debug)]
pub struct StageIdentity(Arc<()>);
impl PartialEq for StageIdentity {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for StageIdentity {}

/// Revisions of the node itself and of its child order or descendants.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NodeRevision {
    pub properties: u64,
    pub children: u64,
}

#[derive(Debug)]
struct StoredNode {
    node: StageNode,
    revision: NodeRevision,
}
impl std::ops::Deref for StoredNode {
    type Target = StageNode;
    fn deref(&self) -> &StageNode {
        &self.node
    }
}
impl std::ops::DerefMut for StoredNode {
    fn deref_mut(&mut self) -> &mut StageNode {
        &mut self.node
    }
}
impl From<StageNode> for StoredNode {
    fn from(node: StageNode) -> Self {
        Self {
            node,
            revision: NodeRevision::default(),
        }
    }
}

#[derive(Default, Debug)]
pub struct Stage {
    root: Option<NodeId>,
    nodes: BTreeMap<NodeId, StoredNode>,
    // Sorted identities; adoption retains capacity for later component construction.
    detached_roots: Vec<NodeId>,
    next_id: u64,
    revision: u64,
    topology_revision: u64,
    identity: StageIdentity,
    popup_count: usize,
}
impl Stage {
    /// Whether floating nodes exist; ordinary stages keep the direct modal traversal.
    pub fn has_popups(&self) -> bool {
        self.popup_count != 0
    }
    pub fn root(&self) -> Option<NodeId> {
        self.root
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Changes when mounted parent/child relationships or the root change.
    pub fn topology_revision(&self) -> u64 {
        self.topology_revision
    }
    pub fn identity(&self) -> &StageIdentity {
        &self.identity
    }
    pub fn node_revision(&self, id: NodeId) -> Option<NodeRevision> {
        self.nodes.get(&id).map(|node| node.revision)
    }
    pub fn node(&self, id: NodeId) -> Option<&StageNode> {
        self.nodes.get(&id).map(|node| &node.node)
    }
    pub fn nodes(&self) -> impl Iterator<Item = &StageNode> {
        self.nodes.values().map(|node| &node.node)
    }
    /// Unmounted component roots in increasing identity order, without scanning nodes.
    pub fn detached_roots(
        &self,
    ) -> impl ExactSizeIterator<Item = NodeId> + DoubleEndedIterator + '_ {
        self.detached_roots.iter().copied()
    }
    fn require_detached(&self, id: NodeId) -> Result<(), StageError> {
        let node = self.nodes.get(&id).ok_or(StageError::RetiredNode)?;
        if node.parent.is_some() || self.root == Some(id) {
            return Err(StageError::AlreadyParented);
        }
        Ok(())
    }
    fn remove_detached_root(&mut self, id: NodeId) {
        if let Ok(index) = self.detached_roots.binary_search(&id) {
            self.detached_roots.remove(index);
        }
    }
    fn adopt_roots(&mut self, children: &BTreeSet<NodeId>) {
        if children.len() == 1 {
            self.remove_detached_root(*children.first().unwrap());
        } else if !children.is_empty() {
            // Merge sorted identities once instead of shifting the vector for
            // every child in a large component construction.
            let mut children = children.iter().peekable();
            self.detached_roots.retain(|root| {
                while children.peek().is_some_and(|child| **child < *root) {
                    children.next();
                }
                if children.peek().copied() == Some(root) {
                    children.next();
                    false
                } else {
                    true
                }
            });
        }
    }
    fn changed(&mut self, id: NodeId, children: bool) {
        self.revision = self.revision.wrapping_add(1);
        let node = self.nodes.get_mut(&id).unwrap();
        node.revision.properties = self.revision;
        if children {
            self.topology_revision = self.topology_revision.wrapping_add(1);
            node.revision.children = self.revision;
        }
        let mut parent = node.parent;
        while let Some(id) = parent {
            let node = self.nodes.get_mut(&id).unwrap();
            node.revision.children = self.revision;
            parent = node.parent;
        }
    }
    /// Clock changes do not clone the immutable emission collection.
    pub fn set_particle_time(&mut self, id: NodeId, time: f64) -> Result<(), StageError> {
        let node = self.nodes.get_mut(&id).ok_or(StageError::RetiredNode)?;
        let NodeKind::Particles(particles) = &mut node.kind else {
            return Err(StageError::NotContainer);
        };
        if particles.time != time {
            particles.time = time;
            self.changed(id, false);
        }
        Ok(())
    }
    pub fn set_particle_batches(
        &mut self,
        id: NodeId,
        batches: particles::ParticleBatches,
    ) -> Result<(), StageError> {
        let node = self.nodes.get_mut(&id).ok_or(StageError::RetiredNode)?;
        let NodeKind::Particles(particles) = &mut node.kind else {
            return Err(StageError::NotContainer);
        };
        if particles.batches != batches {
            particles.batches = batches;
            self.changed(id, false);
        }
        Ok(())
    }

    pub fn next_identity(&self) -> Result<NodeId, StageError> {
        self.next_id
            .checked_add(1)
            .map(NodeId)
            .ok_or(StageError::IdentityExhausted)
    }

    /// Reconstruct detached nodes in increasing identity order. Attach children
    /// with `add` and publish the root only after the candidate is complete.
    pub fn restore_node(
        &mut self,
        id: NodeId,
        kind: NodeKind,
        props: NodeProps,
    ) -> Result<(), StageError> {
        if id.0 <= self.next_id {
            return Err(StageError::DuplicateChild);
        }
        self.insert_detached(id, kind, props, Vec::new());
        Ok(())
    }

    fn insert_detached(
        &mut self,
        id: NodeId,
        kind: NodeKind,
        props: NodeProps,
        children: Vec<NodeId>,
    ) {
        self.next_id = id.0;
        self.popup_count += usize::from(matches!(kind, NodeKind::Popup(_)));
        self.nodes.insert(
            id,
            StageNode {
                id,
                kind,
                props,
                children,
                parent: None,
            }
            .into(),
        );
        self.detached_roots.push(id);
    }

    /// Keep explicitly supplied component roots in authored order. An expression
    /// may also yield an already attached descendant of one of those roots.
    /// This does not detach, adopt, or retire anything.
    pub fn composition_roots(&self, candidates: &[NodeId]) -> Result<Vec<NodeId>, StageError> {
        let mut supplied = BTreeSet::new();
        let mut all_detached = true;
        for &id in candidates {
            let node = self.nodes.get(&id).ok_or(StageError::RetiredNode)?;
            if !supplied.insert(id) {
                return Err(StageError::DuplicateChild);
            }
            all_detached &= node.parent.is_none() && self.root != Some(id);
        }
        if all_detached {
            return Ok(candidates.to_vec());
        }
        let mut roots = Vec::new();
        let mut resolved = BTreeMap::new();
        let mut path = Vec::new();
        for &id in candidates {
            path.clear();
            let mut current = id;
            let root = loop {
                if let Some(&root) = resolved.get(&current) {
                    break root;
                }
                if self.root == Some(current) {
                    return Err(StageError::AlreadyParented);
                }
                path.push(current);
                match self.nodes[&current].parent {
                    Some(parent) => current = parent,
                    None => break current,
                }
            };
            if !supplied.contains(&root) {
                return Err(StageError::AlreadyParented);
            }
            for &ancestor in &path {
                resolved.insert(ancestor, root);
            }
            if id == root {
                roots.push(id);
            }
        }
        Ok(roots)
    }

    /// Adopts each child exactly once. Constructing a detached tree does not
    /// change the displayed stage revision.
    pub fn create(
        &mut self,
        kind: NodeKind,
        props: NodeProps,
        children: Vec<NodeId>,
    ) -> Result<NodeId, StageError> {
        let mut seen = BTreeSet::new();
        for &child in &children {
            self.require_detached(child)?;
            if !seen.insert(child) {
                return Err(StageError::DuplicateChild);
            }
        }
        let id = self.next_identity()?;
        self.adopt_roots(&seen);
        for child in &children {
            self.nodes.get_mut(child).unwrap().parent = Some(id);
        }
        self.insert_detached(id, kind, props, children);
        Ok(id)
    }

    pub fn update(
        &mut self,
        id: NodeId,
        kind: NodeKind,
        props: NodeProps,
    ) -> Result<(), StageError> {
        let node = self.nodes.get_mut(&id).ok_or(StageError::RetiredNode)?;
        if node.kind != kind || node.props != props {
            self.popup_count -= usize::from(matches!(node.kind, NodeKind::Popup(_)));
            self.popup_count += usize::from(matches!(kind, NodeKind::Popup(_)));
            node.kind = kind;
            node.props = props;
            self.changed(id, false);
        }
        Ok(())
    }

    fn check_cycle(&self, parent: NodeId, child: NodeId) -> Result<(), StageError> {
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if id == child {
                return Err(StageError::Cycle);
            }
            ancestor = self.nodes[&id].parent;
        }
        Ok(())
    }

    /// Insert one detached component, keeping every existing node identity.
    pub fn add(&mut self, parent: NodeId, child: NodeId, index: usize) -> Result<(), StageError> {
        self.add_with(parent, child, index, || Ok(()))
    }

    /// Validate the insertion, prepare the caller's ownership edge, then attach.
    /// A preparation failure leaves the stage unchanged.
    pub fn add_with<E: From<StageError>>(
        &mut self,
        parent: NodeId,
        child: NodeId,
        index: usize,
        prepare: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let container = self.nodes.get(&parent).ok_or(StageError::RetiredNode)?;
        if !container.kind.is_container() {
            return Err(StageError::NotContainer.into());
        }
        if index > container.children.len() {
            return Err(StageError::Index.into());
        }
        self.require_detached(child)?;
        self.check_cycle(parent, child)?;
        prepare()?;
        self.nodes
            .get_mut(&parent)
            .unwrap()
            .children
            .insert(index, child);
        self.nodes.get_mut(&child).unwrap().parent = Some(parent);
        self.remove_detached_root(child);
        self.changed(parent, true);
        self.nodes.get_mut(&child).unwrap().revision.properties = self.revision;
        Ok(())
    }

    /// Transfer an attached subtree without retiring any node. After validation,
    /// pass the old parent, original index and final index to the host so it can
    /// update its ownership edges before the stage publishes the new order.
    pub fn reparent_with<E: From<StageError>>(
        &mut self,
        child: NodeId,
        parent: NodeId,
        index: Option<usize>,
        prepare: impl FnOnce(NodeId, usize, usize) -> Result<(), E>,
    ) -> Result<(), E> {
        let previous = self
            .nodes
            .get(&child)
            .ok_or(StageError::RetiredNode)?
            .parent
            .ok_or(StageError::NotParented)?;
        let destination = self.nodes.get(&parent).ok_or(StageError::RetiredNode)?;
        if !destination.kind.is_container() {
            return Err(StageError::NotContainer.into());
        }
        let same_parent = previous == parent;
        if !same_parent {
            self.check_cycle(parent, child)?;
        }
        let remaining = destination.children.len() - usize::from(same_parent);
        let index = index.unwrap_or(remaining);
        if index > remaining {
            return Err(StageError::Index.into());
        }
        let position = self.nodes[&previous]
            .children
            .iter()
            .position(|&id| id == child)
            .unwrap();
        if same_parent && position == index {
            return Ok(());
        }
        prepare(previous, position, index)?;
        if same_parent {
            let children = &mut self.nodes.get_mut(&parent).unwrap().children;
            if position < index {
                children[position..=index].rotate_left(1);
            } else {
                children[index..=position].rotate_right(1);
            }
        } else {
            self.nodes
                .get_mut(&previous)
                .unwrap()
                .children
                .remove(position);
            self.nodes
                .get_mut(&parent)
                .unwrap()
                .children
                .insert(index, child);
            self.nodes.get_mut(&child).unwrap().parent = Some(parent);
            self.changed(previous, true);
        }
        self.changed(parent, true);
        self.nodes.get_mut(&child).unwrap().revision.properties = self.revision;
        Ok(())
    }

    /// Validate a complete child order, accepting retained children and detached roots.
    pub fn validate_children(&self, parent: NodeId, children: &[NodeId]) -> Result<(), StageError> {
        self.changed_children(parent, children).map(drop)
    }

    // A published order already owns each child exactly once. For a new order
    // the uniqueness check also gives us the set needed to retire old children.
    fn changed_children(
        &self,
        parent: NodeId,
        children: &[NodeId],
    ) -> Result<Option<BTreeSet<NodeId>>, StageError> {
        let container = self.nodes.get(&parent).ok_or(StageError::RetiredNode)?;
        if !container.kind.is_container() {
            return Err(StageError::NotContainer);
        }
        if container.children == children {
            return Ok(None);
        }
        let mut ancestors = BTreeSet::new();
        let mut current = Some(parent);
        while let Some(id) = current {
            ancestors.insert(id);
            current = self.nodes[&id].parent;
        }
        let mut seen = BTreeSet::new();
        for &child in children {
            let node = self.nodes.get(&child).ok_or(StageError::RetiredNode)?;
            if ancestors.contains(&child) {
                return Err(StageError::Cycle);
            }
            if node.parent.is_some_and(|p| p != parent) || self.root == Some(child) {
                return Err(StageError::AlreadyParented);
            }
            if !seen.insert(child) {
                return Err(StageError::DuplicateChild);
            }
        }
        Ok(Some(seen))
    }

    /// Reorder/adopt children atomically; only absent subtrees are retired.
    pub fn reconcile_children(
        &mut self,
        parent: NodeId,
        children: Vec<NodeId>,
    ) -> Result<Vec<NodeId>, StageError> {
        let Some(retained) = self.changed_children(parent, &children)? else {
            return Ok(Vec::new());
        };
        self.adopt_roots(&retained);
        for &child in &children {
            let node = self.nodes.get_mut(&child).unwrap();
            if node.parent != Some(parent) {
                node.parent = Some(parent);
                node.revision.properties = self.revision.wrapping_add(1);
            }
        }
        let mut removed =
            std::mem::replace(&mut self.nodes.get_mut(&parent).unwrap().children, children);
        removed.retain(|child| !retained.contains(child));
        let retired = self.remove_trees(removed);
        self.changed(parent, true);
        Ok(retired)
    }

    /// Remove a component from its parent or the stage and retire its full tree.
    pub fn remove(&mut self, node: NodeId) -> Result<Vec<NodeId>, StageError> {
        let parent = self.nodes.get(&node).ok_or(StageError::RetiredNode)?.parent;
        if let Some(parent) = parent {
            let children = &mut self.nodes.get_mut(&parent).unwrap().children;
            children.remove(children.iter().position(|&child| child == node).unwrap());
            self.changed(parent, true);
        } else if self.root == Some(node) {
            self.root = None;
        } else {
            self.remove_detached_root(node);
        }
        if parent.is_none() {
            self.revision = self.revision.wrapping_add(1);
            self.topology_revision = self.topology_revision.wrapping_add(1);
        }
        Ok(self.remove_trees(vec![node]))
    }

    /// Keep the container, retiring only the children it currently owns.
    pub fn clear_children(&mut self, parent: NodeId) -> Result<Vec<NodeId>, StageError> {
        let node = self.nodes.get_mut(&parent).ok_or(StageError::RetiredNode)?;
        if !node.kind.is_container() {
            return Err(StageError::NotContainer);
        }
        if node.children.is_empty() {
            return Ok(Vec::new());
        }
        let children = std::mem::take(&mut node.children);
        let retired = self.remove_trees(children);
        self.changed(parent, true);
        Ok(retired)
    }

    /// Commit a complete new root and return retired identities to its owner.
    pub fn replace(&mut self, root: NodeId) -> Result<Vec<NodeId>, StageError> {
        if self.root == Some(root) {
            return Ok(Vec::new());
        }
        self.require_detached(root)?;
        let retired = self.clear();
        self.root = Some(root);
        self.remove_detached_root(root);
        self.revision = self.revision.wrapping_add(1);
        self.topology_revision = self.topology_revision.wrapping_add(1);
        Ok(retired)
    }

    /// Retire a detached subtree whose script owner has disappeared.
    pub fn discard(&mut self, root: NodeId) -> Result<Vec<NodeId>, StageError> {
        self.require_detached(root)?;
        self.remove_detached_root(root);
        Ok(self.remove_trees(vec![root]))
    }

    fn remove_trees(&mut self, mut pending: Vec<NodeId>) -> Vec<NodeId> {
        // Pop roots in authored order, then keep the existing depth-first
        // retirement order inside each subtree. Reuse the old child vector.
        pending.reverse();
        let mut retired = Vec::with_capacity(pending.len());
        while let Some(id) = pending.pop() {
            let node = self.nodes.remove(&id).expect("owned stage subtree").node;
            self.popup_count -= usize::from(matches!(node.kind, NodeKind::Popup(_)));
            pending.extend(node.children);
            retired.push(id);
        }
        retired
    }
    pub fn clear(&mut self) -> Vec<NodeId> {
        match self.root.take() {
            Some(root) => {
                self.revision = self.revision.wrapping_add(1);
                self.topology_revision = self.topology_revision.wrapping_add(1);
                self.remove_trees(vec![root])
            }
            None => Vec::new(),
        }
    }
}
