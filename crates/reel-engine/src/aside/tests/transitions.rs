use super::{
    models::{drive, prepared},
    *,
};
use crate::aside::transitions::{
    TransitionAcceptance, TransitionId, TransitionPhase, TransitionReceipt,
};
use reel_ui::stage::NodeKind;
use std::sync::Arc;

fn retained_picture() -> Arc<reel_ui::frame::RetainedScene> {
    use reel_core::{
        budget::{BudgetCategory, BudgetPool, QueueLimits},
        identity::{FrameId, SurfaceEpoch},
    };
    use reel_ui::{
        app::{GeometryLimits, RenderRoot, RenderRootOptions, WindowSizePolicy},
        bridge::{BridgeLimits, PresentationBridge},
        core::{DefaultProperties, Widget},
        dpi::PhysicalSize,
        frame::{BuildLimits, FrameBuild, FrameInfo, RetainBuild, StepBudget},
        resources::ResourceRegistry,
        widgets::Slider,
    };
    let root = RenderRoot::new(
        Slider::new(0., 1., 0.5).prepare(),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(400, 300),
            scale_factor: 1.,
            default_font: None,
        },
    );
    let mut bridge = PresentationBridge::new(
        root,
        SurfaceEpoch(1),
        BridgeLimits {
            geometry: GeometryLimits { max_bytes: 4 << 20 },
            max_candidates: 4,
            max_bridge_bytes: 64 << 10,
            max_snapshot_bytes: 24 << 20,
        },
    )
    .unwrap();
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 64,
            max_bytes: 64 << 20,
        },
    );
    let limits = BuildLimits {
        max_bytes: 16 << 20,
    };
    let budget = StepBudget {
        max_commands: 64,
        max_units: 8192,
        max_bytes: 64 << 10,
    };
    let source = bridge.record(FrameId(1)).unwrap();
    let resources = ResourceRegistry::new(0, 0)
        .unwrap()
        .freeze(&[], &pool)
        .unwrap();
    let mut build = FrameBuild::new(
        source,
        resources,
        FrameInfo {
            logical_size: [400., 300.],
            physical_size: [400, 300],
        },
        limits,
        &pool,
    )
    .unwrap();
    while !build.step(budget).unwrap().complete {}
    let frame = build.finish().unwrap();
    let mut retain = RetainBuild::new(&frame, None, limits, &pool).unwrap();
    while !retain.step(budget).unwrap().complete {}
    Arc::new(retain.finish().unwrap())
}

fn accept(vm: &mut SessionVm, receipt: TransitionReceipt) -> TransitionAcceptance {
    vm.accept_transition(receipt, vm.logical_time()).unwrap()
}

fn receipts(vm: &SessionVm, phase: TransitionPhase) -> Vec<TransitionReceipt> {
    vm.transition_views()
        .map(|view| {
            assert_eq!(view.phase(), phase);
            if phase == TransitionPhase::FinalPending {
                assert_eq!(view.progress(), 1.);
            }
            view.receipt(vm.presentation_request())
        })
        .collect()
}

fn request_old_drawing(vm: &mut SessionVm) -> TransitionId {
    let view = vm.transition_views().next().unwrap();
    assert_eq!(view.phase(), TransitionPhase::OldPending);
    let receipt = view.receipt(vm.presentation_request());
    let TransitionAcceptance::Retain(id) = accept(vm, receipt) else {
        panic!("accepted old picture must be retained");
    };
    id
}

fn accept_final(vm: &mut SessionVm) {
    let pending = receipts(vm, TransitionPhase::FinalPending);
    assert!(!pending.is_empty());
    for receipt in pending {
        assert_eq!(accept(vm, receipt), TransitionAcceptance::Finished);
    }
}

