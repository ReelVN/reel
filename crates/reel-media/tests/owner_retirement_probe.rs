//! Build only reel-media, then compile an isolated unsafe allocator observer.
//! No VM, Aside, reel-dev, native device or workspace test execution.
#[path = "../../reel-dev/src/cargo_artifacts.rs"]
mod cargo_artifacts;

use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[test]
fn physical_pcm_deallocation_precedes_owner_retirement_evidence() {
    run_probe("owner_retirement_probe", &[]);
}

#[test]
fn pcm_controls_and_rate_resampling_remain_allocation_free() {
    run_probe("pcm_probe", &["--features", "decode,test-support"]);
}

fn run_probe(name: &str, features: &[&str]) {
    // Cargo publishes one un-hashed reel_media.rlib. Keep it unchanged until
    // the isolated observer has linked, including on Windows with open-file locks.
    static BUILD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _build = BUILD.lock().unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().unwrap().parent().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let nested_target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| artifacts.path().join("cargo"));
    let build = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .env("CARGO_TARGET_DIR", nested_target)
        .args([
            "build",
            "-p",
            "reel-media",
            "--no-default-features",
            "--locked",
            "--offline",
            "--message-format=json",
        ])
        .args(features)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "pure Rust reel-media build failed:\n{}\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let executable = artifacts
        .path()
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let compile = cargo_artifacts::probe_compiler(root, &build.stdout)
        .unwrap()
        .arg(manifest.join(format!("tests/support/{name}.rs")))
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "isolated allocator observer compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&executable)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "allocator probe failed:\n{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    print!("{}", String::from_utf8_lossy(&run.stdout));
}
