use super::*;
use crate::aside::tests::scene_driver;
use crate::{
    Epoch, SessionId,
    aside::{VmLimits, source},
};

fn source_code(version: &str) -> String {
    format!(
        r#"
    use std::resume::{{state,root,flow,point}};
    class World {{ let mut score:int=0; }}
    class CurrentView {{
        let node:any; let callback:any;
        fn init(self,node,callback) {{self.node=node;self.callback=callback;}}
        fn version(self) {{"{version}"}}
        fn line(self, text:string) {{ flow("line"); point("say"); narrator(text); }}
        fn story(self,w:World) {{
            flow("opening");w.score+=100;
            let alias=self;
            point("first");narrator("First row");
            w.score+=1;
            point("second");self.line("{version} second row");
            if boots!=1||w.score!=108 {{throw "bootstrap or prefix replayed";}}
            if self!=alias||self.version()!="{version}"||self.callback()!="{version} current callback" {{throw "current context lost";}}
            w.score+=2;w.score
        }}
    }}
    state(World,"world"); root(start,"story");
    let mut boots=0;
    fn default_world() {{ let w=model(World());w.score=7;w }}
    fn start(w:World=default_world()) {{
        boots+=1;
        reading(|| {{
            let d=game.dialogue();
            let page=stack(){{text(derive(||d.text));text("{version} current view");}};
            let view=CurrentView(page,||"{version} current callback");
            stage.replace(page);
            run_flow(outer,w,context:view)
        }})
    }}
    fn outer(w:World,view:CurrentView) {{
        flow("outer"); let mut score:int=0;
        point("opening");let result=view.story(w);
        score=result;
        if view.version()!="{version}" {{throw "parent context lost";}} score
    }}
    "#
    )
}
fn fresh(code: &str, epoch: u64) -> (Session, SessionVm) {
    fresh_with_limits(code, epoch, VmLimits::default())
}

fn fresh_with_limits(code: &str, epoch: u64, limits: VmLimits) -> (Session, SessionVm) {
    let story = source::compile_story(code, "load", epoch, "start").unwrap();
    let initializer = story.initializer;
    let session = Session::new(SessionId(915), Epoch(epoch)).unwrap();
    let mut vm = SessionVm::load_story(&session, story, limits).unwrap();
    vm.start(&session, initializer).unwrap();
    (session, vm)
}
fn reach_wait(vm: &mut SessionVm, session: &mut Session) {
    for _ in 0..50_000 {
        match vm
            .step(
                session,
                SessionBudget::RetryMinimum(SliceBudget::default()),
                || 0,
            )
            .unwrap()
        {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(session, ticket, "en", NativeBudget::RetryMinimum(64))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Waiting(_)) | SessionStep::Idle => return,
            SessionStep::Vm(RunOutcome::Fault(_)) => panic!("fixture fault"),
            _ => (),
        }
    }
    panic!("fixture never waited");
}

fn start_root(vm: &mut SessionVm, session: &mut Session) {
    loop {
        if let SessionStep::Vm(RunOutcome::Returned(_)) = vm
            .step(
                session,
                SessionBudget::RetryMinimum(SliceBudget::default()),
                || 0,
            )
            .unwrap()
        {
            vm.discard_delivery(session).unwrap();
            break;
        }
    }
    vm.start_root(session, None).unwrap();
}

