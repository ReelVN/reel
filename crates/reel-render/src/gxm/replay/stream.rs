//! Initialize the replay scope for a frame, retained picture, or mask.
use super::*;

impl Context<'_> {
    pub(super) fn start_stream<'a>(
        &mut self,
        drawing: &'a FrameDrawing,
        commands: &'a [FrameCommand],
        offset: Option<usize>,
        transitions_enabled: bool,
        transform: Affine,
        scissor: Scissor,
    ) -> Result<Stream<'a>, GpuError> {
        let capture = self.capture;
        let mut output = self.target()?;
        if self.programs.srgb_output.get() && !cfg!(feature = "gxm-tile-destination") {
            output.set_encoding(self.gpu, native::SurfaceEncoding::Srgb)?;
            self.targets[output.slot] = output.clone();
        }
        let groups = if let Some(groups) = self.offscreen.groups(commands, transitions_enabled) {
            groups
        } else {
            crate::common::scopes::Proof::Owned(crate::common::scopes::GroupPlan::new(
                commands,
                offset,
                drawing
                    .transitions()
                    .iter()
                    .filter(|_| transitions_enabled)
                    .map(|t| t.commands.clone()),
                drawing
                    .capture_exclusions()
                    .iter()
                    .filter(|_| capture)
                    .cloned(),
                |bytes| self.transient(bytes),
            )?)
        };
        Ok(Stream {
            feedback_checkpoint: self.feedback_provenance.checkpoint(),
            feedback_live: false,
            feedback_depth: 0,
            source_crop: None,
            retained_context: 0,
            scheduled: false,
            deferred: Vec::new(),
            drawing,
            offset,
            transitions_enabled,
            transition_next: drawing
                .transitions()
                .partition_point(|t| t.commands.start < offset.unwrap_or(0)),
            commands,
            groups,
            next: 0,
            size: self.size,
            transform,
            scopes: Scopes::new(Scope {
                feedback_checkpoint: 0,
                source_input: None,
                group: None,
                clip_child: None,
                delayed: None,
                scheduled: None,
                shared_source: false,
                target: Some(output),
                effect_input: None,
                mesh_clip: None,
                clip: None,
                mask: None,
                image_mask: None,
                effect: None,
                mask_effect: None,
                direct_mask_projection: false,
                source_parent: None,
                source_effect_transform: None,
                source_view: None,
                opacity: 1.,
                invert: 0.,
                blend: Default::default(),
                scissor,
                isolated: true,
                forward_source: false,
                early_reusable: false,
            }),
            pending: None,
        })
    }
}
