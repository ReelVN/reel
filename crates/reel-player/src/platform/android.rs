//! One native event loop per Android activity. winit 0.30's desktop loop
//! cannot be recreated in a process and does not forward MainEvent::Destroy.
//! Pump its AndroidApp directly so that Android can finish and restart a game.
mod host;
use super::{native, winit::TouchInput};
use crate::{
    assets::{Assets, PackIo},
    distribution,
    hal::{Host, PlatformHost},
    player::{Player, PlayerOptions},
};
use host::{AndroidHost, Window};
use reel_core::clock::Clock;
use reel_engine::aside::source::CompiledStory;
use reel_render::{
    RenderBackend,
    gpu::{DeviceGeneration, Gpu, GpuError, GpuLimits, SurfaceFailure, WgpuBackend},
};
use reel_ui::core::TextEvent;
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use winit::{
    dpi::PhysicalPosition,
    event::{DeviceId, Force, Touch, TouchPhase},
    platform::android::activity::{
        AndroidApp, InputStatus, MainEvent, PollEvent,
        input::{InputEvent, MotionAction, MotionEvent},
    },
};

type Error = Box<dyn std::error::Error>;

/// A bounded APK entry or a seekable local document owned by the player.
pub use crate::assets::file::File as GameFile;

/// Decoded game and still-open archives ready for the Android event thread.
pub struct LoadedGame {
    story: CompiledStory,
    options: PlayerOptions,
    archives: Vec<(PathBuf, GameFile)>,
}

/// Load a release from package-relative files. Archive ownership transfers to
/// the asset worker when the activity acquires a window.
pub fn load_game(
    saves: PathBuf,
    mut source: impl FnMut(&str) -> io::Result<GameFile>,
) -> io::Result<LoadedGame> {
    let mut open = |path: &Path| source(path.to_str().ok_or(io::ErrorKind::InvalidInput)?);
    let loaded = distribution::load_from(PathBuf::new(), Path::new("game.asb"), None, &mut open)?;
    let mut archives = Vec::with_capacity(loaded.packages.len());
    for path in loaded.packages {
        let file = open(&path)?;
        archives.push((path, file));
    }
    let story = distribution::story_from_package(loaded.package).map_err(io::Error::other)?;
    let options = PlayerOptions {
        catalogs: loaded.catalogs.into(),
        save_directory: Some(saves),
        ..Default::default()
    };
    Ok(LoadedGame {
        story,
        options,
        archives,
    })
}

/// Load the package on a worker while servicing NativeActivity callbacks.
/// The game and GPU stay on the activity thread for their entire lifetime.
pub fn run(
    app: AndroidApp,
    load: impl FnOnce() -> io::Result<LoadedGame> + Send + 'static,
) -> Result<(), Error> {
    let mut host = AndroidHost::new(&app);
    let (sender, ready) = mpsc::sync_channel(1);
    let wake = host.wake.clone();
    std::thread::Builder::new()
        .name("reel-load".into())
        .spawn(move || {
            let result = load();
            if sender.send(result).is_ok() {
                wake.wake();
            }
        })?;
    let mut state = Activity::default();
    let mut timeout = None;
    let mut outcome = Ok(());
    loop {
        app.poll_events(timeout, |event| {
            if !host.exit.get()
                && let PollEvent::Main(event) = event
            {
                outcome = state.event(&app, &mut host, event);
            }
        });
        host.wake.acknowledge();
        if outcome.is_ok() && !host.exit.get() {
            match state.advance(&app, &mut host, &ready) {
                Ok(wait) => timeout = wait,
                Err(error) => outcome = Err(error),
            }
        }
        if outcome.is_err() || host.exit.get() {
            host.request_exit();
            let Some(game) = &mut state.game else {
                return outcome;
            };
            // Keep servicing NativeActivity callbacks while saves and cancelled
            // tasks retire, even if the surface has already gone away.
            match game.shutdown(&mut host) {
                Ok(true) => return outcome,
                Ok(false) => timeout = Some(Duration::from_millis(1)),
                Err(error) => return outcome.and(Err(error)),
            }
        }
    }
}

#[derive(Default)]
struct Activity {
    resumed: bool,
    focused: bool,
    game: Option<RunningGame>,
}

