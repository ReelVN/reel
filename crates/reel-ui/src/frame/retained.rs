//! Immutable paint retention. No candidate, widget state, task, or input lease escapes.
use super::*;
use crate::resources::{ResourceHandle, ResourceLease};
use std::collections::BTreeSet;

pub type RetainError = BuildError;

#[derive(Clone, Debug)]
pub struct RetainedScene {
    pub(crate) drawing: Arc<FrameDrawing>,
    pub(crate) to_parent: Affine,
    pub(crate) pool: BudgetPool,
}
impl RetainedScene {
    pub fn drawing(&self) -> &FrameDrawing {
        &self.drawing
    }
    pub fn to_parent(&self) -> Affine {
        self.to_parent
    }
    pub fn accounted_bytes(&self) -> u64 {
        self.drawing.accounted_bytes()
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

/// Commands in a retained drawing and each of its masks must close their own
/// scopes. Both live retention and archive restore use the same nesting rules.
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
    /// Reserve the selected drawing's initial storage, then grow within both
    /// the per-drawing limit and the shared pool as each step is admitted.
    pub fn new(
        frame: &RenderFrame,
        root: Option<WidgetId>,
        limits: BuildLimits,
        pool: &BudgetPool,
    ) -> Result<Self, BuildError> {
        let state = Retaining::new(frame, root, limits, pool)?;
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
    handles: BTreeSet<ResourceHandle>,
    leases: Vec<ResourceLease>,
    lease_next: usize,
    transitions: Vec<SceneTransition>,
    transition_selection: Vec<bool>,
    transition_next: usize,
    balance: Balance,
    main_checked: bool,
    pool: BudgetPool,
    budget: DrawingBudget,
    handle_bytes: u64,
    complete: bool,
}

impl Retaining {
    fn new(
        frame: &RenderFrame,
        root: Option<WidgetId>,
        limits: BuildLimits,
        pool: &BudgetPool,
    ) -> Result<Self, BuildError> {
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
        let exclusion_count = frame
            .drawing()
            .capture_exclusions
            .iter()
            .filter(|r| r.start < range.end && r.end > range.start)
            .count();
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
        let bytes = size_of::<RetainBuild>() as u64
            + size_of::<FrameDrawing>() as u64
            + 2 * size_of::<usize>() as u64
            + storage_bytes(counts).unwrap() as u64
            + (frame.drawing().recordings.len() * size_of::<Option<RecordingSource>>()) as u64
            + frame
                .drawing()
                .recordings
                .iter()
                .flatten()
                .map(|source| (source.mask_path.len() * size_of::<record::MaskId>()) as u64)
                .sum::<u64>()
            + frame.inner.transition_roots.len() as u64
            + (exclusion_count * size_of::<Range<usize>>()) as u64
            + if feedback_count == 0 {
                0
            } else {
                (feedback_count * 2 * size_of::<Arc<FeedbackSnapshot>>() + 2 * size_of::<usize>())
                    as u64
            };
        let mut budget = DrawingBudget::reserve(pool, limits, bytes).map_err(error)?;
        let mut capture_exclusions = Vec::with_capacity(exclusion_count);
        for excluded in &frame.drawing().capture_exclusions {
            let start = excluded.start.max(range.start);
            let end = excluded.end.min(range.end);
            if start < end {
                capture_exclusions.push(start - range.start..end - range.start);
            }
        }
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
            let samples: Arc<[Arc<FeedbackSnapshot>]> = Arc::from(selected);
            // The temporary vector is gone. Only distinct snapshots remain.
            let released =
                (2 * feedback_count - samples.len()) * size_of::<Arc<FeedbackSnapshot>>();
            budget.release(released as u64);
            Some(samples)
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
            lease_next: 0,
            transitions: Vec::new(),
            transition_selection,
            transition_next: 0,
            balance: Balance::default(),
            main_checked: false,
            pool: pool.clone(),
            budget,
            handle_bytes: 0,
            complete: false,
        })
    }
    fn cost(&self, action: &RetainAction) -> Result<RetainCost, BuildError> {
        let overflow = || error(BuildErrorKind::Bytes);
        let mut cost = RetainCost {
            units: 1,
            bytes: 0,
            handle_bytes: 0,
        };
        let lookup = u64::from(usize::BITS - self.handles.len().leading_zeros());
        match action {
            RetainAction::Command(mask) => {
                let command = self.source_command(&self.source, *mask);
                cost.units += command_bytes(command).div_ceil(8);
                cost.bytes = command_payload_bytes(command);
                for handle in resource_handles(command) {
                    cost.units += 1 + lookup;
                    if !self.handles.contains(&handle) {
                        cost.handle_bytes += HANDLE_BYTES;
                    }
                }
                if let FrameOp::PushGroup(group) = &command.op
                    && group.mask.is_some()
                {
                    cost.bytes += growth_bytes(&self.mask_queue).ok_or_else(overflow)? as u64;
                }
                if matches!(command.op, FrameOp::PushClip(_) | FrameOp::PushGroup(_)) {
                    cost.bytes += growth_bytes(&self.balance.scopes).ok_or_else(overflow)? as u64;
                }
            }
            RetainAction::Mask(_, mask) => {
                cost.bytes = 1024
                    + (size_of::<FrameMask>()
                        + 2 * size_of::<usize>()
                        + storage_bytes(mask.commands.layout().0).unwrap())
                        as u64;
            }
            RetainAction::Transition if self.transition_selection[self.transition_next] => {
                let transition = &self.source.transitions[self.transition_next];
                cost.bytes = growth_bytes(&self.transitions).ok_or_else(overflow)? as u64;
                if let Some(mask) = &transition.mask {
                    let count = mask.images.len() as u64;
                    cost.units += count * (2 + lookup);
                    cost.handle_bytes = count * HANDLE_BYTES;
                    cost.bytes += std::mem::size_of_val(mask.images.as_slice()) as u64
                        + mask.program.storage_bytes() as u64;
                }
            }
            RetainAction::Lease => {
                cost.units += lookup;
                let lease = &self.source.resources.leases()[self.lease_next];
                if self.handles.contains(&lease.handle()) {
                    cost.bytes = growth_bytes(&self.leases).ok_or_else(overflow)? as u64;
                }
            }
            RetainAction::Transition
            | RetainAction::CheckMain
            | RetainAction::NextMask
            | RetainAction::Done => {}
        }
        Ok(cost)
    }
    fn source_command<'a>(&self, source: &'a FrameDrawing, mask: Option<u32>) -> CommandRef<'a> {
        match mask {
            None => source
                .commands()
                .at(self.range.start + self.commands.ops.len()),
            Some(id) => source.masks[&id]
                .commands()
                .at(self.masks[&id].commands.ops.len()),
        }
    }
    fn step(&mut self, b: StepBudget) -> Result<BuildProgress, BuildError> {
        let mut p = BuildProgress::default();
        while !self.complete && p.commands < b.max_commands {
            let action = if self.commands.ops.len() < self.range.len() {
                RetainAction::Command(None)
            } else if !self.main_checked {
                RetainAction::CheckMain
            } else if self.mask_next < self.mask_queue.len() {
                let id = self.mask_queue[self.mask_next];
                let mask = self
                    .source
                    .masks
                    .get(&id)
                    .ok_or_else(|| error(BuildErrorKind::InvalidRecord))?;
                match self.masks.get(&id) {
                    None => RetainAction::Mask(id, mask.clone()),
                    Some(target) => match mask.commands.ops.get(target.commands.ops.len()) {
                        Some(_) => RetainAction::Command(Some(id)),
                        None => RetainAction::NextMask,
                    },
                }
            } else if self.transition_next < self.source.transitions.len() {
                RetainAction::Transition
            } else if self.lease_next < self.source.resources.leases().len() {
                RetainAction::Lease
            } else {
                RetainAction::Done
            };
            let cost = self.cost(&action)?;
            let allocation = cost
                .bytes
                .checked_add(cost.handle_bytes)
                .ok_or_else(|| error(BuildErrorKind::Bytes))?;
            if !b.admit_command(&mut p, cost.units, allocation) {
                break;
            }
            self.budget.charge(allocation).map_err(error)?;
            self.handle_bytes += cost.handle_bytes;
            match action {
                RetainAction::Command(mask) => {
                    // Copy only after the payload and its work have been admitted.
                    // Pixel/font/video data remain in shared resource leases.
                    let command = self.source_command(&self.source, mask);
                    if let FrameOp::PushGroup(group) = &command.op
                        && group.mask.is_some()
                    {
                        self.budget
                            .reserve_slot(&mut self.mask_queue)
                            .map_err(error)?;
                    }
                    if matches!(command.op, FrameOp::PushClip(_) | FrameOp::PushGroup(_)) {
                        self.budget
                            .reserve_slot(&mut self.balance.scopes)
                            .map_err(error)?;
                    }
                    command_resources(command, &mut self.handles, &mut self.mask_queue);
                    self.balance
                        .command(&command.op)
                        .map_err(|error| BuildError {
                            at: command.origin.at,
                            ..error
                        })?;
                    let command = command.detached_payload();
                    match mask {
                        None => self.commands.push(command),
                        Some(id) => Arc::get_mut(self.masks.get_mut(&id).unwrap())
                            .unwrap()
                            .commands
                            .push(command),
                    }
                }
                RetainAction::Mask(id, mask) => {
                    self.masks.insert(
                        id,
                        Arc::new(FrameMask {
                            mode: mask.mode,
                            commands: Buffer::default().prepare(mask.commands.layout().0),
                        }),
                    );
                }
                RetainAction::NextMask => {
                    self.balance.finish()?;
                    self.mask_next += 1;
                }
                RetainAction::CheckMain => {
                    self.balance.finish()?;
                    self.main_checked = true;
                }
                RetainAction::Transition => {
                    let transition = &self.source.transitions[self.transition_next];
                    if self.transition_selection[self.transition_next] {
                        let mut transition = transition.clone();
                        transition.commands.start -= self.range.start;
                        transition.commands.end -= self.range.start;
                        if let Some(mask) = &transition.mask {
                            self.handles.extend(mask.images.iter().copied());
                        }
                        self.budget
                            .reserve_slot(&mut self.transitions)
                            .map_err(error)?;
                        self.transitions.push(transition);
                    }
                    self.transition_next += 1;
                }
                RetainAction::Lease => {
                    let lease = &self.source.resources.leases()[self.lease_next];
                    if self.handles.remove(&lease.handle()) {
                        let lease = lease.clone();
                        self.budget.reserve_slot(&mut self.leases).map_err(error)?;
                        self.leases.push(lease);
                    }
                    self.lease_next += 1;
                }
                RetainAction::Done => {
                    if !self.handles.is_empty() {
                        return Err(error(BuildErrorKind::InvalidRecord));
                    }
                    self.complete = true;
                }
            }
        }
        p.complete = self.complete;
        Ok(p)
    }
    fn finish(self) -> Result<RetainedScene, BuildError> {
        if !self.complete {
            return Err(error(BuildErrorKind::Incomplete));
        }
        let scratch = size_of::<RetainBuild>() as u64
            + self.handle_bytes
            + self.transition_selection.len() as u64
            + (self.mask_queue.capacity() * size_of::<u32>()) as u64
            + (self.balance.scopes.capacity() * size_of::<ScopeKind>()) as u64;
        drop((
            self.handles,
            self.transition_selection,
            self.mask_queue,
            self.balance,
        ));
        let ticket = self.budget.finish(scratch, 0).map_err(error)?;
        let resources = ResourceSnapshot::retain_in_drawing(self.leases, &self.pool)
            .map_err(|_| error(BuildErrorKind::Bytes))?;
        Ok(RetainedScene {
            to_parent: self.to_parent,
            pool: self.pool.clone(),
            drawing: Arc::new(FrameDrawing {
                commands: self.commands,
                recordings: self.recordings,
                capture_exclusions: self.capture_exclusions,
                masks: self.masks,
                resources,
                transitions: self.transitions,
                feedback_snapshots: self.feedback_snapshots,
                _feedback_capture: self.feedback_capture,
                ticket,
            }),
        })
    }
}
// Conservative temporary B-tree storage per potential handle insertion.
const HANDLE_BYTES: u64 = 512;

struct RetainCost {
    units: u64,
    bytes: u64,
    handle_bytes: u64,
}

enum RetainAction {
    Command(Option<u32>),
    Mask(u32, Arc<FrameMask>),
    CheckMain,
    NextMask,
    Transition,
    Lease,
    Done,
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
                FrameContextKind::Named(text) => text.0.capacity(),
                _ => 0,
            };
            let value = match &context.value {
                FrameContextValue::Str(text) => text.0.capacity(),
                _ => 0,
            };
            name + value
                + context
                    .source
                    .as_ref()
                    .map_or(0, |source| source.file.0.capacity())
        }
        _ => 0,
    };
    payload as u64
}
