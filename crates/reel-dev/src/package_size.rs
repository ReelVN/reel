//! Static package accounting without a session, VM dispatch, or asset decoding.

use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct ModuleSize {
    functions: u64,
    instructions: u64,
    code_bytes: u64,
    descriptors: u64,
    max_register_count: u32,
}

/// Read an ASB through the distribution loader and report static bytecode capacities.
pub fn report(input: &Path, output: &Path) -> Result<()> {
    report_with_resources(input, output, None)
}

/// Inspect ASB capacities and optionally exported archive index reservations.
/// `largest_frames` lists the top 20 functions by declared register count, breaking
/// ties by package function index.
pub fn report_with_resources(input: &Path, output: &Path, resources: Option<&Path>) -> Result<()> {
    let distribution = reel_player::distribution::load(input, None)
        .with_context(|| format!("load {}", input.display()))?;
    validate_output(input, &distribution.packages, output)?;
    let program = distribution.package.program();
    let package = program.package();
    let stats = program.stats();
    let mut modules = BTreeMap::<&str, ModuleSize>::new();
    for function in &package.functions {
        let module = &package.modules[function.module.index()];
        let path = package.symbols[module.path.index()].as_str();
        let counts = modules.entry(path).or_default();
        counts.functions += 1;
        counts.instructions += function.code.len() as u64;
        counts.code_bytes += function.code.end_pc() as u64 * 4;
        counts.descriptors += function.descriptors.len() as u64;
        counts.max_register_count = counts.max_register_count.max(function.register_count);
    }
    let mut modules: Vec<_> = modules
        .into_iter()
        .map(|(path, counts)| {
            json!({
                "module": path, "functions": counts.functions,
                "instructions": counts.instructions,
                "uncompressed_code_bytes": counts.code_bytes,
                "descriptors": counts.descriptors,
                "max_register_count": counts.max_register_count
            })
        })
        .collect();
    modules.sort_by_key(|row| std::cmp::Reverse(row["uncompressed_code_bytes"].as_u64()));
    let mut largest_frames: Vec<_> = package.functions.iter().enumerate().collect();
    largest_frames
        .sort_by_key(|(index, function)| (std::cmp::Reverse(function.register_count), *index));
    let max_register_count = largest_frames
        .first()
        .map_or(0, |(_, function)| function.register_count);
    largest_frames.truncate(20);
    let largest_frames: Vec<_> = largest_frames
        .into_iter()
        .map(|(index, function)| {
            let module = &package.modules[function.module.index()];
            json!({
                "function_index": index,
                "module": package.symbols[module.path.index()].as_str(),
                "function": package.symbols[function.name.index()].as_str(),
                "register_count": function.register_count
            })
        })
        .collect();
    let text_archive_bytes = distribution
        .package
        .distribution()
        .and_then(|manifest| manifest.text.as_ref())
        .map(|path| fs::metadata(distribution.root.join(path)).map(|file| file.len()))
        .transpose()?;
    let mut report = json!({
        "schema_version": 1,
        "scope": "static package admission; no story execution or resource decoding",
        "executed": false,
        "host_pointer_bits": usize::BITS,
        "asb_file_bytes": fs::metadata(input)?.len(),
        "text_archive_file_bytes": text_archive_bytes,
        "bytecode": {
            "encoded_bytes": stats.encoded_bytes,
            "owned_capacity_bytes": stats.owned_capacity_bytes,
            "derived_capacity_bytes": stats.derived_capacity_bytes,
            "instruction_bytes": stats.instruction_bytes,
            "validation_scratch_peak_bytes": stats.validation_scratch_peak,
            "execution_capacity_bytes": program.execution_capacity_bytes(),
            "max_register_count": max_register_count,
            "constant_slots_bytes": std::mem::size_of_val(package.constants.as_slice())
        },
        "counts": {
            "modules": package.modules.len(), "functions": package.functions.len(),
            "constants": package.constants.len(), "symbols": package.symbols.len()
        },
        "modules": modules,
        "largest_frames": largest_frames,
        "excluded": [
            "effect metadata and loader transient allocations",
            "VM heap, story state, history and snapshot buffers",
            "decoded images, audio, video, render targets and GPU residency"
        ]
    });
    if let Some(root) = resources {
        ensure!(
            root.canonicalize()? == distribution.root,
            "--resources must be the directory containing the ASB"
        );
        ensure!(
            distribution.loose.is_none(),
            "--resources requires an archive-only distribution"
        );
        let volumes = distribution
            .packages
            .iter()
            .zip(distribution.indexes())
            .map(|(path, index)| {
                json!({
                    "archive": path.strip_prefix(&distribution.root).unwrap(),
                    "entries": index.entries().len(),
                    "utf8_path_bytes": index.entries().map(|e| e.path.len()).sum::<usize>(),
                    "index_capacity_bytes": index.capacity_bytes(),
                    "compressed_entries": index.entries().filter(|e|e.stored_length<e.length).count(),
                })
            })
            .collect::<Vec<_>>();
        report["resource_indexes"] = json!({
            "schema_version": 2, "volumes": volumes,
            "entries": distribution.indexes().iter().map(|v| v.entries().len()).sum::<usize>(),
            "index_capacity_bytes": distribution.indexes().iter().map(|v| v.capacity_bytes()).sum::<u64>(),
        });
    }
    if let Some(parent) = output.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, serde_json::to_vec_pretty(&report)?)?;
    println!("{}", serde_json::to_string(&report["bytecode"])?);
    Ok(())
}

fn validate_output(input: &Path, archives: &[PathBuf], output: &Path) -> Result<()> {
    let output_handle = match same_file::Handle::from_path(output) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("output {}", output.display())),
    };
    for source in std::iter::once(input).chain(archives.iter().map(PathBuf::as_path)) {
        let source_handle = match same_file::Handle::from_path(source) {
            Ok(handle) => handle,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("package file {}", source.display()));
            }
        };
        ensure!(
            output_handle != source_handle,
            "report output would overwrite the package file {}",
            source.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_cannot_alias_input_or_declared_archives() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("game.asb");
        let archive = directory.path().join("resources.rpk");
        let output = directory.path().join("report.json");
        fs::write(&input, b"bytecode").unwrap();
        fs::write(&archive, b"resources").unwrap();
        let archives = [archive.clone()];

        assert!(validate_output(&input, &archives, &input).is_err());
        assert!(validate_output(&input, &archives, &archive).is_err());
        assert!(validate_output(&input, &archives, &output).is_ok());
        fs::hard_link(&archive, &output).unwrap();
        assert!(validate_output(&input, &archives, &output).is_err());
        assert_eq!(fs::read(&archive).unwrap(), b"resources");
    }
}
