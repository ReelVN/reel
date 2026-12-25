use super::*;
use reel_ui::{
    kurbo::{Size, Vec2},
    stage::{NodeEvent, NodeId, NodeKind, NodeScroll, NodeVirtualList, VirtualRowMeasurement},
};
mod scroll_activity;

fn drive(vm: &mut Session) {
    let budget = SessionBudget::Exact(instructions(1000));
    for _ in 0..2_000_000 {
        match vm.run_slice(&mut None, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                dispatch_or_reject(vm, ticket, 32);
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => panic!(
                "virtual list fault: {:?}",
                vm.vm.delivery_fault(id).unwrap()
            ),
            SessionStep::Vm(RunOutcome::ResourceBlocked(e)) => {
                panic!("virtual list blocked: {e:?}")
            }
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() =>
            {
                vm.sync_stage().unwrap();
                return;
            }
            _ => {}
        }
    }
    panic!("virtual list did not settle");
}
fn prepared(n: usize) -> Session {
    prepared_options(n, false)
}
fn prepared_options(n: usize, follow_end: bool) -> Session {
    let code = format!(
        r#"
        let mut builds=0; let mut keys=0; let mut sources=0; let mut next={n};
        let data=model({{items:[]}});
        fn opening() {{
            let mut i=0; while i<{n} {{ data.items.append(i); i+=1; }}
            stage.replace(column() {{
                scroll(width:320,height:120,follow_end:{follow_end}) {{
                    list(|| {{ sources+=1; data.items }},key:|x|{{keys+=1;x}},virtual:true,build:|row|{{
                        builds+=1;
                        column(height:20+(row.value%3)*20) {{ button(f"row {{row.value}}"); }}
                    }});
                }};
                button("check",on_click:|e|{{if keys!={n} || sources!=1 {{throw "scroll rebuilt source index";}}}});
                button("reverse",on_click:|e|data.items.reverse());
                button("remove",on_click:|e|data.items.remove(0));
                button("append",on_click:|e|{{data.items.append(next);next+=1;}});
            }});
            narrator("ready");
        }}
    "#
    );
    let mut vm = models::prepared(&code);
    drive(&mut vm);
    vm
}
fn ids(vm: &Session) -> (NodeId, NodeId) {
    let list = vm
        .stage()
        .nodes()
        .find(|n| n.parent.is_some() && matches!(n.kind, NodeKind::VirtualList(_)))
        .unwrap();
    (list.id, list.parent.unwrap())
}
fn event(vm: &Session, y: f64, width: f64, retained: &[NodeId]) -> NodeVirtualList {
    let (id, scroll) = ids(vm);
    let NodeKind::VirtualList(view) = &vm.stage().node(id).unwrap().kind else {
        unreachable!()
    };
    let offset = match vm.stage().node(scroll).unwrap().kind {
        NodeKind::Scroll { offset, .. } => offset,
        _ => unreachable!(),
    };
    NodeVirtualList {
        node: id,
        scroll,
        revision: view.revision,
        requested: offset,
        offset: Vec2::new(0., y),
        viewport: Size::new(width, 120.),
        scroll_scale: 1.,
        scroll_limit: (view.total_height - 120.).max(0.),
        width,
        visible_start: y,
        visible_end: y + 120.,
        measurements: view
            .rows
            .iter()
            .map(|r| VirtualRowMeasurement {
                node: r.node,
                height: vm.stage().node(r.node).unwrap().props.height.unwrap(),
            })
            .collect(),
        retained: retained.into(),
        navigation: None,
    }
}
fn feedback(vm: &mut Session, y: f64, width: f64, retained: &[NodeId]) {
    let event = event(vm, y, width, retained);
    queue_feedback(vm, event, false);
    drive(vm);
}
fn click(vm: &mut Session, label: &str) {
    let id = stage_driver::button(vm, label);
    vm.click(id).unwrap();
    drive(vm);
}

