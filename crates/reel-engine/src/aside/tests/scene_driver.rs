use super::*;
use crate::aside::checkpoint::{CheckpointError, CheckpointLoad};
use crate::aside::data::{TypedCapture, TypedDocument, TypedRestore};
use aside_vm::typed_data::{Registry, RegistryInitCursor};
use std::sync::Arc;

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
    budget: NativeBudget,
) {
    if let Err(error) = vm.dispatch(session, ticket, "en", budget) {
        vm.reject_native(session, ticket, error).unwrap();
    }
}

#[track_caller]
pub(super) fn registry_cursor(vm: &mut SessionVm) -> RegistryInitCursor {
    let table = vm.resume_table().clone();
    RegistryInitCursor::new(&mut vm.vm, &table, vm.root_owner).unwrap()
}

#[track_caller]
pub(super) fn field(vm: &SessionVm, value: Value, name: &str) -> Value {
    let heap = vm.vm.heap();
    (0..heap.instance_field_count(value).unwrap())
        .find_map(|i| {
            let f = heap.instance_field(value, i).unwrap();
            (f.name == name).then(|| heap.cell_read(f.cell).unwrap())
        })
        .unwrap()
}

#[track_caller]
pub(super) fn capture_scene(
    vm: &mut SessionVm,
    value: Value,
    registry: &Registry,
    default_owner: Value,
) -> Arc<TypedDocument> {
    let owner = vm.root_owner;
    let references = stage::resources::SceneCapture {
        stage: &vm.stage,
        activities: &vm.activities,
        media: &vm.media.capture_logical(vm.vm.heap()).unwrap(),
        default_owner,
        reading: Default::default(),
    };
    let mut capture = TypedCapture::new(vm.vm.heap_mut(), owner, value).unwrap();
    loop {
        let (done, used) = capture
            .step(vm.vm.heap(), registry, &references, 1, 1)
            .unwrap();
        assert!(used <= 1);
        if done {
            break;
        }
    }
    let (document, charge) = capture.finish(vm.vm.heap_mut()).unwrap();
    let mut bytes = Vec::new();
    document.write_to(&mut bytes).unwrap();
    let document = Arc::new(TypedDocument::decode(&bytes).unwrap());
    drop(charge);
    document
}

#[track_caller]
pub(super) fn restore_scene(
    vm: &mut SessionVm,
    document: Arc<TypedDocument>,
    registry: &Registry,
) -> (RootToken, Value) {
    let owner = vm.root_owner;
    let mut references = stage::resources::SceneRestore {
        stage: &mut vm.stage,
        activities: &mut vm.activities,
        media: &mut vm.media,
        owner,
        limit: vm.read_limit,
    };
    let mut restore = TypedRestore::new(vm.vm.heap_mut(), owner, document).unwrap();
    while !restore
        .step(vm.vm.heap_mut(), registry, &mut references, 1, 1)
        .unwrap()
    {}
    let root = restore.value_root(vm.vm.heap_mut(), owner).unwrap();
    let value = vm.vm.heap().root_value(root).unwrap();
    restore.release(vm.vm.heap_mut()).unwrap();
    (root, value)
}

#[track_caller]
pub(in crate::aside) fn compile_checkpoint_story(
    code: &str,
    module: &str,
    version: u64,
    encoded: bool,
) -> source::CompiledStory {
    let mut story = source::compile_story(code, module, version, "main").unwrap();
    if encoded {
        // Round-trip only the program, keeping the compiler's resume table.
        let bytes = story
            .program
            .encode(Default::default())
            .unwrap()
            .into_bytes();
        story.program = bc::VerifiedProgram::decode(&bytes, Default::default()).unwrap();
    }
    story
}

#[track_caller]
pub(super) fn start_checkpoint_story(
    mut story: source::CompiledStory,
    encoded: bool,
    id: SessionId,
    epoch: Epoch,
) -> (Session, SessionVm) {
    if encoded {
        story.program = bc::VerifiedProgram::decode(
            &bc::encode(story.program.package(), Default::default()).unwrap(),
            Default::default(),
        )
        .unwrap();
        story.resume = story
            .program
            .verify_resume(
                story.resume.table().clone(),
                source::types(),
                Default::default(),
            )
            .unwrap();
    }
    let initializer = story.initializer;
    let session = Session::new(id, epoch).unwrap();
    let mut vm = SessionVm::load_story(&session, story, VmLimits::default()).unwrap();
    vm.start(&session, initializer).unwrap();
    (session, vm)
}

#[track_caller]
pub(in crate::aside) fn advance(session: &mut Session) {
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
        if session.completion_pending() {
            break;
        }
    }
}

#[track_caller]
pub(in crate::aside) fn advance_twice_and_sync(vm: &mut SessionVm, session: &mut Session) {
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    vm.sync_reading(session).unwrap();
}

pub(in crate::aside) fn instructions(count: u32) -> SliceBudget {
    SliceBudget {
        instructions: count,
        ..Default::default()
    }
}

#[track_caller]
pub(in crate::aside) fn next_vm_outcome(
    vm: &mut SessionVm,
    session: &mut Session,
    policy: fn(SliceBudget) -> SessionBudget,
    step_limit: usize,
) -> RunOutcome {
    let budget = policy(instructions(1));
    for _ in 0..step_limit {
        match vm.step(session, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::BudgetYield(_)) | SessionStep::Progress => {}
            SessionStep::Vm(outcome) => return outcome,
            other => panic!("expected VM outcome, got {other:?} under {budget:?}"),
        }
    }
    panic!("no VM outcome after {step_limit} steps under {budget:?}")
}

#[track_caller]
pub(in crate::aside) fn drive_checkpoint_load(
    load: &mut CheckpointLoad,
    vm: &mut SessionVm,
    session: &mut Session,
    step_limit: usize,
) -> Result<bool, CheckpointError> {
    for _ in 0..step_limit {
        if load.step(
            vm,
            session,
            "en",
            NativeBudget::RetryMinimum(1),
            1,
            instructions(1),
            || 0,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}
