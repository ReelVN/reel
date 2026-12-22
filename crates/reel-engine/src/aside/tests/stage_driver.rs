use super::*;

pub(super) enum StageGc {
    AfterDispatch,
    AfterProjection,
    Never,
}

#[track_caller]
pub(super) fn drive_stage(
    vm: &mut SessionVm,
    session: &mut Session,
    step_limit: usize,
    native_work: u32,
    gc: StageGc,
) {
    let budget = SessionBudget::RetryMinimum(SliceBudget {
        instructions: 7,
        ..Default::default()
    });
    for _ in 0..step_limit {
        match vm.step(session, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                if let Err(error) = vm.dispatch(
                    session,
                    ticket,
                    "en",
                    NativeBudget::RetryMinimum(native_work),
                ) {
                    vm.reject_native(session, ticket, error).unwrap();
                }
                if matches!(gc, StageGc::AfterDispatch) {
                    collect(vm);
                }
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery(session).unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                let fault = vm.vm.delivery_fault(id).unwrap().unwrap();
                panic!(
                    "stage script fault: {fault:?}, value: {:?}",
                    vm.format_fault_value(fault)
                );
            }
            SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => {
                panic!("stage script blocked: {error:?}")
            }
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() && !vm.activities_pending() =>
            {
                vm.sync_stage(session).unwrap();
                if matches!(gc, StageGc::AfterProjection) {
                    collect(vm);
                }
                return;
            }
            _ => {}
        }
    }
    panic!("stage did not settle within {step_limit} steps");
}
