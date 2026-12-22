use reel_engine::{
    Session,
    aside::{NativeBudget, RunOutcome, SessionBudget, SessionStep, SessionVm, SliceBudget},
};

#[track_caller]
pub(super) fn drive(vm: &mut SessionVm, session: &mut Session, native_budget: NativeBudget) {
    for _ in 0..100_000 {
        match vm
            .step(
                session,
                SessionBudget::RetryMinimum(SliceBudget::default()),
                || 0,
            )
            .unwrap()
        {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(session, ticket, "en", native_budget).unwrap();
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery(session).unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("script fault {id:?}: {:?}", vm.vm().delivery_fault(id))
            }
            SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => {
                panic!("script blocked: {error:?}")
            }
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() && !vm.activities_pending() =>
            {
                vm.sync_stage(session).unwrap();
                return;
            }
            _ => {}
        }
    }
    panic!("script did not settle within 100,000 steps");
}
