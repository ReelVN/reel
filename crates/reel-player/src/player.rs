//! Shared player lifecycle, presentation and input. Platform assemblies supply
//! a host and renderer; this module contains no native window or device types.
use crate::{
    hal::{DisplayMetrics, Host},
    presentation::Presentation,
    session::RecordedProjection,
};
use reel_core::{
    clock::MonoTime,
    identity::{FrameId, SurfaceEpoch},
};
use reel_render::{
    BackendError, FailureKind, RenderBackend, RenderEvent, SurfaceInfo, capture::CaptureBackend,
};
use reel_ui::{
    bridge::PresentationBridge,
    core::pointer::PointerButtons,
    core::*,
    dpi::PhysicalSize,
    frame::{FrameInfo, RenderFrame, StepBudget},
    resources::ResourceLease,
};
use std::sync::{Arc, OnceLock};
type Error = Box<dyn std::error::Error>;
mod display;
pub(crate) mod pixel_recovery;
mod ui_animation;
use crate::session::Game;

pub(crate) fn diagnostic_trace() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("REEL_DIAGNOSTIC_TRACE").is_some())
}

/// Shared player configuration. Display size and author canvas remain independent.
pub struct PlayerOptions {
    /// Translation tables mounted with this game.
    pub translations: std::sync::Arc<reel_engine::localization::Tables>,
    /// Native audio and video limits and decoder selection.
    pub media: crate::media::MediaOptions,
    /// Initial title before the game supplies its own settings.
    pub title: String,
    /// Application identity used to associate a Linux window with its desktop entry.
    pub desktop_id: Option<String>,
    /// Language requested when opening the story.
    pub locale: String,
    /// Initial logical window dimensions, independent of the author canvas.
    pub logical_size: Option<[u32; 2]>,
    /// Initial width and height in story coordinates.
    pub canvas_size: Option<[u32; 2]>,
    /// Host-selected user data, independent of read-only game assets.
    pub save_directory: Option<std::path::PathBuf>,
    /// Byte allowance for the native save service.
    pub save_bytes: u64,
    /// Temporary storage for capture pixels and encoding, independent of asset input.
    pub capture_bytes: u64,
    /// Maximum capture readback bytes copied per poll; a complete row can exceed it.
    /// The default is 256 KiB.
    pub capture_readback_bytes_per_poll: u64,
}
impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            translations: Default::default(),
            media: Default::default(),
            title: "Reel".into(),
            desktop_id: None,
            locale: "en".into(),
            logical_size: None,
            canvas_size: None,
            save_directory: None,
            save_bytes: 256 << 20,
            capture_bytes: 64 << 20,
            capture_readback_bytes_per_poll: 256 << 10,
        }
    }
}

/// Only the viewport owns the outer widget. Input and projection target the
/// content widget below the story canvas, or the root itself for a bare widget.
pub(crate) struct InitialView {
    content: Option<Box<Game>>,
    widget: NewWidget<dyn Widget>,
    root_id: WidgetId,
    resources: Vec<ResourceLease>,
    font: Option<ResourceLease>,
}

impl InitialView {
    pub(crate) fn scene(game: Game, font: Option<ResourceLease>) -> Self {
        let widget = game.widget().prepare().erased();
        Self {
            content: Some(Box::new(game)),
            root_id: widget.id(),
            widget,
            resources: Vec::new(),
            font,
        }
    }
    #[cfg(feature = "diagnostics")]
    pub(crate) fn renderer(
        widget: NewWidget<dyn Widget>,
        image: ResourceLease,
        font: Option<ResourceLease>,
    ) -> Self {
        Self {
            content: None,
            root_id: widget.id(),
            widget,
            resources: vec![image],
            font,
        }
    }
}

