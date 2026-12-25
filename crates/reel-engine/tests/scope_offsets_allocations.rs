//! Scope layers reuse their admitted storage during idle projection and motion.
#[path = "support/allocations.rs"]
mod allocations;

use reel_engine::aside::{Step, Progress};
use allocations::drive;
use reel_engine::{
    Epoch, InputAction, Reading, SessionId,
    aside::{self, Session, VmLimits},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, time::Instant};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn scope_offsets_reuse_storage_for_idle_projection_motion_and_removal() {
    let mut baseline = None;
    let mut removal_baseline = None;
    for layers in [0, 1, 64, 256] {
        let mut vm = prepared(&format!(
            r#"fn opening() {{
                let panel=stack(x:10,width:40,height:20);stage.replace(panel);
                tween(panel,x:110,duration:100).run();
                scope(body:|s|{{
                    let mut i=0;
                    while i<{layers} {{
                        let layer=s.offset(panel,x:1,y:-1);
                        tween(layer,x:11,duration:100).run();i+=1;
                    }}
                    narrator("measure");
                }});
                narrator("removed");
            }}"#
        ));
        sample(&mut vm, 1.);
        let revision = vm.stage().revision();
        let heap = vm.vm().heap().stats();
        let region = Region::new(GLOBAL);
        let started = Instant::now();
        for _ in 0..1000 {
            vm.sync_stage().unwrap();
        }
        let idle_time = started.elapsed();
        let idle = region.change();
        assert_eq!(vm.stage().revision(), revision);
        assert_eq!(
            vm.vm().heap().stats().chunk_allocations,
            heap.chunk_allocations
        );
        let region = Region::new(GLOBAL);
        let started = Instant::now();
        for frame in 1..=120 {
            sample(&mut vm, 1. + f64::from(frame) / 60.);
        }
        let motion_time = started.elapsed();
        let motion = region.change();
        assert_eq!(
            vm.vm().heap().stats().chunk_allocations,
            heap.chunk_allocations
        );
        let panel = vm.stage().nodes().next().unwrap();
        assert!((panel.props.x - (13. + f64::from(layers) * 1.3)).abs() < 1e-8);
        assert_eq!(panel.props.y, -f64::from(layers));
        let counts = (
            idle.allocations,
            idle.reallocations,
            motion.allocations,
            motion.reallocations,
        );
        if let Some(baseline) = baseline {
            assert_eq!(
                counts, baseline,
                "layer count added steady-state allocations"
            );
        } else {
            baseline = Some(counts);
        }
        eprintln!(
            "offsets={layers}; idle 1000={idle_time:?}, allocations={} reallocations={}; motion 120={motion_time:?}, allocations={} reallocations={}; VM charged={} peak={} new_chunks=0",
            idle.allocations,
            idle.reallocations,
            motion.allocations,
            motion.reallocations,
            heap.charged_bytes,
            heap.peak_charged_bytes,
        );

        let interaction = vm.reader().view().interaction.unwrap().id();
        for _ in 0..2 {
            vm.step(
                reel_engine::aside::Step::Read {
                    owner: vm.reader().root_owner(),
                    action: InputAction::Advance(interaction),
                },
                || 0,
            )
            .unwrap();
        }
        let region = Region::new(GLOBAL);
        drive(&mut vm, &mut None);
        let removal = region.change();
        let counts = (removal.allocations, removal.reallocations);
        if let Some(baseline) = removal_baseline {
            assert_eq!(counts, baseline, "layer cleanup added allocations");
        } else {
            removal_baseline = Some(counts);
        }
        assert_eq!(
            vm.vm().heap().stats().chunk_allocations,
            heap.chunk_allocations
        );
        assert_eq!(vm.stage().nodes().next().unwrap().props.x, 13.);
    }
}

fn sample(vm: &mut Session, time: f64) {
    while matches!(vm.step(Step::Time {seconds:time,work:4096},||0).unwrap(), Progress::Time(p) if p.pending)
    {
    }
    vm.sync_stage().unwrap();
}

fn prepared(code: &str) -> Session {
    let session = Reading::new(SessionId(1), Epoch(1)).unwrap();
    let story = aside::source::compile_story(code, "offset_allocations", 1, "opening").unwrap();
    let mut vm = Session::open(session, story, VmLimits::default()).unwrap();
    drive(&mut vm, &mut None);
    vm
}