#[test]
fn restored_clock_resumed_before_adoption_settles_future_rounds() {
    use crate::aside::data::CaptureReferences;

    for (saved_paused, root_paused, advance_bootstrap) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (true, true, true),
        (false, false, false),
    ] {
        let code = r#"
        use std::resume::{state,root,flow,point};
        class World { let mut timer:Clock|null=null; }
        state(World,"clock-world");root(start,"clock-root");
        fn start(world:World=model(World())) {
            if world.timer==null { world.timer=clock(interval:0.125); }
            else { ROOT_CONTROL }
            run_flow(story,world);
        }
        fn story(world:World) {
            flow("clock-story");point("prefix");narrator("Before capture.");
            PAUSE_BEFORE_CAPTURE
            point("line");narrator("A generic clock checkpoint.");
            world.timer.stop();
            point("stopped");narrator("The restored clock stopped.");
        }
    "#;
        let code = code.replace(
            "PAUSE_BEFORE_CAPTURE",
            if saved_paused {
                "world.timer.pause();"
            } else {
                ""
            },
        );
        let code = code.replace(
            "ROOT_CONTROL",
            if root_paused {
                "world.timer.pause();"
            } else {
                "world.timer.resume();"
            },
        );
        let (mut session, mut old) = fresh(&code, 1);
        start_root(&mut old, &mut session);
        reach_wait(&mut old, &mut session);
        for _ in 0..100 {
            if !old.advance_time(&session, 0.3, 64).unwrap().pending {
                break;
            }
        }
        assert!(!old.activities_pending());
        scene_driver::advance_twice_and_sync(&mut old, &mut session);
        reach_wait(&mut old, &mut session);
        let mut capture = old.capture_checkpoint_begin(&session).unwrap();
        while !capture
            .step(&mut old, &session, NativeBudget::RetryMinimum(64), 64)
            .unwrap()
        {}
        let checkpoint = capture.finish(&mut old).unwrap();
        let mut bytes = Vec::new();
        checkpoint.record().write_to(&mut bytes).unwrap();
        let record = CheckpointRecord::decode(&bytes).unwrap();
        drop((checkpoint, old, session));

        let (mut session, mut current) = fresh(&code, 2);
        let mut load = CheckpointLoad::new(record, &current).unwrap();
        let mut bootstrap_control_reached = false;
        let mut complete = false;
        for _ in 0..100_000 {
            if matches!(
                load.phase,
                Phase::Restored {
                    step: RestoreStep::Frames(_),
                    ..
                }
            ) && !bootstrap_control_reached
            {
                // Current Root has resumed the restored clock. Let its ordinary
                // native producer advance before the candidate is finally adopted.
                if advance_bootstrap {
                    for _ in 0..100 {
                        if !current.advance_time(&session, 0.25, 64).unwrap().pending {
                            break;
                        }
                    }
                    assert!(!current.activities_pending());
                }
                bootstrap_control_reached = true;
            }
            if load
                .step(
                    &mut current,
                    &mut session,
                    "en",
                    NativeBudget::RetryMinimum(1),
                    64,
                    SliceBudget::default(),
                    || 0,
                )
                .unwrap()
            {
                complete = true;
                break;
            }
        }
        assert!(complete && bootstrap_control_reached);
        let world = current.flow_root_state().unwrap().unwrap();
        let heap = current.vm.heap();
        let timer = (0..heap.instance_field_count(world).unwrap())
            .find_map(|index| {
                let field = heap.instance_field(world, index).unwrap();
                (field.name == "timer").then(|| heap.cell_read(field.cell).unwrap())
            })
            .unwrap();
        let references = crate::aside::stage::resources::SceneCapture {
            stage: &current.stage,
            activities: &current.activities,
            media: &current.media.capture_logical(current.vm.heap()).unwrap(),
            default_owner: aside_vm::Value::NULL,
            reading: Default::default(),
        };
        let reference = references.capture(heap, timer).unwrap().unwrap();
        let state = (0..reference.fields).find_map(|index| {
            let (name, value) = references
                .capture_field(heap, timer, &reference, index)
                .unwrap();
            (name == "state").then(|| value.as_int().unwrap())
        });
        assert_eq!(
            state,
            Some(i64::from(root_paused)),
            "Root paused={root_paused} must override saved_paused={saved_paused}"
        );
        for _ in 0..100 {
            if !current.advance_time(&session, 0.75, 64).unwrap().pending {
                break;
            }
        }
        assert!(
            !current.activities_pending(),
            "resumed and adopted clock must not retain a stale due event"
        );
        scene_driver::advance_twice_and_sync(&mut current, &mut session);
        reach_wait(&mut current, &mut session);
        assert!(
            !current.continuous_time_pending(),
            "stopping the only clock must release every scheduling contribution"
        );
    }
}

