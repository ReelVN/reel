//! Typed image work shared by all asset readers.
use super::{DecodePlan, ImageStep, PreparedPixels, Workspace};
use crate::worker::Worker;
use image::DynamicImage;
use reel_core::{
    budget::{BudgetTicket, COMPLETION_BYTES, OwnedBytes, QueueLimits, checked_bytes},
    identity::{Priority, WorkId},
    request_ids::RequestIds,
    result::{Rejected, Terminal},
    texture::TexturePayload,
    wake::WakeSignal,
};
use reel_ui::{
    peniko::{ImageAlphaType, ImageFormat},
    resources::{
        ColorEncoding, ImageDescriptor, OwnedResource, PixelReservation, PreparedResource,
    },
};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

pub(super) fn host_threads() -> usize {
    if cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android"
    )) {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    } else {
        1
    }
}

impl ImageStep {
    pub(super) fn size(self) -> Option<[u32; 2]> {
        match self {
            Self::Probe => None,
            Self::Decode(plan) => Some(plan.size),
            Self::Transferred(header) => Some(header.size()),
        }
    }

    pub(super) fn inspect(bytes: &[u8], decode_bytes: u64) -> Result<Self, String> {
        let plan = if let Some(png) = crate::artwork::png_shape(bytes) {
            let (temporary, with_png_helper) = png.workspaces(decode_bytes);
            DecodePlan {
                size: png.size,
                output: png.output,
                workspace: if png.bounded_metadata {
                    Workspace::Bounded {
                        temporary,
                        with_png_helper,
                    }
                } else {
                    Workspace::Exclusive(temporary)
                },
            }
        } else if let Some((size, output)) = crate::artwork::qoi_shape(bytes) {
            DecodePlan {
                size,
                output,
                workspace: Workspace::Bounded {
                    temporary: 0,
                    with_png_helper: None,
                },
            }
        } else if let Some((size, output, temporary)) = crate::artwork::webp_shape(bytes)
            && temporary <= decode_bytes
        {
            DecodePlan {
                size,
                output,
                workspace: Workspace::Bounded {
                    temporary,
                    with_png_helper: None,
                },
            }
        } else if let Some(prepared) = PreparedPixels::parse(bytes) {
            let header = prepared?;
            DecodePlan {
                size: header.size(),
                output: header.payload_len(),
                workspace: Workspace::Prepared(header),
            }
        } else {
            return Ok(Self::Probe);
        };
        Ok(Self::Decode(plan))
    }
}

/// A transferred payload already owns its full CPU output allocation. Only
/// a copy or codec needs a second allocation while its input is alive.
pub(super) enum PixelSource {
    Transferred(PreparedPixels),
    Copy(PreparedPixels, BudgetTicket),
    Decode {
        size: [u32; 2],
        output: BudgetTicket,
        png_helper: bool,
    },
}

pub(super) enum ImageTask {
    Probe,
    Pixels {
        source: PixelSource,
        allocation: PixelReservation,
        reload: bool,
    },
}

struct ImageJob {
    id: WorkId,
    input: OwnedBytes,
    task: ImageTask,
    temporary: BudgetTicket,
    completion: BudgetTicket,
}

pub(super) enum ImageResult {
    Probed(OwnedBytes, DecodePlan),
    Prepared(PreparedResource),
    Reloaded(OwnedResource),
}

pub(super) struct ImageEvent {
    pub(super) id: WorkId,
    pub(super) result: Terminal<ImageResult, String>,
    _completion: BudgetTicket,
}

const _: () = assert!(size_of::<ImageEvent>() as u64 <= COMPLETION_BYTES);

pub(super) struct ImageDecoder {
    worker: Worker<ImageJob, ImageEvent>,
    ids: RequestIds<WorkId>,
    pub(super) parallelism: usize,
}

impl ImageDecoder {
    pub(super) fn new(limits: QueueLimits, wake: WakeSignal, threads: usize) -> Self {
        // Leave half the reported CPU capacity to presentation, IO and
        // audio. Workers start only for admitted jobs.
        let parallelism = (threads / 2).min(limits.max_requests as usize).max(1);
        let worker = Worker::new(limits, wake, ImageJob::run, |event| {
            event.result = Terminal::Cancelled
        })
        .with_parallelism(parallelism);
        Self {
            worker,
            ids: RequestIds::default(),
            parallelism,
        }
    }

