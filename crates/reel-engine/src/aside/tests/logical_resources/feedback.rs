use super::*;

#[test]
fn feedback_logical_restore_keeps_properties_without_a_pixel_resource_source_asb() {
    let source = SOURCE.replace(
        "s.group=stack()",
        "s.group=stack(feedback_alpha:0.75,feedback_paused:true)",
    );
    for encoded in [false, true] {
        let (_, mut old, _, value) = pending_resource_write(&source, encoded);
        let old_registry = registry(&mut old);
        let document = capture_scene(&mut old, value, &old_registry, Value::NULL);

        let (_, mut current, _, _) = pending_resource_write(SOURCE, encoded);
        let registry = registry(&mut current);
        let (root, loaded) = restore_scene(&mut current, document, &registry);
        let group = field(&current, loaded, "group");
        let id = current.stage.id(current.vm.heap(), group).unwrap();
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!(props.feedback_alpha, 0.75);
        assert!(props.feedback_paused);
        registry.release(current.vm.heap_mut()).unwrap();
        current.vm.heap_mut().release_root(root).unwrap();
    }
}
