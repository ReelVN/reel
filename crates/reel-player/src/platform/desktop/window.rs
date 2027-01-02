use super::Mode;
use crate::platform::{native, winit::WinitHost};
#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
use crate::player::build_frame;
use crate::player::{PlayerOptions, PointerKind};
#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
use reel_core::identity::FrameId;
use reel_core::{clock::Clock, wake::WakeSignal};
use reel_render::{
    RenderBackend,
    gpu::{DeviceGeneration, Gpu, GpuError, GpuLimits, WgpuBackend},
};
#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
use reel_ui::frame::RenderFrame;
use reel_ui::{core::*, dpi::PhysicalSize};
use std::{sync::Arc, time::Instant};
use winit::{event_loop::ActiveEventLoop, window::Window};

type Error = Box<dyn std::error::Error>;

/// Desktop windows default to 1 GiB each for textures and render targets,
/// with up to 64 MiB per image upload batch.
fn default_gpu_limits() -> GpuLimits {
    let mut limits = GpuLimits::default();
    if cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    )) {
        limits.resource_bytes = 1 << 30;
        limits.target_bytes = 1 << 30;
        limits.image_upload_bytes_per_prepare = 64 << 20;
    }
    limits
}

// Surface is declared first and explicitly dropped before Window on shutdown/suspend.
pub(crate) struct State {
    pub(crate) player: crate::player::Player<WgpuBackend>,
    instance: wgpu::Instance,
    pub(crate) window: Arc<Window>,
    pub(crate) host: WinitHost,
    pub(crate) modifiers: winit::keyboard::ModifiersState,
    touch: crate::platform::winit::TouchInput,
    input: reel_ui::input::NavigationInput,
    input_origin: Instant,
    input_focused: bool,
    paused_by_focus: bool,
    input_events: Vec<reel_ui::input::NavigationEvent>,
    input_pending: bool,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    gamepads: Option<crate::platform::gamepad::GamepadSource>,
    #[cfg(feature = "diagnostics")]
    pub(crate) zoom: f64,
}
impl State {
    fn assemble(
        player: crate::player::Player<WgpuBackend>,
        instance: wgpu::Instance,
        window: Arc<Window>,
        host: WinitHost,
    ) -> Self {
        let mut state = Self {
            player,
            instance,
            host,
            window,
            modifiers: Default::default(),
            touch: Default::default(),
            input: Default::default(),
            input_origin: Instant::now(),
            input_focused: true,
            paused_by_focus: false,
            input_events: Vec::with_capacity(6),
            input_pending: false,
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            gamepads: None,
            #[cfg(feature = "diagnostics")]
            zoom: 1.,
        };
        state.start_gamepads();

        state
    }
    pub(super) fn new(
        event_loop: &ActiveEventLoop,
        wake: WakeSignal,
        generation: u64,
        mode: Mode,
        options: PlayerOptions,
    ) -> Result<Self, Error> {
        Self::with_limits(
            event_loop,
            wake,
            generation,
            mode,
            options,
            default_gpu_limits(),
        )
    }