#[test]
fn skipping_a_transition_finishes_once_after_the_final_frame() {
    let code = r#"fn opening() {
        let state = {calls: 0};
        stage.replace(stack());
        let result = stage.transition(duration: 10, skip: "finish", mask: "mask.png", change: || {
            state.calls += 1;
            stage.replace(text("new drawing"));
            await delay(1).run();
            41
        });
        if result != 41 || state.calls != 1 { throw "transition result"; }
        stage.replace(text("done"));
    }"#;
    let picture = retained_picture();
    for encoded in [false, true] {
        for skip_at in [
            None,
            Some(TransitionPhase::OldPending),
            Some(TransitionPhase::Changing),
            Some(TransitionPhase::NewPending),
            Some(TransitionPhase::Playing),
        ] {
            let (mut session, mut vm) = prepared(code, encoded);
            if skip_at.is_none() {
                session.set_skip_reading(true, true, false);
            }
            drive(&mut vm, &mut session, false);
            let mut logical_time = 0.;
            let request = vm
                .transition_frame_pending()
                .then(|| request_old_drawing(&mut vm));
            let mut superseded = None;
            if let Some(phase) = skip_at {
                if phase != TransitionPhase::OldPending {
                    let request = request.unwrap();
                    assert!(
                        vm.complete_transition_request(request, Ok(picture.clone()))
                            .unwrap()
                    );
                    drive(&mut vm, &mut session, false);
                    if phase != TransitionPhase::Changing {
                        logical_time = 1.;
                        while vm.advance_time(&session, logical_time, 4).unwrap().pending {}
                        drive(&mut vm, &mut session, false);
                    }
                }
                if phase == TransitionPhase::Playing {
                    let view = vm.transition_views().next().unwrap();
                    let receipt = view.receipt(vm.presentation_request());
                    assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Started);
                    logical_time += 0.25;
                    while vm.advance_time(&session, logical_time, 1).unwrap().pending {}
                }
                let current = vm.transition_views().next().unwrap();
                assert_eq!(current.phase(), phase);
                superseded = Some(current.receipt(vm.presentation_request()));
                session.set_skip_reading(true, true, false);
                while vm.advance_time(&session, logical_time, 1).unwrap().pending {}
            } else {
                assert!(request.is_none());
            }

            session.set_skip_reading(false, false, false);
            if let Some(request) = request {
                assert!(
                    !vm.complete_transition_request(request, Ok(picture.clone()))
                        .unwrap()
                );
            }
            drive(&mut vm, &mut session, false);
            while vm
                .advance_time(&session, logical_time.max(1.), 2)
                .unwrap()
                .pending
            {}
            drive(&mut vm, &mut session, false);
            let view = vm.transition_views().next().unwrap();
            assert_eq!(view.phase(), TransitionPhase::FinalPending);
            assert!(view.previous.is_none() && view.mask.is_none());
            let final_receipt = view.receipt(vm.presentation_request());
            if let Some(receipt) = superseded {
                assert_eq!(
                    vm.accept_transition(receipt, vm.logical_time()).unwrap(),
                    TransitionAcceptance::Ignored,
                );
            }
            assert!(
                vm.stage()
                    .nodes()
                    .any(|node| node.kind == NodeKind::Text("new drawing".into()))
            );
            assert!(
                !vm.stage()
                    .nodes()
                    .any(|node| node.kind == NodeKind::Text("done".into()))
            );
            accept_final(&mut vm);
            assert_eq!(
                accept(&mut vm, final_receipt),
                TransitionAcceptance::Ignored
            );
            drive(&mut vm, &mut session, false);
            assert!(
                vm.stage()
                    .nodes()
                    .any(|node| node.kind == NodeKind::Text("done".into()))
            );
        }
    }
}