impl Activity {
    fn event(
        &mut self,
        app: &AndroidApp,
        host: &mut AndroidHost,
        event: MainEvent<'_>,
    ) -> Result<(), Error> {
        match event {
            MainEvent::Resume { .. } => self.resumed = true,
            MainEvent::Pause | MainEvent::Stop | MainEvent::TerminateWindow { .. } => {
                if !matches!(event, MainEvent::TerminateWindow { .. }) {
                    self.resumed = false;
                }
                if let Some(game) = &mut self.game
                    && game.attached()
                {
                    game.touch.clear();
                    game.player.suspend(host)?;
                }
            }
            MainEvent::Destroy => host.request_exit(),
            MainEvent::LowMemory => {
                if let Some(game) = &mut self.game {
                    native::memory_warning(&mut game.player);
                }
            }
            MainEvent::GainedFocus | MainEvent::LostFocus => {
                self.focused = matches!(event, MainEvent::GainedFocus);
                if let Some(game) = &mut self.game
                    && game.attached()
                {
                    if !self.focused {
                        game.touch.clear();
                    }
                    game.player
                        .text_event(TextEvent::WindowFocusChange(self.focused))?;
                }
            }
            MainEvent::WindowResized { .. } | MainEvent::ConfigChanged { .. } => {
                if let Some(game) = &mut self.game
                    && game.attached()
                    && let Some(window) = app.native_window()
                {
                    host.measure(app, &window);
                    game.player.resize(host, host.display_metrics())?;
                }
            }
            MainEvent::RedrawNeeded { .. } => host.request_redraw(),
            MainEvent::InputAvailable => self.input(app, host)?,
            _ => {}
        }
        Ok(())
    }

    fn input(&mut self, app: &AndroidApp, host: &AndroidHost) -> Result<(), Error> {
        let mut input = app.input_events_iter()?;
        let mut result = Ok(());
        while input.next(|event| {
            if let InputEvent::MotionEvent(motion) = event
                && let Some(game) = &mut self.game
                && self.focused
                && game.attached()
            {
                result = game.motion(motion, host.display_metrics().scale_factor);
                InputStatus::Handled
            } else {
                // Leave system buttons (including Back and volume) to the activity.
                InputStatus::Unhandled
            }
        }) {
            result?;
            result = Ok(());
        }
        Ok(())
    }

    fn advance(
        &mut self,
        app: &AndroidApp,
        host: &mut AndroidHost,
        ready: &mpsc::Receiver<io::Result<LoadedGame>>,
    ) -> Result<Option<Duration>, Error> {
        if !self.resumed {
            return Ok(None);
        }
        if !self.game.as_ref().is_some_and(RunningGame::attached) {
            let Some(window) = app.native_window() else {
                return Ok(None);
            };
            host.measure(app, &window);
            if let Some(game) = &mut self.game {
                game.resume(host, Window(window))?;
            } else {
                let loaded = match ready.try_recv() {
                    Ok(result) => result?,
                    Err(mpsc::TryRecvError::Empty) => return Ok(None),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("game loader stopped".into());
                    }
                };
                self.game = Some(RunningGame::start(loaded, host, Window(window))?);
            }
            if let Some(game) = &mut self.game {
                game.player
                    .text_event(TextEvent::WindowFocusChange(self.focused))?;
            }
        }
        let Some(game) = &mut self.game else {
            return Ok(None);
        };
        if let Err(error) = game.frame(host) {
            match error.downcast_ref::<GpuError>() {
                Some(GpuError::DeviceLost(_)) => {
                    game.touch.clear();
                    let window = app.native_window().ok_or("game surface disappeared")?;
                    native::recover_device(&mut game.player, host, &game.instance, Window(window))?;
                }
                Some(GpuError::Surface(SurfaceFailure::Lost | SurfaceFailure::Outdated)) => {
                    let window = app.native_window().ok_or("game surface disappeared")?;
                    host.measure(app, &window);
                    game.player.invalidate_surface(host.display_metrics())?;
                    game.player.backend.suspend();
                    game.player
                        .backend
                        .resume(game.instance.create_surface(Window(window))?);
                    game.player
                        .backend
                        .configure(game.player.presentation.surface_info())?;
                    game.player.publish_window_info(host)?;
                    host.request_redraw();
                }
                _ => return Err(error),
            }
        }
        Ok(game.timeout(host))
    }
}

struct RunningGame {
    player: Player<WgpuBackend>,
    instance: wgpu::Instance,
    touch: TouchInput,
}

