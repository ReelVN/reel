//! Story runtime fixtures leave clock sampling and input wakeups to each test.
use crate::aside_session::AsideSessionUi;
use crate::story_runtime::StoryRuntime;
use aside_vm::bytecode as bc;
use reel_engine::{
    Epoch, InputAction, InputOutcome, OwnerHandle, Session, SessionId,
    aside::{VmLimits, source},
};

#[track_caller]
pub(in crate::story_runtime) fn compiled_driver(
    code: &str,
    module: &str,
    id: SessionId,
    encoded: bool,
) -> AsideSessionUi {
    let mut compiled = source::compile_story(code, module, 1, "main").unwrap();
    if encoded {
        let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
        let package = bc::decode(&bytes, bc::Limits::default()).unwrap();
        compiled.program = bc::verify(package, bc::Limits::default()).unwrap();
    }
    let session = Session::new(id, Epoch(1)).unwrap();
    AsideSessionUi::from_compiled(
        session,
        compiled,
        "en",
        VmLimits::default(),
        crate::assets::tests::cwd_assets(Default::default()),
        Default::default(),
    )
    .unwrap()
}

#[track_caller]
pub(super) fn send_input(
    story: &mut StoryRuntime,
    owner: OwnerHandle,
    action: InputAction,
) -> InputOutcome {
    story
        .driver_mut()
        .unwrap()
        .ui_mut()
        .session_mut()
        .handle_local_input(owner, action)
        .unwrap()
}

#[track_caller]
pub(in crate::story_runtime) fn reveal_and_advance(story: &mut StoryRuntime) -> OwnerHandle {
    let session = story.driver().ui().session();
    let owner = session.root_owner();
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        send_input(story, owner, InputAction::Advance(id));
    }
    owner
}
