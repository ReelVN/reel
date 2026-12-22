use super::{
    PreparedPixels,
    worker::{Worker, check_completion},
};
use image::DynamicImage;
use reel_core::{
    budget::{BudgetCategory, OwnedBytes, QueueLimits},
    identity::WorkId,
    prepared_raster::RasterHeader,
    queue::{charge, invalid},
    request_ids::RequestIds,
    result::{RejectCode, RejectReason, Rejected, Terminal},
    texture::TextureHeader,
    wake::WakeSignal,
    work::*,
};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};
pub(super) const MAX_IMAGE_WORKERS: usize = if cfg!(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "macos"
)) {
    3
} else {
    1
};

pub(super) fn available_image_threads() -> usize {
    if MAX_IMAGE_WORKERS > 1 {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    } else {
        1
    }
}

const IMAGE_PROBE_NAME: &str = "image.probe";

// Version 1 distinguishes prepared headers and ordinary images by byte length.
pub(super) enum ProbeResult {
    Prepared(PreparedPixels),
    Image {
        size: [u32; 2],
        rgba: u64,
        decoded: u64,
    },
}

impl ProbeResult {
    const IMAGE_LEN: usize = 24;
    pub(super) const MAX_LEN: usize = {
        assert!(RasterHeader::LEN < Self::IMAGE_LEN && Self::IMAGE_LEN < TextureHeader::LEN);
        TextureHeader::LEN
    };

    fn encode_image([width, height]: [u32; 2], rgba: u64, decoded: u64) -> Vec<u8> {
        let mut data = Vec::with_capacity(Self::IMAGE_LEN);
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&height.to_le_bytes());
        data.extend_from_slice(&rgba.to_le_bytes());
        data.extend_from_slice(&decoded.to_le_bytes());
        data
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() == TextureHeader::LEN {
            let header = TextureHeader::decode(bytes).map_err(|e| e.to_string())?;
            return Ok(Self::Prepared(PreparedPixels::Texture(header)));
        }
        if let Ok(bytes) = <&[u8; RasterHeader::LEN]>::try_from(bytes) {
            let header =
                RasterHeader::decode(bytes).ok_or("invalid prepared raster probe result")?;
            return Ok(Self::Prepared(PreparedPixels::Raster(header)));
        }
        if bytes.len() != Self::IMAGE_LEN {
            return Err("invalid image probe result".into());
        }
        Ok(Self::Image {
            size: [
                u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
                u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            ],
            rgba: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            decoded: u64::from_le_bytes(bytes[16..].try_into().unwrap()),
        })
    }
}

pub fn image_probe() -> WorkKind {
    WorkKind {
        name: IMAGE_PROBE_NAME.into(),
        version: 1,
        operation: WorkOperation::Decode,
    }
}
pub fn image_decode() -> WorkKind {
    WorkKind {
        name: "image.rgba8".into(),
        version: 1,
        operation: WorkOperation::Decode,
    }
}
pub struct ImageExecutor {
    worker: Worker<(WorkId, WorkRequest), WorkEvent>,
    ids: RequestIds<WorkId>,
    limits: QueueLimits,
}
impl ImageExecutor {
    pub fn new(limits: QueueLimits, wake: WakeSignal) -> Self {
        Self::with_threads(limits, wake, available_image_threads())
    }

