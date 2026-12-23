//! One bounded active Script execution segment across synchronous phase changes.
use super::*;

fn retained(phase: &ScriptPhase) -> bool {
    script_preparation::is_preparation(phase)
        || matches!(
            phase,
            ScriptPhase::Body
                | ScriptPhase::CompactBegin
                | ScriptPhase::Sequence { .. }
                | ScriptPhase::DictValidate
                | ScriptPhase::DictScan
                | ScriptPhase::Equality { .. }
                | ScriptPhase::EqualityCleanup { .. }
                | ScriptPhase::Exit { .. }
                | ScriptPhase::ExitApply { .. }
                | ScriptPhase::Release { .. }
        )
}

impl Vm {
    pub(super) fn script_execution_block(
        &mut self,
        meter: &mut Meter,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, VmError> {
        let depth = self.active.frames.data.len();
        let Some(Frame::Script(source)) = self.active.frames.data.last() else {
            unreachable!()
        };
        let mut working = self.script_working_copy(source);
        self.script_execution_working_block(&mut working, meter, depth, now, true)
    }

    pub(super) fn script_execution_working_block(
        &mut self,
        working: &mut ScriptFrame,
        meter: &mut Meter,
        mut depth: usize,
        now: &mut impl FnMut() -> u64,
        first_checked: bool,
    ) -> Result<bool, VmError> {
        // The driver handled these controls before entering. Synchronous
        // Script helpers cannot acquire external control of this exclusive Vm;
        // their allocations report blocked/fault transitions below instead.
        debug_assert!(
            matches!(self.active.cancellation, Cancellation::None)
                && !self.active.abort_equality
                && self.active.fault_build.is_none()
        );
        let mut preparation = None;
        for step in usize::from(!first_checked)..32 {
            if step != 0 || !first_checked {
                // A changed activation, a fault/control transition or terminal
                // result returns to the driver before its ordinary preflight.
                if self.script_execution_boundary(working, depth) {
                    if self.active.frames.data.len() != depth
                        && self.active.blocked.is_none()
                        && self.active.terminal.is_none()
                        && !self.has_unbuilt_script_fault()
                        && let Some(Frame::Script(top)) = self.active.frames.data.last()
                    {
                        *working = self.script_working_copy(top);
                        depth = self.active.frames.data.len();
                        preparation = None;
                    } else {
                        break;
                    }
                }
                // Every prior driver/short-step boundary retains its original
                // supplied-clock observation. The canonical roots/PC are current.
                if meter.deadline_reached(now) {
                    return Ok(false);
                }
            }
            let keep = retained(&working.phase);
            let preparing = script_preparation::is_preparation(&working.phase);
            if !preparing {
                preparation = None;
            }
            let progressed = if preparing {
                #[cfg(feature = "execution-counts")]
                self.execution_counts.step(&working.phase);
                step_cost!(
                    self,
                    Script,
                    self.preparation_working_step(working, &mut preparation, meter)
                )
            } else if matches!(working.phase, ScriptPhase::Body) {
                match self.scalar_working_step(working, meter, now)? {
                    scalars::ScalarStep::Done => Ok(true),
                    scalars::ScalarStep::Budget => Ok(false),
                    scalars::ScalarStep::Body(opcode) => {
                        #[cfg(feature = "profiling")]
                        self.step_costs.begin_fallback();
                        step_cost!(
                            self,
                            Script,
                            self.script_body_decoded_step(working, meter, opcode)
                        )
                    }
                    scalars::ScalarStep::General => {
                        #[cfg(feature = "profiling")]
                        self.step_costs.begin_fallback();
                        step_cost!(self, Script, self.script_step(working, meter))
                    }
                }
            } else if named_reads::eligible(working, meter) {
                #[cfg(feature = "profiling")]
                let span = self.step_costs.start_driver(step_costs::Phase::Script);
                let result = self.named_read_working_step(working, meter);
                #[cfg(feature = "profiling")]
                self.step_costs.finish_driver(span);
                result
            } else {
                step_cost!(self, Script, self.script_step(working, meter))
            }?;
            if !progressed {
                return Ok(false);
            }
            if !keep {
                break;
            }
        }
        Ok(true)
    }

    fn script_execution_boundary(&self, working: &ScriptFrame, depth: usize) -> bool {
        self.active.frames.data.len() != depth
            || !matches!(self.active.frames.data.last(), Some(Frame::Script(frame)) if frame.id == working.id)
            || self.active.blocked.is_some()
            || self.active.terminal.is_some()
            || self.has_unbuilt_script_fault()
    }

    pub(super) fn has_unbuilt_script_fault(&self) -> bool {
        matches!(self.active.frames.data.last(), Some(Frame::Script(frame))
            if matches!(&frame.phase,
                ScriptPhase::Exit { reason: ExitReason::Throw(seed), .. }
                | ScriptPhase::Release { reason: ExitReason::Throw(seed) }
                if seed.fault.is_none()))
    }
}
