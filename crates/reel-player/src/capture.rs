//! Host-independent frame capture and background PNG encoding.
use crate::{session::Game, worker::Worker};
use image::ImageEncoder;
use reel_core::{
    budget::{BudgetCategory, BudgetPool, BudgetTicket, OwnedBytes, QueueLimits},
    identity::Priority,
    wake::WakeSignal,
};
use reel_engine::aside::{
    AdapterError,
    capture::{CaptureId, CaptureRequest},
};
use reel_render::{
    BackendError, FailureKind, PixelDemand,
    capture::{CaptureBackend, CapturedPixels},
};
use reel_ui::frame::RenderFrame;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

struct PngOutput<'a> {
    bytes: Vec<u8>,
    storage: BudgetTicket,
    cancelled: &'a AtomicBool,
}
impl Write for PngOutput<'_> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("capture cancelled"));
        }
        let needed = self
            .bytes
            .len()
            .checked_add(input.len())
            .ok_or_else(|| io::Error::other("capture encoding size overflow"))?;
        if needed > self.bytes.capacity() {
            let capacity = needed.max(self.bytes.capacity().max(8192).saturating_mul(2));
            // Account for both buffers during reallocation, then only the retained capacity.
            self.storage
                .resize(self.bytes.capacity() as u64 + capacity as u64)
                .map_err(|e| io::Error::other(e.message))?;
            self.bytes
                .try_reserve_exact(capacity - self.bytes.len())
                .map_err(io::Error::other)?;
            self.storage
                .resize(self.bytes.capacity() as u64)
                .map_err(|e| io::Error::other(e.message))?;
        }
        self.bytes.extend_from_slice(input);
        Ok(input.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_png(
    pixels: CapturedPixels,
    pool: &BudgetPool,
    cancelled: &AtomicBool,
) -> Result<OwnedBytes, String> {
    let pixels = pixels
        .into_srgb(|| cancelled.load(Ordering::Acquire))
        .map_err(|_| "capture cancelled".to_owned())?;
    let storage = pool.reserve(0).map_err(|e| e.message)?;
    let mut output = PngOutput {
        bytes: Vec::new(),
        storage,
        cancelled,
    };
    image::codecs::png::PngEncoder::new(&mut output)
        .write_image(
            pixels.rgba.as_slice(),
            pixels.size[0],
            pixels.size[1],
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| e.to_string())?;
    OwnedBytes::new(output.bytes, output.storage).map_err(|e| e.reason.message)
}

struct EncodeResult {
    id: CaptureId,
    result: Result<OwnedBytes, String>,
}
enum Phase<C> {
    Waiting,
    WaitingPixels,
    FailedPixels(String),
    Reading(C),
    Encoding,
}
struct Pending<C> {
    request: CaptureRequest,
    frame: RenderFrame,
    size: [u32; 2],
    phase: Phase<C>,
    feedback: Option<reel_ui::frame::FeedbackCapture>,
}
pub struct CaptureService<C> {
    active: Option<Pending<C>>,
    worker: Worker<(CaptureId, CapturedPixels), EncodeResult>,
    pool: BudgetPool,
    wake: WakeSignal,
    readback_bytes_per_poll: u64,
    pixel_demand: Option<(CaptureId, reel_ui::bridge::CandidateKey, PixelDemand)>,
}
impl<C> CaptureService<C> {
    pub fn new(max_bytes: u64, readback_bytes_per_poll: u64, wake: WakeSignal) -> Self {
        let pool = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: u32::MAX,
                max_bytes,
            },
        );
        let encoding_pool = pool.clone();
        let worker = Worker::new(
            QueueLimits {
                max_requests: 1,
                max_bytes,
            },
            wake.clone(),
            move |(id, pixels): (CaptureId, CapturedPixels), cancelled| {
                let result = encode_png(pixels, &encoding_pool, cancelled);
                EncodeResult { id, result }
            },
            |event| event.result = Err("capture cancelled".into()),
        );
        Self {
            active: None,
            worker,
            pool,
            wake,
            readback_bytes_per_poll,
            pixel_demand: None,
        }
    }
    pub fn busy(&self) -> bool {
        self.active.is_some() || !self.worker.is_idle()
    }
    /// Asset recovery and encoding each signal their own completion.
    pub(crate) fn needs_device_poll(&self) -> bool {
        matches!(
            self.active.as_ref().map(|pending| &pending.phase),
            Some(Phase::Waiting | Phase::Reading(_))
        )
    }

    pub(crate) fn take_pixel_demand(
        &mut self,
    ) -> Option<(CaptureId, reel_ui::bridge::CandidateKey, PixelDemand)> {
        self.pixel_demand.take()
    }
    pub(crate) fn waiting_pixels(&self) -> Option<(CaptureId, reel_ui::bridge::CandidateKey)> {
        self.active.as_ref().and_then(|pending| {
            matches!(pending.phase, Phase::WaitingPixels)
                .then(|| (pending.request.id, pending.frame.key()))
        })
    }
    pub(crate) fn pixels_ready(&mut self, id: CaptureId, key: &reel_ui::bridge::CandidateKey) {
        if let Some(active) = &mut self.active
            && active.request.id == id
            && &active.frame.key() == key
            && matches!(active.phase, Phase::WaitingPixels)
        {
            active.phase = Phase::Waiting;
            self.wake.wake();
        }
    }
    pub(crate) fn pixels_failed(
        &mut self,
        id: CaptureId,
        key: &reel_ui::bridge::CandidateKey,
        error: String,
    ) {
        if let Some(active) = &mut self.active
            && active.request.id == id
            && &active.frame.key() == key
            && matches!(active.phase, Phase::WaitingPixels)
        {
            active.phase = Phase::FailedPixels(error);
            self.wake.wake();
        }
    }
    pub(crate) fn cancel(&mut self, backend: &mut impl CaptureBackend<Capture = C>) {
        let Some(active) = self.active.take() else {
            return;
        };
        self.pixel_demand = None;
        match active.phase {
            Phase::Waiting | Phase::WaitingPixels | Phase::FailedPixels(_) => {
                backend.cancel_capture_preparation(&active.frame);
            }
            Phase::Encoding => {
                self.worker.cancel(active.request.id.serial);
            }
            // Dropping the readback releases the consumer. Its device
            // submission holds independent leases until the fence signals.
            Phase::Reading(_) => {}
        }
    }

    pub fn drive<B: CaptureBackend<Capture = C>>(
        &mut self,
        backend: &mut B,
        driver: &mut Game,
        frame: Option<&RenderFrame>,
    ) -> Result<bool, AdapterError> {
        let presentation_ready =
            driver.session.stage_ready() && driver.current_presentation_ready();
        let adapter = &mut driver.session;
        self.wake.acknowledge();
        // Revoke a stale capture before a cooperative poll can start encoding it.
        if let Some(active) = &self.active
            && !adapter.capture_pending(active.request.id)?
        {
            self.cancel(backend);
        }
        let mut changed = false;
        let mut events = Vec::new();
        self.worker.poll(&mut events, 1);
        for event in events {
            if self
                .active
                .as_ref()
                .is_some_and(|p| p.request.id == event.id)
            {
                changed |= matches!(
                    adapter.step(
                        reel_engine::aside::Step::Captured(
                            event.id,
                            event.result.map(|bytes| bytes.into_parts().0),
                        ),
                        || 0
                    )?,
                    reel_engine::aside::Progress::Wake
                );
                self.active = None;
            }
        }
        if self.active.is_none()
            && self.worker.is_idle()
            && presentation_ready
            && let Some(request) = adapter.take_capture_request()?
        {
            if let Some(frame) = frame {
                let original = frame.info().physical_size;
                let size = match (request.width, request.height) {
                    (Some(w), Some(h)) => [w, h],
                    (Some(w), None) => [
                        w,
                        ((u64::from(w) * u64::from(original[1])) / u64::from(original[0]))
                            .max(1)
                            .try_into()
                            .unwrap_or(u32::MAX),
                    ],
                    (None, Some(h)) => [
                        ((u64::from(h) * u64::from(original[0])) / u64::from(original[1]))
                            .max(1)
                            .try_into()
                            .unwrap_or(u32::MAX),
                        h,
                    ],
                    _ => original,
                };
                self.active = Some(Pending {
                    request,
                    frame: frame.clone(),
                    size,
                    phase: Phase::Waiting,
                    feedback: frame.drawing().capture_feedback(),
                });
            } else {
                changed |= matches!(
                    adapter.step(
                        reel_engine::aside::Step::Captured(
                            request.id,
                            Err("capture requires an actually presented frame".into()),
                        ),
                        || 0
                    )?,
                    reel_engine::aside::Progress::Wake
                );
            }
        }
        let Some(active) = &mut self.active else {
            return Ok(changed);
        };
        let result = match &mut active.phase {
            Phase::Waiting => {
                match backend.capture(&active.frame, active.size, &self.pool, self.wake.clone()) {
                    Ok(capture) => {
                        active.phase = Phase::Reading(capture);
                        // The submitted readback now owns native input leases.
                        active.feedback = None;
                        Ok(())
                    }
                    Err(error) if error.kind() == FailureKind::Pressure => Ok(()),
                    Err(error) => match error.into_pixel_demand() {
                        Ok(demand) => {
                            self.pixel_demand =
                                Some((active.request.id, active.frame.key(), demand));
                            active.phase = Phase::WaitingPixels;
                            Ok(())
                        }
                        Err(error) => Err(error.to_string()),
                    },
                }
            }
            Phase::WaitingPixels => Ok(()),
            Phase::FailedPixels(error) => Err(error.clone()),
            Phase::Reading(capture) => {
                match backend.poll_capture(capture, self.readback_bytes_per_poll) {
                    Ok(Some(pixels)) => {
                        let bytes = pixels.rgba.ticket().bytes();
                        // The single encoder slot is drained before accepting
                        // another capture, even across session changes.
                        match self.worker.accept(
                            active.request.id.serial,
                            (active.request.id, pixels),
                            bytes,
                            Priority::Visible,
                        ) {
                            Ok(()) => {
                                active.phase = Phase::Encoding;
                                Ok(())
                            }
                            Err(error) => Err(error.reason.message),
                        }
                    }
                    Ok(None) => Ok(()),
                    Err(error) => Err(error.to_string()),
                }
            }
            Phase::Encoding => Ok(()),
        };
        if let Err(error) = result {
            let id = active.request.id;
            self.cancel(backend);
            changed |= matches!(
                adapter.step(reel_engine::aside::Step::Captured(id, Err(error)), || 0)?,
                reel_engine::aside::Progress::Wake
            );
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_render::capture::CaptureEncoding;

    #[test]
    fn worker_png_preserves_linear_conversion_and_budget_on_cancel() {
        let pool = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: 8,
                max_bytes: 1 << 20,
            },
        );
        let make = || {
            let bytes: Vec<u8> = (0..=255).flat_map(|v| [v, 255 - v, v ^ 0x55, v]).collect();
            let ticket = pool.reserve(bytes.capacity() as u64).unwrap();
            CapturedPixels {
                size: [256, 1],
                rgba: OwnedBytes::new(bytes, ticket).unwrap(),
                encoding: CaptureEncoding::Linear,
            }
        };
        let cancel = AtomicBool::new(false);
        let png = encode_png(make(), &pool, &cancel).unwrap();
        let rgba = image::load_from_memory(png.as_slice()).unwrap().to_rgba8();
        for (i, pixel) in rgba.pixels().enumerate() {
            for (channel, input) in [i as u8, 255 - i as u8, (i as u8) ^ 0x55]
                .into_iter()
                .enumerate()
            {
                let x = f32::from(input) / 255.;
                let srgb = if x <= 0.0031308 {
                    12.92 * x
                } else {
                    1.055 * x.powf(1. / 2.4) - 0.055
                };
                assert_eq!(pixel[channel], (srgb.clamp(0., 1.) * 255.).round() as u8);
            }
            assert_eq!(pixel[3], 255);
        }
        drop(png);
        assert_eq!(pool.usage().bytes, 0);
        cancel.store(true, Ordering::Release);
        assert!(encode_png(make(), &pool, &cancel).is_err());
        assert_eq!(pool.usage().bytes, 0);
    }
}
