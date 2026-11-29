//! Linear pixel readback shared by the device color oracles.
use super::{DeviceBackend, Result, r01_fixture};
use reel_core::wake::WakeSignal;
use reel_render::{
    RenderBackend,
    capture::{CaptureBackend, CaptureEncoding},
};
use reel_ui::frame::RenderFrame;
use std::time::{Duration, Instant};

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
