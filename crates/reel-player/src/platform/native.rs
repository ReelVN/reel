//! Story and device setup shared by desktop windows and Android activities.
use crate::{
    aside_session::AsideSessionUi,
    hal::Host,
    player::{Player, PlayerOptions, PointerKind, session::PlayerSession},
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
use std::sync::Arc;

type Error = Box<dyn std::error::Error>;

pub(super) fn prepare_story(
    story: CompiledStory,
    options: &PlayerOptions,
    assets: Result<crate::assets::Assets, reel_core::io::IoError>,
) -> Result<AsideSessionUi, Error> {
    let session = Session::new(SessionId(1), Epoch(1))?;
    let assets = assets.map_err(|error| format!("cannot open story resources: {error:?}"))?;
    let mut driver =
        AsideSessionUi::from_compiled(session, story, &options.locale, VmLimits::default())?
            .with_asset_context(assets, options.catalogs.clone());
    driver
        .adapter_mut()
        .inherit_game_settings(Arc::new(GameSettings {
            title: options.title.clone(),
            ..GameSettings::default()
        }));
    Ok(driver)
}

pub(super) fn story_session(
    driver: AsideSessionUi,
    options: &PlayerOptions,
    wake: WakeSignal,
) -> Result<PlayerSession, Error> {
    let root = if let Some(root) = &options.save_directory {
        root.clone()
    } else {
        #[cfg(target_os = "windows")]
        let data = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .ok_or("LOCALAPPDATA is unavailable; set PlayerOptions.save_directory")?;
        #[cfg(target_os = "macos")]
        let data = std::env::var_os("HOME")
            .map(|home| std::path::PathBuf::from(home).join("Library/Application Support"))
            .ok_or("HOME is unavailable; set PlayerOptions.save_directory")?;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| std::path::PathBuf::from(home).join(".local/share"))
            })
            .ok_or("user data directory is unavailable; set PlayerOptions.save_directory")?;
        crate::saves::default_save_directory(&data, &options.assets.root)?
    };
    let save_bytes = options.save_bytes;
    let media_wake = wake.clone();
    let media = crate::media::desktop_media(
        driver.ui().assets(),
        options.media.clone(),
        WakeSignal::new(move || media_wake.wake()),
    );
    let driver = driver.with_media(media())?;
    let mut session = PlayerSession::aside(driver);
    let service = crate::saves::SaveService::new(
        Arc::new(crate::saves::DirectorySaves::new(root, save_bytes)),
        reel_core::budget::QueueLimits {
            max_requests: 1,
            max_bytes: save_bytes,
        },
        WakeSignal::new(move || wake.wake()),
    );
    let runtime = session.story_mut().expect("Aside session");
    runtime.set_saves(crate::saves::RuntimeSaves::new(service, save_bytes));
    runtime.set_media_factory(media);
    Ok(session)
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
    let mut backend = WgpuBackend::new(gpu, surface).with_vsync(player.backend.vsync_enabled());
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
