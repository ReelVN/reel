use super::{
    models::{drive, prepared},
    *,
};
use reel_ui::{
    kurbo::{Size, Vec2},
    stage::{ControlValue, NodeChange, NodeEvent, NodeKind, NodeScroll},
};

fn ids(vm: &Session) -> (reel_ui::stage::NodeId, reel_ui::stage::NodeId) {
    let bar = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::ScrollBar(_)))
        .unwrap()
        .id;
    let scroll = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Scroll { .. }))
        .unwrap()
        .id;
    (bar, scroll)
}

#[test]
fn scrollbar_reports_invalid_axis_step_and_thumb_size() {
    let mut vm = prepared(
        r#"fn opening() {
            let viewport = scroll();
            let mut rejected = 0;
            try { let _ = scrollbar(viewport, axis: "both"); } catch error {
                if error.details != "scrollbar axis must be vertical or horizontal" { throw; }
                rejected += 1;
            }
            try { let _ = scrollbar(viewport, step: 0); } catch error {
                if error.details != "scrollbar step must be a positive finite number" { throw; }
                rejected += 1;
            }
            try { let _ = scrollbar(viewport, thumb_size: 0); } catch error {
                if error.details != "scrollbar thumb_size must be a positive finite number" { throw; }
                rejected += 1;
            }
            if rejected != 3 { throw "invalid scrollbar configuration accepted"; }
        }"#,
        false,
    );
    drive(&mut vm, true);
}