    pub(super) fn with_threads(limits: QueueLimits, wake: WakeSignal, threads: usize) -> Self {
        let parallelism = threads.min(MAX_IMAGE_WORKERS);
        let allow_png_pipeline = threads > parallelism;
        Self {
            worker: Worker::new(
                limits,
                wake,
                move |(id, request): (WorkId, WorkRequest), cancelled| {
                    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Decode);
                    let WorkRequest {
                        kind,
                        input,
                        scope,
                        reservations,
                        ..
                    } = request;
                    let WorkReservations {
                        mut output,
                        temporary,
                        completion,
                    } = reservations;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if cancelled.load(Ordering::Acquire) {
                            return Err("decode cancelled".into());
                        }
                        let probe = kind.name == IMAGE_PROBE_NAME;
                        if let Some(prepared) = PreparedPixels::parse(input.as_slice()) {
                            let prepared = prepared?;
                            let data = if probe {
                                input.as_slice()[..prepared.header_len()].to_vec()
                            } else {
                                if prepared.payload_len() > output.bytes() {
                                    return Err(
                                        "prepared image output reservation too small".into()
                                    );
                                }
                                input.as_slice()[prepared.header_len()..].to_vec()
                            };
                            output
                                .resize(data.capacity() as u64)
                                .map_err(|e| e.message)?;
                            return OwnedBytes::new(data, output).map_err(|e| e.reason.message);
                        }
                        let data = decode_artwork(
                            input.as_slice(),
                            probe,
                            temporary.bytes(),
                            output.bytes(),
                            allow_png_pipeline,
                            cancelled,
                        )?;
                        output
                            .resize(data.capacity() as u64)
                            .map_err(|e| e.message)?;
                        OwnedBytes::new(data, output).map_err(|e| e.reason.message)
                    }))
                    .unwrap_or_else(|_| Err("image decoder panicked".into()));
                    WorkEvent {
                        id,
                        scope,
                        completion,
                        result: match result {
                            Ok(data) => Terminal::Completed(data),
                            Err(message) => Terminal::Failed(WorkError {
                                code: WorkErrorCode::OperationFailed,
                                message,
                            }),
                        },
                    }
                },
                |event| event.result = Terminal::Cancelled,
            )
            .with_parallelism(parallelism),
            ids: RequestIds::default(),
            limits,
        }
    }
}

fn decode_artwork(
    input: &[u8],
    probe: bool,
    temporary: u64,
    output: u64,
    allow_png_pipeline: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    if !probe
        && let Some(decoded) =
            crate::artwork::decode_png_rows(input, temporary, output, allow_png_pipeline, cancelled)
    {
        return decoded;
    }
    if !probe && let Some(decoded) = crate::artwork::decode_qoi(input, output) {
        return decoded;
    }
    if let Some(decoded) = jpeg(input, probe, temporary, output) {
        return decoded;
    }
    let (decoder, workspace) =
        crate::artwork::decoder(Cursor::new(input), input.len() as u64, temporary)?;
    let (width, height) = decoder.dimensions();
    let rgba = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|n| n.checked_mul(4))
        .ok_or("image size overflow")?;
    let decoded = decoder.total_bytes() + workspace;
    if probe {
        return Ok(ProbeResult::encode_image([width, height], rgba, decoded));
    }
    let full_image_fits = decoded
        .checked_add(rgba)
        .is_some_and(|bytes| bytes <= temporary);
    let direct_fits = !full_image_fits
        && crate::artwork::direct_png_workspace(width) <= temporary
        && crate::artwork::is_bounded_rgba8_png(input);
    if rgba > output || !(full_image_fits || direct_fits) {
        return Err("image decode reservation too small".into());
    }
    Ok(DynamicImage::from_decoder(decoder)
        .map_err(|e| e.to_string())?
        .into_rgba8()
        .into_raw())
}

fn jpeg(input: &[u8], probe: bool, temporary: u64, output: u64) -> Option<Result<Vec<u8>, String>> {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    if !input.starts_with(&[0xff, 0xd8, 0xff]) {
        return None;
    }
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(input), options);
    if let Err(error) = decoder.decode_headers() {
        return Some(Err(error.to_string()));
    }
    // zune-jpeg can directly expand YCbCr to RGBA. JPEGs that store RGB
    // components still need image's RGB decoder and channel expansion.
    if decoder.input_colorspace()? != ColorSpace::YCbCr {
        return None;
    }
    let (width, height) = decoder.dimensions()?;
    let size = [width as u32, height as u32];
    let pixels = u64::from(size[0]) * u64::from(size[1]);
    let rgba = pixels * 4;
    let decoded = pixels * 3;
    if probe {
        return Some(Ok(ProbeResult::encode_image(size, rgba, decoded)));
    }
    Some((|| {
        if rgba > output || decoded + rgba > temporary {
            return Err("image decode reservation too small".into());
        }
        let mut data = vec![0; usize::try_from(rgba).map_err(|_| "image size overflow")?];
        decoder
            .decode_into(&mut data)
            .map_err(|error| error.to_string())?;
        Ok(data)
    })())
}

