//! A preparation owns optional effect results until submission. A physical pin
//! can survive submission even when its reusable pixels leave the cache.
use super::{Candidate, Pending};
use crate::common::{
    GpuError,
    scopes::push_stack,
    target_writes::{Stamp, TargetWrites},
};

/// A scratch view watched for reuse after the last write of this frame.
/// The observation already owns its dependency token.
struct Tail<T> {
    pending: usize,
    output: T,
    stamp: Stamp,
}

pub(crate) struct FrameEffects<T> {
    // None disables optional storage for this preparation, even if the
    // scratch planner later computes spare capacity from aggregate bytes.
    headroom: Option<u64>,
    pending: Vec<Pending<T>>,
    pins: Vec<T>,
    tails: Vec<Tail<T>>,
}

impl<T: Clone> FrameEffects<T> {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            headroom: enabled.then_some(0),
            pending: Vec::new(),
            pins: Vec::new(),
            tails: Vec::new(),
        }
    }

    /// Preselected inputs already belong to the physical target plan.
    pub(crate) fn adopt_inputs(&mut self, pins: Vec<T>) {
        debug_assert!(self.pins.is_empty());
        self.pins = pins;
    }

    /// The complete plan includes coverage and preselected inputs. An additional
    /// result must fit even when pinning it requires another scratch allocation.
    pub(crate) fn plan(&mut self, required: u64, limit: u64) {
        if let Some(bytes) = &mut self.headroom {
            *bytes = limit.saturating_sub(required);
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.headroom.is_some()
    }

    pub(crate) fn can_retain(&self, bytes: u64) -> bool {
        self.headroom.is_some_and(|remaining| bytes <= remaining)
    }

    fn charge(&mut self, bytes: u64) {
        let remaining = self.headroom.as_mut().expect("optional results enabled");
        *remaining = remaining
            .checked_sub(bytes)
            .expect("admitted effect lifetime extension");
    }

    /// Required scratch has priority. Keep observations and established readers,
    /// and stop promoting optional pixels for the rest of this preparation.
    pub(crate) fn disable(&mut self) {
        self.headroom = None;
        self.tails.clear();
    }

    pub(crate) fn holds(&self, same_allocation: impl FnMut(&T) -> bool) -> bool {
        self.pins.iter().any(same_allocation)
    }

    /// Preserve an already charged physical pin through completion, including
    /// mandatory feedback whose pixels have no reusable effect identity.
    pub(crate) fn hold(
        &mut self,
        target: T,
        reserve: impl FnOnce(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        push_stack(&mut self.pins, target, reserve)
    }

    pub(crate) fn retain_hit(
        &mut self,
        target: T,
        bytes: u64,
        reserve: impl FnOnce(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        self.hold(target, reserve)?;
        self.charge(bytes);
        Ok(())
    }

    /// Store the dependency identity even when its pixels must remain available
    /// for scratch. Only an exclusive reusable source can be watched as a tail.
    pub(crate) fn observe(
        &mut self,
        observation: Pending<T>,
        tail: Option<(usize, &T)>,
        writes: &mut TargetWrites,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) {
        let pending = self.pending.len();
        let eligible = observation.eligible && self.enabled();
        if push_stack(&mut self.pending, observation, &mut reserve).is_err() || !eligible {
            return;
        }
        if let Some((slot, output)) = tail
            && let Ok(stamp) = writes.watch(slot, &mut reserve)
        {
            let _ = push_stack(
                &mut self.tails,
                Tail {
                    pending,
                    output: output.clone(),
                    stamp,
                },
                reserve,
            );
        }
    }

    /// A new pin only consumes scratch headroom once both the frame and the
    /// pending cache publication own it. A refusal rolls back the frame pin.
    pub(crate) fn retain(
        &mut self,
        candidate: Candidate,
        replaces_source: bool,
        pinned: &T,
        bytes: u64,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) -> bool {
        if self.hold(pinned.clone(), &mut reserve).is_err() {
            return false;
        }
        let pending = if replaces_source {
            candidate.finish_replacing_source(pinned.clone())
        } else {
            candidate.finish(pinned.clone())
        };
        if push_stack(&mut self.pending, pending, reserve).is_err() {
            self.pins.pop();
            return false;
        }
        self.charge(bytes);
        true
    }

    /// All streams have finished. Pin only the final content of a watched
    /// scratch lease. It is already charged and needs no replacement surface.
    pub(crate) fn seal(
        &mut self,
        writes: &TargetWrites,
        mut pin: impl FnMut(&T, super::Token) -> Option<T>,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) {
        for tail in std::mem::take(&mut self.tails) {
            if !writes.is_current(tail.stamp) {
                continue;
            }
            let pending = &mut self.pending[tail.pending];
            let Some(pinned) = pin(&tail.output, pending.token) else {
                continue;
            };
            if push_stack(&mut self.pins, pinned.clone(), &mut reserve).is_ok() {
                pending.materialize(pinned, true);
            }
        }
    }

    /// Publication requires a successful submission. The physical pins travel
    /// with device work independently, including work awaiting a failure fence.
    pub(crate) fn into_work(self) -> (Vec<Pending<T>>, Vec<T>) {
        (self.pending, self.pins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifetime_extensions_leave_the_full_original_plan_and_quality_available() {
        // A three-target scratch peak fits exactly. Holding early results until
        // submission must not turn this into a four-target allocation failure.
        let mut exact = FrameEffects::<()>::new(true);
        exact.plan(3 * 4096, 3 * 4096);
        assert!(!exact.can_retain(4096));
        let mut spare = FrameEffects::new(true);
        spare.plan(3 * 4096, 4 * 4096);
        assert!(spare.can_retain(4096));
        spare.retain_hit((), 4096, |_| Ok(())).unwrap();
        assert!(!spare.can_retain(4096));
        let mut retry = FrameEffects::<()>::new(false);
        retry.plan(3 * 4096, 4 * 4096);
        assert!(!retry.enabled());
        assert!(!retry.can_retain(4096));
    }
    #[test]
    fn selected_scratch_precedes_optional_result_lifetimes() {
        let mut admission = FrameEffects::new(true);
        admission.plan(4096, 8192);
        admission.retain_hit((), 1024, |_| Ok(())).unwrap();
        assert!(!admission.can_retain(4096));
        assert!(admission.can_retain(3072));
        admission.retain_hit((), 3072, |_| Ok(())).unwrap();
        assert!(!admission.can_retain(1));
    }
}