#[test]
fn transition_leaf_nodes_keep_identity_and_wait_for_both_presentations() {
    for encoded in [false, true] {
        for (make, change, check) in [
            (
                "image(\"old.png\",width:40,height:40)",
                "node.source=\"new.png\"",
                "node.source==\"new.png\"",
            ),
            (
                "text(\"before\")",
                "node.value=\"after\"",
                "node.value==\"after\"",
            ),
        ] {
            let code = format!(
                r#"fn opening() {{
                let node={make};stage.replace(stack(){{node;}});
                let original=node;
                stage.transition(target:node,duration:1,change:||{{{change};}});
                if node!=original || !({check}) {{throw "leaf identity";}}
                narrator("done");
            }}"#
            );
            let (mut session, mut vm) = prepared(&code, encoded);
            drive(&mut vm, &mut session, false);
            assert!(vm.transition_views().next().unwrap().target.is_some());
            let request = request_old_drawing(&mut vm);
            vm.accept_presentation(&session, vm.presentation_request())
                .unwrap();
            vm.complete_transition_request(request, Ok(retained_picture()))
                .unwrap();
            drive(&mut vm, &mut session, false);
            let view = vm.transition_views().next().unwrap();
            assert_eq!(view.phase(), TransitionPhase::NewPending);
            let receipt = view.receipt(vm.presentation_request());
            assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Started);
            vm.advance_time(&session, 1., 64).unwrap();
            accept_final(&mut vm);
            drive(&mut vm, &mut session, false);
            assert!(matches!(session.view().interaction,
                Some(crate::InteractionView::Dialogue(d)) if d.text()=="done"));
        }
    }
}

#[test]
fn transition_zero_duration_waits_for_accepted_frame_returns_identity() {
    for encoded in [false, true] {
        let code = r#"fn opening() {
            let state={calls:0, result:{value:42}};
            stage.replace(stack() { text("before"); });
            let result=stage.transition(duration:0,change:|| {
                state.calls+=1;
                stage.replace(stack() { text("changed"); });
                state.result
            });
            if result!=state.result || state.calls!=1 { throw "change replay or result identity"; }
            stage.replace(text("finished"));
        }"#;
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        assert!(!vm.transition_frame_pending());
        let view = vm.transition_views().next().unwrap();
        assert_eq!(view.phase(), TransitionPhase::FinalPending);
        assert!(view.previous.is_none());
        let receipt = view.receipt(vm.presentation_request());
        assert!(vm.accept_transition(receipt, f64::NAN).is_err());
        accept_final(&mut vm);
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("finished".into()))
        );
    }
}

#[test]
fn elastic_transition_limits_coverage_without_finishing_at_an_overshoot() {
    for encoded in [false, true] {
        for (curve, time, coverage) in [("elastic_out", 0.1, 1.), ("elastic_in", 0.9, 0.)] {
            let code = format!(
                "fn opening() {{ stage.replace(stack()); stage.transition(duration:1,\
                 easing:\"{curve}\",change:|| stage.replace(text(\"new\"))); }}"
            );
            let (mut session, mut vm) = prepared(&code, encoded);
            drive(&mut vm, &mut session, false);
            let request = request_old_drawing(&mut vm);
            vm.complete_transition_request(request, Ok(retained_picture()))
                .unwrap();
            drive(&mut vm, &mut session, false);
            let view = vm.transition_views().next().unwrap();
            let receipt = view.receipt(vm.presentation_request());
            assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Started);
            vm.advance_time(&session, time, 64).unwrap();
            let view = vm.transition_views().next().unwrap();
            assert_eq!(view.progress(), coverage);
            assert_eq!(view.phase(), TransitionPhase::Playing);
            let receipt = view.receipt(vm.presentation_request());
            assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Ignored);
            vm.advance_time(&session, 1., 64).unwrap();
            accept_final(&mut vm);
            drive(&mut vm, &mut session, true);
        }
    }
}

#[test]
fn transition_change_awaits_on_original_main_task() {
    for encoded in [false, true] {
        let code = r#"fn opening() {
            stage.replace(stack());
            let state={calls:0};
            let result=stage.transition(duration:0,change:|| {
                state.calls+=1;
                narrator("inside original task");
                await delay(0.1).run();
                17
            });
            if state.calls!=1 || result!=17 { throw "callback replay"; }
            stage.replace(text("continued"));
        }"#;
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        assert_eq!(
            vm.transition_views().next().unwrap().phase(),
            TransitionPhase::Changing
        );
        let interaction = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(interaction))
                .unwrap();
        }
        drive(&mut vm, &mut session, false);
        while vm.advance_time(&session, 1., 64).unwrap().pending {}
        drive(&mut vm, &mut session, false);
        accept_final(&mut vm);
        drive(&mut vm, &mut session, true);
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("continued".into()))
        );
    }
}

