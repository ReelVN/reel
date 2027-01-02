//! Compile a live recording and its mask streams in paint order.
use super::*;

impl crate::bridge::PresentationBridge {
    /// Recover the flat vectors of a retired frame only when its last reader is gone.
    pub fn recycle(&mut self, previous: RenderFrame) {
        if let Ok(frame) = Arc::try_unwrap(previous.inner)
            && let Ok(drawing) = Arc::try_unwrap(frame.drawing)
        {
            self.reusable = drawing.commands;
            self.reusable.clear();
        }
    }
}

impl StepBudget {
    /// Admit one indivisible retention or restore step. The caller checks the
    /// command limit before inspecting its next operation.
    pub(super) fn admit_command(&self, progress: &mut BuildProgress, units: u64) -> bool {
        debug_assert!(progress.commands < self.max_commands);
        if units > self.max_units - progress.units {
            progress.minimum_units = units;
            return false;
        }
        progress.commands += 1;
        progress.units += units;
        true
    }
}

use crate::app::{LayerMetadata, VisualLayer, VisualLayerMetadata};

const MAX_CACHED_FRAGMENTS: usize = 2048;

#[derive(Clone)]
struct FragmentCacheKey {
    scene: Weak<Scene>,
    transform: [u64; 6],
    widget_id: WidgetId,
    metadata: Option<Weak<LayerMetadata>>,
    aa: u64,
}

impl FragmentCacheKey {
    fn from_layer(layer: &VisualLayer, aa: f64) -> Option<Self> {
        let VisualLayerKind::Scene(scene) = &layer.kind else {
            return None;
        };
        let metadata = match &layer.metadata {
            None => None,
            Some(VisualLayerMetadata::Shared(meta)) => Some(Arc::downgrade(meta)),
            Some(VisualLayerMetadata::Inline { .. }) => return None,
        };
        Some(Self {
            scene: Arc::downgrade(scene),
            transform: layer.transform.as_coeffs().map(f64::to_bits),
            widget_id: layer.widget_id,
            metadata,
            aa: aa.to_bits(),
        })
    }

    fn is_live(&self) -> bool {
        self.scene.strong_count() != 0
            && self.metadata.as_ref().is_none_or(|m| m.strong_count() != 0)
    }
}

impl PartialEq for FragmentCacheKey {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.scene, &other.scene)
            && self.transform == other.transform
            && self.widget_id == other.widget_id
            && self.aa == other.aa
            && match (&self.metadata, &other.metadata) {
                (None, None) => true,
                (Some(a), Some(b)) => Weak::ptr_eq(a, b),
                _ => false,
            }
    }
}
impl Eq for FragmentCacheKey {}

impl Hash for FragmentCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.scene.as_ptr().hash(state);
        self.transform.hash(state);
        self.widget_id.hash(state);
        self.aa.hash(state);
        self.metadata.as_ref().map(Weak::as_ptr).hash(state);
    }
}

struct CompiledFragment {
    snapshot_fingerprint: u64,
    used_handles: smallvec::SmallVec<[ResourceHandle; 4]>,
    counts: [usize; 5],
    buffer: Buffer,
    top_level_ink: InkBounds,
    summary: FragmentSummary,
}

#[derive(Default)]
pub(crate) struct CompiledFragmentCache {
    entries: hashbrown::HashMap<FragmentCacheKey, Arc<CompiledFragment>>,
}

impl std::fmt::Debug for CompiledFragmentCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledFragmentCache")
            .field("len", &self.entries.len())
            .finish()
    }
}

impl CompiledFragmentCache {
    fn get(
        &self,
        key: &FragmentCacheKey,
        resources: &ResourceSnapshot,
    ) -> Option<Arc<CompiledFragment>> {
        let entry = self.entries.get(key)?;
        if entry.snapshot_fingerprint == resources.fingerprint()
            || entry
                .used_handles
                .iter()
                .all(|&handle| resources.lease(handle).is_some())
        {
            Some(entry.clone())
        } else {
            None
        }
    }

    fn insert_batch(&mut self, batch: Vec<(FragmentCacheKey, Arc<CompiledFragment>)>) {
        if self.entries.len() + batch.len() > MAX_CACHED_FRAGMENTS {
            self.entries.retain(|key, _| key.is_live());
            if self.entries.len() + batch.len() > MAX_CACHED_FRAGMENTS {
                self.entries.clear();
            }
        }
        for (key, value) in batch {
            self.entries.insert(key, value);
        }
    }
}

