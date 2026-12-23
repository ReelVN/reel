//! Story and device setup shared by desktop windows and Android activities.
use crate::{
    aside_session::AsideSessionUi,
    hal::Host,
    player::{Player, PlayerOptions, PointerKind},
    story_runtime::StoryRuntime,
};
use reel_core::wake::WakeSignal;
use reel_engine::{
    Epoch, Session, SessionId,
    aside::{GameSettings, VmLimits, source::CompiledStory},
};
use reel_render::{
    RenderBackend,
    gpu::{DeviceGeneration, Gpu, WgpuBackend},
};
use std::{sync::Arc, time::Duration};

type Error = Box<dyn std::error::Error>;

pub(super) fn prepare_story(
    story: CompiledStory,
    options: &PlayerOptions,
    assets: Result<crate::assets::Assets, reel_core::io::IoError>,
) -> Result<AsideSessionUi, Error> {
    let session = Session::new(SessionId(1), Epoch(1))?;
    let assets = assets.map_err(|error| format!("cannot open story resources: {error:?}"))?;
    let mut driver = AsideSessionUi::from_compiled(
        session,
        story,
        &options.locale,
        VmLimits::default(),
        assets,
        options.catalogs.clone(),
    )?;
    driver
        .adapter_mut()
        .inherit_game_settings(Arc::new(GameSettings {
            title: options.title.clone(),
            ..GameSettings::default()
        }));
    Ok(driver)
}

pub(super) fn story_runtime(
    driver: AsideSessionUi,
    options: &PlayerOptions,
    wake: WakeSignal,
) -> Result<StoryRuntime, Error> {
    let root = options
        .save_directory
        .as_deref()
        .ok_or("native save directory is missing")?;
    let save_bytes = options.save_bytes;
    let media =
        crate::media::desktop_media(driver.ui().assets(), options.media.clone(), wake.clone());
    let service = crate::saves::SaveService::new(
        Arc::new(crate::saves::DirectorySaves::new(root, save_bytes)),
        reel_core::budget::QueueLimits {
            max_requests: 1,
            max_bytes: save_bytes,
        },
        WakeSignal::new(move || wake.wake()),
    );
    StoryRuntime::new(driver, Some(service)).with_media_for_all_sessions(media)
}

pub(super) fn window_backend(gpu: Gpu, surface: wgpu::Surface<'static>) -> WgpuBackend {
    let mut backend = WgpuBackend::new(gpu, surface);
    // Configuration warms staging buffers before the first window report.
    pace_uploads(&mut backend, None);
    backend
}

pub(super) fn pace_uploads(backend: &mut WgpuBackend, refresh_rate_millihertz: Option<u32>) {
    let rate = refresh_rate_millihertz
        .filter(|&rate| rate != 0)
        .unwrap_or(60_000);
    let period = reel_core::clock::animation_sample_delay(Duration::ZERO, rate);
    backend
        .renderer_mut()
        .set_image_upload_target(Some(period / 4));
}

pub(super) fn memory_warning(player: &mut Player<WgpuBackend>) {
    // Release optional source leases before looking for cache-only textures.
    player.session.release_idle();
    player.backend.renderer_mut().release_idle();
}

pub(super) fn recover_device(
    player: &mut Player<WgpuBackend>,
    host: &mut impl Host,
    instance: &wgpu::Instance,
    window: impl Into<wgpu::SurfaceTarget<'static>>,
) -> Result<(), Error> {
    if let Err(error) = player.backend.renderer().gpu().check() {
        eprintln!("recovering graphics device: {error}");
    }
    player.pointer_event(PointerKind::Cancel)?;
    player.invalidate_surface(host.display_metrics())?;
    let generation = player
        .backend
        .renderer()
        .gpu()
        .generation()
        .0
        .checked_add(1)
        .ok_or("device generation exhausted")?;
    player.backend.suspend();
    let surface = instance.create_surface(window)?;
    let gpu = pollster::block_on(Gpu::request(
        instance,
        Some(&surface),
        DeviceGeneration(generation),
        player.backend.renderer().gpu().limits(),
    ))?;
    let mut backend = window_backend(gpu, surface).with_vsync(player.backend.vsync_enabled());
    backend.configure(player.presentation.surface_info())?;
    // Retire the old surface and device together, including zero-sized views.
    player.backend = backend;
    player.publish_window_info(host)?;
    host.request_redraw();
    eprintln!(
        "device recovered generation={generation}, epoch={}",
        player.epoch
    );
    Ok(())
}

// Hidden startup windows can miss resource redraw wakes. Poll outstanding
// uploads promptly, then let the event loop sleep once the renderer is idle.
pub(super) fn completion_interval_ms(player: &Player<WgpuBackend>) -> Option<u64> {
    if !player.first_frame_pending && !player.needs_redraw() && !player.backend.has_pending() {
        return None;
    }
    Some(if player.backend.has_pending_image_uploads() {
        1
    } else {
        8
    })
}
