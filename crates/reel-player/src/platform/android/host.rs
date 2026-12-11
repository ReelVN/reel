//! Host services for a surface sized by Android.
use crate::hal::{DisplayMetrics, Host, PlatformHost, WindowControl};
use reel_core::{
    clock::{Clock, MonoTime, UnixMillis},
    wake::WakeSignal,
    window::{WindowConfiguration, WindowInfo, WindowPlatform, WindowSize},
};
use reel_ui::app::RenderRootSignal;
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use winit::{
    platform::android::activity::{AndroidApp, ndk::native_window::NativeWindow},
    raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
    },
};

// The surface owns the NDK window reference. Suspending the backend releases it
// before Android's TerminateWindow callback returns.
pub(super) struct Window(pub(super) NativeWindow);

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}
impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

pub(super) struct AndroidHost {
    pub(super) wake: WakeSignal,
    pub(super) redraw: Rc<Cell<bool>>,
    pub(super) exit: Rc<Cell<bool>>,
    pub(super) deadline: Option<MonoTime>,
    metrics: DisplayMetrics,
    origin: Instant,
}

impl AndroidHost {
    pub(super) fn new(app: &AndroidApp) -> Self {
        let waker = app.create_waker();
        Self {
            wake: WakeSignal::new(move || waker.wake()),
            redraw: Rc::default(),
            exit: Rc::default(),
            deadline: None,
            metrics: DisplayMetrics {
                physical_size: [0, 0],
                scale_factor: 1.,
            },
            origin: Instant::now(),
        }
    }

    pub(super) fn measure(&mut self, app: &AndroidApp, window: &NativeWindow) {
        self.metrics = DisplayMetrics {
            physical_size: [window.width().max(0) as u32, window.height().max(0) as u32],
            scale_factor: app
                .config()
                .density()
                .map_or(1., |dpi| f64::from(dpi) / 160.),
        };
    }
}

impl Clock for AndroidHost {
    fn monotonic_now(&self) -> MonoTime {
        MonoTime(self.origin.elapsed().as_nanos() as u64)
    }
    fn wall_time(&self) -> Option<UnixMillis> {
        Some(UnixMillis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis()
                .try_into()
                .ok()?,
        ))
    }
}
impl PlatformHost for AndroidHost {
    fn request_redraw(&mut self) {
        self.redraw.set(true);
    }
    fn set_wake_deadline(&mut self, when: Option<MonoTime>) {
        self.deadline = when;
    }
    fn before_present(&mut self) {}
    fn request_exit(&mut self) {
        self.exit.set(true);
    }
}
impl WindowControl for AndroidHost {
    fn window_info(&mut self) -> WindowInfo {
        let [width, height] = self.metrics.physical_size;
        let size = WindowSize {
            width: f64::from(width),
            height: f64::from(height),
        };
        WindowInfo {
            platform: WindowPlatform::Android,
            size,
            windowed_size: size,
            scale_factor: self.metrics.scale_factor,
            fullscreen: true,
            vsync: true,
            resolutions: Arc::from([size]),
            ..WindowInfo::default()
        }
    }
    fn configure_window(&mut self, change: WindowConfiguration) -> Result<bool, String> {
        let [width, height] = self.metrics.physical_size;
        if change.width.is_some_and(|value| value != f64::from(width))
            || change
                .height
                .is_some_and(|value| value != f64::from(height))
            || change.fullscreen == Some(false)
        {
            return Err("Android manages the game surface size".into());
        }
        Ok(true)
    }
    fn window_resized(&mut self) -> bool {
        true
    }
    fn move_pointer(&mut self, _: [f64; 2]) -> Result<bool, String> {
        Ok(false)
    }
}
impl Host for AndroidHost {
    fn display_metrics(&self) -> DisplayMetrics {
        self.metrics
    }
    fn set_title(&mut self, _: &str) {}
    fn set_visible(&mut self, _: bool) {}
    fn wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let wake = self.wake.clone();
        Arc::new(move || wake.wake())
    }
    fn ui_signal_handler(&self) -> impl FnMut(RenderRootSignal) + 'static {
        let redraw = self.redraw.clone();
        let exit = self.exit.clone();
        move |signal| match signal {
            RenderRootSignal::RequestRedraw | RenderRootSignal::RequestAnimFrame => {
                redraw.set(true)
            }
            RenderRootSignal::Exit => exit.set(true),
            _ => {}
        }
    }
}
