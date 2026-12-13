//! Workspace audio regressions and PCM allocation probes.
use crate::{maintenance::artifacts, process, root};
use anyhow::{Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BUILD_TIMEOUT: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

fn directory(label: &str) -> Result<PathBuf> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = artifacts()?.join(format!(
        "{label}-{}-{stamp}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path)?;
    Ok(path)
}

fn child(command: &mut Command, dir: &Path, label: &str, timeout: Duration) -> Result<Vec<u8>> {
    let result = process::run(command, timeout, None)?;
    fs::write(dir.join(format!("{label}.stdout")), &result.stdout)?;
    fs::write(dir.join(format!("{label}.stderr")), &result.stderr)?;
    fs::write(
        dir.join(format!("{label}.json")),
        serde_json::to_vec_pretty(&serde_json::json!({
            "command": format!("{command:?}"),
            "exit": process::return_code(result.status),
            "timed_out": result.timed_out,
        }))?,
    )?;
    ensure!(
        !result.timed_out && result.status.success(),
        "{label} failed (exit {:?}, timeout {}); raw output: {}",
        process::return_code(result.status),
        result.timed_out,
        dir.display()
    );
    Ok(result.stdout)
}

pub fn regression(release: bool) -> Result<()> {
    let dir = directory("audio-regression")?;
    let mut command = Command::new("cargo");
    command.args([
        "test",
        "-p",
        "reel-audio",
        "--lib",
        "--no-default-features",
        "--locked",
    ]);
    if release {
        command.arg("--release");
    }
    command.args(["--", "--nocapture"]).current_dir(root());
    let output = child(&mut command, &dir, "audio-library", BUILD_TIMEOUT)?;
    print!("{}", String::from_utf8_lossy(&output));
    println!(
        "Workspace audio mixing and retirement regression: {}",
        dir.display()
    );
    Ok(())
}
pub fn probes() -> Result<()> {
    let dir = directory("audio-probe")?;
    let support = root().join("crates/reel-media/tests/support");
    for (profile, release) in [("debug", false), ("release", true)] {
        let mut command = Command::new("cargo");
        command
            .args([
                "build",
                "-p",
                "reel-media",
                "--no-default-features",
                "--features",
                "decode,test-support",
                "--locked",
                "--message-format=json",
            ])
            .arg("--target-dir")
            .arg(dir.join("build"))
            .current_dir(root());
        if release {
            command.arg("--release");
        }
        let build = child(
            &mut command,
            &dir,
            &format!("build-{profile}"),
            BUILD_TIMEOUT,
        )?;
        for probe in ["pcm", "reclaim"] {
            let label = format!("{probe}-{profile}");
            let executable = dir.join(format!("{label}{}", std::env::consts::EXE_SUFFIX));
            let mut command = crate::cargo_artifacts::probe_compiler(&root(), &build)?;
            command
                .arg(support.join(format!("{probe}_probe.rs")))
                .arg("-o")
                .arg(&executable);
            if release {
                command.arg("-O");
            }
            child(
                &mut command,
                &dir,
                &format!("compile-{label}"),
                BUILD_TIMEOUT,
            )?;
            let output = child(
                Command::new(&executable).current_dir(root()),
                &dir,
                &label,
                PROBE_TIMEOUT,
            )?;
            println!("profile={profile} probe={probe}");
            print!("{}", String::from_utf8_lossy(&output));
        }
    }
    println!(
        "Actual reel-audio/8ch/allocator/64MiB probes (offline, no hardware claim): {}",
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::cargo_artifacts::probe_compiler;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn cargo_library_selection_uses_exact_manifest_and_rejects_ambiguity() {
        let root = Path::new("/repo");
        let artifact = |package: &str, manifest: &str, file: &str| {
            json!({
                "reason": "compiler-artifact",
                "manifest_path": manifest,
                "target": { "name": package },
                "filenames": [file],
            })
        };
        let core = artifact(
            "reel_core",
            "/repo/crates/reel-core/Cargo.toml",
            "/cache/core/libreel_core.rlib",
        );
        let other = artifact(
            "reel_media",
            "/other/reel-media/Cargo.toml",
            "/old/libreel_media.rlib",
        );
        let media = artifact(
            "reel_media",
            "/repo/crates/reel-media/Cargo.toml",
            "/build/libreel_media.rlib",
        );
        let dependency = artifact(
            "reel_audio",
            "/repo/crates/reel-audio/Cargo.toml",
            "/cache/audio/libreel_audio.rlib",
        );
        let build = format!("{core}\n{other}\n{dependency}\n");
        assert!(probe_compiler(root, build.as_bytes()).is_err());
        let build = format!("{build}{media}\n");
        let command = probe_compiler(root, build.as_bytes()).unwrap();
        assert!(
            command
                .get_args()
                .any(|arg| arg == "reel_media=/build/libreel_media.rlib")
        );
        assert!(
            command
                .get_args()
                .any(|arg| arg == "dependency=/cache/audio")
        );
        let duplicate = artifact(
            "reel_media",
            "/repo/crates/reel-media/Cargo.toml",
            "/other/libreel_media.rlib",
        );
        assert!(probe_compiler(root, format!("{build}{duplicate}\n").as_bytes()).is_err());
    }
}