    fn with_limits(
        event_loop: &ActiveEventLoop,
        wake: WakeSignal,
        generation: u64,
        mode: Mode,
        options: PlayerOptions,
        limits: GpuLimits,
    ) -> Result<Self, Error> {
        let [width, height] = options
            .logical_size
            .or(options.canvas_size)
            .unwrap_or([1280, 720]);
        let attributes = Window::default_attributes()
            .with_visible(!matches!(mode, Mode::Story(_)))
            .with_title(&options.title)
            .with_inner_size(PhysicalSize::new(width, height));
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::{
                platform::windows::{IconExtWindows, WindowAttributesExtWindows},
                window::Icon,
            };
            // The exporter writes the same PE icon that Explorer displays.
            let icon = Icon::from_resource_name("MAINICON", None).ok();
            attributes
                .with_window_icon(icon.clone())
                .with_taskbar_icon(icon)
        };
        #[cfg(target_os = "linux")]
        let attributes = if let Some(id) = options.desktop_id.as_deref() {
            // Winit uses the same application name for Wayland app_id and X11 WM_CLASS.
            use winit::platform::wayland::WindowAttributesExtWayland;
            attributes.with_name(id, id)
        } else {
            attributes
        };
        let window = Arc::new(event_loop.create_window(attributes)?);
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window.clone())?;
        let gpu = pollster::block_on(Gpu::request(
            &instance,
            Some(&surface),
            DeviceGeneration(generation),
            limits,
        ))?;
        let size = window.inner_size();
        let quality = gpu.quality([size.width.max(1), size.height.max(1)])?;
        if crate::player::diagnostic_trace() {
            eprintln!("adapter={:?}; quality={quality:?}", gpu.adapter.get_info());
        }
        let backend = native::window_backend(gpu, surface);
        let mut host = WinitHost::new(window.clone()).with_event_wake(wake.clone());
        let player = match mode {
            Mode::Story(driver) => {
                let story = native::attach_services(*driver, &options, wake)?;
                crate::player::Player::new(story, backend, &mut host, &options)?
            }
            #[cfg(feature = "diagnostics")]
            Mode::Diagnostic(kind) => {
                crate::player::Player::mount(backend, &mut host, &options, || kind.prepare())?
            }
        };
        Ok(Self::assemble(player, instance, window, host))
    }
    pub(crate) fn recover_device(&mut self) -> Result<(), Error> {
        crate::platform::native::recover_device(
            &mut self.player,
            &mut self.host,
            &self.instance,
            self.window.clone(),
        )
    }
    pub(crate) fn is_suspended(&self) -> bool {
        self.player.backend.surface().is_none()
    }
    pub(crate) fn touch_event(&mut self, touch: winit::event::Touch) -> Result<(), Error> {
        if self.is_suspended() {
            return Ok(());
        }
        let modifiers = ui_events_winit::keyboard::from_winit_modifier_state(self.modifiers);
        if let Some(event) = self
            .touch
            .event(touch, self.window.scale_factor(), modifiers)
        {
            self.dispatch_pointer(event)?;
        }
        Ok(())
    }
    fn start_gamepads(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        if self.gamepads.is_none() {
            use crate::hal::Host;

            let wake = self.host.wake_callback();
            match crate::platform::gamepad::GamepadSource::new(
                std::num::NonZeroUsize::new(256).unwrap(),
                move || wake(),
            ) {
                Ok(source) => self.gamepads = Some(source),
                Err(error) => eprintln!("gamepad backend unavailable: {error}"),
            }
        }
    }
    fn stop_gamepads(&mut self) {
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        {
            self.gamepads = None;
        }
        self.input_pending = false;
    }
    pub(crate) fn input_deadline(&self) -> Option<Instant> {
        if self.input_pending {
            Some(Instant::now())
        } else {
            self.input
                .next_deadline()
                .and_then(|when| self.input_origin.checked_add(when))
        }
    }
    pub(crate) fn tick_gamepads(&mut self) -> Result<(), Error> {
        let now = self.input_origin.elapsed();
        self.input_pending = false;
        // A bounded drain prevents a noisy device from monopolizing a frame.
        // An immediate deadline continues a full batch on the next loop turn.
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        for index in 0..256 {
            let Some(source) = &self.gamepads else {
                break;
            };
            let event = match source.try_event() {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(error) => {
                    eprintln!("gamepad backend stopped: {error}");
                    self.gamepads = None;
                    self.input.cancel(|_| {});
                    self.text_event(TextEvent::Input(reel_ui::input::InputEvent::Cancel))?;
                    self.text_event(TextEvent::Navigation(reel_ui::input::NavigationEvent {
                        action: reel_ui::input::NavigationAction::Confirm,
                        phase: reel_ui::input::ActionPhase::Cancelled,
                        value: 0.,
                    }))?;
                    break;
                }
            };
            if self.input_focused {
                let claimed = self
                    .text_event(TextEvent::Input(event.clone()))?
                    .is_handled();
                self.input_events.clear();
                if claimed && matches!(event, reel_ui::input::InputEvent::Value { .. }) {
                    self.input.cancel(|e| self.input_events.push(e));
                } else {
                    self.input
                        .update(&event, now, |e| self.input_events.push(e))?;
                }
                for i in 0..self.input_events.len() {
                    self.text_event(TextEvent::Navigation(self.input_events[i]))?;
                }
            }
            self.input_pending = index == 255;
        }
        self.input_events.clear();
        self.input.tick(now, |event| self.input_events.push(event));
        for i in 0..self.input_events.len() {
            self.text_event(TextEvent::Navigation(self.input_events[i]))?;
        }
        Ok(())
    }
}

