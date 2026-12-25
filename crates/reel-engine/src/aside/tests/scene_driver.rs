use super::*;

#[track_caller]
pub(in crate::aside) fn native_symbol(vm: &SessionVm, ticket: HostTicket) -> &str {
    let package = vm.vm.program().package();
    let symbol = package.natives[ticket.native.index()].symbol;
    &package.symbols[symbol.index()]
}

#[track_caller]
pub(super) fn dispatch_or_reject(
    vm: &mut SessionVm,
    session: &mut Session,
    ticket: HostTicket,
    work: u32,
) {
    if let Err(error) = vm.dispatch(session, ticket, "en", NativeBudget::RetryMinimum(work)) {
        vm.reject_native(session, ticket, error).unwrap();
    }
}

pub(in crate::aside) fn instructions(count: u32) -> SliceBudget {
    SliceBudget {
        instructions: count,
        ..Default::default()
    }
}
