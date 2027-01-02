//! Headless offscreen rendering and UI layout-tree inspection driver.
//!
//! Runs a compiled Aside story without creating a desktop window, advances a
//! bounded number of frames so layout and asynchronous assets settle, and
//! optionally captures an sRGB RGBA8 screenshot and/or structured JSON-ready
//! layout tree snapshot.
mod software;

use crate::{
    assets::{AssetKind, Assets, LoadId},
    session::Game,
};
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes},
    clock::MonoTime,
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion, SurfaceEpoch},
};
use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{SliceBudget, StoryState, VmLimits, source::CompiledStory},
    localization::Tables,
};
use reel_ui::{
    app::{GeometryRecord, PresentedGeometryView, RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome},
    core::{DefaultProperties, Widget, WidgetId, WindowEvent},
    dpi::PhysicalSize,
    frame::{FrameInfo, RenderFrame},
    peniko::Blob,
    resources::{ResourceLease, ResourceRegistry, ResourceSnapshot, ResourceView},
    stage::{NodeId, NodeKind, Stage},
    widgets::Canvas,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

/// Default logical viewport width when neither CLI nor project config specifies one.
pub const DEFAULT_WIDTH: u32 = 1280;
/// Default logical viewport height when neither CLI nor project config specifies one.
pub const DEFAULT_HEIGHT: u32 = 720;
/// Default number of frames to advance so initial layout and animations settle.
pub const DEFAULT_SETTLE_FRAMES: u32 = 2;
/// Maximum allowed settle frames to keep headless runs bounded.
pub const MAX_SETTLE_FRAMES: u32 = 600;
/// Maximum allowed viewport dimension in logical pixels.
pub const MAX_VIEWPORT_DIMENSION: u32 = 16_384;
/// Default synthetic frame duration (60 Hz).
pub const DEFAULT_FRAME_STEP_NS: u64 = 16_666_667;

/// Configuration for a headless render and inspection pass.
#[derive(Clone, Debug)]
pub struct HeadlessOptions {
    /// Explicit viewport size in logical pixels (`[width, height]`).
    /// When `None`, uses the story's configured canvas size or `1280x720`.
    pub size: Option<[u32; 2]>,
    /// Number of frames to advance and present (bounded to `1..=600`).
    pub settle_frames: u32,
    /// Monotonic nanosecond step between frames.
    pub frame_step_ns: u64,
    /// Initial story locale.
    pub locale: String,
    /// Whether to rasterize the final frame into RGBA8 sRGB pixels.
    pub capture_pixels: bool,
    /// Whether to extract the laid-out UI/stage tree snapshot.
    pub dump_tree: bool,
    /// Optional fallback font bytes used when the story configures no fonts.
    pub fallback_font: Option<Vec<u8>>,
}

impl Default for HeadlessOptions {
    fn default() -> Self {
        Self {
            size: None,
            settle_frames: DEFAULT_SETTLE_FRAMES,
            frame_step_ns: DEFAULT_FRAME_STEP_NS,
            locale: "en".to_owned(),
            capture_pixels: false,
            dump_tree: false,
            fallback_font: None,
        }
    }
}

/// Which rasterization backend produced the captured pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderBackendKind {
    /// Offscreen GPU capture via `wgpu`.
    Gpu,
    /// Pure-Rust CPU software rasterizer fallback.
    Software,
}

/// Tightly packed sRGB RGBA8 pixel buffer from a headless capture.
#[derive(Clone, Debug)]
pub struct CapturedImage {
    /// Pixel dimensions `[width, height]`.
    pub size: [u32; 2],
    /// Tightly packed RGBA8 sRGB pixels in top-left row order.
    pub rgba: Vec<u8>,
}

/// Viewport dimensions in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LayoutSize {
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
}

/// Computed axis-aligned bounding box in logical stage coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct LayoutBounds {
    /// Left coordinate in logical pixels.
    pub x: f64,
    /// Top coordinate in logical pixels.
    pub y: f64,
    /// Computed width in logical pixels.
    pub width: f64,
    /// Computed height in logical pixels.
    pub height: f64,
}

/// One laid-out stage node in the deterministic JSON tree dump.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LayoutNode {
    /// Stable stage node identifier.
    pub id: u64,
    /// Canonical node kind (e.g. `"stack"`, `"text"`, `"button"`, `"image"`).
    pub kind: &'static str,
    /// Whether the node is visible.
    pub visible: bool,
    /// Whether the node is enabled for interaction.
    pub enabled: bool,
    /// Node opacity in `[0.0, 1.0]`.
    pub opacity: f64,
    /// Computed layout bounds relative to the stage viewport.
    pub bounds: LayoutBounds,
    /// Text content, button/toggle/radio label, or text-input value when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Image or particle asset source path when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Ordered child nodes.
    pub children: Vec<LayoutNode>,
}

