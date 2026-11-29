//! Cold uploads, encoded pixels and warm presentations of real prepared artwork.
use super::{
    DeviceBackend, DeviceError, Error, Result, SIZE, color_capture, directory, log, r01_fixture,
    render_contracts,
};
use reel_core::{
    budget::{BudgetCategory, BudgetPool, OwnedBytes, QueueLimits},
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
    texture::{TextureHeader, TexturePayload},
};
use reel_render::{
    AlphaMode, PresentOutcome, RenderBackend, SurfaceInfo, capture::CaptureEncoding,
};
use reel_ui::{
    frame::{FrameBuild, FrameInfo, RenderFrame},
    imaging::record::Scene,
    kurbo::{Affine, Rect},
    resources::{ColorEncoding, ResourceLease, ResourceRegistry},
};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

const FILES: &[&str] = &[
    "published-bg13c",
    "reference-bg13c",
    "auto-bg13c",
    "decoded-bg13c",
    "auto-bg13b",
    "decoded-bg13b",
];

fn fixture_names(root: &Path) -> Result<Vec<String>> {
    let file = match File::open(root.join("cases.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FILES.iter().map(|name| (*name).to_owned()).collect());
        }
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err("texture codec case list exceeds 4096 bytes".into());
    }
    let names: Vec<String> = serde_json::from_slice(&bytes)?;
    if names.is_empty()
        || names.len() > 16
        || names.iter().any(|name| {
            name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        return Err("texture codec cases require 1..16 portable file stems".into());
    }
    Ok(names)
}

fn error(value: impl std::fmt::Debug) -> Error {
    format!("{value:?}").into()
}

fn load(path: &Path, registry: &mut ResourceRegistry, pool: &BudgetPool) -> Result<ResourceLease> {
    let mut file = File::open(path)?;
    let mut header = [0; TextureHeader::LEN];
    file.read_exact(&mut header)?;
    let header = TextureHeader::decode(&header)?;
    let length = header.payload_len();
    if length > 16 << 20 || file.metadata()?.len() != length + TextureHeader::LEN as u64 {
        return Err("texture codec fixture extent exceeds its bound".into());
    }
    let mut ticket = pool.reserve(length).map_err(error)?;
    let mut bytes = Vec::with_capacity(length as usize);
    ticket.resize(bytes.capacity() as u64).map_err(error)?;
    file.read_to_end(&mut bytes)?;
    let payload = TexturePayload::new(
        header.descriptor(),
        OwnedBytes::new(bytes, ticket).map_err(error)?,
    )?;
    let handle = registry
        .register_texture(
            ResourceVersion {
                key: AssetKey(path.to_string_lossy().into_owned()),
                version: ContentVersion([0; 32]),
            },
            payload,
        )
        .map_err(error)?;
    registry.acquire(handle).map_err(error)
}

fn frame(lease: &ResourceLease, index: u64, pool: &BudgetPool) -> Result<RenderFrame> {
    let size = lease.texture_descriptor().unwrap().layout.logical_size;
    let mut widget = r01_fixture::RecordWidget::new(Scene::new());
    widget.clip = false;
    widget.resource_draws.push((
        lease.clone(),
        Rect::new(0., 0., f64::from(size[0]), f64::from(size[1])),
        Affine::scale_non_uniform(
            f64::from(SIZE[0]) / f64::from(size[0]),
            f64::from(SIZE[1]) / f64::from(size[1]),
        ),
        Default::default(),
    ));
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    let snapshot =
        reel_ui::resources::ResourceSnapshot::capture([Ok(lease.clone())].into_iter(), pool)
            .map_err(error)?;
    let mut build = FrameBuild::new(
        bridge.record(FrameId(index)).map_err(error)?,
        snapshot,
        FrameInfo {
            logical_size: SIZE.map(f64::from),
            physical_size: SIZE,
        },
        r01_fixture::limits(),
        pool,
    )
    .map_err(error)?;
    let mut budget = r01_fixture::step_budget();
    loop {
        let progress = build.step(budget).map_err(error)?;
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.minimum_bytes);
    }
    build.finish().map_err(error)
}

