use reel_engine::*;

fn session() -> Reading {
    Reading::new(SessionId(7), Epoch(3)).unwrap()
}

fn line(text: &str) -> DialogueLineInput<'_> {
    DialogueLineInput {
        history: Default::default(),
        speaker_id: Some("mio"),
        speaker_name: "Mio",
        content_id: "opening.1",
        text: text.into(),
    }
}

fn choices() -> [ChoiceInput<'static>; 2] {
    [
        ChoiceInput {
            key: "window",
            label: "走到窗边",
        },
        ChoiceInput {
            key: "door",
            label: "留在门口",
        },
    ]
}

fn dialogue(session: &Reading) -> &DialogueInteraction {
    match session.view().interaction.unwrap() {
        InteractionView::Dialogue(dialogue) => dialogue,
        InteractionView::Choice(_) => panic!("expected dialogue"),
    }
}

fn choice(session: &Reading) -> &ChoiceInteraction {
    match session.view().interaction.unwrap() {
        InteractionView::Choice(choice) => choice,
        InteractionView::Dialogue(_) => panic!("expected choice"),
    }
}

fn event(owner: OwnerHandle, sequence: u64, action: InputAction) -> InputEvent {
    InputEvent {
        source_owner: owner,
        sequence: InputSequence(sequence),
        action,
    }
}

fn advance(
    session: &mut Reading,
    owner: OwnerHandle,
    sequence: u64,
    id: InteractionId,
) -> Result<InputOutcome, InputRejection> {
    session.handle_input(event(owner, sequence, InputAction::Advance(id)))
}

#[test]
fn reveal_uses_graphemes_and_never_changes_full_text_layout_or_history() {
    let mut session = session();
    let root = session.root_owner();
    let text = "e\u{301}👩🏽‍🚀\r\n🇨🇳\0";
    let id = session
        .begin_say(root, &[line(text), line("第二行")], "zh-CN", true)
        .unwrap();
    let text_pointer = dialogue(&session).lines()[0].resolved_text().as_ptr();
    let boundaries_pointer = dialogue(&session).lines()[0].grapheme_boundaries().as_ptr();
    assert_eq!(dialogue(&session).lines()[0].reveal().total_count, 5);
    assert!(!session.reveal_more(root, id, 0).unwrap());
    assert!(session.reveal_more(root, id, 1).unwrap());
    let first = &dialogue(&session).lines()[0];
    assert_eq!(first.visible_text(), "e\u{301}");
    assert_eq!(first.reveal().visible_bytes, 0..3);
    assert!(session.reveal_more(root, id, 1).unwrap());
    assert_eq!(dialogue(&session).lines()[0].visible_text(), "e\u{301}👩🏽‍🚀");
    assert_eq!(
        advance(&mut session, root, 1, id),
        Ok(InputOutcome::Revealed)
    );
    let full = &dialogue(&session).lines()[0];
    assert_eq!(full.visible_text(), text);
    assert_eq!(full.reveal().revealed_count, 5);
    assert_eq!(full.resolved_text().as_ptr(), text_pointer);
    assert_eq!(full.grapheme_boundaries().as_ptr(), boundaries_pointer);
    assert!(!session.reveal_more(root, id, usize::MAX).unwrap());
    assert_eq!(session.view().history.len(), 1);
    assert_eq!(session.view().history[0].text(), text);
    assert!(session.take_completion().is_none());
    assert_eq!(
        advance(&mut session, root, 2, id),
        Ok(InputOutcome::Completed)
    );
    assert!(session.view().interaction.is_none());
    let completion = session.take_completion().unwrap();
    assert_eq!(completion.outcome(), &CompletionOutcome::Advanced);
    assert_eq!(session.view().history.len(), 1);
}

#[test]
fn terminal_slot_must_be_claimed_and_history_is_written_exactly_once() {
    let mut session = session();
    let root = session.root_owner();
    let ui_owner = session.create_owner().unwrap();
    let id = session
        .begin_say(root, &[line("first")], "en", true)
        .unwrap();
    assert_eq!(
        session.begin_choice(root, &choices()),
        Err(SessionError::InteractionActive)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 1, id),
        Ok(InputOutcome::Revealed)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 1, id),
        Err(InputRejection::DuplicateOrOutOfOrder)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 2, id),
        Ok(InputOutcome::Completed)
    );
    assert_eq!(
        session.begin_say(root, &[line("second")], "en", true),
        Err(SessionError::CompletionPending)
    );
    assert_eq!(session.view().history.len(), 1);
    let completion = session.take_completion().unwrap();
    assert_eq!(completion.interaction_id(), id);
    assert_eq!(completion.owner(), root);
    assert_eq!(completion.delivery(), CompletionDelivery::Resume);
    assert!(session.take_completion().is_none());
    assert_eq!(
        advance(&mut session, ui_owner, 3, id),
        Err(InputRejection::NoActiveInteraction)
    );
    let successor = session
        .begin_say(root, &[line("second")], "en", true)
        .unwrap();
    assert_eq!(successor.generation(), id.generation() + 1);
    assert_eq!(
        advance(&mut session, ui_owner, 4, id),
        Err(InputRejection::StaleInteraction)
    );
    assert_eq!(dialogue(&session).reveal().revealed_count, 0);
    assert_eq!(
        session.reveal_more(root, id, 1),
        Err(SessionError::StaleInteraction)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 4, successor),
        Err(InputRejection::DuplicateOrOutOfOrder)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 5, successor),
        Ok(InputOutcome::Revealed)
    );
    assert_eq!(session.view().history.len(), 2);
}

