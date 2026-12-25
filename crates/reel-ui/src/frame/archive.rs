//! Portable retained pictures. Asset references remain versioned; dynamic pixels
//! share their immutable producer backing until the save worker serializes them.
use super::*;
use crate::resources::{
    ColorEncoding, ResourceData, ResourceLease, ResourceRegistry, ResourceVersion, ResourceView,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;
#[cfg(test)]
mod tests;
mod validate;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetainedAssetKind {
    Image,
    Font,
    EffectShader,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetainedAsset {
    pub version: ResourceVersion,
    pub kind: RetainedAssetKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum InlineResource {
    EffectShader {
        descriptor: crate::resources::EffectShaderDescriptor,
        bytes: peniko::Blob<u8>,
    },
    Texture {
        descriptor: reel_core::texture::TextureDescriptor,
        bytes: peniko::Blob<u8>,
    },
    Image {
        image: peniko::ImageData,
        encoding: ColorEncoding,
    },
    Font(peniko::Blob<u8>),
    Yuv(reel_core::image::Yuv420Image),
}
impl InlineResource {
    fn metadata_bytes(&self) -> usize {
        match self {
            Self::EffectShader { descriptor, .. } => {
                descriptor.parameters.capacity() * size_of::<crate::stage::effect::EffectType>()
            }
            _ => 0,
        }
    }
    fn bytes(&self) -> usize {
        match self {
            Self::EffectShader { bytes, .. } => bytes.len(),
            Self::Texture { bytes, .. } => bytes.len(),
            Self::Image { image, .. } => image.data.len(),
            Self::Font(font) => font.len(),
            Self::Yuv(image) => image.byte_len(),
        }
    }
    fn data(&self) -> ResourceData {
        match self {
            Self::EffectShader { descriptor, bytes } => ResourceData::EffectShader {
                descriptor: descriptor.clone(),
                bytes: bytes.clone(),
            },
            Self::Texture { descriptor, bytes } => ResourceData::Texture {
                descriptor: *descriptor,
                bytes: bytes.clone(),
            },
            Self::Image { image, encoding } => ResourceData::Image {
                image: image.clone(),
                encoding: *encoding,
            },
            Self::Font(font) => ResourceData::Font(font.clone()),
            Self::Yuv(image) => ResourceData::Yuv420(image.clone()),
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
enum SavedResourceKind {
    Asset(RetainedAsset),
    Inline(InlineResource),
    InlineView {
        image: reel_core::texture::ImageView,
        encoding: ColorEncoding,
        backing: u32,
    },
}
#[derive(Debug, Serialize, Deserialize)]
struct SavedResource {
    handle: ResourceHandle,
    kind: SavedResourceKind,
    // Ordinary assets in a live archive are still held by Drawing::Live.
    // A decoded asset reference has no resident pixels until the host rebinds it.
    #[serde(skip)]
    live_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredDrawing {
    commands: Buffer,
    capture_exclusions: Vec<Range<usize>>,
    masks: BTreeMap<u32, Arc<FrameMask>>,
}
#[derive(Debug)]
enum Drawing {
    Live(Arc<FrameDrawing>),
    Stored(StoredDrawing),
}
impl Drawing {
    fn capture_exclusions(&self) -> &[Range<usize>] {
        match self {
            Self::Live(v) => &v.capture_exclusions,
            Self::Stored(v) => &v.capture_exclusions,
        }
    }
    fn commands(&self) -> &Buffer {
        match self {
            Self::Live(v) => &v.commands,
            Self::Stored(v) => &v.commands,
        }
    }
    fn masks(&self) -> &BTreeMap<u32, Arc<FrameMask>> {
        match self {
            Self::Live(v) => &v.masks,
            Self::Stored(v) => &v.masks,
        }
    }
}
impl Serialize for Drawing {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut record = serializer.serialize_struct("StoredDrawing", 3)?;
        record.serialize_field("commands", self.commands())?;
        record.serialize_field("capture_exclusions", self.capture_exclusions())?;
        record.serialize_field("masks", self.masks())?;
        record.end()
    }
}
impl<'de> Deserialize<'de> for Drawing {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        StoredDrawing::deserialize(deserializer).map(Self::Stored)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedTransition {
    commands: Range<usize>,
    capture_included: bool,
    previous: usize,
    to_parent: Affine,
    progress: f32,
    mask: Option<FrameImageMask>,
    parent_to_window: Affine,
    mask_to_window: Affine,
}
#[derive(Debug, Serialize, Deserialize)]
struct SavedNode {
    drawing: Drawing,
    resources: Vec<u32>,
    transitions: Vec<SavedTransition>,
}
#[derive(Debug, Serialize, Deserialize)]
struct Archive {
    // Postorder: every transition references an earlier node.
    nodes: Vec<SavedNode>,
    resources: Vec<SavedResource>,
    to_parent: Affine,
    #[serde(skip)]
    _ticket: Option<BudgetTicket>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedRetainedScene(Arc<Archive>);

fn snapshot_charge(ticket: &mut BudgetTicket, bytes: usize) -> Result<(), RetainError> {
    let bytes = ticket
        .bytes()
        .checked_add(bytes as u64)
        .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?;
    ticket
        .resize(bytes)
        .map_err(|_| retained::error(BuildErrorKind::Bytes))
}

fn snapshot_reserve<T>(
    values: &mut Vec<T>,
    additional: usize,
    ticket: &mut BudgetTicket,
) -> Result<(), RetainError> {
    let error = || retained::error(BuildErrorKind::Bytes);
    let required = values.len().checked_add(additional).ok_or_else(error)?;
    if required <= values.capacity() {
        return Ok(());
    }
    let capacity = required.max(values.capacity().checked_mul(2).ok_or_else(error)?);
    let old_bytes = values
        .capacity()
        .checked_mul(size_of::<T>())
        .ok_or_else(error)?;
    let new_bytes = capacity.checked_mul(size_of::<T>()).ok_or_else(error)?;
    // Growth can temporarily own both allocations. Admit that overlap before
    // reserve, then release the old capacity after the allocator has replaced it.
    snapshot_charge(ticket, new_bytes)?;
    values
        .try_reserve_exact(capacity - values.len())
        .map_err(|_| error())?;
    ticket
        .resize(ticket.bytes() - old_bytes as u64)
        .map_err(|_| error())
}

impl RetainedScene {
    pub fn snapshot(
        &self,
        mut describe: impl FnMut(&ResourceLease) -> Option<RetainedAsset>,
    ) -> Result<SavedRetainedScene, RetainError> {
        let mut ticket = self
            .pool
            .reserve((size_of::<Archive>() + 2 * size_of::<usize>()) as u64)
            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
        let mut workspace = self
            .pool
            .reserve(0)
            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
        let mut nodes = Vec::new();
        let mut resources = Vec::new();
        let mut resource_ids = BTreeMap::new();
        let mut view_backings = BTreeMap::new();
        let mut node_ids = BTreeMap::new();
        let mut pending = Vec::new();
        snapshot_reserve(&mut pending, 1, &mut workspace)?;
        pending.push((self.drawing.clone(), false));
        while let Some((drawing, visited)) = pending.pop() {
            let key = Arc::as_ptr(&drawing) as usize;
            if node_ids.contains_key(&key) {
                continue;
            }
            if !visited {
                snapshot_reserve(&mut pending, drawing.transitions.len() + 1, &mut workspace)?;
                pending.push((drawing.clone(), true));
                for transition in drawing.transitions.iter().rev() {
                    pending.push((transition.previous.drawing.clone(), false));
                }
                continue;
            }
            snapshot_reserve(&mut nodes, 1, &mut ticket)?;
            // Match the retained builder's conservative B-tree node allowance.
            // Both identity maps are temporary and drop before publication.
            snapshot_charge(&mut workspace, 512)?;
            let mut slots = Vec::new();
            snapshot_reserve(&mut slots, drawing.resources.leases().len(), &mut ticket)?;
            for lease in drawing.resources.leases() {
                let slot = if let Some(slot) = resource_ids.get(&lease.handle()) {
                    *slot
                } else {
                    snapshot_reserve(&mut resources, 1, &mut ticket)?;
                    snapshot_charge(&mut workspace, 512)?;
                    // Describe may clone the producer's asset name. Its allocation
                    // is admitted before calling into that producer.
                    let key_bytes = lease.version().key.0.len();
                    snapshot_charge(&mut ticket, key_bytes)?;
                    let kind = if let Some(asset) = describe(lease) {
                        if asset.version != *lease.version() || !asset_matches(&asset, lease) {
                            return Err(retained::error(BuildErrorKind::InvalidRecord));
                        }
                        snapshot_charge(
                            &mut ticket,
                            asset.version.key.0.capacity().saturating_sub(key_bytes),
                        )?;
                        SavedResourceKind::Asset(asset)
                    } else {
                        ticket
                            .resize(ticket.bytes() - key_bytes as u64)
                            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
                        if let ResourceView::AtlasView {
                            image,
                            encoding,
                            backing,
                            repacked: None,
                        } = lease.view()
                        {
                            let backing_slot = if let Some(slot) =
                                resource_ids.get(&backing.handle())
                            {
                                *slot
                            } else {
                                snapshot_reserve(&mut resources, 1, &mut ticket)?;
                                snapshot_charge(&mut workspace, 512)?;
                                let backing_key_bytes = backing.version().key.0.len();
                                snapshot_charge(&mut ticket, backing_key_bytes)?;
                                let backing_kind = if let Some(asset) = describe(backing) {
                                    if asset.version != *backing.version()
                                        || !asset_matches(&asset, backing)
                                    {
                                        return Err(retained::error(BuildErrorKind::InvalidRecord));
                                    }
                                    snapshot_charge(
                                        &mut ticket,
                                        asset
                                            .version
                                            .key
                                            .0
                                            .capacity()
                                            .saturating_sub(backing_key_bytes),
                                    )?;
                                    SavedResourceKind::Asset(asset)
                                } else {
                                    ticket
                                        .resize(ticket.bytes() - backing_key_bytes as u64)
                                        .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
                                    let descriptor =
                                        backing.texture_descriptor().ok_or_else(|| {
                                            retained::error(BuildErrorKind::InvalidRecord)
                                        })?;
                                    let pixels = backing.read_pixels().ok_or_else(|| {
                                        retained::error(BuildErrorKind::InvalidRecord)
                                    })?;
                                    SavedResourceKind::Inline(InlineResource::Texture {
                                        descriptor,
                                        bytes: pixels.blob(),
                                    })
                                };
                                let slot = u32::try_from(resources.len())
                                    .map_err(|_| retained::error(BuildErrorKind::Capacity))?;
                                resources.push(SavedResource {
                                    handle: backing.handle(),
                                    kind: backing_kind,
                                    live_bytes: 512
                                        + backing.version().key.0.capacity() as u64
                                        + backing.pixel_byte_len().unwrap_or(0) as u64,
                                });
                                resource_ids.insert(backing.handle(), slot);
                                slot
                            };
                            SavedResourceKind::InlineView {
                                image,
                                encoding,
                                backing: backing_slot,
                            }
                        } else {
                            SavedResourceKind::Inline(
                                if let Some(image) = lease.image_descriptor() {
                                    let pixels = lease.read_pixels().ok_or_else(|| {
                                        retained::error(BuildErrorKind::InvalidRecord)
                                    })?;
                                    InlineResource::Image {
                                        image: peniko::ImageData {
                                            data: pixels.blob(),
                                            format: image.format,
                                            alpha_type: image.alpha_type,
                                            width: image.width,
                                            height: image.height,
                                        },
                                        encoding: image.encoding,
                                    }
                                } else if let Some(descriptor) = lease.texture_descriptor() {
                                    let pixels = lease.read_pixels().ok_or_else(|| {
                                        retained::error(BuildErrorKind::InvalidRecord)
                                    })?;
                                    InlineResource::Texture {
                                        descriptor,
                                        bytes: pixels.blob(),
                                    }
                                } else {
                                    match lease.view() {
                                        ResourceView::EffectShader { descriptor, bytes } => {
                                            snapshot_charge(
                                                &mut ticket,
                                                descriptor.parameters.len()
                                                    * size_of::<crate::stage::effect::EffectType>(),
                                            )?;
                                            InlineResource::EffectShader {
                                                descriptor: descriptor.clone(),
                                                bytes: bytes.clone(),
                                            }
                                        }
                                        ResourceView::Texture { .. }
                                        | ResourceView::Image { .. }
                                        | ResourceView::AtlasView { .. } => {
                                            unreachable!()
                                        }
                                        ResourceView::Font(font) => {
                                            InlineResource::Font(font.clone())
                                        }
                                        ResourceView::Yuv420(image) => {
                                            InlineResource::Yuv(image.clone())
                                        }
                                        ResourceView::External { .. } => {
                                            return Err(retained::error(
                                                BuildErrorKind::UnsupportedRecord,
                                            ));
                                        }
                                    }
                                },
                            )
                        }
                    };
                    // An inline view may have inserted its backing since the first
                    // reservation. Admit growth again before publishing the view.
                    snapshot_reserve(&mut resources, 1, &mut ticket)?;
                    let slot = u32::try_from(resources.len())
                        .map_err(|_| retained::error(BuildErrorKind::Capacity))?;
                    if matches!(kind, SavedResourceKind::Asset(_))
                        && let ResourceView::AtlasView { backing, .. } = lease.view()
                        && !view_backings.contains_key(&backing.handle())
                    {
                        snapshot_charge(&mut workspace, 512)?;
                        view_backings.insert(
                            backing.handle(),
                            (slot, backing.pixel_byte_len().unwrap_or(0) as u64),
                        );
                    }
                    resources.push(SavedResource {
                        handle: lease.handle(),
                        kind,
                        live_bytes: 512
                            + lease.version().key.0.capacity() as u64
                            + if let Some(bytes) = lease.pixel_byte_len() {
                                bytes as u64
                            } else {
                                match lease.view() {
                                    ResourceView::EffectShader { bytes, descriptor } => {
                                        bytes.len() as u64
                                            + (descriptor.parameters.capacity()
                                                * size_of::<crate::stage::effect::EffectType>())
                                                as u64
                                    }
                                    ResourceView::Font(font) => font.len() as u64,
                                    ResourceView::Yuv420(image) => image.byte_len() as u64,
                                    ResourceView::AtlasView { .. } => 0,
                                    _ => unreachable!(),
                                }
                            },
                    });
                    resource_ids.insert(lease.handle(), slot);
                    slot
                };
                slots.push(slot);
            }
            let mut transitions = Vec::new();
            snapshot_reserve(&mut transitions, drawing.transitions.len(), &mut ticket)?;
            for transition in &drawing.transitions {
                if let Some(mask) = &transition.mask {
                    snapshot_charge(&mut ticket, mask.images.len() * size_of::<ResourceHandle>())?;
                }
                transitions.push(SavedTransition {
                    commands: transition.commands.clone(),
                    capture_included: transition.capture_included,
                    previous: node_ids[&(Arc::as_ptr(&transition.previous.drawing) as usize)],
                    to_parent: transition.previous.to_parent,
                    progress: transition.progress,
                    mask: transition.mask.clone(),
                    parent_to_window: transition.parent_to_window,
                    mask_to_window: transition.mask_to_window,
                });
            }
            node_ids.insert(key, nodes.len());
            nodes.push(SavedNode {
                drawing: Drawing::Live(drawing),
                resources: slots,
                transitions,
            });
        }
        for (handle, (slot, bytes)) in view_backings {
            if !resource_ids.contains_key(&handle) {
                let entry = &mut resources[slot as usize];
                entry.live_bytes = entry
                    .live_bytes
                    .checked_add(bytes)
                    .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?;
            }
        }
        drop((pending, resource_ids, node_ids));
        drop(workspace);
        Ok(SavedRetainedScene(Arc::new(Archive {
            nodes,
            resources,
            to_parent: self.to_parent,
            _ticket: Some(ticket),
        })))
    }
}

fn still_image(view: &ResourceView<'_>) -> bool {
    matches!(
        view,
        ResourceView::Image { .. } | ResourceView::Texture { .. } | ResourceView::AtlasView { .. }
    )
}

fn drawable_image(view: &ResourceView<'_>) -> bool {
    still_image(view) || matches!(view, ResourceView::Yuv420(_))
}

fn asset_matches(asset: &RetainedAsset, lease: &ResourceLease) -> bool {
    match asset.kind {
        RetainedAssetKind::Image => still_image(&lease.view()),
        RetainedAssetKind::Font => matches!(lease.view(), ResourceView::Font(_)),
        RetainedAssetKind::EffectShader => {
            matches!(lease.view(), ResourceView::EffectShader { .. })
        }
    }
}

impl SavedRetainedScene {
    /// Save-queue admission in bounded units. Drawings and resources are unique
    /// within this archive; summing several archives conservatively counts any
    /// shared pictures again. Each item visits one node, command or resource.
    pub fn retained_size_steps(&self) -> impl Iterator<Item = u64> + '_ {
        let archive = (size_of::<Archive>()
            + 2 * size_of::<usize>()
            + self.0.nodes.capacity() * size_of::<SavedNode>()
            + self.0.resources.capacity() * size_of::<SavedResource>())
            as u64;
        let nodes = self.0.nodes.iter().flat_map(|node| {
            let stored = match &node.drawing {
                Drawing::Stored(drawing) => Some(drawing),
                Drawing::Live(_) => None,
            };
            let drawing = match &node.drawing {
                Drawing::Live(drawing) => drawing.accounted_bytes(),
                Drawing::Stored(drawing) => {
                    (drawing.commands.layout().1
                        + drawing.capture_exclusions.capacity() * size_of::<Range<usize>>())
                        as u64
                }
            };
            let metadata = drawing
                + (node.resources.capacity() * size_of::<u32>()
                    + node.transitions.capacity() * size_of::<SavedTransition>())
                    as u64;
            let commands = stored
                .into_iter()
                .flat_map(|drawing| drawing.commands.view().iter())
                .map(retained::command_payload_bytes);
            let masks = stored
                .into_iter()
                .flat_map(|drawing| drawing.masks.values())
                .flat_map(|mask| {
                    std::iter::once(
                        (512 + size_of::<FrameMask>()
                            + 2 * size_of::<usize>()
                            + mask.commands.layout().1) as u64,
                    )
                    .chain(mask.commands().iter().map(retained::command_payload_bytes))
                });
            let transitions = node.transitions.iter().map(move |transition| {
                transition.mask.as_ref().map_or(0, |mask| {
                    (mask.images.capacity() * size_of::<ResourceHandle>()
                        + if stored.is_some() {
                            mask.program.storage_bytes()
                        } else {
                            0
                        }) as u64
                })
            });
            std::iter::once(metadata)
                .chain(commands)
                .chain(masks)
                .chain(transitions)
        });
        let resources = self
            .0
            .resources
            .iter()
            .map(|resource| match &resource.kind {
                SavedResourceKind::Asset(asset) => {
                    resource.live_bytes + asset.version.key.0.capacity() as u64
                }
                SavedResourceKind::Inline(data) => {
                    resource.live_bytes.max(data.bytes() as u64 + 512)
                        + data.metadata_bytes() as u64
                }
                SavedResourceKind::InlineView { .. } => resource.live_bytes,
            });
        std::iter::once(archive).chain(nodes).chain(resources)
    }
    pub fn assets(&self) -> impl Iterator<Item = (u32, &RetainedAsset)> {
        self.0
            .resources
            .iter()
            .enumerate()
            .filter_map(|(index, resource)| {
                if let SavedResourceKind::Asset(asset) = &resource.kind {
                    Some((index as u32, asset))
                } else {
                    None
                }
            })
    }
    /// Begin an incremental restore. Asset slots can be bound in advance or
    /// supplied as [`RestoreProgress::missing_asset`] requests them. Inline
    /// atlas views must refer to an earlier, already restored backing slot.
    pub fn restore_begin(
        &self,
        limits: BuildLimits,
        pool: &BudgetPool,
    ) -> Result<RetainedRestore, RetainError> {
        if self.0.nodes.is_empty() || !finite(self.0.to_parent) {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        }
        let count = u32::try_from(self.0.resources.len())
            .map_err(|_| retained::error(BuildErrorKind::Capacity))?;
        let bytes = size_of::<RetainedRestore>() as u64
            + self.0.resources.len() as u64 * (size_of::<Option<ResourceLease>>() as u64 + 128)
            + self.0.nodes.len() as u64 * size_of::<Arc<FrameDrawing>>() as u64;
        if bytes > limits.max_bytes {
            return Err(retained::error(BuildErrorKind::Bytes));
        }
        let ticket = pool
            .reserve(bytes)
            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
        let registry = ResourceRegistry::new(count, limits.max_bytes)
            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
        Ok(RetainedRestore {
            source: self.clone(),
            pool: pool.clone(),
            remaining_bytes: limits.max_bytes - bytes,
            _ticket: ticket,
            resources: ArchiveResources {
                registry,
                slots: vec![None; self.0.resources.len()],
                processed: BTreeSet::new(),
            },
            drawings: Vec::with_capacity(self.0.nodes.len()),
            building: None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RestoreProgress {
    pub build: BuildProgress,
    pub missing_asset: Option<u32>,
}

struct Building {
    commands: Buffer,
    capture_exclusions: Vec<Range<usize>>,
    masks: BTreeMap<u32, Arc<FrameMask>>,
    transitions: Vec<SceneTransition>,
    resources: DrawingResources,
    ticket: BudgetTicket,
    balance: retained::Balance,
    exclusion_balance: retained::Balance,
    exclusion_next: usize,
}

// Temporary map from archived handles to this drawing's leases.
const HANDLE_INDEX_BYTES: u64 = 128;

enum DrawingStep<'a> {
    Resource(u32),
    StartMask(u32, &'a FrameMask),
    Command(Option<u32>, CommandRef<'a>),
    Transition(&'a SavedTransition),
    Publish,
}

impl DrawingStep<'_> {
    fn cost(&self) -> (u64, u64) {
        match self {
            Self::Resource(_) => (1, HANDLE_INDEX_BYTES),
            Self::StartMask(_, mask) => {
                let bytes =
                    size_of::<FrameMask>() + storage_bytes(mask.commands.layout().0).unwrap();
                (1, bytes as u64 + 128)
            }
            Self::Command(_, command) => (
                retained::command_bytes(*command).div_ceil(8),
                retained::command_payload_bytes(*command) + 64,
            ),
            Self::Transition(transition) => {
                let bytes = transition.mask.as_ref().map_or(0, |mask| {
                    std::mem::size_of_val(mask.images.as_slice()) as u64
                        + mask.program.storage_bytes() as u64
                }) + 64;
                let units = (size_of::<SceneTransition>() as u64 + bytes).div_ceil(8);
                let commands = transition
                    .commands
                    .end
                    .saturating_sub(transition.commands.start);
                (units.saturating_add(commands as u64), bytes)
            }
            Self::Publish => (1, 0),
        }
    }
}

impl Building {
    fn new(node: &SavedNode, ticket: BudgetTicket) -> Self {
        let drawing = &node.drawing;
        Self {
            commands: Buffer::default().prepare(drawing.commands().layout().0),
            capture_exclusions: drawing.capture_exclusions().to_vec(),
            masks: BTreeMap::new(),
            transitions: Vec::with_capacity(node.transitions.len()),
            resources: DrawingResources {
                leases: Vec::with_capacity(node.resources.len()),
                indices: BTreeMap::new(),
            },
            ticket,
            balance: retained::Balance::default(),
            exclusion_balance: retained::Balance::default(),
            exclusion_next: 0,
        }
    }

    /// The admitted output is the cursor. Masks are inserted in key order,
    /// so only the last one can still have commands waiting to be copied.
    fn next<'a>(&self, node: &'a SavedNode) -> Result<DrawingStep<'a>, RetainError> {
        if let Some(&slot) = node.resources.get(self.resources.leases.len()) {
            return Ok(DrawingStep::Resource(slot));
        }
        if let Some(command) = node.drawing.commands().view().get(self.commands.ops.len()) {
            return Ok(DrawingStep::Command(None, command));
        }
        let masks = node.drawing.masks();
        let last = self.masks.last_key_value();
        if let Some((&id, mask)) = last
            && let Some(command) = masks[&id].commands().get(mask.commands.ops.len())
        {
            return Ok(DrawingStep::Command(Some(id), command));
        }
        self.balance.finish()?;
        if self.masks.len() < masks.len() {
            use std::ops::Bound::{Excluded, Unbounded};
            let (&id, mask) = match last {
                None => masks.first_key_value(),
                Some((&id, _)) => masks.range((Excluded(id), Unbounded)).next(),
            }
            .expect("drawing contains an unvisited mask");
            return Ok(DrawingStep::StartMask(id, mask));
        }
        Ok(match node.transitions.get(self.transitions.len()) {
            Some(transition) => DrawingStep::Transition(transition),
            None => DrawingStep::Publish,
        })
    }

    fn command(
        &mut self,
        drawing: &Drawing,
        mask: Option<u32>,
        command: CommandRef<'_>,
    ) -> Result<(), RetainError> {
        self.balance.command(&command.op)?;
        if mask.is_none()
            && let Some(range) = self.capture_exclusions.get(self.exclusion_next)
            && range.contains(&self.commands.ops.len())
        {
            self.exclusion_balance.command(&command.op)?;
            if self.commands.ops.len() + 1 == range.end {
                self.exclusion_balance.finish()?;
                self.exclusion_next += 1;
            }
        }
        let mut command = command.detached_payload();
        validate::command(&command, mask, drawing.masks())?;
        self.resources.remap_command(&mut command)?;
        if let Some(id) = mask {
            Arc::get_mut(self.masks.get_mut(&id).unwrap())
                .expect("mask is private until publication")
                .commands
                .push(command);
        } else {
            self.commands.push(command);
        }
        Ok(())
    }

    fn transition(
        &mut self,
        node: &SavedNode,
        transition: &SavedTransition,
        drawings: &[Arc<FrameDrawing>],
        pool: &BudgetPool,
    ) -> Result<(), RetainError> {
        let prior = node.transitions[..self.transitions.len()].last();
        validate::transition(transition, drawings.len(), prior, self.commands.view())?;
        let mut mask = transition.mask.clone();
        if let Some(mask) = &mut mask {
            self.resources.remap_images(&mut mask.images)?;
        }
        self.transitions.push(SceneTransition {
            commands: transition.commands.clone(),
            capture_included: transition.capture_included,
            previous: RetainedScene {
                drawing: drawings[transition.previous].clone(),
                to_parent: transition.to_parent,
                pool: pool.clone(),
            },
            progress: transition.progress,
            mask,
            parent_to_window: transition.parent_to_window,
            mask_to_window: transition.mask_to_window,
        });
        Ok(())
    }

    fn finish(mut self, pool: &BudgetPool) -> Result<Arc<FrameDrawing>, RetainError> {
        let index_bytes = self.resources.indices.len() as u64 * HANDLE_INDEX_BYTES;
        drop(self.resources.indices);
        self.ticket
            .resize(self.ticket.bytes() - index_bytes)
            .expect("releasing restored handle index");
        let resources = ResourceSnapshot::retain_in_drawing(self.resources.leases, pool)
            .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
        Ok(Arc::new(FrameDrawing {
            commands: self.commands,
            recordings: Vec::new(),
            capture_exclusions: self.capture_exclusions,
            masks: self.masks,
            transitions: self.transitions,
            feedback_snapshots: None,
            _feedback_capture: None,
            resources,
            ticket: self.ticket,
        }))
    }
}

/// The archive names each resource exactly once. An asset may be supplied
/// early, but only the processed prefix is available to other resources.
struct ArchiveResources {
    registry: ResourceRegistry,
    slots: Vec<Option<ResourceLease>>,
    processed: BTreeSet<ResourceHandle>,
}

impl ArchiveResources {
    fn lease(&self, index: usize) -> Result<&ResourceLease, RetainError> {
        self.slots[..self.processed.len()]
            .get(index)
            .and_then(Option::as_ref)
            .ok_or_else(|| retained::error(BuildErrorKind::InvalidRecord))
    }

    fn bind(&mut self, index: usize, lease: ResourceLease) -> Result<(), RetainError> {
        if index < self.processed.len() {
            if self.lease(index)?.handle() != lease.handle() {
                return Err(retained::error(BuildErrorKind::InvalidRecord));
            }
        } else {
            self.slots[index] = Some(lease);
        }
        Ok(())
    }

    fn restore(
        &mut self,
        saved: &[SavedResource],
        pool: &BudgetPool,
        budget: StepBudget,
        progress: &mut RestoreProgress,
    ) -> Result<bool, RetainError> {
        while let Some(resource) = saved.get(self.processed.len()) {
            if progress.build.commands == budget.max_commands {
                return Ok(false);
            }
            let index = self.processed.len();
            if matches!(resource.kind, SavedResourceKind::Asset(_)) && self.slots[index].is_none() {
                progress.missing_asset = Some(index as u32);
                return Ok(false);
            }
            if !budget.admit_command(&mut progress.build, 1, 128) {
                return Ok(false);
            }
            let version = || ResourceVersion {
                key: reel_core::identity::AssetKey(format!("retained/{index}")),
                version: reel_core::identity::ContentVersion([0; 32]),
            };
            let registration = match &resource.kind {
                SavedResourceKind::Asset(_) => None,
                SavedResourceKind::Inline(data) => {
                    let ticket = pool
                        .reserve(data.bytes() as u64)
                        .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
                    Some(self.registry.register(version(), data.data(), ticket))
                }
                SavedResourceKind::InlineView {
                    image,
                    encoding,
                    backing,
                } => {
                    let backing = self.lease(*backing as usize)?.clone();
                    Some(
                        self.registry
                            .register_atlas_view(version(), *image, *encoding, backing),
                    )
                }
            };
            if let Some(registration) = registration {
                let handle =
                    registration.map_err(|_| retained::error(BuildErrorKind::InvalidRecord))?;
                let lease = self
                    .registry
                    .acquire(handle)
                    .map_err(|_| retained::error(BuildErrorKind::InvalidRecord))?;
                self.registry.release(handle);
                self.slots[index] = Some(lease);
            }
            if !self.processed.insert(resource.handle) {
                return Err(retained::error(BuildErrorKind::InvalidRecord));
            }
        }
        Ok(true)
    }
}

/// Only the slots named by this drawing are legal command operands. Build
/// the final lease vector in place and index it by the original handles.
struct DrawingResources {
    leases: Vec<ResourceLease>,
    indices: BTreeMap<ResourceHandle, usize>,
}

/// Restores immutable resources before replaying each drawing in postorder.
pub struct RetainedRestore {
    source: SavedRetainedScene,
    pool: BudgetPool,
    remaining_bytes: u64,
    _ticket: BudgetTicket,
    resources: ArchiveResources,
    drawings: Vec<Arc<FrameDrawing>>,
    building: Option<Building>,
}
impl RetainedRestore {
    /// Supply a live lease for the exact saved version and resource kind.
    /// A slot can be rebound until [`Self::step`] accepts it. After acceptance
    /// only a repeat of the same live handle succeeds, without replacing it.
    pub fn bind_asset(&mut self, index: u32, lease: ResourceLease) -> Result<(), RetainError> {
        let resource = self
            .source
            .0
            .resources
            .get(index as usize)
            .ok_or_else(|| retained::error(BuildErrorKind::InvalidRecord))?;
        let SavedResourceKind::Asset(asset) = &resource.kind else {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        };
        if *lease.version() != asset.version || !asset_matches(asset, &lease) || lease.is_retired()
        {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        }
        self.resources.bind(index as usize, lease)
    }
    /// Resume at the next unprocessed resource or drawing operation. If its
    /// units or bytes cannot fit, report the minimum and leave it for the next call.
    pub fn step(&mut self, budget: StepBudget) -> Result<RestoreProgress, RetainError> {
        let mut progress = RestoreProgress::default();
        let source = &self.source.0;
        if !self
            .resources
            .restore(&source.resources, &self.pool, budget, &mut progress)?
        {
            return Ok(progress);
        }
        while progress.build.commands < budget.max_commands {
            let Some(node) = source.nodes.get(self.drawings.len()) else {
                break;
            };
            let Some(build) = self.building.as_mut() else {
                let commands = node.drawing.commands();
                let exclusions = node.drawing.capture_exclusions();
                // Each drawing can use a global resource at most once. Admit
                // the exact vector capacities before processing individual slots.
                if node.resources.len() > source.resources.len() {
                    return Err(retained::error(BuildErrorKind::InvalidRecord));
                }
                let bytes = size_of::<FrameDrawing>()
                    .checked_add(
                        storage_bytes(commands.layout().0)
                            .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?,
                    )
                    .and_then(|n| n.checked_add(std::mem::size_of_val(exclusions)))
                    .and_then(|n| {
                        n.checked_add(
                            node.resources
                                .len()
                                .checked_mul(size_of::<ResourceLease>())?,
                        )
                    })
                    .and_then(|n| {
                        n.checked_add(
                            node.transitions
                                .len()
                                .checked_mul(size_of::<SceneTransition>())?,
                        )
                    })
                    .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?
                    as u64;
                if !budget.admit_command(&mut progress.build, 1 + exclusions.len() as u64, bytes) {
                    break;
                }
                validate::capture_exclusions(commands.ops.len(), exclusions)?;
                self.remaining_bytes = self
                    .remaining_bytes
                    .checked_sub(bytes)
                    .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?;
                let ticket = self
                    .pool
                    .reserve(bytes)
                    .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
                self.building = Some(Building::new(node, ticket));
                continue;
            };
            let step = build.next(node)?;
            let (units, bytes) = step.cost();
            if !budget.admit_command(&mut progress.build, units, bytes) {
                break;
            }
            if bytes != 0 {
                self.remaining_bytes = self
                    .remaining_bytes
                    .checked_sub(bytes)
                    .ok_or_else(|| retained::error(BuildErrorKind::Bytes))?;
                build
                    .ticket
                    .resize(build.ticket.bytes() + bytes)
                    .map_err(|_| retained::error(BuildErrorKind::Bytes))?;
            }
            match step {
                DrawingStep::Resource(slot) => {
                    let lease = self.resources.lease(slot as usize)?;
                    build
                        .resources
                        .insert(source.resources[slot as usize].handle, lease)?;
                }
                DrawingStep::StartMask(id, mask) => {
                    build.masks.insert(
                        id,
                        Arc::new(FrameMask {
                            mode: mask.mode,
                            commands: Buffer::default().prepare(mask.commands.layout().0),
                        }),
                    );
                }
                DrawingStep::Command(mask, command) => {
                    build.command(&node.drawing, mask, command)?
                }
                DrawingStep::Transition(transition) => {
                    build.transition(node, transition, &self.drawings, &self.pool)?;
                }
                DrawingStep::Publish => {
                    let drawing = self.building.take().unwrap().finish(&self.pool)?;
                    self.drawings.push(drawing);
                }
            }
        }
        progress.build.complete = self.drawings.len() == source.nodes.len();
        Ok(progress)
    }

    /// Publish the restored root after all of its referenced drawings are complete.
    pub fn finish(mut self) -> Result<RetainedScene, RetainError> {
        if self.drawings.len() != self.source.0.nodes.len() {
            return Err(retained::error(BuildErrorKind::Incomplete));
        }
        Ok(RetainedScene {
            drawing: self.drawings.pop().unwrap(),
            to_parent: self.source.0.to_parent,
            pool: self.pool,
        })
    }
}

impl DrawingResources {
    fn insert(&mut self, old: ResourceHandle, lease: &ResourceLease) -> Result<(), RetainError> {
        let std::collections::btree_map::Entry::Vacant(slot) = self.indices.entry(old) else {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        };
        slot.insert(self.leases.len());
        self.leases.push(lease.clone());
        Ok(())
    }

    fn remap(
        &self,
        handle: &mut ResourceHandle,
        accepts: impl FnOnce(&ResourceView<'_>) -> bool,
    ) -> Result<(), RetainError> {
        let index = self
            .indices
            .get(handle)
            .ok_or_else(|| retained::error(BuildErrorKind::InvalidRecord))?;
        let lease = &self.leases[*index];
        if !accepts(&lease.view()) {
            return Err(retained::error(BuildErrorKind::InvalidRecord));
        }
        *handle = lease.handle();
        Ok(())
    }

    fn remap_images(&self, images: &mut [ResourceHandle]) -> Result<(), RetainError> {
        for image in images {
            self.remap(image, still_image)?;
        }
        Ok(())
    }

    fn remap_effect(&self, effect: &mut FrameEffect, coverage: bool) -> Result<(), RetainError> {
        self.remap(&mut effect.shader, |view| {
            let ResourceView::EffectShader { descriptor, .. } = view else {
                return false;
            };
            descriptor.definition == effect.definition
                && descriptor.accepts(&effect.values)
                && descriptor.textures as usize == effect.images.len()
                && (!coverage || descriptor.output == crate::stage::effect::EffectType::Float)
        })?;
        self.remap_images(&mut effect.images)
    }

    fn remap_command(&self, command: &mut FrameCommand) -> Result<(), RetainError> {
        let brush = match &mut command.op {
            FrameOp::Draw(FrameDraw::Fill { brush, .. } | FrameDraw::Stroke { brush, .. }) => {
                Some(brush)
            }
            FrameOp::Draw(FrameDraw::Sprites(sprites)) => {
                self.remap(&mut sprites.brush.image.resource, still_image)?;
                None
            }
            FrameOp::Draw(FrameDraw::Mesh(mesh)) => {
                self.remap(&mut mesh.brush.image.resource, drawable_image)?;
                None
            }
            FrameOp::Draw(FrameDraw::GlyphRun(glyphs)) => {
                self.remap(&mut glyphs.font, |view| {
                    matches!(view, ResourceView::Font(_))
                })?;
                Some(&mut glyphs.brush)
            }
            FrameOp::PushGroup(group) => {
                // In-memory archives have not passed through serde's skipped
                // transient field. Never restore feedback from the live frame.
                group.feedback = None;
                if let Some(effect) = &mut group.effect {
                    self.remap_effect(effect, false)?;
                }
                if let Some(mask) = &mut group.mask_effect {
                    self.remap_effect(mask, true)?;
                }
                if let Some(mask) = &mut group.image_mask {
                    self.remap_images(&mut mask.images)?;
                }
                None
            }
            _ => None,
        };
        if let Some(Brush::Image(image)) = brush {
            self.remap(&mut image.image.resource, drawable_image)?;
        }
        Ok(())
    }
}
