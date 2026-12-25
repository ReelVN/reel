//! Linear pixel readback shared by the device color oracles.
use super::{DeviceBackend, Result, r01_fixture};
use reel_core::wake::WakeSignal;
use reel_render::{
    RenderBackend,
    capture::{CaptureBackend, CaptureEncoding},
};
use super::error;
use reel_core::identity::FrameId;
use reel_ui::{
    frame::{FrameInfo, FrameTransition, RenderFrame},
    imaging::record::{Scene, Geometry, Draw},
    kurbo::{Affine, Rect},
    peniko::Color,
};
use std::time::{Duration, Instant};

pub(super) fn fill(scene: &mut Scene, bounds: Rect, rgba: [u8; 4]) {
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]).into(),
        brush_transform: None,
        shape: Geometry::Rect(bounds),
        composite: Default::default(),
    });
}

pub(super) fn frame(
    size: [u32; 2],
    scene: Scene,
    id: u64,
    transitions: &[FrameTransition],
) -> Result<RenderFrame> {
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    let pool = r01_fixture::pool();
    bridge
        .record(FrameId(id))
        .map_err(error)?
        .compile(
            r01_fixture::empty_snapshot(&pool),
            FrameInfo {
                logical_size: size.map(f64::from),
                physical_size: size,
            },
            transitions,
        )
        .map_err(error)
}

pub(super) fn capture(
    renderer: &mut DeviceBackend,
    frame: RenderFrame,
    size: [u32; 2],
) -> Result<Vec<u8>> {
    let pixels = capture_pixels(renderer, frame, size)?;
    let mut result = pixels.rgba.as_slice().to_vec();
    if pixels.encoding == CaptureEncoding::Srgb {
        for pixel in result.chunks_exact_mut(4) {
            for channel in &mut pixel[..3] {
                let value = f64::from(*channel) / 255.;
                let linear = if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                };
                *channel = (linear * 255.).round() as u8;
            }
        }
    }
    Ok(result)
}

pub(super) fn capture_pixels(
    renderer: &mut DeviceBackend,
    frame: RenderFrame,
    size: [u32; 2],
) -> Result<reel_render::capture::CapturedPixels> {
    let pool = r01_fixture::pool();
    let mut capture = renderer.capture(&frame, size, &pool, WakeSignal::new(|| {}))?;
    let start = Instant::now();
    let pixels = loop {
        if let Some(pixels) = renderer.poll_capture(&mut capture, 64 << 10)? {
            break pixels;
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err("color capture timeout".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    drop((capture, frame));
    renderer.poll(&mut Vec::new(), 32)?;
    Ok(pixels)
}