#[test]
fn movable_load_restores_old_reading_then_runs_current_suffix_without_replaying_prefix() {
    let (mut session, mut vm) = fresh(&source_code("A"), 1);
    start_root(&mut vm, &mut session);
    reach_wait(&mut vm, &mut session);
    scene_driver::advance_twice_and_sync(&mut vm, &mut session);
    reach_wait(&mut vm, &mut session);
    let old_wait = vm.scheduler.interaction().unwrap().wait;
    let history = session.view().history.len();
    session
        .reveal_more(
            session.root_owner(),
            session.view().interaction.unwrap().id(),
            3,
        )
        .unwrap();
    vm.sync_reading(&session).unwrap();
    let mut capture = vm.capture_checkpoint_begin(&session).unwrap();
    assert!(
        (0..100_000).any(|_| capture
            .step(&mut vm, &session, NativeBudget::RetryMinimum(0), 1)
            .unwrap()),
        "checkpoint capture stalled at its minimum grant"
    );
    let captured = capture.finish(&mut vm).unwrap();
    assert!(
        captured.record().bindings()[0]
            .iter()
            .all(|binding| binding.key().0 != "score")
    );
    assert_eq!(
        captured
            .record()
            .bindings()
            .iter()
            .flatten()
            .filter(|binding| matches!(
                binding,
                crate::aside::checkpoint::CheckpointBinding::CurrentContext(_)
            ))
            .count(),
        3
    );
    let mut encoded = Vec::new();
    captured.record().write_to(&mut encoded).unwrap();
    let record = CheckpointRecord::decode(&encoded).unwrap();
    drop((captured, vm, session));

    // Current Root now builds a scrollbar, whose creation needs one
    // indivisible grant before run_flow and the reading proof can proceed.
    let current = source_code("B").replace(
        "let page=stack(){",
        "let viewport=scroll();let page=stack(){viewport;scrollbar(viewport);",
    );
    let (mut session, mut vm) = fresh(&current, 2);
    let mut load = CheckpointLoad::new(record.clone(), &vm).unwrap();
    let (mut other_session, mut other) = fresh(&current, 2);
    assert!(matches!(
        load.step(
            &mut other,
            &mut other_session,
            "en",
            NativeBudget::Exact(1),
            1,
            SliceBudget::default(),
            || 0
        ),
        Err(CheckpointError::Contract(
            "checkpoint load belongs to another candidate"
        ))
    ));
    let mut other_load = CheckpointLoad::new(record, &other).unwrap();
    for (load, candidate, target, policy) in [
        (
            &mut other_load,
            &mut other,
            &mut other_session,
            NativeBudget::RetryMinimum(0),
        ),
        (&mut load, &mut vm, &mut session, NativeBudget::Exact(1)),
    ] {
        let mut step = |load: &mut CheckpointLoad, budget, deadline_ns| {
            load.step(
                candidate,
                target,
                "en",
                budget,
                1,
                SliceBudget {
                    instructions: 1,
                    work: 1,
                    allocation_bytes: 0,
                    deadline_ns,
                },
                || 0,
            )
            .unwrap()
        };
        let mut grant = policy;
        let mut complete = false;
        for turn in 0..100_000 {
            // A turn that reaches the deadline before its first VM operation
            // must preserve the frame builder's last work and allocation quote.
            let deadline = (turn % 2 == 1).then_some(0);
            if step(load, grant, deadline) {
                complete = true;
                break;
            }
            if matches!(policy, NativeBudget::Exact(_)) {
                let required = load.required_work();
                if required > 1 {
                    assert!(!step(load, NativeBudget::Exact(0), None));
                    assert_eq!(load.required_work(), required);
                }
                grant = NativeBudget::Exact(required);
            }
        }
        assert!(complete, "load exceeded bounded turns with {policy:?}");
        assert_eq!(load.required_work(), 1);
    }
    assert_ne!(vm.scheduler.interaction().unwrap().wait, old_wait);
    assert_eq!(session.view().history.len(), history);
    let crate::InteractionView::Dialogue(dialogue) = session.view().interaction.unwrap() else {
        panic!("expected dialogue")
    };
    assert_eq!(
        dialogue.lines()[0].content.fallback.as_ref(),
        "A second row"
    );
    assert_eq!(dialogue.lines()[0].revealed_count, 3);
    scene_driver::advance_twice_and_sync(&mut vm, &mut session);
    for _ in 0..50_000 {
        match vm
            .step(
                &mut session,
                SessionBudget::RetryMinimum(SliceBudget::default()),
                || 0,
            )
            .unwrap()
        {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(&mut session, ticket, "en", NativeBudget::RetryMinimum(64))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Returned(delivery)) => {
                assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(110));
                return;
            }
            SessionStep::Vm(RunOutcome::Fault(_)) => panic!("current suffix failed"),
            _ => (),
        }
    }
    panic!("current suffix never returned");
}