/// A running player assembled from a renderer and portable host services.
/// The platform owns device recovery and its event loop; this type owns the
/// session, accepted view, resource readiness and logical time suspension.
pub struct Player<B: RenderBackend + CaptureBackend> {
    pub(crate) backend: B,
    pub(crate) presentation: Presentation<Option<RecordedProjection>>,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) resources: Vec<reel_ui::resources::ResourceLease>,
    pub(crate) fonts: std::collections::BTreeMap<String, usize>,
    pub(crate) active_fonts: Vec<String>,
    pub(crate) font_requests: std::collections::BTreeMap<String, crate::assets::LoadId>,
    viewport_id: WidgetId,
    pub(crate) game: Option<Arc<reel_engine::aside::GameSettings>>,
    pub(crate) fit_initial_canvas: bool,
    pub(crate) epoch: u64,
    pub(crate) pointer: reel_ui::dpi::PhysicalPosition<f64>,
    pub(crate) pointer_buttons: PointerButtons,
    pub(crate) root_id: WidgetId,
    pub(crate) content: Option<Box<Game>>,
    pub(crate) closing: bool,
    pub(crate) first_frame_pending: bool,
    pub(crate) ui_animation: ui_animation::UiAnimation,
    pub(crate) completions: Vec<RenderEvent<<B as RenderBackend>::Error>>,
    #[cfg(all(feature = "performance", feature = "window"))]
    pub(crate) desktop_trace: Option<crate::performance::recording::desktop::Trace>,
    pub(crate) pixel_recovery: pixel_recovery::PixelRecovery,
    pub(crate) captures: crate::capture::CaptureService<B::Capture>,
    pub(crate) window_state: Arc<reel_core::window::WindowInfo>,
    pub(crate) window_request: Option<reel_engine::aside::window::WindowRequestId>,
    pub(crate) input_hints: reel_ui::input::InputTracker,
}
impl<B> Player<B>
where
    B: RenderBackend + CaptureBackend<Error = <B as RenderBackend>::Error>,
{
    /// Mount a story with its configured storage, media and asset services.
    /// The renderer must belong to the supplied host's output surface.
    pub fn new(
        story: Game,
        backend: B,
        host: &mut impl Host,
        options: &PlayerOptions,
    ) -> Result<Self, Error> {
        Self::mount(backend, host, options, || {
            Ok(InitialView::scene(story, None))
        })
    }

    pub(crate) fn mount(
        mut backend: B,
        host: &mut impl Host,
        options: &PlayerOptions,
        prepare: impl FnOnce() -> Result<InitialView, Error>,
    ) -> Result<Self, Error> {
        use reel_ui::app::{RenderRoot, RenderRootOptions, WindowSizePolicy};
        let metrics = host.display_metrics();
        let [width, height] = metrics.physical_size;
        let info = SurfaceInfo {
            physical_size: metrics.physical_size,
            scale_factor: metrics.scale_factor,
            surface_epoch: SurfaceEpoch(1),
            color_encoding: reel_ui::resources::ColorEncoding::Srgb,
            alpha_mode: reel_render::AlphaMode::Opaque,
        };
        backend.configure(info)?;
        let InitialView {
            mut content,
            widget,
            root_id,
            mut resources,
            font,
        } = prepare()?;
        let first_frame_pending = content.is_some();
        let widget = if let Some(game) = content.as_deref_mut() {
            game.set_resource_waker(host.wake_callback());
            game.set_frame_capture_enabled(true);
            game.set_window_control_enabled(true);
            let canvas = match options.canvas_size {
                Some(size) => reel_ui::widgets::Canvas::new(widget, size),
                None => reel_ui::widgets::Canvas::viewport(widget),
            };
            canvas.prepare().erased()
        } else {
            widget
        };
        let viewport_id = widget.id();
        let default_font = if let Some(lease) = font {
            let reel_ui::resources::ResourceView::Font(font) = lease.view() else {
                return Err("initial font lease does not describe a font".into());
            };
            let font = font.clone();
            resources.push(lease);
            Some(font)
        } else {
            None
        };
        let root = RenderRoot::new(
            widget,
            host.ui_signal_handler(),
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(width, height),
                scale_factor: metrics.scale_factor,
                default_font,
            },
        );
        let bridge = PresentationBridge::new(root, info.surface_epoch, 4);
        let notify = host.wake_callback();
        let mut player = Self {
            backend,
            presentation: Presentation::new(bridge, info),
            size: PhysicalSize::new(width, height),
            resources,
            fonts: Default::default(),
            active_fonts: Vec::new(),
            font_requests: Default::default(),
            viewport_id,
            game: None,
            fit_initial_canvas: options.logical_size.is_none() && options.canvas_size.is_none(),
            epoch: 1,
            pointer: Default::default(),
            pointer_buttons: Default::default(),
            root_id,
            content,
            closing: false,
            first_frame_pending,
            ui_animation: Default::default(),
            completions: Vec::new(),
            #[cfg(all(feature = "performance", feature = "window"))]
            desktop_trace: None,
            pixel_recovery: pixel_recovery::PixelRecovery::default(),
            captures: crate::capture::CaptureService::new(
                options.capture_bytes,
                options.capture_readback_bytes_per_poll,
                reel_core::wake::WakeSignal::new(move || notify()),
            ),
            window_state: Arc::new(Default::default()),
            window_request: None,
            input_hints: Default::default(),
        };
        player.publish_window_info(host)?;
        Ok(player)
    }

    /// Borrow the device adapter for native recovery or surface replacement.
    pub fn renderer_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Access the mounted story while the player still owns its session.
    pub fn game_mut(&mut self) -> Option<&mut Game> {
        self.content.as_deref_mut()
    }

    /// Whether rendering or a frozen exposure repaint is currently eligible.
    pub fn needs_redraw(&self) -> bool {
        self.presentation.needs_redraw() && self.frame_inputs_ready()
    }

    fn frame_inputs_ready(&self) -> bool {
        if self.presentation.is_preparing()
            || self.presentation.demand.draw() == Some(crate::demand::Draw::Accepted)
        {
            return true;
        }
        self.content.as_deref().is_none_or(|game| {
            (self.resources.len() > self.fonts.len() || !self.active_fonts.is_empty())
                && game.can_present()
                && (!game.images_block_presentation()
                    || self.presentation.demand.model == crate::demand::Model::Retry)
                && !self.settings_pending()
                && game.initial_frame_ready()
        })
    }

    /// Apply the geometry carried by a display event. Suspended displays retain
    /// the new geometry and wait for resume before configuring their device.
    /// Repeated geometry preserves the surface and its accepted input view.
    pub fn resize(&mut self, host: &mut impl Host, metrics: DisplayMetrics) -> Result<(), Error> {
        let current = self.presentation.surface_info();
        if current.physical_size != metrics.physical_size
            || current.scale_factor != metrics.scale_factor
        {
            let suspended = self.presentation.is_suspended();
            self.invalidate_surface(metrics)?;
            if suspended {
                self.presentation.suspend();
            } else {
                self.backend.configure(self.presentation.surface_info())?;
            }
        }
        let complete = host.window_resized();
        self.publish_window_info(host)?;
        if complete {
            self.complete_window_change(Ok(self.window_state.clone()))?;
        }
        host.request_redraw();
        Ok(())
    }
    /// Cancel active input, retire presentation and freeze the session clock.
    pub fn suspend(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.ui_animation.reset();
        self.presentation
            .bridge
            .handle_text_event(TextEvent::WindowFocusChange(false));
        self.presentation.bridge.cancel_pointer_inputs();
        self.pointer_event(PointerKind::Cancel)?;
        self.reset_pixel_recovery();
        self.presentation.cancel_preparation(&mut self.backend);
        self.presentation.suspend();
        self.backend.suspend();
        if let Some(game) = &mut self.content {
            game.suspend(host.monotonic_now().0)?;
            game.clear_presented()?;
        }
        self.publish_pointer_info()
    }
    /// Configure a restored native surface before resuming session time.
    pub fn resume(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.invalidate_surface(host.display_metrics())?;
        self.backend.configure(self.presentation.surface_info())?;
        let complete = host.window_resized();
        self.publish_window_info(host)?;
        if complete {
            self.complete_window_change(Ok(self.window_state.clone()))?;
        }
        if let Some(game) = &mut self.content {
            game.resume(host.monotonic_now().0);
        }
        host.request_redraw();
        Ok(())
    }
    pub(crate) fn invalidate_surface(&mut self, metrics: DisplayMetrics) -> Result<(), Error> {
        self.reset_pixel_recovery();
        self.presentation.cancel_preparation(&mut self.backend);
        let [width, height] = metrics.physical_size;
        self.size = PhysicalSize::new(width, height);
        self.epoch = self.epoch.checked_add(1).ok_or("surface epoch exhausted")?;
        self.presentation.replace_surface(SurfaceInfo {
            physical_size: [width, height],
            scale_factor: metrics.scale_factor,
            surface_epoch: SurfaceEpoch(self.epoch),
            ..self.presentation.surface_info()
        });
        // Invalidates candidates even if fresh negotiation subsequently fails.
        if let Some(game) = &mut self.content {
            game.clear_presented()?;
            game.sync(&mut self.presentation.bridge, self.root_id)?;
        }
        self.publish_pointer_info()
    }

    /// Mark model changes for preparation at the next rendering opportunity.
    pub fn invalidate(&mut self) {
        self.presentation.invalidate();
    }

    /// Hot-reload the active story with a newly compiled story and asset mount,
    /// restoring chapter progress under [`crate::session::ReloadPolicy::BestEffortNearestSite`].
    pub fn hot_reload(
        &mut self,
        host: &mut impl Host,
        story: reel_engine::aside::source::CompiledStory,
        assets: crate::assets::Assets,
        translations: Arc<reel_engine::localization::Tables>,
        options: &PlayerOptions,
        media_factory: Option<Box<dyn Fn() -> Box<dyn reel_engine::media::MediaBackend>>>,
    ) -> Result<crate::session::HotReloadReport, Error> {
        let Some(game) = self.content.as_deref_mut() else {
            return Err("player has no active story to reload".into());
        };
        let old_assets = game.assets();
        let now_ns = host.monotonic_now().0;
        let report = game.hot_reload_with_media(
            story,
            assets,
            translations,
            options,
            now_ns,
            media_factory,
        )?;
        game.set_resource_waker(host.wake_callback());
        game.set_frame_capture_enabled(true);
        game.set_window_control_enabled(true);
        self.ui_animation.reset();
        self.pixel_recovery.cancel(&old_assets);
        self.backend.prepare_images(self.root_id, &[])?;
        self.presentation.cancel_preparation(&mut self.backend);
        self.fonts.clear();
        self.active_fonts.clear();
        self.font_requests.clear();
        self.resources.clear();
        self.game = None;
        self.invalidate();
        host.request_redraw();
        Ok(report)
    }

    /// Next story or capture wake in the host's monotonic time domain.
    pub fn story_deadline(&self, now: MonoTime) -> Option<MonoTime> {
        self.story_wake(now).map(|(deadline, _)| deadline)
    }

    pub(crate) fn story_wake(
        &self,
        now: MonoTime,
    ) -> Option<(MonoTime, crate::session::WakeSource)> {
        use crate::session::WakeSource;
        let story = self
            .content
            .as_ref()
            .and_then(|game| game.frame_wake_deadline(now, self.frame_production()));
        if self.closing {
            return story;
        }
        let capture = self.captures.needs_device_poll().then(|| {
            (
                MonoTime(now.0.saturating_add(8_000_000)),
                WakeSource::Capture,
            )
        });
        let animation = self
            .ui_animation_deadline(now)
            .map(|deadline| (deadline, WakeSource::UiAnimation));
        story
            .into_iter()
            .chain(animation)
            .chain(capture)
            .min_by_key(|(deadline, _)| *deadline)
    }

    fn frame_production(&self) -> crate::session::FrameProduction {
        use crate::{demand::Model, session::FrameProduction};
        if self.presentation.is_preparing() {
            FrameProduction::CandidateRetained
        } else if matches!(
            self.presentation.demand.model,
            Model::Pending | Model::Preparing | Model::Retry
        ) {
            FrameProduction::ProjectionQueued
        } else {
            FrameProduction::Ready
        }
    }

    /// Advance ready work within one scheduling slice and apply game settings.
    pub fn tick(&mut self, host: &mut impl Host) -> Result<(), Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Tick);
        let Some(ui) = self.content.as_deref() else {
            return self.tick_for_frame(host);
        };
        ui.assets().run_turn(|| self.tick_for_frame(host))
    }

    fn tick_for_frame(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.publish_pointer_info()?;
        self.maintain_window_requests(host)?;
        self.maintain_captures(host)?;
        self.maintain_pixel_recovery(host)?;
        let production = self.frame_production();
        self.request_ui_frame(host);
        let Some(ui) = self.content.as_deref() else {
            return Ok(());
        };
        let advance_story = ui.needs_tick();
        if !advance_story && !ui.images_need_poll() && !self.settings_pending() {
            return Ok(());
        }
        let before = ui.projection_stamp();
        let jumping = ui.session.jumping();
        let identity = ui.session.reader().identity();
        let frame_was_ready = ui.frame_ready();
        let game = self.content.as_deref_mut().unwrap();
        if advance_story {
            let now = || host.monotonic_now().0;
            let budget = frame_slice_budget(now(), game.session.is_replaying());
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Session);
            game.tick_for_frame(budget, production, now)?;
        }
        if identity != game.session.reader().identity() || !jumping && game.session.jumping() {
            self.ui_animation.reset();
            self.pixel_recovery.cancel(&game.assets());
            self.backend.prepare_images(self.root_id, &[])?;
            self.presentation.cancel_preparation(&mut self.backend);
        }
        if !self.closing && game.session.exit_requested() {
            return self.close();
        }
        self.maintain_captures(host)?;
        let settings_changed = if self.closing {
            false
        } else {
            self.apply_game_settings(host)?
        };
        self.maintain_window_requests(host)?;
        if !self.closing {
            if self.resources.len() == self.fonts.len() {
                self.content.as_ref().unwrap().check_fonts()?;
            }
            if self.settings_pending() {
                return Ok(());
            }
            let game = self.content.as_deref_mut().unwrap();
            if game.can_present()
                && let Err(error) = game.sync_for_frame(&mut self.presentation.bridge, self.root_id)
            {
                if !self.reject_jump(host, error.to_string())?
                    && !self.presentation.defer_budget(&error)
                {
                    return Err(error);
                }
                return Ok(());
            }
            // Decoding and upload share the same turn. Release completed rows
            // before the asset service tries to admit the next raster.
            if game.can_present()
                && let Some(images) = game.decoded_stage_images()
                && let Err(error) = self.backend.prepare_images(self.root_id, &images)
            {
                match error.kind() {
                    FailureKind::Pressure if self.backend.has_pending() => game.wait_for_upload(),
                    // The complete frame owns pressure retries, reloads and source diagnostics.
                    FailureKind::Pressure | FailureKind::Refused => {}
                    _ => return Err(error.into()),
                }
            }
            if settings_changed
                || before != game.projection_stamp()
                || (!frame_was_ready && game.frame_ready())
            {
                self.invalidate();
            }
        }
        Ok(())
    }

    fn maintain_captures(&mut self, host: &impl Host) -> Result<(), Error> {
        if let Some(game) = self.content.as_mut()
            && !game.session.jumping()
            && self.captures.drive(
                &mut self.backend,
                game,
                self.presentation.accepted_frame.as_ref(),
            )?
        {
            game.wake_input();
        }
        if let Some((id, key, demand)) = self.captures.take_pixel_demand() {
            self.request_pixels(host, Some(id), key, demand)?;
        }
        Ok(())
    }

    fn reset_pixel_recovery(&mut self) {
        if let Some(ui) = self.content.as_deref() {
            self.pixel_recovery.cancel(&ui.assets());
        }
        if let Some((id, key)) = self.captures.waiting_pixels() {
            self.captures.pixels_ready(id, &key);
        }
    }

    fn request_pixels(
        &mut self,
        host: &impl Host,
        capture_id: Option<reel_engine::aside::capture::CaptureId>,
        key: reel_ui::bridge::CandidateKey,
        demand: reel_render::PixelDemand,
    ) -> Result<(), Error> {
        let game = self
            .content
            .as_ref()
            .ok_or("pixel recovery requires an asset source")?;
        let available = game
            .assets()
            .output_pool()
            .available(reel_core::budget::Domain::Image);
        let demand = pixel_recovery::reload_batch(demand, available);
        self.pixel_recovery
            .request(capture_id, key, self.backend.device_generation(), demand);
        self.maintain_pixel_recovery(host)
    }

    fn maintain_pixel_recovery(&mut self, host: &impl Host) -> Result<(), Error> {
        if !self.pixel_recovery.active() {
            return Ok(());
        }
        let Some(ui) = self.content.as_deref() else {
            return Ok(());
        };
        let assets = ui.assets();
        let frame = self.presentation.preparing_key();
        let capture = self.captures.waiting_pixels();
        let ready = match self.pixel_recovery.poll(
            &assets,
            self.backend.device_generation(),
            frame.as_ref(),
            capture.as_ref().map(|(id, key)| (*id, key)),
        ) {
            Ok(ready) => ready,
            Err(failure) => {
                let error = ui.image_restore_diagnostic(&failure.source, &failure.error);
                if let Some((id, key)) = failure.capture {
                    self.captures.pixels_failed(id, &key, error.clone());
                }
                if let Some(key) = failure.frame {
                    self.presentation.pixels_failed(&key, &mut self.backend);
                    if ui.session.jumping() {
                        self.reject_jump(host, error)?;
                        return Ok(());
                    }
                    eprintln!("image restore failed; keeping last accepted view: {error}");
                }
                return Ok(());
            }
        };
        if ready.cancel_frame {
            self.presentation.cancel_preparation(&mut self.backend);
        }
        if let Some(key) = ready.frame {
            self.presentation.pixels_ready(&key);
        }
        if let Some((id, key)) = ready.capture {
            self.captures.pixels_ready(id, &key);
        }
        Ok(())
    }

    fn pending_settings(&self) -> Option<(&Arc<reel_engine::aside::GameSettings>, &Game)> {
        let game = self.content.as_deref()?;
        let settings = game.session.game_settings();
        if self
            .game
            .as_ref()
            .is_some_and(|applied| Arc::ptr_eq(applied, settings))
        {
            return None;
        }
        Some((settings, game))
    }

    pub(crate) fn settings_pending(&self) -> bool {
        self.pending_settings().is_some()
    }

    pub(crate) fn apply_game_settings(&mut self, host: &mut impl Host) -> Result<bool, Error> {
        let Some((settings, ui)) = self.pending_settings() else {
            return Ok(false);
        };
        let settings = settings.clone();
        let assets = ui.assets();
        let layout_changed = self.game.as_ref().is_none_or(|old| {
            old.fonts != settings.fonts || old.canvas_size != settings.canvas_size
        });
        let paths = &settings.fonts;
        self.font_requests.retain(|path, id| {
            if paths.contains(path) {
                true
            } else {
                assets.cancel(*id);
                false
            }
        });
        if *paths != self.active_fonts {
            let source = settings.source.as_deref().unwrap_or("game.configure");
            let mut ready = true;
            for path in paths {
                if self.fonts.contains_key(path) {
                    continue;
                }
                let result = if let Some(&request) = self.font_requests.get(path) {
                    let result = assets.take_ready(request);
                    if !matches!(result, Ok(None)) {
                        self.font_requests.remove(path);
                    }
                    result
                } else {
                    match assets.request(path.clone(), crate::assets::AssetKind::Font) {
                        Ok(id) => {
                            self.font_requests.insert(path.clone(), id);
                            Ok(None)
                        }
                        Err(error) if error.code == reel_core::result::RejectCode::Busy => Ok(None),
                        Err(error) => Err(error.message),
                    }
                };
                match result {
                    Ok(Some(lease)) => {
                        self.fonts.insert(path.clone(), self.resources.len());
                        self.resources.push(lease);
                    }
                    Ok(None) => ready = false,
                    Err(error) => {
                        for (_, request) in std::mem::take(&mut self.font_requests) {
                            assets.cancel(request);
                        }
                        return Err(format!("{source}: font {path}: {error}").into());
                    }
                }
            }
            if !ready {
                return Ok(false);
            }
            let data = paths
                .iter()
                .map(|path| {
                    let reel_ui::resources::ResourceView::Font(font) =
                        self.resources[self.fonts[path]].view()
                    else {
                        unreachable!()
                    };
                    font.clone()
                })
                .collect::<Vec<_>>();
            if !self.presentation.bridge.set_default_fonts(&data) {
                return Err(format!(
                    "{}: configured font files contain no usable font",
                    settings.source.as_deref().unwrap_or("game.configure")
                )
                .into());
            }
            self.active_fonts.clone_from(paths);
        }
        if layout_changed {
            self.pixel_recovery.cancel_frame(&assets);
            self.presentation.cancel_preparation(&mut self.backend);
            if let Some(game) = &mut self.content {
                game.clear_presented()?;
            }
        }
        host.set_title(&settings.title);
        if self.fit_initial_canvas
            && let Some([width, height]) = settings.canvas_size
        {
            self.fit_initial_canvas = false;
            if self.window_state.capabilities.resize {
                let applied = host.configure_window(reel_core::window::WindowConfiguration {
                    width: Some(f64::from(width)),
                    height: Some(f64::from(height)),
                    ..Default::default()
                })?;
                if applied {
                    self.resize(host, host.display_metrics())?;
                }
            }
        }

        if layout_changed {
            self.presentation
                .bridge
                .edit_widget(self.viewport_id, |mut widget| {
                    let mut canvas = widget.downcast::<reel_ui::widgets::Canvas>();
                    reel_ui::widgets::Canvas::set_size(&mut canvas, settings.canvas_size);
                });
        }
        self.game = Some(settings);
        Ok(true)
    }

    /// Stop presentation and begin cancellation and resource retirement.
    pub fn close(&mut self) -> Result<(), Error> {
        self.closing = true;
        self.backend.prepare_images(self.root_id, &[])?;
        self.presentation.cancel_preparation(&mut self.backend);
        self.captures.cancel(&mut self.backend);
        self.presentation.suspend();
        if let Some(game) = &mut self.content {
            self.pixel_recovery.cancel(&game.assets());
            game.close()?;
        }
        Ok(())
    }

    /// Whether cancellation and background retirement have completed.
    pub fn close_complete(&self) -> bool {
        self.closing && self.content.as_deref().is_none_or(Game::close_complete)
    }

    /// Whether author code requested termination of the current player.
    pub fn exit_requested(&self) -> bool {
        self.content
            .as_deref()
            .is_some_and(|game| game.session.exit_requested())
    }

    /// Release completed submissions and wake deferred frame preparation.
    pub fn poll_completions(&mut self) -> Result<(), <B as RenderBackend>::Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Poll);
        self.completions.clear();
        self.presentation
            .poll(&mut self.backend, &mut self.completions, 64)?;
        #[cfg(all(feature = "performance", feature = "window"))]
        if let Some(trace) = &self.desktop_trace {
            trace.completions(&self.completions);
        }
        Ok(())
    }

    /// Prepare and present ready content. Only acceptance publishes input geometry.
    fn reject_jump(&mut self, host: &impl Host, message: String) -> Result<bool, Error> {
        let Some(story) = self.content.as_deref_mut().filter(|s| s.session.jumping()) else {
            return Ok(false);
        };
        story.fail_jump(host.monotonic_now().0, message)?;
        self.backend.prepare_images(self.root_id, &[])?;
        self.presentation.cancel_preparation(&mut self.backend);
        self.invalidate();
        Ok(true)
    }

    pub fn render(&mut self, host: &mut impl Host) -> Result<(), Error> {
        if !self.frame_inputs_ready() {
            return Ok(());
        }
        self.poll_completions()?;
        if self.presentation.demand.model == crate::demand::Model::Retry
            && !self.presentation.is_preparing()
            && let Some(game) = self.content.as_deref_mut()
        {
            game.invalidate_projection();
            if let Err(error) = game.sync(&mut self.presentation.bridge, self.root_id) {
                if self.presentation.defer_budget(&error) {
                    return Ok(());
                }
                return Err(error);
            }
        }
        if self.presentation.needs_redraw() && !self.presentation.is_preparing() {
            self.animate_ui(host);
        }
        let Self {
            presentation,
            backend,
            resources,
            content,
            root_id,
            ..
        } = self;
        let result = presentation.render(backend, host, |bridge, id, info| {
            build_frame(bridge, *root_id, id, info, resources, content.as_deref())
        });
        let result = match result {
            Ok(result) => result,
            Err(error) if self.reject_jump(host, error.to_string())? => return Ok(()),
            Err(error) => return Err(error),
        };
        if let Some((key, demand)) = result.pixels {
            self.request_pixels(host, None, key, demand)?;
            // Render can ask for a restore after the last tick has finished.
            if let Some(ui) = self.content.as_deref() {
                ui.assets().submit_pending();
            }
        }
        // A bare widget can present without a session projection.
        if let Some(projection) = result.accepted {
            if let Some(stamp) = projection
                && !self.settings_pending()
                && let Some(game) = &mut self.content
            {
                game.presented_frame(
                    &self.presentation.bridge,
                    &stamp,
                    Some(
                        self.presentation
                            .accepted_frame
                            .as_ref()
                            .expect("accepted drawing"),
                    ),
                    host.monotonic_now().0,
                )?;
            }
            self.publish_pointer_info()?;
            if self.first_frame_pending {
                self.first_frame_pending = false;
                host.set_visible(true);
            }
            if diagnostic_trace() {
                let key = self
                    .presentation
                    .bridge
                    .accepted_key()
                    .expect("accepted frame");
                eprintln!(
                    "present frame={} epoch={}",
                    key.frame_id().0,
                    key.surface_epoch().0
                );
            }
        }
        if let Some(error) = result.refused {
            if self.reject_jump(host, error.to_string())? {
                return Ok(());
            }
            if self.first_frame_pending
                && self.presentation.demand.model == crate::demand::Model::Blocked
            {
                return Err(error);
            }
            if self.presentation.demand.model == crate::demand::Model::Blocked || diagnostic_trace()
            {
                eprintln!("frame deferred; keeping last accepted view: {error}");
            }
        }
        Ok(())
    }

    /// Respond to exposure, preserving an accepted frame when no model changed.
    pub fn redraw_requested(&mut self, host: &mut impl Host) -> Result<(), Error> {
        self.prepare_redraw(host)?;
        if self.closing {
            return Ok(());
        }
        self.render(host)
    }

    /// Preserve a queued settled projection or retained GPU candidate through
    /// recording. Hosts that tick before requesting redraw must not advance the
    /// VM again and invalidate that projection before it can be submitted.
    pub(crate) fn prepare_redraw(&mut self, host: &mut impl Host) -> Result<(), Error> {
        let settled_projection = matches!(
            self.presentation.demand.model,
            crate::demand::Model::Pending | crate::demand::Model::Retry
        ) && self.content.as_deref().is_none_or(Game::frame_ready);
        if !self.presentation.is_preparing() && !settled_projection {
            self.tick(host)?;
        }
        if !self.closing {
            self.presentation.exposed();
        }
        Ok(())
    }
    /// Hidden native windows need not receive redraw events. The event loop
    /// still advances startup using VM deadlines and resource completion wakes.
    pub fn prepare_initial_frame(&mut self, host: &mut impl Host) -> Result<(), Error> {
        if self.first_frame_pending && !self.closing {
            self.render(host)?;
        }
        Ok(())
    }

    /// Enable or disable accepted AccessKit updates on the host UI signal handler.
    pub fn set_accessibility_active(&mut self, active: bool) {
        use reel_ui::core::WindowEvent;
        self.presentation.bridge.handle_window_event(if active {
            WindowEvent::EnableAccessTree
        } else {
            WindowEvent::DisableAccessTree
        });
        if active {
            self.invalidate();
        }
    }

    /// Route a request from the host accessibility tree to the accepted view.
    pub fn access_event(
        &mut self,
        event: reel_ui::accesskit::ActionRequest,
    ) -> Result<Handled, Error> {
        let _input = reel_core::profile::Scope::new(reel_core::profile::Phase::Input);
        if self.settings_pending() {
            return Ok(Handled::Yes);
        }
        let Some(game) = &mut self.content else {
            return Ok(self.presentation.bridge.handle_access_event(event));
        };
        if game.session.jumping() {
            return Ok(Handled::Yes);
        }
        let before = game.projection_stamp();
        let handled = game.handle_access(&mut self.presentation.bridge, event)?;
        self.finish_dispatch(before, true)?;
        Ok(handled)
    }

    /// Dispatch translated text, keyboard or action input to the accepted view.
    pub fn text_event(&mut self, event: TextEvent) -> Result<Handled, Error> {
        let _input = reel_core::profile::Scope::new(reel_core::profile::Phase::Input);
        self.input_hints.text(&event);
        self.publish_input_hints()?;
        let focus_or_cancel = matches!(event, TextEvent::WindowFocusChange(_))
            || matches!(&event, TextEvent::Navigation(e) if e.phase == reel_ui::input::ActionPhase::Cancelled)
            || matches!(
                &event,
                TextEvent::Input(
                    reel_ui::input::InputEvent::Cancel
                        | reel_ui::input::InputEvent::Disconnected(_)
                )
            );
        if self.settings_pending() && !focus_or_cancel {
            return Ok(Handled::Yes);
        }
        let Some(game) = &mut self.content else {
            return Ok(self.presentation.bridge.handle_text_event(event));
        };
        if game.session.jumping() {
            return Ok(Handled::Yes);
        }
        let before = game.projection_stamp();
        let handled = game.handle_text(&mut self.presentation.bridge, event)?;
        self.finish_dispatch(before, true)?;
        Ok(handled)
    }

    fn finish_dispatch(
        &mut self,
        before: crate::session::ProjectionStamp,
        sync: bool,
    ) -> Result<(), Error> {
        let game = self.content.as_deref_mut().unwrap();
        let result = if sync {
            game.sync_input(&mut self.presentation.bridge, self.root_id)
        } else {
            Ok(())
        };
        game.wake_input();
        if let Err(error) = result {
            if self.presentation.defer_budget(&error) {
                return Ok(());
            }
            return Err(error);
        }
        if before != game.projection_stamp()
            || self.presentation.bridge.root().needs_paint()
            || self.presentation.bridge.root().needs_accessibility()
        {
            self.invalidate();
        }
        Ok(())
    }

    /// Convert a mouse action in physical canvas coordinates into a pointer event.
    pub fn pointer_input(&mut self, position: [f64; 2], kind: PointerKind) -> Result<(), Error> {
        self.pointer = reel_ui::dpi::PhysicalPosition::new(position[0], position[1]);
        self.pointer_event(kind)
    }

    pub(crate) fn pointer_event(&mut self, kind: PointerKind) -> Result<(), Error> {
        match kind {
            PointerKind::Down(button) => self.pointer_buttons.insert(button),
            PointerKind::Up(button) => self.pointer_buttons.remove(button),
            PointerKind::Cancel => self.pointer_buttons = Default::default(),
            _ => {}
        }
        let pointer = PointerInfo {
            pointer_id: Some(PointerId::PRIMARY),
            persistent_device_id: None,
            pointer_type: PointerType::Mouse,
        };
        let state = PointerState {
            position: self.pointer,
            buttons: self.pointer_buttons,
            ..Default::default()
        };
        let event = match kind {
            PointerKind::Move => PointerEvent::Move(PointerUpdate {
                pointer,
                current: state,
                coalesced: vec![],
                predicted: vec![],
            }),
            PointerKind::Down(button) => PointerEvent::Down(PointerButtonEvent {
                pointer,
                state,
                button: Some(button),
            }),
            PointerKind::Up(button) => PointerEvent::Up(PointerButtonEvent {
                pointer,
                state,
                button: Some(button),
            }),
            PointerKind::Cancel => PointerEvent::Cancel(pointer),
            PointerKind::Leave => PointerEvent::Leave(pointer),
            PointerKind::Scroll(delta) => PointerEvent::Scroll(PointerScrollEvent {
                pointer,
                state,
                delta,
            }),
        };
        self.dispatch_pointer(event)
    }

    /// Dispatch a translated pointer event using frozen accepted geometry.
    pub fn dispatch_pointer(&mut self, event: PointerEvent) -> Result<(), Error> {
        let _input = reel_core::profile::Scope::new(reel_core::profile::Phase::Input);
        self.input_hints.pointer(&event);
        self.publish_input_hints()?;
        if self.settings_pending()
            && !matches!(event, PointerEvent::Cancel(_) | PointerEvent::Leave(_))
        {
            return Ok(());
        }
        let released = matches!(event, PointerEvent::Up(_));
        let Some(game) = &mut self.content else {
            self.presentation.bridge.handle_pointer_event(event);
            return Ok(());
        };
        if game.session.jumping() {
            return Ok(());
        }
        let before = game.projection_stamp();
        game.handle_pointer(&mut self.presentation.bridge, event)?;
        self.finish_dispatch(before, released)
    }
}
/// Mouse action after the platform has updated the physical pointer position.
#[derive(Clone, Copy)]
pub enum PointerKind {
    Leave,
    Move,
    Down(PointerButton),
    Up(PointerButton),
    Cancel,
    Scroll(ScrollDelta),
}

