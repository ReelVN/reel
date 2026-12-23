//! Transition timing through compiled, accepted CPU frames, without a native surface.
use super::tests::driver::compiled_driver;
use super::*;
use reel_core::{
    budget::{BudgetCategory, BudgetPool, QueueLimits},
    identity::{FrameId, SurfaceEpoch},
};
use reel_engine::{Epoch, Session, SessionId, aside::transitions::TransitionPhase};
use reel_ui::{
    bridge::{NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome},
    core::WidgetId,
    frame::{BuildLimits, FrameBuild, FrameInfo, RenderFrame, StepBudget},
    resources::ResourceSnapshot,
};

fn candidate(
    story: &mut StoryRuntime,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: u64,
    pool: &BudgetPool,
) -> (crate::session::RecordedProjection, RenderFrame) {
    let driver = story.driver_mut().unwrap();
    driver.sync(bridge, root).unwrap();
    let (source, receipt) = driver.record(bridge, root, FrameId(id)).unwrap().unwrap();
    let mut build = FrameBuild::new(
        source,
        ResourceSnapshot::capture(std::iter::empty(), pool).unwrap(),
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [640, 420],
        },
        BuildLimits { max_bytes: 8 << 20 },
        pool,
    )
    .unwrap();
    build
        .set_transitions(receipt.frame_transitions().to_vec())
        .unwrap();
    while !build
        .step(StepBudget {
            max_commands: 64,
            max_units: 8192,
            max_bytes: 64 << 10,
        })
        .unwrap()
        .complete
    {}
    (receipt, build.finish().unwrap())
}

#[test]
fn transition_starts_at_acceptance_after_preparation_and_suspension() {
    let code = r##"fn main() {
        let node=stack(width:64,height:64,background:"#ff0000");
        stage.replace(node);
        stage.transition(target:node,duration:0.3,mask:mask.param("progress"),change:|| {
            node.background="#0000ff";
        });
        await delay(1).run();
    }"##;
    for encoded in [false, true] {
        for suspended in [false, true] {
            let driver = compiled_driver(code, "transition_timing", SessionId(74), encoded);
            let (mut bridge, root) = crate::session::tests::mount(driver.ui());
            let pool = BudgetPool::new(
                BudgetCategory::CpuOutput,
                QueueLimits {
                    max_requests: 128,
                    max_bytes: 64 << 20,
                },
            );
            let mut story = StoryRuntime::new(driver, None);
            // Restored sessions already have this logical offset before host time starts.
            let saved_time_ns = if encoded { 3_000_000_000 } else { 0 };
            story.clock.rebase(0, saved_time_ns);
            let base = if suspended {
                story.suspend(0).unwrap();
                story.resume(10_000_000_000);
                10_000_000_000
            } else {
                0
            };
            let mut id = 0;
            for _ in 0..10_000 {
                story.tick(SliceBudget::default(), || base).unwrap();
                story.driver_mut().unwrap().sync(&mut bridge, root).unwrap();
                let phase = story
                    .driver()
                    .adapter()
                    .transition_views()
                    .next()
                    .map(|view| view.phase());
                if !story.driver().adapter().stage_ready() {
                    continue;
                }
                if phase == Some(TransitionPhase::NewPending) {
                    break;
                }
                if phase == Some(TransitionPhase::OldPending) {
                    id += 1;
                    let (receipt, frame) = candidate(&mut story, &mut bridge, root, id, &pool);
                    assert_eq!(
                        bridge.resolve(PresentationNotice::new(
                            frame.key(),
                            SurfaceEpoch(1),
                            PresentationOutcome::Accepted(frame.frame_id())
                        )),
                        NoticeResult::Accepted
                    );
                    if story.driver().adapter().transition_frame_pending() {
                        assert!(
                            story
                                .driver_mut()
                                .unwrap()
                                .presented(&bridge, &receipt)
                                .is_err()
                        );
                        assert!(story.driver().adapter().transition_frame_pending());
                    }
                    story
                        .presented_frame(&bridge, &receipt, &frame, base)
                        .unwrap();
                    story.wake_input();
                }
            }
            assert_eq!(
                story
                    .driver()
                    .adapter()
                    .transition_views()
                    .next()
                    .unwrap()
                    .phase(),
                TransitionPhase::NewPending
            );
            id += 1;
            let (receipt, frame) = candidate(&mut story, &mut bridge, root, id, &pool);
            let transition = &receipt.frame_transitions()[0];
            assert_eq!(transition.progress, 0.);
            let mask = transition.mask.as_ref().expect("procedural mask");
            assert!(mask.images.is_empty());
            assert_eq!(mask.parameters[0], transition.progress);
            assert_ne!(
                bridge.resolve(PresentationNotice::new(
                    frame.key(),
                    SurfaceEpoch(1),
                    PresentationOutcome::Skipped
                )),
                NoticeResult::Accepted
            );
            story
                .presented_frame(&bridge, &receipt, &frame, base + 100_000_000)
                .unwrap();
            assert_eq!(
                story
                    .driver()
                    .adapter()
                    .transition_views()
                    .next()
                    .unwrap()
                    .phase(),
                TransitionPhase::NewPending,
                "an unaccepted candidate must not start playback"
            );
            id += 1;
            let (receipt, frame) = candidate(&mut story, &mut bridge, root, id, &pool);
            // The renderer spends 180ms preparing/submitting this zero-progress candidate.
            let accepted = base + 180_000_000;
            assert_eq!(
                bridge.resolve(PresentationNotice::new(
                    frame.key(),
                    SurfaceEpoch(1),
                    PresentationOutcome::Accepted(frame.frame_id())
                )),
                NoticeResult::Accepted
            );
            story
                .presented_frame(&bridge, &receipt, &frame, accepted)
                .unwrap();
            story.wake_input();
            assert_eq!(
                story.driver().adapter().logical_time(),
                saved_time_ns as f64 / 1_000_000_000.,
                "acceptance must not advance unrelated activities"
            );
            story.tick(SliceBudget::default(), || base).unwrap();
            assert_eq!(
                story
                    .driver()
                    .adapter()
                    .transition_views()
                    .next()
                    .unwrap()
                    .progress(),
                0.,
                "maintenance at an earlier sample must leave the acceptance anchor intact"
            );
            story
                .presented_frame(&bridge, &receipt, &frame, accepted + 10_000_000)
                .unwrap();
            // Drain the prior clock turn before sampling the acceptance offset.
            // Each deadline-free host call grants only one bounded work slice.
            let sample = accepted + 20_000_000;
            let logical_sample = story.clock.at(sample) as f64 / 1_000_000_000.;
            for _ in 0..1000 {
                story.tick(SliceBudget::default(), || sample).unwrap();
                if story.driver().adapter().logical_time() == logical_sample
                    && story.driver().adapter().stage_ready()
                {
                    break;
                }
            }
            assert_eq!(story.driver().adapter().logical_time(), logical_sample);
            let progress = story
                .driver()
                .adapter()
                .transition_views()
                .next()
                .unwrap()
                .progress();
            assert!(
                (progress - 0.02 / 0.3).abs() < 1e-9,
                "source={encoded}, suspended={suspended}: first progress={progress}, expected 20ms of 300ms"
            );
        }
    }
}