#[test]
fn a_saved_dialogue_cannot_reconnect_to_a_different_wait_at_the_same_point() {
    let code = r#"
        use std::resume::{state,root,flow,point};
        use reel::types::Completion;
        class World { let score:int=0; }
        state(World,"world");root(start,"story");
        fn start(w:World=model(World())) { run_flow(story,w,context:completion()); }
        fn story(w:World,cue:Completion) {
            flow("story");
            point("line");
            READING_WAIT
        }
    "#;
    let old = code.replace(
        "READING_WAIT",
        "narrator(\"Saved dialogue\"); if !cue.pending { throw \"unexpected completion\"; }",
    );
    let (mut session, mut vm) = fresh(&old, 1);
    start_root(&mut vm, &mut session);
    reach_wait(&mut vm, &mut session);
    let mut capture = vm.capture_checkpoint_begin(&session).unwrap();
    while !capture
        .step(&mut vm, &session, NativeBudget::RetryMinimum(256), 256)
        .unwrap()
    {}
    let captured = capture.finish(&mut vm).unwrap();

    let current = code.replace("READING_WAIT", "await cue;");
    let (mut candidate_session, mut candidate) = fresh(&current, 2);
    let mut load = CheckpointLoad::new(captured.record().clone(), &candidate).unwrap();
    let failure = (0..1_024)
        .find_map(|_| {
            load.step(
                &mut candidate,
                &mut candidate_session,
                "en",
                NativeBudget::RetryMinimum(256),
                256,
                SliceBudget::default(),
                || 0,
            )
            .err()
        })
        .expect("the incompatible wait must terminate the restore");
    assert!(failure.to_string().contains("saved reading interaction"));
}

