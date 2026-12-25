//! Measure real frame export with two overlapping draws and an isolated allocator.
#[allow(dead_code, reason = "shared real U02 fixtures")]
#[path = "support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared real R01 fixtures")]
#[path = "support/r01_fixture.rs"]
mod r01_fixture;
use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::frame::*;
use reel_ui::{
    imaging::{
        Composite,
        record::{Draw, Geometry, Scene},
    },
    kurbo::{Affine, BezPath, Rect},
    peniko::Color,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, time::Instant};
#[global_allocator]
static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
fn workload(count: usize, payload: usize) -> Scene {
    let mut scene = Scene::new();
    for i in 0..count {
        let shape = if payload == 0 {
            Geometry::Rect(Rect::new(
                (i % 32) as f64 * 10.,
                (i / 32) as f64 * 10.,
                (i % 32) as f64 * 10. + 9.,
                (i / 32) as f64 * 10. + 9.,
            ))
        } else {
            let mut p = BezPath::with_capacity(payload + 1);
            p.move_to((0., 0.));
            for j in 0..payload {
                p.line_to(((j % 400) as f64, (j / 400) as f64));
            }
            Geometry::Path(p)
        };
        scene.draw(Draw::Fill {
            transform: Affine::IDENTITY,
            fill_rule: Default::default(),
            brush: Color::WHITE.into(),
            brush_transform: None,
            shape,
            composite: Composite::default(),
        });
    }
    scene
}

#[test]
fn simultaneous_frames_and_recycled_command_storage() {
    for (count, payload) in [(512, 0), (16, 2048)] {
        let mut bridge = widget_bridge(
            RecordWidget::new(workload(count, payload)),
            Affine::IDENTITY,
        );
        let mut previous = None;
        let mut recycled = None;
        let mut export_ns = Vec::with_capacity(20);
        let mut allocations = 0;
        let mut allocated = 0;
        let mut live_peak = 0;
        let mut paired_bytes = 0;
        let mut reallocations = 0;
        let all = Region::new(ALLOCATOR);
        for id in 1..=22 {
            let source = bridge.record(FrameId(id)).unwrap();
            let region = Region::new(ALLOCATOR);
            let start = Instant::now();
            let frame = build(source, empty_snapshot());
            let elapsed = start.elapsed();
            let stats = region.change();
            let storage = frame.commands().headers().as_ptr();
            let live = all.change();
            live_peak = live_peak.max(live.bytes_allocated - live.bytes_deallocated);
            if let Some(expected) = recycled {
                assert_eq!(storage, expected);
                export_ns.push(elapsed.as_nanos());
                allocations += stats.allocations;
                reallocations += stats.reallocations;
                allocated += stats.bytes_allocated;
            }
            if let Some(prior) = previous.replace(frame) {
                let ptr = prior.commands().headers().as_ptr();
                assert_ne!(storage, ptr);
                paired_bytes = paired_bytes
                    .max(prior.storage_bytes() + previous.as_ref().unwrap().storage_bytes());
                bridge.recycle(prior);
                recycled = Some(ptr);
            }
        }
        let frame = previous.unwrap();
        let capacity = frame.drawing().command_capacity_bytes();
        let headers = frame.commands().len();
        let old_bytes = headers * size_of::<FrameCommand>();
        assert!(capacity < old_bytes);
        assert_eq!(paired_bytes, 2 * frame.storage_bytes());
        export_ns.sort_unstable();
        println!(
            "draws={count} path={payload} ops={headers} header_bytes={} command_capacity={capacity} frame_bytes={} pair_bytes={paired_bytes} peak_live_delta={live_peak} samples=20 export_ns_p50={} export_ns_p95={} allocations={allocations} reallocations={reallocations} allocated_bytes={allocated}",
            size_of::<FrameOpHeader>(),
            frame.storage_bytes(),
            export_ns[9],
            export_ns[18]
        );
    }
}
