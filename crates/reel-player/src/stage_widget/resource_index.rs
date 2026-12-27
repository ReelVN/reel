//! Mounted resource identities shared by layout and viewport demand queries.
use super::*;
use std::borrow::Cow;
use std::sync::OnceLock;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct ResourceIndexCache {
    wgsl: OnceLock<Arc<ResourceIndex>>,
    gxp: OnceLock<Arc<ResourceIndex>>,
}

pub(crate) struct ResourceIndex {
    entries: Vec<(String, Entry)>,
    // Only nested virtual rows need to propagate a missing image to another row.
    row_parents: BTreeMap<NodeId, NodeId>,
    pub needs_viewport: bool,
}

#[derive(Default)]
pub(crate) struct Entry {
    uses: Vec<Usage>,
    pub encoded: Option<Arc<[u8]>>,
    pub shader: bool,
}

struct Usage {
    origin: Option<String>,
    image: Option<(NodeId, bool)>,
    needs_intrinsic_size: bool,
    deferred_row: Option<NodeId>,
}

enum Selection {
    Layout,
    Viewport(ImageViewport),
}

pub(crate) struct ImageRequests {
    pub index: Arc<ResourceIndex>,
    selection: Selection,
}

impl StageView {
    fn resource_index(&self, format: EffectShaderFormat) -> Arc<ResourceIndex> {
        let slot = match format {
            EffectShaderFormat::Wgsl => &self.image_index.wgsl,
            EffectShaderFormat::Gxp => &self.image_index.gxp,
        };
        slot.get_or_init(|| Arc::new(ResourceIndex::collect(self.root.as_ref(), format)))
            .clone()
    }
    /// A partial frame can omit only fixed-size images in virtual rows. Every
    /// use of a missing source must be deferrable, even when a source is shared.
    pub(crate) fn resolve_virtual_images(&self, images: &crate::images::Images) -> Option<Self> {
        if !self
            .root
            .as_ref()
            .is_some_and(|node| node.virtual_list_branch)
        {
            return None;
        }
        let requests = images.stage.as_ref()?;
        let index = &requests.index;
        if requests
            .pages()
            .any(|(path, _)| !images.loaded.contains_key(path))
        {
            return None;
        }
        let mut pending = BTreeSet::new();
        for (source, entry) in &index.entries {
            if images.loaded.contains_key(source) {
                continue;
            }
            for usage in entry
                .uses
                .iter()
                .filter(|usage| requests.selection.includes(usage))
            {
                let mut row = usage.deferred_row?;
                while pending.insert(row) {
                    let Some(&parent) = index.row_parents.get(&row) else {
                        break;
                    };
                    row = parent;
                }
            }
        }
        let mut view = self.clone();
        view.resolve_metadata(images);
        if !pending.is_empty() {
            view.layout_images = LayoutImages::Partial(Arc::new(pending));
        }
        Some(view)
    }

    #[cfg(test)]
    pub fn image_requests(&self, format: EffectShaderFormat) -> ImageRequests {
        self.viewport_image_requests(ImageViewport::default(), format)
    }
    pub(crate) fn layout_image_requests(&self, format: EffectShaderFormat) -> ImageRequests {
        ImageRequests::new(self.resource_index(format), Selection::Layout)
    }
    pub(crate) fn viewport_image_requests(
        &self,
        viewport: ImageViewport,
        format: EffectShaderFormat,
    ) -> ImageRequests {
        ImageRequests::new(self.resource_index(format), Selection::Viewport(viewport))
    }
}

impl SceneNode {
    // An overlay in this stack can change its own size without moving the
    // parent or any sibling. Flow and intrinsic containers need layout first.
    pub(super) fn fixed_stack(&self) -> bool {
        matches!(self.node.kind, NodeKind::Stack)
            && self.node.props.width.is_some()
            && self.node.props.height.is_some()
    }
}