fn summarize_range(
    commands: Commands<'_>,
    base_offset: usize,
) -> (FragmentSummary, smallvec::SmallVec<[ResourceHandle; 4]>) {
    let mut image_handles = smallvec::SmallVec::<[(ResourceHandle, usize); 2]>::new();
    let mut glyph_runs = smallvec::SmallVec::<[usize; 2]>::new();
    let mut used_handles = smallvec::SmallVec::<[ResourceHandle; 4]>::new();
    let mut has_groups_or_masks = false;

    let mut push_used = |handle: ResourceHandle| {
        if !used_handles.contains(&handle) {
            used_handles.push(handle);
        }
    };
    let mut push_image = |handle: ResourceHandle, idx: usize| {
        if !image_handles
            .iter()
            .any(|(existing, _)| *existing == handle)
        {
            image_handles.push((handle, idx));
        }
    };

    for (local_idx, cmd) in commands.iter().enumerate() {
        let idx = base_offset + local_idx;
        match cmd.op {
            FrameOp::PushGroup(group) => {
                has_groups_or_masks = true;
                for effect in group.effect.iter().chain(group.mask_effect.iter()) {
                    push_used(effect.shader);
                    for &handle in &effect.images {
                        push_used(handle);
                        push_image(handle, idx);
                    }
                }
                if let Some(mask) = &group.image_mask {
                    for &handle in &mask.images {
                        push_used(handle);
                        push_image(handle, idx);
                    }
                }
            }
            FrameOp::PopGroup => {
                has_groups_or_masks = true;
            }
            FrameOp::Draw(draw) => match draw {
                FrameDraw::Fill {
                    brush: Brush::Image(brush),
                    ..
                }
                | FrameDraw::Stroke {
                    brush: Brush::Image(brush),
                    ..
                } => {
                    push_used(brush.image.resource);
                    push_image(brush.image.resource, idx);
                }
                FrameDraw::Sprites(s) => {
                    push_used(s.brush.image.resource);
                    push_image(s.brush.image.resource, idx);
                }
                FrameDraw::Mesh(mesh) => {
                    push_used(mesh.brush.image.resource);
                    push_image(mesh.brush.image.resource, idx);
                }
                FrameDraw::GlyphRun(g) => {
                    glyph_runs.push(idx);
                    push_used(g.font);
                    if let Brush::Image(brush) = &g.brush {
                        push_used(brush.image.resource);
                        push_image(brush.image.resource, idx);
                    }
                }
                FrameDraw::External(ext) => {
                    push_used(ext.resource);
                }
                _ => {}
            },
            _ => {}
        }
    }

    (
        FragmentSummary {
            commands: base_offset..(base_offset + commands.len()),
            image_handles,
            glyph_runs,
            has_groups_or_masks,
        },
        used_handles,
    )
}

#[derive(Default)]
struct Layout {
    counts: [usize; 5],
}
impl Layout {
    fn scene(&mut self, scene: &Scene) -> Result<(), BuildErrorKind> {
        let [ops, clips, groups, contexts, draws] = &mut self.counts;
        *ops = ops
            .checked_add(scene.commands().len())
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or(BuildErrorKind::Capacity)?;
        for command in scene.commands() {
            match command {
                Command::PushClip(_) => *clips += 1,
                Command::PushGroup(_) => *groups += 1,
                Command::PushContext(_) => *contexts += 1,
                Command::Draw(_) => *draws += 1,
                _ => continue,
            }
        }
        Ok(())
    }
    fn layer(&mut self, layer: &VisualLayer) -> Result<(), BuildErrorKind> {
        match &layer.kind {
            VisualLayerKind::Scene(scene) => self.scene(scene)?,
            VisualLayerKind::External { .. } => {
                self.counts[0] += 1;
                self.counts[4] += 1;
            }
        }
        if self.counts[0] > u32::MAX as usize {
            return Err(BuildErrorKind::Capacity);
        }
        Ok(())
    }
}

