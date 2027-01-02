use super::*;
fn setup(n: usize, upstream: bool) -> Session {
    let declaration = if upstream {
        r#"let ordered=derive(||{
        state.version;
        if !state.reverse { return state.items; }
        let copy=[]; for item in state.items { copy.append(item); } copy.reverse(); copy
    });"#
    } else {
        ""
    };
    let source = if upstream {
        "ordered.value"
    } else {
        "state.items"
    };
    let reverse = if upstream {
        "state.reverse=!state.reverse"
    } else {
        "state.items.reverse()"
    };
    let code = format!(
        r#"
    let mut sources=0; let mut keys=0; let mut builds=0; let mut request=null;
    let state=model({{items:[],status:"idle",frame:"frame idle",reverse:false,version:0}});
    fn position(items,key,align){{
        request=items.scroll_to(key,align:align);state.status="waiting";
        try {{let row=await request; row.opacity=0.75;state.status="done";}} catch error {{state.status="cancelled";}}
    }}
    fn opening(){{
        let mut i=0; while i<{n} {{state.items.append(i);i+=1;}}
        {declaration}
        let items:VirtualListNode=list(||{{sources+=1;{source}}},key:|x|{{keys+=1;x}},virtual:true,build:|row|{{builds+=1;column(height:20+(row.value%3)*20){{button(f"row {{row.value}}");}}}});
        if !(items is VirtualListNode) {{throw "virtual list type";}}
        let viewport=scroll(width:320,height:120){{items}};
        stage.replace(column{{
            viewport;text(value:derive(||state.status));text(value:derive(||state.frame));
            button("presented",on_click:||{{state.frame="frame waiting";await stage.presented(owner:items);state.frame="frame done";}});
            button("jump",on_click:|e|position(items,{n}-20,"center"));
            button("start",on_click:|e|position(items,{n}-20,"start"));
            button("end",on_click:|e|position(items,{n}-20,"end"));
            button("last",on_click:|e|position(items,{n}-1,"end"));
            button("nearest",on_click:|e|position(items,{n}-20,"nearest"));
            button("near",on_click:|e|{{request=items.scroll_to(5,align:"start");}});
            button("cancel",on_click:|e|request.cancel());
            button("reverse",on_click:|e|{{{reverse};}});
            button("unchanged",on_click:|e|{{state.version+=1;}});
            button("remove",on_click:|e|state.items.remove({n}-20));
            button("retire",on_click:|e|items.remove());
            button("position",on_click:|e|{{viewport.scroll_y=0;}});
            button("index",on_click:|e|{{if sources!=1||keys!={n}||builds>70{{throw "jump rebuilt source or intermediate rows";}}}});
        }});
        narrator("ready");
    }}"#
    );
    let mut vm = models::prepared(&code);
    drive(&mut vm);
    for _ in 0..3 {
        feedback(&mut vm, 0., 320., &[]);
    }
    vm
}
pub(super) fn status(vm: &Session, label: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|n| matches!(&n.kind,NodeKind::Text(t) if t.as_ref()==label))
}
fn layout(vm: &mut Session) {
    for _ in 0..8 {
        let (_, scroll) = ids(vm);
        let NodeKind::Scroll { offset, .. } = vm.stage().node(scroll).unwrap().kind else {
            unreachable!()
        };
        feedback(vm, offset.y, 320., &[]);
    }
}
fn accept(vm: &mut Session) {
    vm.accept_presentation(vm.presentation_request()).unwrap();
    drive(vm);
}
#[test]
fn virtual_list_scroll_to_cancels_for_removed_retired_cancelled_and_newer_targets() {
    for action in ["remove", "retire", "cancel", "near", "position"] {
        let mut vm = setup(1000, false);
        click(&mut vm, "jump");
        layout(&mut vm);
        click(&mut vm, action);
        if action == "position" {
            feedback(&mut vm, 0., 320., &[]);
        }
        assert!(status(&vm, "cancelled"), "{action}");
        accept(&mut vm);
        assert!(status(&vm, "cancelled"), "{action}");
    }
}