/// Complete laid-out UI/stage tree snapshot.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LayoutTree {
    /// Viewport size used for layout.
    pub viewport: LayoutSize,
    /// Stage revision at capture time.
    pub stage_revision: u64,
    /// Root stage node, if the story mounted a stage.
    pub root: Option<LayoutNode>,
}

/// Output produced by [`render_story`].
#[derive(Clone, Debug)]
pub struct HeadlessRenderResult {
    /// Resolved logical/pixel viewport dimensions `[width, height]`.
    pub size: [u32; 2],
    /// Number of frames presented during the settle pass.
    pub frames_rendered: u32,
    /// Rasterization backend used (or `Software` when no pixel capture was requested).
    pub backend: RenderBackendKind,
    /// Captured RGBA8 sRGB pixels when `capture_pixels` was requested.
    pub pixels: Option<CapturedImage>,
    /// Extracted UI/stage layout tree when `dump_tree` was requested.
    pub tree: Option<LayoutTree>,
}

/// Errors returned by headless rendering.
#[derive(Debug)]
pub enum HeadlessError {
    /// Invalid option value (e.g. zero viewport size or out-of-range frame count).
    InvalidOption(String),
    /// Session or UI initialization failed.
    Setup(String),
    /// The story faulted during execution.
    RuntimeFault(String),
    /// Asset or font loading failed or timed out.
    Asset(String),
    /// Frame recording, compilation, or pixel capture failed.
    Render(String),
}

