use reel_core::identity::SurfaceEpoch;
use reel_engine::{DialogueLineInput, Epoch, InteractionView, Reading, SessionId};
use reel_player::session::Game;
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{BridgeLimits, PresentationBridge},
    core::{DefaultProperties, Widget},
    dpi::PhysicalSize,
};
use std::time::Instant;

#[test]
fn stable_typewriter_updates_do_not_copy_text_or_allocate_projection_storage() {
    stable_typewriter_cost(true);
    stable_typewriter_cost(false);
}

fn stable_typewriter_cost(reveal_skippable: bool) {
    let mut session = Reading::new(SessionId(1), Epoch(1)).unwrap();
    let text = "雨".repeat(10_001);
    session
        .begin_say(
            session.root_owner(),
            &[DialogueLineInput {
                history: Default::default(),
                speaker_id: Some("mio"),
                speaker_name: "Mio",
                content_id: "cost",
                text: (&text).into(),
            }],
            "zh-CN",
            reveal_skippable,
        )
        .unwrap();
    session.set_auto_reading(true, Some(std::time::Duration::from_secs(3600)));
    let mut ui = Game::from_compiled(
        session,
        reel_engine::aside::source::compile_story("fn main() {}", "playback", 1, "main").unwrap(),
        "en",
        Default::default(),
        reel_player::assets::Assets::selected(Default::default(), Default::default()),
        Default::default(),
    )
    .unwrap();
    let widget = ui.widget().prepare();
    let root_id = widget.id();
    let root = RenderRoot::new(
        widget,
        |_| {},
        RenderRootOptions {
            use_system_fonts: false,
            size: PhysicalSize::new(640, 420),
            default_properties: std::sync::Arc::new(DefaultProperties::new()),
            size_policy: WindowSizePolicy::User,
            scale_factor: 1.,
            default_font: None,
        },
    );
    let mut bridge = PresentationBridge::new(
        root,
        SurfaceEpoch(1),
        BridgeLimits {
            geometry: reel_ui::app::GeometryLimits { max_bytes: 1 << 20 },
            max_candidates: 4,
            max_bridge_bytes: 64 << 10,
            max_snapshot_bytes: 8 << 20,
        },
    )
    .unwrap();
    ui.sync(&mut bridge, root_id).unwrap();
    // This host contract fixture acknowledges the projection directly; it measures
    // the playback + projection update, not GPU presentation or device behavior.
    accept(&mut ui, &mut bridge, root_id);
    ui.advance_dialogue(0, 1000.).unwrap();
    ui.advance_dialogue(1_000_000, 1000.).unwrap();
    ui.sync(&mut bridge, root_id).unwrap();
    let started = Instant::now();
    // Count this projection thread; parallel contract fixtures and resource
    // workers own separate allocation lifetimes.
    let stats = allocation_counter::measure(|| {
        for i in 2..=10_001 {
            assert!(ui.advance_dialogue(i * 1_000_000, 1000.).unwrap());
            ui.sync(&mut bridge, root_id).unwrap();
        }
    });
    let elapsed = started.elapsed();
    assert_eq!((stats.count_total, stats.bytes_total), (0, 0));
    let Some(InteractionView::Dialogue(dialogue)) = ui.session.reader().view().interaction else {
        panic!("dialogue")
    };
    assert_eq!(dialogue.text(), text);
    assert_eq!(dialogue.reveal().revealed_count, 10_001);
    assert!(!ui.dialogue_needs_time());
    accept(&mut ui, &mut bridge, root_id);
    ui.advance_dialogue(20_000_000_000, 1000.).unwrap();
    let auto_started = Instant::now();
    let auto_stats = allocation_counter::measure(|| {
        for i in 1..=10_000 {
            assert!(
                !ui.advance_dialogue(20_000_000_000 + i * 1_000_000, 1000.)
                    .unwrap()
            );
        }
    });

    assert_eq!((auto_stats.count_total, auto_stats.bytes_total), (0, 0));
    eprintln!(
        "10000 auto clock updates: {:?}; allocations=0, reallocations=0",
        auto_started.elapsed()
    );

    eprintln!(
        "10000 typewriter + projection updates: {elapsed:?}; allocations={}, allocated_bytes={}",
        stats.count_total, stats.bytes_total
    );
}

fn accept(
    ui: &mut reel_player::session::Game,
    bridge: &mut reel_ui::bridge::PresentationBridge,
    root: reel_ui::core::WidgetId,
) {
    use reel_core::identity::FrameId;
    use reel_ui::bridge::{PresentationNotice, PresentationOutcome};
    let id = FrameId(bridge.accepted_key().map_or(1, |key| key.frame_id().0 + 1));
    let (source, receipt) = ui.record(bridge, root, id).unwrap().unwrap();
    bridge.resolve(PresentationNotice::new(
        source.key(),
        source.key().surface_epoch(),
        PresentationOutcome::Accepted(id),
    ));
    ui.presented_frame(bridge, &receipt, None, 0).unwrap();
}
