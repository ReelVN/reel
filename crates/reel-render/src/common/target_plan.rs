//! Physical target lifetimes shared by admission and renderer scheduling.
use super::GpuError;
use super::offscreen;
use super::replay::{
    Cursor, EffectRoute, GroupRaster, GroupStep, Previous, Step, StreamSource, Transition,
};
use super::scissor::Scissor;
#[cfg(any(feature = "gxm", test))]
use reel_ui::frame::{FrameCommand, FrameDrawing};
use reel_ui::frame::{FrameGroup, FrameOp, RenderFrame};
use reel_ui::kurbo::Affine;
mod inputs;
#[cfg(any(feature = "gxm", test))]
pub(crate) mod macrotile;
mod outputs;
mod resolution;
mod source_free;

/// Physical scratch multiplicities from the selected lifetime traversal.
#[derive(Default)]
pub(crate) struct Requirements(Vec<Requirement>, Vec<[u32; 2]>);
#[derive(Clone, Copy)]
struct Requirement {
    size: [u32; 2],
    count: u64,
}
impl Requirements {
    pub(crate) fn exact(&self) -> &[[u32; 2]] {
        &self.1
    }

    pub(crate) fn with_exact(
        mut self,
        exact: &[[u32; 2]],
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<Self, GpuError> {
        for &size in exact {
            if !self.1.contains(&size) {
                super::scopes::push_stack(&mut self.1, size, &mut reserve)?;
            }
        }
        Ok(self)
    }
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = ([u32; 2], u64)> + '_ {
        self.0.iter().map(|entry| (entry.size, entry.count))
    }
    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> u64 {
        (self.0.capacity() * size_of::<Requirement>() + self.1.capacity() * size_of::<[u32; 2]>())
            as u64
    }
    pub(crate) fn count(&self, size: [u32; 2]) -> u64 {
        self.0
            .binary_search_by_key(&size, |bucket| bucket.size)
            .map_or(0, |index| self.0[index].count)
    }

    /// Relocate one input class within the preallocated class-count capacity.
    pub(crate) fn relocate(&mut self, from: [u32; 2], to: [u32; 2], count: u64) {
        let old = self
            .0
            .binary_search_by_key(&from, |entry| entry.size)
            .unwrap();
        self.0[old].count -= count;
        if self.0[old].count == 0 {
            self.0.remove(old);
        }
        match self.0.binary_search_by_key(&to, |entry| entry.size) {
            Ok(index) => self.0[index].count += count,
            Err(index) => {
                // Each physical class has at least one of the original input
                // classes. Relocation cannot exceed collect's input capacity.
                assert!(self.0.len() < self.0.capacity());
                self.0.insert(index, Requirement { size: to, count });
            }
        }
    }

    pub(crate) fn collect(
        buckets: impl ExactSizeIterator<Item = ([u32; 2], u64)>,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<Self, GpuError> {
        let mut result = Vec::new();
        if buckets.len() != 0 {
            let bytes = buckets
                .len()
                .checked_mul(size_of::<Requirement>())
                .ok_or(GpuError::InvalidSize)?;
            reserve(bytes as u64)?;
            result.reserve_exact(buckets.len());
            result.extend(buckets.map(|(size, count)| Requirement { size, count }));
            result.sort_unstable_by_key(|bucket| bucket.size);
            let mut count = 0;
            for index in 0..result.len() {
                let bucket = result[index];
                if bucket.count == 0 {
                    continue;
                }
                if count != 0 && result[count - 1].size == bucket.size {
                    result[count - 1].count = result[count - 1]
                        .count
                        .checked_add(bucket.count)
                        .ok_or(GpuError::InvalidSize)?;
                } else {
                    result[count] = bucket;
                    count += 1;
                }
            }
            result.truncate(count);
        }
        Ok(Self(result, Vec::new()))
    }
}

/// A clip can use a scalar surface only if no precompiled effect tail consumes it.
pub(crate) fn single_clip(group: Option<&FrameGroup>, delayed: bool) -> bool {
    !delayed && group.is_none_or(|group| group.effect.is_none() && group.mask_effect.is_none())
}

#[derive(Clone, Copy)]
pub(crate) enum MaskExecution {
    #[cfg_attr(
        not(feature = "wgpu"),
        allow(dead_code, reason = "selected by the WGPU executor")
    )]
    Inline,
    #[cfg_attr(
        not(feature = "gxm"),
        allow(dead_code, reason = "selected by the GXM executor")
    )]
    Sampled,
}
impl MaskExecution {
    fn surface(self, group: Option<&FrameGroup>, source_over: bool) -> bool {
        matches!(self, Self::Sampled)
            && group.is_some_and(|group| {
                group.image_mask.as_ref().is_some_and(|mask| {
                    !source_over
                        || group.invert != 0.
                        || group.composite.blend != Default::default()
                        || super::mask::plan(&mask.program)
                            .and_then(|plan| plan.evaluate(&mask.program, mask.parameters))
                            .is_none()
                            && super::mask::paired::Plan::new(&mask.program)
                                .and_then(|plan| plan.evaluate(&mask.program, mask.parameters))
                                .is_none()
                })
            })
    }
}
#[cfg(test)]
#[path = "../gpu/target_plan_tests.rs"]
mod plan_tests;

