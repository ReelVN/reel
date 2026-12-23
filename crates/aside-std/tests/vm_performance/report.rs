//! Comparable samples. Wall time and diagnostic builds are deliberately separate.
use super::runner::Row;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, path::Path, process::Command};

#[derive(Serialize, Deserialize)]
pub struct Report {
    format: u32,
    target: String,
    revision: Option<String>,
    version: String,
    instrumented: bool,
    warmup: u32,
    results: BTreeMap<String, Measurement>,
}

#[derive(Serialize, Deserialize)]
pub struct Measurement {
    size: i64,
    source: String,
    samples: Vec<Sample>,
}

#[derive(Serialize, Deserialize)]
struct Sample {
    elapsed_ns: u64,
    instructions: u64,
    work: u64,
    slices: u64,
    host_entries: u64,
    gc_units: u64,
    peak_heap_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    counts: Option<serde_json::Value>,
}

impl Report {
    pub fn new(warmup: u32) -> Self {
        let revision = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
        Self {
            format: 1,
            target: format!("{}-{}", env::consts::ARCH, env::consts::OS),
            revision,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            instrumented: cfg!(feature = "execution-counts"),
            warmup,
            results: BTreeMap::new(),
        }
    }

    pub fn baseline(&self, path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let old: Self =
            serde_json::from_slice(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        if self.format != old.format || self.target != old.target || self.warmup != old.warmup {
            return Err("baseline format, target or warmup does not match".into());
        }
        if self.instrumented || old.instrumented {
            return Err("compare release timings without execution-counts".into());
        }
        Ok(old)
    }

    pub fn reference(&self, name: &str, measurement: &Measurement) -> Result<f64, String> {
        let reference = self
            .results
            .get(name)
            .ok_or_else(|| format!("no baseline for {name}"))?;
        if reference.size != measurement.size || reference.source != measurement.source {
            return Err(format!("{name} source or input size changed"));
        }
        if reference.samples.is_empty() || reference.median() <= 0.0 {
            return Err(format!("{name} has no usable baseline samples"));
        }
        Ok(reference.median())
    }

    pub fn record(&mut self, name: &str, measurement: Measurement, reference: Option<f64>) {
        let ms = measurement.median();
        let delta = if let Some(previous) = reference {
            format!("{:+.1}%", 100.0 * (ms / previous - 1.0))
        } else {
            String::new()
        };
        let sample = &measurement.samples[0];
        let peak = measurement
            .samples
            .iter()
            .map(|s| s.peak_heap_bytes)
            .max()
            .unwrap();
        let mut deviations: Vec<_> = measurement
            .samples
            .iter()
            .map(|s| (s.elapsed_ns as f64 / 1e6 - ms).abs())
            .collect();
        let mad = median(&mut deviations);
        println!(
            "{name:<22} {:>8} {ms:>11.3} {mad:>10.3} {:>14} {:>11.2} {delta:>9}",
            measurement.size,
            sample.instructions,
            peak as f64 / 1048576.0
        );
        self.results.insert(name.to_owned(), measurement);
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let directory = path.parent().unwrap();
        fs::create_dir_all(directory).map_err(|err| format!("{}: {err}", directory.display()))?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        fs::write(path, bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        eprintln!("Saved {}", path.display());
        Ok(())
    }
}

impl Measurement {
    pub fn new(size: i64, source: &str) -> Self {
        Self {
            size,
            source: blake3::hash(source.as_bytes()).to_hex().to_string(),
            samples: Vec::new(),
        }
    }

    pub fn push(&mut self, row: Row) {
        self.samples.push(Sample {
            elapsed_ns: row.elapsed.as_nanos().try_into().unwrap(),
            instructions: row.instructions,
            work: row.work,
            slices: row.slices,
            host_entries: row.host_entries,
            gc_units: row.gc_units,
            peak_heap_bytes: row.heap_peak,
            #[cfg(feature = "execution-counts")]
            counts: Some(details(&row.counts)),
            #[cfg(not(feature = "execution-counts"))]
            counts: None,
        });
    }

    fn median(&self) -> f64 {
        let mut ms: Vec<_> = self
            .samples
            .iter()
            .map(|s| s.elapsed_ns as f64 / 1e6)
            .collect();
        median(&mut ms)
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

#[cfg(feature = "execution-counts")]
fn details(counts: &aside_vm::executor::ExecutionCounts) -> serde_json::Value {
    use aside_vm::{bytecode::instruction_spec, executor::SCRIPT_STEP_NAMES};
    let opcodes: BTreeMap<_, _> = counts
        .opcode_admissions()
        .filter(|(_, count)| *count > 0)
        .map(|(op, count)| (instruction_spec(op as u16).unwrap().mnemonic, count))
        .collect();
    let phases: BTreeMap<_, _> = SCRIPT_STEP_NAMES
        .into_iter()
        .zip(counts.script_steps)
        .collect();
    serde_json::json!({
        "opcodes":opcodes,
        "script_steps":phases,
        "script_entries":counts.script_entries,
        "argument_copies":counts.argument_values_copied,
        "bound_parameters":counts.parameters_prepared,
        "binding_hits":counts.script_binding_hits,
        "binding_misses":counts.script_binding_misses,
        "window_opens":counts.slots.open_calls,
        "window_releases":counts.slots.release_calls,
        "slot_clears":counts.slots.clear_values,
    })
}
