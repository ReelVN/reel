use super::*;
use reel_ui::stage::VirtualListView;

fn view(vm: &Session) -> &VirtualListView {
    let NodeKind::VirtualList(view) = &vm.stage().node(ids(vm).0).unwrap().kind else {
        unreachable!()
    };
    view
}
fn offset(vm: &Session) -> f64 {
    let NodeKind::Scroll { offset, .. } = vm.stage().node(ids(vm).1).unwrap().kind else {
        unreachable!()
    };
    offset.y
}
fn gallery(n: usize) -> Session {
    let code = format!(
        r#"
        let mut sources=0;let mut keys=0;let mut builds=0;
        let state=model({{items:[],status:"idle"}});
        fn opening() {{
            for i in 0..{n} {{ state.items.append(model({{id:i,height:if i==0 {{217}} else if i%10==0 {{277}} else {{187}}}})); }}
            let items=list(||{{sources+=1;state.items}},key:|item|{{keys+=1;item.id}},virtual:true,
                build:|row|{{builds+=1;column(height:derive(||row.value.height))}});
            stage.replace(column {{
                scroll(width:1313,height:920){{items}};
                text(value:derive(||state.status));
                button("jump",on_click:||{{state.status="waiting";await items.scroll_to({n}-20,align:"center");state.status="done";}});
                button("grow",on_click:||{{state.items[0].height+=80;}});
                button("replace",on_click:||{{state.items[1]=model({{id:1,height:300}});}});
                button("invalid",on_click:||{{state.items[1].height=0;}});
                button("reverse",on_click:||state.items.reverse());
                button("check",on_click:||{{if sources!=1||keys!={n} {{throw "scroll recomputed size source";}}}});
            }});
            narrator("ready");
        }}
    "#,
    );
    models::prepared(&code)
}
fn frame(vm: &mut Session, y: f64, width: f64) {
    let mut e = event(vm, y, width, &[]);
    e.viewport.height = 920.;
    e.visible_end = y + 920.;
    let scroll = NodeScroll {
        input: false,
        node: e.scroll,
        requested: e.requested,
        offset: e.offset,
        viewport: e.viewport,
        content: Size::new(width, view(vm).total_height),
    };
    vm.interactions(&[NodeEvent::Scroll(scroll), NodeEvent::VirtualList(e)])
        .unwrap();
    drive(vm);
}
fn settle_layout(vm: &mut Session) {
    for _ in 0..4 {
        frame(vm, offset(vm), 1313.);
    }
}

#[test]
fn virtual_list_materializes_a_small_buffer_and_covers_large_viewport_jumps() {
    let mut vm = gallery(1000);
    drive(&mut vm);
    settle_layout(&mut vm);
    for y in [0., 12_345., 50_000.] {
        frame(&mut vm, y, 1313.);
        settle_layout(&mut vm);
        let list = view(&vm);
        let start = offset(&vm);
        let first = list.rows.first().unwrap();
        let last = list.rows.last().unwrap();
        let last_height = vm.stage().node(last.node).unwrap().props.height.unwrap();
        assert!(first.offset <= start, "window omits the viewport start");
        assert!(
            last.offset + last_height >= start + 920.,
            "window omits the viewport end"
        );
        assert!(
            list.rows.len() <= 12,
            "920px viewport built {} natural-height rows",
            list.rows.len()
        );
    }
    click(&mut vm, "jump");
    for _ in 0..8 {
        settle_layout(&mut vm);
        vm.accept_presentation(vm.presentation_request()).unwrap();
        drive(&mut vm);
        if scroll_to::status(&vm, "done") {
            break;
        }
    }
    assert!(scroll_to::status(&vm, "done"));
    click(&mut vm, "check");
}
