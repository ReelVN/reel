//! Scheduler maintenance costs use real scoped tasks and clock subscriptions.
use super::{
    models::{drive, prepared},
    *,
};

fn waiting_tasks(count: usize) -> Session {
    let code = format!(
        r#"fn opening() {{
        let timer = clock(interval: 1);
        for i in 0..{count} {{
            spawn(|| scope(body: |s| {{ timer.next(); }}));
        }}
        await completion();
    }}"#
    );
    let mut vm = prepared(&code);
    drive(&mut vm, false);
    assert_eq!(vm.fg.scheduler.callbacks().len(), count);
    assert_eq!(vm.fg.scopes.live.len(), count);
    vm
}

fn settle_once(vm: &mut Session) {
    assert!(matches!(
        vm.run_slice(
            &mut None,
            SessionBudget::Exact(SliceBudget::default()),
            || 0,
        )
        .unwrap(),
        SessionStep::Vm(RunOutcome::Waiting(_))
    ));
}

#[test]
fn restart_halts_ordinary_and_derived_execution_until_host_replacement() {
    let mut vm = prepared(
        r#"fn opening() { game.start(next); throw "ran old story"; }
           fn next() { 42 }"#,
    );
    drive(&mut vm, false);
    assert!(vm.start_requested().is_some());
    assert!(!vm.exit_requested());
    assert!(!vm.main_task_runnable());
    assert!(!vm.has_runnable_tasks());
}

#[test]
fn owner_revocation_cancels_a_cached_blocked_task_without_advancing_time() {
    let mut vm = waiting_tasks(2);
    settle_once(&mut vm);
    let before = vm.fg.activities.time();
    let owner = vm.fg.scheduler.callbacks()[0].owner;
    vm.reading.revoke_owner(owner).unwrap();
    drive(&mut vm, false);
    assert_eq!(vm.fg.scheduler.callbacks().len(), 1);
    assert_eq!(vm.fg.scopes.live.len(), 1);
    assert!(!vm.reading.is_owner_live(owner));
    assert_eq!(vm.fg.activities.time(), before);
}

#[test]
fn cached_waits_remain_live_until_callbacks_resume() {
    let mut vm = waiting_tasks(16);
    settle_once(&mut vm);
    assert!(
        vm.fg.scheduler
            .callbacks()
            .iter()
            .all(|task| vm.vm.wait_is_pending(task.wait().unwrap()))
    );
    collect(&mut vm);
    activities::advance_clock(&mut vm, 1., 1);
    drive(&mut vm, false);
    assert!(vm.fg.scheduler.callbacks().is_empty());
    assert!(vm.fg.scopes.live.is_empty());
}

#[test]
fn scope_host_retirement_invalidates_cached_callbacks_at_the_same_time() {
    let code = r#"fn opening() {
        scope(body: |parent| {
            parent.spawn(|| { await completion(); throw "retired task resumed"; });
            narrator("inside");
        });
        narrator("after");
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, false);
    settle_once(&mut vm);
    let time = vm.fg.activities.time();
    let stage_retirement = vm.fg.stage.retirement_revision;
    let host_retirement = vm.vm.heap().host_retirement_revision();
    let id = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    drive(&mut vm, false);
    assert!(vm.fg.scheduler.callbacks().is_empty());
    assert!(vm.fg.scopes.live.is_empty());
    assert_eq!(vm.fg.activities.time(), time);
    assert_eq!(vm.fg.stage.retirement_revision, stage_retirement);
    assert!(vm.vm.heap().host_retirement_revision() > host_retirement);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(dialogue)) if dialogue.text() == "after")
    );
}
