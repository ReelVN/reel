//! Compare authored reset segments with explicit starts on the same activity path.
#[path = "support/allocations.rs"]
mod allocations;

use reel_engine::aside::{Step, Progress};
use allocations::drive;
use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{self, Session, VmLimits},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::alloc::System;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn tween_from_steady_samples_and_repeated_activation_cost() {
    for (name, action) in [
        (
            "reset_segment",
            "repeat(sequence(tween(node,x:100,y:200,duration:2),tween(node,x:0,y:0,duration:0)))",
        ),
        (
            "explicit_from",
            "repeat(tween(node,from:{x:0,y:0},x:100,y:200,duration:2))",
        ),
    ] {
        let source = format!(
            "fn opening() {{let node=stack();stage.replace(node);({action}).run();narrator(\"running\");}}"
        );
        let session = Reading::new(SessionId(1), Epoch(1)).unwrap();
        let story = aside::source::compile_story(&source, name, 1, "opening").unwrap();
        let mut vm = Session::open(session, story, VmLimits::default()).unwrap();
        let chunks = vm.vm().heap().stats().chunk_allocations;
        let region = Region::new(GLOBAL);
        drive(&mut vm, &mut None);
        let construction = region.change();
        let build_chunks = vm.vm().heap().stats().chunk_allocations - chunks;
        eprintln!(
            "{name}: construct allocations={} reallocations={} VM_chunks={build_chunks}",
            construction.allocations, construction.reallocations
        );
        for (phase, first, last) in [("steady", 1, 120), ("repeat", 121, 480)] {
            let chunks = vm.vm().heap().stats().chunk_allocations;
            let region = Region::new(GLOBAL);
            let mut work = 0;
            for frame in first..=last {
                loop {
                    let Progress::Time(progress) = vm
                        .step(
                            Step::Time {
                                seconds: f64::from(frame) / 120.,
                                work: 8,
                            },
                            || 0,
                        )
                        .unwrap()
                    else {
                        panic!("expected active time sample")
                    };
                    work += progress.work;
                    if !progress.pending {
                        break;
                    }
                }
            }
            let measured = region.change();
            let chunks = vm.vm().heap().stats().chunk_allocations - chunks;
            eprintln!(
                "{name}: {phase} samples={} allocations={} reallocations={} VM_chunks={chunks} work={work}",
                last - first + 1,
                measured.allocations,
                measured.reallocations
            );
            assert_eq!(chunks, 0);
            if phase == "steady" {
                assert_eq!((measured.allocations, measured.reallocations), (0, 0));
            }
        }
    }
}