fn metrics(vm: &mut Session, content: Size, offset: f64) {
    let (_, scroll) = ids(vm);
    let host = vm.stage.value(vm.vm.heap(), scroll).unwrap();
    let previous = stage::number(
        vm.vm.heap(),
        vm.vm
            .heap()
            .host_property(aside_vm::PropertyId {
                host,
                field: stage::scroll::ScrollField::Y.index() as u32,
            })
            .unwrap(),
    )
    .unwrap();
    vm.interactions(&[NodeEvent::Scroll(NodeScroll {
        input: false,
        node: scroll,
        requested: Vec2::new(0., previous),
        offset: Vec2::new(0., offset),
        viewport: Size::new(100., 100.),
        content,
    })])
    .unwrap();
    drive(vm, true);
    vm.sync_stage().unwrap();
}
fn click(vm: &mut Session, label: &str) {
    let id = stage_driver::button(vm, label);
    assert!(vm.click(id).unwrap());
    drive(vm, true);
}
fn value(vm: &Session, scroll: reel_ui::stage::NodeId) -> f64 {
    let host = vm.stage.value(vm.vm.heap(), scroll).unwrap();
    stage::number(
        vm.vm.heap(),
        vm.vm
            .heap()
            .host_property(aside_vm::PropertyId {
                host,
                field: stage::scroll::ScrollField::Y.index() as u32,
            })
            .unwrap(),
    )
    .unwrap()
}
fn slots(vm: &Session, bar: reel_ui::stage::NodeId) -> [aside_vm::Value; 2] {
    let host = vm.stage.value(vm.vm.heap(), bar).unwrap();
    let fields = vm.vm.heap().host_fields(host).unwrap();
    let offset = vm.vm.heap().dict_len(fields).unwrap() - 2;
    [0, 1].map(|index| vm.vm.heap().dict_entry(fields, offset + index).unwrap().1)
}
#[test]
fn native_scrollbar_borrows_viewport_and_preserves_slots_through_gc() {
    let code = r##"fn opening(){
        let position=model({y:0.0});
        let viewport=scroll(width:100,height:100,scroll_y:bind(position.y)){text("content")};
        let bar=scrollbar(viewport,width:35,height:600,thumb_size:52,inset_start:13,inset_end:5,step:90);
        let track=bar.track;let thumb=bar.thumb;
        thumb.add(stack(stretch:"both",background:"#abcdef"));
        stage.replace(column{viewport;bar;
            button("methods",on_click:||{if bar.scroll_to(700)!=400||bar.scroll_by(-75)!=325||position.y!=325{throw "offset methods";}});
            button("identity",on_click:||{if bar.track!=track||bar.thumb!=thumb||bar.viewport!=viewport{throw "slot identity";}});
            button("retire",on_click:||{bar.remove();viewport.scroll_y=25;if position.y!=25{throw "viewport retired";}});
        });
    }"##;

    let mut vm = prepared(code, false);
    drive(&mut vm, true);
    let (bar, scroll) = ids(&vm);
    metrics(&mut vm, Size::new(100., 500.), 0.);
    let NodeKind::ScrollBar(view) = vm.stage().node(bar).unwrap().kind else {
        panic!()
    };
    assert_eq!(
        (view.viewport, view.content, view.thumb_size),
        (100., 500., Some(52.))
    );
    assert_eq!(vm.stage().node(bar).unwrap().children.len(), 2);
    click(&mut vm, "methods");
    assert_eq!(value(&vm, scroll), 325.);
    let parts = slots(&vm, bar).map(|v| vm.stage.id(vm.vm.heap(), v).unwrap());
    collect(&mut vm);
    drive(&mut vm, true);
    assert_eq!(
        slots(&vm, bar).map(|v| vm.stage.id(vm.vm.heap(), v).unwrap()),
        parts
    );
    click(&mut vm, "identity");
    click(&mut vm, "retire");
    assert!(vm.stage().node(bar).is_none());
    assert!(vm.stage().node(scroll).is_some());
    assert_eq!(value(&vm, scroll), 25.);
}
#[test]
fn native_scrollbar_numeric_input_uses_target_property_without_callback_tasks() {
    let mut vm = prepared(
        r#"fn opening(){let viewport=scroll(width:100,height:100){text("content")};let bar=scrollbar(viewport,width:16,height:100);stage.replace(row{viewport;bar;});}"#,
        false,
    );
    drive(&mut vm, true);
    metrics(&mut vm, Size::new(100., 500.), 0.);
    let (bar, scroll) = ids(&vm);
    let NodeKind::ScrollBar(view) = vm.stage().node(bar).unwrap().kind else {
        panic!()
    };
    let tasks = vm.scheduler.callbacks().len();
    assert!(
        vm.change(&NodeChange {
            node: bar,
            value: ControlValue::Number(175.),
            range: view.range(),
        },)
            .unwrap()
    );
    assert_eq!(vm.scheduler.callbacks().len(), tasks);
    assert_eq!(value(&vm, scroll), 175.);
    metrics(&mut vm, Size::new(100., 200.), 100.);
    assert!(
        !vm.change(&NodeChange {
            node: bar,
            value: ControlValue::Number(200.),
            range: view.range(),
        },)
            .unwrap()
    );
    assert_eq!(value(&vm, scroll), 100.);
    let target = vm.stage.value(vm.vm.heap(), scroll).unwrap();
    vm.stage.remove_node(vm.vm.heap_mut(), target).unwrap();
    vm.sync_stage().unwrap();
    let NodeKind::ScrollBar(view) = vm.stage().node(bar).unwrap().kind else {
        panic!()
    };
    assert!(!view.live);
    assert!(view.range().is_none());
}
#[test]
fn scroll_range_properties_follow_accepted_layout_and_enabled_axes() {
    let code = r#"fn opening() {
        let viewport = scroll(width: 100, height: 100) { text("content"); };
        let bar = scrollbar(viewport, visible: derive(|| viewport.max_scroll_y > 0));
        stage.replace(column {
            viewport;
            bar;
            button("bottom", on_click: || {
                if viewport.max_scroll_x != 0 || viewport.max_scroll_y != 400 {
                    throw "vertical scroll range";
                }
                viewport.scroll_y = viewport.max_scroll_y;
            });
            button("horizontal", on_click: || { viewport.axis = "horizontal"; });
            button("right", on_click: || {
                if viewport.max_scroll_x != 50 || viewport.max_scroll_y != 0 {
                    throw "horizontal scroll range";
                }
                viewport.scroll_x = viewport.max_scroll_x;
            });
        });
    }"#;
    let mut vm = prepared(code, false);
    drive(&mut vm, true);
    let (bar, scroll) = ids(&vm);
    assert!(!vm.stage().node(bar).unwrap().props.visible);

    let overflow = Size::new(150., 500.);
    metrics(&mut vm, overflow, 0.);
    assert!(vm.stage().node(bar).unwrap().props.visible);
    click(&mut vm, "bottom");
    assert_eq!(value(&vm, scroll), 400.);

    click(&mut vm, "horizontal");
    vm.sync_stage().unwrap();
    metrics(&mut vm, overflow, 0.);
    assert!(!vm.stage().node(bar).unwrap().props.visible);
    click(&mut vm, "right");
}
#[test]
fn native_scrollbar_source_exposes_readonly_slots_and_common_configuration() {
    for name in ["viewport", "track", "thumb"] {
        assert!(
            source::environment()
                .member("reel::types::ScrollBarNode", name)
                .unwrap()
                .write_type
                .is_none()
        );
        let code = format!(
            "use reel::types::ScrollBarNode;fn change(bar:ScrollBarNode){{bar.{name}=bar.{name};}}"
        );
        assert!(source::compile_module(&code, "bar", "bar.aside", 1).is_err());
    }
    source::compile_module("fn main(){let v=scroll();let bar=scrollbar(v);bar.with(opacity:0.5,visible:false);bar.thumb.add(stack());}","bar","bar.aside",1).unwrap();
}