#[test]
fn transition_owner_retirement_unwinds_inner_scope_and_preserves_business_changes() {
    let code = r#"fn opening() {
        let owner=stack();
        let target=stack();
        stage.replace(column() { owner; target; });
        let ready=completion();
        let state={calls:0, inner:false, caught:false};
        let work=spawn(|| { await ready; owner.remove(); });
        try { stage.transition(target:target,owner:owner,duration:0,change:|| {
            state.calls+=1;
            target.add(text("current stage"));
            scope(body:|s| {
                s.add(target,text("temporary"));
                ready.resolve();
                try { await completion(); } finally { state.inner=true; }
            });
        }); } catch error {
            if error!="TransitionCancelled" { throw error; }
            state.caught=true;
        }
        await work;
        if !state.caught || state.calls!=1 || state.inner { throw "transition cancellation"; }
        target.add(text("outer continued"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        let texts: Vec<_> = vm
            .stage()
            .nodes()
            .filter_map(|node| {
                if let NodeKind::Text(text) = &node.kind {
                    Some(text.plain().as_ref())
                } else {
                    None
                }
            })
            .collect();
        assert!(texts.contains(&"current stage"));
        assert!(texts.contains(&"outer continued"));
        assert!(!texts.contains(&"temporary"));
        assert!(vm.transition_views().next().is_none());
        assert!(vm.scopes.live.is_empty());
    }
}

#[test]
fn transition_overlap_fault_and_independent_subtrees_follow_existing_tasks() {
    let code = r#"fn opening() {
        let a=stack(); let b=stack();
        stage.replace(column() { a; b; });
        let child=a.add(stack());
        let started=completion(); let release=completion();
        let state={rejected:0,calls:0};
        let task=spawn(|| stage.transition(target:a,duration:0,change:|| {
            state.calls+=1;
            started.resolve();
            await release;
            23
        }));
        await started;
        for target in [null,a,child] {
            try { stage.transition(target:target,duration:0,change:|| { state.calls+=100; }); }
            catch error { state.rejected+=1; }
        }
        let second=spawn(|| stage.transition(target:b,duration:0,change:|| { b.add(text("second")); }));
        release.resolve();
        let result=await task;
        if result!=23 { throw "spawn transition result"; }
        await second;
        if state.calls!=1 || state.rejected!=3 { throw "overlap executed change"; }
        stage.replace(text("parallel complete"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        assert_eq!(vm.transition_views().count(), 2);
        accept_final(&mut vm);
        drive(&mut vm, &mut session, true);
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("parallel complete".into()))
        );
        assert!(vm.transition_views().next().is_none());
    }
}

#[test]
fn transition_overlap_respects_independent_popup_layers() {
    let code = r#"fn opening() {
        let body=stack();
        let menu=body.add(popup());
        let nested=menu.add(popup());
        let body_child=body.add(stack());
        let menu_child=menu.add(stack());
        let nested_child=nested.add(stack());
        stage.replace(body);
        let release=completion();
        let tasks=[];
        let state={rejected:0,calls:0};
        for target in [body,menu,nested] {
            let started=completion();
            tasks.append(spawn(|| stage.transition(target:target,duration:0,change:|| {
                state.calls+=1;
                started.resolve();
                await release;
                23
            })));
            await started;
        }
        for target in [null,body,menu,nested,body_child,menu_child,nested_child] {
            try { stage.transition(target:target,duration:0,change:|| { state.calls+=100; }); }
            catch error { state.rejected+=1; }
        }
        release.resolve();
        for task in tasks {
            if await task!=23 { throw "popup transition result"; }
        }
        if state.calls!=3 || state.rejected!=7 { throw "popup transition overlap"; }
        stage.replace(text("popup transitions complete"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        assert_eq!(vm.transition_views().count(), 3);
        accept_final(&mut vm);
        drive(&mut vm, &mut session, true);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| { node.kind == NodeKind::Text("popup transitions complete".into()) })
        );
        assert!(vm.transition_views().next().is_none());
    }
}

