use super::*;
use std::time::Instant;

pub(super) fn run(options: &Run, directory: &Path, manifest: &Manifest) -> Result<()> {
    let executable = fs::canonicalize(
        options
            .emulator
            .as_ref()
            .context("emulator run requires --emulator")?,
    )?;
    let storage = fs::canonicalize(
        options
            .storage
            .as_ref()
            .context("emulator run requires --storage")?,
    )?;
    let base = executable.parent().context("emulator directory")?;
    let config = options
        .emulator_config
        .clone()
        .unwrap_or_else(|| base.join("config.yml"));
    let configuration = directory.join("emulator.yml");
    fs::copy(&config, &configuration).with_context(|| format!("copy {}", config.display()))?;
    let app = storage.join("ux0/app").join(VITA_PLAYER_TITLE_ID);
    ensure!(
        app.join("eboot.bin").is_file(),
        "install the VPK from reel-dev perf runtime into Vita3K first"
    );
    if let Some(runtime) = &options.runtime {
        ensure!(
            runtime.join("eboot.bin").is_file(),
            "runtime requires eboot.bin"
        );
        for name in ["eboot.bin", "sce_sys", "licenses", "module"] {
            let source = runtime.join(name);
            if source.is_dir() {
                copy_tree(&source, &app.join(name))?;
            } else if source.is_file() {
                fs::copy(source, app.join(name))?;
            }
        }
    }
    let game = mapped(&storage, &manifest.request.package)?
        .parent()
        .context("game directory")?
        .to_owned();
    copy_tree(&directory.join("game"), &game)?;
    fs::create_dir_all(storage.join("ux0/data/reel"))?;
    fs::copy(
        directory.join("request.json"),
        storage.join("ux0/data/reel/performance.json"),
    )?;
    let remote = mapped(&storage, &manifest.request.output)?;
    ensure!(
        !remote.join("status.json").exists(),
        "emulator already has this run; choose a new run directory"
    );
    let log = fs::File::create(directory.join("player.log"))?;
    let mut command = Command::new(&executable);
    command
        .current_dir(base)
        .args(["-r", VITA_PLAYER_TITLE_ID, "--log-level", "2"])
        .args(["--load-config", "--keep-config", "--config-location"])
        .arg(configuration)
        .stdout(log.try_clone()?)
        .stderr(log);
    let mut child = LogChild(command.spawn()?);
    let started = Instant::now();
    let mut next_progress = Duration::from_secs(20);
    loop {
        if let Ok(bytes) = fs::read(remote.join("status.json")) {
            let status: serde_json::Value = serde_json::from_slice(&bytes)?;
            if status["state"] != "running" {
                break;
            }
        }
        ensure!(
            child.0.try_wait()?.is_none(),
            "emulator exited before player completion; see player.log"
        );
        ensure!(
            started.elapsed() < Duration::from_secs(options.timeout_seconds),
            "emulator timed out; see player.log"
        );
        if started.elapsed() >= next_progress {
            println!(
                "Waiting for the emulator: {} seconds",
                started.elapsed().as_secs()
            );
            next_progress += Duration::from_secs(20);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    collect(&storage, directory, manifest)
}

pub(super) fn collect(storage: &Path, directory: &Path, manifest: &Manifest) -> Result<()> {
    let remote = mapped(storage, &manifest.request.output)?;
    let reports = directory.join("reports");
    fs::create_dir_all(&reports)?;
    for name in ["status.json", "frames.tsv", "frozen.tsv", "frame.postcard"] {
        if remote.join(name).is_file() {
            fs::copy(remote.join(name), reports.join(name))?;
        }
    }
    Ok(())
}

fn mapped(storage: &Path, path: &Path) -> Result<PathBuf> {
    let path = path.to_string_lossy().replace('\\', "/");
    let relative = path
        .strip_prefix("ux0:/")
        .context("emulator paths require ux0:/")?;
    ensure!(
        Path::new(relative)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "emulator path must stay inside ux0"
    );
    Ok(storage.join("ux0").join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vita_paths_map_under_the_selected_storage() {
        assert_eq!(
            mapped(Path::new("storage"), Path::new("ux0:/data/reel/results")).unwrap(),
            Path::new("storage/ux0/data/reel/results")
        );
        assert!(mapped(Path::new("storage"), Path::new("ux0:/../other")).is_err());
        assert!(mapped(Path::new("storage"), Path::new("app0:/game.asb")).is_err());
    }
}
