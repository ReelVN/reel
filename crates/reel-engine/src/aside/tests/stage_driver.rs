use super::*;
use reel_ui::stage::{NodeId, NodeKind};

#[track_caller]
pub(super) fn button(vm: &SessionVm, name: &str) -> NodeId {
    vm.stage()
        .nodes()
        .find(|node| {
            matches!(&node.kind, NodeKind::Button { label: Some(label), .. } if label == name)
        })
        .unwrap_or_else(|| panic!("missing button {name:?}"))
        .id
}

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

pub(super) fn one_instruction() -> SliceBudget {
    SliceBudget {
        instructions: 1,
        ..Default::default()
    }
}

#[track_caller]
pub(super) fn step_one_instruction(vm: &mut SessionVm, session: &mut Session) -> SessionStep {
    vm.step(session, SessionBudget::Exact(one_instruction()), || 0)
        .unwrap()
}

#[track_caller]
pub(super) fn revoke_and_drain(
    vm: &mut SessionVm,
    session: &mut Session,
    root_work: u32,
    slice: SliceBudget,
) {
    vm.revoke(session).unwrap();
    while vm.cleanup_pending() {
        vm.cleanup_step(session, root_work, SessionBudget::Exact(slice), || 0)
            .unwrap();
    }
}