#[test]
fn unanswered_frame_waits_fail_at_the_await_site_only_during_root_setup() {
    let source = r#"
        use std::resume::{state,root,flow,point};
        use reel::types::Presentation;
        class World { let score:int=0; }
        state(World,"world");root(start,"story");
        fn start(w:World=model(World())) {
            let page=button("Target",focusable:true);
            stage.replace(page);
            run_flow(story,w,context:stage.presented());
        }
        fn story(w:World,frame:Presentation) {
            flow("story");point("frame");await frame;
        }
    "#;
    let (mut session, mut live) = fresh(source, 1);
    start_root(&mut live, &mut session);
    reach_wait(&mut live, &mut session);
    let mut capture = live.capture_checkpoint_begin(&session).unwrap();
    while !capture
        .step(&mut live, &session, NativeBudget::RetryMinimum(256), 256)
        .unwrap()
    {}
    let captured = capture.finish(&mut live).unwrap();

    for operation in [
        "stage.presented()",
        "stage.capture()",
        "stage.focus(page)",
        "stage.focus(null)",
    ] {
        let code = source.replace(
            "run_flow(story",
            &format!("let request={operation};await request;run_flow(story"),
        );
        let (mut session, mut candidate) = fresh(&code, 2);
        let mut load = CheckpointLoad::new(captured.record().clone(), &candidate).unwrap();
        let failure =
            scene_driver::drive_checkpoint_load(&mut load, &mut candidate, &mut session, 50_000)
                .expect_err(operation);
        assert!(
            matches!(failure, CheckpointError::Contract(_)),
            "{operation}: {failure}"
        );
        let delivery = candidate.scheduler.delivery().expect(operation);
        let fault = candidate
            .vm
            .delivery_fault(delivery)
            .unwrap()
            .expect(operation);
        assert_eq!(
            fault.kind,
            aside_vm::executor::FaultKind::Thrown,
            "{operation}"
        );
        let span = fault.location.source.expect(operation);
        assert_eq!(
            &code[span.start as usize..span.end as usize],
            "await request",
            "{operation}"
        );
        assert!(!candidate.requests.captures.active(), "{operation}");
        assert!(candidate.scheduler.ticket().is_none(), "{operation}");
    }

    let (mut session, mut candidate) = fresh(source, 2);
    let mut load = CheckpointLoad::new(captured.record().clone(), &candidate).unwrap();
    assert!(
        scene_driver::drive_checkpoint_load(&mut load, &mut candidate, &mut session, 50_000)
            .unwrap()
    );
    let wait = candidate
        .scheduler
        .main_wait()
        .expect("restored presentation must still wait for its frame");
    assert!(candidate.vm.wait_is_pending(wait));
}

#[test]
fn load_returns_a_terminal_error_when_collection_cannot_free_enough_objects() {
    let (mut live_session, mut live) = fresh(&source_code("A"), 1);
    start_root(&mut live, &mut live_session);
    reach_wait(&mut live, &mut live_session);
    let mut capture = live.capture_checkpoint_begin(&live_session).unwrap();
    while !capture
        .step(
            &mut live,
            &live_session,
            NativeBudget::RetryMinimum(256),
            256,
        )
        .unwrap()
    {}
    let captured = capture.finish(&mut live).unwrap();

    let current = format!("let retained_for_restore = [1, 2];\n{}", source_code("B"));
    let (_, probe) = fresh(&current, 2);
    let initial_objects = probe.vm.heap().stats().live_objects;
    let mut limits = VmLimits::default();
    limits.heap.max_objects = initial_objects;
    let (mut candidate_session, mut candidate) = fresh_with_limits(&current, 2, limits);
    let mut load = CheckpointLoad::new(captured.record().clone(), &candidate).unwrap();
    let mut requested_minimum = false;
    let error = (0..1_024)
        .find_map(|_| {
            let retry = !requested_minimum
                && candidate.vm.heap().stats().collections > 0
                && candidate.vm.heap().phase() == GcPhase::Idle;
            let mut budget = SliceBudget::default();
            if retry {
                budget.work = 0;
            }
            let result = load.step(
                &mut candidate,
                &mut candidate_session,
                "en",
                NativeBudget::RetryMinimum(256),
                256,
                budget,
                || 0,
            );
            if retry {
                let usage = candidate.vm.last_slice_usage().1;
                assert!(!usage.consumed_budget());
                assert!(usage.required_work > 0);
                requested_minimum = true;
            }
            result.err()
        })
        .expect("the blocked candidate must terminate");
    let CheckpointError::ResourceBlocked(blocked) = error else {
        panic!("unexpected restore error: {error}");
    };
    assert!(requested_minimum);
    assert!(!blocked.progressed);
    assert_eq!(
        blocked.resource,
        aside_vm::executor::BlockedResource::HeapObjects
    );
    assert_eq!(candidate.vm.heap().stats().collections, 1);
    assert!(live_session.view().interaction.is_some());
}
