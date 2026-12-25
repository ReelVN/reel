use super::*;

pub(super) fn device(options: &Device) -> Result<()> {
    let manifest = Manifest::read(&options.directory)?;
    ensure!(manifest.target == "vita", "collect requires a Vita run");
    if manifest.environment == "emulator" {
        let storage = options
            .storage
            .as_ref()
            .context("emulator collection requires --storage")?;
        emulator::collect(storage, &options.directory, &manifest)?;
        return report(&options.directory);
    }
    let vdb = Vdb {
        path: &options.vdb,
        address: options
            .address
            .as_deref()
            .context("Vita collection requires --address")?,
    };
    download(&vdb, &manifest, &options.directory)?;
    report(&options.directory)
}

pub(super) fn download(vdb: &Vdb<'_>, manifest: &Manifest, directory: &Path) -> Result<()> {
    let reports = directory.join("reports");
    fs::create_dir_all(&reports)?;
    let pull = |name: &str| vdb.pull(&manifest.request.output.join(name), &reports.join(name));
    pull("status.json")?;
    let status = read_status(directory, manifest)?;
    ensure!(status["state"] != "running", "measurement is still running");
    if status["state"] == "complete" {
        pull("frames.tsv")?;
        if let Some(frame) = &manifest.request.frame {
            pull("frozen.tsv")?;
            if frame.save_frame {
                pull("frame.postcard")?;
            }
        }
    }
    Ok(())
}

pub(super) fn report(directory: &Path) -> Result<()> {
    let manifest = Manifest::read(directory)?;
    analyze(directory, &manifest)
}

pub(super) fn analyze(directory: &Path, manifest: &Manifest) -> Result<()> {
    let status = read_status(directory, manifest)?;
    ensure!(
        status["state"] == "complete",
        "performance session {}: {}",
        status["state"],
        status["error"]
    );
    analyze_frames(directory, manifest)
}

pub(super) fn read_status(directory: &Path, manifest: &Manifest) -> Result<serde_json::Value> {
    let status: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join("reports/status.json"))?)?;
    validate_status(&status, manifest)?;
    Ok(status)
}

pub(super) fn analyze_frames(directory: &Path, manifest: &Manifest) -> Result<()> {
    let reports = directory.join("reports");
    let raw = fs::read_to_string(reports.join("frames.tsv"))?;
    validate_frame_request(&raw, &manifest.request)?;
    if manifest.request.frame.is_some() {
        ensure!(
            fs::metadata(reports.join("frozen.tsv"))?.len() > 0,
            "fixed frame log is empty"
        );
    }
    let summary = summarize(&raw)?;
    save(&reports.join("summary.json"), &summary)?;
    println!("{}", reports.display());
    Ok(())
}

// Keep the player's named counters. Nested phase durations overlap.
fn summarize(raw: &str) -> Result<serde_json::Value> {
    use serde_json::{Value, json};
    let mut report = json!({"segments":[]});
    let mut fields = Vec::new();
    let mut spans = Vec::new();
    for line in raw.lines() {
        let mut row = line.split('\t');
        match row.next().unwrap() {
            "kind" => fields = row.skip(1).collect(),
            kind @ ("startup" | "total" | "segment") => {
                let mut record = json!({"label":row.next()});
                for key in &fields {
                    record[*key] =
                        Value::from(row.next().context("truncated timing row")?.parse::<u64>()?);
                }
                if kind == "segment" {
                    report["segments"].as_array_mut().unwrap().push(record);
                } else {
                    report[kind] = record;
                }
            }
            "vita_memory_peaks" => {
                for key in ["samples", "main_peak_bytes", "cdram_peak_bytes"] {
                    report["vita_memory"][key] =
                        Value::from(row.next().context("truncated memory row")?.parse::<u64>()?);
                }
            }
            "frame_sample" => {
                let values: Vec<_> = row.take(16).collect();
                ensure!(values.len() == 16, "truncated frame sample");
                if values[2] == "0" && values[8] == "1" && values[15] == "0" {
                    spans.push(values[4].parse::<u64>()?);
                }
            }
            _ => {}
        }
    }
    ensure!(
        report["total"]["loops"].is_number(),
        "missing player totals"
    );
    spans.sort_unstable();
    let percentile = |p: usize| spans.get((spans.len() * p).div_ceil(100).saturating_sub(1));
    report["submission_intervals_us"] = json!({
        "count":spans.len(),"p50":percentile(50),"p95":percentile(95),"p99":percentile(99)
    });
    Ok(report)
}

fn validate_status(status: &serde_json::Value, manifest: &Manifest) -> Result<()> {
    ensure!(status["schema"] == 1, "unsupported player status version");
    ensure!(
        status["request"] == serde_json::to_value(&manifest.request)?,
        "player status belongs to a different measurement request"
    );
    Ok(())
}

fn validate_frame_request(raw: &str, request: &Request) -> Result<()> {
    let header = raw
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("performance_request\t"))
        .context("frames.tsv is missing its measurement request")?;
    let recorded: serde_json::Value =
        serde_json::from_str(header).context("read frames.tsv measurement request")?;
    ensure!(
        recorded == serde_json::to_value(request)?,
        "frames.tsv belongs to a different measurement request"
    );
    Ok(())
}

#[test]
fn intervals_exclude_partial_multi_submit_and_retained_slow_rows() {
    let mut raw = String::from("kind\tlabel\tloops\ntotal\t\t4\n");
    for (partial, span, calls, slow) in [(0, 13, 1, 0), (1, 14, 1, 0), (0, 15, 2, 0), (0, 16, 1, 1)]
    {
        raw += &format!(
            "frame_sample\t1\t0\t{partial}\t1\t{span}\t0\t0\t0\t{calls}\t0\t0\t0\t0\t0\t0\t{slow}\n"
        );
    }
    let result = summarize(&raw).unwrap();
    assert_eq!(result["submission_intervals_us"]["p99"], 13);
}