fn request_feedback(vm: &mut Session, y: f64, retained: &[NodeId]) {
    let event = event(vm, y, 320., retained);
    queue_feedback(vm, event, false);
}
fn queue_feedback(vm: &mut Session, request: NodeVirtualList, input: bool) {
    let NodeKind::VirtualList(view) = &vm.stage().node(request.node).unwrap().kind else {
        unreachable!()
    };
    let scroll = NodeScroll {
        input,
        node: request.scroll,
        requested: request.requested,
        offset: request.offset,
        viewport: request.viewport,
        content: Size::new(request.width, view.total_height),
    };
    vm.interactions(&[NodeEvent::Scroll(scroll), NodeEvent::VirtualList(request)])
        .unwrap();
}
fn next_row_boundary(vm: &mut Session) {
    let nodes = vm.stage().nodes().count();
    let budget = SessionBudget::Exact(instructions(100));
    for _ in 0..100_000 {
        match vm.run_slice(&mut None, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(t)) => {
                vm.dispatch(&mut None, t, "en", NativeBudget::RetryMinimum(32))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("{:?}", vm.vm.delivery_fault(id).unwrap())
            }
            _ => {}
        }
        if vm.scheduler.batch_closed()
            && vm.scheduler.derived().is_none()
            && vm.vm.heap().derived_pending()
            && vm.stage().nodes().count() > nodes
        {
            return;
        }
    }
    panic!("no complete row boundary");
}

#[test]
fn virtual_list_source_reorder_after_row_boundary_cannot_reuse_retired_candidates() {
    let code = r#"fn opening(){
        let values=[];for i in 0..1000 {values.append(i);}
        let viewport=scroll(width:320,height:120);
        let mut reversed=false;
        let rows=list(||{
            let position=viewport.scroll_y;
            if position>15000.5 && !reversed {values.reverse();reversed=true;}
            values
        },key:|x|x,virtual:true,build:|row|column(height:40){button(f"row {row.value}");});
        viewport.add(rows); stage.replace(viewport); narrator("ready");
    }"#;
    let mut vm = models::prepared(code);
    drive(&mut vm);
    for _ in 0..3 {
        feedback(&mut vm, 0., 320., &[]);
    }
    request_feedback(&mut vm, 15_000., &[]);
    next_row_boundary(&mut vm);
    assert!(
        vm.scheduler.derived().is_none(),
        "the first row factory has returned"
    );
    let detached = vm
        .stage()
        .nodes()
        .find(|n| n.parent.is_none() && Some(n.id) != vm.stage().root())
        .expect("a detached row must still be in flight")
        .id;
    // Deliver the source-changing scroll after another factory returns but
    // before its native BUILT continuation requeues Window at the FIFO tail.
    let mut delivered = false;
    let budget = SessionBudget::Exact(instructions(100));
    for _ in 0..100_000 {
        if let SessionStep::Vm(RunOutcome::HostCall(t)) =
            vm.run_slice(&mut None, budget, || 0).unwrap()
        {
            let built =
                t.input == NativeInput::CallbackReturned && native_symbol(&vm, t) == "reel::list";
            if built {
                // Layout feedback still refers to the last published offset.
                // A physical scroll can update the VM while this row is pending.
                let scroll = event(&vm, 15_001., 320., &[]);
                queue_feedback(&mut vm, scroll, true);
            }
            vm.dispatch(&mut None, t, "en", NativeBudget::RetryMinimum(32))
                .unwrap();
            if built {
                delivered = true;
                break;
            }
        }
    }
    assert!(delivered);
    assert!(
        !vm.virtual_feedback_boundary(),
        "scroll dependency queues Source before the candidate can complete"
    );
    drive(&mut vm);
    assert!(
        vm.stage().node(detached).is_none(),
        "source reorder retires the detached row"
    );
    let (list, _) = ids(&vm);
    let NodeKind::VirtualList(view) = &vm.stage().node(list).unwrap().kind else {
        unreachable!()
    };
    for row in view.rows.iter() {
        let child = vm
            .stage()
            .node(row.node)
            .expect("committed child remains live");
        let label = vm.stage().node(child.children[0]).unwrap();
        assert!(
            matches!(&label.kind,NodeKind::Button{label:Some(s),..} if s==&format!("row {}",999-row.index))
        );
    }
}

