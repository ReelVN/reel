//! Runtime regressions for real source compilation, waits, GC and cancellation.
use super::*;
use crate::{CompletionDelivery, Epoch, InputAction, SessionId};
use aside_vm::bytecode as bc;
use choice::{RetainedKey, RetainedKeys};
use story_wait::{PendingInteractionKind, StoryInput};
mod activities;
mod asset_reads;
mod buttons;
mod clock_batches;
mod conditions;
mod content_identity;
mod continuous;
mod dialogue_append;
mod dialogue_history;
mod documentation;
mod dynamic_stage;
mod effects;
mod frame_animation;
mod geometry;
mod host_budget;
mod indexed_projection;
mod localization;
mod masks;
mod media_positions;
mod models;
mod native_pages;
mod particles;
mod persistent;
mod popups;
mod property_configuration;
mod reading_contexts;
mod result_use;
mod results;
mod rich_text;
pub(super) mod scene_driver;
mod scheduler;
mod scopes;
mod source_types;
mod speech_flow;
mod stage_driver;
mod story;
mod styling_and_animation;
mod tasks;
mod text_editing;
mod transitions;
mod video;
mod virtual_lists;
mod window;

use scene_driver::{dispatch_or_reject, instructions, native_symbol};
use stage_driver::{StageGc, drive_stage};

const STORY: &str = "use reel::*; pub fn opening() { narrator(\"你好\"); narrator(\"again\"); }";
fn session() -> Reading {
    Reading::new(SessionId(41), Epoch(9)).unwrap()
}

#[track_caller]
fn reveal_and_advance(session: &mut Reading) {
    let id = session.view().interaction.unwrap().id();
    for expected in [
        crate::InputOutcome::Revealed,
        crate::InputOutcome::Completed,
    ] {
        let outcome = session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
        assert_eq!(outcome, expected);
    }
}

fn next(vm: &mut Session) -> RunOutcome {
    for _ in 0..10_000 {
        poll_services(vm);
        let outcome = stage_driver::step_one_instruction(vm);
        let SessionStep::Vm(outcome) = outcome else {
            continue;
        };
        if !matches!(outcome, RunOutcome::BudgetYield(_)) {
            return outcome;
        }
    }
    panic!("bounded test steps exhausted")
}

fn poll_services(vm: &mut Session) {
    vm.maintain_asset_reads(64).unwrap();
}
fn returned(vm: &mut Session) -> Value {
    let id = vm.fg.scheduler.delivery().unwrap();
    let value = vm.vm.delivery_value(id).unwrap();
    vm.discard_delivery().unwrap();
    value
}

fn setup(source: &str, context: Context) -> Session {
    let s = session();
    let story = source::compile_story(source, "story", 7, "opening").unwrap();
    let mut vm = Session::load(s, story.program, VmLimits::default()).unwrap();
    vm.start(story.initializer).unwrap();
    assert!(matches!(next(&mut vm), RunOutcome::Returned(_)));
    vm.discard_delivery().unwrap();
    // Tests exercise effective caller restrictions without forging a ticket.
    let task = vm
        .vm
        .start(story.entry, &[], vm.fg.root_owner, context)
        .unwrap();
    vm.fg.scheduler.set_main(Some(task));
    vm
}
fn collect(vm: &mut Session) {
    vm.begin_collection().unwrap();
    while vm.vm.heap().phase() != aside_vm::GcPhase::Idle {
        vm.gc_step(GcBudget {
            units: 1,
            ..vm.vm.heap().gc_budget()
        })
        .unwrap();
    }
}

#[track_caller]
fn next_scene_line(vm: &mut Session) -> Option<&str> {
    loop {
        let ticket = match next(vm) {
            RunOutcome::HostCall(ticket) => ticket,
            RunOutcome::Returned(_) => return None,
            other => panic!("unexpected scene outcome: {other:?}"),
        };
        let dispatch = vm
            .dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(8))
            .unwrap();
        if let NativeDispatch::Published { interaction, .. } = dispatch {
            let Some(crate::InteractionView::Dialogue(line)) = vm.reading.view().interaction else {
                panic!("expected dialogue at {interaction:?}")
            };
            assert_eq!(line.id(), interaction);
            return Some(line.text());
        }
    }
}

