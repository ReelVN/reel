//! Watch an exclusively read effect result until its target is written again.
use crate::common::{
    GpuError,
    effect_result::Token,
    scopes::push_stack,
    target_writes::{Stamp, TargetWrites},
};

pub(crate) struct Tail<T> {
    pub(crate) pending: usize,
    pub(crate) output: T,
    pub(crate) token: Token,
    pub(crate) stamp: Stamp,
}

impl<T: Clone> Tail<T> {
    pub(crate) fn watch(
        writes: &mut TargetWrites,
        tails: &mut Vec<Self>,
        slot: usize,
        pending: usize,
        output: &T,
        token: Token,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) {
        let Ok(stamp) = writes.watch(slot, &mut reserve) else {
            return;
        };
        let _ = push_stack(
            tails,
            Self {
                pending,
                output: output.clone(),
                token,
                stamp,
            },
            reserve,
        );
    }
}