impl<B: RenderBackend + CaptureBackend> Drop for Player<B> {
    fn drop(&mut self) {
        self.presentation.cancel_preparation(&mut self.backend);
        self.captures.cancel(&mut self.backend);
        if let Some(ui) = self.content.as_deref() {
            self.pixel_recovery.cancel(&ui.assets());
        }
        if let Some(game) = &mut self.content {
            let _ = game.close();
        }
        self.presentation.suspend();
        self.backend.suspend();
    }
}
pub(crate) const DRAWING_STEP: StepBudget = StepBudget {
    max_commands: 64,
    max_units: 8192,
};

const INTERACTIVE_SLICE_BUDGET_NS: u64 = 2_000_000;
const REPLAY_SLICE_BUDGET_NS: u64 = 14_000_000;

pub(crate) fn frame_slice_budget(
    now_ns: u64,
    replaying: bool,
) -> reel_engine::aside::SliceBudget {
    let duration_ns = if replaying {
        REPLAY_SLICE_BUDGET_NS
    } else {
        INTERACTIVE_SLICE_BUDGET_NS
    };
    reel_engine::aside::SliceBudget {
        deadline_ns: Some(now_ns.saturating_add(duration_ns)),
        ..Default::default()
    }
}

pub(crate) fn record_failure(error: reel_ui::bridge::RecordError) -> Error {
    match error {
        reel_ui::bridge::RecordError::FrameOrder => "out-of-order frame".into(),
        _ => Box::new(reel_render::RenderError::ResourcesUnavailable),
    }
}

