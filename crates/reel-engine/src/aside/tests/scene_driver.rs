use super::*;
use crate::aside::checkpoint::CheckpointLoad;
use crate::aside::data::{TypedCapture, TypedDocument, TypedRestore};
use aside_vm::typed_data::{Registry, RegistryInitCursor};
use std::sync::Arc;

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
    let references = stage::resources::SceneCapture::new(&vm.stage, &vm.activities, vm.read_limit)
        .with_default_owner(default_owner);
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
    let references = stage::resources::SceneRestore::new(
        &mut vm.stage,
        &mut vm.activities,
        owner,
        vm.read_limit,
    );
    let mut restore = TypedRestore::new(vm.vm.heap_mut(), owner, document).unwrap();
    while !restore
        .step(vm.vm.heap_mut(), registry, &references, 1, 1)
        .unwrap()
    {}
    let root = restore.value_root(vm.vm.heap_mut(), owner).unwrap();
    let value = vm.vm.heap().root_value(root).unwrap();
    restore.release(vm.vm.heap_mut()).unwrap();
    (root, value)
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
pub(super) fn drive_checkpoint_load(
    load: &mut CheckpointLoad,
    vm: &mut SessionVm,
    session: &mut Session,
) -> bool {
    (0..100_000).any(|_| {
        load.step(
            vm,
            session,
            "en",
            NativeBudget::RetryMinimum(1),
            1,
            stage_driver::one_instruction(),
            || 0,
        )
        .unwrap()
    })
}
