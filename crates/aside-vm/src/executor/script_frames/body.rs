//! Publish the current frame cursor before calling another function.
use super::*;

impl Vm {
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
        debug_assert!(stored.pending.is_none());
        copy_cursor(source, stored);
    }

    #[inline]
    pub(in crate::executor) fn publish_body_frame(&mut self, index: usize, source: &ScriptFrame) {
        // Ordinary opcodes mutate
        // the cursor/cache and roots; changes to roots use the existing slots.
        // Continuations, faults and variant replacement retain full publication.
        if source.pending.is_none()
            && source.dict_work.is_none()
            && let Frame::Script(stored) = &mut self.active.frames.data[index]
        {
            // Only this instruction's captured top slot is published; calls
            // can push a successor without replacing their originating frame.
            debug_assert!(stored.id == source.id);
            debug_assert!(stored.pending.is_none());
            debug_assert!(stored.dict_work.is_none());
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