#[test]
fn far_scroll_preserves_a_virtual_list_index_built_from_model_keys() {
    let code = r#"
        let state=model({items:[],status:"waiting"}); let mut keys=0;
        fn opening() {
            for i in 0..10000 {state.items.append({id:i});}
            let items=list(||state.items,key:|item|{keys+=1;item.id},virtual:true,
                build:|row|column(height:20+(row.value.id%3)*20){text(f"row {row.value.id}")});
            stage.replace(column{
                scroll(width:320,height:120){items};text(value:derive(||state.status));
                button("jump",on_click:||{await items.scroll_to(9980,align:"center");state.status="done";});
                button("check",on_click:||{if keys!=10000{throw "source was reindexed";}});
            });
            narrator("ready");
        }
    "#;
    let mut vm = models::prepared(code);
    drive(&mut vm);
    layout(&mut vm);
    click(&mut vm, "jump");
    for _ in 0..8 {
        layout(&mut vm);
        accept(&mut vm);
        if status(&vm, "done") {
            break;
        }
    }
    assert!(status(&vm, "done"), "far window did not settle");
    click(&mut vm, "check");
    assert!(vm.stage().nodes().count() < 80);
}

#[derive(Clone, Copy, Debug)]
enum Pause {
    Dirty,
    Scheduled,
    Entry,
    Index,
}

fn pause_source_update(vm: &mut Session, action: &str, pause: Pause) {
    let button = stage_driver::button(vm, action);
    vm.click(button).unwrap();
    for _ in 0..100_000 {
        match stage_driver::step_one_instruction(vm) {
            SessionStep::Vm(RunOutcome::HostCall(t)) => {
                let list = native_symbol(vm, t) == "reel::list";
                if list && matches!(pause, Pause::Entry) {
                    return;
                }
                vm.dispatch(&mut None, t, "en", NativeBudget::RetryMinimum(1))
                    .unwrap();
                if list && matches!(pause, Pause::Index) {
                    return;
                }
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => panic!("{:?}", vm.vm.delivery_fault(id)),
            _ => {}
        }
        if matches!(pause, Pause::Dirty) && vm.vm.heap().derived_pending() {
            return;
        }
        if matches!(pause, Pause::Scheduled)
            && vm.fg.scheduler.batch_closed()
            && vm.vm.heap().derived_pending()
        {
            vm.run_slice(
                &mut None,
                SessionBudget::Exact(SliceBudget {
                    instructions: 0,
                    work: 0,
                    deadline_ns: Some(0),
                    ..Default::default()
                }),
                || 0,
            )
            .unwrap();
            assert!(vm.fg.scheduler.derived().is_some());
            assert!(vm.fg.scheduler.ticket().is_none());
            return;
        }
    }
    panic!("source did not reach {pause:?}");
}

#[test]
fn virtual_list_scroll_to_stale_acceptance_during_source_invalidation_and_indexing() {
    for upstream in [false, true] {
        for pause in [Pause::Dirty, Pause::Scheduled, Pause::Entry, Pause::Index] {
            let mut vm = setup(1000, upstream);
            click(&mut vm, "jump");
            layout(&mut vm);
            let old = vm.presentation_request();
            pause_source_update(&mut vm, "reverse", pause);
            vm.accept_presentation(old).unwrap();
            drive(&mut vm);
            assert!(status(&vm, "waiting"), "upstream={upstream}, {pause:?}");
            layout(&mut vm);
            assert!(vm.presentation_request() > old);
            let (list, _) = ids(&vm);
            let NodeKind::VirtualList(view) = &vm.stage().node(list).unwrap().kind else {
                unreachable!()
            };
            assert!(view.rows.iter().any(|r| r.index == 19));
            accept(&mut vm);
            assert!(status(&vm, "done"));
        }
    }
}