impl RecordedSource {
    /// Consume this recording to build one complete frame. On failure the candidate
    /// is cancelled, including any receipt still held by its presentation bridge.
    pub fn compile(
        self,
        resources: ResourceSnapshot,
        info: FrameInfo,
        transitions: &[FrameTransition],
    ) -> Result<RenderFrame, BuildError> {
        let key = self.key();
        compile(self, resources, info, transitions).inspect_err(|_| key.cancel())
    }
}

fn compile(
    mut source: RecordedSource,
    resources: ResourceSnapshot,
    info: FrameInfo,
    transitions: &[FrameTransition],
) -> Result<RenderFrame, BuildError> {
    let layers = &source.plan.layers;
    let mut at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: layers
            .first()
            .map_or_else(|| source.candidate.geometry[0].id, |l| l.widget_id),
    };
    let error = |kind| BuildError { at, kind };
    if source.key.is_cancelled() {
        return Err(error(BuildErrorKind::Cancelled));
    }
    if info.logical_size.iter().any(|v| !v.is_finite() || *v < 0.)
        || !source.candidate.geometry.scale_factor().is_finite()
        || source.candidate.geometry.scale_factor() <= 0.
    {
        return Err(error(BuildErrorKind::InvalidRecord));
    }
    let roots = u32::try_from(layers.len()).map_err(|_| error(BuildErrorKind::Capacity))?;
    let aa = 1. / source.candidate.geometry.scale_factor();

    let mut cache_keys: Vec<Option<FragmentCacheKey>> = Vec::with_capacity(layers.len());
    let mut cached_fragments: Vec<Option<Arc<CompiledFragment>>> = Vec::with_capacity(layers.len());
    {
        let cache = source.fragment_cache.lock().unwrap();
        for layer in layers {
            let key = FragmentCacheKey::from_layer(layer, aa);
            let hit = key.as_ref().and_then(|k| cache.get(k, &resources));
            cache_keys.push(key);
            cached_fragments.push(hit);
        }
    }

    let mut layout = Layout::default();
    let mut layer_counts: Vec<[usize; 5]> = Vec::with_capacity(layers.len());
    for (i, layer) in layers.iter().enumerate() {
        if let Some(frag) = &cached_fragments[i] {
            for (dst, &src) in layout.counts.iter_mut().zip(&frag.counts) {
                *dst = dst.checked_add(src).ok_or(BuildError {
                    at: RecordLocation {
                        fragment: i,
                        owner: layer.widget_id,
                        ..at
                    },
                    kind: BuildErrorKind::Capacity,
                })?;
            }
            if layout.counts[0] > u32::MAX as usize {
                return Err(BuildError {
                    at: RecordLocation {
                        fragment: i,
                        owner: layer.widget_id,
                        ..at
                    },
                    kind: BuildErrorKind::Capacity,
                });
            }
            layer_counts.push(frag.counts);
        } else {
            let mut single = Layout::default();
            single.layer(layer).map_err(|kind| BuildError {
                at: RecordLocation {
                    fragment: i,
                    owner: layer.widget_id,
                    ..at
                },
                kind,
            })?;
            for (dst, &src) in layout.counts.iter_mut().zip(&single.counts) {
                *dst = dst.checked_add(src).ok_or(BuildError {
                    at: RecordLocation {
                        fragment: i,
                        owner: layer.widget_id,
                        ..at
                    },
                    kind: BuildErrorKind::Capacity,
                })?;
            }
            if layout.counts[0] > u32::MAX as usize {
                return Err(BuildError {
                    at: RecordLocation {
                        fragment: i,
                        owner: layer.widget_id,
                        ..at
                    },
                    kind: BuildErrorKind::Capacity,
                });
            }
            layer_counts.push(single.counts);
        }
    }
    let mut recordings = layers
        .iter()
        .map(|layer| match &layer.kind {
            VisualLayerKind::Scene(s)
                if !matches!(layer.metadata, Some(VisualLayerMetadata::Inline { .. })) =>
            {
                Some(RecordingSource {
                    root: Arc::downgrade(s),
                    mask_path: Vec::new(),
                })
            }
            _ => None,
        })
        .collect();
    let mut compiler = Compiler {
        resources: &resources,
        recordings: &mut recordings,
        roots,
        ids: hashbrown::HashMap::new(),
        pending: Vec::new(),
    };
    let mut main = Stream {
        commands: std::mem::take(&mut source.reusable).prepare(layout.counts),
        aa,
        ..Default::default()
    };
    let mut fragments = Vec::with_capacity(layers.len());
    let mut newly_compiled = Vec::new();
    for (i, layer) in layers.iter().enumerate() {
        at.fragment = i;
        at.owner = layer.widget_id;
        at.command = 0;
        let cmd_base = main.commands.ops.len();
        if let Some(frag) = &cached_fragments[i] {
            main.commands.splice_from(&frag.buffer, i as u32, i);
            main.add_ink(frag.top_level_ink);
            let mut summary = FragmentSummary {
                commands: cmd_base..(cmd_base + frag.summary.commands.end),
                image_handles: smallvec::SmallVec::with_capacity(frag.summary.image_handles.len()),
                glyph_runs: smallvec::SmallVec::with_capacity(frag.summary.glyph_runs.len()),
                has_groups_or_masks: frag.summary.has_groups_or_masks,
            };
            for &(handle, local_idx) in &frag.summary.image_handles {
                summary.image_handles.push((handle, cmd_base + local_idx));
            }
            for &local_idx in &frag.summary.glyph_runs {
                summary.glyph_runs.push(cmd_base + local_idx);
            }
            fragments.push(summary);
            continue;
        }
        match &layer.kind {
            VisualLayerKind::Scene(s) => {
                let pending_before = compiler.pending.len();
                if newly_compiled.len() < MAX_CACHED_FRAGMENTS
                    && let Some(cache_key) = cache_keys[i].take()
                    && !s.commands().is_empty()
                {
                    let mut local = Stream {
                        commands: Buffer::default().prepare(layer_counts[i]),
                        aa,
                        track_top_level_ink: true,
                        ..Default::default()
                    };
                    let mut local_at = at;
                    match compiler.scene(&mut local, s, Some(layer), i as u32, &mut local_at) {
                        Ok(())
                            if local.scopes.is_empty()
                                && local.contexts == 0
                                && compiler.pending.len() == pending_before =>
                        {
                            at = local_at;
                            let top_level_ink = local.top_level_ink;
                            let buf = local.commands;
                            let (local_summary, used_handles) = summarize_range(buf.view(), 0);
                            main.commands.splice_from(&buf, i as u32, i);
                            main.add_ink(top_level_ink);
                            let mut summary = FragmentSummary {
                                commands: cmd_base..(cmd_base + local_summary.commands.end),
                                image_handles: smallvec::SmallVec::with_capacity(
                                    local_summary.image_handles.len(),
                                ),
                                glyph_runs: smallvec::SmallVec::with_capacity(
                                    local_summary.glyph_runs.len(),
                                ),
                                has_groups_or_masks: local_summary.has_groups_or_masks,
                            };
                            for &(handle, local_idx) in &local_summary.image_handles {
                                summary.image_handles.push((handle, cmd_base + local_idx));
                            }
                            for &local_idx in &local_summary.glyph_runs {
                                summary.glyph_runs.push(cmd_base + local_idx);
                            }
                            fragments.push(summary);
                            newly_compiled.push((
                                cache_key,
                                Arc::new(CompiledFragment {
                                    snapshot_fingerprint: resources.fingerprint(),
                                    used_handles,
                                    counts: layer_counts[i],
                                    buffer: buf,
                                    top_level_ink,
                                    summary: local_summary,
                                }),
                            ));
                            continue;
                        }
                        Err(err) if main.scopes.is_empty() && main.contexts == 0 => {
                            return Err(err);
                        }
                        _ => {
                            // Unbalanced scope across fragments or contains masks: fall back to direct compilation.
                            compiler.pending.truncate(pending_before);
                            compiler
                                .recordings
                                .truncate(roots as usize + pending_before);
                            compiler.ids.retain(|_, id| (*id as usize) < pending_before);
                        }
                    }
                }
                compiler.scene(&mut main, s, Some(layer), i as u32, &mut at)?;
                let slice = main
                    .commands
                    .view()
                    .slice(cmd_base..main.commands.ops.len());
                let (summary, _) = summarize_range(slice, cmd_base);
                fragments.push(summary);
            }
            VisualLayerKind::External {
                token,
                bounds,
                content_transform,
            } => {
                let resource = resources.external(*token).ok_or(BuildError {
                    at,
                    kind: BuildErrorKind::MissingExternal { token: *token },
                })?;
                let transform = layer.transform * *content_transform;
                if !finite(transform) || !bounds.is_finite() {
                    return Err(BuildError {
                        at,
                        kind: BuildErrorKind::InvalidRecord,
                    });
                }
                main.add_ink(inflate_aa(
                    InkBounds::Rect(*bounds).transformed(transform),
                    main.aa,
                ));
                main.commands.push(FrameCommand {
                    origin: CommandOrigin {
                        source: i as u32,
                        local: LocalId::None,
                        at,
                    },
                    op: FrameOp::Draw(FrameDraw::External(ExternalDraw {
                        resource,
                        token: *token,
                        owner: layer.widget_id,
                        local_bounds: *bounds,
                        content_to_window: transform,
                    })),
                });
                fragments.push(FragmentSummary {
                    commands: cmd_base..(cmd_base + 1),
                    image_handles: Default::default(),
                    glyph_runs: Default::default(),
                    has_groups_or_masks: false,
                });
            }
        }
    }
    if !newly_compiled.is_empty() {
        source
            .fragment_cache
            .lock()
            .unwrap()
            .insert_batch(newly_compiled);
    }
    let commands = main.finish(at)?;
    // Assign mask IDs in encounter order. Each new definition can append its
    // own children without recursion, copying a scene or walking back to its root.
    let mut masks = BTreeMap::new();
    while masks.len() < compiler.pending.len() {
        let index = masks.len();
        let (scene, mode, mut at) = compiler.pending[index];
        let err = |kind| BuildError { at, kind };
        let mut layout = Layout::default();
        layout.scene(scene).map_err(err)?;
        let mut stream = Stream {
            commands: Buffer::default().prepare(layout.counts),
            ..Default::default()
        };
        compiler.scene(&mut stream, scene, None, roots + index as u32, &mut at)?;
        masks.insert(
            index as u32,
            Arc::new(FrameMask {
                mode,
                commands: stream.finish(at)?,
            }),
        );
    }
    let subtrees = std::mem::take(&mut source.plan.subtrees);
    let body_end = source.plan.body_commands;
    let capture_exclusions = std::mem::take(&mut source.plan.capture_exclusions);
    let (compiled, transition_roots) = retained::compile_transitions(
        transitions,
        &subtrees,
        body_end,
        &source.candidate.geometry,
        &resources,
    )?;
    let RecordedSource { key, candidate, .. } = source;
    let feedback = commands
        .groups
        .iter()
        .chain(masks.values().flat_map(|m| &m.commands.groups))
        .filter(|g| g.feedback.is_some())
        .map(|g| g.owner);
    let mut owners: Vec<_> = feedback.collect();
    let feedback_snapshots = if owners.is_empty() {
        None
    } else {
        owners.sort_unstable_by_key(|owner| owner.0);
        owners.dedup();
        Some(Arc::from(
            owners
                .into_iter()
                .map(|owner| Arc::new(FeedbackSnapshot::new(owner)))
                .collect::<Vec<_>>(),
        ))
    };
    Ok(RenderFrame {
        feedback_capture: None,
        inner: Arc::new(FrameData {
            key,
            info,
            candidate,
            drawing: Arc::new(FrameDrawing {
                commands,
                recordings,
                fragments,
                capture_exclusions,
                masks,
                resources,
                transitions: compiled,
                feedback_snapshots,
                _feedback_capture: None,
            }),
            subtrees,
            body_end,
            transition_roots,
        }),
    })
}

