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
        let owner = old.root_owner;
        let adapter =
            stage::resources::SceneCapture::new(&old.stage, &old.activities, old.read_limit);
        let mut capture = TypedCapture::new(old.vm.heap_mut(), owner, value).unwrap();
        while !capture
            .step(old.vm.heap(), &old_registry, &adapter, 1, 1)
            .unwrap()
            .0
        {}
        let (document, charge) = capture.finish(old.vm.heap_mut()).unwrap();
        let mut bytes = Vec::new();
        document.write_to(&mut bytes).unwrap();
        let document = Arc::new(TypedDocument::decode(&bytes).unwrap());
        drop(charge);

        let (_, mut current, _, _) = pending_resource_write(SOURCE, encoded);
        let registry = registry(&mut current);
        let owner = current.root_owner;
        let adapter = stage::resources::SceneRestore::new(
            &mut current.stage,
            &mut current.activities,
            owner,
            current.read_limit,
        );
        let mut restore = TypedRestore::new(current.vm.heap_mut(), owner, document).unwrap();
        while !restore
            .step(current.vm.heap_mut(), &registry, &adapter, 1, 1)
            .unwrap()
        {}
        let root = restore.value_root(current.vm.heap_mut(), owner).unwrap();
        let loaded = current.vm.heap().root_value(root).unwrap();
        restore.release(current.vm.heap_mut()).unwrap();
        let group = field(&current, loaded, "group");
        let id = current.stage.id(current.vm.heap(), group).unwrap();
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!(props.feedback_alpha, 0.75);
        assert!(props.feedback_paused);
        registry.release(current.vm.heap_mut()).unwrap();
        current.vm.heap_mut().release_root(root).unwrap();
    }
}