fn present(renderer: &mut DeviceBackend, frame: &RenderFrame) -> Result<f64> {
    let mut pending = VecDeque::new();
    let mut completed = 0;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(10);
    loop {
        match renderer.render_present(frame, || {}) {
            Ok(PresentOutcome::PresentAccepted(id)) if id == frame.frame_id() => {
                pending.push_back(id);
                break;
            }
            Err(DeviceError::Busy) | Ok(PresentOutcome::Preparing) => {
                render_contracts::poll(renderer, &mut pending, &mut completed)?;
                if Instant::now() >= deadline {
                    return Err("codec presentation timeout".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(value) => return Err(format!("unexpected codec presentation: {value:?}").into()),
            Err(error) => return Err(error.into()),
        }
    }
    render_contracts::await_capacity(renderer, &mut pending, &mut completed, 1)?;
    Ok(start.elapsed().as_secs_f64() * 1000.)
}

fn warm(
    renderer: &mut DeviceBackend,
    lease: &ResourceLease,
    pool: &BudgetPool,
) -> Result<serde_json::Value> {
    let mut samples = Vec::with_capacity(60);
    for index in 0..72 {
        let drawing = frame(lease, index + 2, pool)?;
        let elapsed = present(renderer, &drawing)?;
        if index >= 12 {
            samples.push(elapsed);
        }
    }
    samples.sort_by(f64::total_cmp);
    let usage = renderer.usage();
    Ok(
        serde_json::json!({"frames":samples.len(),"completion_ms_p50":samples[30],
        "completion_ms_p95":samples[57],"completion_ms_max":samples[59],
        "resources_bytes":usage.resources,"cached_image_bytes":usage.cached_images,
        "targets_bytes":usage.targets,"transient_bytes":usage.transient,
        "native_memory":format!("{:?}",renderer.native_memory_usage()?)}),
    )
}

pub(super) fn run(renderer: &mut DeviceBackend) -> Result {
    let root = directory().join("texture-codec");
    let names = fixture_names(&root)?;
    let mut reports = Vec::new();
    renderer.set_vsync(false)?;
    for legacy in [true, false] {
        let mode = if legacy { "linear" } else { "srgb" };
        for name in &names {
            renderer.set_legacy_linear_output_for_profiling(legacy)?;
            let pool = BudgetPool::new(
                BudgetCategory::CpuOutput,
                QueueLimits {
                    max_requests: 64,
                    max_bytes: 64 << 20,
                },
            );
            let mut registry = ResourceRegistry::new(4, 65536).map_err(error)?;
            let start = Instant::now();
            let lease = load(
                &root.join(format!("{name}.reel-texture")),
                &mut registry,
                &pool,
            )?;
            let read_ms = start.elapsed().as_secs_f64() * 1000.;
            let drawing = frame(&lease, 1, &pool)?;
            renderer.configure(SurfaceInfo {
                physical_size: SIZE,
                scale_factor: 1.,
                surface_epoch: drawing.surface_epoch(),
                color_encoding: ColorEncoding::Srgb,
                alpha_mode: AlphaMode::Opaque,
            })?;
            let first_present_ms = present(renderer, &drawing)?;
            let start = Instant::now();
            let pixels = color_capture::capture_pixels(renderer, drawing, SIZE)?;
            let capture_ms = start.elapsed().as_secs_f64() * 1000.;
            let mut output = pixels.rgba.as_slice().to_vec();
            if pixels.encoding == CaptureEncoding::Linear {
                for pixel in output.chunks_exact_mut(4) {
                    for value in &mut pixel[..3] {
                        let linear = f64::from(*value) / 255.;
                        let srgb = if linear <= 0.0031308 {
                            linear * 12.92
                        } else {
                            1.055 * linear.powf(1. / 2.4) - 0.055
                        };
                        *value = (srgb * 255.).round() as u8;
                    }
                }
            }
            fs::write(root.join(format!("{mode}-{name}.rgba")), &output)?;
            drop((output, pixels));
            let timings = warm(renderer, &lease, &pool)?;
            log(format_args!(
                "TEXTURE CODEC mode={mode} image={name} first_present_ms={first_present_ms:.3} cached_capture_ms={capture_ms:.3} warm={timings}"
            ));
            reports.push(serde_json::json!({"image":name,"output":mode,"descriptor":lease.texture_descriptor(),
                "file_read_ms":read_ms,"first_upload_and_present_ms":first_present_ms,
                "cached_capture_ms":capture_ms,"warm":timings}));
            fs::write(
                root.join("report.json"),
                serde_json::to_vec_pretty(&reports)?,
            )?;
            drop(lease);
        }
    }
    renderer.set_legacy_linear_output_for_profiling(false)?;
    Ok(())
}