#[test]
fn virtual_list_failed_factory_restores_outer_capture_and_previous_stage() {
    let code = r#"
        fn opening() {
            let data=model({label:"old"});
            let original=text("kept"); stage.replace(original);
            let mut failed=false;
            try {
                let _ = view(|| scroll(width:320,height:120) {
                    list(|| [1],key:|x|x,virtual:true,build:|row|{let _=text("private");throw "failed";});
                });
            } catch error {failed=true;}
            if !failed {throw "missed failure";}
            original.value=derive(|| data.label);
            data.label="updated";
            narrator("ready");
        }
    "#;
    let mut vm = models::prepared(code);
    drive(&mut vm);
    collect(&mut vm);
    vm.sync_stage().unwrap();
    assert!(!vm.vm.heap().reactive_evaluating());
    assert!(
        vm.stage()
            .nodes()
            .any(|n| matches!(&n.kind,NodeKind::Text(t) if t.as_ref()=="updated"))
    );
    assert!(
        !vm.stage()
            .nodes()
            .any(|n| matches!(&n.kind,NodeKind::Text(t) if t.as_ref()=="private"))
    );
}

#[test]
fn virtual_list_jumps_retires_rows_and_preserves_a_retained_row() {
    let mut vm = prepared(1000);
    for _ in 0..3 {
        feedback(&mut vm, 0., 320., &[]);
    }
    let (list, _) = ids(&vm);
    let NodeKind::VirtualList(view) = &vm.stage().node(list).unwrap().kind else {
        unreachable!()
    };
    let retained = view.rows[0].node;
    let removed = view.rows[1].node;
    feedback(&mut vm, 15_000., 320., &[retained]);
    assert!(vm.stage().node(retained).is_some());
    assert!(vm.stage().node(removed).is_none());
    assert!(vm.stage().nodes().count() < 70);
    feedback(&mut vm, 15_000., 320., &[]);
    assert!(vm.stage().node(retained).is_none());
    feedback(&mut vm, 0., 320., &[]);
    let NodeKind::VirtualList(view) = &vm.stage().node(list).unwrap().kind else {
        unreachable!()
    };
    assert_ne!(view.rows[0].node, retained);
    click(&mut vm, "check");
    collect(&mut vm);
}

#[test]
fn virtual_list_derived_factory_keeps_old_projection_until_ready() {
    let mut vm = prepared(1000);
    for _ in 0..3 {
        feedback(&mut vm, 0., 320., &[]);
    }
    let (list, scroll) = ids(&vm);
    let before = vm.stage().node(list).unwrap().kind.clone();
    let request = event(&vm, 15_000., 320., &[]);
    let NodeKind::VirtualList(view) = &before else {
        unreachable!()
    };
    vm.interactions(&[
        NodeEvent::Scroll(NodeScroll {
            input: false,
            node: scroll,
            requested: request.requested,
            offset: request.offset,
            viewport: request.viewport,
            content: Size::new(320., view.total_height),
        }),
        NodeEvent::VirtualList(request),
    ])
    .unwrap();
    let previous_nodes = vm.stage().nodes().count();
    for _ in 0..10_000 {
        if let SessionStep::Vm(RunOutcome::HostCall(t)) =
            stage_driver::step_one_instruction(&mut vm)
        {
            vm.dispatch(&mut None, t, "en", NativeBudget::RetryMinimum(1))
                .unwrap();
            if vm.stage().nodes().count() > previous_nodes {
                break;
            }
        }
    }
    assert!(vm.scheduler.derived().is_some());
    assert!(vm.vm.heap().reactive_evaluating());
    assert_eq!(vm.stage().node(list).unwrap().kind, before);
    // A newer drag supersedes the one in progress; no FIFO of distant windows.
    feedback(&mut vm, 0., 320., &[]);
    let NodeKind::VirtualList(view) = &vm.stage().node(list).unwrap().kind else {
        unreachable!()
    };
    assert!(view.rows.iter().all(|r| r.index < 20));
    assert!(vm.stage().nodes().count() < 70);
    stage_driver::revoke_and_drain(&mut vm, 8, instructions(1));
    assert!(vm.scheduler.derived().is_none());
    assert!(!vm.vm.heap().reactive_evaluating());
}

mod scroll_to;

mod natural_height;
