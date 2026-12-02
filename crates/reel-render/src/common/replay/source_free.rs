//! Prepare an effect that reads no source pixels.
use super::Stream;
use crate::common::{
    GpuError, effect_plan,
    scissor::Scissor,
    source_plan::{self, SourceFreeOutput, SourceFreeParent},
};
use reel_ui::{
    frame::{FrameEffect, FrameGroup, RecordLocation},
    kurbo::Affine,
};

pub(crate) struct Prepared<'a> {
    pub(crate) effect: &'a FrameEffect,
    pub(crate) transform: Affine,
    pub(crate) source_size: [u32; 2],
    pub(crate) output: SourceFreeOutput,
    pub(crate) scissor: Scissor,
}

impl Prepared<'_> {
    pub(crate) fn terminal<'a, T>(
        &self,
        target: &'a T,
        opacity: f32,
    ) -> Option<effect_plan::Terminal<'a, T>> {
        (self.output == SourceFreeOutput::Direct).then_some(effect_plan::Terminal {
            target,
            opacity,
            coverage: None,
        })
    }
}

pub(crate) fn prepare<'a, T, O, B>(
    current: &Stream<'_, T, O, B>,
    group: &'a FrameGroup,
    size: [u32; 2],
    scissor: Scissor,
    max_dimension: u32,
    samples: u32,
    at: RecordLocation,
) -> Result<Prepared<'a>, GpuError> {
    let parent = current.scopes.last();
    let (source_size, output) = source_plan::source_free(
        group,
        SourceFreeParent {
            group: parent.group,
            source_transform: parent.source_effect_transform,
            accepts_forwarded_source: current.groups.is_source_child(current.next - 1)
                && parent.isolated,
            shared_source: parent.shared_source,
        },
        current.transform,
        size,
        max_dimension,
        samples,
        at,
    )?;
    let effect = group.effect.as_ref().expect("planned color effect");
    let transform = effect_plan::output_transform(
        group,
        parent.group.zip(parent.source_effect_transform),
        current.transform,
    );
    let scissor = Scissor::group_bounds(group, current.transform, size, false)
        .map_or(scissor, |bounds| scissor.intersect(bounds));
    Ok(Prepared {
        effect,
        transform,
        source_size,
        output,
        scissor,
    })
}
