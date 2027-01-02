// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Portable semantic frame compiler targeting backend-neutral render plans.
use crate::bridge::{Candidate, CandidateKey, RecordedSource};
use crate::resources::{ResourceHandle, ResourceSnapshot};
use crate::{
    app::{GroupMetadata, PresentedGeometryView, VisualLayerKind},
    core::{PaintImageMask, WidgetId},
    imaging::{
        self, Composite, Filter, MaskMode,
        record::{self, Clip, Command, Draw, Geometry, Scene},
    },
    kurbo::{Affine, PathEl, Rect, Stroke, Vec2},
    peniko::{self, Brush, Gradient, ImageBrush, Style},
};
use reel_core::identity::{FrameId, SurfaceEpoch};
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    mem::size_of,
    ops::Range,
    sync::{Arc, Weak},
};

mod commands;
pub(crate) use build::CompiledFragmentCache;
pub(crate) use commands::Buffer;
pub use commands::{CommandRef, Commands, FrameOpHeader, OpRef};
mod archive;
mod blend;
pub use blend::{BlendMode, GroupComposite};
mod feedback;
pub use feedback::{FeedbackCapture, FeedbackSnapshot, FrameFeedback};
mod retained;
mod wire;
pub use archive::{
    RestoreProgress, RetainedAsset, RetainedAssetKind, RetainedRestore, SavedRetainedScene,
};
pub use retained::{FrameTransition, RetainBuild, RetainError, RetainedScene, SceneTransition};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameInfo {
    pub logical_size: [f64; 2],
    pub physical_size: [u32; 2],
}
#[derive(Clone, Copy, Debug)]
pub struct StepBudget {
    pub max_commands: u32,
    pub max_units: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuildProgress {
    pub complete: bool,
    pub commands: u32,
    pub units: u64,
    pub minimum_units: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordLocation {
    pub fragment: usize,
    pub command: usize,
    pub mask_depth: usize,
    pub owner: WidgetId,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildErrorKind {
    Capacity,
    InvalidRecord,
    UnsupportedRecord,
    MissingGroupMetadata,
    MissingResource { blob_id: u64 },
    MissingExternal { token: u64 },
    Cancelled,
    Incomplete,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildError {
    pub at: RecordLocation,
    pub kind: BuildErrorKind,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LocalId {
    Clip(record::ClipId),
    Group(record::GroupId),
    Draw(record::DrawId),
    Context(record::ContextId),
    None,
}
/// Scene IDs are local. The pair (source,local) is a frame mapping, never local alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandOrigin {
    pub source: u32,
    pub local: LocalId,
    pub at: RecordLocation,
}
/// Stable identity of an immutable recording, including an embedded mask scene.
///
/// Equality uses the root allocation and its complete mask path. The weak root
/// does not retain recording payloads. Consumers must check that it is live and
/// include resolved transforms, resources and drawing state in their cache keys.
/// This identity is process-local and is never written to retained archives.
#[derive(Clone, Debug)]
pub struct RecordingSource {
    root: Weak<Scene>,
    mask_path: Vec<record::MaskId>,
}
impl RecordingSource {
    /// Root recording; upgrading it also keeps every embedded mask scene alive.
    pub fn root(&self) -> &Weak<Scene> {
        &self.root
    }
    /// Mask IDs from the root to this source; empty for the root scene itself.
    pub fn mask_path(&self) -> &[record::MaskId] {
        &self.mask_path
    }
    /// Whether the original immutable recording still has a strong owner.
    pub fn is_live(&self) -> bool {
        self.root.strong_count() != 0
    }
}
impl PartialEq for RecordingSource {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.root, &other.root) && self.mask_path == other.mask_path
    }
}
impl Eq for RecordingSource {}
impl Hash for RecordingSource {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.root.as_ptr().hash(state);
        self.mask_path.hash(state);
    }
}
/// A command being built, or a command resolved from its frame.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameCommand<O = FrameOp> {
    /// Location within the source recording, omitted from drawing archives.
    #[serde(skip, default = "wire::origin")]
    pub origin: CommandOrigin,
    /// Operation and its payload.
    pub op: O,
}