#[test]
fn choices_copy_input_keep_business_key_and_reject_prior_round_ids() {
    let mut session = session();
    let root = session.root_owner();
    let ui_owner = session.create_owner().unwrap();
    let id = {
        let mut key = String::from("window");
        let mut label = String::from("走到窗边");
        let id = session
            .begin_choice(
                root,
                &[ChoiceInput {
                    key: &key,
                    label: &label,
                }],
            )
            .unwrap();
        key.clear();
        label.clear();
        id
    };
    let option_id = choice(&session).options()[0].id().clone();
    assert_eq!(option_id.interaction_id(), id);
    assert_eq!(option_id.key(), "window");
    assert_eq!(choice(&session).options()[0].label(), "走到窗边");
    assert_eq!(
        session.reveal_more(root, id, 1),
        Err(SessionError::WrongInteractionKind)
    );
    assert_eq!(
        advance(&mut session, ui_owner, 1, id),
        Err(InputRejection::WrongInteractionKind)
    );
    assert_eq!(
        session.handle_input(event(ui_owner, 2, InputAction::Select(option_id.clone()))),
        Ok(InputOutcome::Completed)
    );
    assert!(session.view().interaction.is_none());
    assert!(session.view().history.is_empty());
    let completion = session.take_completion().unwrap();
    assert_eq!(
        completion.into_outcome(),
        CompletionOutcome::Selected("window".into())
    );
    let next = session.begin_choice(root, &choices()).unwrap();
    let next_id = choice(&session).options()[0].id().clone();
    assert_ne!(option_id, next_id);
    assert_eq!(option_id.key(), next_id.key());
    assert_eq!(
        session.handle_input(event(ui_owner, 3, InputAction::Select(option_id))),
        Err(InputRejection::StaleInteraction)
    );
    assert_eq!(choice(&session).id(), next);
    assert_eq!(
        session.handle_input(event(ui_owner, 3, InputAction::Select(next_id.clone()))),
        Err(InputRejection::DuplicateOrOutOfOrder)
    );
    assert_eq!(
        session.handle_input(event(ui_owner, 4, InputAction::Select(next_id))),
        Ok(InputOutcome::Completed)
    );
}

#[test]
fn new_epoch_and_new_session_reject_old_owner_interaction_and_reveal() {
    let mut old = session();
    let old_root = old.root_owner();
    let old_id = old.begin_say(old_root, &[line("old")], "en", true).unwrap();
    for identity in [(SessionId(7), Epoch(4)), (SessionId(8), Epoch(3))] {
        let mut current = Reading::new(identity.0, identity.1).unwrap();
        let root = current.root_owner();
        let id = current
            .begin_say(root, &[line("current")], "en", true)
            .unwrap();
        assert_eq!(id.generation(), old_id.generation());
        assert_ne!(id, old_id);
        assert_eq!(
            advance(&mut current, old_root, u64::MAX, old_id),
            Err(InputRejection::ForeignOwner)
        );
        assert_eq!(
            current.reveal_more(old_root, old_id, 1),
            Err(SessionError::ForeignOwner)
        );
        assert_eq!(
            current.revoke_owner(old_root),
            Err(SessionError::ForeignOwner)
        );
        assert_eq!(
            advance(&mut current, root, 1, old_id),
            Err(InputRejection::StaleInteraction)
        );
        assert_eq!(
            current.reveal_more(root, old_id, 1),
            Err(SessionError::StaleInteraction)
        );
        assert_eq!(dialogue(&current).reveal().revealed_count, 0);
        assert_eq!(
            advance(&mut current, root, 2, id),
            Ok(InputOutcome::Revealed)
        );
    }
}

#[test]
fn local_input_exhaustion_never_wraps_and_dead_or_foreign_sources_cannot_poison_it() {
    let mut session = session();
    let root = session.root_owner();
    let dead = session.create_owner().unwrap();
    session.revoke_owner(dead).unwrap();
    let mut foreign = Reading::new(SessionId(99), Epoch(1)).unwrap();
    let foreign_owner = foreign.root_owner();
    let foreign_interaction = foreign
        .begin_say(foreign_owner, &[line("foreign")], "en", true)
        .unwrap();
    let id = session
        .begin_say(root, &[line("live")], "en", true)
        .unwrap();
    assert_eq!(
        advance(&mut session, dead, u64::MAX, id),
        Err(InputRejection::OwnerNotLive)
    );
    assert_eq!(
        advance(&mut session, foreign_owner, u64::MAX, id),
        Err(InputRejection::ForeignOwner)
    );
    assert_eq!(
        session.handle_local_input(root, InputAction::Advance(id)),
        Ok(InputOutcome::Revealed)
    );
    assert_eq!(
        advance(&mut session, root, u64::MAX, foreign_interaction),
        Err(InputRejection::StaleInteraction)
    );
    assert_eq!(
        session.handle_local_input(dead, InputAction::Advance(id)),
        Err(InputRejection::OwnerNotLive)
    );
    assert_eq!(
        session.handle_local_input(foreign_owner, InputAction::Advance(id)),
        Err(InputRejection::ForeignOwner)
    );
    assert_eq!(
        session.handle_local_input(root, InputAction::Advance(id)),
        Err(InputRejection::SequenceExhausted)
    );
    assert_eq!(dialogue(&session).lines()[0].visible_text(), "live");
    assert_eq!(session.view().history.len(), 1);
    assert!(session.take_completion().is_none());
    assert_eq!(
        advance(&mut session, root, 1, id),
        Err(InputRejection::DuplicateOrOutOfOrder)
    );
    session.revoke_owner(root).unwrap();
    assert_eq!(
        session.take_completion().unwrap().delivery(),
        CompletionDelivery::CleanupOnly
    );
    assert!(session.take_completion().is_none());
    assert_eq!(
        session.handle_local_input(root, InputAction::Advance(id)),
        Err(InputRejection::SessionNotRunning)
    );
}