#[test]
fn default_reel_environment_respects_author_scopes_and_explicit_aliases() {
    let code = r#"use reel::text as reel_text;
        use std::random as standard_random;
        fn text(value) { value + " author" }
        fn opening() {
            let rng = random(seed: 42);
            let same = standard_random(seed: 42);
            if rng.int(0, 1000) != same.int(0, 1000) { throw "standard prelude"; }
            let set = rng.pick;
            if set(["Reel"]) != "Reel" { throw "standard native dispatch"; }
            if text("module") != "module author" { throw "module precedence"; }
            let image = |value| value + " local";
            if image("binding") != "binding local" { throw "local precedence"; }
            let picture = reel_text("Reel");
            stage.replace(column() { picture; row() { reel_text("nested"); } });
            narrator("ready");
            true
        }"#;
    let mut vm = setup(code, Context::Ordinary);
    assert_eq!(next_scene_line(&mut vm), Some("ready"));
    vm.sync_stage().unwrap();
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == reel_ui::stage::NodeKind::Text("Reel".into()))
    );
    reveal_and_advance(&mut vm.reading);
    assert_eq!(next_scene_line(&mut vm), None);
    assert_eq!(returned(&mut vm).as_bool(), Some(true));
    vm.finish(&mut None).unwrap();
    assert!(
        !aside_compiler::analyze_module(
            "fn opening() { narrator(\"standalone\"); }",
            &aside_compiler::AnalysisOptions::default(),
            &mut aside_compiler::semantic::MemoryResolver::default(),
        )
        .unwrap()
        .is_ok()
    );
}

#[test]
fn independent_registration_rejects_package_effect_mutability_abi_and_capability_lies() {
    for alteration in 0..4 {
        let story = source::compile_story(STORY, "story", 7, "opening").unwrap();
        let mut p = story.program.package().clone();
        let signature = p.natives[0].signature.index();
        match alteration {
            0 => p.signatures[signature].effects = Effects(Effects::HOST),
            1 => {
                p.signatures[signature]
                    .parameters
                    .last_mut()
                    .unwrap()
                    .mutable = true
            }
            2 => p.natives[0].abi_version += 1,
            _ => {
                p.natives[0].capabilities.clear();
            }
        }
        let program = bc::verify(p, bc::Limits::default()).unwrap();
        assert!(Session::load(session(), program, VmLimits::default()).is_err());
    }
}

#[test]
fn malformed_duplicate_choices_leave_no_publication_or_decoder_roots() {
    for options in [
        "[{key: \"a\", label: \"A\"}, {key: \"a\", label: \"again\"}]",
        "[{key: \"a\"}]",
        "[{key: \"a\", label: 1}]",
    ] {
        let code = format!("use reel::*; fn opening() {{ choose({options}); }}");
        let mut vm = setup(&code, Context::Ordinary);
        let RunOutcome::HostCall(ticket) = next(&mut vm) else {
            panic!("choice")
        };
        let before = vm.vm.heap().stats().roots;
        assert!(
            vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(256))
                .is_err()
        );
        assert!(vm.reading.view().interaction.is_none());
        assert!(vm.reading.view().history.is_empty());
        assert!(vm.fg.scheduler.interaction().is_none());
        assert!(vm.fg.scheduler.reader().is_none());
        assert_eq!(vm.vm.heap().stats().roots, before);
    }
}

fn retained_choice_key(vm: &Session, index: usize) -> Value {
    let PendingInteractionKind::Input {
        reply: StoryInput::Choice(keys),
        ..
    } = &vm.fg.scheduler.interaction().unwrap().kind
    else {
        panic!("expected a pending choice");
    };
    keys.entries[index].value
}

#[test]
fn choice_decode_yields_with_roots_and_returns_original_key_once() {
    let mut vm = setup(
        "use reel::*; fn opening() {\n\
        let answer = choose([{ key: \"a\", label: \"A\" }, { key: \"b\", label: \"B\" }, { key: \"c\", label: \"C\" }, { key: \"d\", label: \"D\" }]);\n\
        narrator(answer); }",
        Context::Ordinary,
    );
    let RunOutcome::HostCall(ticket) = next(&mut vm) else {
        panic!("choice ticket")
    };
    let mut published = false;
    for _ in 0..1000 {
        match vm
            .dispatch(&mut None, ticket, "en", NativeBudget::Exact(1))
            .unwrap()
        {
            NativeDispatch::Ready { .. } | NativeDispatch::BudgetYield { .. } => {
                panic!("choice must wait")
            }
            NativeDispatch::Decoding { work } => {
                assert!(work <= 1);
                assert!(vm.reading.view().interaction.is_none());
                assert_eq!(vm.fg.scheduler.ticket(), Some(ticket));
                collect(&mut vm);
            }
            NativeDispatch::Published { work, .. } => {
                assert!(work <= 1);
                published = true;
                break;
            }
        }
    }
    assert!(published);
    let original = retained_choice_key(&vm, 3);
    collect(&mut vm);
    let crate::InteractionView::Choice(choice) = vm.reading.view().interaction.unwrap() else {
        panic!("choice")
    };
    let selected = choice.options()[3].id().clone();
    vm.reading
        .handle_local_input(
            vm.reading.root_owner(),
            InputAction::Select(selected.clone()),
        )
        .unwrap();
    assert!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Select(selected))
            .is_err()
    );
    let RunOutcome::HostCall(next_ticket) = next(&mut vm) else {
        panic!("narrator")
    };
    assert!(vm.vm.host_arguments(next_ticket).unwrap()[0].same_bits(original));
    assert!(
        vm.vm
            .complete(ticket.wait_id(), VmCompletion::Ready(original))
            .is_err()
    );
}

