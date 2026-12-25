//! Compile a live recording and its mask streams in paint order.
use super::*;
pub(super) fn storage_bytes([ops, clips, groups, contexts, draws]: [usize; 5]) -> Option<usize> {
    let n = ops as u64 * size_of::<FrameOpHeader>() as u64
        + clips as u64 * size_of::<Clip>() as u64
        + groups as u64 * size_of::<FrameGroup>() as u64
        + draws as u64 * size_of::<FrameDraw>() as u64
        + contexts as u64 * size_of::<FrameContext>() as u64;
    usize::try_from(n).ok()
}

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

/// One build owns one ticket. Its byte count is authoritative both while
/// copying and after the immutable drawing is published.
pub(super) struct DrawingBudget {
    limit: u64,
    ticket: BudgetTicket,
}

impl DrawingBudget {
    pub(super) fn reserve(
        pool: &BudgetPool,
        limits: BuildLimits,
        bytes: u64,
    ) -> Result<Self, BuildErrorKind> {
        if bytes > limits.max_bytes {
            return Err(BuildErrorKind::Bytes);
        }
        let ticket = pool.reserve(bytes).map_err(|_| BuildErrorKind::Bytes)?;
        Ok(Self {
            limit: limits.max_bytes,
            ticket,
        })
    }

    fn total(&self, release: u64, additional: u64) -> Result<u64, BuildErrorKind> {
        self.ticket
            .bytes()
            .checked_sub(release)
            .and_then(|bytes| bytes.checked_add(additional))
            .filter(|bytes| *bytes <= self.limit)
            .ok_or(BuildErrorKind::Bytes)
    }

    pub(super) fn charge(&mut self, bytes: u64) -> Result<(), BuildErrorKind> {
        let next = self.total(0, bytes)?;
        self.ticket.resize(next).map_err(|_| BuildErrorKind::Bytes)
    }

    pub(super) fn release(&mut self, bytes: u64) {
        self.ticket
            .resize(self.ticket.bytes() - bytes)
            .expect("shrinking drawing storage");
    }