#[test]
fn unaccepted_transition_yields_without_freezing_a_settled_clock() {
    use std::cell::Cell;
    let code = r##"fn main() {
        let timer=clock(interval:0.016);
        let node=stack(width:64,height:64,x:bind(timer.elapsed),background:"#ff0000");
        stage.replace(node);
        stage.transition(target:node,duration:0.6,change:|| { node.background="#0000ff"; });
        await delay(1).run();
    }"##;
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(75), Epoch(1)).unwrap(),
        code,
        "transition_wait",
        1,
        "main",
        "en",
        Default::default(),
    )
    .unwrap();
    let (mut bridge, root) = crate::session::tests::mount(driver.ui());
    let mut story = StoryRuntime::new(driver, None);
    for _ in 0..1000 {
        story.tick(SliceBudget::default(), || 0).unwrap();
        story.driver_mut().unwrap().sync(&mut bridge, root).unwrap();
        if story.driver().transitions_pending()
            && story.script == Script::Parked
            && story.driver().adapter().stage_ready()
        {
            break;
        }
    }
    assert!(story.driver().transitions_pending());
    assert!(story.driver().adapter().stage_ready());
    assert!(story.script == Script::Parked);
    let before = story.clock.sampled_ns();
    // Deliberately withhold every compiled/accepted drawing, as when renderer
    // admission is blocked. Each host call must yield well before its deadline.
    for sample in [32_000_000, 64_000_000, 96_000_000] {
        let now = Cell::new(sample);
        story
            .tick(
                SliceBudget {
                    deadline_ns: Some(sample + 2_000_000),
                    ..Default::default()
                },
                || {
                    let value = now.get();
                    now.set(value + 1000);
                    value
                },
            )
            .unwrap();
        assert!(
            now.get() - sample < 100_000,
            "external wait consumed the VM slice"
        );
        story.driver_mut().unwrap().sync(&mut bridge, root).unwrap();
    }
    assert!(
        story.clock.sampled_ns() > before,
        "independent clock must continue sampling"
    );
    assert!(story.driver().adapter().stage_ready());
    let view = story.driver().adapter().transition_views().next().unwrap();
    assert_eq!(view.phase(), TransitionPhase::OldPending);
    assert_eq!(
        view.progress(),
        0.,
        "only an accepted frame can start the transition"
    );
}