/// Account the physical high-water allocation in each size bucket. Queue-ordered
/// reuse is valid only within a bucket; nonoverlapping differently sized sources
/// still retain separate GPU allocations until the submission completes.
#[derive(Default)]
struct Scratch {
    cropped: bool,
    output_crops: Vec<super::effect_output::Entry>,
    exact: Vec<[u32; 2]>,
    buckets: Vec<Bucket>,
    coverage: Vec<Bucket>,
    local_backdrop: bool,
    sampled_backdrop: bool,
    events: Option<Vec<super::target_storage::Event>>,
    effect_inputs: Vec<super::effect_inputs::Candidate>,
    #[cfg(any(feature = "gxm", test))]
    macrotiles: Vec<macrotile::Candidate>,
}
struct Bucket {
    size: [u32; 2],
    live: u64,
    peak: u64,
}
impl Scratch {
    fn acquire(
        &mut self,
        size: [u32; 2],
        reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        if let Some(events) = &mut self.events {
            super::scopes::push_stack(
                events,
                super::target_storage::Event {
                    size,
                    acquired: true,
                },
                &mut *reserve,
            )?;
        }
        if let Some(bucket) = self.buckets.iter_mut().find(|bucket| bucket.size == size) {
            bucket.live += 1;
            bucket.peak = bucket.peak.max(bucket.live);
        } else {
            super::scopes::push_stack(
                &mut self.buckets,
                Bucket {
                    size,
                    live: 1,
                    peak: 1,
                },
                reserve,
            )?;
        }
        Ok(())
    }
    fn release(
        &mut self,
        size: [u32; 2],
        reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        if let Some(events) = &mut self.events {
            super::scopes::push_stack(
                events,
                super::target_storage::Event {
                    size,
                    acquired: false,
                },
                reserve,
            )?;
        }
        let bucket = self
            .buckets
            .iter_mut()
            .find(|bucket| bucket.size == size)
            .expect("allocated target size");
        bucket.live = bucket.live.checked_sub(1).expect("live target");
        Ok(())
    }
    fn coverage(
        &mut self,
        size: [u32; 2],
        acquired: bool,
        reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        if let Some(bucket) = self.coverage.iter_mut().find(|bucket| bucket.size == size) {
            if acquired {
                bucket.live += 1;
                bucket.peak = bucket.peak.max(bucket.live);
            } else {
                bucket.live = bucket.live.checked_sub(1).expect("live coverage target");
            }
        } else {
            assert!(acquired, "coverage target was acquired");
            super::scopes::push_stack(
                &mut self.coverage,
                Bucket {
                    size,
                    live: 1,
                    peak: 1,
                },
                reserve,
            )?;
        }
        Ok(())
    }
    fn coverage_cost(
        &self,
        cost: Option<&dyn Fn([u32; 2]) -> Result<u64, GpuError>>,
    ) -> Result<u64, GpuError> {
        let Some(cost) = cost else { return Ok(0) };
        self.coverage.iter().try_fold(0u64, |total, bucket| {
            cost(bucket.size)?
                .checked_mul(bucket.peak)
                .and_then(|v| total.checked_add(v))
                .ok_or(GpuError::InvalidSize)
        })
    }
    fn composite(
        &mut self,
        size: [u32; 2],
        needed: bool,
        mask_surface: bool,
        single_mask: bool,
        reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        self.sampled_backdrop |= needed;
        if mask_surface {
            if single_mask {
                self.coverage(size, true, reserve)?;
            } else {
                self.acquire(size, reserve)?;
            }
        }
        if needed {
            self.acquire(size, reserve)?;
            self.release(size, reserve)?;
        }
        if mask_surface {
            if single_mask {
                self.coverage(size, false, reserve)?;
            } else {
                self.release(size, reserve)?;
            }
        }
        Ok(())
    }
    fn cost(&self, cost: &dyn Fn([u32; 2]) -> Result<u64, GpuError>) -> Result<u64, GpuError> {
        self.buckets.iter().try_fold(0u64, |total, bucket| {
            cost(bucket.size)?
                .checked_mul(bucket.peak)
                .and_then(|v| total.checked_add(v))
                .ok_or(GpuError::InvalidSize)
        })
    }
}
struct Scope<'a> {
    push: Option<usize>,
    macro_source: bool,
    clip_child: Option<&'a FrameGroup>,
    retained_source: Option<[u32; 2]>,
    defer: bool,
    shared_source: bool,
    end_batch: bool,
    isolated: bool,
    forward_source: bool,
    clip: bool,
    group: Option<&'a FrameGroup>,
    source_effect_transform: Option<Affine>,
    restore: Option<(Affine, [u32; 2])>,
    parent_scissor: Scissor,
    source_view: bool,
    source_owner: Option<inputs::Source>,
    input_candidate: Option<usize>,
}
type Pending<'a> = super::replay::Pending<'a, [u32; 2], MaskCost>;