impl fmt::Display for HeadlessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOption(msg)
            | Self::Setup(msg)
            | Self::RuntimeFault(msg)
            | Self::Asset(msg)
            | Self::Render(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for HeadlessError {}

/// Execute `story` headlessly, settle layout and assets, and optionally capture
/// a screenshot and/or laid-out UI tree.
pub fn render_story(
    story: CompiledStory,
    assets: Assets,
    translations: Arc<Tables>,
    options: &HeadlessOptions,
) -> Result<HeadlessRenderResult, HeadlessError> {
    if let Some([w, h]) = options.size
        && (w == 0 || h == 0 || w > MAX_VIEWPORT_DIMENSION || h > MAX_VIEWPORT_DIMENSION)
    {
        return Err(HeadlessError::InvalidOption(format!(
            "viewport size {w}x{h} must be within 1..={MAX_VIEWPORT_DIMENSION}"
        )));
    }
    if options.settle_frames == 0 || options.settle_frames > MAX_SETTLE_FRAMES {
        return Err(HeadlessError::InvalidOption(format!(
            "frame count {} must be within 1..={MAX_SETTLE_FRAMES}",
            options.settle_frames
        )));
    }

    let reading = Reading::new(SessionId(1), Epoch(1))
        .map_err(|e| HeadlessError::Setup(format!("failed to create reading: {e}")))?;
    let mut game = Game::from_compiled(
        reading,
        story,
        &options.locale,
        VmLimits::default(),
        assets,
        translations,
    )
    .map_err(|e| HeadlessError::Setup(format!("failed to initialize story: {e}")))?;

    let initial_size = options.size.unwrap_or([DEFAULT_WIDTH, DEFAULT_HEIGHT]);
    let session_widget = game.widget().prepare().erased();
    let root_id = session_widget.id();
    let viewport_widget = Canvas::viewport(session_widget).prepare().erased();

    let fallback = options
        .fallback_font
        .as_deref()
        .map(register_fallback_font)
        .transpose()?;
    let fallback_lease = fallback.as_ref().map(|(lease, _)| lease.clone());
    let fallback_blob = fallback.map(|(_, blob)| blob);

    let render_root = RenderRoot::new(
        viewport_widget,
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(initial_size[0], initial_size[1]),
            scale_factor: 1.0,
            default_font: fallback_blob.clone(),
        },
    );
    let mut bridge = PresentationBridge::new(render_root, SurfaceEpoch(1), 4);
    let mut current_size = initial_size;

    let mut fonts: BTreeMap<String, ResourceLease> = BTreeMap::new();
    let mut font_requests: BTreeMap<String, LoadId> = BTreeMap::new();
    let mut active_fonts: Vec<String> = Vec::new();
    let mut last_frame: Option<RenderFrame> = None;
    let mut frames_rendered = 0u32;

    const MAX_TICK_ITERS_PER_FRAME: usize = 50_000;
    let overall_deadline = Instant::now() + Duration::from_secs(30);

    for frame_idx in 1..=u64::from(options.settle_frames) {
        let now = options.frame_step_ns.saturating_mul(frame_idx);
        let mut settled = false;
        for _ in 0..MAX_TICK_ITERS_PER_FRAME {
            if Instant::now() > overall_deadline {
                return Err(HeadlessError::Render(
                    "headless render timed out waiting for story or assets to settle".into(),
                ));
            }
            game.tick(SliceBudget::default(), || now)
                .map_err(|e| HeadlessError::RuntimeFault(format!("story tick failed: {e}")))?;
            if let Some(fault) = game
                .session
                .fault()
                .map_err(|e| HeadlessError::RuntimeFault(e.to_string()))?
            {
                return Err(HeadlessError::RuntimeFault(format!(
                    "story faulted: {fault:?}"
                )));
            }

            let target_size = options.size.unwrap_or_else(|| {
                game.session
                    .game_settings()
                    .canvas_size
                    .unwrap_or([DEFAULT_WIDTH, DEFAULT_HEIGHT])
            });
            if target_size.iter().any(|&d| d == 0 || d > MAX_VIEWPORT_DIMENSION) {
                return Err(HeadlessError::InvalidOption(format!(
                    "story canvas {target_size:?} exceeds the supported viewport"
                )));
            }
            if current_size != target_size {
                bridge.handle_window_event(WindowEvent::Resize(PhysicalSize::new(
                    target_size[0],
                    target_size[1],
                )));
                current_size = target_size;
            }

            let fonts_ready = sync_fonts(
                &game,
                &mut bridge,
                &mut fonts,
                &mut font_requests,
                &mut active_fonts,
                fallback_blob.as_ref(),
            )?;

            game.sync(&mut bridge, root_id)
                .map_err(|e| HeadlessError::Render(format!("stage sync failed: {e}")))?;

            if !fonts_ready || game.images_pending() {
                game.assets().maintain();
                std::thread::yield_now();
                continue;
            }

            let story_done = game.session.state() == StoryState::Finished;
            let wake_ready = story_done
                || game
                    .wake_deadline(MonoTime(now))
                    .is_none_or(|next| next.0 > now);
            if !wake_ready {
                continue;
            }

            if let Some((source, receipt)) = game
                .record(&mut bridge, root_id, FrameId(frame_idx))
                .map_err(|e| HeadlessError::Render(format!("frame record failed: {e}")))?
            {
                let leases = fallback_lease
                    .iter()
                    .chain(fonts.values())
                    .chain(game.image_resources())
                    .chain(game.transition_resources())
                    .cloned()
                    .map(Ok)
                    .collect::<Vec<_>>();
                let resources = ResourceSnapshot::capture(leases.into_iter()).map_err(|e| {
                    HeadlessError::Render(format!("resource snapshot failed: {e:?}"))
                })?;
                let frame = source
                    .compile(
                        resources,
                        FrameInfo {
                            logical_size: current_size.map(f64::from),
                            physical_size: current_size,
                        },
                        receipt.frame_transitions(),
                    )
                    .map_err(|e| {
                        HeadlessError::Render(format!("frame compilation failed: {e:?}"))
                    })?;
                let notice = PresentationNotice::new(
                    frame.key(),
                    SurfaceEpoch(1),
                    PresentationOutcome::Accepted(frame.frame_id()),
                );
                if bridge.resolve(notice) != NoticeResult::Accepted {
                    return Err(HeadlessError::Render(
                        "presentation bridge rejected headless frame".into(),
                    ));
                }
                game.presented_frame(&bridge, &receipt, Some(&frame), now)
                    .map_err(|e| {
                        HeadlessError::Render(format!("presented frame update failed: {e}"))
                    })?;
                last_frame = Some(frame);
                frames_rendered = frames_rendered.saturating_add(1);
                settled = true;
                break;
            }
        }
        if !settled {
            return Err(HeadlessError::Render(format!(
                "story did not settle within {MAX_TICK_ITERS_PER_FRAME} ticks on frame {frame_idx}"
            )));
        }
    }

    let frame = last_frame.ok_or_else(|| {
        HeadlessError::Render("no frame was produced during headless execution".into())
    })?;

    let tree = if options.dump_tree {
        Some(extract_layout_tree(
            game.session.stage(),
            &bridge,
            root_id,
            frame.geometry(),
            current_size,
        ))
    } else {
        None
    };

    let (pixels, backend) = if options.capture_pixels {
        let (rgba, backend) = capture_frame_pixels(&frame, current_size);
        (
            Some(CapturedImage {
                size: current_size,
                rgba,
            }),
            backend,
        )
    } else {
        (None, RenderBackendKind::Software)
    };

    Ok(HeadlessRenderResult {
        size: current_size,
        frames_rendered,
        backend,
        pixels,
        tree,
    })
}

