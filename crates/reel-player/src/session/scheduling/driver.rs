//! Story runtime fixtures leave clock sampling and input wakeups to each test.
use crate::session::Game;

use aside_vm::bytecode as bc;
use reel_engine::{
    Epoch, InputAction, InputOutcome, OwnerHandle, Reading, SessionId,
    aside::{VmLimits, source},
};

#[track_caller]
pub(in crate::session) fn compiled_driver(
    code: &str,
    module: &str,
    id: SessionId,
    encoded: bool,
) -> Game {
    let mut compiled = source::compile_story(code, module, 1, "main").unwrap();
    if encoded {
        let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
        let package = bc::decode(&bytes, bc::Limits::default()).unwrap();
        compiled.program = bc::verify(package, bc::Limits::default()).unwrap();
    }
    let session = Reading::new(id, Epoch(1)).unwrap();
    Game::from_compiled(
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
    story: &mut Game,
    owner: OwnerHandle,
    action: InputAction,
) -> InputOutcome {
    let reel_engine::aside::Progress::Read(outcome) = story
        .session
        .step(reel_engine::aside::Step::Read { owner, action }, || 0)
        .unwrap()
    else {
        panic!("gesture rejected")
    };
    outcome
}

#[track_caller]
pub(in crate::session) fn reveal_and_advance(story: &mut Game) -> OwnerHandle {
    let session = story.session.reader();
    let owner = session.root_owner();
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        send_input(story, owner, InputAction::Advance(id));
    }
    owner
}
