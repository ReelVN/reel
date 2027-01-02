use super::*;
use reel_ui::stage::{NodeKind, particles::ParticleNode};

fn batch(vm: &Session) -> ParticleNode {
    vm.stage()
        .nodes()
        .find_map(|n| match &n.kind {
            NodeKind::Particles(batch) => Some(batch.clone()),
            _ => None,
        })
        .unwrap()
}
#[test]
fn paused_particle_owner_retires_without_advancing_time() {
    let code = r#"fn opening() {
        let old=stack();old.remove();
        let p=particles("spark.png");stage.replace(p);
        let owner=stack();
        let flight=emit(p,owner:owner);flight.pause();
        narrator("save");
        owner.remove();
        let mut cancelled=false;
        try {await flight;} catch error {cancelled=true;}
        if !cancelled {throw "vm owner survived";}
        narrator("cancelled");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    assert!(!vm.activities_need_time());
    models::advance_dialogue(&mut vm);
    assert!(matches!(vm.reading.view().interaction,
            Some(crate::InteractionView::Dialogue(d)) if d.text()=="cancelled"));
    assert!(!vm.fg.particles.has_active());
    assert_eq!(batch(&vm).samples().count(), 0);
}

#[test]
fn particles_clock_slices_storage_and_tween_coexist_without_particle_objects() {
    let code = r#"fn opening() {
        let root = stack(); stage.replace(root);
        for i in [0,1,2,3,4,5,6,7,8,9] {
            let snow = root.add(particles("snow.png", seed: i));
            emit(snow, burst:0, rate:10000, lifetime:2);
        }
        tween(root, x: 10, duration: 2000000).run();
        narrator("running");
    }"#;
    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    activities::advance_clock(&mut vm, 1., 1);
    let before = vm.vm.heap().stats();
    let config = batch(&vm).batches;
    let started = std::time::Instant::now();
    for step in 1..=120 {
        activities::advance_clock(&mut vm, 1. + f64::from(step) / 60., 1);
    }
    assert_eq!(
        vm.vm.heap().stats().chunk_allocations,
        before.chunk_allocations
    );
    assert_eq!(config, batch(&vm).batches);
    assert_eq!(vm.stage().nodes().count(), 11);
    assert_eq!(batch(&vm).samples().count(), 20_000);
    let progress = activities::advance_clock(&mut vm, 1_000_000., 32);
    assert!(
        progress.work < 100,
        "skip expired births directly: {progress:?}"
    );
    eprintln!(
        "10 emitters x 20,000 live sprites, 120 ticks: {:?}; zero VM chunks; 11 stage nodes",
        started.elapsed()
    );
}

#[test]
fn particle_scope_and_owner_cancel_only_their_batches() {
    let code = r#"fn opening() {
        let p=particles("spark.png", seed:42); stage.replace(p);
        let owner=stack();
        let a=emit(p,burst:2,lifetime:1,owner:owner);
        let b=emit(p,burst:3,lifetime:1,owner:p);
        scope(body: || { emit(p,burst:7,lifetime:1); });
        owner.remove();
        let mut cancelled=false;
        try { await a; } catch e { cancelled=true; }
        if !cancelled { throw "owner survived"; }
        narrator("survivor");
        b.finish();
        if await b != "Completed" || await b != "Completed" { throw "terminal"; }
        stage.replace(text("done"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    assert_eq!(batch(&vm).samples().count(), 3);
    assert_eq!(batch(&vm).batches.len(), 1);
    models::advance_dialogue(&mut vm);
    collect(&mut vm);
    assert!(!vm.fg.particles.has_active());
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("done".into()))
    );
}

#[test]
fn particles_keep_overlap_pause_and_next_seed() {
    let code = r#"fn opening() {
        let p=particles("spark.png", seed:42,width:100,height:30); stage.replace(p);
        let a=emit(p,burst:80,lifetime:1,lifetime_spread:0.5,size_end:0);
        let b=emit(p,burst:3,rate:10,duration:0.5,lifetime:2,velocity_x:100);
        b.pause();
        narrator("save");
        p.width=300;
        emit(p,burst:11,lifetime:1,lifetime_spread:0.2,x:-2.5,y:12);
        narrator("third");
        a.stop(); b.resume();
        if await b != "Completed" { throw "vm terminal"; }
        stage.replace(text("done"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    let partial = vm.advance_time(0.2, 1).unwrap();
    assert!(partial.pending);
    activities::advance_clock(&mut vm, 0.2, 1);
    let v = &mut vm;
    activities::advance_clock(v, 0.5, 1);
    models::advance_dialogue(v);
    assert_eq!(batch(v).batches.len(), 3);
    assert_eq!(batch(v).batches[2].sequence, 3);
    assert_eq!(batch(v).batches[2].frame.extent, [300., 30.]);
    assert_eq!(batch(v).batches[2].frame.origin, [-2.5, 12.]);
    let v = &mut vm;
    models::advance_dialogue(v);
    activities::advance_clock(v, 3., 1);
    models::drive(v, false);
    assert!(
        v.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("done".into()))
    );
}
