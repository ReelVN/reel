//! Start child streams while keeping target setup and pinning device-specific.
use super::*;

impl Context<'_> {
    pub(super) fn start_stream<'a>(
        &mut self,
        source: replay::StreamSource<'a>,
        feedback_live: bool,
    ) -> Result<Stream<'a>, GpuError> {
        let mut output = self.target()?;
        if self.programs.srgb_output.get() {
            output.set_encoding(self.gpu, native::SurfaceEncoding::Srgb)?;
            self.targets[output.slot] = output.clone();
        }
        let cached = self
            .offscreen
            .groups(source.cursor.commands, source.cursor.transitions_enabled());
        let groups = source.groups(cached, self.capture, |bytes| self.transient(bytes))?;
        Ok(Stream::new(
            source,
            groups,
            output,
            self.size,
            self.feedback_provenance.checkpoint(),
            feedback_live,
        ))
    }

    pub(super) fn begin_transition<'a>(
        &mut self,
        parent: &mut Stream<'a>,
        definition: &'a SceneTransition,
    ) -> Result<Stream<'a>, GpuError> {
        self.feedback_provenance.mark(!definition.capture_included);
        let mut pin = None;
        let pass = parent.cursor.transition(
            definition,
            &self.selection,
            parent.transform,
            parent.scopes.last().scissor,
            |input| {
                let (previous, excluded) = self.retained_cache.output(input);
                self.feedback_provenance.mark(excluded);
                pin = Some(previous.clone());
                previous
            },
        );
        if let Some(previous) = pin {
            let mut inputs = std::mem::take(&mut self.retained_inputs);
            let result = push_stack(&mut inputs, previous, |bytes| self.transient(bytes));
            self.retained_inputs = inputs;
            result?;
        }
        parent.transition_stream(pass, self)
    }
}