    /// A rejected submission returns the only input. Drop all fresh
    /// reservations before the driver retries admission.
    pub(super) fn submit(
        &mut self,
        input: OwnedBytes,
        task: ImageTask,
        temporary: BudgetTicket,
        completion: BudgetTicket,
    ) -> Result<WorkId, Rejected<OwnedBytes>> {
        let (output, metadata) = match &task {
            ImageTask::Probe => (0, 0),
            ImageTask::Pixels { source, .. } => {
                let output = match source {
                    PixelSource::Transferred(_) => 0,
                    PixelSource::Copy(_, ticket) | PixelSource::Decode { output: ticket, .. } => {
                        ticket.bytes()
                    }
                };
                (output, OwnedResource::PIXEL_METADATA_BYTES)
            }
        };
        let bytes = match checked_bytes(&[
            input.ticket().bytes(),
            output,
            metadata,
            temporary.bytes(),
            completion.bytes(),
            size_of::<ImageJob>() as u64,
        ]) {
            Ok(bytes) => bytes,
            Err(reason) => {
                return Err(Rejected {
                    request: input,
                    reason,
                });
            }
        };
        self.ids.accept(input, |id, input| {
            let job = ImageJob {
                id,
                input,
                task,
                temporary,
                completion,
            };
            self.worker
                .accept(id.0, job, bytes, Priority::Visible)
                .map_err(|error| Rejected {
                    request: error.request.input,
                    reason: error.reason,
                })
        })
    }

    pub(super) fn cancel(&mut self, id: WorkId) {
        self.worker.cancel(id.0);
    }

    pub(super) fn collect(&mut self, events: &mut Vec<ImageEvent>, limit: usize) -> bool {
        // A cooperative host advances one job per turn. Native lanes run independently.
        let (_, more) = self.worker.advance(1);
        self.worker.drain_ready(events, limit);
        more || events.len() == limit
    }
}

impl ImageJob {
    fn run(self, cancelled: &AtomicBool) -> ImageEvent {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Decode);
        let Self {
            id,
            task,
            input,
            temporary,
            completion,
        } = self;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancelled.load(Ordering::Acquire) {
                return Err("decode cancelled".into());
            }
            match task {
                ImageTask::Probe => {
                    let plan = probe(input.as_slice(), temporary.bytes())?;
                    Ok(ImageResult::Probed(input, plan))
                }
                ImageTask::Pixels {
                    source,
                    allocation,
                    reload,
                } => {
                    let resource = source.bind(input, allocation, temporary.bytes(), cancelled)?;
                    if reload {
                        return Ok(ImageResult::Reloaded(resource));
                    }
                    if cancelled.load(Ordering::Acquire) {
                        return Err("decode cancelled".into());
                    }
                    Ok(ImageResult::Prepared(resource.prepare()))
                }
            }
        }))
        .unwrap_or_else(|_| Err("image decoder panicked".into()));
        ImageEvent {
            id,
            _completion: completion,
            result: match result {
                Ok(result) => Terminal::Completed(result),
                Err(message) => Terminal::Failed(message),
            },
        }
    }
}

impl PixelSource {
    fn bind(
        self,
        input: OwnedBytes,
        allocation: PixelReservation,
        temporary: u64,
        cancelled: &AtomicBool,
    ) -> Result<OwnedResource, String> {
        match self {
            Self::Transferred(header) => header.bind(input, allocation),
            Self::Copy(header, output) => {
                let data = input.as_slice()[header.header_len()..].to_vec();
                header.bind(owned_pixels(data, output)?, allocation)
            }
            Self::Decode {
                size,
                output,
                png_helper,
            } => {
                let data = decode_artwork(
                    input.as_slice(),
                    temporary,
                    output.bytes(),
                    png_helper,
                    cancelled,
                )?;
                Ok(rgba8(allocation, size, owned_pixels(data, output)?))
            }
        }
    }
}

fn owned_pixels(data: Vec<u8>, mut output: BudgetTicket) -> Result<OwnedBytes, String> {
    output
        .resize(data.capacity() as u64)
        .map_err(|e| e.message)?;
    OwnedBytes::new(data, output).map_err(|e| e.reason.message)
}

