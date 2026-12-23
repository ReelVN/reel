//! Offline archive accounting through the production parser and mount.
use anyhow::{Context, Result, ensure};
use reel_core::{
    budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits},
    wake::WakeSignal,
};
use reel_package::archive::{ArchiveIndex, ArchiveKind, ReadScratch, SCRATCH_BYTES};
use reel_player::assets::{ArchiveOverlay, PackIo};
use serde::Serialize;
use serde_json::{Value, json};
use std::{fs, io, path::Path};

const METADATA_POLICY_BYTES: u64 = 32 << 20;
const SHARED_POLICY_BYTES: u64 = 96 << 20;
const HOST_MEASUREMENT_BYTES: u64 = 128 << 20;

#[derive(Clone, Copy, Serialize)]
struct Layout {
    index_record: u64,
    wide_index_record: u64,
    mount_base: u64,
    file_slot: u64,
    volume_slot: u64,
    compressed_workspace: u64,
}

impl Layout {
    fn record_size(self, file_bytes: u64) -> u64 {
        if file_bytes <= u64::from(u32::MAX) {
            self.index_record
        } else {
            self.wide_index_record
        }
    }
}

// Inspect IndexRecord<u32/u64>, MountedIndexes (+ Arc counters), Positioned,
// VolumeIndex and Workspace with the target compiler. See reel-dev/README.md.
const VITA32: Layout = Layout {
    index_record: 56,
    wide_index_record: 72,
    mount_base: 40,
    file_slot: 24,
    volume_slot: 56,
    compressed_workspace: 192,
};

fn host_layout() -> Option<Layout> {
    // Only the fixed-width index records are independent of pointer size.
    // Check these native field layouts against PackIo's actual reservations.
    type VolumeSlot = (ArchiveIndex, BudgetTicket);
    let mount = size_of::<(Vec<VolumeSlot>, BudgetTicket)>() + 2 * size_of::<usize>();
    matches!(usize::BITS, 32 | 64).then_some(Layout {
        mount_base: mount as u64,
        file_slot: size_of::<(fs::File, Option<u64>)>() as u64,
        volume_slot: size_of::<VolumeSlot>() as u64,
        compressed_workspace: size_of::<(ReadScratch, Option<usize>, BudgetTicket)>() as u64,
        ..VITA32
    })
}

#[derive(Serialize)]
struct Volume {
    archive: String,
    kind: &'static str,
    file_bytes: u64,
    entries: u64,
    utf8_path_bytes: u64,
    has_compressed_blocks: bool,
    host_retained_bytes: u64,
    host_admission_calls: Vec<u64>,
    parser_buffer_bytes: u64,
    calibrated_shape: bool,
}

