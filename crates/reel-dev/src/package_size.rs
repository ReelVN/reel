//! Static package accounting without a session, VM dispatch, or asset decoding.

use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Report directory and mount costs without loading executable blocks.
pub fn report_with_resources(input: &Path, output: &Path, resources: Option<&Path>) -> Result<()> {
    let distribution = reel_player::distribution::load(input, None)
        .with_context(|| format!("load {}", input.display()))?;
    validate_output(input, &distribution.packages, output)?;
    let program = distribution.package.program();
    let package = program.package();
    let stats = program.stats();
    let mut report = json!({
        "schema_version":2,
        "asb_file_bytes":fs::metadata(input)?.len(),
        "bytecode":{
            "encoded_bytes":stats.encoded_bytes,
            "owned_capacity_bytes":stats.owned_capacity_bytes,
            "execution_capacity_bytes":program.execution_capacity_bytes(),
            "paged":program.is_paged()
        },
        "counts":{
            "modules":package.modules.len(),"functions":package.functions.len(),
            "constants":package.constants.len(),"symbols":package.symbols.len()
        }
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
    if output.try_exists()? {
        for source in std::iter::once(input).chain(archives.iter().map(PathBuf::as_path)) {
            ensure!(
                !same_file::is_same_file(source, output)?,
                "refusing to overwrite {}",
                source.display()
            );
        }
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
        let archive = directory.path().join("image.rpk");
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