struct Compiler<'a, 'r> {
    resources: &'r ResourceSnapshot,
    recordings: &'r mut Vec<Option<RecordingSource>>,
    roots: u32,
    ids: hashbrown::HashMap<(*const Scene, record::MaskId), u32>,
    pending: Vec<(&'a Scene, MaskMode, RecordLocation)>,
}
impl<'a> Compiler<'a, '_> {
    fn scene(
        &mut self,
        stream: &mut Stream,
        scene: &'a Scene,
        layer: Option<&VisualLayer>,
        source: u32,
        at: &mut RecordLocation,
    ) -> Result<(), BuildError> {
        let transform = layer.map_or(Affine::IDENTITY, |l| l.transform);
        let mut owners = layer.map_or(&[][..], |l| l.command_owners());
        let mut groups = layer.map_or(&[][..], |l| l.groups());
        for (position, command) in scene.commands().iter().enumerate() {
            at.command = position;
            if let Some(range) = owners.first() {
                at.owner = range.owner;
            }
            let error = |kind| BuildError { at: *at, kind };
            let mut mask = None;
            let mut meta = None;
            if let Command::PushGroup(id) = command {
                let group = if layer.is_some() {
                    let Some((group, rest)) = groups.split_first() else {
                        return Err(error(BuildErrorKind::MissingGroupMetadata));
                    };
                    if group.command != position {
                        return Err(error(BuildErrorKind::MissingGroupMetadata));
                    }
                    groups = rest;
                    let mut m = group.clone();
                    m.effect_transform = transform * m.effect_transform;
                    m
                } else {
                    GroupMetadata {
                        feedback: None,
                        command: position,
                        owner: at.owner,
                        effect_transform: Affine::IDENTITY,
                        image_mask: None,
                        effect: None,
                        mask_effect: None,
                        invert: 0.,
                        blend: None,
                    }
                };
                if let Some(applied) = &scene.group(*id).mask {
                    let key = (std::ptr::from_ref(scene), applied.mask);
                    let index = if let Some(index) = self.ids.get(&key) {
                        *index
                    } else {
                        if self.recordings.len() >= u32::MAX as usize {
                            return Err(error(BuildErrorKind::Capacity));
                        }
                        let index = self.recordings.len() as u32 - self.roots;
                        let definition = scene.mask(applied.mask);
                        let mut recording = self.recordings[source as usize]
                            .clone()
                            .expect("scene recording");
                        recording.mask_path.push(applied.mask);
                        self.recordings.push(Some(recording));
                        self.pending.push((
                            &definition.scene,
                            definition.mode,
                            RecordLocation {
                                owner: group.owner,
                                mask_depth: at.mask_depth + 1,
                                command: 0,
                                ..*at
                            },
                        ));
                        self.ids.insert(key, index);
                        index
                    };
                    mask = Some(MaskUse {
                        mask: index,
                        transform: transform * applied.transform,
                    });
                }
                meta = Some(group);
            }
            let range = owners.first();
            let paint = range.map_or_else(ImagePaint::default, |r| ImagePaint {
                color: r.image_color,
                appearance: r.image_appearance.map(|a| a.transformed(transform)),
                source_rect: r.image_source_rect,
                sampling_transform: r.image_sampling_transform,
                resource: r.image_resource,
            });
            let (local, mut op) =
                make_op(scene, command, transform, meta, mask, paint, self.resources)
                    .map_err(error)?;
            if let Some(r) = range {
                if let Some(warp) = &r.image_warp {
                    op = FrameOp::Draw(FrameDraw::Mesh(
                        FrameMesh::from_fill(op, warp).map_err(error)?,
                    ));
                } else if let Some(sprites) = &r.sprites {
                    op = FrameOp::Draw(FrameDraw::Sprites(
                        FrameSprites::from_fill(op, sprites).map_err(error)?,
                    ));
                }
                if r.commands.end == position + 1 {
                    owners = &owners[1..];
                }
            }
            validate_op(&op).map_err(error)?;
            stream.emit(FrameCommand {
                origin: CommandOrigin {
                    source,
                    local,
                    at: *at,
                },
                op,
            })?;
        }
        at.command = scene.commands().len();
        Ok(())
    }
}

