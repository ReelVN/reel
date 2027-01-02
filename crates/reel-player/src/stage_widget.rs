//! Persistent widgets for the shared author stage. Property edits keep widget identities.
use reel_ui::{
    accesskit::{Node, Role},
    core::*,
    imaging::Painter,
    kurbo::{Axis, Insets, Point, Rect, Size, Vec2},
    layout::{LenDef, LenReq, Length, SizeDef},
    peniko::Color,
    properties::{
        Background, BorderColor, BorderWidth, ContentColor, CornerRadius, ThumbColor, ThumbRadius,
        TrackColor, TrackThickness,
    },
    resources::{EffectShaderFormat, ResourceLease},
    stage::{
        ControlValue, InteractionState, NodeChange, NodeClick, NodeEvent, NodeId, NodeInteraction,
        NodeKind, NodeProps, NodeRevision, NodeText, NodeVirtualList, Stage, StageIdentity,
        VirtualListNavigation, VirtualRowMeasurement,
    },
    widgets::{
        ButtonBehavior, Image, Label, ScrollAxis, ScrollState, Slider, SliderMoved, TextInput,
        TextInputEvent,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

/// Selection authorized by the UI's accepted-frame group navigation. Deferred
/// navigation completes outside the synchronous keyboard/pointer dispatch span.
#[derive(Debug)]
pub(crate) struct NavigationSelection(pub NodeChange);
mod changes;
mod feedback;
mod flow;
mod image_demand;
mod image_strip;
pub(crate) use image_strip::ImageViewport;
use image_strip::StripWindow;
mod resource_index;
use resource_index::ResourceIndexCache;
pub(crate) use resource_index::{ImageRequests, ResourceIndex};
mod input;
pub(crate) mod popup;
#[cfg(test)]
mod projection_tests;
mod scroll;
mod scrollbar;
mod selection;
#[cfg(test)]
mod tests;
mod virtual_images;
mod virtual_list;
use input::NodeInput;
use virtual_list::VirtualListState;

#[derive(Clone, Default)]
pub(crate) struct StageView {
    pub revision: u64,
    pub presentation_request: u64,
    pub feedback: bool,
    pub(crate) identity: Option<StageIdentity>,
    root: Option<Arc<SceneNode>>,
    popups: Option<Arc<[popup::PopupSource]>>,
    image_index: Arc<ResourceIndexCache>,
    layout_images: LayoutImages,
    pub resources: Arc<[ResourceLease]>,
}
#[derive(Clone, Default)]
enum LayoutImages {
    #[default]
    Unresolved,
    Resolved(u64, EffectShaderFormat),
    // Geometry may be queried again after a gesture. Keep the missing rows of
    // this exact projection even if the loader has since received new pixels.
    Partial(Arc<BTreeSet<NodeId>>),
}
#[derive(Clone, PartialEq)]
struct SceneProperties {
    id: NodeId,
    kind: NodeKind,
    props: NodeProps,
}
impl SceneProperties {
    // Layout containers share the same children when their algorithm changes.
    // Other roles own dedicated controls, gestures or virtual navigation.
    fn widget_key(&self) -> (NodeId, Option<std::mem::Discriminant<NodeKind>>) {
        let role = match self.kind {
            NodeKind::Stack
            | NodeKind::Row(_)
            | NodeKind::Column(_)
            | NodeKind::Grid(_)
            | NodeKind::Scroll { .. } => None,
            _ => Some(std::mem::discriminant(&self.kind)),
        };
        (self.id, role)
    }
}
#[derive(Clone, Copy, Default)]
struct SceneSummary {
    image: bool,
    strip: bool,
    input: bool,
    virtual_list: bool,
    popup: bool,
    modal: Option<NodeId>,
}
#[derive(Clone)]
struct SceneNode {
    node: Arc<SceneProperties>,
    revision: NodeRevision,
    children: Arc<[Arc<SceneNode>]>,
    children_summary: SceneSummary,
    image_branch: bool,
    input_branch: bool,
    virtual_list_branch: bool,
    modal: Option<NodeId>,
    images: Arc<SceneImages>,
}
static NO_IMAGES: LazyLock<Arc<SceneImages>> = LazyLock::new(Arc::default);
static EMPTY_CHILDREN: LazyLock<Arc<[Arc<SceneNode>]>> = LazyLock::new(Arc::default);
static EMPTY_RESOURCES: LazyLock<Arc<[ResourceLease]>> = LazyLock::new(Arc::default);
#[derive(Clone)]
struct ResolvedEffect {
    shader: ResourceLease,
    images: Arc<[ResourceLease]>,
}
impl ResolvedEffect {
    fn resolve(
        effect: &reel_ui::stage::effect::EffectInstance,
        images: &BTreeMap<String, ResourceLease>,
        format: EffectShaderFormat,
    ) -> Option<Self> {
        let shader = images.get(&format.asset_path(effect.definition()))?.clone();
        let images = effect
            .textures()
            .iter()
            .map(|source| images.get(source.as_ref()).cloned())
            .collect::<Option<Vec<_>>>()?
            .into();
        Some(Self { shader, images })
    }
    fn leases(&self) -> impl Iterator<Item = &ResourceLease> {
        std::iter::once(&self.shader).chain(self.images.iter())
    }
    fn paint(
        &self,
        instance: &Arc<reel_ui::stage::effect::EffectInstance>,
        bounds: Rect,
        coverage_invert: bool,
        resolution_scale: f64,
    ) -> PaintEffect {
        PaintEffect {
            instance: instance.clone(),
            shader: self.shader.clone(),
            images: self.images.to_vec(),
            bounds,
            coverage_invert,
            resolution_scale,
        }
    }
}
impl PartialEq for ResolvedEffect {
    fn eq(&self, other: &Self) -> bool {
        self.leases()
            .map(ResourceLease::handle)
            .eq(other.leases().map(ResourceLease::handle))
    }
}
#[derive(Clone, Default)]
struct SceneImages {
    effect: Option<ResolvedEffect>,
    mask_effect: Option<ResolvedEffect>,
    image_resource: Option<ResourceLease>,
    strip: Arc<[(usize, ResourceLease)]>,
    mask_images: Arc<[ResourceLease]>,
    layout_size: Option<Size>,
}
impl SceneImages {
    fn empty() -> Self {
        Self {
            effect: None,
            mask_effect: None,
            image_resource: None,
            strip: NO_IMAGES.strip.clone(),
            mask_images: NO_IMAGES.mask_images.clone(),
            layout_size: None,
        }
    }

    fn same_effects(&self, other: &Self) -> bool {
        self.effect == other.effect
            && self.mask_effect == other.mask_effect
            && (Arc::ptr_eq(&self.mask_images, &other.mask_images)
                || self
                    .mask_images
                    .iter()
                    .map(ResourceLease::handle)
                    .eq(other.mask_images.iter().map(ResourceLease::handle)))
    }

    fn same_resource(&self, other: &Self) -> bool {
        let pages = |(index, lease): &(usize, ResourceLease)| (*index, lease.handle());
        self.image_resource.as_ref().map(ResourceLease::handle)
            == other.image_resource.as_ref().map(ResourceLease::handle)
            && (Arc::ptr_eq(&self.strip, &other.strip)
                || self
                    .strip
                    .iter()
                    .map(pages)
                    .eq(other.strip.iter().map(pages)))
    }

    fn resource_size(&self) -> Option<[u32; 2]> {
        self.image_resource
            .as_ref()
            .and_then(ResourceLease::image_size)
    }
}

impl PartialEq for SceneImages {
    fn eq(&self, other: &Self) -> bool {
        self.same_resource(other)
            && self.same_effects(other)
            && self.layout_size == other.layout_size
    }
}
impl SceneNode {
    fn has_own_resources(&self) -> bool {
        matches!(
            self.node.kind,
            NodeKind::Image { .. } | NodeKind::ImageStrip(_) | NodeKind::Particles(_)
        ) || self.node.props.mask.is_some()
            || self.node.props.effect.is_some()
            || self.node.props.mask_effect.is_some()
    }
    fn has_fixed_image_size(&self) -> bool {
        match self.node.kind {
            NodeKind::Image { source_rect, .. } => {
                source_rect.is_some()
                    || (self.node.props.width.is_some() && self.node.props.height.is_some())
            }
            _ => false,
        }
    }
    fn needs_intrinsic_image_size(&self) -> bool {
        matches!(self.node.kind, NodeKind::Image { .. }) && !self.has_fixed_image_size()
    }
    fn popup_branch(&self) -> bool {
        matches!(self.node.kind, NodeKind::Popup(_)) || self.children_summary.popup
    }
    fn image_visible(&self, parent_visible: bool, parent_enabled: bool, has_parent: bool) -> bool {
        parent_visible
            && self.node.props.visible
            && (!matches!(self.node.kind, NodeKind::Popup(_))
                || (has_parent && parent_enabled && self.node.props.enabled))
    }
    fn physical_children(&self) -> impl DoubleEndedIterator<Item = &Arc<SceneNode>> {
        self.children
            .iter()
            .filter(|child| !matches!(child.node.kind, NodeKind::Popup(_)))
    }
    fn image_size(&self) -> Size {
        if let NodeKind::Image {
            source_rect: Some(rect),
            ..
        } = &self.node.kind
        {
            return rect.size();
        }
        let size = self
            .images
            .resource_size()
            .map(|[w, h]| Size::new(w.into(), h.into()))
            .or(self.images.layout_size)
            .unwrap_or(Size::ZERO);
        match &self.node.kind {
            NodeKind::Image { alpha_layout, .. } => alpha_layout.size(size),
            _ => size,
        }
    }
}
impl StageView {
    #[cfg(test)]
    pub fn capture(stage: &Stage) -> Self {
        Self::update(stage, None)
    }
    pub fn same_stage(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
    pub fn matches(&self, stage: &Stage) -> bool {
        self.identity.as_ref() == Some(stage.identity()) && self.revision == stage.revision()
    }
    /// Local feedback may change completed layout/appearance properties, while
    /// topology, control content and input ownership remain the committed ones.
    pub(crate) fn permits_feedback(&self, stage: &Stage) -> bool {
        fn visit(old: &SceneNode, stage: &Stage, id: NodeId) -> bool {
            let Some(node) = stage.node(id) else {
                return false;
            };
            let same_kind = match (&old.node.kind, &node.kind) {
                (
                    NodeKind::Scroll {
                        axis: a,
                        follow_end: b,
                        align: c,
                        ..
                    },
                    NodeKind::Scroll {
                        axis: x,
                        follow_end: y,
                        align: z,
                        ..
                    },
                ) => a == x && b == y && c == z,
                (a, b) => !changes::kind_content_changed(a, b),
            };
            old.node.id == id
                && same_kind
                && old.node.props.visible == node.props.visible
                && old.node.props.enabled == node.props.enabled
                && old.node.props.modal == node.props.modal
                && old.children.len() == node.children.len()
                && old
                    .children
                    .iter()
                    .zip(&node.children)
                    .all(|(old, id)| visit(old, stage, *id))
        }
        self.identity.as_ref() == Some(stage.identity())
            && self
                .root
                .as_ref()
                .zip(stage.root())
                .is_some_and(|(old, id)| visit(old, stage, id))
    }
    pub fn update(stage: &Stage, previous: Option<&Self>) -> Self {
        fn capture_node(stage: &Stage, id: NodeId, old: Option<&Arc<SceneNode>>) -> Arc<SceneNode> {
            let revision = stage.node_revision(id).expect("mounted stage node");
            let old = old.filter(|old| old.node.id == id);
            if let Some(old) = old
                && old.revision == revision
            {
                return old.clone();
            }
            let node = if let Some(old) = old
                && old.revision.properties == revision.properties
            {
                old.node.clone()
            } else {
                let source = stage.node(id).expect("mounted stage node");
                Arc::new(SceneProperties {
                    id,
                    kind: source.kind.clone(),
                    props: source.props.clone(),
                })
            };
            let children = if let Some(old) = old
                && old.revision.children == revision.children
            {
                old.children.clone()
            } else {
                let source = stage.node(id).expect("mounted stage node");
                if source.children.is_empty() {
                    EMPTY_CHILDREN.clone()
                } else {
                    let reordered = old
                        .filter(|old| {
                            !old.children
                                .iter()
                                .map(|n| n.node.id)
                                .eq(source.children.iter().copied())
                        })
                        .map(|old| {
                            old.children
                                .iter()
                                .map(|n| (n.node.id, n))
                                .collect::<hashbrown::HashMap<_, _>>()
                        });
                    source
                        .children
                        .iter()
                        .enumerate()
                        .map(|(index, &id)| {
                            let previous = match &reordered {
                                Some(children) => children.get(&id).copied(),
                                None => old.and_then(|old| old.children.get(index)),
                            };
                            capture_node(stage, id, previous)
                        })
                        .collect::<Arc<[_]>>()
                }
            };
            let children_summary = if let Some(old) = old
                && Arc::ptr_eq(&old.children, &children)
            {
                old.children_summary
            } else {
                children
                    .iter()
                    .fold(SceneSummary::default(), |mut summary, child| {
                        summary.image |= child.image_branch;
                        summary.strip |= child.children_summary.strip
                            || matches!(child.node.kind, NodeKind::ImageStrip(_));
                        summary.input |= child.input_branch;
                        summary.virtual_list |= child.virtual_list_branch;
                        summary.popup |= child.popup_branch();
                        if !matches!(child.node.kind, NodeKind::Popup(_)) {
                            summary.modal = child.modal.or(summary.modal);
                        }
                        summary
                    })
            };
            let has_image = matches!(
                node.kind,
                NodeKind::Image { .. } | NodeKind::ImageStrip(_) | NodeKind::Particles(_)
            );
            let has_resources = has_image
                || node.props.mask.is_some()
                || node.props.effect.is_some()
                || node.props.mask_effect.is_some();
            let image_branch = has_resources || children_summary.image;
            let input_branch =
                matches!(node.kind, NodeKind::Input { .. }) || children_summary.input;
            let virtual_list_branch =
                matches!(node.kind, NodeKind::VirtualList(_)) || children_summary.virtual_list;
            let modal = node
                .props
                .visible
                .then(|| {
                    children_summary
                        .modal
                        .or_else(|| node.props.modal.then_some(id))
                })
                .flatten();
            let images = if has_resources && let Some(old) = old {
                let mut images = old.images.clone();
                if !has_image
                    && matches!(
                        old.node.kind,
                        NodeKind::Image { .. } | NodeKind::ImageStrip(_) | NodeKind::Particles(_)
                    )
                {
                    let resolved = Arc::make_mut(&mut images);
                    resolved.image_resource = None;
                    resolved.strip = NO_IMAGES.strip.clone();
                    resolved.layout_size = None;
                }
                if node.props.mask.is_none() && !images.mask_images.is_empty() {
                    Arc::make_mut(&mut images).mask_images = NO_IMAGES.mask_images.clone();
                }
                if node.props.effect.is_none() && images.effect.is_some() {
                    Arc::make_mut(&mut images).effect = None;
                }
                if node.props.mask_effect.is_none() && images.mask_effect.is_some() {
                    Arc::make_mut(&mut images).mask_effect = None;
                }
                images
            } else {
                NO_IMAGES.clone()
            };
            Arc::new(SceneNode {
                node,
                revision,
                children,
                children_summary,
                image_branch,
                input_branch,
                virtual_list_branch,
                modal,
                images,
            })
        }
        let previous = previous.filter(|view| view.identity.as_ref() == Some(stage.identity()));
        let root = stage
            .root()
            .map(|id| capture_node(stage, id, previous.and_then(|v| v.root.as_ref())));
        let popups = popup::sources(root.as_ref(), previous, stage.has_popups());
        let image_index = previous
            .filter(|old| resource_index::same_inputs(root.as_ref(), old.root.as_ref()))
            .map_or_else(
                || Arc::new(ResourceIndexCache::default()),
                |old| old.image_index.clone(),
            );
        let layout_images = match previous {
            Some(old)
                if Arc::ptr_eq(&old.image_index, &image_index)
                    && matches!(old.layout_images, LayoutImages::Resolved(..)) =>
            {
                old.layout_images.clone()
            }
            _ => LayoutImages::Unresolved,
        };
        Self {
            revision: stage.revision(),
            identity: Some(stage.identity().clone()),
            presentation_request: 0,
            feedback: false,
            root,
            popups,
            image_index,
            layout_images,
            resources: previous
                .map_or_else(|| EMPTY_RESOURCES.clone(), |view| view.resources.clone()),
        }
    }
    pub fn input_scope(&self) -> (Option<NodeId>, Option<NodeId>) {
        (
            self.root.as_ref().map(|root| root.node.id),
            self.popups
                .as_deref()
                .unwrap_or_default()
                .iter()
                .rev()
                .filter(|popup| popup.popup().hint.is_none())
                .find_map(|popup| popup.root.modal)
                .or_else(|| {
                    self.root
                        .as_ref()
                        .filter(|root| !matches!(root.node.kind, NodeKind::Popup(_)))
                        .and_then(|root| root.modal)
                }),
        )
    }
    pub fn has_root(&self) -> bool {
        self.root.is_some()
    }
    pub fn resolve_metadata(&mut self, images: &crate::images::Images) {
        self.resolve_metadata_for(images, true)
    }
    pub(crate) fn resolve_layout_images(&mut self, images: &crate::images::Images) {
        if matches!(self.layout_images, LayoutImages::Resolved(revision, format)
                if revision == images.content_revision && format == images.shader_format)
        {
            return;
        }
        self.resolve_metadata_for(images, false)
    }
    fn resolve_metadata_for(&mut self, images: &crate::images::Images, required_only: bool) {
        let mut leases = Vec::new();
        let mut resources = hashbrown::HashSet::new();
        let mut retain = |lease: &ResourceLease| {
            if resources.insert(lease.handle()) {
                leases.push(lease.clone());
            }
        };
        resolve_image_nodes(&mut self.root, |node| {
            let mut resolved = SceneImages::empty();
            for (effect, destination) in [
                (&node.node.props.effect, &mut resolved.effect),
                (&node.node.props.mask_effect, &mut resolved.mask_effect),
            ] {
                let Some(effect) = effect else { continue };
                *destination =
                    ResolvedEffect::resolve(effect, &images.loaded, images.shader_format);
                for lease in destination.iter().flat_map(ResolvedEffect::leases) {
                    retain(lease);
                }
            }
            if let NodeKind::ImageStrip(art) = &node.node.kind
                && let Some(window) = images.stage.as_ref().and_then(|s| s.strip(node.node.id))
                && Arc::ptr_eq(&window.art, art)
            {
                resolved.strip = window
                    .pages
                    .clone()
                    .filter_map(|i| {
                        let lease = images.loaded.get(&art.sources[i])?;
                        retain(lease);
                        Some((i, lease.clone()))
                    })
                    .collect();
            }
            let mut image = image_resource(&node.node.kind);
            if let Some((source, _)) = image_source(&node.node.kind)
                && (!required_only || images.is_required(source))
            {
                image = images.loaded.get(source);
                if image.is_none()
                    && !required_only
                    && node.needs_intrinsic_image_size()
                    && let Some([width, height]) = images.pending_image_size(source)
                {
                    resolved.layout_size = Some(Size::new(width.into(), height.into()));
                }
            }
            if let Some(lease) = image {
                resolved.image_resource = Some(lease.clone());
                retain(lease);
            }
            if let Some(mask) = &node.node.props.mask {
                resolved.mask_images = mask
                    .sources()
                    .iter()
                    .filter_map(|source| {
                        let lease = images.loaded.get(source.as_ref())?;
                        retain(lease);
                        Some(lease.clone())
                    })
                    .collect();
            }
            resolved
        });
        self.resources = if leases.is_empty() {
            EMPTY_RESOURCES.clone()
        } else {
            leases.into()
        };
        self.refresh_popups();
        self.layout_images = LayoutImages::Resolved(images.content_revision, images.shader_format);
    }
}

/// Resource changes use the same persistent tree but remain independent of script revisions.
fn resolve_image_nodes(
    root: &mut Option<Arc<SceneNode>>,
    mut resolve: impl FnMut(&SceneNode) -> SceneImages,
) {
    fn visit(
        node: &Arc<SceneNode>,
        parent_visible: bool,
        parent_enabled: bool,
        has_parent: bool,
        resolve: &mut impl FnMut(&SceneNode) -> SceneImages,
    ) -> Option<Arc<SceneNode>> {
        if !node.image_branch {
            return None;
        }
        let visible = node.image_visible(parent_visible, parent_enabled, has_parent);
        let enabled = parent_enabled
            && node.node.props.enabled
            && !matches!(node.node.kind, NodeKind::Cursor);
        let next_images = if visible && node.has_own_resources() {
            let images = resolve(node);
            if images == *node.images {
                None
            } else if images == **NO_IMAGES {
                Some(NO_IMAGES.clone())
            } else {
                Some(Arc::new(images))
            }
        } else if Arc::ptr_eq(&node.images, &NO_IMAGES) || *node.images == **NO_IMAGES {
            None
        } else {
            Some(NO_IMAGES.clone())
        };
        let mut children = None;
        for (index, child) in node.children.iter().enumerate() {
            if !child.image_branch {
                continue;
            }
            if let Some(next) = visit(child, visible, enabled, true, resolve) {
                let changed = children.get_or_insert_with(|| node.children.clone());
                Arc::make_mut(changed)[index] = next;
            }
        }
        if next_images.is_none() && children.is_none() {
            return None;
        }
        let images = next_images.unwrap_or_else(|| node.images.clone());
        Some(Arc::new(SceneNode {
            node: node.node.clone(),
            revision: node.revision,
            children: children.unwrap_or_else(|| node.children.clone()),
            children_summary: node.children_summary,
            image_branch: node.image_branch,
            input_branch: node.input_branch,
            virtual_list_branch: node.virtual_list_branch,
            modal: node.modal,
            images,
        }))
    }
    if let Some(node) = root
        && let Some(next) = visit(node, true, true, false, &mut resolve)
    {
        *node = next;
    }
}

fn image_source(kind: &NodeKind) -> Option<(&str, Option<&str>)> {
    match kind {
        NodeKind::Image { source, origin, .. }
            if !source.is_empty() && source.lease().is_none() =>
        {
            Some((source.key(), origin.as_deref()))
        }
        NodeKind::Particles(batch) => Some((&batch.source, batch.origin.as_deref())),
        _ => None,
    }
}

fn image_resource(kind: &NodeKind) -> Option<&ResourceLease> {
    if let NodeKind::Image { source, .. } = kind {
        source.lease()
    } else {
        None
    }
}

pub(crate) struct StageWidget {
    nodes: hashbrown::HashMap<NodeId, WidgetId>,
    root: Option<WidgetPod<SceneWidget>>,
    root_node: Option<Arc<SceneProperties>>,
    pub(crate) identity: Option<StageIdentity>,
    portal: bool,
}
impl StageWidget {
    pub fn new(view: Option<&StageView>) -> Self {
        Self::project(view, false)
    }
    pub(crate) fn new_portal(view: &StageView) -> Self {
        Self::project(Some(view), true)
    }
    fn project(view: Option<&StageView>, portal: bool) -> Self {
        let root = view
            .and_then(|view| view.root.as_ref())
            .filter(|root| portal || !matches!(root.node.kind, NodeKind::Popup(_)));
        let mut nodes = hashbrown::HashMap::new();
        let root_pod = root.map(|node| SceneWidget::new_pod(node, &mut nodes));
        Self {
            nodes,
            root: root_pod,
            root_node: root.map(|node| node.node.clone()),
            identity: view.and_then(|view| view.identity.clone()),
            portal,
        }
    }
    pub(crate) fn node_widget(&self, node: NodeId) -> Option<WidgetId> {
        self.nodes.get(&node).copied()
    }
    pub(crate) fn scroll_reveal(
        root: &reel_ui::app::RenderRoot,
        viewport: WidgetId,
        [x, y, width, height]: [f64; 4],
        margins: [f64; 2],
    ) -> Option<reel_engine::aside::RevealProjection> {
        let widget = root.get_widget(viewport)?.downcast::<SceneWidget>()?;
        let NodeKind::Scroll { offset, .. } = widget.node.kind else {
            return None;
        };
        let bounds =
            Rect::new(x, y, x + width, y + height) - Vec2::splat(widget.node.props.padding);
        let scroll = &widget.scroll.as_ref()?.state;
        let rendered = scroll.offset();
        let target = scroll.reveal_offset(bounds, margins);
        Some(reel_engine::aside::RevealProjection {
            requested: [offset.x, offset.y],
            rendered: [rendered.x, rendered.y],
            target: [target.x, target.y],
        })
    }
    pub(crate) fn text_carets(
        &self,
        root: &reel_ui::app::RenderRoot,
        node: NodeId,
    ) -> Option<(WidgetId, reel_ui::widgets::TextCarets)> {
        let widget = root
            .get_widget(self.node_widget(node)?)?
            .downcast::<SceneWidget>()?;
        if !matches!(widget.node.kind, NodeKind::Text(_)) {
            return None;
        }
        let label_id = widget.label.as_ref()?.id();
        let label = root.get_widget(label_id)?.downcast::<Label>()?;
        Some((label_id, label.text_carets()?))
    }
    pub fn input_fallback(&self, root: &reel_ui::app::RenderRoot) -> Option<WidgetId> {
        fn visit(root: &reel_ui::app::RenderRoot, id: WidgetId) -> Option<WidgetId> {
            let node = root.get_widget(id)?.downcast::<SceneWidget>()?;
            if !node.projection.input_branch || !node.node.props.visible || !node.node.props.enabled
            {
                return None;
            }
            node.children
                .iter()
                .rev()
                .find_map(|(_, child)| visit(root, child.id()))
                .or_else(|| {
                    node.input
                        .as_ref()
                        .filter(|input| input.accepts_focus())
                        .map(|_| id)
                })
        }
        visit(root, self.root.as_ref()?.id())
    }
    pub fn sync(this: &mut WidgetMut<'_, Self>, view: &StageView) {
        let root = view
            .root
            .as_ref()
            .filter(|root| this.widget.portal || !matches!(root.node.kind, NodeKind::Popup(_)));
        let previous = this.widget.root_node.as_ref();
        if this.widget.identity != view.identity
            || root.map(|node| node.node.widget_key()) != previous.map(|node| node.widget_key())
        {
            if let Some(root) = this.widget.root.take() {
                this.ctx.remove_child(root);
            }
            this.widget.nodes.clear();
            this.widget.root = root.map(|node| SceneWidget::new_pod(node, &mut this.widget.nodes));
            this.widget.identity = view.identity.clone();
            this.ctx.children_changed();
        } else if let (Some(pod), Some(node)) = (&mut this.widget.root, root) {
            let registered = if let Some(mut child) = this.ctx.get_mut(pod) {
                SceneWidget::sync(&mut child, node, view.feedback, &mut this.widget.nodes);
                true
            } else {
                false
            };
            if registered {
                this.ctx.set_stashed(pod, !node.node.props.visible);
            }
        }
        if let (Some(old), Some(next)) = (previous, root) {
            if Arc::ptr_eq(old, &next.node) {
                return;
            }
            if old.props.visible != next.node.props.visible {
                this.ctx.request_layout();
            }
            if !this.widget.portal && changes::transform_changed(&old.props, &next.node.props) {
                this.ctx.request_compose();
            }
        }
        this.widget.root_node = root.map(|node| node.node.clone());
    }
}
impl Widget for StageWidget {
    type Action = NoAction;
    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        if let Some(root) = &mut self.root {
            ctx.register_child(root);
        }
    }
    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        axis: Axis,
        request: LenReq,
        cross: Option<Length>,
    ) -> Length {
        if self.portal
            && let Some(root) = &mut self.root
        {
            return ctx.redirect_measurement(root, axis, cross);
        }
        match request {
            LenReq::FitContent(space) => space,
            _ => Length::ZERO,
        }
    }
    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, size: Size) {
        if let (Some(root), Some(node)) = (&mut self.root, &self.root_node) {
            ctx.set_stashed(root, !node.props.visible);
            if node.props.visible {
                let chosen = ctx.compute_size(root, SizeDef::fit(size), size.into());
                ctx.run_layout(root, chosen);
                ctx.place_child(root, Point::ORIGIN);
            }
        }
    }
    fn compose(&mut self, ctx: &mut ComposeCtx<'_>) {
        if let (Some(root), Some(node)) = (&mut self.root, &self.root_node) {
            let transform = if self.portal {
                reel_ui::kurbo::Affine::IDENTITY
            } else {
                node.props.transform(ctx.child_size(root))
            };
            ctx.set_child_transform(root, transform);
            let viewport = virtual_list::VirtualViewport::new(ctx.content_box())
                .mapped(ctx.child_layout_transform(root));
            if let Some((root, mut root_ctx)) = ctx.get_raw_mut(root)
                && root.projection.virtual_list_branch
            {
                root.set_virtual_viewport(&mut root_ctx, viewport);
            }
        }
    }
    fn paint(&mut self, _: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, _: &mut Painter<'_>) {}
    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }
    fn accessibility(&mut self, _: &mut AccessCtx<'_>, _: &PropertiesRef<'_>, _: &mut Node) {}
    fn children_ids(&self) -> ChildrenIds {
        self.root.iter().map(WidgetPod::id).collect()
    }
    fn accepts_pointer_interaction(&self) -> bool {
        false
    }
}