#[test]
fn transition_callback_fault_identity_and_task_cancel_release_state() {
    let code = r#"fn opening() {
        stage.replace(stack());
        let original={reason:"original"};
        let mut same=false;
        try { stage.transition(duration:0,change:|| { throw original; }); }
        catch error { same=error==original; }
        if !same { throw "fault replaced"; }
        let ready=completion();
        let state={cleanup:false};
        let work=spawn(|| stage.transition(duration:0,change:|| {
            ready.resolve();
            try { await completion(); } finally { state.cleanup=true; }
        }));
        await ready; work.cancel();
        let mut cancelled=false;
        try { await work; } catch error { cancelled=true; }
        if !cancelled || state.cleanup { throw "task cancel"; }
        stage.replace(text("cancelled"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(vm.scheduler.callbacks().is_empty());
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("cancelled".into()))
        );
    }
}

#[test]
fn transition_retains_before_change_starts_after_zero_frame_and_runs_playback() {
    let code = r#"fn opening() {
        let state={calls:0};
        stage.replace(stack());
        let result=stage.transition(duration:1,easing:"quad_in",change:|| {
            state.calls+=1;
            stage.replace(stack() { text("new side"); });
            91
        });
        if result!=91 || state.calls!=1 { throw "change replay"; }
        stage.replace(text("finished"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        let fence = vm.presentation_request();
        assert!(fence > 0);
        let old = vm.transition_views().next().unwrap();
        let older = old.receipt(fence - 1);
        let other_candidate = old.receipt(fence);
        assert_eq!(
            vm.accept_transition(older, vm.logical_time()).unwrap(),
            TransitionAcceptance::Ignored,
        );
        assert!(vm.transition_frame_pending());
        let request = request_old_drawing(&mut vm);
        assert!(!vm.transition_frame_pending());
        assert_eq!(
            vm.accept_transition(other_candidate, vm.logical_time())
                .unwrap(),
            TransitionAcceptance::Ignored,
        );
        assert!(
            !vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("new side".into()))
        );
        let picture = retained_picture();
        vm.accept_presentation(&session, fence).unwrap();
        assert!(
            vm.complete_transition_request(request, Ok(picture.clone()))
                .unwrap()
        );
        assert!(
            !vm.complete_transition_request(request, Err("late delivery".into()))
                .unwrap()
        );
        drive(&mut vm, &mut session, false);
        let view = vm.transition_views().next().unwrap();
        assert_eq!(view.phase(), TransitionPhase::NewPending);
        assert!(std::ptr::eq(view.previous.unwrap(), picture.as_ref()));
        let next = view.receipt(vm.presentation_request());
        vm.advance_time(&session, 4., 64).unwrap();
        assert_eq!(vm.transition_views().next().unwrap().progress(), 0.);
        assert_eq!(
            accept(&mut vm, other_candidate),
            TransitionAcceptance::Ignored
        );
        assert_eq!(accept(&mut vm, next), TransitionAcceptance::Started);
        vm.advance_time(&session, 4.5, 64).unwrap();
        assert_eq!(vm.transition_views().next().unwrap().progress(), 0.25);
        vm.advance_time(&session, 5., 64).unwrap();
        drive(&mut vm, &mut session, false);
        assert!(
            !vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("finished".into()))
        );
        accept_final(&mut vm);
        drive(&mut vm, &mut session, true);
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("finished".into()))
        );
        assert!(vm.transition_views().next().is_none());
    }
}

#[test]
fn transition_retention_failure_and_prechange_cancel_do_not_run_callback() {
    for encoded in [false, true] {
        let code = r#"fn opening() {
            stage.replace(stack());
            let state={calls:0,caught:false};
            try { stage.transition(change:|| { state.calls+=1; }); }
            catch error { state.caught=true; }
            if state.calls!=0 || !state.caught { throw "failed retention executed change"; }
            stage.replace(text("failure handled"));
        }"#;
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        let request = request_old_drawing(&mut vm);
        assert!(
            vm.complete_transition_request(request, Err("retention budget".into()))
                .unwrap()
        );
        assert!(
            !vm.complete_transition_request(request, Err("duplicate".into()))
                .unwrap()
        );
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("failure handled".into()))
        );

        let code = r#"fn opening() {
            stage.replace(stack());
            let state={calls:0};
            let work=spawn(|| stage.transition(change:|| { state.calls+=1; }));
            await delay(0.01).run();
            work.cancel();
            try { await work; } catch error {}
            if state.calls!=0 { throw "cancelled retention executed change"; }
            stage.replace(text("cancelled before change"));
        }"#;
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        let request = request_old_drawing(&mut vm);
        vm.advance_time(&session, 1., 64).unwrap();
        drive(&mut vm, &mut session, true);
        assert!(!vm.transition_request_pending(request).unwrap());
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("cancelled before change".into()))
        );
    }
}

