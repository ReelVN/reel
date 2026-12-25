//! Transition timing through compiled, accepted CPU frames, without a native surface.
use super::*;
use reel_core::{
    identity::{FrameId, SurfaceEpoch},
};
use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{VmLimits, transitions::TransitionPhase},
};
use reel_ui::{
    bridge::{NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome},
    core::WidgetId,
    frame::{FrameInfo, RenderFrame},
    resources::ResourceSnapshot,
};

fn candidate(
    story: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: u64,
) -> (crate::session::RecordedProjection, RenderFrame) {
    let driver = story;
    driver.sync(bridge, root).unwrap();
    let (source, receipt) = driver.record(bridge, root, FrameId(id)).unwrap().unwrap();
    let frame = source
        .compile(
            ResourceSnapshot::capture(std::iter::empty()).unwrap(),
            FrameInfo {
                logical_size: [640., 420.],
                physical_size: [640, 420],
            },
            receipt.frame_transitions(),
        )
        .unwrap();
    (receipt, frame)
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
    // Restored sessions can have a logical offset before host time starts.
    for saved_time_ns in [0, 3_000_000_000] {
        for suspended in [false, true] {
            let mut story = Game::from_source(
                Reading::new(SessionId(74), Epoch(1)).unwrap(),
                code,
                "transition_timing",
                1,
                "main",
                "en",
                VmLimits::default(),
            )
            .unwrap();
            let (mut bridge, root) = crate::session::tests::mount(&story);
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
                story.sync(&mut bridge, root).unwrap();
                let phase = story
                    .session
                    .transition_views()
                    .next()
                    .map(|view| view.phase());
                if !story.session.stage_ready() {
                    continue;
                }
                if phase == Some(TransitionPhase::NewPending) {
                    break;
                }
                if phase == Some(TransitionPhase::OldPending) {
                    id += 1;
                    let (receipt, frame) = candidate(&mut story, &mut bridge, root, id);
                    assert_eq!(
                        bridge.resolve(PresentationNotice::new(
                            frame.key(),
                            SurfaceEpoch(1),
                            PresentationOutcome::Accepted(frame.frame_id())
                        )),
                        NoticeResult::Accepted
                    );
                    if story.session.transition_frame_pending() {
                        assert!(story.presented_frame(&bridge, &receipt, None, 0).is_err());
                        assert!(story.session.transition_frame_pending());
                    }
                    story
                        .presented_frame(&bridge, &receipt, Some(&frame), base)
                        .unwrap();
                    story.wake_input();
                }
            }
            assert_eq!(
                story.session.transition_views().next().unwrap().phase(),
                TransitionPhase::NewPending
            );
            id += 1;
            let (receipt, frame) = candidate(&mut story, &mut bridge, root, id);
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
                .presented_frame(&bridge, &receipt, Some(&frame), base + 100_000_000)
                .unwrap();
            assert_eq!(
                story.session.transition_views().next().unwrap().phase(),
                TransitionPhase::NewPending,
                "an unaccepted candidate must not start playback"
            );
            id += 1;
            let (receipt, frame) = candidate(&mut story, &mut bridge, root, id);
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
                .presented_frame(&bridge, &receipt, Some(&frame), accepted)
                .unwrap();
            story.wake_input();
            assert_eq!(
                story.session.logical_time(),
                saved_time_ns as f64 / 1_000_000_000.,
                "acceptance must not advance unrelated activities"
            );
            story.tick(SliceBudget::default(), || base).unwrap();
            assert_eq!(
                story.session.transition_views().next().unwrap().progress(),
                0.,
                "maintenance at an earlier sample must leave the acceptance anchor intact"
            );
            story
                .presented_frame(&bridge, &receipt, Some(&frame), accepted + 10_000_000)
                .unwrap();
            // Drain the prior clock turn before sampling the acceptance offset.
            // Each deadline-free host call grants only one bounded work slice.
            let sample = accepted + 20_000_000;
            let logical_sample = story.clock.at(sample) as f64 / 1_000_000_000.;
            for _ in 0..1000 {
                story.tick(SliceBudget::default(), || sample).unwrap();
                if story.session.logical_time() == logical_sample && story.session.stage_ready() {
                    break;
                }
            }
            assert_eq!(story.session.logical_time(), logical_sample);
            let progress = story.session.transition_views().next().unwrap().progress();
            assert!(
                (progress - 0.02 / 0.3).abs() < 1e-9,
                "saved_time_ns={saved_time_ns}, suspended={suspended}: first progress={progress}, expected 20ms of 300ms"
            );
        }
    }
}
