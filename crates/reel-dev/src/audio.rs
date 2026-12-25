//! Run the mixer and callback suites with Cargo's shared build cache.
use crate::root;
use anyhow::{Result, ensure};
use std::process::Command;

fn run(args: &[&str], release: bool) -> Result<()> {
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(root())
        .args(["test", "--locked", "--offline", "--no-default-features"])
        .args(args);
    if release {
        cargo.arg("--release");
    }
    let status = cargo.args(["--", "--nocapture"]).status()?;
    ensure!(status.success(), "audio tests failed ({status})");
    Ok(())
}

pub fn regression(release: bool) -> Result<()> {
    run(&["-p", "reel-audio", "--lib"], release)
}

pub fn probes() -> Result<()> {
    run(
        &[
            "-p",
            "reel-media",
            "--features",
            "decode",
            "--test",
            "audio_callback",
        ],
        true,
    )
}