struct MaskCost {
    source: [u32; 2],
    backdrop: bool,
    mask_surface: bool,
}
struct Stream<'a> {
    source_crop: Option<super::source_crop::Planned>,
    scheduled: bool,
    deferred: Vec<DeferredSource>,
    cursor: Cursor<'a>,
    pending: Option<Pending<'a>>,
    groups: crate::common::scopes::Proof,
    scopes: Vec<Scope<'a>>,
    transform: Affine,
    size: [u32; 2],
    scissor: Scissor,
    #[cfg(any(feature = "gxm", test))]
    macrotile: Option<macrotile::Open>,
}

impl<'a> Stream<'a> {
    fn source_parent(&self, group: &FrameGroup) -> super::source_plan::Parent<'a> {
        let parent = self.scopes.last();
        super::source_plan::Parent {
            group: parent.and_then(|scope| scope.group),
            size: self.size,
            transform: self.transform,
            effect_transform: super::effect_plan::output_transform(
                group,
                parent.and_then(|scope| scope.group.zip(scope.source_effect_transform)),
                self.transform,
            ),
            accepts_forwarded_source: parent.is_some_and(|scope| scope.isolated)
                && self.groups.is_source_child(self.cursor.next - 1),
            shared_source: parent.is_some_and(|scope| scope.shared_source),
        }
    }
}

struct DeferredSource {
    size: [u32; 2],
    input_candidate: Option<usize>,
    #[cfg(any(feature = "gxm", test))]
    macrotile: Option<macrotile::Candidate>,
}
impl DeferredSource {
    fn ordinary(size: [u32; 2]) -> Self {
        Self {
            size,
            input_candidate: None,
            #[cfg(any(feature = "gxm", test))]
            macrotile: None,
        }
    }
}
impl Scratch {
    fn release_deferred(
        &mut self,
        sources: &mut Vec<DeferredSource>,
        reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        for source in sources.drain(..) {
            if let Some(index) = source.input_candidate {
                self.effect_inputs[index].release = self.events.as_ref().unwrap().len();
            }
            #[cfg(any(feature = "gxm", test))]
            if let Some(mut candidate) = source.macrotile {
                candidate.release = self.events.as_ref().unwrap().len();
                super::scopes::push_stack(&mut self.macrotiles, candidate, &mut *reserve)?;
            }
            self.release(source.size, reserve)?;
        }
        Ok(())
    }
}
fn stream<'a>(
    source: StreamSource<'a>,
    size: [u32; 2],
    capture: bool,
    schedule: &offscreen::Plan,
    scratch: &mut Scratch,
    reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
) -> Result<Stream<'a>, GpuError> {
    let cached = schedule.groups(source.cursor.commands, source.cursor.transitions_enabled());
    let groups = source.groups(cached, capture, &mut *reserve)?;
    scratch.acquire(size, reserve)?;
    Ok(Stream {
        source_crop: None,
        scheduled: false,
        deferred: Vec::new(),
        cursor: source.cursor,
        pending: None,
        groups,
        scopes: Vec::new(),
        transform: source.transform,
        size,
        scissor: source.scissor,
        #[cfg(any(feature = "gxm", test))]
        macrotile: None,
    })
}
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "one physical frame, schedule and native mask execution policy"
)]
pub(crate) fn target_pixels(
    frame: &RenderFrame,
    second: Option<&RenderFrame>,
    size: [u32; 2],
    capture: bool,
    samples: u32,
    max_dimension: u32,
    glyph_plan: &crate::common::glyph_plan::Plan,
    schedule: &offscreen::Plan,
    masks: MaskExecution,
    selection: &super::retained::Plan,
    reserve: impl FnMut(u64) -> Result<(), GpuError>,
) -> Result<u64, GpuError> {
    Input {
        frame,
        second,
        size,
        capture,
        samples,
        max_dimension,
        glyphs: glyph_plan,
        schedule,
        masks,
        selection,
        cost: &|size| Ok(u64::from(size[0]) * u64::from(size[1]) * 4),
        coverage_cost: None,
    }
    .measure(reserve)
    .map(|measured| measured.bytes / 4)
}

/// One frame, its ordered schedule and its native target execution policy.
#[derive(Clone, Copy)]
pub(crate) struct Input<'a> {
    pub frame: &'a RenderFrame,
    pub second: Option<&'a RenderFrame>,
    pub size: [u32; 2],
    pub capture: bool,
    pub samples: u32,
    pub max_dimension: u32,
    pub glyphs: &'a super::glyph_plan::Plan,
    pub schedule: &'a offscreen::Plan,
    pub masks: MaskExecution,
    pub selection: &'a super::retained::Plan,
    pub cost: &'a dyn Fn([u32; 2]) -> Result<u64, GpuError>,
    pub coverage_cost: Option<&'a dyn Fn([u32; 2]) -> Result<u64, GpuError>>,
}

mod measure;

