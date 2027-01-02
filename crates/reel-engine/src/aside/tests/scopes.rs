use super::{
    models::{drive, prepared},
    *,
};
use crate::aside::scopes::ScopeExit;
use reel_ui::stage::NodeKind;

#[test]
fn scope_nodes_share_mount_admission_and_retire_only_registered_subtrees() {
    let code = r#"
    fn retired(node) {
        try { node.x=1; } catch error { return true; }
        false
    }
    fn opening() {
        let root=stack(); stage.replace(root);
        let permanent=root.add(text("permanent"));
        let holders={outer:null,inner:null,failed:null};
        scope(body: |s| {
            holders.outer=s.add(root,stack(),index:0);
            let ordinary=root.add(text("ordinary add"));
            scope(body: |inner| {
                holders.inner=inner.add(holders.outer,text("nested"));
            });
            if !retired(holders.inner) || retired(holders.outer) { throw "nested ownership"; }
            let mut rejected=0;
            try { s.add(root,permanent); } catch error { rejected+=1; }
            holders.failed=text("failed mount");
            try { s.add(root,holders.failed,index:100); } catch error { rejected+=1; }
            if rejected!=2 { throw "invalid mount succeeded"; }
            root.add(holders.failed);
            root.move(holders.outer,index:3);
            s.add(holders.outer,text("full subtree"));
        });
        if !retired(holders.outer) || retired(permanent) || retired(holders.failed) {
            throw "scope changed ordinary ownership";
        }
        let original={reason:"body error"}; let mut caught=false;
        try { scope(body: |s| {
            holders.outer=s.add(root,text("fault page")); throw original;
        }); } catch error { caught=error==original; }
        if !caught || !retired(holders.outer) { throw "fault cleanup"; }
        scope(body: |s| {
            let page=s.add(root,stack()); s.add(page,text("early removal")); page.remove();
        });
        scope(body: |s| {
            s.add(root,text("old stage")); stage.replace(stack() { text("new stage"); });
        });
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert!(vm.fg.scopes.live.is_empty());
    assert_eq!(vm.stage().nodes().count(), 2);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("new stage".into()))
    );
}

#[track_caller]
fn measure_scope_return(vm: &mut Session) -> (u64, u64) {
    let budget = SessionBudget::Exact(SliceBudget::default());
    for _ in 0..1000 {
        match vm.run_slice(&mut None, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                let closing = native_symbol(vm, ticket) == "reel::scope"
                    && ticket.input == NativeInput::CallbackReturned;
                let before = vm.vm.heap().stats().chunk_allocations;
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                    .unwrap();
                if closing {
                    return (before, vm.vm.heap().stats().chunk_allocations);
                }
            }
            SessionStep::Vm(RunOutcome::BudgetYield(_)) | SessionStep::Progress => {}
            other => panic!("scope did not return: {other:?}"),
        }
    }
    panic!("no scope return in 1000 steps");
}

#[test]
fn scope_nodes_retirement_reuses_parent_edges_without_vm_chunk_allocation() {
    let code = r#"fn opening() {
        let root=stack(); stage.replace(root);
        root.add(text("before"));
        scope(body: |s| {
            let mut i=0;
            while i<256 { s.add(root,stack()); i+=1; }
            root.add(text("after"));
            narrator("retire");
        });
    }"#;
    let mut vm = prepared(code);
    drive(&mut vm, false);
    reveal_and_advance(&mut vm.reading);
    let (before, after) = measure_scope_return(&mut vm);
    assert_eq!(
        after, before,
        "retirement allocated replacement child arrays"
    );
    drive(&mut vm, true);
    let stage = vm.stage();
    let children = &stage.node(stage.root().unwrap()).unwrap().children;
    assert_eq!(children.len(), 2);
    assert_eq!(
        stage.node(children[0]).unwrap().kind,
        NodeKind::Text("before".into())
    );
    assert_eq!(
        stage.node(children[1]).unwrap().kind,
        NodeKind::Text("after".into())
    );
}

#[test]
fn effect_scope_owner_retirement_preserves_outer_catch_and_finally() {
    let code = r#"
    fn opening() {
        let owner = stack(); stage.replace(owner);
        let state = {inner:false, outer:false, caught:0};
        let entered = completion();
        let remover = spawn(|| { await entered; owner.remove(); });
        try {
            scope(owner:owner, body: || {
                scope(body: || {
                    entered.resolve();
                    try { await completion(); }
                    catch error { state.inner = true; }
                    finally { state.inner = true; }
                });
                throw "cancelled body resumed";
            });
        } catch error {
            if error != "ScopeCancelled" { throw "scope cancellation"; }
            state.caught += 1;
        } finally { state.outer = true; }
        await remover;
        if state.inner || !state.outer || state.caught != 1 { throw "region unwind"; }
        stage.replace(text("outer continued"));
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("outer continued".into()))
    );
    assert!(vm.fg.scopes.live.is_empty());
    assert!(vm.fg.scheduler.callbacks().is_empty());
}

