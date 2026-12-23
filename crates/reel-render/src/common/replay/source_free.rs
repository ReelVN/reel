//! Prepare an effect that reads no source pixels.
use super::{ChildOutput, EffectOutput, EffectPass, GroupEffects, GroupPaint, Stream};
use crate::common::{GpuError, effect_plan, scissor::Scissor, source_plan::SourceFreeOutput};
use reel_ui::{
    frame::{FrameEffect, FrameGroup, GroupComposite, RecordLocation},
    kurbo::Affine,
};

pub(crate) struct Prepared<'a> {
    effect: &'a FrameEffect,
    transform: Affine,
    source_size: [u32; 2],
    output: SourceFreeOutput,
    pub(crate) scissor: Scissor,
}

impl Prepared<'_> {
    pub(crate) fn draw<T>(
        self,
        current: &mut Stream<'_, T>,
        composite: GroupComposite,
        at: RecordLocation,
        backend: &mut (impl GroupEffects<Target = T> + ChildOutput<Target = T>),
    ) -> Result<(), GpuError> {
        let target = current.scopes.last().target();
        let destination = match self.output {
            SourceFreeOutput::Direct => EffectOutput::Terminal(effect_plan::Terminal {
                target,
                opacity: composite.alpha,
                coverage: None,
            }),
            SourceFreeOutput::Forward | SourceFreeOutput::Composite => EffectOutput::Color(None),
        };
        let output = backend.draw_effect(EffectPass {
            drawing: current.cursor.drawing,
            effect: self.effect,
            transform: self.transform,
            source: effect_plan::Source::unused(self.source_size),
            output: destination,
            at,
        })?;
        match self.output {
            SourceFreeOutput::Direct => Ok(()),
            SourceFreeOutput::Forward => {
                let previous = current
                    .scopes
                    .last_mut()
                    .target
                    .replace(output)
                    .expect("source-free parent target");
                backend.recycle_source(previous)
            }
            SourceFreeOutput::Composite => {
                backend.combine_group(
                    target,
                    &output,
                    None,
                    GroupPaint {
                        composite,
                        invert: 0.,
                        image_mask: None,
                    },
                )?;
                backend.recycle_source(output)
            }
        }
    }
}

pub(crate) fn prepare<'a, T>(
    current: &Stream<'_, T>,
    group: &'a FrameGroup,
    size: [u32; 2],
    scissor: Scissor,
    max_dimension: u32,
    samples: u32,
    at: RecordLocation,
) -> Result<Prepared<'a>, GpuError> {
    let parent = current.source_parent(group, size);
    let (source_size, output) = parent.source_free(group, max_dimension, samples, at)?;
    let effect = group.effect.as_ref().expect("planned color effect");
    let scissor = Scissor::group_bounds(group, current.transform, size, false)
        .map_or(scissor, |bounds| scissor.intersect(bounds));
    Ok(Prepared {
        effect,
        transform: parent.effect_transform,
        source_size,
        output,
        scissor,
    })
}
