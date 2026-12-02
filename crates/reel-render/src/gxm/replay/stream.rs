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
        let mut output = self.target()?;
        if self.programs.srgb_output.get() && !cfg!(feature = "gxm-tile-destination") {
            output.set_encoding(self.gpu, native::SurfaceEncoding::Srgb)?;
            self.targets[output.slot] = output.clone();
        }
        let groups = crate::common::scopes::Proof::for_stream(
            self.offscreen.groups(commands, transitions_enabled),
            drawing,
            commands,
            offset,
            transitions_enabled,
            self.capture,
            |bytes| self.transient(bytes),
        )?;
        Ok(Stream::new(
            replay::StreamSource {
                drawing,
                commands,
                offset,
                transitions_enabled,
                transform,
                scissor,
            },
            groups,
            output,
            self.size,
            self.feedback_provenance.checkpoint(),
            false,
        ))
    }
}