fn build_failure(error: reel_ui::frame::BuildError) -> Error {
    use reel_ui::frame::BuildErrorKind;
    match error.kind {
        BuildErrorKind::Capacity => Box::new(reel_render::RenderError::ResourcesUnavailable),
        _ => format!("frame: {error:?}").into(),
    }
}

pub(crate) fn build_frame(
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: FrameId,
    info: SurfaceInfo,
    resources: &[reel_ui::resources::ResourceLease],
    game: Option<&Game>,
) -> Result<Option<(RenderFrame, Option<RecordedProjection>)>, Error> {
    let (source, mut projection, images, transitions) = {
        let _recording = reel_core::profile::Scope::new(reel_core::profile::Phase::Record);
        if let Some(game) = game {
            let Some((source, receipt)) = game.record(bridge, root, id)? else {
                return Ok(None);
            };
            (
                source,
                Some(receipt),
                game.image_resources(),
                game.transition_resources(),
            )
        } else {
            (
                bridge.record(id).map_err(record_failure)?,
                None,
                &[][..],
                &[][..],
            )
        }
    };
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Compile);
    let snapshot = reel_ui::resources::ResourceSnapshot::capture(
        resources
            .iter()
            .chain(images)
            .chain(transitions)
            .cloned()
            .map(Ok),
    )
    .map_err(|error| -> Error {
        use reel_ui::resources::ResourceError;
        match error {
            ResourceError::Capacity => Box::new(reel_render::RenderError::ResourcesUnavailable),
            _ => format!("snapshot: {error:?}").into(),
        }
    })?;
    let frame = source
        .compile(
            snapshot,
            FrameInfo {
                logical_size: info
                    .physical_size
                    .map(|size| f64::from(size) / info.scale_factor),
                physical_size: info.physical_size,
            },
            projection.as_ref().map_or(&[], |p| p.frame_transitions()),
        )
        .map_err(build_failure)?;
    if let Some(receipt) = &mut projection {
        receipt.frame_transitions.clear();
    }
    Ok(Some((frame, projection)))
}

#[cfg(test)]
mod tests {
    use super::{INTERACTIVE_SLICE_BUDGET_NS, REPLAY_SLICE_BUDGET_NS, frame_slice_budget};

    #[test]
    fn frame_slice_budget_adapts_between_interactive_and_replay_modes() {
        let now = 1_000_000_000;
        let interactive = frame_slice_budget(now, false);
        assert_eq!(
            interactive.deadline_ns,
            Some(now + INTERACTIVE_SLICE_BUDGET_NS)
        );
        assert_eq!(INTERACTIVE_SLICE_BUDGET_NS, 2_000_000);

        let replay = frame_slice_budget(now, true);
        assert_eq!(replay.deadline_ns, Some(now + REPLAY_SLICE_BUDGET_NS));
        assert!((12_000_000..=16_000_000).contains(&REPLAY_SLICE_BUDGET_NS));

        let saturated = frame_slice_budget(u64::MAX - 10, true);
        assert_eq!(saturated.deadline_ns, Some(u64::MAX));
    }
}