impl ResourceIndex {
    fn collect<'a>(root: Option<&'a Arc<SceneNode>>, format: EffectShaderFormat) -> Self {
        let mut entries: BTreeMap<Cow<'a, str>, Entry> = BTreeMap::new();
        let mut row_parents = BTreeMap::new();
        let mut needs_viewport = false;
        let mut pending: Vec<_> = root
            .into_iter()
            .map(|node| (node, true, None, false, None))
            .collect();
        while let Some((node, parent_enabled, parent, cursor, row)) = pending.pop() {
            if !node.image_branch || !node.image_visible(true, parent_enabled, parent.is_some()) {
                continue;
            }
            let enabled = parent_enabled
                && node.node.props.enabled
                && !matches!(node.node.kind, NodeKind::Cursor);
            let cursor = cursor || matches!(node.node.kind, NodeKind::Cursor);
            // A popup has its own physical viewport. A missing image in a
            // popup cannot be excused by an offscreen logical anchor row.
            let row = if matches!(node.node.kind, NodeKind::Popup(_)) {
                None
            } else {
                row
            };
            let list = matches!(node.node.kind, NodeKind::VirtualList(_));
            pending.extend(node.children.iter().map(|child| {
                let owner = if list {
                    if let Some(parent) = row
                        && child.image_branch
                    {
                        row_parents.insert(child.node.id, parent);
                    }
                    Some(child.node.id)
                } else {
                    row
                };
                (child, enabled, Some(node.as_ref()), cursor, owner)
            }));
            needs_viewport |= matches!(node.node.kind, NodeKind::ImageStrip(_));
            let mut add = |source: Cow<'a, str>,
                           origin: Option<&str>,
                           image,
                           needs_intrinsic_size,
                           shader,
                           encoded: Option<Arc<[u8]>>| {
                let entry = entries.entry(source).or_default();
                entry.shader |= shader;
                if encoded.is_some() {
                    entry.encoded = encoded;
                }
                needs_viewport |= matches!(image, Some((_, true)));
                entry.uses.push(Usage {
                    origin: origin.map(str::to_owned),
                    image,
                    needs_intrinsic_size,
                    deferred_row: match image {
                        Some((_, true)) => row,
                        _ => None,
                    },
                });
            };
            // Keep appearance dependencies before the image for diagnostic precedence.
            for effect in node
                .node
                .props
                .effect
                .iter()
                .chain(node.node.props.mask_effect.iter())
            {
                add(
                    Cow::Owned(format.asset_path(effect.definition())),
                    node.node.props.appearance_origin.as_deref(),
                    None,
                    false,
                    true,
                    None,
                );
                for source in effect.textures() {
                    add(
                        Cow::Borrowed(source),
                        node.node.props.appearance_origin.as_deref(),
                        None,
                        false,
                        false,
                        None,
                    );
                }
            }
            if let Some((source, origin)) = image_source(&node.node.kind) {
                let encoded = if let NodeKind::Image { source, .. } = &node.node.kind {
                    source.bytes().cloned()
                } else {
                    None
                };
                let overlay = !cursor
                    && row.is_none()
                    && node.needs_intrinsic_image_size()
                    && parent.is_some_and(SceneNode::fixed_stack);
                add(
                    Cow::Borrowed(source),
                    origin,
                    (!cursor).then_some((node.node.id, node.has_fixed_image_size() || overlay)),
                    node.needs_intrinsic_image_size() && !overlay,
                    false,
                    encoded,
                );
            }
            for source in node.node.props.mask.iter().flat_map(|mask| mask.sources()) {
                add(
                    Cow::Borrowed(source),
                    node.node.props.appearance_origin.as_deref(),
                    None,
                    false,
                    false,
                    None,
                );
            }
        }
        Self {
            needs_viewport,
            row_parents,
            entries: entries
                .into_iter()
                .map(|(source, mut entry)| {
                    entry.uses.shrink_to_fit();
                    (source.into_owned(), entry)
                })
                .collect(),
        }
    }

    pub(crate) fn entry(&self, source: &str) -> Option<&Entry> {
        let index = self
            .entries
            .binary_search_by(|(key, _)| key.as_str().cmp(source))
            .ok()?;
        Some(&self.entries[index].1)
    }
}

impl Selection {
    fn includes(&self, usage: &Usage) -> bool {
        match (self, usage.image) {
            (Self::Layout, Some((_, defer))) => !defer,
            (Self::Viewport(viewport), Some((id, _))) => {
                viewport.outside.binary_search(&id).is_err()
            }
            _ => true,
        }
    }
}

impl ImageRequests {
    fn new(index: Arc<ResourceIndex>, selection: Selection) -> Self {
        Self { index, selection }
    }
    pub(crate) fn is_provisional_layout(&self) -> bool {
        self.index.needs_viewport && matches!(self.selection, Selection::Layout)
    }

    /// Keep already admitted work while the candidate measures intrinsic sizes.
    /// A layout entry alone cannot trigger a new read of a fixed image.
    pub(crate) fn awaits_viewport(&self, source: &str) -> bool {
        self.is_provisional_layout() && self.index.entry(source).is_some()
    }

