//! One effect invocation owns the raster and output used by both device encoders.
use super::{
    Affine, FrameDrawing, FrameEffect, GpuError, RecordLocation, Scissor, TerminalEffect,
    schedule::ParentReplay,
};
use crate::common::{
    effect_plan::{self, Source, Terminal},
    effect_resolution,
    effect_result::SourceCommands,
    source_crop::Crop,
    source_view,
};

/// An isolated color result may be cropped. A mask projects the current source.
/// Only a terminal composite may blend into an existing parent target.
pub(crate) enum EffectOutput<'a, T> {
    Color(Option<Crop>),
    Coverage(Affine),
    Terminal(Terminal<'a, T>),
}

pub(crate) struct EffectPass<'a, T> {
    pub drawing: &'a FrameDrawing,
    pub effect: &'a FrameEffect,
    pub transform: Affine,
    pub source: Source<'a, T>,
    pub output: EffectOutput<'a, T>,
    pub at: RecordLocation,
}

impl<'a, T> EffectPass<'a, T> {
    pub(crate) fn terminal(&self) -> Option<&Terminal<'a, T>> {
        match &self.output {
            EffectOutput::Terminal(output) => Some(output),
            _ => None,
        }
    }

    /// A padded scalar mask draws only the covered source mesh.
    /// Parent composites always read the destination, even without a mask.
    pub(crate) fn writes(
        &self,
        descriptor: &reel_ui::resources::EffectShaderDescriptor,
        size: [u32; 2],
        storage: [u32; 2],
        scissor: Scissor,
    ) -> (bool, Option<crate::common::target_writes::FullOverwrite>) {
        let padded = descriptor.output == reel_ui::stage::effect::EffectType::Float
            && self.source.size != self.source.storage_size;
        let replaces =
            !padded && self.terminal().is_none() && descriptor.full_target_offset.is_some();
        let overwrite = crate::common::target_writes::FullOverwrite::composite(
            size, storage, scissor, replaces,
        );
        (padded, overwrite)
    }

    /// Encode source and composite coordinates on the actual, rounded output grid.
    pub(crate) fn context(
        &self,
        size: [u32; 2],
        float_output: bool,
        storage: impl FnOnce(&T) -> [u32; 2],
    ) -> Option<[[f32; 4]; crate::effect::CONTEXT_SLOTS]> {
        let mut slots = effect_plan::context(self.effect, self.transform, size, self.source.size)?;
        match &self.output {
            EffectOutput::Coverage(view) => {
                slots[0][3] = if self.effect.coverage_invert { 3. } else { 0. };
                effect_plan::map_source(
                    &mut slots,
                    self.effect,
                    self.transform,
                    *view,
                    self.source.size,
                );
            }
            EffectOutput::Terminal(terminal) => {
                slots[1][3] = if float_output { 2. } else { 1. };
                slots[2][3] = terminal.opacity;
                slots[3][3] = f32::from(terminal.coverage.is_some_and(|(_, nested)| nested));
                if let Some((mask, _)) = terminal.coverage {
                    slots[9] = source_view::uv_mapping(size, storage(mask), [0; 2]);
                }
            }
            EffectOutput::Color(_) => {}
        }
        if let Some(crop) = self.source.crop {
            crop.map(&mut slots);
        } else {
            effect_plan::map_storage(&mut slots, self.source.size, self.source.storage_size);
        }
        Some(slots)
    }
}

pub(crate) trait GroupEffects: ParentReplay {
    fn effect(
        &mut self,
        drawing: &FrameDrawing,
        effect: &FrameEffect,
        transform: Affine,
        source: &Self::Target,
        source_commands: Option<SourceCommands>,
        at: RecordLocation,
    ) -> Result<Self::Target, GpuError>;

    fn effect_source(source: &Self::Target) -> Source<'_, Self::Target>;
    fn effect_raster(&self) -> ([u32; 2], Scissor);

    fn encode_effect(
        &mut self,
        pass: EffectPass<'_, Self::Target>,
        size: [u32; 2],
        scissor: Scissor,
    ) -> Result<Self::Target, GpuError>;

    fn reconstruct_effect(
        &mut self,
        low: &Self::Target,
        terminal: Option<Terminal<'_, Self::Target>>,
    ) -> Result<Self::Target, GpuError>;

    /// Keep the parent's raster intact while drawing a smaller intermediate.
    /// Only reconstruction may apply terminal opacity and parent coverage.
    fn draw_effect(
        &mut self,
        pass: EffectPass<'_, Self::Target>,
    ) -> Result<Self::Target, GpuError> {
        let (size, scissor) = self.effect_raster();
        let source_view = match pass.output {
            EffectOutput::Coverage(view) => Some(view),
            _ => None,
        };
        let Some(raster) = effect_resolution::reduced_raster(
            size,
            scissor,
            pass.effect.resolution_scale,
            pass.transform,
            source_view,
        ) else {
            return self.encode_effect(pass, size, scissor);
        };
        let terminal = match pass.output {
            EffectOutput::Terminal(output) => Some(output),
            _ => None,
        };
        let low = self.encode_effect(
            EffectPass {
                transform: raster.transform,
                output: raster
                    .source_view
                    .map_or(EffectOutput::Color(None), EffectOutput::Coverage),
                ..pass
            },
            raster.size,
            raster.scissor,
        )?;
        let output = self.reconstruct_effect(&low, terminal)?;
        self.recycle_source(low)?;
        Ok(output)
    }

    fn terminal_effect(
        &mut self,
        drawing: &FrameDrawing,
        target: &Self::Target,
        source: &Self::Target,
        terminal: TerminalEffect<'_>,
        coverage: Option<(&Self::Target, bool)>,
    ) -> Result<(), GpuError> {
        self.draw_effect(EffectPass {
            drawing,
            effect: terminal.effect,
            transform: terminal.transform,
            source: Self::effect_source(source),
            output: EffectOutput::Terminal(Terminal {
                target,
                opacity: terminal.opacity,
                coverage,
            }),
            at: terminal.at,
        })
        .map(|_| ())
    }
}