type SceneChild = (Arc<SceneProperties>, WidgetPod<SceneWidget>);

struct SceneWidget {
    feedback: feedback::FeedbackClock,
    node: Arc<SceneProperties>,
    projection: Arc<SceneNode>,
    sync_dirty: bool,
    button: ButtonBehavior,
    /// The first publication follows inherited state propagation in compose.
    interaction: Option<InteractionState>,
    input: Option<NodeInput>,
    slider: Option<WidgetPod<Slider>>,
    scrollbar: Option<reel_ui::widgets::ScrollBarState>,
    label: Option<WidgetPod<Label>>,
    editor: Option<WidgetPod<TextInput>>,
    image: Option<WidgetPod<Image>>,
    image_size: Size,
    particle_sampler: reel_ui::stage::particles::ParticleSampler,
    children: Vec<SceneChild>,
    size: Size,
    scroll: Option<Box<scroll::MountedScroll>>,
    virtual_list: Option<Box<VirtualListState>>,
    virtual_viewport: Option<virtual_list::VirtualViewport>,
}
fn color(value: [u8; 4]) -> Color {
    Color::from_rgba8(value[0], value[1], value[2], value[3])
}
fn font_style(font: &str) -> StyleProperty {
    StyleProperty::FontFamily(reel_ui::reel_text::FontFamily::Source(
        std::borrow::Cow::Owned(font.to_owned()),
    ))
}
fn text_outline(props: &reel_ui::stage::NodeProps) -> Option<reel_ui::core::TextOutline> {
    (props.text_outline > 0.).then(|| reel_ui::core::TextOutline {
        width: props.text_outline,
        color: color(props.text_outline_color),
    })
}
fn text_line_breaking(node: &SceneProperties) -> reel_ui::properties::LineBreaking {
    if matches!(node.kind, NodeKind::Text(_)) && node.props.text_wrap {
        reel_ui::properties::LineBreaking::WordWrap
    } else {
        reel_ui::properties::LineBreaking::Overflow
    }
}
fn text_shadow(props: &reel_ui::stage::NodeProps) -> Option<reel_ui::core::TextShadow> {
    (props.text_shadow_x != 0. || props.text_shadow_y != 0.).then(|| reel_ui::core::TextShadow {
        offset: Vec2::new(props.text_shadow_x, props.text_shadow_y),
        color: color(props.text_shadow_color),
    })
}
mod properties;

macro_rules! publish_interaction {
    ($widget:expr, $ctx:expr) => {
        if let Some(event) = $widget.interaction(
            InteractionState {
                hover: $ctx.has_hovered(),
                pressed: $ctx.has_active(),
                focused: $ctx.has_focus_target(),
                focus_visible: $ctx.focus_visible(),
                disabled: $ctx.is_disabled(),
            },
            !$ctx.is_disabled() && !$ctx.is_stashed() && $ctx.is_window_focused(),
        ) {
            $ctx.submit_action::<NodeEvent>(event);
        }
    };
}
impl AllowRawMut for SceneWidget {}

mod widget;