impl Input<'_> {
    fn walk(
        &self,
        record: bool,
        select_macrotiles: bool,
        mut effect_inputs: Option<&mut inputs::Collector<'_>>,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<Scratch, GpuError> {
        if !self.schedule.effect_inputs().is_empty() {
            return self.effect_input_scratch(record, select_macrotiles, &mut reserve);
        }
        let _ = select_macrotiles;
        let Self {
            frame,
            second,
            size,
            capture,
            samples,
            max_dimension,
            glyphs: glyph_plan,
            schedule,
            masks,
            selection,
            cost: _,
            coverage_cost,
        } = *self;
        let mut scratch = Scratch {
            events: record.then(Vec::new),
            ..Scratch::default()
        };
        for (index, frame) in [Some(frame), second].into_iter().flatten().enumerate() {
            let transform = Affine::scale_non_uniform(
                f64::from(size[0]) / frame.info().logical_size[0],
                f64::from(size[1]) / frame.info().logical_size[1],
            );
            let mut first = stream(
                StreamSource::drawing(frame.drawing(), transform, Scissor::full(size), 0),
                size,
                capture,
                schedule,
                &mut scratch,
                &mut reserve,
            )?;
            first.scheduled = index == 0;
            let mut stack = Vec::new();
            super::scopes::push_stack(&mut stack, first, &mut reserve)?;
            loop {
                let current = stack.last_mut().unwrap();
                let command = match current.cursor.step(capture) {
                    Step::Command(command) => command,
                    Step::Excluded { .. } => continue,
                    Step::Transition(definition) => {
                        let pass = current.cursor.transition(
                            definition,
                            selection,
                            current.transform,
                            current.scissor,
                            |_| current.size,
                        );
                        current.pending = Some(Pending::Transition(pass.resume));
                        let child = stream(
                            pass.source,
                            current.size,
                            capture,
                            schedule,
                            &mut scratch,
                            &mut reserve,
                        )?;
                        super::scopes::push_stack(&mut stack, child, &mut reserve)?;
                        continue;
                    }
                    Step::End => {
                        let finished = stack.pop().unwrap();
                        let Some(parent) = stack.last_mut() else {
                            break;
                        };
                        match parent.pending.take().expect("suspended target plan") {
                            Pending::Transition(Transition::Warm) => return Ok(scratch),
                            Pending::Transition(Transition::Previous(definition)) => {
                                let pass = parent.cursor.incoming(
                                    definition,
                                    parent.transform,
                                    parent.scissor,
                                    Previous::Rendered(finished.size),
                                );
                                parent.pending = Some(Pending::Transition(pass.resume));
                                let child = stream(
                                    pass.source,
                                    parent.size,
                                    capture,
                                    schedule,
                                    &mut scratch,
                                    &mut reserve,
                                )?;
                                super::scopes::push_stack(&mut stack, child, &mut reserve)?;
                            }
                            Pending::Transition(Transition::Incoming {
                                definition,
                                previous,
                            }) => {
                                let mask_surface = matches!(masks, MaskExecution::Sampled)
                                    && definition.mask.is_some()
                                    && definition.progress > 0.
                                    && definition.progress < 1.;
                                scratch.composite(
                                    parent.size,
                                    false,
                                    mask_surface,
                                    coverage_cost.is_some(),
                                    &mut reserve,
                                )?;
                                if let Previous::Rendered(source) = previous {
                                    scratch.release(source, &mut reserve)?;
                                }
                                scratch.release(finished.size, &mut reserve)?;
                            }
                            Pending::Mask(MaskCost {
                                source,
                                backdrop,
                                mask_surface,
                            }) => {
                                scratch.composite(
                                    parent.size,
                                    backdrop,
                                    mask_surface,
                                    coverage_cost.is_some(),
                                    &mut reserve,
                                )?;
                                scratch.release(source, &mut reserve)?;
                                scratch.release(finished.size, &mut reserve)?;
                            }
                        }
                        continue;
                    }
                };
                let at = command.origin.at;
                match &command.op {
                    FrameOp::PushClip(clip) => {
                        let parent_scissor = current.scissor;
                        let (plan, clip_child) = current.cursor.clip(
                            clip,
                            current.transform,
                            current.size,
                            samples,
                            parent_scissor,
                            capture,
                        );
                        current.scissor = plan.scissor;
                        let isolated = plan.isolated;
                        if isolated {
                            scratch.acquire(current.size, &mut reserve)?;
                        }
                        super::scopes::push_stack(
                            &mut current.scopes,
                            Scope {
                                push: None,
                                macro_source: false,
                                defer: false,
                                shared_source: false,
                                end_batch: false,
                                isolated,
                                forward_source: false,
                                clip: isolated,
                                group: None,
                                clip_child,
                                retained_source: None,
                                restore: None,
                                source_effect_transform: None,
                                parent_scissor,
                                source_view: false,
                                source_owner: None,
                                input_candidate: None,
                            },
                            &mut reserve,
                        )?;
                    }
                    FrameOp::PushGroup(group) => {
                        let raster = GroupRaster {
                            transform: current.transform,
                            size: current.size,
                            scissor: current.scissor,
                            samples,
                        };
                        let batch = match current.cursor.group(
                            group,
                            raster,
                            capture,
                            selection,
                            current.scheduled.then_some(schedule),
                        ) {
                            GroupStep::Skip(end) => {
                                current.cursor.next = end;
                                continue;
                            }
                            GroupStep::SourceFree(end) => {
                                self.source_free(current, group, &mut scratch, &mut reserve, at)?;
                                current.cursor.next = end;
                                continue;
                            }
                            GroupStep::Inline(fill) => {
                                current.cursor.next += fill.consumed;
                                continue;
                            }
                            GroupStep::Reuse { end, last, .. } => {
                                current.cursor.next = end;
                                if last {
                                    scratch
                                        .release_deferred(&mut current.deferred, &mut reserve)?;
                                }
                                continue;
                            }
                            GroupStep::Enter(batch) => batch,
                        };
                        let isolated = !current.groups.can_inline(current.cursor.next - 1);
                        let parent_scissor = current.scissor;
                        let ink = glyph_plan.group_ink(group);
                        let view = batch.and_then(|entry| entry.view).or_else(|| {
                            isolated
                                .then(|| {
                                    crate::common::source_view::SourceView::group(
                                        group,
                                        ink,
                                        current.transform,
                                        current.size,
                                        parent_scissor,
                                        current.cursor.has_retained_transitions(),
                                        max_dimension,
                                    )
                                })
                                .flatten()
                        });
                        let mut forward_source = false;
                        let mut crop_source = None;
                        let mut defer_source = false;
                        let mut source_effect_transform = None;
                        let parent = current.source_parent(group);
                        let effect_transform = parent.effect_transform;
                        let restore = if let Some(view) = view {
                            let restore = (current.transform, current.size);
                            current.transform = view.frame_to_source(current.transform);
                            current.size = view.storage_size;
                            current.scissor = view.source_rect;
                            Some(restore)
                        } else if let Some(source) = parent.layout(group, max_dimension, at)? {
                            let output_scissor = Scissor::group_bounds(
                                group,
                                current.transform,
                                current.size,
                                current.cursor.has_retained_transitions(),
                            )
                            .map_or(parent_scissor, |s| parent_scissor.intersect(s));
                            let source_scissor = super::effect_plan::roi::source_scissor(
                                current.cursor.drawing,
                                group,
                                effect_transform,
                                current.size,
                                output_scissor,
                                source.size,
                                schedule.storage_size(source.size),
                            );
                            forward_source = parent.forwards(group, &source);
                            (defer_source, crop_source) = super::source_crop::Request {
                                drawing: current.cursor.drawing,
                                commands: current.cursor.commands,
                                root: current.cursor.next - 1,
                                groups: &current.groups,
                                schedule,
                                boundary: capture || samples != 1,
                            }
                            .select(
                                &mut current.source_crop,
                                &source,
                                source_scissor,
                                isolated && !forward_source,
                            );
                            if let Some(crop) = crop_source {
                                scratch.cropped = true;
                                for size in
                                    [crop.physical.map_or(crop.logical, |_| crop.size), crop.size]
                                {
                                    if !scratch.exact.contains(&size) {
                                        super::scopes::push_stack(
                                            &mut scratch.exact,
                                            size,
                                            &mut reserve,
                                        )?;
                                    }
                                }
                            }
                            let restore = (current.transform, current.size);
                            let (raster, scissor) = source.raster(crop_source, source_scissor);
                            current.transform = raster.frame_to_source;
                            current.size = raster.size;
                            current.scissor = scissor;
                            source_effect_transform = Some(raster.effect_to_source);
                            Some(restore)
                        } else {
                            current.scissor = Scissor::group_bounds(
                                group,
                                current.transform,
                                current.size,
                                current.cursor.has_retained_transitions(),
                            )
                            .map_or(parent_scissor, |s| parent_scissor.intersect(s));
                            None
                        };
                        #[cfg(any(feature = "gxm", test))]
                        if select_macrotiles && current.macrotile.is_none() {
                            current.macrotile = macrotile::open(
                                current,
                                group,
                                isolated
                                    && !forward_source
                                    && view.is_none()
                                    && batch.is_none_or(|entry| entry.view.is_none()),
                                capture,
                                samples,
                                schedule,
                                scratch.events.as_ref().map_or(0, Vec::len),
                            )?;
                        }
                        let source_begin = scratch.events.as_ref().map_or(0, Vec::len);
                        let macro_source = if forward_source {
                            current
                                .scopes
                                .last()
                                .is_some_and(|scope| scope.macro_source)
                        } else {
                            schedule.collect_output_crops()
                                && current.cursor.offset() == Some(0)
                                && super::effect_output::macro_source(
                                    current.cursor.drawing,
                                    current.cursor.next - 1,
                                    &current.groups,
                                    schedule.storage_size(current.size),
                                )
                        };
                        let original_source = crop_source
                            .is_none_or(|crop| crop.original_coordinates())
                            && current
                                .source_crop
                                .is_none_or(|plan| plan.crop.original_coordinates());
                        let source_owner = (effect_inputs.is_some()
                            && isolated
                            && view.is_none()
                            && original_source
                            && inputs::ordinary(group))
                        .then(|| {
                            current.cursor.offset().map(|offset| {
                                let key = super::effect_inputs::Key::new(
                                    current.cursor.drawing,
                                    offset + current.cursor.next - 1,
                                    super::effect_result::Raster::new(
                                        current.transform,
                                        current.size,
                                        schedule.storage_size(current.size),
                                        current.scissor,
                                    ),
                                );
                                let parent = current
                                    .scopes
                                    .last()
                                    .filter(|scope| {
                                        super::effect_plan::same_source_domain(group, scope.group)
                                    })
                                    .and_then(|scope| scope.source_owner)
                                    .filter(|_| forward_source);
                                (!forward_source || parent.is_some()).then_some(inputs::Source {
                                    key,
                                    root: parent.map_or(key, |source| source.root),
                                    begin: parent.map_or(source_begin, |source| source.begin),
                                })
                            })
                        })
                        .flatten()
                        .flatten();
                        if let Some(collector) = effect_inputs.as_deref_mut()
                            && forward_source
                            && original_source
                            && let Some(candidate) = collector.candidate(
                                current,
                                group,
                                effect_transform,
                                parent_scissor,
                                schedule,
                            )
                        {
                            let index = scratch.effect_inputs.len();
                            super::scopes::push_stack(
                                &mut scratch.effect_inputs,
                                candidate,
                                &mut reserve,
                            )?;
                            current
                                .scopes
                                .last_mut()
                                .expect("source parent")
                                .input_candidate = Some(index);
                        }
                        if isolated
                            && (!forward_source || crop_source.is_some())
                            && !defer_source
                            && batch.is_none_or(|entry| !entry.shared || entry.first)
                        {
                            scratch.acquire(
                                crop_source.map_or(current.size, |crop| crop.size),
                                &mut reserve,
                            )?;
                        }
                        super::scopes::push_stack(
                            &mut current.scopes,
                            Scope {
                                push: current
                                    .cursor
                                    .offset()
                                    .map(|offset| offset + current.cursor.next - 1),
                                macro_source,
                                defer: batch.is_some(),
                                shared_source: batch.is_some_and(|entry| entry.shared),
                                end_batch: batch.is_some_and(|entry| entry.last),
                                isolated,
                                clip: group.clip.is_some(),
                                group: Some(group),
                                source_effect_transform,
                                clip_child: None,
                                retained_source: crop_source.map(|crop| crop.size),
                                restore,
                                parent_scissor,
                                source_view: view.is_some(),
                                forward_source,
                                source_owner,
                                input_candidate: None,
                            },
                            &mut reserve,
                        )?;
                    }
                    FrameOp::PopClip | FrameOp::PopGroup => {
                        let scope = current.scopes.pop().expect("validated scope");
                        if let Some(index) = scope.input_candidate {
                            let candidate = &mut scratch.effect_inputs[index];
                            candidate.events.end = scratch.events.as_ref().unwrap().len();
                            candidate.entry.resume =
                                current.cursor.offset().unwrap() + current.cursor.next - 1;
                        }
                        #[cfg(any(feature = "gxm", test))]
                        let macrotile = current
                            .macrotile
                            .take_if(|open| open.depth == current.scopes.len());
                        current.scissor = scope.parent_scissor;
                        if !scope.isolated {
                            continue;
                        }
                        if scope.forward_source {
                            let source_size = current.size;
                            let (transform, size) = scope.restore.expect("forwarded source domain");
                            current.transform = transform;
                            current.size = size;
                            let output = self
                                .output_crop(current, &scope, &mut scratch, &mut reserve)?
                                .map_or(size, |crop| crop.size);
                            let reduced = scratch.begin_resolution(
                                size,
                                scope.group.and_then(|g| g.effect.as_ref()),
                                &mut reserve,
                            )?;
                            scratch.acquire(output, &mut reserve)?;
                            scratch.end_resolution(reduced, &mut reserve)?;
                            scratch.release_input(
                                &scope,
                                scope.retained_source.unwrap_or(source_size),
                                &mut reserve,
                            )?;
                            current
                                .scopes
                                .last_mut()
                                .expect("forwarded parent")
                                .retained_source = (output != size).then_some(output);
                            continue;
                        }
                        let mut source = scope.retained_source.unwrap_or(current.size);
                        if let Some(group) = scope
                            .group
                            .filter(|group| group.feedback.is_none() && group.mask_effect.is_some())
                        {
                            // Each effect replaces the complete local source. The
                            // scalar mask writes its covered source in one pass.
                            if group.effect.is_some() {
                                let reduced = scratch.begin_resolution(
                                    current.size,
                                    group.effect.as_ref(),
                                    &mut reserve,
                                )?;
                                scratch.acquire(source, &mut reserve)?;
                                scratch.end_resolution(reduced, &mut reserve)?;
                                scratch.release_input(&scope, source, &mut reserve)?;
                            }
                            scratch.acquire(source, &mut reserve)?;
                            scratch.release(source, &mut reserve)?;
                        }
                        let backdrop = scope
                            .group
                            .is_some_and(|group| group.composite.blend != Default::default());
                        if let Some((transform, parent_size)) = scope.restore {
                            current.transform = transform;
                            current.size = parent_size;
                            if scope.source_view {
                                if scope.defer {
                                    if !scope.shared_source || current.deferred.is_empty() {
                                        super::scopes::push_stack(
                                            &mut current.deferred,
                                            DeferredSource::ordinary(source),
                                            &mut reserve,
                                        )?;
                                    }
                                    if scope.end_batch {
                                        // All window sources precede parent replay.
                                        // Interleaved ordinary draws allocate no targets;
                                        // these same deferred lifetimes cover that phase.
                                        scratch.release_deferred(
                                            &mut current.deferred,
                                            &mut reserve,
                                        )?;
                                    }
                                } else {
                                    scratch.local_backdrop |= backdrop;
                                    scratch.composite(
                                        schedule.backdrop_size(source, current.size),
                                        backdrop,
                                        false,
                                        coverage_cost.is_some(),
                                        &mut reserve,
                                    )?;
                                    scratch.release(source, &mut reserve)?;
                                }
                                continue;
                            }
                            if scope.group.is_some_and(|group| {
                                super::effect_plan::direct_mask_projection(
                                    group,
                                    current.cursor.has_retained_transitions(),
                                )
                            }) {
                                scratch.release_input(&scope, source, &mut reserve)?;
                                continue;
                            }
                            let route = current.cursor.effect_route(
                                scope.group,
                                current.scopes.last().and_then(|parent| parent.clip_child),
                                source,
                                parent_size,
                                samples,
                                capture,
                            );
                            if route == EffectRoute::ParentClip {
                                scratch.release(parent_size, &mut reserve)?;
                                current
                                    .scopes
                                    .last_mut()
                                    .expect("clip parent")
                                    .retained_source = Some(source);
                                continue;
                            }
                            let reduced = scratch.begin_resolution(
                                parent_size,
                                scope
                                    .group
                                    .filter(|g| g.mask_effect.is_none() || g.feedback.is_some())
                                    .and_then(|g| g.effect.as_ref()),
                                &mut reserve,
                            )?;
                            if route == EffectRoute::Composite {
                                scratch.end_resolution(reduced, &mut reserve)?;
                                #[cfg(any(feature = "gxm", test))]
                                let macrotile = macrotile.map(|open| {
                                    open.finish(scratch.events.as_ref().map_or(0, Vec::len))
                                });
                                if scope.defer {
                                    super::scopes::push_stack(
                                        &mut current.deferred,
                                        DeferredSource {
                                            size: source,
                                            input_candidate: scope.input_candidate,
                                            #[cfg(any(feature = "gxm", test))]
                                            macrotile,
                                        },
                                        &mut reserve,
                                    )?;
                                    if scope.end_batch {
                                        scratch.release_deferred(
                                            &mut current.deferred,
                                            &mut reserve,
                                        )?;
                                    }
                                } else {
                                    scratch.release_input(&scope, source, &mut reserve)?;
                                    #[cfg(any(feature = "gxm", test))]
                                    if let Some(candidate) = macrotile {
                                        super::scopes::push_stack(
                                            &mut scratch.macrotiles,
                                            candidate,
                                            &mut reserve,
                                        )?;
                                    }
                                }
                                continue;
                            }
                            if route != EffectRoute::Coverage {
                                scratch.acquire(parent_size, &mut reserve)?;
                                scratch.release_input(&scope, source, &mut reserve)?;
                                source = parent_size;
                            }
                            scratch.end_resolution(reduced, &mut reserve)?;
                        }
                        scratch.retain_feedback(scope.group, current.size, &mut reserve)?;
                        let mask = scope.group.and_then(|group| group.mask);
                        if scope.clip {
                            let single = coverage_cost.is_some()
                                && single_clip(scope.group, scope.retained_source.is_some());
                            if single {
                                scratch.coverage(current.size, true, &mut reserve)?;
                            } else {
                                scratch.acquire(current.size, &mut reserve)?;
                            }
                            if mask.is_none() {
                                scratch.composite(
                                    current.size,
                                    backdrop,
                                    masks.surface(scope.group, false),
                                    coverage_cost.is_some(),
                                    &mut reserve,
                                )?;
                                if single {
                                    scratch.coverage(current.size, false, &mut reserve)?;
                                } else {
                                    scratch.release(current.size, &mut reserve)?;
                                }
                                scratch.release(source, &mut reserve)?;
                                continue;
                            }
                            scratch.acquire(current.size, &mut reserve)?;
                            if single {
                                scratch.coverage(current.size, false, &mut reserve)?;
                            } else {
                                scratch.release(current.size, &mut reserve)?;
                            }
                            scratch.release(source, &mut reserve)?;
                            source = current.size;
                        }
                        if let Some(mask) = mask {
                            let (child_source, _) = current.cursor.mask(
                                mask,
                                current.transform,
                                current.scissor,
                                at,
                            )?;
                            current.pending = Some(Pending::Mask(MaskCost {
                                source,
                                backdrop,
                                mask_surface: masks.surface(scope.group, false),
                            }));
                            let child = stream(
                                child_source,
                                current.size,
                                capture,
                                schedule,
                                &mut scratch,
                                &mut reserve,
                            )?;
                            super::scopes::push_stack(&mut stack, child, &mut reserve)?;
                        } else if scope.defer {
                            super::scopes::push_stack(
                                &mut current.deferred,
                                DeferredSource::ordinary(source),
                                &mut reserve,
                            )?;
                            if scope.end_batch {
                                scratch.release_deferred(&mut current.deferred, &mut reserve)?;
                            }
                        } else {
                            scratch.composite(
                                current.size,
                                backdrop,
                                masks.surface(scope.group, true),
                                coverage_cost.is_some(),
                                &mut reserve,
                            )?;
                            scratch.release(source, &mut reserve)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        if second.is_some() {
            scratch.acquire(size, &mut reserve)?;
            scratch.release(size, &mut reserve)?;
            scratch.release(size, &mut reserve)?;
        }
        Ok(scratch)
    }
}

/// Shared mapped high-water recount for selected crops and macrotile spans.
fn recount(
    events: &[super::target_storage::Event],
    selected: impl Iterator<Item = std::ops::Range<usize>>,
    storage: impl Fn([u32; 2]) -> [u32; 2],
    scratch: &mut Scratch,
    reserve: &mut impl FnMut(u64) -> Result<(), GpuError>,
) -> Result<(), GpuError> {
    let mut selected = selected.peekable();
    for bucket in &mut scratch.buckets {
        bucket.live = 0;
        bucket.peak = 0;
    }
    for (index, event) in events.iter().enumerate() {
        while selected.peek().is_some_and(|r| r.end <= index) {
            selected.next();
        }
        if selected.peek().is_some_and(|r| r.contains(&index)) {
            continue;
        }
        let size = storage(event.size);
        if event.acquired {
            scratch.acquire(size, reserve)?;
        } else {
            scratch.release(size, reserve)?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disjoint_color_and_coverage_lifetimes_keep_distinct_physical_peaks() {
        let mut scratch = Scratch::default();
        let mut reserve = |_| Ok(());
        let size = [64, 32];
        for _ in 0..2 {
            scratch.acquire(size, &mut reserve).unwrap();
        }
        for _ in 0..2 {
            scratch.release(size, &mut reserve).unwrap();
        }
        for _ in 0..3 {
            scratch.coverage(size, true, &mut reserve).unwrap();
        }
        for _ in 0..3 {
            scratch.coverage(size, false, &mut reserve).unwrap();
        }
        let color = scratch
            .cost(&|s| Ok(u64::from(s[0]) * u64::from(s[1]) * 4))
            .unwrap();
        let coverage = scratch
            .coverage_cost(Some(&|s| Ok(u64::from(s[0]) * u64::from(s[1]))))
            .unwrap();
        assert_eq!((color, coverage), (64 * 32 * 4 * 2, 64 * 32 * 3));
    }
    #[test]
    fn sampled_scalar_mask_keeps_a_distinct_coverage_peak() {
        let mut scratch = Scratch::default();
        let mut reserve = |_| Ok(());
        let size = [63, 31];
        scratch.acquire(size, &mut reserve).unwrap();
        scratch
            .composite(size, true, true, true, &mut reserve)
            .unwrap();
        let color = scratch
            .cost(&|s| Ok(u64::from(s[0]) * u64::from(s[1]) * 4))
            .unwrap();
        let alpha = scratch
            .coverage_cost(Some(&|s| {
                Ok(u64::from(s[0].next_multiple_of(4)) * u64::from(s[1]))
            }))
            .unwrap();
        assert_eq!(color, 63 * 31 * 4 * 2);
        assert_eq!(alpha, 64 * 31);
    }
    #[test]
    fn different_source_sizes_keep_independent_storage_high_water() {
        let mut scratch = Scratch::default();
        let mut reserve = |_| Ok(());
        scratch.acquire([160, 120], &mut reserve).unwrap();
        scratch.acquire([240, 80], &mut reserve).unwrap();
        scratch.acquire([160, 120], &mut reserve).unwrap();
        scratch.release([240, 80], &mut reserve).unwrap();
        scratch.release([160, 120], &mut reserve).unwrap();
        scratch.acquire([64, 64], &mut reserve).unwrap();
        scratch.acquire([160, 120], &mut reserve).unwrap();
        assert_eq!(
            scratch
                .cost(&|size| Ok(u64::from(size[0]) * u64::from(size[1])))
                .unwrap(),
            2 * 160 * 120 + 240 * 80 + 64 * 64
        );
        scratch.release([64, 64], &mut reserve).unwrap();
        scratch.release([160, 120], &mut reserve).unwrap();
        scratch.acquire([240, 80], &mut reserve).unwrap();
        assert_eq!(
            scratch
                .cost(&|size| Ok(u64::from(size[0]) * u64::from(size[1])))
                .unwrap(),
            2 * 160 * 120 + 240 * 80 + 64 * 64
        );
    }
}