/// The same paint order is used for construction, storage and replay.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum FrameOp<C = Clip, G = FrameGroup, T = FrameContext, D = FrameDraw> {
    PushClip(
        #[serde(
            serialize_with = "wire::save_clip",
            deserialize_with = "wire::load_clip",
            bound(
                serialize = "C: std::borrow::Borrow<Clip>",
                deserialize = "C: From<Clip>"
            )
        )]
        C,
    ),
    PopClip,
    PushGroup(G),
    PopGroup,
    PushContext(T),
    PopContext,
    Draw(D),
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ExternalDraw {
    pub resource: ResourceHandle,
    pub token: u64,
    #[serde(with = "wire::widget")]
    pub owner: WidgetId,
    pub local_bounds: Rect,
    pub content_to_window: Affine,
}
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MaskUse {
    pub mask: u32,
    pub transform: Affine,
}
/// Explicitly conservative. Unknown glyph outlines and flood effects remain unbounded;
/// a backend clamps these to its output target rather than trusting a layout rectangle.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum InkBounds {
    Empty,
    Rect(Rect),
    Unbounded,
}
impl InkBounds {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded, _) | (_, Self::Unbounded) => Self::Unbounded,
            (Self::Empty, b) => b,
            (a, Self::Empty) => a,
            (Self::Rect(a), Self::Rect(b)) => Self::Rect(a.union(b)),
        }
    }
    fn transformed(self, t: Affine) -> Self {
        match self {
            Self::Rect(r) => {
                let bounds = t.transform_rect_bbox(r);
                if bounds.is_finite() {
                    Self::Rect(bounds)
                } else {
                    Self::Unbounded
                }
            }
            other => other,
        }
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameImageMask {
    #[serde(with = "wire::mask_program")]
    pub program: Arc<crate::stage::MaskProgram>,
    pub images: Vec<ResourceHandle>,
    pub bounds: Rect,
    pub parameters: [f32; 5],
}
/// A frozen shader use; the resource descriptor supplies its immutable parameter
/// schema and output type. Values belong to this frame, while code remains leased.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameEffect {
    pub definition: crate::stage::effect::EffectDefinitionId,
    pub shader: ResourceHandle,
    pub values: Vec<crate::stage::effect::EffectValue>,
    /// Whole-image resource bindings retained by this frame's resource snapshot.
    pub images: Vec<ResourceHandle>,
    /// Finite output domain in the node's local logical coordinates.
    pub bounds: Rect,
    /// Invert clamped scalar coverage; preserved by retained scene archives.
    pub coverage_invert: bool,
    /// Linear output resolution multiplier in (0, 1].
    pub resolution_scale: f64,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameGroup {
    /// Live native feedback metadata; history pixels never enter retained files.
    #[serde(skip, default)]
    pub feedback: Option<FrameFeedback>,
    pub image_mask: Option<FrameImageMask>,
    pub effect: Option<FrameEffect>,
    /// Scalar shader coverage applied after the subtree's color effect.
    pub mask_effect: Option<FrameEffect>,
    #[serde(with = "wire::optional_clip")]
    pub clip: Option<Clip>,
    pub mask: Option<MaskUse>,
    #[serde(with = "wire::filters")]
    pub filters: Vec<Filter>,
    pub composite: GroupComposite,
    pub invert: f32,
    #[serde(with = "wire::widget")]
    pub owner: WidgetId,
    pub effect_to_target: Affine,
    pub ink_bounds: InkBounds,
}
/// One use of shared image pixels. Uniform tint travels in draw vertices;
/// appearance uses the same texture without an offscreen composition.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FrameImage {
    pub resource: ResourceHandle,
    /// Linear premultiplied RGBA multiplier, including its own alpha once.
    pub color: [f32; 4],
    /// Optional corner tint, sRGB adjustment and packed alpha layout.
    /// None uses the shared plain uniform.
    pub appearance: Option<ImageAppearance>,
    /// Optional source-pixel sampling window. Per-fragment padding preserves the
    /// original UV mapping while preventing bilinear reads from adjacent regions.
    pub source_rect: Option<Rect>,
}
mod sprites;
pub use sprites::{FrameSprite, FrameSprites, SpriteInstance, SpriteInstances};
mod mesh;
pub use mesh::{FrameMesh, ImageWarp, WarpOffsets};
mod image_color;
pub use image_color::{ImageAlphaLayout, ImageAppearance, ImageColorAdjustment};
/// Four linear premultiplied colors and their unit square in frame coordinates.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageColorGradient {
    pub colors: [[f32; 4]; 4],
    pub transform: Affine,
}
impl ImageColorGradient {
    pub fn transformed(mut self, transform: Affine) -> Self {
        self.transform = transform * self.transform;
        self
    }
}
pub type FrameBrush = Brush<ImageBrush<FrameImage>, Gradient>;
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum FrameDraw {
    Fill {
        transform: Affine,
        fill_rule: peniko::Fill,
        brush: FrameBrush,
        /// For images: local-to-source pixel sampling, permitting zero scale.
        brush_transform: Option<Affine>,
        #[serde(with = "wire::GeometryDef")]
        shape: Geometry,
        #[serde(with = "wire::CompositeDef")]
        composite: Composite,
    },
    Stroke {
        transform: Affine,
        stroke: Stroke,
        brush: FrameBrush,
        /// For images: local-to-source pixel sampling, permitting zero scale.
        brush_transform: Option<Affine>,
        #[serde(with = "wire::GeometryDef")]
        shape: Geometry,
        #[serde(with = "wire::CompositeDef")]
        composite: Composite,
    },
    GlyphRun(FrameGlyphRun),
    Sprites(FrameSprites),
    BlurredRoundedRect(#[serde(with = "wire::BlurredRectDef")] imaging::BlurredRoundedRect),
    /// A single image mapped onto a displaced grid, in painter order.
    Mesh(FrameMesh),
    /// A layer supplied by the host at its original position in paint order.
    External(ExternalDraw),
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameGlyphRun {
    pub font: ResourceHandle,
    pub font_index: u32,
    pub transform: Affine,
    pub glyph_transform: Option<Affine>,
    pub brush_transform: Option<Affine>,
    pub font_size: f32,
    /// Total synthetic increase in stroke thickness along each logical axis.
    /// Rasterizers convert this to per-side outline offsets after density scaling.
    pub font_embolden: Vec2,
    pub hint: bool,
    pub normalized_coords: Vec<imaging::NormalizedCoord>,
    pub style: Style,
    #[serde(with = "wire::glyphs")]
    pub glyphs: Vec<record::Glyph>,
    pub brush: FrameBrush,
    #[serde(with = "wire::CompositeDef")]
    pub composite: Composite,
}

impl FrameGlyphRun {
    /// Extract a glyph's vector outline in Y-down logical coordinates for CPU rasterization.
    pub fn glyph_outline(
        &self,
        resources: &ResourceSnapshot,
        glyph_id: u32,
    ) -> Option<crate::kurbo::BezPath> {
        use skrifa::{
            FontRef, MetadataProvider,
            instance::{LocationRef, NormalizedCoord, Size},
            outline::{DrawSettings, OutlinePen},
            prelude::GlyphId,
        };
        struct PathPen(crate::kurbo::BezPath);
        impl OutlinePen for PathPen {
            fn move_to(&mut self, x: f32, y: f32) {
                self.0.move_to((f64::from(x), -f64::from(y)));
            }
            fn line_to(&mut self, x: f32, y: f32) {
                self.0.line_to((f64::from(x), -f64::from(y)));
            }
            fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
                self.0.quad_to(
                    (f64::from(cx0), -f64::from(cy0)),
                    (f64::from(x), -f64::from(y)),
                );
            }
            fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
                self.0.curve_to(
                    (f64::from(cx0), -f64::from(cy0)),
                    (f64::from(cx1), -f64::from(cy1)),
                    (f64::from(x), -f64::from(y)),
                );
            }
            fn close(&mut self) {
                self.0.close_path();
            }
        }
        let lease = resources.lease(self.font)?;
        let crate::resources::ResourceView::Font(blob) = lease.view() else {
            return None;
        };
        let font = FontRef::from_index(blob.data(), self.font_index).ok()?;
        let outlines = font.outline_glyphs();
        let glyph = outlines.get(GlyphId::new(glyph_id))?;
        let coords: Vec<NormalizedCoord> = self
            .normalized_coords
            .iter()
            .map(|&c| NormalizedCoord::from_bits(c))
            .collect();
        let settings = DrawSettings::unhinted(Size::new(self.font_size), LocationRef::new(&coords));
        let mut pen = PathPen(crate::kurbo::BezPath::new());
        glyph.draw(settings, &mut pen).ok()?;
        Some(pen.0)
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum FrameContextKind {
    Label,
    Widget,
    ChildIndex,
    Slot,
    Named(String),
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum FrameContextValue {
    Str(String),
    U64(u64),
    I64(i64),
    Usize(usize),
    Bool(bool),
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameSourceLocation {
    pub file: String,
    pub line: u32,
    pub column: u32,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameContext {
    pub kind: FrameContextKind,
    pub value: FrameContextValue,
    pub source: Option<FrameSourceLocation>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameMask {
    #[serde(with = "wire::MaskModeDef")]
    pub mode: MaskMode,
    commands: Buffer,
}
impl FrameMask {
    /// Read the mask's command stream in its own coordinate space.
    pub fn commands(&self) -> Commands<'_> {
        self.commands.view()
    }
}
#[derive(Clone, Debug)]
pub struct RenderFrame {
    inner: Arc<FrameData>,
    feedback_capture: Option<FeedbackCapture>,
}
#[derive(Debug)]
struct FrameData {
    candidate: Arc<Candidate>,
    key: CandidateKey,
    info: FrameInfo,
    drawing: Arc<FrameDrawing>,
    subtrees: Vec<FrameSubtree>,
    transition_roots: Vec<Option<WidgetId>>,
    body_end: usize,
}
/// Precomputed per-fragment image and glyph demand summary for fast renderer planning.
#[derive(Clone, Debug)]
pub struct FragmentSummary {
    /// Command range of this fragment inside `FrameDrawing::commands`.
    pub commands: Range<usize>,
    /// Unique image handles referenced in this fragment paired with their command index.
    pub image_handles: smallvec::SmallVec<[(ResourceHandle, usize); 2]>,
    /// Command indices of `FrameDraw::GlyphRun` operations in this fragment.
    pub glyph_runs: smallvec::SmallVec<[usize; 2]>,
    /// Whether this fragment contains any `PushGroup`, `PopGroup`, or masks.
    pub has_groups_or_masks: bool,
}

/// Immutable drawing and resource ownership, independent of frame acceptance and input.
#[derive(Debug)]
pub struct FrameDrawing {
    commands: Buffer,
    recordings: Vec<Option<RecordingSource>>,
    fragments: Vec<FragmentSummary>,
    capture_exclusions: Vec<Range<usize>>,
    masks: BTreeMap<u32, Arc<FrameMask>>,
    resources: ResourceSnapshot,
    transitions: Vec<SceneTransition>,
    feedback_snapshots: Option<Arc<[Arc<FeedbackSnapshot>]>>,
    _feedback_capture: Option<FeedbackCapture>,
}
type FrameSubtree = crate::app::SubtreePaint;
impl FrameDrawing {
    /// Identity of this exact immutable drawing's feedback output for one owner.
    /// Retained drawings inherit selected identities; static archives clear them.
    pub fn feedback_snapshot(&self, owner: WidgetId) -> Option<&Arc<FeedbackSnapshot>> {
        self.feedback_snapshots
            .as_ref()?
            .iter()
            .find(|sample| sample.owner() == owner)
    }

    /// Keep completed feedback outputs needed by a pending readback alive.
    /// Acquire when selecting the presented frame, before newer frames replace it.
    /// This clones one metadata lease and contains no native handles or scenes.
    pub fn capture_feedback(&self) -> Option<FeedbackCapture> {
        self.feedback_snapshots
            .as_ref()
            .map(|samples| FeedbackCapture::new(samples.clone()))
    }

    /// Resolve a command's live recording identity and its local payload ID.
    ///
    /// Source indices only identify entries within this drawing. Compare the
    /// returned recording identities across frames instead. External commands,
    /// scope endings, expired recordings and restored archives return `None`.
    pub fn recording(&self, origin: CommandOrigin) -> Option<(&RecordingSource, LocalId)> {
        let source = self.recordings.get(origin.source as usize)?.as_ref()?;
        (origin.local != LocalId::None && source.is_live()).then_some((source, origin.local))
    }
    /// Per-fragment image and glyph demand summaries in paint order (empty for restored/retained drawings).
    pub fn fragments(&self) -> &[FragmentSummary] {
        &self.fragments
    }
    /// Sorted balanced command intervals omitted only during capture replay.
    pub fn capture_exclusions(&self) -> &[Range<usize>] {
        &self.capture_exclusions
    }
    /// Return the next retained command index when this command is excluded.
    pub fn capture_exclusion_end(&self, index: usize) -> Option<usize> {
        let slot = self
            .capture_exclusions
            .partition_point(|range| range.end <= index);
        self.capture_exclusions
            .get(slot)
            .filter(|range| range.start <= index)
            .map(|range| range.end)
    }
    /// Read this drawing in paint order.
    pub fn commands(&self) -> Commands<'_> {
        self.commands.view()
    }
    /// Allocated bytes in the main and mask command vectors, excluding nested payloads.
    pub fn command_capacity_bytes(&self) -> usize {
        self.commands.layout().1
            + self
                .masks
                .values()
                .map(|m| m.commands.layout().1)
                .sum::<usize>()
    }
    pub fn masks(&self) -> &BTreeMap<u32, Arc<FrameMask>> {
        &self.masks
    }
    pub fn resources(&self) -> &ResourceSnapshot {
        &self.resources
    }
    pub fn transitions(&self) -> &[SceneTransition] {
        &self.transitions
    }
}
impl RenderFrame {
    /// Pin completed feedback before presentation or native submission.
    /// Clones carry this lease through accepted, pending and in-flight ownership.
    /// Releasing the frame releases its lease; unselected recordings stay unpinned.
    pub fn retain_feedback(&mut self) {
        if self.feedback_capture.is_none() {
            self.feedback_capture = self.drawing().capture_feedback();
        }
    }

    pub fn drawing(&self) -> &FrameDrawing {
        &self.inner.drawing
    }
    pub fn key(&self) -> CandidateKey {
        self.inner.key.clone()
    }
    pub fn frame_id(&self) -> FrameId {
        self.inner.key.frame_id()
    }
    pub fn surface_epoch(&self) -> SurfaceEpoch {
        self.inner.key.surface_epoch()
    }
    pub fn info(&self) -> FrameInfo {
        self.inner.info
    }
    pub fn geometry(&self) -> &PresentedGeometryView {
        &self.inner.candidate.geometry
    }
    /// Borrow commands from the current drawing.
    pub fn commands(&self) -> Commands<'_> {
        self.inner.drawing.commands()
    }
    pub fn masks(&self) -> &BTreeMap<u32, Arc<FrameMask>> {
        &self.inner.drawing.masks
    }
    pub fn resources(&self) -> &ResourceSnapshot {
        &self.inner.drawing.resources
    }
    /// Capacity of this frame's command arrays and payloads, including masks
    /// and recording metadata. Excludes pixel buffers, prior scenes and input geometry.
    pub fn storage_bytes(&self) -> u64 {
        let d = self.drawing();
        let payloads = d
            .commands()
            .iter()
            .chain(d.masks.values().flat_map(|mask| mask.commands().iter()))
            .map(retained::command_payload_bytes)
            .sum::<u64>();
        let metadata = size_of::<FrameData>()
            + size_of::<FrameDrawing>()
            + self.inner.subtrees.capacity() * size_of::<FrameSubtree>()
            + self.inner.transition_roots.capacity() * size_of::<Option<WidgetId>>()
            + d.fragments.capacity() * size_of::<FragmentSummary>()
            + d.fragments
                .iter()
                .map(|f| {
                    let mut bytes = 0;
                    if f.image_handles.spilled() {
                        bytes += f.image_handles.capacity() * size_of::<(ResourceHandle, usize)>();
                    }
                    if f.glyph_runs.spilled() {
                        bytes += f.glyph_runs.capacity() * size_of::<usize>();
                    }
                    bytes
                })
                .sum::<usize>()
            + d.recordings.capacity() * size_of::<Option<RecordingSource>>()
            + d.recordings
                .iter()
                .flatten()
                .map(|r| r.mask_path.capacity() * size_of::<record::MaskId>())
                .sum::<usize>()
            + d.capture_exclusions.capacity() * size_of::<Range<usize>>()
            + d.masks.len() * size_of::<FrameMask>()
            + d.transitions.capacity() * size_of::<SceneTransition>()
            + d.feedback_snapshots.as_ref().map_or(0, |items| {
                items.len() * (size_of::<FeedbackSnapshot>() + size_of::<Arc<FeedbackSnapshot>>())
            });
        (d.command_capacity_bytes() + metadata) as u64 + payloads
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeKind {
    Clip,
    Group,
}
mod build;

mod validation;
use validation::{finite, inflate_aa, valid_composite, validate_op};
fn filter_chain(group: &record::Group) -> Option<&[Filter]> {
    use imaging::filter::FilterEffects;
    match &group.filters {
        FilterEffects::Chain(filters) => Some(filters),
        FilterEffects::Graph(_) => None,
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ImagePaint {
    pub(crate) color: [f32; 4],
    pub(crate) appearance: Option<ImageAppearance>,
    pub(crate) resource: Option<crate::resources::ResourceImageBrush>,
    pub(crate) sampling_transform: bool,
    pub(crate) source_rect: Option<Rect>,
}
impl Default for ImagePaint {
    fn default() -> Self {
        Self {
            color: [1.; 4],
            appearance: None,
            resource: None,
            sampling_transform: false,
            source_rect: None,
        }
    }
}
impl ImagePaint {
    pub(crate) fn is_default(self) -> bool {
        self.color == [1.; 4]
            && self.appearance.is_none()
            && self.resource.is_none()
            && !self.sampling_transform
            && self.source_rect.is_none()
    }
}
/// Frame images store local-to-source maps, including constant source axes.
/// Other brush kinds retain the Painter transform convention.
fn image_sampling_transform(
    brush: &imaging::Brush,
    transform: Option<Affine>,
    paint: ImagePaint,
) -> Result<Option<Affine>, BuildErrorKind> {
    if (matches!(brush, imaging::Brush::Image(_)) || paint.resource.is_some())
        && !paint.sampling_transform
    {
        transform
            .map(|transform| {
                if transform.determinant() == 0. {
                    Err(BuildErrorKind::InvalidRecord)
                } else {
                    Ok(transform.inverse())
                }
            })
            .transpose()
    } else {
        Ok(transform)
    }
}

fn frame_brush(
    b: &imaging::Brush,
    resources: &ResourceSnapshot,
    paint: ImagePaint,
) -> Result<FrameBrush, BuildErrorKind> {
    let ImagePaint {
        color: image_color,
        appearance: image_appearance,
        resource: image_resource,
        ..
    } = paint;
    if let Some(binding) = image_resource {
        if !matches!(b, imaging::Brush::Solid(_)) {
            return Err(BuildErrorKind::InvalidRecord);
        }
        if !resources.contains_image(binding.resource) {
            return Err(BuildErrorKind::InvalidRecord);
        }
        return Ok(Brush::Image(ImageBrush {
            image: FrameImage {
                resource: binding.resource,
                color: image_color,
                appearance: image_appearance,
                source_rect: paint.source_rect,
            },
            sampler: binding.sampler,
        }));
    }
    Ok(match b {
        imaging::Brush::Solid(c) => Brush::Solid(*c),
        imaging::Brush::Gradient(g) => Brush::Gradient(g.clone()),
        imaging::Brush::Image(i) => {
            let imaging::Image::Raster(image) = &i.image else {
                return Err(BuildErrorKind::InvalidRecord);
            };
            Brush::Image(ImageBrush {
                image: FrameImage {
                    resource: resources
                        .image(image)
                        .ok_or(BuildErrorKind::MissingResource {
                            blob_id: image.data.id(),
                        })?,
                    color: image_color,
                    appearance: image_appearance,
                    source_rect: paint.source_rect,
                },
                sampler: i.sampler,
            })
        }
    })
}
fn transformed_clip(c: &Clip, t: Affine) -> Clip {
    let mut clip = c.clone();
    let (Clip::Fill { transform, .. } | Clip::Stroke { transform, .. }) = &mut clip;
    *transform = t * *transform;
    clip
}
fn make_op(
    scene: &Scene,
    c: &Command,
    t: Affine,
    meta: Option<GroupMetadata>,
    mask: Option<MaskUse>,
    paint: ImagePaint,
    resources: &ResourceSnapshot,
) -> Result<(LocalId, FrameOp), BuildErrorKind> {
    Ok(match c {
        Command::PushClip(id) => (
            LocalId::Clip(*id),
            FrameOp::PushClip(transformed_clip(scene.clip(*id), t)),
        ),
        Command::PopClip => (LocalId::None, FrameOp::PopClip),
        Command::PopGroup => (LocalId::None, FrameOp::PopGroup),
        Command::PopContext => (LocalId::None, FrameOp::PopContext),
        Command::PushGroup(id) => {
            let g = scene.group(*id);
            let GroupMetadata {
                owner,
                effect_transform: effect,
                image_mask,
                effect: prepared_effect,
                mask_effect: prepared_mask,
                feedback,
                invert,
                blend,
                ..
            } = meta.ok_or(BuildErrorKind::MissingGroupMetadata)?;
            let prepare_effect = |value: crate::core::PaintEffect, coverage: bool| {
                let valid = resources.lease(value.shader.handle()).is_some_and(|lease|
                    matches!(lease.view(), crate::resources::ResourceView::EffectShader { descriptor, .. }
                        if descriptor.matches_instance(&value.instance)
                            && (!coverage || descriptor.output == crate::stage::effect::EffectType::Float)));
                if !valid
                    || !value.bounds.is_finite()
                    || !(value.resolution_scale > 0. && value.resolution_scale <= 1.)
                    || value.images.len() != value.instance.textures().len()
                    || value.images.iter().any(|image| {
                        resources
                            .lease(image.handle())
                            .and_then(|lease| lease.image_descriptor())
                            .is_none()
                    })
                {
                    return Err(BuildErrorKind::InvalidRecord);
                }
                Ok(FrameEffect {
                    definition: value.instance.definition(),
                    shader: value.shader.handle(),
                    values: value.instance.values().to_vec(),
                    images: value.images.iter().map(|image| image.handle()).collect(),
                    bounds: value.bounds,
                    coverage_invert: value.coverage_invert,
                    resolution_scale: value.resolution_scale,
                })
            };
            let prepared_effect = prepared_effect
                .map(|value| prepare_effect(value, false))
                .transpose()?;
            let prepared_mask = prepared_mask
                .map(|value| prepare_effect(value, true))
                .transpose()?;
            let image_mask = image_mask
                .map(|mask| {
                    if !mask.bounds.is_finite()
                        || mask.parameters.iter().any(|n| !n.is_finite())
                        || mask.images.len() != mask.program.sources().len()
                    {
                        return Err(BuildErrorKind::InvalidRecord);
                    }
                    let mut images = Vec::with_capacity(mask.images.len());
                    for image in mask.images.iter() {
                        if !resources.contains_image(image.handle()) {
                            return Err(BuildErrorKind::InvalidRecord);
                        }
                        images.push(image.handle());
                    }
                    Ok(FrameImageMask {
                        program: mask.program,
                        images,
                        bounds: mask.bounds,
                        parameters: mask.parameters,
                    })
                })
                .transpose()?;
            if !invert.is_finite()
                || !(0. ..=1.).contains(&invert)
                || !finite(effect)
                || !valid_composite(g.composite)
                || mask.is_some_and(|m| !finite(m.transform))
            {
                return Err(BuildErrorKind::InvalidRecord);
            }
            (
                LocalId::Group(*id),
                FrameOp::PushGroup(FrameGroup {
                    feedback,
                    image_mask,
                    effect: prepared_effect,
                    mask_effect: prepared_mask,
                    clip: g.clip.as_ref().map(|c| transformed_clip(c, t)),
                    mask,
                    filters: filter_chain(g)
                        .ok_or(BuildErrorKind::InvalidRecord)?
                        .to_vec(),
                    composite: GroupComposite {
                        alpha: g.composite.alpha,
                        blend: blend.unwrap_or_else(|| g.composite.blend.into()),
                    },
                    invert,
                    owner,
                    effect_to_target: effect,
                    ink_bounds: InkBounds::Empty,
                }),
            )
        }
        Command::PushContext(id) => {
            let c = scene.context(*id).as_ref(scene);
            (
                LocalId::Context(*id),
                FrameOp::PushContext(FrameContext {
                    kind: match c.kind {
                        imaging::ContextKindRef::Label => FrameContextKind::Label,
                        imaging::ContextKindRef::Widget => FrameContextKind::Widget,
                        imaging::ContextKindRef::ChildIndex => FrameContextKind::ChildIndex,
                        imaging::ContextKindRef::Slot => FrameContextKind::Slot,
                        imaging::ContextKindRef::Named(s) => FrameContextKind::Named(s.to_owned()),
                    },
                    value: match c.value {
                        imaging::ContextValueRef::Str(s) => FrameContextValue::Str(s.to_owned()),
                        imaging::ContextValueRef::U64(v) => FrameContextValue::U64(v),
                        imaging::ContextValueRef::I64(v) => FrameContextValue::I64(v),
                        imaging::ContextValueRef::Usize(v) => FrameContextValue::Usize(v),
                        imaging::ContextValueRef::Bool(v) => FrameContextValue::Bool(v),
                    },
                    source: c.source.map(|s| FrameSourceLocation {
                        file: s.file.to_owned(),
                        line: s.line,
                        column: s.column,
                    }),
                }),
            )
        }
        Command::Draw(id) => {
            let draw = match scene.draw_op(*id) {
                Draw::Fill {
                    transform,
                    fill_rule,
                    brush,
                    brush_transform,
                    shape,
                    composite,
                } => FrameDraw::Fill {
                    transform: t * *transform,
                    fill_rule: *fill_rule,
                    brush: frame_brush(brush, resources, paint)?,
                    brush_transform: image_sampling_transform(brush, *brush_transform, paint)?,
                    shape: shape.clone(),
                    composite: *composite,
                },
                Draw::Stroke {
                    transform,
                    stroke,
                    brush,
                    brush_transform,
                    shape,
                    composite,
                } => FrameDraw::Stroke {
                    transform: t * *transform,
                    stroke: stroke.clone(),
                    brush: frame_brush(brush, resources, paint)?,
                    brush_transform: image_sampling_transform(brush, *brush_transform, paint)?,
                    shape: shape.clone(),
                    composite: *composite,
                },
                Draw::GlyphRun(g) => FrameDraw::GlyphRun(FrameGlyphRun {
                    font: resources
                        .font(&g.font)
                        .ok_or(BuildErrorKind::MissingResource {
                            blob_id: g.font.data.id(),
                        })?,
                    font_index: g.font.index,
                    transform: t * g.transform,
                    glyph_transform: g.glyph_transform,
                    brush_transform: image_sampling_transform(
                        &g.brush,
                        g.brush_transform,
                        ImagePaint {
                            resource: None,
                            ..paint
                        },
                    )?,
                    font_size: g.font_size,
                    font_embolden: g.font_embolden,
                    hint: g.hint,
                    normalized_coords: g.normalized_coords.to_vec(),
                    style: g.style.clone(),
                    glyphs: g.glyphs.to_vec(),
                    brush: frame_brush(
                        &g.brush,
                        resources,
                        ImagePaint {
                            resource: None,
                            ..paint
                        },
                    )?,
                    composite: g.composite,
                }),
                Draw::BlurredRoundedRect(d) => {
                    FrameDraw::BlurredRoundedRect(imaging::BlurredRoundedRect {
                        transform: t * d.transform,
                        ..*d
                    })
                }
            };
            (LocalId::Draw(*id), FrameOp::Draw(draw))
        }
    })
}
fn validate_draw(d: &FrameDraw) -> Result<(), BuildErrorKind> {
    let (t, bt, c) = match d {
        FrameDraw::External(_) => return Err(BuildErrorKind::UnsupportedRecord),
        FrameDraw::Fill {
            transform,
            brush_transform,
            composite,
            ..
        }
        | FrameDraw::Stroke {
            transform,
            brush_transform,
            composite,
            ..
        } => (*transform, *brush_transform, *composite),
        FrameDraw::GlyphRun(g) => {
            if !g.font_size.is_finite()
                || g.font_size < 0.
                || !g.font_embolden.x.is_finite()
                || !g.font_embolden.y.is_finite()
                || g.glyph_transform.is_some_and(|t| !finite(t))
            {
                return Err(BuildErrorKind::InvalidRecord);
            }
            (g.transform, g.brush_transform, g.composite)
        }
        FrameDraw::BlurredRoundedRect(d) => (d.transform, None, d.composite),
        FrameDraw::Sprites(d) => (d.transform, None, d.composite),
        FrameDraw::Mesh(d) => (d.transform, Some(d.brush_transform), d.composite),
    };
    if finite(t) && bt.is_none_or(finite) && valid_composite(c) {
        Ok(())
    } else {
        Err(BuildErrorKind::InvalidRecord)
    }
}
