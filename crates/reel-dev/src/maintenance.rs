use crate::root;
use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command};

fn output(command: &mut Command) -> Result<String> {
    let result = command.output().with_context(|| format!("{command:?}"))?;
    ensure!(
        result.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

/// Check the single local UI source and both headless and enabled native closures.
pub fn dependencies() -> Result<()> {
    let metadata: serde_json::Value =
        serde_json::from_str(&output(Command::new("cargo").current_dir(root()).args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--all-features",
        ]))?)?;
    ensure!(
        metadata["workspace_root"].as_str().map(Path::new) == Some(root().as_path()),
        "workspace root changed"
    );
    validate_ui_metadata(&metadata)?;
    let tree = output(Command::new("cargo").current_dir(root()).args([
        "tree",
        "--locked",
        "-p",
        "reel-ui",
        "-p",
        "reel-render",
        "-p",
        "reel-player",
        "--no-default-features",
        "-e",
        "normal,build",
        "--prefix",
        "none",
    ]))?;
    ensure!(
        !tree.lines().any(|line| matches!(
            line.split_whitespace().next(),
            Some("winit" | "wgpu" | "masonry_winit")
        )),
        "native dependency entered default-off closure"
    );
    for (package, feature, forbidden) in [
        ("reel-player", "winit", "wgpu"),
        ("reel-render", "wgpu", "winit"),
    ] {
        let tree = output(Command::new("cargo").current_dir(root()).args([
            "tree",
            "--locked",
            "-p",
            package,
            "--no-default-features",
            "--features",
            feature,
            "-e",
            "normal,build",
            "--prefix",
            "none",
        ]))?;
        ensure!(
            !tree
                .lines()
                .any(|line| line.split_whitespace().next() == Some(forbidden)),
            "{package}/{feature} pulled in {forbidden}"
        );
    }
    println!(
        "One local reel-ui; portable UI/render/player closure; Winit and WGPU adapters can be enabled independently"
    );
    Ok(())
}

fn validate_ui_metadata(metadata: &serde_json::Value) -> Result<()> {
    let packages = metadata["packages"].as_array().context("packages")?;
    for name in ["reel-ui", "imaging", "kurbo", "peniko", "reel-text"] {
        ensure!(
            packages.iter().filter(|p| p["name"] == name).count() == 1,
            "duplicate UI types: {name}"
        );
    }
    let ui = packages
        .iter()
        .find(|p| p["name"] == "reel-ui")
        .context("reel-ui")?;
    ensure!(
        ui["manifest_path"].as_str().map(Path::new)
            == Some(root().join("crates/reel-ui/Cargo.toml").as_path())
            && ui["source"].is_null()
            && metadata["workspace_members"]
                .as_array()
                .context("members")?
                .contains(&ui["id"]),
        "reel-ui must be the local workspace member"
    );
    let nodes = metadata["resolve"]["nodes"].as_array().context("nodes")?;
    let mut pending = vec![ui["id"].clone()];
    let mut visited = Vec::new();
    while let Some(id) = pending.pop() {
        if visited.contains(&id) {
            continue;
        }
        visited.push(id.clone());
        let package = packages
            .iter()
            .find(|p| p["id"] == id)
            .context("dependency package")?;
        ensure!(
            !matches!(
                package["name"].as_str(),
                Some(
                    "wgpu"
                        | "wgpu-core"
                        | "wgpu-hal"
                        | "winit"
                        | "masonry_winit"
                        | "reel-render"
                        | "reel-player"
                )
            ),
            "reverse native dependency in UI: {}",
            package["name"]
        );
        let node = nodes
            .iter()
            .find(|n| n["id"] == id)
            .context("dependency node")?;
        for dep in node["deps"].as_array().context("deps")? {
            if dep["dep_kinds"]
                .as_array()
                .context("dep kinds")?
                .iter()
                .any(|k| k["kind"] != "dev")
            {
                pending.push(dep["pkg"].clone());
            }
        }
    }
    Ok(())
}
