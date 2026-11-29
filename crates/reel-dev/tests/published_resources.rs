//! Explicit offline inspection of a real distribution using production readers.
//! Default test runs skip this probe; explicit runs require real input/output env.
use reel_package::archive::{ArchiveIndex, ArchiveKind, ReadScratch};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, PathBuf},
};

#[test]
#[ignore = "requires REEL_EXPORTED_ASB and REEL_EXPORT_INSPECTION_DIR; no game execution"]
fn inspect_published_resources() -> Result<(), Box<dyn std::error::Error>> {
    let input = PathBuf::from(
        std::env::var_os("REEL_EXPORTED_ASB")
            .expect("set REEL_EXPORTED_ASB to an actual exported game.asb"),
    );
    let output = PathBuf::from(
        std::env::var_os("REEL_EXPORT_INSPECTION_DIR")
            .expect("set REEL_EXPORT_INSPECTION_DIR to an ignored report directory"),
    );
    let selected: BTreeMap<String, String> = serde_json::from_str(
        &std::env::var("REEL_INSPECT_EXTRACT").unwrap_or_else(|_| "{}".into()),
    )?;
    let names: BTreeSet<String> =
        serde_json::from_str(&std::env::var("REEL_INSPECT_NAMES").unwrap_or_else(|_| "[]".into()))?;
    let expected: BTreeMap<String, PathBuf> = serde_json::from_str(
        &std::env::var("REEL_INSPECT_EXPECTED_FILES").unwrap_or_else(|_| "{}".into()),
    )?;
    assert!(
        expected.keys().all(|path| selected.contains_key(path)),
        "expected-file comparisons require an explicitly selected extraction"
    );
    let mut output_names = BTreeSet::from(["rpk-inspection.json".to_owned()]);
    for name in selected.values() {
        let mut components = std::path::Path::new(name).components();
        let Some(Component::Normal(basename)) = components.next() else {
            panic!("extraction output must be one plain filename");
        };
        assert!(
            components.next().is_none(),
            "extraction output must be one plain filename"
        );
        let basename = basename.to_string_lossy();
        let key = if cfg!(windows) {
            basename.trim_end_matches(['.', ' ']).to_lowercase()
        } else {
            basename.into_owned()
        };
        assert!(
            output_names.insert(key),
            "extraction output {name} conflicts with another output"
        );
    }
    fs::create_dir_all(&output)?;
    let root = input.parent().ok_or("ASB has no data directory")?;
    let manifest = reel_player::distribution::read_manifest(&input)?;
    let context = reel_player::distribution::resource_context(root, manifest.clone(), None);
    assert!(
        context.loose.is_none(),
        "expected an archive-only published distribution"
    );
    let mut volumes = Vec::new();
    let mut matching_names = Vec::new();
    let mut json_paths = Vec::new();
    let mut extracted = Vec::new();
    let mut extensions = BTreeMap::<String, u64>::new();
    let mut resource_entries = 0_u64;
    let mut resource_logical_bytes = 0_u64;
    let mut text_entries = 0_u64;
    let mut text_logical_bytes = 0_u64;
    let mut utf8_path_bytes = 0_u64;
    for path in &context.packages {
        let mut file = fs::File::open(path)?;
        let physical = file.metadata()?.len();
        let index = ArchiveIndex::read(&mut file)?;
        let mut logical = 0;
        for entry in index.entries() {
            logical += entry.length;
            utf8_path_bytes += entry.path.len() as u64;
            if names.contains(entry.path.rsplit('/').next().unwrap()) {
                matching_names.push(entry.path.to_owned());
            }
            if entry.path.ends_with(".json") {
                json_paths.push(entry.path.to_owned());
            }
            let extension = entry.path.rsplit_once('.').map_or("", |(_, suffix)| suffix);
            *extensions.entry(extension.to_owned()).or_default() += 1;
            if let Some(target) = selected.get(entry.path) {
                assert!(
                    entry.length <= 32 << 20,
                    "selected extraction exceeds 32 MiB"
                );
                let mut bytes = vec![0; entry.length as usize];
                entry.read_range(&mut file, 0, &mut bytes, &mut ReadScratch::new(), || false)?;
                if let Some(source) = expected.get(entry.path) {
                    assert!(
                        source.metadata()?.len() <= 32 << 20,
                        "expected file exceeds 32 MiB"
                    );
                    assert_eq!(
                        bytes,
                        fs::read(source)?,
                        "published bytes differ from expected file"
                    );
                }
                fs::write(output.join(target), bytes)?;
                extracted.push(
                    json!({"logical_path": entry.path, "archive": path.file_name().expect("manifest archive filename").to_string_lossy(),
                    "bytes": entry.length, "output": target,
                    "matches_expected_file": expected.contains_key(entry.path)}),
                );
            }
        }
        let count = index.entries().len() as u64;
        match index.kind() {
            ArchiveKind::Resources => {
                resource_entries += count;
                resource_logical_bytes += logical;
            }
            ArchiveKind::Text => {
                text_entries += count;
                text_logical_bytes += logical;
            }
        }
        volumes.push(
            json!({"archive": path.file_name().expect("manifest archive filename").to_string_lossy(), "kind": format!("{:?}", index.kind()),
            "entries": count, "physical_bytes": physical, "logical_bytes": logical}),
        );
    }
    assert_eq!(
        extracted.len(),
        selected.len(),
        "every explicitly selected path must exist once"
    );
    let report = json!({"scope": "published index/header inspection; only explicitly selected bytes extracted",
        "input": input, "manifest": manifest, "volumes": volumes,
        "resource_entries": resource_entries, "resource_logical_bytes": resource_logical_bytes,
        "text_entries": text_entries, "text_logical_bytes": text_logical_bytes,
        "utf8_path_bytes": utf8_path_bytes, "matching_names": matching_names,
        "all_json_paths": json_paths, "selected": extracted, "extensions": extensions,
        "game_or_device_run": false});
    fs::write(
        output.join("rpk-inspection.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!(
        "{}",
        serde_json::to_string(&json!({"resource_entries":resource_entries,
        "text_entries":text_entries,"selected":extracted.len()}))?
    );
    Ok(())
}

#[test]
#[ignore = "requires REEL_INSPECT_FONT, REEL_FONT_REQUIRED_TEXT and an installed fontTools parser"]
fn inspect_published_font_coverage() -> Result<(), Box<dyn std::error::Error>> {
    let font = std::env::var_os("REEL_INSPECT_FONT")
        .expect("set REEL_INSPECT_FONT to the explicitly extracted published font");
    let text = std::env::var_os("REEL_FONT_REQUIRED_TEXT")
        .expect("set REEL_FONT_REQUIRED_TEXT to the complete UTF-8 character input");
    let output = PathBuf::from(
        std::env::var_os("REEL_EXPORT_INSPECTION_DIR")
            .expect("set REEL_EXPORT_INSPECTION_DIR to an ignored report directory"),
    );
    fs::create_dir_all(&output)?;
    let python = std::env::var_os("REEL_PYTHON").unwrap_or_else(|| "python".into());
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/published_resources/font_coverage.py");
    let probes = std::env::var("REEL_FONT_PROBE_CHARACTERS").unwrap_or_default();
    let status = std::process::Command::new(python)
        .arg(script)
        .arg(font)
        .arg(text)
        .arg(output.join("font-coverage.json"))
        .arg(probes)
        .status()?;
    assert!(status.success(), "fontTools coverage inspection failed");
    Ok(())
}