struct Stream {
    commands: Buffer,
    scopes: Vec<Scope>,
    contexts: usize,
    aa: f64,
    top_level_ink: InkBounds,
    track_top_level_ink: bool,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            commands: Buffer::default(),
            scopes: Vec::new(),
            contexts: 0,
            aa: 0.,
            top_level_ink: InkBounds::Empty,
            track_top_level_ink: false,
        }
    }
}
struct Scope {
    kind: ScopeKind,
    group: usize,
    ink: InkBounds,
}
impl Stream {
    fn finish(self, at: RecordLocation) -> Result<Buffer, BuildError> {
        if self.scopes.is_empty() && self.contexts == 0 {
            Ok(self.commands)
        } else {
            Err(BuildError {
                at,
                kind: BuildErrorKind::InvalidRecord,
            })
        }
    }
    fn add_ink(&mut self, ink: InkBounds) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.ink = scope.ink.union(ink);
        } else if self.track_top_level_ink {
            self.top_level_ink = self.top_level_ink.union(ink);
        }
    }
    fn emit(&mut self, command: FrameCommand) -> Result<(), BuildError> {
        let at = command.origin.at;
        match &command.op {
            FrameOp::PushGroup(_) | FrameOp::PushClip(_) => {
                let group = self.commands.groups.len();
                let kind = if matches!(command.op, FrameOp::PushGroup(_)) {
                    ScopeKind::Group
                } else {
                    ScopeKind::Clip
                };
                self.scopes.push(Scope {
                    kind,
                    group,
                    ink: InkBounds::Empty,
                });
            }
            FrameOp::PopGroup | FrameOp::PopClip => {
                let expected = if matches!(command.op, FrameOp::PopGroup) {
                    ScopeKind::Group
                } else {
                    ScopeKind::Clip
                };
                let Some(scope) = self.scopes.pop().filter(|s| s.kind == expected) else {
                    let kind = if self.scopes.iter().any(|s| s.kind == expected) {
                        BuildErrorKind::UnsupportedRecord
                    } else {
                        BuildErrorKind::InvalidRecord
                    };
                    return Err(BuildError { at, kind });
                };
                let ink = if scope.kind == ScopeKind::Clip {
                    scope.ink
                } else {
                    let group = &mut self.commands.groups[scope.group];
                    group.ink_bounds = if group.feedback.is_some() {
                        InkBounds::Unbounded
                    } else if let Some(effect) = &group.effect {
                        InkBounds::Rect(effect.bounds).transformed(group.effect_to_target)
                    } else if group.filters.is_empty() {
                        scope.ink
                    } else {
                        InkBounds::Unbounded
                    };
                    group.ink_bounds
                };
                self.add_ink(ink);
            }
            FrameOp::PushContext(_) => self.contexts += 1,
            FrameOp::PopContext => {
                self.contexts = self.contexts.checked_sub(1).ok_or(BuildError {
                    at,
                    kind: BuildErrorKind::InvalidRecord,
                })?
            }
            FrameOp::Draw(draw) if self.track_top_level_ink || !self.scopes.is_empty() => {
                // Local masks can be sampled with multiple target transforms.
                self.add_ink(if at.mask_depth > 0 {
                    InkBounds::Unbounded
                } else {
                    draw_ink(draw, self.aa)
                });
            }
            FrameOp::Draw(_) => {}
        }
        self.commands.push(command);
        Ok(())
    }
}

