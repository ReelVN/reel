use reel_core::{
    budget::{BudgetCategory, BudgetPool, QueueLimits},
    identity::{FrameId, SurfaceEpoch},
};
use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{
        SliceBudget, VmLimits,
        source::{CompiledStory, compile_story},
    },
};
use reel_player::session::{Game, Progress};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{
        BridgeLimits, NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome,
        RecordedSource,
    },
    core::*,
    dpi::{PhysicalPosition, PhysicalSize},
    frame::{BuildLimits, FrameBuild, FrameInfo, FrameTransition, RenderFrame, StepBudget},
    resources::ResourceSnapshot,
};
use std::sync::Arc;

/// Run the CLI's checked project both in memory and through the package loader.
#[track_caller]
pub fn project_and_asb(source: &str, path: &str) -> [CompiledStory; 2] {
    let checked = reel_cli::check(source, path).unwrap();
    let artifact = reel_cli::build(&checked, Some("main::main")).unwrap();
    [
        reel_cli::into_story(checked, "main::main").unwrap(),
        reel_player::distribution::decode_story(&artifact.bytes).unwrap(),
    ]
}

/// Compare the engine's single-file compiler with a separately built CLI package.
#[track_caller]
pub fn standalone_and_asb(source: &str, path: &str) -> [CompiledStory; 2] {
    let checked = reel_cli::check(source, path).unwrap();
    let artifact = reel_cli::build(&checked, Some("main::main")).unwrap();
    [
        compile_story(source, "main", 1, "main").unwrap(),
        reel_player::distribution::decode_story(&artifact.bytes).unwrap(),
    ]
}

#[track_caller]
pub fn sample(game: &mut Game, seconds: f64, work: u32) -> bool {
    let mut woke = false;
    loop {
        let input = reel_engine::aside::Step::Time { seconds, work };
        let Progress::Time(p) = game.session.step(input, || 0).unwrap() else {
            panic!("expected a running game")
        };
        assert!(p.work <= work);
        woke |= p.woke;
        if !p.pending {
            return woke;
        }
    }
}

pub fn session_ui(story: CompiledStory) -> Game {
    session_with_assets(
        story,
        reel_player::assets::Assets::selected(Default::default(), Default::default()),
    )
}

#[track_caller]
pub fn session_with_assets(story: CompiledStory, assets: reel_player::assets::Assets) -> Game {
    Game::from_compiled(
        Reading::new(SessionId(1), Epoch(1)).unwrap(),
        story,
        "en",
        VmLimits::default(),
        assets,
        Default::default(),
    )
    .unwrap()
}

#[track_caller]
pub fn settled_ui(story: CompiledStory) -> Game {
    let mut driver = session_ui(story);
    settle(&mut driver);
    driver
}

#[track_caller]
pub fn settle(driver: &mut Game) {
    for _ in 0..100_000 {
        match driver
            .run_script(
                SliceBudget {
                    instructions: 3,
                    ..Default::default()
                },
                16,
                || 0,
            )
            .unwrap()
        {
            Progress::Idle | Progress::Waiting
                if !driver.has_runnable_tasks() && !driver.session.activities_pending() =>
            {
                return;
            }
            Progress::Finished => return,
            Progress::Faulted(_) => panic!("{:?}", driver.session.fault().unwrap()),

            _ => {}
        }
    }
    panic!("scene did not suspend");
}

#[track_caller]
pub fn build_frame(
    recording: RecordedSource,
    resources: ResourceSnapshot,
    pool: &BudgetPool,
    size: [u32; 2],
    transitions: &[FrameTransition],
) -> RenderFrame {
    let mut build = FrameBuild::new(
        recording,
        resources,
        FrameInfo {
            logical_size: size.map(f64::from),
            physical_size: size,
        },
        BuildLimits { max_bytes: 8 << 20 },
        pool,
    )
    .unwrap();
    build.set_transitions(transitions.to_vec()).unwrap();
    let mut budget = StepBudget {
        max_commands: 64,
        max_units: 8192,
        max_bytes: 64 << 10,
    };
    loop {
        let progress = build.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.minimum_bytes);
    }
    build.finish().unwrap()
}