#[test]
fn transition_target_retirement_cancels_callback_and_keeps_outer_task() {
    let code = r#"fn opening() {
        let target=stack();
        let root=column() { target; };
        stage.replace(root);
        let ready=completion();
        let state={changed:false,caught:false,inner:false};
        let remover=spawn(|| { await ready; target.remove(); });
        try { stage.transition(target:target,duration:0,change:|| {
            state.changed=true;
            ready.resolve();
            try { await completion(); } catch error { state.inner=true; }
        }); } catch error {
            if error!="TransitionCancelled" { throw error; }
            state.caught=true;
        }
        await remover;
        if !state.changed || !state.caught || state.inner { throw "target cancellation"; }
        root.add(text("outer task survived"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("outer task survived".into()))
        );
    }
}

#[test]
fn transition_rejects_unmounted_and_cursor_targets_before_change() {
    let code = r#"fn opening() {
        let leaf=text("leaf");
        let pointer_child=stack();
        let pointer=cursor() { pointer_child; };
        stage.replace(column() { leaf; pointer; });
        let detached=stack();
        let state={calls:0,errors:0};
        for target in [detached,pointer,pointer_child] {
            try { stage.transition(target:target,duration:0,change:|| { state.calls+=1; }); }
            catch error { state.errors+=1; }
        }
        if state.calls!=0 || state.errors!=3 { throw "invalid transition target"; }
        stage.replace(text("targets validated"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("targets validated".into()))
        );
    }
}

#[test]
fn transition_parallel_clock_maintenance_respects_work_and_publication_barriers() {
    let code = r#"fn opening() {
        let root=column(); stage.replace(root);
        let work=[];
        let mut i=0;
        while i<130 {
            let target=root.add(stack());
            work.append(spawn(|| stage.transition(target:target,duration:1,change:|| {})));
            i+=1;
        }
        for task in work { await task; }
        stage.replace(text("all complete"));
    }"#;
    let (mut session, mut vm) = prepared(code, true);
    drive(&mut vm, &mut session, false);
    let picture = retained_picture();
    let old = receipts(&vm, TransitionPhase::OldPending);
    assert_eq!(old.len(), 130);
    for receipt in old {
        let TransitionAcceptance::Retain(id) = accept(&mut vm, receipt) else {
            panic!("each old picture needs one copy");
        };
        vm.complete_transition_request(id, Ok(picture.clone()))
            .unwrap();
    }
    drive(&mut vm, &mut session, false);
    for receipt in receipts(&vm, TransitionPhase::NewPending) {
        assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Started);
    }
    let progress = vm.advance_time(&session, 0.5, 1).unwrap();
    assert!(progress.work <= 1);
    assert!(progress.pending);
    assert!(!vm.stage_ready());
    let mut work = progress.work;
    for _ in 0..200 {
        let progress = vm.advance_time(&session, 0.5, 1).unwrap();
        assert!(progress.work <= 1);
        work += progress.work;
        if !progress.pending {
            break;
        }
    }
    assert_eq!(work, 130);
    assert!(vm.stage_ready());
    assert!(vm.transition_views().all(|view| view.progress() == 0.5));
    while vm.advance_time(&session, 1., 17).unwrap().pending {}
    accept_final(&mut vm);
    drive(&mut vm, &mut session, true);
    assert!(vm.transition_views().next().is_none());
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == NodeKind::Text("all complete".into()))
    );
}