fn draw_ink(draw: &FrameDraw, aa: f64) -> InkBounds {
    let (mut ink, transform) = match draw {
        FrameDraw::Sprites(s) => (s.ink_bounds(), s.transform),
        FrameDraw::Mesh(m) => (m.ink_bounds(), m.transform),
        FrameDraw::Fill {
            shape, transform, ..
        }
        | FrameDraw::Stroke {
            shape, transform, ..
        } => {
            let ink = match shape {
                Geometry::Rect(r) => InkBounds::Rect(*r),
                Geometry::RoundedRect(r) => InkBounds::Rect(r.rect()),
                Geometry::Path(p) => p.elements().iter().fold(InkBounds::Empty, |ink, element| {
                    let r = match *element {
                        PathEl::MoveTo(a) | PathEl::LineTo(a) => Rect::from_points(a, a),
                        PathEl::QuadTo(a, b) => Rect::from_points(a, b),
                        PathEl::CurveTo(a, b, c) => Rect::from_points(a, b).union_pt(c),
                        PathEl::ClosePath => return ink,
                    };
                    ink.union(InkBounds::Rect(r))
                }),
            };
            (ink, *transform)
        }
        FrameDraw::BlurredRoundedRect(d) => {
            let pad = d.std_dev * 3.;
            (InkBounds::Rect(d.rect.inflate(pad, pad)), d.transform)
        }
        _ => return InkBounds::Unbounded,
    };
    if let FrameDraw::Stroke { stroke, .. } = draw
        && let InkBounds::Rect(r) = ink
    {
        let pad = stroke.width * stroke.miter_limit.max(1.);
        ink = InkBounds::Rect(r.inflate(pad, pad));
    }
    inflate_aa(ink.transformed(transform), aa)
}
