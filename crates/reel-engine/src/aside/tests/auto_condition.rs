use super::*;

#[test]
fn auto_condition_binding_replacement_preserves_reading_policy() {
    let code = r#"
        let state = model({playing: true});
        let reading = game.reading();
        fn dynamic(value) {value}
        fn opening() {
            if !reading.auto_ready { throw "default condition"; }
            game.reading().set_auto(true, delay: 2, condition: derive(|| !state.playing));
            let mut errors = 0;
            try { game.reading().set_auto(false, delay: 4, condition: dynamic(5)); } catch e { errors += 1; }
            try { game.reading().set_auto(false, delay: 4, condition: bind(reading.delay)); } catch e { errors += 1; }
            try { reading.auto_ready = true; } catch e { errors += 1; }
            if errors != 3 || !reading.auto || reading.delay != 2 { throw "invalid gate mutated policy"; }
            game.reading().set_auto();
            stage.replace(column() {
                button("toggle", on_click: |e| { state.playing = !state.playing; });
                button("detach", on_click: |e| { game.reading().set_auto(condition: true); });
            });
            narrator("voice line");
        }
    "#;

    let mut vm = models::prepared(code, false);
    models::drive(&mut vm, false);
    assert!(vm.reading.reading().automatic());
    assert!(!vm.reading.reading().auto_ready());
    let revision = vm.reading.reading().revision();
    let click = |vm: &mut Session, label: &str| {
        let id = stage_driver::button(vm, label);
        vm.click(id).unwrap();
        models::drive(vm, false);
    };
    click(&mut vm, "toggle");
    assert!(vm.reading.reading().auto_ready());
    assert_eq!(vm.reading.reading().revision(), revision);
    click(&mut vm, "toggle");
    assert!(!vm.reading.reading().auto_ready());
    click(&mut vm, "detach");
    assert!(vm.reading.reading().auto_ready());
    click(&mut vm, "toggle");
    click(&mut vm, "toggle");
    assert!(
        vm.reading.reading().auto_ready(),
        "old dependency must be detached"
    );
    assert!(vm.reading.reading().automatic());
    assert_eq!(
        vm.reading.reading().delay(),
        std::time::Duration::from_secs(2)
    );
}