#[allow(
    clippy::result_large_err,
    reason = "rejection returns the owning request without allocating"
)]
impl WorkExecutor for ImageExecutor {
    fn capabilities(&self) -> WorkCaps {
        WorkCaps {
            mode: if cfg!(target_arch = "wasm32") {
                WorkMode::Cooperative
            } else {
                WorkMode::Threaded
            },
            kinds: vec![image_probe(), image_decode()],
            queue: self.limits,
        }
    }
    fn submit(&mut self, request: WorkRequest) -> Result<WorkId, Rejected<WorkRequest>> {
        if request.kind != image_probe() && request.kind != image_decode() {
            return Err(Rejected {
                request,
                reason: RejectReason::new(RejectCode::Unsupported, "unsupported image operation"),
            });
        }
        let checks = check_completion(&request.reservations.completion).and_then(|_| {
            if request.input.ticket().category() != BudgetCategory::CpuInput
                || request.reservations.output.category() != BudgetCategory::CpuOutput
                || request.reservations.temporary.category() != BudgetCategory::Temporary
                || (request.kind == image_probe()
                    && request.reservations.output.bytes() < ProbeResult::IMAGE_LEN as u64)
            {
                return Err(invalid("image input/output/temporary reservations invalid"));
            }
            charge(&[
                request.input.ticket().bytes(),
                request.reservations.output.bytes(),
                request.reservations.temporary.bytes(),
                request.reservations.completion.bytes(),
                request.kind.name.capacity() as u64,
                size_of::<WorkRequest>() as u64,
            ])
        });
        let bytes = match checks {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        self.ids.accept(request, |id, request| {
            let priority = request.priority;
            self.worker
                .accept(id.0, (id, request), bytes, priority)
                .map_err(|error| Rejected {
                    request: error.request.1,
                    reason: error.reason,
                })
        })
    }
    fn promote_visible(&mut self, id: WorkId) {
        self.worker.promote_visible(id.0);
    }
    fn cancel(&mut self, id: WorkId) {
        self.worker.cancel(id.0);
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn advance(&mut self, _: WorkBudget) -> WorkProgress {
        WorkProgress::default()
    }
    #[cfg(target_arch = "wasm32")]
    fn advance(&mut self, budget: WorkBudget) -> WorkProgress {
        // Browser decoders reuse the shared image implementation. Advance a
        // single admitted job per poll so a queue cannot monopolize the host.
        let limit = u32::from(budget.max_units != 0 && budget.max_bytes != 0);
        let (units, has_work) = self.worker.advance(limit);
        WorkProgress {
            units,
            has_work,
            ..WorkProgress::default()
        }
    }
    fn drain(&mut self, out: &mut Vec<WorkEvent>, limit: usize) {
        self.worker.drain(out, limit);
    }
}

#[test]
fn image_probe_v1_preserves_the_external_byte_layout_and_peak() {
    use super::{AssetKind, Load};

    let mut bytes = [
        0, 1, 0, 0, 2, 0, 0, 0, // 256 by 2
        0, 8, 0, 0, 0, 0, 0, 0, // RGBA output
        1, 0, 0, 0, 1, 0, 0, 0, // decoder workspace above 4 GiB
    ];
    let decoded = (1_u64 << 32) + 1;
    assert_eq!(ProbeResult::encode_image([256, 2], 2048, decoded), bytes);
    let mut load = Load::named("sample".into(), AssetKind::Image);
    load.apply_probe(&bytes).unwrap();
    assert_eq!(load.size, [256, 2]);
    assert_eq!(load.output, 2048);
    assert_eq!(load.temporary, decoded + 2048);

    assert!(load.apply_probe(&bytes[..23]).is_err());
    bytes[16..].fill(0xff);
    assert_eq!(load.apply_probe(&bytes).unwrap_err(), "image size overflow");
}
