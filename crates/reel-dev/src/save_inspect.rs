//! Read-only logical save inspection through the player's production storage reader.

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use reel_player::saves::{DirectorySaves, SaveStorage};
use serde_json::{Value, json};
use std::{fs, io, path::PathBuf, time::Instant};

/// CLI options for read-only inspection of committed logical saves.
#[derive(Debug, Args)]
pub struct Options {
    /// Existing directory containing the player's committed .save files.
    #[arg(long, value_name = "DIRECTORY")]
    pub saves: PathBuf,
    /// Inspect only this logical slot identifier; otherwise inspect every listed slot.
    #[arg(long, value_name = "ID")]
    pub slot: Option<String>,
    /// Include named scalar fields and graph references for this native kind.
    #[arg(long, value_name = "KIND")]
    pub native_kind: Vec<String>,
    /// Production reader's maximum decompressed checkpoint and attachment size.
    #[arg(long, default_value_t = 16 << 20, value_parser = clap::value_parser!(u64).range(1..))]
    pub max_snapshot_bytes: u64,
}

/// Print JSON accounting for committed checkpoint records (timings cover offline
/// decode/validation; private Reading controls and opaque native payloads report unavailable).
pub fn report(options: &Options) -> Result<()> {
    ensure!(
        options.saves.is_dir(),
        "save directory does not exist: {}",
        options.saves.display()
    );
    let root = fs::canonicalize(&options.saves)?;
    let storage = DirectorySaves::new(&root, options.max_snapshot_bytes);
    let started = Instant::now();
    let slots = storage.list().map_err(|error| anyhow!(error.to_string()))?;
    let list_us = started.elapsed().as_micros();
    if let Some(requested) = &options.slot {
        ensure!(
            slots.iter().any(|slot| &slot.id == requested),
            "save slot not found: {requested}"
        );
    }
    let mut records = Vec::new();
    let mut failures = 0;
    for slot in slots {
        if options
            .slot
            .as_ref()
            .is_some_and(|requested| requested != &slot.id)
        {
            continue;
        }
        // Match DirectorySaves' logical-key mapping only to stat the file. All
        // metadata, compressed data and checkpoint decoding stay in that reader.
        let file = root.join(format!("{}.save", reel_package::digest(slot.id.as_bytes())));
        let file_bytes = fs::metadata(&file)
            .with_context(|| format!("stat {}", file.display()))?
            .len();
        let started = Instant::now();
        let decoded = storage.read(&slot.id);
        let read_decode_us = started.elapsed().as_micros();
        let mut row = json!({
            "id": slot.id, "title": slot.title, "saved_at": slot.saved_at,
            "has_thumbnail": slot.has_thumbnail, "file": file,
            "file_bytes": file_bytes, "read_decode_us": read_decode_us
        });
        match decoded {
            Ok(record) => {
                let started = Instant::now();
                let inspection = record.values().inspect(&options.native_kind)?;
                let Value::Object(inspection) = serde_json::to_value(inspection)? else {
                    unreachable!("graph inspection serializes as a struct");
                };
                row.as_object_mut().unwrap().extend(inspection);
                row["inspection_us"] = json!(started.elapsed().as_micros());
                row["status"] = json!("decoded");
                row["root"] = serde_json::to_value(record.root())?;
                row["retained_host_bytes"] = json!(record.retained_bytes());
                let mut frames = Vec::new();
                for (index, frame) in record.continuation().frames.iter().enumerate() {
                    let bindings = &record.bindings()[index];
                    frames.push(json!({
                        "index": index, "descriptor": frame,
                        "binding_count": bindings.len(),
                        "bindings": bindings.iter().take(32).collect::<Vec<_>>(),
                        "omitted_bindings": bindings.len().saturating_sub(32)
                    }));
                }
                row["continuation"] = json!({"frame_count": frames.len(), "frames": frames});
                row["reading_controls"] = json!({
                    "available": false,
                    "reason": "CheckpointRecord has no public SavedReading accessor."
                });
                row["native_wait"] = json!({
                    "available": false,
                    "reason": "Logical continuation sites and native resource kinds are reported; executor wait tickets are not exposed."
                });
            }
            Err(error) => {
                failures += 1;
                row["status"] = json!("decode_failed");
                row["error"] = json!(error.to_string());
            }
        }
        records.push(row);
    }
    let output = json!({
        "schema_version": 1, "scope": "read-only-save-inspection", "saves": root,
        "max_snapshot_bytes": options.max_snapshot_bytes, "list_us": list_us,
        "record_count": records.len(), "decode_failures": failures,
        "records": records, "story_executed": false,
        "timing_scope": "read_decode_us includes production file IO, gzip and checkpoint validation; excludes restoration and inspection projection."
    });
    serde_json::to_writer_pretty(io::stdout().lock(), &output)?;
    println!();
    ensure!(
        failures == 0,
        "{failures} save record(s) failed to decode; see JSON report"
    );
    Ok(())
}