#[test]
fn effect_scope_cancels_particles_clock_and_presentation_requests() {
    let code = r#"fn opening() {
        let snow=particles("flake.png"); stage.replace(snow);
        let handles={particles:null,clock:null,presented:null,geometry:null};
        scope(body: || {
            handles.particles=emit(snow,burst:0,rate:10,lifetime:1);
            handles.clock=clock(interval:1);
            handles.presented=stage.presented();
            handles.geometry=stage.geometry(snow);
        });
        let mut cancelled=0;
        for result in [handles.particles,handles.clock,handles.presented,handles.geometry] {
            try { await result; } catch error { cancelled+=1; }
        }
        if cancelled!=4 { throw "scope producer survived"; }
        stage.replace(text("producers cancelled"));
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert!(!vm.fg.particles.has_active());
    assert!(!vm.fg.activities.has_active());
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("producers cancelled".into()))
    );
}

mod finish;
mod offsets;
mod overrides;

#[track_caller]
fn step_to_scope_exit(vm: &mut Session, requested: fn(ScopeExit) -> bool) {
    let pending = |vm: &Session| {
        vm.fg.scopes
            .live
            .iter()
            .filter_map(|scope| scope.exit)
            .any(requested)
    };
    for _ in 0..10_000 {
        if pending(vm) {
            return;
        }
        match stage_driver::step_one_instruction(vm) {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(32))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("before scope exit: {:?}", vm.vm.delivery_fault(id))
            }
            _ => {}
        }
    }
    assert!(
        pending(vm),
        "requested scope exit not reached in 10000 steps"
    );
}

#[test]
fn scope_cancel_self_and_pending_request_preserve_outer_fault_boundary() {
    let code = r#"
    use std::core;
    fn opening() {
        let root=stack();stage.replace(root);
        let state={cancel:null,inner:false,after:false,caught:0,child:null,motion:null};
        try {scope(body:|s| {
            state.cancel=s.cancel;
            state.child=s.spawn(||await completion());
            state.motion=tween(root,x:50,duration:10).run(owner: s);
            scope(body:|| {
                try {
                    state.cancel();state.after=true;
                    await completion();
                } catch error {state.inner=true;}
                finally {state.inner=true;}
            });
            throw "cancelled body continued";
        });} catch error {
            if error!="ScopeCancelled" || core.error_info().code!="Cancelled" {throw "cancel identity";}
            state.caught+=1;
        }
        if state.inner || state.after || state.caught!=1 || state.cancel() {throw "retired cancel or unwind";}
        let mut cancelled=0;
        for work in [state.child,state.motion] {try {await work;}catch error{cancelled+=1;}}
        if cancelled!=2 {throw "owned resources survived";}
        let mut normal=null;scope(body:|s| {normal=s.cancel;});
        if normal() {throw "normal exit cancel";}
        stage.replace(text("cancel complete"));
    }"#;

    for slice_exit_request in [false, true] {
        let mut vm = prepared(code);
        if slice_exit_request {
            step_to_scope_exit(&mut vm, |exit| matches!(exit, ScopeExit::Cancel));
        }
        drive(&mut vm, true);
        assert!(vm.fg.scopes.live.is_empty());
        assert!(vm.fg.scheduler.callbacks().is_empty());
        assert!(!vm.fg.activities.has_active());
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("cancel complete".into()))
        );
    }
}

#[test]
fn scope_and_override_shared_methods_keep_receivers_through_gc_and_retirement() {
    let code = r#"fn opening() {
        let root=stack();stage.replace(root);
        let saved={finish:null,cancel:null,remove:null,node:null};
        let result=scope(body: |s| {
            let add=s.add;let spawn=s.spawn;
            let cover=s.override;let offset=s.offset;
            saved.finish=s.finish;saved.cancel=s.cancel;
            saved.node=add(root,text("owned"));
            if await spawn(||42)!=42 {throw "shared spawn receiver";}
            await delay(0).run(owner: s);
            let tint=cover(saved.node,{opacity:0.4});
            let shift=offset(saved.node,x:7,y:3);
            saved.remove=tint.remove;
            narrator("checkpoint");
            saved.remove();shift.remove();
            if saved.node.opacity!=1 || saved.node.x!=0 {throw "shared layer receiver";}
            saved.finish(saved.node);await completion();
            throw "finished scope resumed";
        });
        if result!=saved.node || saved.finish(null) || saved.cancel() {throw "retired shared scope";}
        saved.remove();
        stage.replace(text("shared complete"));
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    collect(&mut vm);
    let object = vm.current_scope(vm.task().unwrap()).unwrap().unwrap();
    assert_eq!(
        vm.vm
            .heap()
            .dict_len(vm.vm.heap().host_fields(object).unwrap())
            .unwrap(),
        0
    );
    reveal_and_advance(&mut vm.reading);
    drive(&mut vm, true);
    assert!(vm.fg.scopes.live.is_empty());
    assert_eq!(vm.stage().nodes().count(), 1);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("shared complete".into()))
    );
}