fn register_fallback_font(bytes: &[u8]) -> Result<(ResourceLease, Blob<u8>), HeadlessError> {
    let pool = BudgetPool::new(bytes.len().max(1) as u64);
    let owned = OwnedBytes::new(bytes.to_vec(), &pool, Domain::Image)
        .map_err(|e| HeadlessError::Setup(format!("fallback font budget: {}", e.reason.message)))?;
    let mut registry = ResourceRegistry::new(1)
        .map_err(|e| HeadlessError::Setup(format!("fallback font registry: {e:?}")))?;
    let version = ResourceVersion {
        key: AssetKey("headless-fallback-font".into()),
        version: ContentVersion(*blake3::hash(bytes).as_bytes()),
    };
    let handle = registry
        .register_font(version, owned)
        .map_err(|e| HeadlessError::Setup(format!("fallback font registration: {e:?}")))?;
    let lease = registry
        .acquire(handle)
        .map_err(|e| HeadlessError::Setup(format!("fallback font lease: {e:?}")))?;
    let ResourceView::Font(blob) = lease.view() else {
        return Err(HeadlessError::Setup(
            "fallback font lease view mismatch".into(),
        ));
    };
    let blob = blob.clone();
    Ok((lease, blob))
}

fn sync_fonts(
    game: &Game,
    bridge: &mut PresentationBridge,
    fonts: &mut BTreeMap<String, ResourceLease>,
    font_requests: &mut BTreeMap<String, LoadId>,
    active_fonts: &mut Vec<String>,
    fallback_font: Option<&Blob<u8>>,
) -> Result<bool, HeadlessError> {
    let settings = game.session.game_settings();
    if *active_fonts == settings.fonts {
        return Ok(true);
    }
    let assets = game.assets();
    font_requests.retain(|path, id| {
        if settings.fonts.contains(path) {
            true
        } else {
            assets.cancel(*id);
            false
        }
    });
    fonts.retain(|path, _| settings.fonts.contains(path));
    for path in &settings.fonts {
        if fonts.contains_key(path) {
            continue;
        }
        if !font_requests.contains_key(path) {
            let id = assets
                .request(path.clone(), AssetKind::Font)
                .map_err(|e| HeadlessError::Asset(format!("font {path}: {}", e.message)))?;
            font_requests.insert(path.clone(), id);
        }
    }
    assets.maintain();
    for path in &settings.fonts {
        let Some(&request) = font_requests.get(path) else {
            continue;
        };
        let Some(font) = assets
            .take_ready(request)
            .map_err(|e| HeadlessError::Asset(format!("font {path}: {e}")))?
        else {
            return Ok(false);
        };
        font_requests.remove(path);
        fonts.insert(path.clone(), font);
    }
    let mut data: Vec<Blob<u8>> = settings
        .fonts
        .iter()
        .filter_map(|path| match fonts.get(path)?.view() {
            ResourceView::Font(font) => Some(font.clone()),
            _ => None,
        })
        .collect();
    if data.is_empty()
        && let Some(fallback) = fallback_font
    {
        data.push(fallback.clone());
    }
    if !data.is_empty() {
        bridge.set_default_fonts(&data);
    }
    active_fonts.clone_from(&settings.fonts);
    Ok(true)
}

fn capture_frame_pixels(frame: &RenderFrame, size: [u32; 2]) -> (Vec<u8>, RenderBackendKind) {
    #[cfg(feature = "window")]
    {
        if let Ok(rgba) = try_gpu_capture(frame, size) {
            return (rgba, RenderBackendKind::Gpu);
        }
    }
    (
        software::rasterize_frame(frame, size),
        RenderBackendKind::Software,
    )
}

