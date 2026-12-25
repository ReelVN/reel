//! Read-only inspection through the player's production slot reader.

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use reel_player::saves::{DirectorySaves, SaveStorage};
use serde_json::json;
use std::{fs, io, path::PathBuf, time::Instant};

/// Inspect committed story slots.
#[derive(Debug, Args)]
pub struct Options {
    /// Existing directory containing the player's committed .save files.
    #[arg(long, value_name = "DIRECTORY")]
    pub saves: PathBuf,
    /// Inspect only this logical slot identifier; otherwise inspect every listed slot.
    #[arg(long, value_name = "ID")]
    pub slot: Option<String>,
    /// Maximum decompressed slot and attachment size.
    #[arg(long, default_value_t = 16 << 20, value_parser = clap::value_parser!(u64).range(1..))]
    pub max_slot_bytes: u64,
}

/// Print committed chapter identities, pending sites and retained sizes as JSON.
pub fn report(options: &Options) -> Result<()> {
    ensure!(
        options.saves.is_dir(),
        "save directory does not exist: {}",
        options.saves.display()
    );
    let root = fs::canonicalize(&options.saves)?;
    let storage = DirectorySaves::new(&root, options.max_slot_bytes);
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
        // metadata, compressed data and event decoding stay in that reader.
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
                row["status"] = json!("decoded");
                row["game_id"] = json!(record.game_id);
                row["chapter_id"] = json!(record.chapter_id);
                row["story_ver"] = json!(record.story_ver);
                row["format_ver"] = json!(record.format_ver);
                row["events"] = json!(record.event_count());
                row["pending_site"] = json!(record.pending_site());
                row["history_groups"] = json!(record.history_len());
                row["retained_host_bytes"] = json!(record.retained_bytes());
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
        "schema_version": 2, "scope": "read-only-save-inspection", "saves": root,
        "max_slot_bytes": options.max_slot_bytes, "list_us": list_us,
        "record_count": records.len(), "decode_failures": failures,
        "records": records, "story_executed": false,
        "timing_scope": "read_decode_us covers storage IO, gzip and event format validation."
    });
    serde_json::to_writer_pretty(io::stdout().lock(), &output)?;
    println!();
    ensure!(
        failures == 0,
        "{failures} save record(s) failed to decode; see JSON report"
    );
    Ok(())
}
