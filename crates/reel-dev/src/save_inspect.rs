//! Read-only logical save inspection through the player's production storage reader.

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use reel_player::saves::{DirectorySaves, SaveStorage};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io, path::PathBuf, time::Instant};

/// Inspect committed saves without constructing a VM, session, or native resources.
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

#[derive(Default, Serialize)]
struct GraphCounts {
    objects: usize,
    object_kinds: BTreeMap<String, usize>,
    values: usize,
    value_kinds: BTreeMap<String, usize>,
    string_bytes: usize,
    byte_payload_bytes: usize,
    state_schemas: usize,
    state_instances: usize,
    observable_objects: usize,
    native_resources: usize,
    native_resource_kinds: BTreeMap<String, usize>,
    native_payload_bytes: usize,
}

/// Print JSON accounting for the production reader's detached checkpoint records.
/// Read/decode timing includes file IO, gzip and validation, not VM restoration.
/// Private Reading controls and opaque native payloads are deliberately not decoded.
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
                // Use the production value's Serialize implementation, not a
                // second checkpoint parser. Release this projection each slot.
                let document = serde_json::to_value(record.values().as_ref())?;
                let counts = graph_counts(&document)?;
                if !options.native_kind.is_empty() {
                    row["native_details"] = native_details(&document, &options.native_kind)?;
                }
                drop(document);
                row["inspection_us"] = json!(started.elapsed().as_micros());
                row["status"] = json!("decoded");
                row["root"] = serde_json::to_value(record.root())?;
                row["retained_host_bytes"] = json!(record.retained_bytes());
                row["graph"] = serde_json::to_value(counts)?;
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

