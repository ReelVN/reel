//! Fixed image properties add no temporary allocations to transform projection.
#[path = "support/allocations.rs"]
mod allocations;

use allocations::drive;
use reel_engine::{
    Epoch, Session, SessionId,
    aside::{NativeBudget, SessionVm, VmLimits, source},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, time::Instant};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn moving_images_reuse_fixed_property_storage() {
    for (count, constructor) in [
        (1, "image(\"scene.png\")"),
        (
            1,
            "image(\"scene.png\", sampling: \"nearest\", alpha_layout: \"top_bottom\")",
        ),
        (16, "image(\"scene.png\")"),
    ] {
        let mut session = Session::new(SessionId(1), Epoch(1)).unwrap();
        let script = format!(
            r#"fn opening() {{
            let root = stack();
            for i in 0..{count} {{
                let panel = {constructor};
                root.add(panel);
                tween(panel, x: 100, duration: 100).run();
            }}
            stage.replace(root);
            narrator("measure");
        }}"#
        );
        let story = source::compile_story(&script, "image_projection", 1, "opening").unwrap();
        let entries = [story.initializer, story.entry];
        let mut vm = SessionVm::load_story(&session, story, VmLimits::default()).unwrap();
        for entry in entries {
            vm.start(&session, entry).unwrap();
            drive(&mut vm, &mut session, NativeBudget::RetryMinimum(64));
        }
        sample(&mut vm, &session, 1.);
        let before = vm.vm().heap().stats();
        let region = Region::new(GLOBAL);
        let started = Instant::now();
        for frame in 1..=1200 {
            sample(&mut vm, &session, 1. + f64::from(frame) / 60.);
        }
        let elapsed = started.elapsed();
        let allocations = region.change();
        let stage = vm.stage();
        let panels = &stage.node(stage.root().unwrap()).unwrap().children;
        assert_eq!(panels.len(), count);
        for id in panels {
            assert_eq!(stage.node(*id).unwrap().props.x, 21.);
        }
        assert_eq!(
            vm.vm().heap().stats().chunk_allocations,
            before.chunk_allocations
        );
        let cost = (
            allocations.allocations,
            allocations.reallocations,
            allocations.bytes_allocated,
        );
        assert_eq!(
            cost,
            (0, 0, 0),
            "moving {count} × {constructor} allocated: {allocations:?}"
        );
        println!(
            "projection count={count} constructor={constructor} frames=1200 elapsed_us={} allocations={} reallocations={} bytes={}",
            elapsed.as_micros(),
            cost.0,
            cost.1,
            cost.2
        );
    }
}

fn sample(vm: &mut SessionVm, session: &Session, time: f64) {
    while vm.advance_time(session, time, 64).unwrap().pending {}
    vm.sync_stage(session).unwrap();
}