#[test]
fn failed_pending_response_rolls_back_history_and_releases_new_key_roots() {
    let mut vm = setup(STORY, Context::Ordinary);
    let RunOutcome::HostCall(ticket) = next(&mut vm) else {
        panic!("native ticket")
    };
    let owner = vm.reading.root_owner();
    vm.reading.set_skip_reading(true, false, false);
    let staged = vm
        .reading
        .prepare_say(
            owner,
            &[DialogueLineInput {
                history: Default::default(),
                speaker_id: None,
                speaker_name: "",
                content_id: "source",
                text: ("text").into(),
            }],
            "en",
            true,
        )
        .unwrap();
    let key = vm.vm.heap_mut().alloc_string("key").unwrap();
    let root = vm
        .vm
        .heap_mut()
        .add_root(vm.fg.root_owner, RootKind::Host, key)
        .unwrap();
    vm.vm
        .respond(ticket, HostResponse::Ready(Value::NULL))
        .unwrap();
    assert!(
        vm.accept_story_input(
            ticket,
            staged.id(),
            StoryInput::Choice(RetainedKeys {
                root,
                entries: vec![RetainedKey {
                    key: "key".into(),
                    value: key
                }],
            }),
        )
        .map(|()| staged.commit(&mut vm.reading))
        .is_err()
    );
    assert!(vm.fg.scheduler.interaction().is_none());
    assert!(vm.reading.reading().skipping());
    assert!(vm.reading.view().interaction.is_none());
    assert!(vm.reading.view().history.is_empty());
    assert_eq!(vm.reading.next_interaction, Some(1));
    assert!(vm.vm.heap().root_value(root).is_err());
}

#[test]
fn revoked_wait_never_resumes_and_cleanup_only_is_not_a_result() {
    let mut vm = setup(STORY, Context::Ordinary);
    let RunOutcome::HostCall(ticket) = next(&mut vm) else {
        panic!("native ticket")
    };
    vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
        .unwrap();
    vm.revoke(&mut None).unwrap();
    assert!(
        vm.vm
            .complete(ticket.wait_id(), VmCompletion::Ready(Value::NULL))
            .is_err()
    );
    assert!(
        vm.run_slice(
            &mut None,
            SessionBudget::Exact(SliceBudget::default()),
            || 0
        )
        .is_err()
    );
    assert_eq!(
        vm.reading.take_completion().unwrap().delivery(),
        CompletionDelivery::CleanupOnly
    );
    for _ in 0..10_000 {
        if !vm.cleanup_pending() {
            return;
        }
        vm.cleanup_step(1, SessionBudget::Exact(instructions(1)), || 0)
            .unwrap();
    }
    panic!("cleanup did not retire")
}

#[test]
fn cancellation_cleans_host_roots_with_no_task_and_counts_holes() {
    let mut vm = setup("pub fn opening() { \"retained\" }", Context::Ordinary);
    assert!(matches!(next(&mut vm), RunOutcome::Returned(_)));
    let root = vm
        .vm
        .heap_mut()
        .add_root(vm.fg.root_owner, RootKind::Host, Value::NULL)
        .unwrap();
    vm.discard_delivery().unwrap();
    let hole = vm
        .vm
        .heap_mut()
        .add_root(vm.fg.root_owner, RootKind::Host, Value::NULL)
        .unwrap();
    vm.vm.heap_mut().release_root(hole).unwrap();
    let end = vm.vm.heap().root_slots();
    vm.revoke(&mut None).unwrap();
    let mut work = 0;
    while vm.cleanup_pending() {
        work += vm
            .cleanup_step(1, SessionBudget::Exact(SliceBudget::default()), || 0)
            .unwrap();
    }
    assert_eq!(work, end);
    assert!(vm.vm.heap().root_value(root).is_err());
    assert!(vm.start(bc::FunctionId(0)).is_err());
}

mod keyed_lists;
mod reactive_views;