#[cfg(feature = "window")]
fn try_gpu_capture(frame: &RenderFrame, size: [u32; 2]) -> Result<Vec<u8>, String> {
    use reel_core::{budget::BudgetPool, wake::WakeSignal};
    use reel_render::gpu::{DeviceGeneration, Gpu, GpuLimits, Renderer};

    let instance = wgpu::Instance::default();
    let gpu = pollster::block_on(Gpu::request(
        &instance,
        None,
        DeviceGeneration(1),
        GpuLimits::default(),
    ))
    .map_err(|e| e.to_string())?;
    let mut renderer = Renderer::new(gpu);
    let pool = BudgetPool::new(128 << 20);
    let wake = WakeSignal::new(|| {});
    let mut capture = renderer
        .capture(frame, size, &pool, wake)
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pixels) = renderer
            .poll_capture(&mut capture, u64::MAX)
            .map_err(|e| e.to_string())?
        {
            let srgb = pixels
                .into_srgb(|| false)
                .map_err(|e| e.to_string())?;
            return Ok(srgb.rgba.as_slice().to_vec());
        }
        if Instant::now() > deadline {
            return Err("GPU capture readback timed out".into());
        }
        let _ = renderer.poll();
        std::thread::yield_now();
    }
}

fn extract_layout_tree(
    stage: &Stage,
    bridge: &PresentationBridge,
    root_widget: WidgetId,
    geometry: &PresentedGeometryView,
    viewport: [u32; 2],
) -> LayoutTree {
    let stage_widget = Game::stage_widget(bridge, root_widget);
    let reference = stage_widget.and_then(|id| visible_record(geometry, id));
    let root = stage
        .root()
        .and_then(|id| build_layout_node(stage, bridge, root_widget, geometry, reference, id));
    LayoutTree {
        viewport: LayoutSize {
            width: viewport[0],
            height: viewport[1],
        },
        stage_revision: stage.revision(),
        root,
    }
}

fn visible_record(view: &PresentedGeometryView, id: WidgetId) -> Option<&GeometryRecord> {
    let record = view.get(id)?;
    let mut current = record;
    loop {
        if current.is_stashed {
            return None;
        }
        match current.parent {
            Some(parent) => current = &view[parent],
            None => return Some(record),
        }
    }
}

fn compute_bounds(
    view: &PresentedGeometryView,
    widget: Option<WidgetId>,
    reference: Option<&GeometryRecord>,
) -> LayoutBounds {
    let Some(widget) = widget else {
        return zero_bounds();
    };
    let Some(target) = visible_record(view, widget) else {
        return zero_bounds();
    };
    let transform = if let Some(reference) = reference {
        let det = reference.window_transform.determinant();
        if det.is_finite() && det != 0.0 {
            reference.window_transform.inverse() * target.window_transform
        } else {
            target.window_transform
        }
    } else {
        target.window_transform
    };
    let rect = transform.transform_rect_bbox(target.size.to_rect());
    LayoutBounds {
        x: normalize_f64(rect.x0),
        y: normalize_f64(rect.y0),
        width: normalize_f64(rect.width()),
        height: normalize_f64(rect.height()),
    }
}

fn zero_bounds() -> LayoutBounds {
    LayoutBounds {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }
}

fn normalize_f64(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 {
        0.0
    } else {
        // Round to 4 decimal places for deterministic JSON across platforms.
        let rounded = (v * 10_000.0).round() / 10_000.0;
        if rounded == 0.0 { 0.0 } else { rounded }
    }
}

fn build_layout_node(
    stage: &Stage,
    bridge: &PresentationBridge,
    root_widget: WidgetId,
    geometry: &PresentedGeometryView,
    reference: Option<&GeometryRecord>,
    id: NodeId,
) -> Option<LayoutNode> {
    let node = stage.node(id)?;
    let widget = Game::projected_node(bridge, root_widget, id);
    let bounds = compute_bounds(geometry, widget, reference);
    let children = node
        .children
        .iter()
        .filter_map(|&child_id| {
            build_layout_node(stage, bridge, root_widget, geometry, reference, child_id)
        })
        .collect();
    Some(LayoutNode {
        id: id.0,
        kind: node_kind_name(&node.kind),
        visible: node.props.visible,
        enabled: node.props.enabled,
        opacity: normalize_f64(node.props.opacity),
        bounds,
        text: node_text(&node.kind),
        source: node_source(&node.kind),
        children,
    })
}

