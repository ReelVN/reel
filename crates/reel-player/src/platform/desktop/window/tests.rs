use super::*;
use reel_render::{PresentOutcome, presentation_notice};
use reel_ui::app::InputGeometrySource;

fn accepted_transform(state: &State) -> reel_ui::kurbo::Affine {
    let InputGeometrySource::Presented(Some(view)) = state
        .player
        .presentation
        .bridge
        .root()
        .input_geometry_source()
    else {
        panic!("input requires an actually accepted surface frame");
    };
    view.get(state.player.root_id).unwrap().transform
}
fn exercise_cursor(event_loop: &ActiveEventLoop, wake: &WakeSignal) {
    use reel_engine::{Epoch, Session, SessionId, aside::VmLimits};
    let assets = tempfile::tempdir().unwrap();
    std::fs::write(assets.path().join("body.ttf"), crate::TEST_LATIN_FONT).unwrap();
    let options = PlayerOptions {
        assets: crate::assets::AssetOptions {
            root: assets.path().to_owned(),
            ..Default::default()
        },
        ..Default::default()
    };
    let source = r##"fn main() {game.configure(fonts:["body.ttf"]);
            stage.replace(stack(width:640,height:420) {
                cursor(width:20,height:20) {stack(width:20,height:20,background:"#ff0000");};
            });}"##;
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(1), Epoch(1)).unwrap(),
        source,
        "main",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
    .with_asset_options(options.assets.clone());
    let mut state = State::new_story(event_loop, wake.clone(), 1, driver, options).unwrap();
    state.player.first_frame_pending = false; // This host check never shows or moves a user window.
    let deadline = Instant::now() + std::time::Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "cursor native resources did not settle"
        );
        state.tick_story().unwrap();
        if !state.player.settings_pending() && !state.player.session.as_ref().unwrap().needs_tick()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    present_session(&mut state);
    let plain = state.build_frame().unwrap().commands().len();
    state.player.pointer = reel_ui::dpi::PhysicalPosition::new(
        100. * state.window.scale_factor(),
        100. * state.window.scale_factor(),
    );
    state.pointer_event(PointerKind::Move).unwrap();
    let custom = state.build_frame().unwrap().commands().len();
    assert!(
        custom > plain,
        "mouse input activates a top layer on the real native host"
    );
    state.pointer_event(PointerKind::Leave).unwrap();
    assert_eq!(state.build_frame().unwrap().commands().len(), plain);
    state.pointer_event(PointerKind::Move).unwrap();
    assert!(state.build_frame().unwrap().commands().len() > plain);
    state.player.presentation.bridge.clear();
    assert_eq!(state.build_frame().unwrap().commands().len(), plain);
    #[cfg(target_os = "windows")]
    assert_eq!(state.window.is_visible(), Some(false));
    eprintln!(
        "native cursor: hidden Windows/Linux host, real GPU surface, move/leave/clear signal path passed; physical-device appearance remains manual"
    );
}

