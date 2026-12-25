//! Opt-in GPU presentation/capture for the existing project scenario host.
//! Uses the production frame compiler, renderer and asynchronous PNG service.
use reel_core::{
    budget::BudgetPool,
    identity::{FrameId, SurfaceEpoch},
    wake::WakeSignal,
};
use reel_player::{
    session::Game,
    assets::{AssetKind, LoadId},
    capture::CaptureService,
    player::PlayerOptions,
};
use reel_render::{
    capture::{CaptureBackend, CapturedPixels},
    gpu::{DeviceGeneration, Gpu, GpuCapture, GpuError, GpuLimits, Renderer},
};
use reel_ui::{
    bridge::{NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome},
    core::{WidgetId, WindowEvent},
    dpi::PhysicalSize,
    frame::{FrameInfo, RenderFrame},
    resources::{ResourceLease, ResourceSnapshot},
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct CaptureStats {
    pub count: u64,
    pub size: [u32; 2],
    pub center: [u8; 4],
    pub right: [u8; 4],
    pub centers: Vec<[u8; 4]>,
}
struct Offscreen {
    renderer: Renderer,
    stats: CaptureStats,
    first_capture_pressure: bool,
    deferred_capture: Option<reel_ui::bridge::CandidateKey>,
}

impl CaptureBackend for Offscreen {
    type Error = GpuError;
    type Capture = GpuCapture;

    fn capture(
        &mut self,
        frame: &RenderFrame,
        size: [u32; 2],
        output: &BudgetPool,
        wake: WakeSignal,
    ) -> Result<GpuCapture, GpuError> {
        if std::mem::take(&mut self.first_capture_pressure) {
            self.deferred_capture = Some(frame.key());
            return Err(GpuError::Busy);
        }
        if let Some(key) = self.deferred_capture.take() {
            assert_eq!(
                key,
                frame.key(),
                "capture must retry the same accepted frame"
            );
        }
        self.renderer.capture(frame, size, output, wake)
    }

    fn cancel_capture_preparation(&mut self, frame: &RenderFrame) {
        self.deferred_capture.take_if(|key| *key == frame.key());
        self.renderer.cancel_capture_preparation(frame);
    }

    fn poll_capture(
        &mut self,
        capture: &mut GpuCapture,
        max_bytes: u64,
    ) -> Result<Option<CapturedPixels>, GpuError> {
        let pixels = self
            .renderer
            .poll_capture(capture, max_bytes)?
            .map(|pixels| pixels.into_srgb(|| false).expect("uncancelled conversion"));
        if let Some(pixels) = &pixels {
            let [width, height] = pixels.size;
            let sample = |x: u32| {
                let start = ((height / 2 * width + x) * 4) as usize;
                pixels.rgba.as_slice()[start..start + 4].try_into().unwrap()
            };
            self.stats.count += 1;
            self.stats.size = pixels.size;
            self.stats.center = sample(width / 2);
            self.stats.right = sample(width * 7 / 8);
            self.stats.centers.push(self.stats.center);
        }
        Ok(pixels)
    }
}

pub struct ScenarioCapture {
    backend: Option<Offscreen>,
    captures: CaptureService<GpuCapture>,
    accepted: Option<RenderFrame>,
    size: Option<[u32; 2]>,
    fonts: BTreeMap<String, ResourceLease>,
    font_requests: BTreeMap<String, LoadId>,
    active_fonts: Vec<String>,
    pending: Option<(RenderFrame, reel_player::session::RecordedProjection)>,
}
impl ScenarioCapture {
    pub fn new(first_capture_pressure: bool) -> Self {
        let gpu = pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            GpuLimits::default(),
        ))
        .expect("GPU scenario presentation requires an available GPU adapter");
        Self::assemble(Some(Offscreen {
            renderer: Renderer::new(gpu),
            stats: CaptureStats::default(),
            first_capture_pressure,
            deferred_capture: None,
        }))
    }
    pub fn cpu() -> Self {
        Self::assemble(None)
    }
    fn assemble(backend: Option<Offscreen>) -> Self {
        Self {
            backend,
            captures: CaptureService::new(
                128 << 20,
                PlayerOptions::default().capture_readback_bytes_per_poll,
                WakeSignal::new(|| {}),
            ),
            accepted: None,
            size: None,
            fonts: BTreeMap::new(),
            font_requests: BTreeMap::new(),
            active_fonts: Vec::new(),
            pending: None,
        }
    }

    pub fn finish(&mut self) {
        if let Some(backend) = &mut self.backend {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while backend.renderer.has_pending() {
                backend.renderer.poll().unwrap();
                assert!(
                    std::time::Instant::now() < deadline,
                    "scenario GPU completion stalled"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    pub fn stats(&self) -> CaptureStats {
        self.backend
            .as_ref()
            .map_or_else(CaptureStats::default, |backend| backend.stats.clone())
    }
    pub fn window_point(
        &self,
        bridge: &PresentationBridge,
        root: WidgetId,
        point: [f64; 2],
    ) -> [f64; 2] {
        let geometry = bridge
            .accepted_key()
            .and_then(|key| bridge.accepted_geometry(key))
            .expect("scenario input requires accepted geometry");
        let transform = geometry
            .get(root)
            .expect("accepted session widget")
            .window_transform;
        let point = transform * reel_ui::kurbo::Point::new(point[0], point[1]);
        [point.x, point.y]
    }

    pub fn new_session(&mut self) {
        self.cancel_pending();
        self.captures = CaptureService::new(
            128 << 20,
            PlayerOptions::default().capture_readback_bytes_per_poll,
            WakeSignal::new(|| {}),
        );
        self.accepted = None;
        self.size = None;
        self.fonts.clear();
        self.font_requests.clear();
        self.active_fonts.clear();
    }
    pub fn cancel_pending(&mut self) {
        if let Some((frame, _)) = self.pending.take()
            && let Some(backend) = &mut self.backend
        {
            backend.renderer.cancel_preparation(&frame);
        }
    }

    pub fn drive(&mut self, driver: &mut Game) -> bool {
        let Some(backend) = &mut self.backend else {
            return false;
        };
        backend.renderer.poll().unwrap();
        if self.captures.busy() || !backend.renderer.has_pending() {
            self.captures
                .drive(backend, driver, self.accepted.as_ref())
                .unwrap()
        } else {
            false
        }
    }

    fn configure(&mut self, driver: &Game, bridge: &mut PresentationBridge) -> bool {
        let settings = driver.session.game_settings();
        let size = settings.canvas_size.unwrap_or([640, 420]);
        if self.size != Some(size) {
            bridge.handle_window_event(WindowEvent::Resize(PhysicalSize::new(size[0], size[1])));
            self.size = Some(size);
        }
        if self.active_fonts == settings.fonts {
            return true;
        }
        let assets = driver.assets();
        self.font_requests.retain(|path, id| {
            if settings.fonts.contains(path) {
                true
            } else {
                assets.cancel(*id);
                false
            }
        });
        self.fonts.retain(|path, _| settings.fonts.contains(path));
        for path in &settings.fonts {
            if self.fonts.contains_key(path) {
                continue;
            }
            self.font_requests
                .entry(path.clone())
                .or_insert_with(|| assets.request(path.clone(), AssetKind::Font).unwrap());
        }
        assets.maintain();
        for path in &settings.fonts {
            let Some(&request) = self.font_requests.get(path) else {
                continue;
            };
            let Some(font) = assets
                .take_ready(request)
                .unwrap_or_else(|error| panic!("font {path}: {error}"))
            else {
                return false;
            };
            self.font_requests.remove(path);
            self.fonts.insert(path.clone(), font);
        }
        let data = settings
            .fonts
            .iter()
            .map(|path| {
                let reel_ui::resources::ResourceView::Font(font) = self.fonts[path].view() else {
                    unreachable!()
                };
                font.clone()
            })
            .collect::<Vec<_>>();
        assert!(
            bridge.set_default_fonts(&data),
            "configured fonts contain no usable font"
        );
        self.active_fonts.clone_from(&settings.fonts);
        true
    }

    pub fn present(
        &mut self,
        runtime: &mut Game,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        frame: u64,
        host_ns: u64,
    ) {
        if self.captures.busy() {
            return;
        }
        let continuing = self.pending.is_some();
        let (candidate, receipt) = if let Some(pending) = self.pending.take() {
            pending
        } else {
            let driver = &mut *runtime;
            if !self.configure(driver, bridge) {
                return;
            }
            let was_runnable = driver.has_runnable_tasks();
            driver.sync(bridge, root).unwrap();
            if !was_runnable && driver.has_runnable_tasks() {
                // A newly measured layout can release callbacks. Internal
                // continuation turns retain their existing producer cadence.
                runtime.wake_input();
            }
            let driver = &runtime;
            let Some((source, receipt)) = driver.record(bridge, root, FrameId(frame)).unwrap()
            else {
                return;
            };
            let leases = self
                .fonts
                .values()
                .chain(driver.image_resources())
                .chain(driver.transition_resources())
                .cloned()
                .map(Ok)
                .collect::<Vec<_>>();
            let resources = ResourceSnapshot::capture(leases.into_iter()).unwrap();
            let size = self.size.unwrap();
            let candidate = source
                .compile(
                    resources,
                    FrameInfo {
                        logical_size: size.map(f64::from),
                        physical_size: size,
                    },
                    receipt.frame_transitions(),
                )
                .unwrap();
            (candidate, receipt)
        };
        let key = candidate.key();
        let frame = candidate.frame_id().0;
        if let Some(backend) = &mut self.backend {
            match backend.renderer.prepare(&candidate) {
                Ok(prepared) => {
                    backend.renderer.submit(prepared).unwrap();
                }
                Err(error)
                    if matches!(error, GpuError::Preparing)
                        || continuing && error.is_retryable() =>
                {
                    self.pending = Some((candidate, receipt));
                    return;
                }
                Err(error) if error.is_retryable() => {
                    bridge.resolve(PresentationNotice::new(
                        key,
                        SurfaceEpoch(1),
                        PresentationOutcome::Skipped,
                    ));
                    return;
                }
                Err(error) => panic!("GPU frame {frame}: {error}"),
            }
        }
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                key,
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(FrameId(frame)),
            )),
            NoticeResult::Accepted
        );
        runtime
            .presented_frame(bridge, &receipt, Some(&candidate), host_ns)
            .unwrap();
        self.accepted = Some(candidate);
    }
}