#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
impl State {
    fn build_frame(&mut self) -> Result<RenderFrame, Error> {
        self.player.presentation.frame += 1;
        let info = self.player.presentation.surface_info();
        build_frame(
            &mut self.player.presentation.bridge,
            self.player.root_id,
            FrameId(self.player.presentation.frame),
            info,
            &self.player.resources,
            self.player.content.as_deref(),
        )
        .map(|candidate| candidate.expect("test frame is ready").0)
    }
}

#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
mod tests;
#[cfg(all(
    test,
    feature = "gpu-tests",
    any(target_os = "linux", target_os = "windows")
))]
pub(super) use tests::exercise_native_windows;

impl State {
    fn publish_window_info(&mut self) -> Result<(), Error> {
        self.player.publish_window_info(&mut self.host)
    }
    pub(crate) fn monitor_changed(&mut self) -> Result<(), Error> {
        self.publish_window_info()
    }
    pub(crate) fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) -> Result<(), Error> {
        let metrics = crate::hal::DisplayMetrics {
            physical_size: [size.width, size.height],
            scale_factor: self.window.scale_factor(),
        };
        self.player.resize(&mut self.host, metrics)
    }
    fn invalidate_surface(&mut self, size: winit::dpi::PhysicalSize<u32>) -> Result<(), Error> {
        self.player.invalidate_surface(crate::hal::DisplayMetrics {
            physical_size: [size.width, size.height],
            scale_factor: self.window.scale_factor(),
        })
    }
    #[cfg(feature = "diagnostics")]
    pub(crate) fn invalidate(&mut self) {
        use crate::hal::PlatformHost;

        self.player.invalidate();
        if self.player.needs_redraw() {
            self.host.request_redraw();
        }
    }
    #[cfg(feature = "diagnostics")]
    pub(crate) fn is_diagnostic(&self) -> bool {
        self.player.content.as_deref().is_none()
    }
    pub(crate) fn story_deadline(&self) -> Option<(Instant, crate::session::WakeSource)> {
        let now = self.host.monotonic_now();
        let (deadline, source) = self.player.story_wake(now)?;
        let at = Instant::now().checked_add(std::time::Duration::from_nanos(
            deadline.0.saturating_sub(now.0),
        ))?;
        Some((at, source))
    }
    // Focus suspension leaves the surface intact. A platform suspension
    // takes over the clock until its own resume, even if focus changes.
    fn sync_focus_pause(&mut self) -> Result<(), Error> {
        if self.is_suspended() {
            return Ok(());
        }
        let pause =
            !self.input_focused && self.player.window_state.pause_on_blur && !self.player.closing;
        if pause != self.paused_by_focus {
            if let Some(game) = &mut self.player.content {
                let now = self.host.monotonic_now().0;
                if pause {
                    game.suspend(now)?;
                } else {
                    game.resume(now);
                }
            }
            self.paused_by_focus = pause;
        }
        Ok(())
    }
    pub(crate) fn tick_story(&mut self) -> Result<(), Error> {
        self.sync_focus_pause()?;
        self.player.tick(&mut self.host)?;
        self.sync_focus_pause()
    }
    pub(crate) fn hot_reload(
        &mut self,
        launch: crate::distribution::FileStory,
        wake: WakeSignal,
    ) -> Result<crate::session::HotReloadReport, Error> {
        let crate::distribution::FileStory {
            story,
            files,
            options,
        } = launch;
        let assets = files
            .open()
            .map_err(|error| format!("cannot open reloaded story resources: {error:?}"))?;
        let media = crate::media::desktop_media(assets.clone(), options.media.clone(), wake);
        let translations = options.translations.clone();
        self.player.hot_reload(
            &mut self.host,
            story,
            assets,
            translations,
            &options,
            Some(Box::new(media)),
        )
    }
    #[cfg(all(
        test,
        feature = "gpu-tests",
        any(target_os = "linux", target_os = "windows")
    ))]
    fn apply_game_settings(&mut self) -> Result<bool, Error> {
        self.player.apply_game_settings(&mut self.host)
    }
    pub(crate) fn close(&mut self) -> Result<(), Error> {
        self.stop_gamepads();
        self.input.cancel(|_| {});
        self.player.close()
    }
    pub(crate) fn close_complete(&self) -> bool {
        self.player.close_complete()
    }
    pub(crate) fn exit_requested(&self) -> bool {
        self.player.exit_requested()
    }
    pub(crate) fn poll_completions(&mut self) -> Result<(), GpuError> {
        self.player.poll_completions()
    }
    pub(crate) fn render(&mut self) -> Result<(), Error> {
        native::pace_uploads(
            &mut self.player.backend,
            self.player.window_state.refresh_rate_millihertz,
        );
        match self.player.render(&mut self.host) {
            Err(error)
                if matches!(
                    error.downcast_ref::<GpuError>(),
                    Some(GpuError::Surface(
                        reel_render::gpu::SurfaceFailure::Lost
                            | reel_render::gpu::SurfaceFailure::Outdated
                    ))
                ) =>
            {
                if matches!(
                    error.downcast_ref::<GpuError>(),
                    Some(GpuError::Surface(reel_render::gpu::SurfaceFailure::Lost))
                ) {
                    self.player
                        .backend
                        .resume(self.instance.create_surface(self.window.clone())?);
                }
                // A lost or outdated surface must be replaced even at equal geometry.
                let size = self.window.inner_size();
                self.invalidate_surface(size)?;
                self.player
                    .backend
                    .configure(self.player.presentation.surface_info())?;
                self.resize(size)
            }
            result => result,
        }
    }
    pub(crate) fn redraw_requested(&mut self) -> Result<(), Error> {
        self.player.prepare_redraw(&mut self.host)?;
        if self.player.closing {
            return Ok(());
        }
        self.render()
    }
    pub(crate) fn prepare_initial_frame(&mut self) -> Result<(), Error> {
        if self.player.first_frame_pending && !self.player.closing {
            self.render()?;
        }
        Ok(())
    }
    pub(crate) fn suspend(&mut self) -> Result<(), Error> {
        self.stop_gamepads();
        self.touch.clear();
        self.input.cancel(|_| {});
        self.paused_by_focus = false;
        self.player.suspend(&mut self.host)
    }
    pub(crate) fn resume(&mut self) -> Result<(), Error> {
        self.player
            .backend
            .resume(self.instance.create_surface(self.window.clone())?);
        if self.player.backend.renderer().gpu().check().is_err() {
            self.recover_device()?;
        }
        self.player.resume(&mut self.host)?;
        self.text_event(TextEvent::WindowFocusChange(self.input_focused))?;
        Ok(())
    }
    pub(crate) fn text_event(&mut self, event: TextEvent) -> Result<Handled, Error> {
        let event = self.host.clipboard_paste(&event).unwrap_or(event);
        if let TextEvent::WindowFocusChange(focus) = &event {
            self.input_focused = *focus;
            if *focus && !self.is_suspended() {
                self.start_gamepads();
            }
            if !focus {
                self.stop_gamepads();
                self.input.cancel(|_| {});
                self.touch.clear();
            }
        }
        let handled = self.player.text_event(event)?;
        self.sync_focus_pause()?;
        Ok(handled)
    }
    pub(crate) fn pointer_event(&mut self, kind: PointerKind) -> Result<(), Error> {
        self.player.pointer_event(kind)
    }
    fn dispatch_pointer(&mut self, event: PointerEvent) -> Result<(), Error> {
        self.player.dispatch_pointer(event)
    }
}
