use super::*;

fn panel(vm: &Session) -> &reel_ui::stage::StageNode {
    vm.stage()
        .nodes()
        .find(|node| node.kind == NodeKind::Text("covered".into()))
        .unwrap()
}

#[test]
fn scope_override_layers_preserve_latest_base_derive_and_null() {
    let code = r#"fn opening() {
        let data=model({x:3,width:80,alpha:0.8});
        let panel=text("covered",x:derive(|| data.x*2),width:bind(data.width),opacity:0.9);
        stage.replace(stack() { panel; });
        scope(body: |s| {
            let lower=s.override(panel,{x:10,width:null,opacity:0.4});
            data.x=7; data.width=90;
            narrator("outer");
            if panel.x!=14 || panel.width!=90 || lower.x!=10 { throw "base access"; }
            scope(body: |inner| {
                let upper=inner.override(panel,{x:20,opacity:0.7});
                lower.x=15;
                narrator("inner");
                lower.remove();
                upper.opacity=derive(|| data.alpha);
                data.alpha=0.6;
                narrator("lower removed");
            });
            narrator("latest base");
        });
        narrator("closed");
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, false);
    for (x, width, alpha) in [
        (10., None, 0.4),
        (20., None, 0.7),
        (20., Some(90.), 0.6),
        (14., Some(90.), 0.9),
        (14., Some(90.), 0.9),
    ] {
        let props = &panel(&vm).props;
        assert_eq!((props.x, props.width, props.opacity), (x, width, alpha));
        let props = &panel(&vm).props;
        assert_eq!((props.x, props.width, props.opacity), (x, width, alpha));
        models::advance_dialogue(&mut vm);
    }
    assert!(vm.fg.scopes.live.is_empty());
}

#[test]
fn scope_override_independent_and_hidden_animations_continue_during_scope() {
    let code = r#"fn opening() {
        let panel=text("covered",x:0); stage.replace(panel);
        let base=tween(panel,x:100,duration:10).run();
        scope(body: |s| {
            let lower=s.override(panel,{x:200});
            let hidden=tween(lower,x:300,duration:10).run(owner: s);
            let upper=s.override(panel,{x:400});
            let top=tween(upper,x:500,duration:10).run(owner: s);
            narrator("moving");
            if panel.x!=50 || lower.x!=250 || upper.x!=450 { throw "independent writers"; }
            upper.remove();
            try { await top; } catch error {}
            narrator("hidden continued");
            lower.remove();
            try { await hidden; } catch error {}
        });
        narrator("base continued");
        base.finish(); if await base!="Completed" || panel.x!=100 { throw "base animation"; }
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, false);
    super::super::activities::advance_clock(&mut vm, 2., 1);
    vm.sync_stage().unwrap();
    assert_eq!(panel(&vm).props.x, 420.);
    // The activity clock remains at two seconds.
    super::super::activities::advance_clock(&mut vm, 5., 1);
    vm.sync_stage().unwrap();
    assert_eq!(panel(&vm).props.x, 450.);
    models::advance_dialogue(&mut vm);
    assert_eq!(panel(&vm).props.x, 250.);
    models::advance_dialogue(&mut vm);
    assert_eq!(panel(&vm).props.x, 50.);
    models::advance_dialogue(&mut vm);
    assert_eq!(panel(&vm).props.x, 100.);
}

#[test]
fn scope_override_cancellation_uses_existing_storage_and_idle_cost_ignores_layer_count() {
    for layers in [0, 1, 256] {
        let code = format!(
            r#"fn opening() {{
            let data=model({{x:2}}); let panel=text("covered",x:derive(|| data.x*2)); stage.replace(panel);
            scope(body: |s| {{
                let mut i=0;
                while i<{layers} {{ s.override(panel,{{x:bind(data.x),width:null}}); i+=1; }}
                narrator("retire layers");
            }});
        }}"#
        );
        let mut vm = prepared(&code);
        drive(&mut vm, false);
        let before = vm.vm.heap().stats();
        let revision = vm.stage().revision();
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            vm.sync_stage().unwrap();
        }
        let elapsed = started.elapsed();
        assert_eq!(
            vm.vm.heap().stats().chunk_allocations,
            before.chunk_allocations
        );
        assert_eq!(vm.stage().revision(), revision);
        eprintln!(
            "override layers={layers}; 1000 idle projections={elapsed:?}; VM charged bytes={}; new VM chunks=0",
            before.charged_bytes
        );
        reveal_and_advance(&mut vm.reading);
        let (before, after) = measure_scope_return(&mut vm);
        assert_eq!(after, before, "override cleanup allocated");
        drive(&mut vm, false);
        assert_eq!(panel(&vm).props.x, 4.);
    }
}