#[derive(Serialize)]
struct HostMount {
    mounted: bool,
    measurement_limit_bytes: u64,
    retained_bytes: Option<u64>,
    peak_bytes: u64,
    peak_complete: bool,
    metadata_tickets: u32,
    temporary_scratch_bytes: u64,
    within_metadata_policy: Option<bool>,
    error: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
struct Projection {
    retained_bytes: u64,
    peak_bytes: u64,
    temporary_scratch_bytes: u64,
}

fn pool(category: BudgetCategory, bytes: u64) -> BudgetPool {
    BudgetPool::new(
        category,
        QueueLimits {
            max_requests: u32::MAX,
            max_bytes: bytes,
        },
    )
}

fn data_root(input: &Path, root: &Path) -> Result<std::path::PathBuf> {
    ensure!(
        root.is_dir(),
        "--resources must name an exported data directory: {}",
        root.display()
    );
    let root = root.canonicalize()?;
    let input = input
        .canonicalize()
        .with_context(|| format!("ASB {}", input.display()))?;
    ensure!(
        input.is_file(),
        "package input is not a file: {}",
        input.display()
    );
    ensure!(
        input.parent() == Some(root.as_path()),
        "the ASB must be directly inside --resources {}",
        root.display()
    );
    Ok(root)
}

fn inspect(path: &Path, root: &Path) -> Result<Volume> {
    let metadata = pool(BudgetCategory::Metadata, HOST_MEASUREMENT_BYTES);
    let mut ticket = metadata
        .reserve(0)
        .map_err(|error| anyhow::anyhow!(error.message))?;
    let mut calls = Vec::new();
    let mut file = fs::File::open(path).with_context(|| format!("archive {}", path.display()))?;
    let file_bytes = file.metadata()?.len();
    let index = ArchiveIndex::read_with_admission(&mut file, |bytes| {
        calls.push(bytes);
        ticket.resize(bytes).map_err(|error| io::Error::other(format!(
            "host archive inspection requires {bytes} bytes (limit {HOST_MEASUREMENT_BYTES}): {}",
            error.message
        )))
    })
    .with_context(|| format!("archive index {}", path.display()))?;
    let entries = index.entries().len() as u64;
    let path_bytes = index
        .entries()
        .map(|entry| entry.path.len() as u64)
        .sum::<u64>();
    let retained = index.capacity_bytes();
    let parser_buffer = (72 * entries + path_bytes).min(64 << 10);
    let calibrated_shape = host_layout().is_some_and(|layout| {
        retained == layout.record_size(file_bytes) * entries + path_bytes
            && calls.as_slice() == [retained + parser_buffer, retained]
    });
    Ok(Volume {
        archive: path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned(),
        kind: match index.kind() {
            ArchiveKind::Resources => "resources",
            ArchiveKind::Text => "text",
        },
        file_bytes,
        entries,
        utf8_path_bytes: path_bytes,
        has_compressed_blocks: index.has_block_entries(),
        host_retained_bytes: retained,
        host_admission_calls: calls,
        parser_buffer_bytes: parser_buffer,
        calibrated_shape,
    })
}

fn measure_mount(paths: &[std::path::PathBuf], limit: u64, policy: u64) -> HostMount {
    let metadata = pool(BudgetCategory::Metadata, limit);
    let temporary = pool(BudgetCategory::Temporary, SCRATCH_BYTES as u64);
    let limits = QueueLimits {
        max_requests: 32,
        max_bytes: 1 << 20,
    };
    let opened = PackIo::open(
        paths.iter().cloned(),
        ArchiveOverlay::None,
        &temporary,
        &metadata,
        limits,
        WakeSignal::new(|| {}),
    );
    let usage = metadata.usage();
    let scratch = temporary.usage().bytes;
    // Keep the actual mount alive through the observation. Its foreground and
    // worker share one immutable index owner; dropping it retires that storage.
    match opened {
        Ok(_mount) => HostMount {
            mounted: true,
            measurement_limit_bytes: limit,
            retained_bytes: Some(usage.bytes),
            peak_bytes: usage.peak_bytes,
            peak_complete: true,
            metadata_tickets: usage.tickets,
            temporary_scratch_bytes: scratch,
            within_metadata_policy: Some(usage.peak_bytes <= policy),
            error: None,
        },
        Err(error) => HostMount {
            mounted: false,
            measurement_limit_bytes: limit,
            retained_bytes: None,
            peak_bytes: usage.peak_bytes,
            peak_complete: false,
            metadata_tickets: usage.tickets,
            temporary_scratch_bytes: scratch,
            within_metadata_policy: None,
            error: Some(error.message),
        },
    }
}

// Mirror only the allocation/admission schedule, never the archive parser.
// Cross-check this schedule against the real host mount before projecting ARM32.
fn grow_mount(
    len: u64,
    capacity: &mut u64,
    slot: u64,
    retained: &mut u64,
    indexes: u64,
    peak: &mut u64,
) {
    if len < *capacity {
        return;
    }
    let next = (*capacity * 2).max(1);
    *peak = (*peak).max(indexes + *retained + next * slot);
    *retained = *retained - *capacity * slot + next * slot;
    *capacity = next;
}

fn project(volumes: &[Volume], layout: Layout) -> Projection {
    let mut storage = layout.mount_base;
    let mut indexes = 0;
    let mut peak = storage;
    let mut file_capacity = 0;
    let mut volume_capacity = 0;
    for (ordinal, volume) in volumes.iter().enumerate() {
        grow_mount(
            ordinal as u64,
            &mut file_capacity,
            layout.file_slot,
            &mut storage,
            indexes,
            &mut peak,
        );
        grow_mount(
            ordinal as u64,
            &mut volume_capacity,
            layout.volume_slot,
            &mut storage,
            indexes,
            &mut peak,
        );
        let bytes = layout.record_size(volume.file_bytes) * volume.entries + volume.utf8_path_bytes;
        peak = peak.max(storage + indexes + bytes + volume.parser_buffer_bytes);
        indexes += bytes;
    }
    let compressed = volumes.iter().any(|volume| volume.has_compressed_blocks);
    if compressed {
        storage += layout.compressed_workspace;
    }
    let retained = storage + indexes;
    Projection {
        retained_bytes: retained,
        peak_bytes: peak.max(retained),
        temporary_scratch_bytes: if compressed { SCRATCH_BYTES as u64 } else { 0 },
    }
}

fn summarize(paths: &[std::path::PathBuf], root: &Path, metadata_policy: u64) -> Result<Value> {
    let volumes = paths
        .iter()
        .map(|path| inspect(path, root))
        .collect::<Result<Vec<_>>>()?;
    let host = measure_mount(paths, HOST_MEASUREMENT_BYTES, metadata_policy);
    let host_schedule_matches = host_layout().is_some_and(|layout| {
        let projected = project(&volumes, layout);
        host.mounted
            && host.retained_bytes == Some(projected.retained_bytes)
            && host.peak_bytes == projected.peak_bytes
            && host.temporary_scratch_bytes == projected.temporary_scratch_bytes
    });
    let calibrated = host_schedule_matches && volumes.iter().all(|volume| volume.calibrated_shape);
    let target = project(&volumes, VITA32);
    let projection = if calibrated {
        json!({
            "available": true,
            "retained_bytes": target.retained_bytes,
            "peak_bytes": target.peak_bytes,
            "temporary_scratch_bytes": target.temporary_scratch_bytes,
            "within_metadata_policy": target.peak_bytes <= metadata_policy,
            "metadata_headroom_at_peak_bytes": metadata_policy.saturating_sub(target.peak_bytes),
            "metadata_over_budget_bytes": target.peak_bytes.saturating_sub(metadata_policy),
            "shared_group_remaining_after_index_bytes": SHARED_POLICY_BYTES.saturating_sub(target.retained_bytes),
            "other_metadata_and_decoded_content_excluded": true
        })
    } else {
        json!({"available": false,
            "reason": "Host capacities/admission schedule did not match the calibrated layout, or the host measurement limit rejected the complete mount."})
    };
    Ok(json!({
        "schema_version": 1,
        "scope": "archive-index accounting only; no payload decoding or device execution",
        "host_pointer_bits": usize::BITS,
        "volumes": volumes,
        "entries": volumes.iter().map(|volume| volume.entries).sum::<u64>(),
        "utf8_path_bytes": volumes.iter().map(|volume| volume.utf8_path_bytes).sum::<u64>(),
        "host_native": host,
        "host_layout_crosscheck": host_schedule_matches,
        "vita32_projection": projection,
        "calibration": {"target": "armv7-sony-vita-newlibeabihf", "layout": VITA32,
            "method": "rustc -Zprint-type-sizes",
            "device_allocator_measurement": false},
        "policies": {"metadata_bytes": metadata_policy,
            "configured_resident_bytes": 64_u64 << 20,
            "shared_metadata_and_decoded_bytes": SHARED_POLICY_BYTES},
        "excluded": ["other live metadata and decoded images/fonts",
            "VM/code, loader transients outside archive admission and thread stacks",
            "native MAIN/CDRAM allocations and GPU/media buffers"]
    }))
}

pub(super) fn report(input: &Path, resources: &Path) -> Result<Value> {
    let root = data_root(input, resources)?;
    let manifest = reel_player::distribution::read_manifest(input)?;
    let context = reel_player::distribution::resource_context(&root, manifest, None);
    ensure!(
        context.loose.is_none(),
        "--resources requires an exported archive-only distribution"
    );
    summarize(&context.packages, &root, METADATA_POLICY_BYTES)
}

#[cfg(test)]
mod tests;