pub fn present(driver: &mut Game, bridge: &mut PresentationBridge, root: WidgetId, frame: u64) {
    driver.sync(bridge, root).unwrap();
    let Some((recording, stamp)) = driver.record(bridge, root, FrameId(frame)).unwrap() else {
        return;
    };
    let (drawing, _recording) = if stamp.needs_transition_drawing() {
        let pool = BudgetPool::new(
            BudgetCategory::CpuOutput,
            QueueLimits {
                max_requests: 256,
                max_bytes: 128 << 20,
            },
        );
        let resources = driver
            .image_resources()
            .iter()
            .chain(driver.transition_resources())
            .cloned()
            .map(Ok)
            .collect::<Vec<_>>();
        let resources = ResourceSnapshot::capture(resources.into_iter(), &pool).unwrap();
        let size = driver
            .session
            .game_settings()
            .canvas_size
            .unwrap_or([640, 420]);
        let frame = build_frame(recording, resources, &pool, size, stamp.frame_transitions());
        (Some(frame), None)
    } else {
        (None, Some(recording))
    };

    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            stamp.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(frame))
        )),
        NoticeResult::Accepted
    );
    if let Some(drawing) = &drawing {
        driver
            .presented_frame(
                bridge,
                &stamp,
                Some(drawing),
                (driver.session.logical_time() * 1e9) as u64,
            )
            .unwrap();
    } else {
        driver.presented_frame(bridge, &stamp, None, 0).unwrap();
    }
}

pub fn click_at(driver: &mut Game, bridge: &mut PresentationBridge, x: f64, y: f64) {
    click_with_pointer(driver, bridge, x, y, PointerType::Mouse);
}

pub fn click_with_pointer(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    x: f64,
    y: f64,
    pointer_type: PointerType,
) {
    for event in click_events(x, y, pointer_type) {
        driver.handle_pointer(bridge, event).unwrap();
    }
    settle(driver);
}

pub fn click_events(x: f64, y: f64, pointer_type: PointerType) -> [PointerEvent; 3] {
    let pointer = PointerInfo {
        pointer_id: Some(PointerId::PRIMARY),
        persistent_device_id: None,
        pointer_type,
    };
    let state = PointerState {
        position: PhysicalPosition::new(x, y),
        ..Default::default()
    };
    [
        PointerEvent::Move(PointerUpdate {
            pointer,
            current: state.clone(),
            coalesced: vec![],
            predicted: vec![],
        }),
        PointerEvent::Down(PointerButtonEvent {
            pointer,
            state: state.clone(),
            button: Some(PointerButton::Primary),
        }),
        PointerEvent::Up(PointerButtonEvent {
            pointer,
            state,
            button: Some(PointerButton::Primary),
        }),
    ]
}

pub fn bridge(driver: &Game) -> (PresentationBridge, WidgetId) {
    bridge_with_options(driver, None, None)
}

pub fn bridge_with_options(
    driver: &Game,
    font: Option<reel_ui::peniko::Blob<u8>>,
    canvas: Option<[u32; 2]>,
) -> (PresentationBridge, WidgetId) {
    let widget = driver.widget().prepare();
    let root_id = widget.id();
    let widget = if let Some(size) = canvas {
        reel_ui::widgets::Canvas::new(widget, size)
            .prepare()
            .erased()
    } else {
        widget.erased()
    };
    let root = RenderRoot::new(
        widget,
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(640, 420),
            scale_factor: 1.,
            default_font: font,
        },
    );
    let bridge = PresentationBridge::new(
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
    (bridge, root_id)
}

pub fn gamepad_press(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    button: reel_ui::input::GamepadButton,
) {
    use reel_ui::input::*;
    let mut mapping = NavigationInput::default();
    for value in [1., 0.] {
        let mut events = Vec::new();
        mapping
            .update(
                &InputEvent::Value {
                    device: InputDeviceId::Gamepad(1),
                    control: Control::Button(button),
                    value,
                },
                std::time::Duration::ZERO,
                |event| events.push(event),
            )
            .unwrap();
        for event in events {
            driver
                .handle_text(bridge, TextEvent::Navigation(event))
                .unwrap();
        }
    }
    settle(driver);
}