fn graph_string(objects: &[Value], atom: &Value) -> Option<String> {
    let index = atom.get("Object")?.as_u64()? as usize;
    let bytes = objects.get(index)?.get("String")?.as_array()?;
    if bytes.len() > 256 {
        return None;
    }
    let bytes = bytes
        .iter()
        .map(|byte| u8::try_from(byte.as_u64()?).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

fn field_summary(
    atom: &Value,
    objects: &[Value],
    references: &serde_json::Map<String, Value>,
) -> Value {
    if let Some(bits) = atom.get("Float").and_then(Value::as_u64) {
        let number = f64::from_bits(bits);
        return if number.is_finite() {
            json!({"Float": number})
        } else {
            json!({"Float": number.to_string()})
        };
    }
    let Some(index) = atom.get("Object").and_then(Value::as_u64) else {
        return atom.clone();
    };
    let mut summary = json!({"Object": index});
    if let Some(reference) = references.get(&index.to_string()) {
        summary["native_kind"] = reference["kind"].clone();
    }
    if let Some(node) = objects.get(index as usize).and_then(Value::as_object)
        && let Some((kind, contents)) = node.iter().next()
    {
        summary["object_kind"] = json!(kind);
        summary["entries"] = json!(contents.as_array().map(Vec::len));
        if kind == "String"
            && let Some(text) = graph_string(objects, atom)
        {
            summary["string"] = json!(text);
        }
    }
    summary
}

fn native_details(document: &Value, kinds: &[String]) -> Result<Value> {
    let data = document
        .get("data")
        .context("production graph has no data")?;
    let objects = array(data, "objects")?;
    let metadata = document
        .get("metadata")
        .context("production graph has no metadata")?;
    let references = object(metadata, "references")?;
    let instances = object(metadata, "instances")?;
    let schemas = array(metadata, "schemas")?;
    let selected = references
        .iter()
        .filter(|(_, reference)| {
            reference["kind"]
                .as_str()
                .is_some_and(|kind| kinds.iter().any(|selected| selected == kind))
        })
        .map(|(index, reference)| Ok((index.parse::<usize>()?, reference)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let mut incoming = selected
        .keys()
        .map(|index| (*index, (0_usize, Vec::new())))
        .collect::<BTreeMap<_, _>>();
    // Scan incoming edges once, independently of the number of selected resources.
    for (parent_index, parent) in objects.iter().enumerate() {
        let Some(pairs) = parent.get("Table").and_then(Value::as_array) else {
            continue;
        };
        for pair in pairs {
            let pair = pair.as_array().context("invalid graph Table entry")?;
            ensure!(pair.len() == 2, "invalid graph Table entry length");
            let Some(index) = pair[1].get("Object").and_then(Value::as_u64) else {
                continue;
            };
            let Some((count, edges)) = incoming.get_mut(&(index as usize)) else {
                continue;
            };
            *count += 1;
            if edges.len() == 32 {
                continue;
            }
            let schema = instances
                .get(&parent_index.to_string())
                .and_then(Value::as_u64)
                .and_then(|schema| schemas.get(schema as usize))
                .map(|schema| schema["key"].clone());
            edges.push(json!({
                "object": parent_index, "state_schema": schema,
                "field": graph_string(objects, &pair[0])
            }));
        }
    }
    let mut details = Vec::new();
    for (index_number, reference) in selected {
        let node = objects
            .get(index_number)
            .context("production native object is missing")?;
        let mut fields = BTreeMap::new();
        for pair in array(node, "Table")? {
            let pair = pair.as_array().context("invalid native field")?;
            ensure!(pair.len() == 2, "invalid native field length");
            let name = graph_string(objects, &pair[0]).context("invalid native field name")?;
            fields.insert(name, field_summary(&pair[1], objects, references));
        }
        let (incoming_count, edges) = incoming.remove(&index_number).unwrap();
        details.push(json!({
            "object": index_number, "kind": reference["kind"],
            "version": reference["version"], "fields": fields,
            "incoming_table_fields": edges,
            "omitted_incoming_fields": incoming_count.saturating_sub(32)
        }));
    }
    Ok(json!(details))
}

fn array<'a>(value: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    value
        .get(field)
        .and_then(Value::as_array)
        .with_context(|| format!("unsupported production graph representation: {field}"))
}

fn object<'a>(value: &'a Value, field: &str) -> Result<&'a serde_json::Map<String, Value>> {
    value
        .get(field)
        .and_then(Value::as_object)
        .with_context(|| format!("unsupported production graph representation: {field}"))
}

fn count_value(value: &Value, counts: &mut GraphCounts) -> Result<()> {
    let kind = if value.as_str() == Some("Null") {
        "Null"
    } else {
        let variant = value
            .as_object()
            .context("unsupported production graph value")?;
        ensure!(
            variant.len() == 1,
            "unsupported production graph value variant"
        );
        variant.keys().next().unwrap()
    };
    ensure!(
        matches!(kind, "Null" | "Bool" | "Int" | "Float" | "Object"),
        "unsupported production graph value: {kind}"
    );
    counts.values += 1;
    *counts.value_kinds.entry(kind.to_owned()).or_default() += 1;
    Ok(())
}

fn graph_counts(document: &Value) -> Result<GraphCounts> {
    let data = document
        .get("data")
        .context("production graph has no data")?;
    let objects = array(data, "objects")?;
    let mut counts = GraphCounts {
        objects: objects.len(),
        ..Default::default()
    };
    count_value(
        data.get("root").context("production graph has no root")?,
        &mut counts,
    )?;
    for node in objects {
        let variant = node
            .as_object()
            .context("unsupported production graph object")?;
        ensure!(
            variant.len() == 1,
            "unsupported production graph object variant"
        );
        let (kind, contents) = variant.iter().next().unwrap();
        *counts.object_kinds.entry(kind.clone()).or_default() += 1;
        match kind.as_str() {
            "String" => {
                counts.string_bytes += contents.as_array().context("invalid String object")?.len()
            }
            "Bytes" => {
                counts.byte_payload_bytes +=
                    contents.as_array().context("invalid Bytes object")?.len()
            }
            "Array" | "Tuple" => {
                for value in contents.as_array().context("invalid sequence object")? {
                    count_value(value, &mut counts)?;
                }
            }
            "Table" => {
                for pair in contents.as_array().context("invalid Table object")? {
                    let pair = pair.as_array().context("invalid Table entry")?;
                    ensure!(pair.len() == 2, "invalid Table entry length");
                    count_value(&pair[0], &mut counts)?;
                    count_value(&pair[1], &mut counts)?;
                }
            }
            "TypedArray" => {
                for value in array(contents, "values")? {
                    count_value(value, &mut counts)?;
                }
            }
            _ => anyhow::bail!("unsupported production graph object: {kind}"),
        }
    }
    let metadata = document
        .get("metadata")
        .context("production graph has no metadata")?;
    counts.state_schemas = array(metadata, "schemas")?.len();
    counts.state_instances = object(metadata, "instances")?.len();
    counts.observable_objects = array(metadata, "observable")?.len();
    let references = object(metadata, "references")?;
    counts.native_resources = references.len();
    for reference in references.values() {
        let kind = reference
            .get("kind")
            .and_then(Value::as_str)
            .context("production native reference has no kind")?;
        *counts
            .native_resource_kinds
            .entry(kind.to_owned())
            .or_default() += 1;
        counts.native_payload_bytes += array(reference, "payload")?.len();
    }
    Ok(counts)
}
