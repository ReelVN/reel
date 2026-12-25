//! Typed image work shared by all asset readers.
use super::{DecodePlan, ImageStep, PreparedPixels, Workspace};
use crate::worker::Worker;
use image::{DynamicImage, ImageDecoder as _};
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes, QueueLimits, checked_bytes},
    identity::{Priority, WorkId},
    request_ids::RequestIds,
    result::{Rejected, Terminal},
    texture::TexturePayload,
    wake::WakeSignal,
};
use reel_ui::{
    peniko::{ImageAlphaType, ImageFormat},
    resources::{ColorEncoding, ImageDescriptor, ResourceData, PreparedResource},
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
                workspace: Workspace::Bounded {
                    temporary,
                    with_png_helper,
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
    Copy(PreparedPixels, OwnedBytes),
    Decode {
        size: [u32; 2],
        output: OwnedBytes,
        png_helper: bool,
    },
}

pub(super) enum ImageTask {
    Probe { limit: u64 },
    Pixels { source: PixelSource, reload: bool },
}

struct ImageJob {
    id: WorkId,
    payload: Option<(OwnedBytes, ImageTask)>,
    pool: BudgetPool,
    temporary: u64,
}
impl Drop for ImageJob {
    fn drop(&mut self) {
        self.pool.release(Domain::Decode, self.temporary)
    }
}

pub(super) enum ImageResult {
    Probed(OwnedBytes, DecodePlan),
    Prepared(PreparedResource),
    Reloaded(ResourceData),
}

pub(super) struct ImageEvent {
    pub(super) id: WorkId,
    pub(super) result: Terminal<ImageResult, String>,
}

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
        pool: &BudgetPool,
        temporary: u64,
    ) -> Result<WorkId, Rejected<OwnedBytes>> {
        let output = match &task {
            ImageTask::Pixels {
                source: PixelSource::Copy(_, out) | PixelSource::Decode { output: out, .. },
                ..
            } => out.capacity() as u64,
            _ => 0,
        };
        let bytes = match checked_bytes(&[input.capacity() as u64, output, temporary]) {
            Ok(bytes) => bytes,
            Err(reason) => {
                return Err(Rejected {
                    request: input,
                    reason,
                });
            }
        };
        self.ids.accept(input, |id, input| {
            if let Err(reason) = pool.try_reserve(Domain::Decode, temporary) {
                return Err(Rejected {
                    request: input,
                    reason,
                });
            }
            let job = ImageJob {
                id,
                payload: Some((input, task)),
                pool: pool.clone(),
                temporary,
            };
            self.worker
                .accept(id.0, job, bytes, Priority::Visible)
                .map_err(|mut error| Rejected {
                    request: error.request.payload.take().unwrap().0,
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
    fn run(mut self, cancelled: &AtomicBool) -> ImageEvent {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Decode);
        let id = self.id;
        let (input, task) = self.payload.take().unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancelled.load(Ordering::Acquire) {
                return Err("decode cancelled".into());
            }
            match task {
                ImageTask::Probe { limit } => {
                    let plan = probe(input.as_slice(), limit)?;
                    Ok(ImageResult::Probed(input, plan))
                }
                ImageTask::Pixels { source, reload } => {
                    let resource = source.bind(input, self.temporary, cancelled)?;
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
        temporary: u64,
        cancelled: &AtomicBool,
    ) -> Result<ResourceData, String> {
        match self {
            Self::Transferred(header) => header.bind(input),
            Self::Copy(header, mut output) => {
                output.append(&input.as_slice()[header.header_len()..]);
                header.bind(output)
            }
            Self::Decode {
                size,
                mut output,
                png_helper,
            } => {
                let len = output.capacity();
                decode_artwork(
                    input.as_slice(),
                    temporary,
                    output.append_zeroed(len),
                    png_helper,
                    cancelled,
                )?;
                Ok(rgba8(size, output))
            }
        }
    }
}

impl PreparedPixels {
    fn bind(self, pixels: OwnedBytes) -> Result<ResourceData, String> {
        Ok(match self {
            Self::Raster(header) => rgba8(header.size(), pixels),
            Self::Texture(header) => {
                let payload =
                    TexturePayload::new(header.descriptor(), pixels).map_err(|e| e.to_string())?;
                ResourceData::texture(payload)
            }
        })
    }
}

fn rgba8([width, height]: [u32; 2], pixels: OwnedBytes) -> ResourceData {
    ResourceData::image(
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

fn probe(input: &[u8], limit: u64) -> Result<DecodePlan, String> {
    let (size, temporary) = if let Some(decoder) = jpeg(input)? {
        let info = decoder.info().ok_or("missing JPEG dimensions")?;
        let size = [u32::from(info.width), u32::from(info.height)];
        // zune-jpeg expands MCU rows directly into the resident buffer.
        // Progressive scans additionally retain i16 coefficients for three planes.
        let [stride, rows] = size.map(|n| u64::from(n).next_multiple_of(16));
        let coefficients = if info.sof.is_progressive() {
            stride * rows * 6
        } else {
            0
        };
        (size, stride * 256 + coefficients)
    } else {
        let (decoder, workspace) =
            crate::artwork::decoder(Cursor::new(input), input.len() as u64, limit)?;
        let (w, h) = decoder.dimensions();
        let scratch = if decoder.color_type() == image::ColorType::Rgba8 {
            0
        } else {
            decoder.total_bytes()
        };
        let workspace = if input.starts_with(b"\x89PNG") {
            crate::artwork::direct_png_workspace(w).min(limit.saturating_sub(scratch))
        } else {
            workspace
        };
        (
            [w, h],
            workspace
                .checked_add(scratch)
                .ok_or("image size overflow")?,
        )
    };
    let output = (u64::from(size[0]) * u64::from(size[1]))
        .checked_mul(4)
        .ok_or("image size overflow")?;
    Ok(DecodePlan {
        size,
        output,
        workspace: Workspace::Bounded {
            temporary,
            with_png_helper: None,
        },
    })
}

fn decode_artwork(
    input: &[u8],
    temporary: u64,
    output: &mut [u8],
    allow_png_pipeline: bool,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if let Some(decoded) =
        crate::artwork::decode_png_rows(input, temporary, output, allow_png_pipeline, cancelled)
    {
        return decoded;
    }
    if let Some(decoded) = crate::artwork::decode_qoi(input, output) {
        return decoded;
    }
    if let Some(mut decoder) = jpeg(input)? {
        return decoder.decode_into(output).map_err(|e| e.to_string());
    }
    let (decoder, workspace) =
        crate::artwork::decoder(Cursor::new(input), input.len() as u64, temporary)?;
    let (width, height) = decoder.dimensions();
    let rgba = (u64::from(width) * u64::from(height))
        .checked_mul(4)
        .ok_or("image size overflow")?;
    if rgba != output.len() as u64 || workspace > temporary {
        return Err("image decode limit exceeded".into());
    }
    if decoder.color_type() == image::ColorType::Rgba8 {
        decoder.read_image(output).map_err(|e| e.to_string())
    } else {
        if decoder.total_bytes() > temporary - workspace {
            return Err("image decode limit exceeded".into());
        }
        use image::GenericImageView;
        let decoded = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
        for (dest, (_, _, pixel)) in output
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(decoded.pixels())
        {
            *dest = pixel.0;
        }
        Ok(())
    }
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
