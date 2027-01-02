//! Immutable paint retention. No candidate, widget state, task, or input lease escapes.
use super::*;
use crate::resources::{ResourceHandle, ResourceLease};
use std::collections::BTreeSet;

pub type RetainError = BuildError;

#[derive(Clone, Debug)]
pub struct RetainedScene {
    pub(crate) drawing: Arc<FrameDrawing>,
    pub(crate) to_parent: Affine,
}
impl RetainedScene {
    pub fn drawing(&self) -> &FrameDrawing {
        &self.drawing
    }
    pub fn to_parent(&self) -> Affine {
        self.to_parent
    }
}
#[derive(Clone, Debug)]
pub struct FrameTransition {
    pub root: Option<WidgetId>,
    pub previous: RetainedScene,
    pub progress: f32,
    pub mask: Option<PaintImageMask>,
}
#[derive(Clone, Debug)]
pub struct SceneTransition {
    pub commands: Range<usize>,
    /// Effective inclusion of the transition target and its ancestors.
    pub capture_included: bool,
    pub previous: RetainedScene,
    pub progress: f32,
    pub mask: Option<FrameImageMask>,
    pub parent_to_window: Affine,
    pub mask_to_window: Affine,
}
fn location(owner: Option<WidgetId>) -> RecordLocation {
    RecordLocation {
        fragment: 0,
        command: 0,
        mask_depth: 0,
        owner: owner.unwrap_or_else(|| WidgetId(std::num::NonZeroU64::new(1).unwrap())),
    }
}
pub(crate) fn error(kind: BuildErrorKind) -> BuildError {
    BuildError {
        at: location(None),
        kind,
    }
}
fn transforms(
    geometry: &PresentedGeometryView,
    root: Option<WidgetId>,
) -> Result<(Affine, Affine), BuildError> {
    let Some(root) = root else {
        return Ok((Affine::IDENTITY, Affine::IDENTITY));
    };
    let record = geometry.get(root).ok_or(BuildError {
        at: location(Some(root)),
        kind: BuildErrorKind::InvalidRecord,
    })?;
    let parent = record
        .parent
        .map_or(Affine::IDENTITY, |i| geometry[i].window_transform);
    Ok((parent, record.window_transform))
}
pub(super) fn compile_transitions(
    input: &[FrameTransition],
    subtrees: &[FrameSubtree],
    body_end: usize,
    geometry: &PresentedGeometryView,
    resources: &ResourceSnapshot,
) -> Result<(Vec<SceneTransition>, Vec<Option<WidgetId>>), BuildError> {
    let mut output = Vec::with_capacity(input.len());
    for transition in input {
        if !transition.progress.is_finite() || !(0. ..=1.).contains(&transition.progress) {
            return Err(error(BuildErrorKind::InvalidRecord));
        }
        let (commands, order, capture_included) = match transition.root {
            Some(widget) => {
                let (index, subtree) = subtrees
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.widget == widget)
                    .ok_or_else(|| error(BuildErrorKind::InvalidRecord))?;
                if subtree.suppressed_by_ancestor {
                    continue;
                }
                (subtree.commands.clone(), index, subtree.capture_included)
            }
            None => (0..body_end, 0, true),
        };
        let (parent_to_window, mask_to_window) = transforms(geometry, transition.root)?;
        let mask = transition
            .mask
            .as_ref()
            .map(|mask| {
                let images = mask
                    .images
                    .iter()
                    .map(|image| {
                        resources
                            .contains_image(image.handle())
                            .then_some(image.handle())
                            .ok_or_else(|| error(BuildErrorKind::InvalidRecord))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(FrameImageMask {
                    program: mask.program.clone(),
                    images,
                    bounds: mask.bounds,
                    parameters: mask.parameters,
                })
            })
            .transpose()?;
        output.push((
            order,
            transition.root,
            SceneTransition {
                commands,
                capture_included,
                previous: transition.previous.clone(),
                progress: transition.progress,
                mask,
                parent_to_window,
                mask_to_window,
            },
        ));
    }
    output.sort_unstable_by_key(|(order, _, t)| (t.commands.start, t.commands.end, *order));
    for pair in output.windows(2) {
        if pair[0].2.commands.end > pair[1].2.commands.start {
            return Err(error(BuildErrorKind::InvalidRecord));
        }
    }
    Ok(output
        .into_iter()
        .map(|(_, root, transition)| (transition, root))
        .unzip())
}

/// Validate selected subtree boundaries and archive input before publication.
#[derive(Default)]
pub(super) struct Balance {
    scopes: Vec<ScopeKind>,
    contexts: usize,
}
impl Balance {
    pub(super) fn command(&mut self, op: &OpRef<'_>) -> Result<(), RetainError> {
        let invalid = || error(BuildErrorKind::InvalidRecord);
        match op {
            FrameOp::PushClip(_) => self.scopes.push(ScopeKind::Clip),
            FrameOp::PushGroup(_) => self.scopes.push(ScopeKind::Group),
            FrameOp::PopClip => self.pop(ScopeKind::Clip)?,
            FrameOp::PopGroup => self.pop(ScopeKind::Group)?,
            FrameOp::PushContext(_) => self.contexts += 1,
            FrameOp::PopContext => {
                self.contexts = self.contexts.checked_sub(1).ok_or_else(invalid)?
            }
            _ => {}
        }
        Ok(())
    }
    fn pop(&mut self, expected: ScopeKind) -> Result<(), RetainError> {
        if self.scopes.pop() == Some(expected) {
            Ok(())
        } else {
            Err(error(BuildErrorKind::InvalidRecord))
        }
    }
    pub(super) fn finish(&self) -> Result<(), RetainError> {
        if self.scopes.is_empty() && self.contexts == 0 {
            Ok(())
        } else {
            Err(error(BuildErrorKind::InvalidRecord))
        }
    }
}

/// Incrementally copy an accepted drawing. Dropping the build cancels the copy.
pub struct RetainBuild {
    state: Result<Retaining, BuildError>,
}

impl RetainBuild {
    /// Select the root of the picture to keep. A missing root selects the stage.
    pub fn new(frame: &RenderFrame, root: Option<WidgetId>) -> Result<Self, BuildError> {
        let state = Retaining::new(frame, root)?;
        Ok(Self { state: Ok(state) })
    }

    /// Resume the copy. An error releases the partial drawing immediately and
    /// remains the result of subsequent calls to `step` and `finish`.
    pub fn step(&mut self, budget: StepBudget) -> Result<BuildProgress, BuildError> {
        let work = self.state.as_mut().map_err(|error| *error)?;
        let result = work.step(budget);
        if let Err(error) = result {
            self.state = Err(error);
        }
        result
    }

    /// Publish the completed drawing and discard its temporary storage.
    pub fn finish(self) -> Result<RetainedScene, BuildError> {
        self.state?.finish()
    }
}

struct Retaining {
    source: Arc<FrameDrawing>,
    feedback_snapshots: Option<Arc<[Arc<FeedbackSnapshot>]>>,
    feedback_capture: Option<FeedbackCapture>,
    range: Range<usize>,
    to_parent: Affine,
    commands: Buffer,
    recordings: Vec<Option<RecordingSource>>,
    capture_exclusions: Vec<Range<usize>>,
    masks: BTreeMap<u32, Arc<FrameMask>>,
    mask_queue: Vec<u32>,
    mask_next: usize,
    mask_command: usize,
    handles: BTreeSet<ResourceHandle>,
    leases: Vec<ResourceLease>,
    transitions: Vec<SceneTransition>,
    transition_selection: Vec<bool>,
    transition_next: usize,
    balance: Balance,
}

impl Retaining {
    fn new(frame: &RenderFrame, root: Option<WidgetId>) -> Result<Self, BuildError> {
        let mut range = match root {
            None => 0..frame.inner.body_end,
            Some(widget) => frame
                .inner
                .subtrees
                .iter()
                .find(|s| s.widget == widget)
                .ok_or_else(|| error(BuildErrorKind::InvalidRecord))?
                .commands
                .clone(),
        };
        let (parent, _) = transforms(frame.geometry(), root)?;
        let to_parent = parent.inverse();
        let parent_invertible = finite(to_parent);
        let to_parent = if parent_invertible {
            to_parent
        } else {
            range.end = range.start;
            Affine::IDENTITY
        };
        let selected_commands = frame.commands().slice(range.clone());
        let mut counts = [selected_commands.len(), 0, 0, 0, 0];
        let mut feedback_count = 0;
        for header in selected_commands.headers() {
            match header.op {
                FrameOp::PushClip(_) => counts[1] += 1,
                FrameOp::PushGroup(i) => {
                    counts[2] += 1;
                    feedback_count += usize::from(
                        frame.drawing().commands.groups[i as usize]
                            .feedback
                            .is_some(),
                    );
                }
                FrameOp::PushContext(_) => counts[3] += 1,
                FrameOp::Draw(_) => counts[4] += 1,
                _ => {}
            }
        }
        let capture_exclusions = frame
            .drawing()
            .capture_exclusions
            .iter()
            .filter_map(|excluded| {
                let start = excluded.start.max(range.start);
                let end = excluded.end.min(range.end);
                (start < end).then(|| start - range.start..end - range.start)
            })
            .collect();
        let commands = Buffer::default().prepare(counts);
        let feedback_snapshots: Option<Arc<[Arc<FeedbackSnapshot>]>> = if feedback_count == 0 {
            None
        } else {
            let mut selected = Vec::with_capacity(feedback_count);
            for command in selected_commands.iter() {
                if let FrameOp::PushGroup(group) = &command.op
                    && group.feedback.is_some()
                    && let Some(snapshot) = frame.drawing().feedback_snapshot(group.owner)
                    && !selected.iter().any(|sample| Arc::ptr_eq(sample, snapshot))
                {
                    selected.push(snapshot.clone());
                }
            }
            Some(Arc::from(selected))
        };
        let feedback_capture = feedback_snapshots
            .as_ref()
            .map(|samples| FeedbackCapture::new(samples.clone()));
        // Numeric command ranges cannot distinguish empty siblings at the same gap.
        // Consult identities only here; the finished drawing retains no widget geometry.
        let transition_selection = frame
            .inner
            .transition_roots
            .iter()
            .map(|target| {
                parent_invertible
                    && match (root, target) {
                        (None, _) => true,
                        (Some(root), Some(target)) => {
                            frame.geometry().contains_in_scope(*target, root)
                        }
                        (Some(_), None) => false,
                    }
            })
            .collect();
        Ok(Self {
            source: frame.inner.drawing.clone(),
            feedback_snapshots,
            feedback_capture,
            range,
            to_parent,
            commands,
            recordings: frame.drawing().recordings.clone(),
            capture_exclusions,
            masks: BTreeMap::new(),
            mask_queue: Vec::new(),
            mask_next: 0,
            handles: BTreeSet::new(),
            leases: Vec::new(),
            mask_command: 0,
            transitions: Vec::new(),
            transition_selection,
            transition_next: 0,
            balance: Balance::default(),
        })
    }

    fn complete(&self) -> bool {
        self.commands.ops.len() == self.range.len()
            && self.mask_next == self.mask_queue.len()
            && self.transition_next == self.source.transitions.len()
            && self.handles.is_empty()
    }

    fn step(&mut self, budget: StepBudget) -> Result<BuildProgress, BuildError> {
        let mut progress = BuildProgress::default();
        while progress.commands < budget.max_commands {
            if self.commands.ops.len() < self.range.len() {
                let command = self
                    .source
                    .commands()
                    .at(self.range.start + self.commands.ops.len());
                if !budget.admit_command(&mut progress, command_bytes(command).div_ceil(8)) {
                    break;
                }
                self.balance
                    .command(&command.op)
                    .map_err(|error| BuildError {
                        at: command.origin.at,
                        ..error
                    })?;
                command_resources(command, &mut self.handles, &mut self.mask_queue);
                self.commands.push(command.detached_payload());
            } else if let Some(&id) = self.mask_queue.get(self.mask_next) {
                // Masks are immutable compiled streams. Share their payloads and visit
                // only the commands needed to collect transitive resource references.
                if !self.masks.contains_key(&id) {
                    let mask = &self.source.masks[&id];
                    if let Some(command) = mask.commands().get(self.mask_command) {
                        if !budget.admit_command(
                            &mut progress,
                            1 + resource_handles(command).count() as u64,
                        ) {
                            break;
                        }
                        command_resources(command, &mut self.handles, &mut self.mask_queue);
                        self.mask_command += 1;
                        continue;
                    }
                    self.masks.insert(id, mask.clone());
                }
                self.mask_command = 0;
                self.mask_next += 1;
            } else if let Some(transition) = self.source.transitions.get(self.transition_next) {
                let selected = self.transition_selection[self.transition_next];
                let units = if selected {
                    transition
                        .mask
                        .as_ref()
                        .map_or(1, |mask| 1 + mask.images.len() as u64)
                } else {
                    1
                };
                if !budget.admit_command(&mut progress, units) {
                    break;
                }
                if selected {
                    let mut transition = transition.clone();
                    transition.commands.start -= self.range.start;
                    transition.commands.end -= self.range.start;
                    if let Some(mask) = &transition.mask {
                        self.handles.extend(mask.images.iter().copied());
                    }
                    self.transitions.push(transition);
                }
                self.transition_next += 1;
            } else if let Some(&handle) = self.handles.first() {
                if !budget.admit_command(&mut progress, 1) {
                    break;
                }
                let lease = self
                    .source
                    .resources
                    .lease(handle)
                    .ok_or_else(|| error(BuildErrorKind::InvalidRecord))?;
                self.leases.push(lease.clone());
                self.handles.pop_first();
            } else {
                break;
            }
        }
        progress.complete = self.complete();
        Ok(progress)
    }
    fn finish(self) -> Result<RetainedScene, BuildError> {
        if !self.complete() {
            return Err(error(BuildErrorKind::Incomplete));
        }
        self.balance.finish()?;
        let resources = ResourceSnapshot::retain_in_drawing(self.leases);
        Ok(RetainedScene {
            to_parent: self.to_parent,
            drawing: Arc::new(FrameDrawing {
                commands: self.commands,
                recordings: self.recordings,
                fragments: Vec::new(),
                capture_exclusions: self.capture_exclusions,
                masks: self.masks,
                resources,
                transitions: self.transitions,
                feedback_snapshots: self.feedback_snapshots,
                _feedback_capture: self.feedback_capture,
            }),
        })
    }
}
fn resource_handles(command: CommandRef<'_>) -> impl Iterator<Item = ResourceHandle> + '_ {
    let (first, second, images) = match command.op {
        FrameOp::Draw(
            FrameDraw::Fill {
                brush: Brush::Image(brush),
                ..
            }
            | FrameDraw::Stroke {
                brush: Brush::Image(brush),
                ..
            },
        ) => (Some(brush.image.resource), None, &[][..]),
        FrameOp::Draw(FrameDraw::Sprites(s)) => (Some(s.brush.image.resource), None, &[][..]),
        FrameOp::Draw(FrameDraw::Mesh(mesh)) => (Some(mesh.brush.image.resource), None, &[][..]),
        FrameOp::Draw(FrameDraw::GlyphRun(g)) => (
            Some(g.font),
            match &g.brush {
                Brush::Image(brush) => Some(brush.image.resource),
                _ => None,
            },
            &[][..],
        ),
        FrameOp::PushGroup(g) => (
            None,
            None,
            g.image_mask.as_ref().map_or(&[][..], |mask| &mask.images),
        ),
        FrameOp::Draw(FrameDraw::External(e)) => (Some(e.resource), None, &[][..]),
        _ => (None, None, &[][..]),
    };
    [first, second]
        .into_iter()
        .flatten()
        .chain(images.iter().copied())
        .chain(
            match command.op {
                FrameOp::PushGroup(group) => Some(group),
                _ => None,
            }
            .into_iter()
            .flat_map(|group| group.effect.iter().chain(group.mask_effect.iter()))
            .flat_map(|effect| std::iter::once(effect.shader).chain(effect.images.iter().copied())),
        )
}
pub(crate) fn command_resources(
    command: CommandRef<'_>,
    handles: &mut BTreeSet<ResourceHandle>,
    masks: &mut Vec<u32>,
) {
    handles.extend(resource_handles(command));
    if let FrameOp::PushGroup(group) = &command.op
        && let Some(mask) = group.mask
    {
        masks.push(mask.mask);
    }
}
pub(super) fn command_bytes(command: CommandRef<'_>) -> u64 {
    let payload = match command.op {
        FrameOp::PushGroup(_) => size_of::<FrameGroup>(),
        FrameOp::PushClip(_) => size_of::<Clip>(),
        FrameOp::PushContext(_) => size_of::<FrameContext>(),
        FrameOp::Draw(_) => size_of::<FrameDraw>(),
        _ => 0,
    };
    (size_of::<FrameOpHeader>() + payload) as u64 + command_payload_bytes(command)
}
pub(super) fn command_payload_bytes(command: CommandRef<'_>) -> u64 {
    fn geometry(shape: &Geometry) -> usize {
        // The frame compiler reserves the exact path element count.
        match shape {
            Geometry::Path(path) => std::mem::size_of_val(path.elements()),
            _ => 0,
        }
    }
    fn stroke(value: &Stroke) -> usize {
        value.dash_pattern.capacity() * size_of::<f64>()
    }
    fn clip(value: &Clip) -> usize {
        match value {
            Clip::Fill { shape, .. } => geometry(shape),
            Clip::Stroke {
                shape,
                stroke: value,
                ..
            } => geometry(shape) + stroke(value),
        }
    }
    fn brush(value: &FrameBrush) -> usize {
        match value {
            Brush::Gradient(g) => g.stops.capacity() * size_of::<peniko::ColorStop>(),
            _ => 0,
        }
    }
    let payload = match &command.op {
        FrameOp::PushClip(value) => clip(value),
        FrameOp::PushGroup(group) => {
            group.clip.as_ref().map_or(0, clip)
                + group
                    .effect
                    .iter()
                    .chain(group.mask_effect.iter())
                    .map(|effect| {
                        effect.values.capacity() * size_of::<crate::stage::effect::EffectValue>()
                            + effect.images.capacity() * size_of::<ResourceHandle>()
                    })
                    .sum::<usize>()
                + group.filters.capacity() * size_of::<Filter>()
                + group.image_mask.as_ref().map_or(0, |mask| {
                    mask.images.capacity() * size_of::<ResourceHandle>()
                        + mask.program.storage_bytes()
                        + 2 * size_of::<usize>() * (1 + mask.program.sources().len())
                })
        }
        FrameOp::Draw(FrameDraw::Fill {
            shape,
            brush: value,
            ..
        }) => geometry(shape) + brush(value),
        FrameOp::Draw(FrameDraw::Stroke {
            shape,
            stroke: value,
            brush: paint,
            ..
        }) => geometry(shape) + stroke(value) + brush(paint),
        FrameOp::Draw(FrameDraw::Sprites(s)) => s.instances.capacity() * size_of::<FrameSprite>(),
        FrameOp::Draw(FrameDraw::Mesh(mesh)) => mesh.warp.storage_bytes(),
        FrameOp::Draw(FrameDraw::GlyphRun(g)) => {
            g.glyphs.capacity() * size_of::<record::Glyph>()
                + g.normalized_coords.capacity() * size_of::<imaging::NormalizedCoord>()
                + match &g.style {
                    Style::Stroke(value) => stroke(value),
                    _ => 0,
                }
                + brush(&g.brush)
        }
        FrameOp::PushContext(context) => {
            let name = match &context.kind {
                FrameContextKind::Named(text) => text.capacity(),
                _ => 0,
            };
            let value = match &context.value {
                FrameContextValue::Str(text) => text.capacity(),
                _ => 0,
            };
            name + value
                + context
                    .source
                    .as_ref()
                    .map_or(0, |source| source.file.capacity())
        }
        _ => 0,
    };
    payload as u64
}
