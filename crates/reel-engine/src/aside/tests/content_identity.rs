use super::*;

fn stripped(code: &str) -> Session {
    let mut story = source::compile_story(code, "identity", 7, "opening").unwrap();
    let mut package = story.program.package().clone();
    for function in &mut package.functions {
        function.source_map = bc::CompactSourceMap::default();
    }
    package.sources.clear();
    let limits = bc::Limits::default();
    let bytes = bc::encode(&package, limits).unwrap();
    story.program = bc::verify(bc::decode(&bytes, limits).unwrap(), limits).unwrap();
    models::start(story)
}

#[test]
fn stripped_asb_creates_nodes_without_allocating_source_labels() {
    let code = r#"fn opening() {
        stage.replace(column() { text("one"); text("two"); });
        narrator("ready");
    }"#;
    let mut vm = stripped(code);
    models::drive(&mut vm, false);
    assert_eq!(vm.stage().nodes().count(), 3);
    assert!(
        vm.stage()
            .nodes()
            .all(|node| node.props.appearance_origin.is_none())
    );
    assert_eq!(vm.origins.capacity(), 0);
}

#[test]
fn exact_identity_budget_is_admitted_before_any_publication_or_frame_scan() {
    let code = r#"fn wrapper(depth) {
        if depth==0 {narrator("deep");} else {wrapper(depth-1);}
    } fn opening() {wrapper(16);}"#;
    for prepare in [models::prepared, stripped] {
        let mut vm = prepare(code);
        let RunOutcome::HostCall(ticket) = next(&mut vm) else {
            panic!("narrator")
        };
        let bound = vm.vm.host_call_sites(ticket).unwrap().frame_bound();
        assert!(bound > 16);
        let objects = vm.vm.heap().stats().live_objects;
        let NativeDispatch::BudgetYield {
            work: 0,
            required_work,
        } = vm
            .dispatch(&mut None, ticket, "en", NativeBudget::Exact(0))
            .unwrap()
        else {
            panic!("zero budget must retain ticket")
        };
        assert!(required_work >= bound as u32);
        assert!(vm.reading.view().interaction.is_none());
        assert!(vm.reading.view().history.is_empty());
        assert_eq!(vm.vm.heap().stats().live_objects, objects);
        assert!(vm.vm.host_call_sites(ticket).is_ok());
        assert_eq!(
            vm.dispatch(
                &mut None,
                ticket,
                "en",
                NativeBudget::Exact(required_work - 1)
            )
            .unwrap(),
            NativeDispatch::BudgetYield {
                work: 0,
                required_work
            }
        );
        let NativeDispatch::Published { work, .. } = vm
            .dispatch(&mut None, ticket, "en", NativeBudget::Exact(required_work))
            .unwrap()
        else {
            panic!("exact minimum must publish")
        };
        assert!(work <= required_work && work >= bound as u32);
        assert_eq!(vm.reading.view().history.len(), 1);
        assert!(
            vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(0))
                .is_err()
        );
    }
}
