//! Story runtime fixtures leave clock sampling and input wakeups to each test.
use crate::session::Game;

use reel_engine::{InputAction, InputOutcome, OwnerHandle};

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
