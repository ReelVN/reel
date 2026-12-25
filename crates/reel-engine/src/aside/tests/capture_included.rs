use super::*;

#[test]
fn capture_included_source_asb_defaults_and_writes() {
    let mut vm = models::prepared(
        r#"fn opening() {
            let child = stack(capture_included: false);
            stage.replace(stack() { child });
            narrator("excluded");
            child.capture_included = true;
            narrator("included");
        }"#,
        false,
    );
    models::drive(&mut vm, false);
    let root = vm.stage().root().unwrap();
    let child = vm.stage().node(root).unwrap().children[0];
    assert!(vm.stage().node(root).unwrap().props.capture_included);
    assert!(!vm.stage().node(child).unwrap().props.capture_included);
    let id = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    models::drive(&mut vm, false);
    assert!(vm.stage().node(child).unwrap().props.capture_included);
}