#[test]
fn transition_rejects_tiled_mask_before_change_or_retention() {
    let code = r#"fn opening() {
        stage.replace(stack());
        let state={calls:0,errors:0};
        for source in ["large.reel-image", ""] {
            try { stage.transition(mask:source,change:|| { state.calls+=1; }); }
            catch error { state.errors+=1; }
            try { stage.transition(mask:mask.alpha(source),change:|| { state.calls+=1; }); }
            catch error { state.errors+=1; }
        }
        if state.calls!=0 || state.errors!=4 { throw "invalid transition mask"; }
        stage.replace(text("masks validated"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        assert!(!vm.transition_frame_pending());
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("masks validated".into()))
        );
    }
}

#[test]
fn transition_finished_continuation_returns_after_its_target_is_retired() {
    let code = r#"fn opening() {
        let root=column(); let target=root.add(stack()); stage.replace(root);
        let state={changes:0,result:{value:42}};
        let result=stage.transition(target:target,duration:0.1,change:|| {
            state.changes+=1; state.result
        });
        if result!=state.result || state.changes!=1 { throw "completed change replay"; }
        root.add(text("returned after retirement"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        let request = request_old_drawing(&mut vm);
        let picture = retained_picture();
        vm.complete_transition_request(request, Ok(picture))
            .unwrap();
        drive(&mut vm, &mut session, false);
        let view = vm.transition_views().next().unwrap();
        let target_id = view.target.unwrap();
        let receipt = view.receipt(vm.presentation_request());
        assert_eq!(accept(&mut vm, receipt), TransitionAcceptance::Started);
        while vm.advance_time(&session, 0.1, 64).unwrap().pending {}
        accept_final(&mut vm);
        // This is the same retirement path as a node.remove host call from
        // another task, before the completed transition's native return runs.
        let target = vm.stage.value(vm.vm.heap(), target_id).unwrap();
        vm.stage.remove_node(vm.vm.heap_mut(), target).unwrap();
        assert!(vm.transition_views().next().is_none());
        drive(&mut vm, &mut session, true);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("returned after retirement".into()))
        );
    }
}

#[test]
fn transition_retired_target_drains_cancellation() {
    let code = r#"fn opening() {
        let root=column(); let target=root.add(stack()); stage.replace(root);
        let state={changes:0,caught:false};
        try { stage.transition(target:target,duration:0,change:|| {
            state.changes+=1; await completion();
        }); } catch error {
            if error!="TransitionCancelled" { throw error; }
            state.caught=true;
        }
        if state.changes!=1 || !state.caught { throw "lost target cancellation"; }
        root.add(text("target cancelled"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, false);
        let view = vm.transition_views().next().unwrap();
        assert_eq!(view.phase(), TransitionPhase::Changing);
        let target = vm.stage.value(vm.vm.heap(), view.target.unwrap()).unwrap();
        vm.stage.remove_node(vm.vm.heap_mut(), target).unwrap();
        drive(&mut vm, &mut session, true);
        drive(&mut vm, &mut session, true);
        assert!(vm.transition_views().next().is_none());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("target cancelled".into()))
        );
    }
}

#[test]
fn transition_lifetimes_are_rechecked_after_retirement_and_not_vm_reentry() {
    let (mut session, mut vm) = prepared(
        r#"fn opening() {
        let node=stack(); stage.replace(node);
        stage.transition(target:node, duration:1, change:||{});
    }"#,
        false,
    );
    drive(&mut vm, &mut session, false);
    assert!(vm.transition_views().next().is_some());
    vm.maintain_transitions(&mut session).unwrap();
    let before = vm.transitions.lifetime_checks.get();
    for _ in 0..4096 {
        assert!(!vm.transitions_pending());
        vm.maintain_transitions(&mut session).unwrap();
    }
    assert_eq!(vm.transitions.lifetime_checks.get(), before);
    println!(
        "transition_lifetimes reentries=4096 owner_checks={}",
        vm.transitions.lifetime_checks.get() - before
    );
    let target = vm.stage().root().unwrap();
    let value = vm.stage.value(vm.vm.heap(), target).unwrap();
    vm.stage.remove_node(vm.vm.heap_mut(), value).unwrap();
    assert!(vm.transitions_pending());
    vm.maintain_transitions(&mut session).unwrap();
    assert!(vm.transition_views().next().is_none());
}