impl PreparedPixels {
    fn bind(
        self,
        pixels: OwnedBytes,
        allocation: PixelReservation,
    ) -> Result<OwnedResource, String> {
        Ok(match self {
            Self::Raster(header) => rgba8(allocation, header.size(), pixels),
            Self::Texture(header) => {
                let payload =
                    TexturePayload::new(header.descriptor(), pixels).map_err(|e| e.to_string())?;
                allocation.texture(payload)
            }
        })
    }
}

fn rgba8(
    allocation: PixelReservation,
    [width, height]: [u32; 2],
    pixels: OwnedBytes,
) -> OwnedResource {
    allocation.image(
        ImageDescriptor {
            width,
            height,
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            encoding: ColorEncoding::Srgb,
        },
        pixels,
    )
}

fn probe(input: &[u8], temporary: u64) -> Result<DecodePlan, String> {
    let (size, decoded) = if let Some(decoder) = jpeg(input)? {
        let (width, height) = decoder.dimensions().ok_or("missing JPEG dimensions")?;
        let size = [width as u32, height as u32];
        let decoded = (u64::from(size[0]) * u64::from(size[1]))
            .checked_mul(3)
            .ok_or("image size overflow")?;
        (size, decoded)
    } else {
        let (decoder, workspace) =
            crate::artwork::decoder(Cursor::new(input), input.len() as u64, temporary)?;
        let (width, height) = decoder.dimensions();
        let decoded = decoder
            .total_bytes()
            .checked_add(workspace)
            .ok_or("image size overflow")?;
        ([width, height], decoded)
    };
    DecodePlan::exclusive(size, decoded)
}

impl DecodePlan {
    fn exclusive(size: [u32; 2], decoded: u64) -> Result<Self, String> {
        let output = (u64::from(size[0]) * u64::from(size[1]))
            .checked_mul(4)
            .ok_or("image size overflow")?;
        let minimum = decoded.checked_add(output).ok_or("image size overflow")?;
        Ok(Self {
            size,
            output,
            workspace: Workspace::Exclusive(minimum),
        })
    }
}

fn decode_artwork(
    input: &[u8],
    temporary: u64,
    output: u64,
    allow_png_pipeline: bool,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    if let Some(decoded) =
        crate::artwork::decode_png_rows(input, temporary, output, allow_png_pipeline, cancelled)
    {
        return decoded;
    }
    if let Some(decoded) = crate::artwork::decode_qoi(input, output) {
        return decoded;
    }
    if let Some(mut decoder) = jpeg(input)? {
        // The probe inspected these same immutable bytes and the driver
        // admitted the full JPEG workspace before returning the input.
        let mut data = vec![0; usize::try_from(output).map_err(|_| "image size overflow")?];
        decoder
            .decode_into(&mut data)
            .map_err(|error| error.to_string())?;
        return Ok(data);
    }
    let (decoder, workspace) =
        crate::artwork::decoder(Cursor::new(input), input.len() as u64, temporary)?;
    let (width, height) = decoder.dimensions();
    let rgba = (u64::from(width) * u64::from(height))
        .checked_mul(4)
        .ok_or("image size overflow")?;
    let full_image_fits = decoder
        .total_bytes()
        .checked_add(workspace)
        .and_then(|decoded| decoded.checked_add(rgba))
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

fn jpeg(input: &[u8]) -> Result<Option<zune_jpeg::JpegDecoder<ZCursor<&[u8]>>>, String> {
    if !input.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok(None);
    }
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(input), options);
    decoder
        .decode_headers()
        .map_err(|error| error.to_string())?;
    // zune-jpeg can directly expand YCbCr to RGBA. JPEGs that store RGB
    // components still need image's RGB decoder and channel expansion.
    Ok((decoder.input_colorspace() == Some(ColorSpace::YCbCr)).then_some(decoder))
}

#[test]
fn exclusive_decode_accounts_for_full_workspace_and_rgba_output() {
    let decoded = (1_u64 << 32) + 1;
    let plan = DecodePlan::exclusive([256, 2], decoded).unwrap();
    assert_eq!(plan.output, 2048);
    assert!(matches!(plan.workspace, Workspace::Exclusive(bytes) if bytes == decoded + 2048));
    assert_eq!(
        DecodePlan::exclusive([256, 2], u64::MAX).unwrap_err(),
        "image size overflow"
    );
}
