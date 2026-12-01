use super::*;

#[test]
fn capture_included_source_asb_defaults_and_writes() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening() {
            let child = stack(capture_included: false);
            stage.replace(stack() { child });
            narrator("excluded");
            child.capture_included = true;
            narrator("included");
        }"#,
            encoded,
        );
        models::drive(&mut vm, &mut session, false);
        let root = vm.stage().root().unwrap();
        let child = vm.stage().node(root).unwrap().children[0];
        assert!(vm.stage().node(root).unwrap().props.capture_included);
        assert!(!vm.stage().node(child).unwrap().props.capture_included);
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        models::drive(&mut vm, &mut session, false);
        assert!(vm.stage().node(child).unwrap().props.capture_included);
    }
}