fn exercise_device_recovery(event_loop: &ActiveEventLoop, wake: &WakeSignal) {
    let mut state = State::with_limits(event_loop, wake.clone(), 1, GpuLimits::default()).unwrap();
    present_new_frame(&mut state);
    state
        .player
        .presentation
        .bridge
        .edit_widget(state.player.root_id, |mut widget| {
            widget.set_transform(reel_ui::kurbo::Affine::scale(0.7))
        });
    state.invalidate();
    present_new_frame(&mut state);
    assert_eq!(
        accepted_transform(&state),
        reel_ui::kurbo::Affine::scale(0.7)
    );
    let old_frame = state.build_frame().unwrap();
    let old = state
        .player
        .backend
        .renderer_mut()
        .prepare(&old_frame)
        .unwrap();
    let old_notice = presentation_notice(
        &old_frame,
        SurfaceEpoch(state.player.epoch),
        Ok::<_, reel_render::RenderError>(PresentOutcome::PresentAccepted(old_frame.frame_id())),
    )
    .unwrap();
    let old_epoch = state.player.epoch;
    // Recovery negotiates a fresh configuration for the new device generation.
    let acquired = match state
        .player
        .backend
        .surface()
        .unwrap()
        .get_current_texture()
    {
        wgpu::CurrentSurfaceTexture::Success(texture)
        | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
        other => panic!("expected an acquired surface frame: {other:?}"),
    };
    state.player.backend.renderer_mut().gpu().device.destroy();
    let _ = state
        .player
        .backend
        .renderer_mut()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely());
    // Regression: wgpu 26 panicked in Surface::discard_texture here,
    // preventing the device recovery below from ever running.
    drop(acquired);
    let Err(GpuError::DeviceLost(loss)) = state.player.backend.renderer().gpu().check() else {
        panic!("surface cleanup must preserve the original device loss");
    };
    assert_eq!(loss.reason, wgpu::DeviceLostReason::Destroyed);
    state.recover_device().unwrap();
    assert_eq!(
        state.player.backend.renderer_mut().gpu().generation(),
        DeviceGeneration(2)
    );
    assert_eq!(state.player.epoch, old_epoch + 1);
    assert!(
        state
            .player
            .backend
            .configuration()
            .unwrap()
            .format
            .has_srgb_suffix()
    );
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    assert!(state.player.presentation.accepted_frame.is_none());
    assert_eq!(
        state.player.presentation.bridge.resolve(old_notice),
        reel_ui::bridge::NoticeResult::StaleOrForeign
    );
    assert!(matches!(
        state.player.backend.renderer_mut().submit(old),
        Err(GpuError::WrongDevice)
    ));
    present_new_frame(&mut state);
    assert_eq!(
        accepted_transform(&state),
        reel_ui::kurbo::Affine::scale(0.7)
    );
    let generation = state.player.backend.renderer_mut().gpu().generation();
    let epoch = state.player.epoch;
    state.suspend().unwrap();
    assert!(state.is_suspended());
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    assert!(state.player.presentation.accepted_frame.is_none());
    state.resume().unwrap();
    assert_eq!(
        state.player.backend.renderer_mut().gpu().generation(),
        generation
    );
    assert_eq!(state.player.epoch, epoch + 1);
    present_new_frame(&mut state);
    assert!(state.player.presentation.bridge.accepted_key().is_some());
    state.resize(winit::dpi::PhysicalSize::new(0, 0)).unwrap();
    let frame = state.player.presentation.frame;
    state.player.backend.renderer().gpu().device.destroy();
    state
        .invalidate_surface(winit::dpi::PhysicalSize::new(0, 0))
        .unwrap();
    state.player.backend.suspend();
    let surface = state.instance.create_surface(state.window.clone()).unwrap();
    let gpu = pollster::block_on(Gpu::request(
        &state.instance,
        Some(&surface),
        DeviceGeneration(3),
        state.player.backend.renderer().gpu().limits(),
    ))
    .unwrap();
    let mut backend = WgpuBackend::new(gpu, surface);
    backend
        .configure(state.player.presentation.surface_info())
        .unwrap();
    state.player.backend = backend;
    state.render().unwrap();
    assert_eq!(state.player.presentation.frame, frame);
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    assert!(state.player.presentation.accepted_frame.is_none());
    state.resize(state.window.inner_size()).unwrap();
    present_new_frame(&mut state);
    assert!(state.player.presentation.bridge.accepted_key().is_some());
    state
        .player
        .backend
        .renderer()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    state.poll_completions().unwrap();
    let frame = state.build_frame().unwrap();
    let device = state.player.backend.renderer().gpu().device.clone();
    // Loss after queue submission but before presentation must not report
    // PresentAccepted or panic in Queue::present / SurfaceTexture::drop.
    let result = state.player.backend.render_present(&frame, || {
        device.destroy();
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
    });
    assert!(matches!(result, Err(GpuError::DeviceLost(_))));
    state.recover_device().unwrap();
    present_new_frame(&mut state);
    assert!(state.player.presentation.bridge.accepted_key().is_some());
}
fn session_reveal(state: &State) -> usize {
    match state
        .player
        .session
        .as_ref()
        .unwrap()
        .ui()
        .session()
        .view()
        .interaction
    {
        Some(reel_engine::InteractionView::Dialogue(dialogue)) => {
            dialogue.lines()[0].reveal().revealed_count
        }
        _ => 0,
    }
}
fn session_click(state: &mut State, x: f64, y: f64) {
    let scale = state.window.scale_factor();
    state.player.pointer = reel_ui::dpi::PhysicalPosition::new(x * scale, y * scale);
    for kind in [
        PointerKind::Move,
        PointerKind::Down(PointerButton::Primary),
        PointerKind::Up(PointerButton::Primary),
    ] {
        state.pointer_event(kind).unwrap();
    }
}
fn dark_dialogue_pixels(state: &mut State) -> usize {
    state
        .player
        .backend
        .renderer()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    state.poll_completions().unwrap();
    let frame = state.build_frame().unwrap();
    let prepared = state.player.backend.renderer_mut().prepare(&frame).unwrap();
    let [width, height] = prepared.size().map(|extent| extent as usize);
    let pixels = state
        .player
        .backend
        .renderer_mut()
        .readback(prepared)
        .unwrap();
    assert_eq!(pixels.len(), width * height);
    let px = |value: f64| (value * state.window.scale_factor()) as usize;
    let left = px(45.).min(width);
    let right = px(585.).min(width);
    let top = px(280.).min(height);
    let bottom = px(365.).min(height);
    assert!(left < right && top < bottom);
    (top..bottom)
        .flat_map(|y| (left..right).map(move |x| y * width + x))
        .filter(|index| {
            let p = pixels[*index];
            p[0] < 0.3 && p[1] < 0.3 && p[2] < 0.3 && p[3] > 0.9
        })
        .count()
}
fn present_session(state: &mut State) {
    // The fixture explicitly drives completion boundaries; immediate hardware
    // completion is not guaranteed by a render attempt or an offscreen readback.
    state
        .player
        .backend
        .renderer()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    state.poll_completions().unwrap();
    state.render().unwrap();
    state
        .player
        .backend
        .renderer()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    state.poll_completions().unwrap();
}
fn present_new_frame(state: &mut State) {
    let previous = state
        .player
        .presentation
        .bridge
        .accepted_key()
        .map(|key| key.frame_id());
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    loop {
        present_session(state);
        let current = state
            .player
            .presentation
            .bridge
            .accepted_key()
            .map(|key| key.frame_id());
        if current.is_some() && current != previous {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the window did not accept a new frame"
        );
        std::thread::yield_now();
    }
}