    /// Grow a vector after admitting the entire replacement buffer. Both the
    /// old and new allocations are charged until the allocator returns.
    pub(super) fn reserve_slot<T>(&mut self, values: &mut Vec<T>) -> Result<(), BuildErrorKind> {
        if values.len() == values.capacity() {
            let old = values.capacity();
            values
                .try_reserve_exact(old.max(1))
                .map_err(|_| BuildErrorKind::Bytes)?;
            self.release((old * size_of::<T>()) as u64);
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        scratch: u64,
        additional: u64,
    ) -> Result<BudgetTicket, BuildErrorKind> {
        let retained = self.total(scratch, additional)?;
        self.ticket
            .resize(retained)
            .map_err(|_| BuildErrorKind::Bytes)?;
        Ok(self.ticket)
    }
}

/// Replacement capacity charged before calling `DrawingBudget::reserve_slot`.
pub(super) fn growth_bytes<T>(values: &Vec<T>) -> Option<usize> {
    if values.len() < values.capacity() {
        Some(0)
    } else {
        let old = values.capacity();
        old.checked_add(old.max(1))?.checked_mul(size_of::<T>())
    }
}

impl StepBudget {
    /// Admit one indivisible retention or restore step. The caller checks the
    /// command limit before inspecting its next operation.
    pub(super) fn admit_command(
        &self,
        progress: &mut BuildProgress,
        units: u64,
        bytes: u64,
    ) -> bool {
        debug_assert!(progress.commands < self.max_commands);
        if units > self.max_units - progress.units || bytes > self.max_bytes - progress.bytes {
            progress.minimum_units = units;
            progress.minimum_bytes = bytes;
            return false;
        }
        progress.commands += 1;
        progress.units += units;
        progress.bytes += bytes;
        true
    }
}

use crate::app::VisualLayer;

#[derive(Default)]
struct Layout {
    counts: [usize; 5],
    bytes: u64,
}
impl Layout {
    fn scene(&mut self, scene: &Scene) -> Result<(), BuildErrorKind> {
        let [ops, clips, groups, contexts, draws] = &mut self.counts;
        *ops = ops
            .checked_add(scene.commands().len())
            .ok_or(BuildErrorKind::Capacity)?;
        for command in scene.commands() {
            match command {
                Command::PushClip(_) => *clips += 1,
                Command::PushGroup(_) => *groups += 1,
                Command::PushContext(_) => *contexts += 1,
                Command::Draw(_) => *draws += 1,
                _ => continue,
            }
            self.bytes += payload_bytes(scene, command).ok_or(BuildErrorKind::Bytes)? as u64;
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
        for range in layer.command_owners() {
            if let Some(Ok(sprites)) = &range.sprites {
                let count = sprites.as_slice().len();
                self.bytes += (count * size_of::<FrameSprite>()) as u64;
            }
            if let Some(warp) = &range.image_warp {
                self.bytes += warp.storage_bytes() as u64;
            }
        }
        for group in layer.groups() {
            for effect in group.effect.iter().chain(group.mask_effect.iter()) {
                self.bytes += (std::mem::size_of_val(effect.instance.values())
                    + effect.images.len() * size_of::<ResourceHandle>())
                    as u64;
            }
            if let Some(mask) = &group.image_mask {
                self.bytes += (mask.images.len() * size_of::<ResourceHandle>()) as u64;
            }
        }
        Ok(())
    }
    fn total(&self) -> Result<u64, BuildErrorKind> {
        if self.counts[0] > u32::MAX as usize {
            return Err(BuildErrorKind::Capacity);
        }
        Ok(self.bytes + storage_bytes(self.counts).ok_or(BuildErrorKind::Bytes)? as u64)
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
        limits: BuildLimits,
        pool: &BudgetPool,
    ) -> Result<RenderFrame, BuildError> {
        let key = self.key();
        compile(self, resources, info, transitions, limits, pool).inspect_err(|_| key.cancel())
    }
}

fn compile(
    mut source: RecordedSource,
    resources: ResourceSnapshot,
    info: FrameInfo,
    transitions: &[FrameTransition],
    limits: BuildLimits,
    pool: &BudgetPool,
) -> Result<RenderFrame, BuildError> {
    let layers = &source.plan.layers;
    let mut at = RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: layers
            .first()
            .map_or_else(|| source.geometry[0].id, |l| l.widget_id),
    };
    let error = |kind| BuildError { at, kind };
    if source.key.is_cancelled() {
        return Err(error(BuildErrorKind::Cancelled));
    }
    if info.logical_size.iter().any(|v| !v.is_finite() || *v < 0.)
        || !source.geometry.scale_factor().is_finite()
        || source.geometry.scale_factor() <= 0.
    {
        return Err(error(BuildErrorKind::InvalidRecord));
    }
    let roots = u32::try_from(layers.len()).map_err(|_| error(BuildErrorKind::Capacity))?;
    let mut layout = Layout::default();
    layout.bytes = (size_of::<FrameData>()
        + 4 * size_of::<usize>()
        + size_of::<FrameDrawing>()
        + layers.len() * size_of::<Option<RecordingSource>>()
        + source.plan.subtrees.capacity() * size_of::<FrameSubtree>()
        + source.plan.capture_exclusions.capacity() * size_of::<Range<usize>>())
        as u64;
    for t in transitions {
        layout.bytes += (2 * size_of::<SceneTransition>()
            + 3 * size_of::<Option<WidgetId>>()
            + size_of::<usize>()
            + t.mask
                .as_ref()
                .map_or(0, |m| m.images.len() * size_of::<ResourceHandle>()))
            as u64;
    }
    for (i, layer) in layers.iter().enumerate() {
        layout.layer(layer).map_err(|kind| BuildError {
            at: RecordLocation {
                fragment: i,
                owner: layer.widget_id,
                ..at
            },
            kind,
        })?;
    }
    let mut budget =
        DrawingBudget::reserve(pool, limits, layout.total().map_err(error)?).map_err(error)?;
    let mut recordings = layers
        .iter()
        .map(|layer| match &layer.kind {
            VisualLayerKind::Scene(s) => Some(RecordingSource {
                root: Arc::downgrade(s),
                mask_path: Vec::new(),
            }),
            VisualLayerKind::External { .. } => None,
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
        aa: 1. / source.geometry.scale_factor(),
        ..Default::default()
    };
    for (i, layer) in layers.iter().enumerate() {
        at.fragment = i;
        at.owner = layer.widget_id;
        at.command = 0;
        match &layer.kind {
            VisualLayerKind::Scene(s) => {
                compiler.scene(&mut main, s, Some(layer), i as u32, &mut at)?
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
            }
        }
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
        layout.bytes += (size_of::<FrameMask>()
            + size_of::<Option<RecordingSource>>()
            + at.mask_depth * size_of::<record::MaskId>()
            + 2 * size_of::<usize>()
            + 1024) as u64;
        budget.charge(layout.total().map_err(err)?).map_err(err)?;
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
        &source.geometry,
        &resources,
    )?;
    let RecordedSource {
        key,
        geometry,
        guard,
        ..
    } = source;
    let feedback = commands
        .groups
        .iter()
        .chain(masks.values().flat_map(|m| &m.commands.groups))
        .filter(|g| g.feedback.is_some())
        .map(|g| g.owner);
    let count = feedback.clone().count();
    let feedback_bytes = if count == 0 {
        0
    } else {
        count * (size_of::<FeedbackSnapshot>() + 4 * size_of::<usize>() + size_of::<WidgetId>())
            + 2 * size_of::<usize>()
    };
    let ticket = budget
        .finish(0, feedback_bytes as u64)
        .map_err(retained::error)?;
    let feedback_snapshots = if count == 0 {
        None
    } else {
        let mut owners: Vec<_> = feedback.collect();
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
            geometry,
            drawing: Arc::new(FrameDrawing {
                commands,
                recordings,
                capture_exclusions,
                masks,
                resources,
                transitions: compiled,
                feedback_snapshots,
                _feedback_capture: None,
                ticket,
            }),
            subtrees,
            body_end,
            transition_roots,
            _guard: guard,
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
                    let sprites = sprites.as_ref().map_err(|kind| error(*kind))?;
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

#[derive(Default)]
struct Stream {
    commands: Buffer,
    scopes: Vec<Scope>,
    contexts: usize,
    aa: f64,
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
            FrameOp::Draw(draw) if !self.scopes.is_empty() => {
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
