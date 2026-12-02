use super::*;
use reel_ui::stage::VirtualListView;

fn view(vm: &SessionVm) -> &VirtualListView {
    let NodeKind::VirtualList(view) = &vm.stage().node(ids(vm).0).unwrap().kind else {
        unreachable!()
    };
    view
}
fn offset(vm: &SessionVm) -> f64 {
    let NodeKind::Scroll { offset, .. } = vm.stage().node(ids(vm).1).unwrap().kind else {
        unreachable!()
    };
    offset.y
}
fn gallery(n: usize, encoded: bool) -> (Session, SessionVm) {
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
    models::prepared(&code, encoded)
}
fn frame(vm: &mut SessionVm, session: &mut Session, y: f64, width: f64) {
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
    vm.interactions(
        session,
        &[NodeEvent::Scroll(scroll), NodeEvent::VirtualList(e)],
    )
    .unwrap();
    drive(vm, session);
}
fn settle_layout(vm: &mut SessionVm, session: &mut Session) {
    for _ in 0..4 {
        frame(vm, session, offset(vm), 1313.);
    }
}
fn total(n: usize) -> f64 {
    (0..n)
        .map(|i| {
            if i == 0 {
                217.
            } else if i % 10 == 0 {
                277.
            } else {
                187.
            }
        })
        .sum()
}

#[test]
fn virtual_list_materializes_a_small_buffer_and_covers_large_viewport_jumps() {
    let (mut session, mut vm) = gallery(1000, true);
    drive(&mut vm, &mut session);
    settle_layout(&mut vm, &mut session);
    for y in [0., 12_345., 50_000.] {
        frame(&mut vm, &mut session, y, 1313.);
        settle_layout(&mut vm, &mut session);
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
    click(&mut vm, &mut session, "jump");
    for _ in 0..8 {
        settle_layout(&mut vm, &mut session);
        vm.accept_presentation(&session, vm.presentation_request())
            .unwrap();
        drive(&mut vm, &mut session);
        if scroll_to::status(&vm, "done") {
            break;
        }
    }
    assert!(scroll_to::status(&vm, "done"));
    click(&mut vm, &mut session, "check");
}

#[test]
fn virtual_list_natural_height_keeps_anchor_on_measurement_resize_and_rejects_old_scroll_feedback()
{
    let (mut session, mut vm) = prepared(1000);
    for _ in 0..4 {
        feedback(&mut vm, &mut session, 500., 320., &[]);
    }
    let old_offset = offset(&vm);
    let anchor = *view(&vm)
        .rows
        .iter()
        .rev()
        .find(|r| r.offset <= old_offset)
        .unwrap();
    let within = anchor.offset - old_offset;
    let mut measured = event(&vm, old_offset, 280., &[]);
    for item in std::sync::Arc::make_mut(&mut measured.measurements) {
        item.height += 35.;
    }
    vm.interactions(&mut session, &[NodeEvent::VirtualList(measured.clone())])
        .unwrap();
    drive(&mut vm, &mut session);
    let next = view(&vm)
        .rows
        .iter()
        .find(|r| r.node == anchor.node)
        .unwrap();
    // Fractional height estimates can round when converting the anchor back to viewport coordinates.
    assert!((next.offset - offset(&vm) - within).abs() < 1e-9);
    let scroll = ids(&vm).1;
    let current = offset(&vm);
    vm.interactions(
        &mut session,
        &[NodeEvent::Scroll(NodeScroll {
            input: true,
            node: scroll,
            requested: Vec2::new(0., current),
            offset: Vec2::new(0., 800.),
            viewport: Size::new(280., 120.),
            content: Size::new(280., view(&vm).total_height),
        })],
    )
    .unwrap();
    vm.interactions(&mut session, &[NodeEvent::VirtualList(measured)])
        .unwrap();
    drive(&mut vm, &mut session);
    assert_eq!(
        offset(&vm),
        800.,
        "old measurement cannot move a newer user scroll"
    );
}

#[test]
fn virtual_list_natural_refills_before_unmeasured_rows_enter_and_uses_all_samples() {
    let (mut session, mut vm) = gallery(80, false);
    drive(&mut vm, &mut session);
    let mut samples = std::collections::BTreeMap::new();
    for _ in 0..4 {
        for row in view(&vm).rows.iter() {
            samples.insert(
                row.index,
                vm.stage().node(row.node).unwrap().props.height.unwrap(),
            );
        }
        frame(&mut vm, &mut session, 0., 1313.);
    }
    let initial = view(&vm).total_height;
    assert!(
        (initial - total(80)).abs() < 500.,
        "first-window samples replace the anomalous seed: {initial}"
    );
    let expected = samples.values().sum::<f64>() / samples.len() as f64 * 80.;
    assert!((view(&vm).total_height - expected).abs() < 1e-6);
    let entries = vm.vm.stats().native_entries;
    for step in 0..90 {
        let requested = (offset(&vm) + if step < 45 { 80. } else { -80. }).max(0.);
        for row in view(&vm).rows.iter() {
            samples.insert(
                row.index,
                vm.stage().node(row.node).unwrap().props.height.unwrap(),
            );
        }
        frame(&mut vm, &mut session, requested, 1313.);
        for row in view(&vm).rows.iter() {
            let height = vm.stage().node(row.node).unwrap().props.height.unwrap();
            if row.offset < offset(&vm) + 920. && row.offset + height > offset(&vm) {
                assert!(
                    samples.contains_key(&row.index),
                    "unmeasured row {} entered viewport at step {step}",
                    row.index
                );
            }
        }
        assert!(view(&vm).rows.len() < 22);
    }
    eprintln!(
        "natural buffer 90 small scrolls: {} native entries, {} measured rows",
        vm.vm.stats().native_entries - entries,
        samples.len()
    );
    click(&mut vm, &mut session, "check");
    // Replace an existing sample's height, then invalidate all old-width
    // samples. Each new mean is computed from exactly the measured rows.
    frame(&mut vm, &mut session, 0., 1313.);
    settle_layout(&mut vm, &mut session);
    click(&mut vm, &mut session, "grow");
    let mut resized = event(&vm, offset(&vm), 1000., &[]);
    resized.viewport.height = 920.;
    resized.visible_end = resized.visible_start + 920.;
    let mean = resized.measurements.iter().map(|m| m.height).sum::<f64>()
        / resized.measurements.len() as f64;
    vm.interactions(&mut session, &[NodeEvent::VirtualList(resized)])
        .unwrap();
    drive(&mut vm, &mut session);
    assert!((view(&vm).total_height - 80. * mean).abs() < 1e-6);
}