fn advance_session_text(state: &mut State) {
    let session = state.player.session.as_mut().unwrap();
    session.ui_mut().unwrap().pause_dialogue();
    session.ui_mut().unwrap().advance_dialogue(0, 30.).unwrap();
    session
        .ui_mut()
        .unwrap()
        .advance_dialogue(33_333_334, 30.)
        .unwrap();
    session
        .sync(&mut state.player.presentation.bridge, state.player.root_id)
        .unwrap();
    state.invalidate();
}
fn exercise_session(event_loop: &ActiveEventLoop, wake: &WakeSignal) {
    let mut state = State::new_session(event_loop, wake.clone(), 1).unwrap();
    let logical_size = winit::dpi::LogicalSize::new(640., 420.);
    let requested = logical_size.to_physical(state.window.scale_factor());
    if requested != state.window.inner_size() {
        let size = state
            .window
            .request_inner_size(logical_size)
            .unwrap_or(requested);
        state.resize(size).unwrap();
    }
    let identity = state
        .player
        .session
        .as_ref()
        .unwrap()
        .ui()
        .session()
        .identity();
    session_click(&mut state, 100., 300.);
    assert_eq!(
        session_reveal(&state),
        0,
        "no input before first actual presentation"
    );
    present_session(&mut state);
    assert!(state.player.presentation.bridge.accepted_key().is_some());
    let hidden_pixels = dark_dialogue_pixels(&mut state);
    assert_eq!(
        hidden_pixels, 0,
        "hidden full-text layout paints no dialogue glyph pixels"
    );
    advance_session_text(&mut state);
    assert_eq!(session_reveal(&state), 1);
    assert_eq!(
        state
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .session()
            .view()
            .history
            .len(),
        1
    );
    let original_size = state.window.inner_size();
    let requested = winit::dpi::PhysicalSize::new(original_size.width + 32, original_size.height);
    let resized = state
        .window
        .request_inner_size(requested)
        .unwrap_or(requested);
    assert_ne!(resized, original_size);
    state.resize(resized).unwrap();
    assert!(state.story_deadline().is_none());
    assert_eq!(session_reveal(&state), 1);
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    present_session(&mut state);
    state.player.backend.renderer_mut().gpu().device.destroy();
    let _ = state
        .player
        .backend
        .renderer_mut()
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely());
    state.recover_device().unwrap();
    assert_eq!(session_reveal(&state), 1);
    assert!(state.story_deadline().is_none());
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    present_session(&mut state);
    state.suspend().unwrap();
    assert!(state.story_deadline().is_none());
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    state.resume().unwrap();
    assert!(state.story_deadline().is_none());
    assert_eq!(session_reveal(&state), 1);
    assert_eq!(
        state
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .session()
            .identity(),
        identity
    );
    present_session(&mut state);
    // Holding a real pointer gesture freezes the timed reveal revision.
    let scale = state.window.scale_factor();
    state.player.pointer = reel_ui::dpi::PhysicalPosition::new(100. * scale, 300. * scale);
    state.pointer_event(PointerKind::Move).unwrap();
    state
        .pointer_event(PointerKind::Down(PointerButton::Primary))
        .unwrap();
    advance_session_text(&mut state);
    assert_eq!(session_reveal(&state), 1);
    state
        .pointer_event(PointerKind::Up(PointerButton::Primary))
        .unwrap();
    assert!(session_reveal(&state) > 1);
    assert!(state.story_deadline().is_none());
    present_session(&mut state);
    let shown_pixels = dark_dialogue_pixels(&mut state);
    assert!(
        shown_pixels > 100,
        "real Parley glyphs must produce GPU pixels"
    );
    eprintln!("GPU dialogue glyph coverage: hidden={hidden_pixels}, full={shown_pixels}");
    session_click(&mut state, 100., 300.); // drain first completion, request second line
    assert_eq!(state.player.session.as_ref().unwrap().diagnostic_step(), 1);
    assert_eq!(session_reveal(&state), 0);
    session_click(&mut state, 100., 300.); // still accepted old first-line frame
    assert_eq!(session_reveal(&state), 0);
    present_session(&mut state);
    session_click(&mut state, 100., 300.); // reveal second line
    present_session(&mut state);
    session_click(&mut state, 100., 300.); // install choice
    assert_eq!(state.player.session.as_ref().unwrap().diagnostic_step(), 2);
    present_session(&mut state);
    session_click(&mut state, 100., 320.); // actual second Button
    assert_eq!(state.player.session.as_ref().unwrap().diagnostic_step(), 3);
    let session = state.player.session.as_ref().unwrap().ui().session();
    assert_eq!(session.status(), reel_engine::SessionStatus::Ended);
    assert_eq!(session.view().history.len(), 2);
    assert!(session.view().interaction.is_none());
    present_session(&mut state);
    drop(state);
    let mut cancelled = State::new_session(event_loop, wake.clone(), 1).unwrap();
    present_session(&mut cancelled);
    assert!(
        cancelled
            .player
            .session
            .as_mut()
            .unwrap()
            .ui_mut()
            .unwrap()
            .cancel()
    );
    assert!(
        !cancelled
            .player
            .session
            .as_mut()
            .unwrap()
            .ui_mut()
            .unwrap()
            .cancel()
    );
    cancelled
        .player
        .session
        .as_mut()
        .unwrap()
        .after_input(
            &mut cancelled.player.presentation.bridge,
            cancelled.player.root_id,
        )
        .unwrap();
    assert_eq!(
        cancelled
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .session()
            .status(),
        reel_engine::SessionStatus::Cancelled
    );
    assert_eq!(
        cancelled
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .session()
            .view()
            .history
            .len(),
        1
    );
    eprintln!(
        "real Rust host session/window: presented input, stable reveal timer, choice, end/cancel, resize/device/suspend preservation passed; no Aside execution"
    );
}
fn exercise_author_resources(
    event_loop: &ActiveEventLoop,
    wake: WakeSignal,
    initial_size: Option<[u32; 2]>,
) {
    use reel_engine::{Epoch, Session, SessionId, aside::VmLimits};
    let font = "fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf".to_owned();
    let alternate = "fonts/reel-shaping/ReelShaping-Regular.ttf".to_owned();
    let source = format!(
        r#"
fn main() {{
    game.configure(width: 640, height: 400, fonts: [{font:?}]);
    let picture = image("assets/panels.png");
    stage.replace(picture);
    await stage.presented(owner: picture);
    narrator("A");
    game.configure(width: 800, height: 600, fonts: [{alternate:?}]);
    picture.source = "assets/sun.jpg";
    narrator("B");
    game.exit();
    throw "continued after shutdown";
}}
"#
    );
    let options = PlayerOptions {
        logical_size: initial_size,
        assets: crate::assets::AssetOptions {
            root: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
            ..Default::default()
        },
        ..Default::default()
    };
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(1), Epoch(1)).unwrap(),
        &source,
        "main",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
    .with_asset_options(options.assets.clone());
    let mut state = State::new_story(event_loop, wake, 1, driver, options).unwrap();
    assert!(state.player.first_frame_pending);
    #[cfg(target_os = "windows")]
    assert_eq!(state.window.is_visible(), Some(false));
    state.prepare_initial_frame().unwrap();
    assert!(state.player.presentation.bridge.accepted_key().is_none());
    assert!(
        state.player.first_frame_pending,
        "startup without scene/fonts is not a frame"
    );
    let assets = state.player.session.as_ref().unwrap().ui().assets();
    let (send, receive) = std::sync::mpsc::channel();
    assets.set_waker(Arc::new(move || {
        let _ = send.send(());
    }));
    let settle = |state: &mut State| {
        let deadline = Instant::now() + std::time::Duration::from_secs(15);
        loop {
            state.tick_story().unwrap();
            if !state.player.settings_pending()
                && !state.player.session.as_ref().unwrap().ui().images_pending()
                && !state.player.session.as_ref().unwrap().needs_tick()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "author resources failed to settle"
            );
            if !state.player.session.as_ref().unwrap().needs_tick() {
                receive
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("author resources must wake window");
            }
        }
    };
    settle(&mut state);
    assert_eq!(state.player.active_fonts, std::slice::from_ref(&font));
    #[cfg(target_os = "windows")]
    {
        let [width, height] = initial_size.unwrap_or([640, 400]);
        assert_eq!(
            state.window.inner_size(),
            winit::dpi::PhysicalSize::new(width, height),
            "the first canvas sets the default client size; explicit window sizes take precedence"
        );
        let requested = winit::dpi::PhysicalSize::new(850, 625);
        let _ = state.window.request_inner_size(requested);
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while state.window.inner_size() != requested && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(state.window.inner_size(), requested);
        state.resize(requested).unwrap();
    }
    let player_size = state.window.inner_size();
    assert!(
        state
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .session()
            .view()
            .interaction
            .is_none()
    );
    assert!(state.player.first_frame_pending);
    #[cfg(target_os = "windows")]
    assert_eq!(state.window.is_visible(), Some(false));
    state.prepare_initial_frame().unwrap();
    assert!(
        !state.player.first_frame_pending,
        "startup presents without a native redraw event"
    );
    assert!(state.player.presentation.bridge.accepted_key().is_some());
    #[cfg(target_os = "windows")]
    assert_eq!(state.window.is_visible(), Some(true));
    settle(&mut state);
    present_session(&mut state);
    let old_frame = state.build_frame().unwrap();
    let old_pixels = state
        .player
        .session
        .as_ref()
        .unwrap()
        .ui()
        .image_resources()[0]
        .clone();
    let session = state.player.session.as_mut().unwrap();
    let id = session.ui().session().view().interaction.unwrap().id();
    let owner = session.ui().session().root_owner();
    for _ in 0..2 {
        session
            .ui_mut()
            .unwrap()
            .session_mut()
            .handle_local_input(owner, reel_engine::InputAction::Advance(id))
            .unwrap();
    }
    session
        .after_input(&mut state.player.presentation.bridge, state.player.root_id)
        .unwrap();
    // Run the VM to the second wait, then deliberately leave IO completions unpolled.
    while state.player.session.as_ref().unwrap().needs_tick() {
        state
            .player
            .session
            .as_mut()
            .unwrap()
            .tick(
                Default::default(),
                crate::story_runtime::FrameProduction::Ready,
                || 0,
            )
            .unwrap();
    }
    assert!(state.player.settings_pending());
    assert!(!state.apply_game_settings().unwrap());
    assert_eq!(state.player.active_fonts, [font]);
    assert_eq!(
        state
            .player
            .session
            .as_ref()
            .unwrap()
            .ui()
            .image_resources()[0]
            .handle(),
        old_pixels.handle()
    );
    let reveal = session_reveal(&state);
    session_click(&mut state, 100., 300.);
    advance_session_text(&mut state);
    assert_eq!(
        session_reveal(&state),
        reveal,
        "old frame cannot consume input while fonts load"
    );
    settle(&mut state);
    assert_eq!(state.player.active_fonts, [alternate]);
    assert_eq!(
        state.window.inner_size(),
        player_size,
        "later configuration preserves the player's window size"
    );
    let lease = &state
        .player
        .session
        .as_ref()
        .unwrap()
        .ui()
        .image_resources()[0];
    assert_eq!(lease.version().key.0, "assets/sun.jpg");
    let new_handle = lease.handle();
    assert_ne!(new_handle, old_pixels.handle());
    assert!(
        old_frame
            .resources()
            .leases()
            .iter()
            .any(|lease| lease.handle() == old_pixels.handle())
    );
    present_session(&mut state);
    let frame = state.build_frame().unwrap();
    assert!(
        frame
            .resources()
            .leases()
            .iter()
            .any(|lease| lease.handle() == new_handle)
    );
    let prepared = state.player.backend.renderer_mut().prepare(&frame).unwrap();
    eprintln!(
        "author window size={:?} quality={:?} usage={:?}",
        prepared.size(),
        prepared.quality(),
        state.player.backend.renderer().usage()
    );
    let pixels = state
        .player
        .backend
        .renderer_mut()
        .readback(prepared)
        .unwrap();
    assert_eq!(
        pixels.len(),
        state.player.size.width as usize * state.player.size.height as usize
    );
    advance_session_text(&mut state);
    present_session(&mut state);
    session_click(&mut state, 100., 300.);
    let shutdown_deadline = Instant::now() + std::time::Duration::from_secs(10);
    while !state.close_complete() {
        state.tick_story().unwrap();
        assert!(
            Instant::now() < shutdown_deadline,
            "author shutdown did not finish"
        );
    }
    assert!(state.exit_requested());
    eprintln!(
        "author font/image IO, atomic replacement, input pause, GPU readback and close passed"
    );
}
pub(in crate::platform::desktop) fn exercise_native_windows(event_loop: &ActiveEventLoop) {
    // Winit supports only one event loop per process. Run the window checks in
    // the same loop as the event-proxy test.
    let wake = WakeSignal::new(|| {});
    exercise_device_recovery(event_loop, &wake);
    exercise_cursor(event_loop, &wake);
    exercise_session(event_loop, &wake);
    exercise_author_resources(event_loop, wake.clone(), None);
    exercise_author_resources(event_loop, wake, Some([720, 480]));
}
