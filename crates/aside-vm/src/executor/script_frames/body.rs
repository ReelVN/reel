//! Bounded Body execution retains one working frame and canonical cursor exits.
use super::*;

impl Vm {
    // Retain one working frame across the same bounded driver iterations.
    // Roots and the canonical cursor still publish after every logical step.
    #[inline]
    pub(in crate::executor) fn script_block(
        &mut self,
        working: &mut ScriptFrame,
        meter: &mut Meter,
        depth: usize,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, VmError> {
        self.script_execution_working_block(working, meter, depth, now, false)
    }

    #[inline]
    pub(in crate::executor) fn script_working_copy(&self, source: &ScriptFrame) -> ScriptFrame {
        *source
    }

    // Call/await still own their original canonical Script slot. Before push,
    // only the cursor changed; argument/root identities remain in that slot.
    #[inline]
    pub(in crate::executor) fn publish_script_cursor(
        &mut self,
        index: usize,
        source: &ScriptFrame,
    ) {
        let Frame::Script(stored) = &mut self.active.frames.data[index] else {
            unreachable!("call cursor publication retains its Script slot")
        };
        debug_assert!(stored.id == source.id);
        debug_assert!(matches!(stored.phase, ScriptPhase::Body));
        copy_cursor(source, stored);
    }

    #[inline]
    pub(in crate::executor) fn publish_body_frame(&mut self, index: usize, source: &ScriptFrame) {
        // This entry is used only by script_body_step. Ordinary opcodes mutate
        // the cursor/cache and roots; changes to roots use the existing slots.
        // Continuations, faults and variant replacement retain full publication.
        if matches!(source.phase, ScriptPhase::Body)
            && source.table_work.is_none()
            && let Frame::Script(stored) = &mut self.active.frames.data[index]
        {
            // Only this instruction's captured top slot is published; calls
            // can push a successor without replacing their originating frame.
            debug_assert!(stored.id == source.id);
            debug_assert!(matches!(stored.phase, ScriptPhase::Body));
            debug_assert!(stored.table_work.is_none());
            copy_cursor(source, stored);
            return;
        }
        self.publish_script_frame(index, source);
    }
}

fn copy_cursor(source: &ScriptFrame, target: &mut ScriptFrame) {
    target.pc = source.pc;
    target.instruction_end = source.instruction_end;
    target.member_symbol = source.member_symbol;
    target.instruction = source.instruction;
    target.instruction_pc = source.instruction_pc;
}
