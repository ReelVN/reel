use super::*;
use crate::session::tests::{accept, mount, session};
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_ui::bridge::{NoticeResult, PresentationNotice, PresentationOutcome};

#[test]
fn delayed_frames_keep_dialogue_time_across_newer_animation_projections() {
    let mut ui = Game::from_source(
        session(),
        include_str!("../../platform/desktop/session.aside"),
        "delayed",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap();
    fn settle(game: &mut Game) {
        for _ in 0..200 {
            let result = game.run_script(SliceBudget::default(), 256, || 0).unwrap();
            assert!(
                !matches!(result, Progress::Faulted(_)),
                "{:?}",
                game.session.fault()
            );
            if game.session.stage_ready() && !game.has_runnable_tasks() {
                return;
            }
        }
        panic!("dialogue did not settle");
    }
    let (mut bridge, root) = mount(&ui);
    settle(&mut ui);
    ui.sync(&mut bridge, root).unwrap();
    accept(&mut ui, &mut bridge, root, 1);
    ui.advance_dialogue(0, 10.).unwrap();
    for turn in 1..=10 {
        ui.sync(&mut bridge, root).unwrap();
        let id = FrameId(turn + 1);
        let (source, receipt) = ui.record(&mut bridge, root, id).unwrap().unwrap();
        // An animated cursor updates paint while this candidate waits for GPU room.
        ui.invalidate_projection();
        ui.sync(&mut bridge, root).unwrap();
        assert_ne!(receipt.stamp, ui.projection_stamp());
        assert!(receipt.stamp.same_advance(ui.projection_stamp()));
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                source.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(id),
            )),
            NoticeResult::Accepted,
        );
        ui.presented_frame(&bridge, &receipt, None, 0).unwrap();
        assert!(
            !ui.current_presentation_ready(),
            "capture still needs the exact projection"
        );
        ui.advance_dialogue(turn * 100_000_000, 10.).unwrap();
        settle(&mut ui);
        ui.sync(&mut bridge, root).unwrap();
        let Some(InteractionView::Dialogue(line)) = ui.session.reader().view().interaction else {
            panic!()
        };
        assert_eq!(line.reveal().revealed_count, turn as usize);
    }
}