fn node_kind_name(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Particles(_) => "particles",
        NodeKind::Text(_) => "text",
        NodeKind::TextInput { .. } => "text_input",
        NodeKind::Button { .. } => "button",
        NodeKind::Slider { .. } => "slider",
        NodeKind::ProgressBar { .. } => "progress_bar",
        NodeKind::Toggle { .. } => "toggle",
        NodeKind::Radio { .. } => "radio",
        NodeKind::ImageStrip(_) => "image_strip",
        NodeKind::Image { .. } => "image",
        NodeKind::Input { .. } => "input",
        NodeKind::Scroll { .. } => "scroll",
        NodeKind::ScrollBar(_) => "scrollbar",
        NodeKind::Camera(_) => "camera",
        NodeKind::CameraPlane { .. } => "camera_plane",
        NodeKind::Popup(_) => "popup",
        NodeKind::Row(_) => "row",
        NodeKind::Column(_) => "column",
        NodeKind::Grid(_) => "grid",
        NodeKind::VirtualList(_) => "virtual_list",
        NodeKind::Stack => "stack",
        NodeKind::Cursor => "cursor",
    }
}

fn node_text(kind: &NodeKind) -> Option<String> {
    match kind {
        NodeKind::Text(text) => Some(text.plain().to_string()),
        NodeKind::TextInput { value, .. } => Some(value.to_string()),
        NodeKind::Button { label, .. }
        | NodeKind::Toggle { label, .. }
        | NodeKind::Radio { label, .. } => label.clone(),
        _ => None,
    }
}

fn node_source(kind: &NodeKind) -> Option<String> {
    match kind {
        NodeKind::Image { source, .. } if !source.is_empty() => Some(source.key().to_owned()),
        NodeKind::Particles(particles) if !particles.source.is_empty() => {
            Some(particles.source.to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::AssetOptions;
    use reel_engine::aside::source;
    use reel_package::resource_target::ResourceTarget;

    #[test]
    fn headless_render_produces_pixels_and_layout_tree() {
        let script = r##"
fn main() {
    stage.replace(
        stack(width: 320, height: 180, background: "#1e3a5f") {
            text("Hello Headless", x: 20, y: 16, font_size: 24, color: "#ffffff");
            button("Continue", x: 20, y: 80, width: 140, height: 40);
        }
    );
}
"##;
        let story = source::compile_story(script, "headless_test", 1, "main").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let assets = Assets::directory(
            AssetOptions::default(),
            ResourceTarget::default().directory(temp.path().to_path_buf()),
        );
        let options = HeadlessOptions {
            size: Some([320, 180]),
            settle_frames: 2,
            capture_pixels: true,
            dump_tree: true,
            fallback_font: Some(crate::TEST_LATIN_FONT.to_vec()),
            ..Default::default()
        };
        let result = render_story(story, assets, Arc::default(), &options).unwrap();
        assert_eq!(result.size, [320, 180]);
        assert_eq!(result.frames_rendered, 2);

        let image = result.pixels.expect("pixels captured");
        assert_eq!(image.size, [320, 180]);
        assert_eq!(image.rgba.len(), 320 * 180 * 4);
        // Verify background color (#1e3a5f) is actually rendered at top-left.
        assert_eq!(&image.rgba[0..4], &[0x1e, 0x3a, 0x5f, 0xff]);

        let tree = result.tree.expect("layout tree extracted");
        assert_eq!(
            tree.viewport,
            LayoutSize {
                width: 320,
                height: 180
            }
        );
        let root = tree.root.expect("root node");
        assert_eq!(root.kind, "stack");
        assert_eq!(root.bounds.width, 320.0);
        assert_eq!(root.bounds.height, 180.0);
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].kind, "text");
        assert_eq!(root.children[0].text.as_deref(), Some("Hello Headless"));
        assert!(root.children[0].bounds.width > 0.0);
        assert!(root.children[0].bounds.height > 0.0);
        assert_eq!(root.children[1].kind, "button");
        assert_eq!(root.children[1].text.as_deref(), Some("Continue"));
        assert_eq!(root.children[1].bounds.x, 20.0);
        assert_eq!(root.children[1].bounds.y, 80.0);
        assert_eq!(root.children[1].bounds.width, 140.0);
        assert_eq!(root.children[1].bounds.height, 40.0);
    }

    #[test]
    fn headless_render_rejects_invalid_viewport_and_frames() {
        let script = "fn main() {}";
        let story = source::compile_story(script, "invalid_opts", 1, "main").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let assets = Assets::directory(
            AssetOptions::default(),
            ResourceTarget::default().directory(temp.path().to_path_buf()),
        );
        let err = render_story(
            story,
            assets,
            Arc::default(),
            &HeadlessOptions {
                size: Some([0, 360]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, HeadlessError::InvalidOption(_)));
    }
}