impl RunningGame {
    fn start(loaded: LoadedGame, host: &mut AndroidHost, window: Window) -> Result<Self, Error> {
        let LoadedGame {
            story,
            options,
            archives,
        } = loaded;
        let assets = Assets::with_io(Default::default(), |limits, wake, temporary, metadata| {
            Ok(Box::new(PackIo::from_files(
                archives, temporary, metadata, limits, wake,
            )?))
        });
        let driver = native::prepare_story(story, &options, assets)?;
        let story = native::attach_services(driver, &options, host.wake.clone())?;
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window)?;
        let gpu = pollster::block_on(Gpu::request(
            &instance,
            Some(&surface),
            DeviceGeneration(1),
            GpuLimits::default(),
        ))?;
        let player = Player::new(story, native::window_backend(gpu, surface), host, &options)?;
        Ok(Self {
            player,
            instance,
            touch: TouchInput::default(),
        })
    }

    fn attached(&self) -> bool {
        self.player.backend.surface().is_some()
    }

    fn resume(&mut self, host: &mut AndroidHost, window: Window) -> Result<(), Error> {
        if self.player.backend.renderer().gpu().check().is_err() {
            native::recover_device(&mut self.player, host, &self.instance, window)?;
        } else {
            self.player
                .backend
                .resume(self.instance.create_surface(window)?);
        }
        self.player.resume(host)
    }

    fn frame(&mut self, host: &mut AndroidHost) -> Result<(), Error> {
        self.player.poll_completions()?;
        self.player.tick(host)?;
        native::pace_uploads(
            &mut self.player.backend,
            self.player.window_state.refresh_rate_millihertz,
        );
        if self.player.exit_requested() || self.player.closing {
            host.request_exit();
        } else if host.redraw.replace(false) {
            self.player.redraw_requested(host)?;
        } else if self.player.needs_redraw() {
            self.player.render(host)?;
        }
        Ok(())
    }

    fn timeout(&self, host: &AndroidHost) -> Option<Duration> {
        if host.exit.get() || host.redraw.get() || host.wake.is_pending() {
            return Some(Duration::ZERO);
        }
        let now = host.monotonic_now();
        let story = self
            .player
            .story_deadline(now)
            .into_iter()
            .chain(host.deadline)
            .min()
            .map(|at| Duration::from_nanos(at.0.saturating_sub(now.0)));
        let completion = native::completion_interval_ms(&self.player).map(Duration::from_millis);
        // ALooper uses signed milliseconds. Round up so a sub-millisecond
        // remainder doesn't spin the event thread until the deadline.
        let wait = story.into_iter().chain(completion).min()?;
        let millis = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128);
        Some(Duration::from_millis(millis as u64))
    }

    fn shutdown(&mut self, host: &mut AndroidHost) -> Result<bool, Error> {
        if !self.player.closing {
            self.player.close()?;
        }
        if self.attached() {
            self.player.backend.suspend();
        }
        if !self.player.close_complete() {
            self.player.tick(host)?;
        }
        Ok(self.player.close_complete())
    }

    fn motion(&mut self, motion: &MotionEvent<'_>, scale: f64) -> Result<(), Error> {
        let phase = match motion.action() {
            MotionAction::Down | MotionAction::PointerDown => TouchPhase::Started,
            MotionAction::Move => TouchPhase::Moved,
            MotionAction::Up | MotionAction::PointerUp => TouchPhase::Ended,
            MotionAction::Cancel => TouchPhase::Cancelled,
            _ => return Ok(()),
        };
        for (index, pointer) in motion.pointers().enumerate() {
            if matches!(phase, TouchPhase::Started | TouchPhase::Ended)
                && index != motion.pointer_index()
            {
                continue;
            }
            // winit device IDs are opaque. Pack both native IDs into the touch ID.
            let id = (u64::from(motion.device_id() as u32) << 32)
                | u64::from(pointer.pointer_id() as u32);
            let touch = Touch {
                device_id: DeviceId::dummy(),
                phase,
                id,
                location: PhysicalPosition::new(f64::from(pointer.x()), f64::from(pointer.y())),
                force: Some(Force::Normalized(f64::from(pointer.pressure()))),
            };
            if let Some(event) = self.touch.event(touch, scale, Default::default()) {
                self.player.dispatch_pointer(event)?;
            }
        }
        Ok(())
    }
}