    fn strips(&self) -> &[StripWindow] {
        match &self.selection {
            Selection::Viewport(viewport) => &viewport.strips,
            Selection::Layout => &[],
        }
    }
    pub(super) fn strip(&self, id: NodeId) -> Option<&StripWindow> {
        self.strips().iter().find(|s| s.id == id)
    }
    fn pages(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.strips().iter().flat_map(|window| {
            window.art.sources[window.pages.clone()]
                .iter()
                .map(|s| (s.as_str(), window.art.origin.as_deref()))
        })
    }
    pub(crate) fn adjacent(&self) -> Option<&str> {
        self.strips().iter().find_map(StripWindow::adjacent)
    }
    // Per-frame movement changes the lookahead direction even while every
    // visible page stays in view. Compare coverage without scanning source paths.
    pub(crate) fn update_viewport(&mut self, previous: &Self) -> bool {
        let same_index = Arc::ptr_eq(&self.index, &previous.index);
        match (&mut self.selection, &previous.selection) {
            (Selection::Layout, Selection::Layout) => same_index,
            (Selection::Viewport(view), Selection::Viewport(old)) => {
                let mut same = same_index
                    && view.outside == old.outside
                    && view.strips.len() == old.strips.len();
                for strip in &mut view.strips {
                    if let Some(before) = previous.strip(strip.id) {
                        strip.track(before);
                        same &= strip.pages == before.pages && Arc::ptr_eq(&strip.art, &before.art);
                    } else {
                        same = false;
                    }
                }
                same && self.adjacent() == previous.adjacent()
            }
            _ => false,
        }
    }
    pub fn required(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.index
            .entries
            .iter()
            .filter_map(|(source, entry)| {
                entry
                    .uses
                    .iter()
                    .find(|usage| self.selection.includes(usage))
                    .map(|usage| (source.as_str(), usage.origin.as_deref()))
            })
            .chain(self.pages())
    }
    /// Only a size-dependent image can block the provisional viewport layout.
    pub fn intrinsic_sources(&self) -> impl Iterator<Item = &str> {
        self.index.entries.iter().filter_map(|(source, entry)| {
            entry
                .uses
                .iter()
                .any(|usage| usage.needs_intrinsic_size)
                .then_some(source.as_str())
        })
    }
    pub fn origin(&self, source: &str) -> Option<Option<&str>> {
        self.index
            .entry(source)
            .and_then(|entry| {
                entry
                    .uses
                    .iter()
                    .find(|usage| self.selection.includes(usage))
            })
            .map(|usage| usage.origin.as_deref())
            .or_else(|| {
                self.pages()
                    .find(|(path, _)| *path == source)
                    .map(|(_, origin)| origin)
            })
    }
}

pub(super) fn same_inputs(a: Option<&Arc<SceneNode>>, b: Option<&Arc<SceneNode>>) -> bool {
    fn visit(a: &Arc<SceneNode>, b: &Arc<SceneNode>) -> bool {
        if Arc::ptr_eq(a, b) || (!a.image_branch && !b.image_branch) {
            return true;
        }
        if a.node.id != b.node.id || a.image_branch != b.image_branch {
            return false;
        }
        if !Arc::ptr_eq(&a.node, &b.node) {
            let ap = &a.node.props;
            let bp = &b.node.props;
            if (ap.visible, ap.enabled, a.has_fixed_image_size())
                != (bp.visible, bp.enabled, b.has_fixed_image_size())
                || matches!(a.node.kind, NodeKind::VirtualList(_))
                    != matches!(b.node.kind, NodeKind::VirtualList(_))
                || a.fixed_stack() != b.fixed_stack()
                || a.needs_intrinsic_image_size() != b.needs_intrinsic_image_size()
                || matches!(a.node.kind, NodeKind::Popup(_))
                    != matches!(b.node.kind, NodeKind::Popup(_))
                || matches!(a.node.kind, NodeKind::Cursor)
                    != matches!(b.node.kind, NodeKind::Cursor)
                || matches!(a.node.kind, NodeKind::ImageStrip(_))
                    != matches!(b.node.kind, NodeKind::ImageStrip(_))
                || image_source(&a.node.kind) != image_source(&b.node.kind)
                || image_resource(&a.node.kind).map(ResourceLease::handle)
                    != image_resource(&b.node.kind).map(ResourceLease::handle)
                || ap.appearance_origin != bp.appearance_origin
                || ap.mask.as_ref().map(|mask| mask.sources())
                    != bp.mask.as_ref().map(|mask| mask.sources())
                || !super::image_demand::effect_matches(&ap.effect, &bp.effect)
                || !super::image_demand::effect_matches(&ap.mask_effect, &bp.mask_effect)
            {
                return false;
            }
        }
        Arc::ptr_eq(&a.children, &b.children)
            || (a.children.len() == b.children.len()
                && a.children
                    .iter()
                    .zip(b.children.iter())
                    .all(|(a, b)| visit(a, b)))
    }
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => visit(a, b),
        _ => false,
    }
}
