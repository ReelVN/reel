//! Debounced project file watcher and live-reload driver for `reel run --watch`.
use crate::{commands, failure, source};
use aside_compiler::semantic::SourceModule;
use reel_cli::{BuildProfile, distribution, output, project};
use reel_package::resource_target::ResourceTarget;
use reel_player::distribution::FileStory;
#[cfg(any(feature = "window", test))]
use std::collections::BTreeMap;
#[cfg(any(feature = "window", test))]
use std::time::SystemTime;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};
#[cfg(feature = "window")]
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "window")]
const POLL_INTERVAL: Duration = Duration::from_millis(150);
#[cfg(feature = "window")]
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(150);

/// Metadata stamp for one watched file.
#[cfg(any(feature = "window", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
}

/// Snapshot of all watched script, resource, translation, and config files.
#[cfg(any(feature = "window", test))]
pub(crate) type WatchSnapshot = BTreeMap<PathBuf, FileStamp>;

/// Build settings shared across initial launch and subsequent live reloads.
#[derive(Clone, Debug)]
pub(crate) struct WatchBuildOptions {
    pub(crate) project_root: PathBuf,
    pub(crate) resource_target: ResourceTarget,
    pub(crate) profile: BuildProfile,
    pub(crate) assets: Option<PathBuf>,
    pub(crate) save_directory: Option<PathBuf>,
}

/// Diagnostics or I/O failure produced while recompiling a watched project.
#[derive(Debug)]
pub(crate) enum WatchCompileError {
    Source {
        sources: Vec<SourceModule>,
        failure: reel_cli::Failure,
    },
    Message {
        stage: &'static str,
        path: Option<String>,
        message: String,
    },
}

/// Scan watched project inputs (`src/`, `resources/`, `tl/`, `reel.toml`),
/// excluding build outputs (`build/`, `dist/`).
#[cfg(any(feature = "window", test))]
pub(crate) fn snapshot_project(project_root: &Path) -> WatchSnapshot {
    let mut snapshot = WatchSnapshot::new();
    for dir_name in ["src", "resources", "tl"] {
        let dir = project_root.join(dir_name);
        if !dir.is_dir() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&dir)
            .min_depth(1)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                snapshot.insert(
                    entry.into_path(),
                    FileStamp {
                        len: meta.len(),
                        modified: meta.modified().ok(),
                    },
                );
            }
        }
    }
    let config = project_root.join("reel.toml");
    if let Ok(meta) = std::fs::metadata(&config)
        && meta.is_file()
    {
        snapshot.insert(
            config,
            FileStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
            },
        );
    }
    snapshot
}

/// Compile the project to its target ASB and load it as a ready [`FileStory`].
pub(crate) fn compile_project_for_watch(
    opts: &WatchBuildOptions,
) -> Result<FileStory, WatchCompileError> {
    let loaded = project::load(&opts.project_root).map_err(|error| {
        if !error.sources.is_empty() {
            WatchCompileError::Source {
                sources: error.sources,
                failure: error.failure,
            }
        } else if let Some(input) = error.input_error {
            WatchCompileError::Message {
                stage: "input",
                path: Some("src/main.aside".into()),
                message: input.message,
            }
        } else {
            WatchCompileError::Message {
                stage: error.failure.stage,
                path: Some("src/main.aside".into()),
                message: error.failure.diagnostics[0].diagnostic.message.clone(),
            }
        }
    })?;

    let checked = loaded
        .check_with_progress(&opts.resource_target, &mut |_| {})
        .map_err(|failure| WatchCompileError::Source {
            sources: loaded.sources().to_vec(),
            failure,
        })?;

    let code = reel_cli::prepare_build(&checked, Some(&loaded.entry), opts.profile).map_err(
        |failure| WatchCompileError::Source {
            sources: loaded.sources().to_vec(),
            failure,
        },
    )?;

    let output_path =
        project::build_path(&loaded.project_root, &opts.resource_target, opts.profile);
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| WatchCompileError::Message {
        stage: "output",
        path: output_path.to_str().map(str::to_owned),
        message: error.to_string(),
    })?;
    let directory = parent
        .canonicalize()
        .map_err(|error| WatchCompileError::Message {
            stage: "output",
            path: output_path.to_str().map(str::to_owned),
            message: error.to_string(),
        })?;

    let manifest = distribution::build_manifest(
        &loaded.project_root,
        &opts.resource_target,
        &code,
        &directory,
        Some(output_path.as_path()),
    )
    .map_err(|error| WatchCompileError::Message {
        stage: "build",
        path: Some("src/main.aside".into()),
        message: error.to_string(),
    })?;

    let artifact = code
        .finish(Some(&manifest))
        .map_err(|failure| WatchCompileError::Source {
            sources: loaded.sources().to_vec(),
            failure,
        })?;

    output::write(&output_path, &loaded.input, &artifact.bytes, true).map_err(|error| {
        WatchCompileError::Message {
            stage: "output",
            path: output_path.to_str().map(str::to_owned),
            message: error.to_string(),
        }
    })?;

    let mut game = reel_player::distribution::load(&output_path, opts.assets.as_deref())
        .and_then(|loaded| loaded.into_file_story(opts.resource_target.clone()))
        .map_err(|error| WatchCompileError::Message {
            stage: "package",
            path: output_path.to_str().map(str::to_owned),
            message: error.to_string(),
        })?;
    game.options.save_directory = opts.save_directory.clone();
    Ok(game)
}

/// Emit watch compilation diagnostics to stderr without terminating the process.
pub(crate) fn report_compile_error(error: &WatchCompileError) -> io::Result<()> {
    match error {
        WatchCompileError::Source {
            sources,
            failure: failed,
        } => source::print_diagnostics(sources, &failed.diagnostics, failed.code.as_deref()),
        WatchCompileError::Message {
            stage,
            path,
            message,
        } => failure(false, stage, path.as_deref(), message),
    }
}

pub(super) fn run_watch(args: commands::Run) -> io::Result<u8> {
    let project = match project::locate(Path::new(".")) {
        Ok(project) => project,
        Err(error) => {
            failure(false, "project", None, &error.to_string())?;
            return Ok(2);
        }
    };
    let opts = WatchBuildOptions {
        project_root: project.root,
        resource_target: args.resource_target,
        profile: if args.release {
            BuildProfile::Release
        } else {
            BuildProfile::Debug
        },
        assets: args.assets,
        save_directory: args.save_directory,
    };

    // An edit during compilation or window creation must trigger the first reload.
    #[cfg(feature = "window")]
    let initial_snapshot = snapshot_project(&opts.project_root);
    let initial_story = match compile_project_for_watch(&opts) {
        Ok(story) => story,
        Err(error) => {
            report_compile_error(&error)?;
            return Ok(1);
        }
    };

    #[cfg(feature = "window")]
    {
        let _ = writeln!(
            io::stderr().lock(),
            "[watch] watching {} for script and resource changes",
            opts.project_root.display()
        );
        let slot = reel_player::platform::desktop::ReloadSlot::default();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let mut watcher: Option<thread::JoinHandle<()>> = None;
        let run_result = reel_player::platform::desktop::run_story_with_reloads(
            initial_story,
            slot.clone(),
            |wake| {
                watcher = Some(thread::spawn(move || {
                    watch_loop(opts, initial_snapshot, slot, wake, stop_thread);
                }));
            },
        );
        stop.store(true, Ordering::Relaxed);
        if let Some(handle) = watcher {
            let _ = handle.join();
        }
        match run_result {
            Ok(()) => Ok(0),
            Err(error) => {
                failure(false, "player", None, &error.to_string())?;
                Ok(1)
            }
        }
    }

    #[cfg(not(feature = "window"))]
    {
        drop(initial_story);
        let _ = writeln!(
            io::stderr().lock(),
            "error[package] reel: playback requires a Reel tool package with the desktop player"
        );
        Ok(1)
    }
}

#[cfg(feature = "window")]
fn watch_loop(
    opts: WatchBuildOptions,
    mut last_built: WatchSnapshot,
    slot: reel_player::platform::desktop::ReloadSlot,
    wake: reel_core::wake::WakeSignal,
    stop: Arc<AtomicBool>,
) {
    let mut pending: Option<(WatchSnapshot, Instant)> = None;

    while !stop.load(Ordering::Relaxed) {
        thread::sleep(POLL_INTERVAL);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let current = snapshot_project(&opts.project_root);
        if current == last_built {
            pending = None;
            continue;
        }
        match &mut pending {
            Some((seen, changed_at)) if *seen == current => {
                if changed_at.elapsed() < DEBOUNCE_WINDOW {
                    continue;
                }
            }
            _ => {
                pending = Some((current, Instant::now()));
                continue;
            }
        }
        let (stable_snapshot, _) = pending.take().unwrap();
        last_built = stable_snapshot;
        let _ = writeln!(
            io::stderr().lock(),
            "[watch] change detected, recompiling..."
        );
        let result = compile_project_for_watch(&opts);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let after = snapshot_project(&opts.project_root);
        if after != last_built {
            pending = Some((after, Instant::now()));
            continue;
        }
        match result {
            Ok(story) => {
                slot.publish(story);
                wake.wake();
            }
            Err(error) => {
                let _ = report_compile_error(&error);
                let _ = writeln!(
                    io::stderr().lock(),
                    "[watch] compilation failed; keeping running session alive"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{Cli, Command};
    use clap::Parser;
    use reel_engine::{
        Epoch, InputAction, InteractionView, Reading, SessionId,
        aside::{SliceBudget, Step, VmLimits},
    };
    use reel_player::session::{Game, HotReloadReport, ReloadOutcome};
    use std::fs;

    #[test]
    fn cli_parses_run_watch_flag_and_rejects_watch_with_source() {
        fn assert_send<T: Send>() {}
        assert_send::<FileStory>();

        let cli = Cli::try_parse_from(["reel", "run", "--watch"]).unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run command");
        };
        assert!(args.watch);
        assert!(args.source.is_none());
        assert!(!args.release);

        let cli =
            Cli::try_parse_from(["reel", "run", "--watch", "--release", "-t", "linux"]).unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run command");
        };
        assert!(args.watch);
        assert!(args.release);

        assert!(
            Cli::try_parse_from(["reel", "run", "--watch", "game.asb"]).is_err(),
            "--watch should conflict with an explicit .asb path"
        );
    }

    #[test]
    fn watch_snapshot_detects_script_and_resource_edits_and_ignores_build() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::create_dir_all(root.join("build/linux/debug")).unwrap();
        fs::write(
            root.join("src/main.aside"),
            "fn main() { narrator(\"a\"); }\n",
        )
        .unwrap();

        let s0 = snapshot_project(root);
        assert_eq!(s0.len(), 1);

        // Changes under build/ must not alter the snapshot.
        fs::write(root.join("build/linux/debug/game.asb"), b"artifact").unwrap();
        assert_eq!(snapshot_project(root), s0);

        // Editing a script updates the snapshot.
        fs::write(
            root.join("src/main.aside"),
            "fn main() { narrator(\"edited\"); }\n",
        )
        .unwrap();
        let s1 = snapshot_project(root);
        assert_ne!(s1, s0);

        // Adding a resource updates the snapshot.
        fs::write(root.join("resources/bg.txt"), b"hello").unwrap();
        let s2 = snapshot_project(root);
        assert_ne!(s2, s1);
    }

    fn drive_game(game: &mut Game) {
        for _ in 0..256 {
            if !game.needs_tick() {
                break;
            }
            game.tick(SliceBudget::default(), || 0).unwrap();
            if game.session.reader().view().interaction.is_some() {
                break;
            }
        }
    }

    fn advance_dialogue(game: &mut Game) {
        let InteractionView::Dialogue(dialogue) = game.session.reader().view().interaction.unwrap()
        else {
            panic!("expected active dialogue");
        };
        let id = dialogue.id();
        let owner = game.session.reader().root_owner();
        for _ in 0..2 {
            if game
                .session
                .reader()
                .view()
                .interaction
                .is_none_or(|view| view.id() != id)
            {
                break;
            }
            let _ = game.session.step(
                Step::Read {
                    owner,
                    action: InputAction::Advance(id),
                },
                || 0,
            );
        }
        game.wake_input();
        drive_game(game);
    }

    #[cfg(feature = "window")]
    #[test]
    fn suspended_player_receives_only_the_latest_build_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.aside"),
            r#"fn main() { narrator("a"); }"#,
        )
        .unwrap();
        let opts = WatchBuildOptions {
            project_root: root.to_owned(),
            resource_target: ResourceTarget::default(),
            profile: BuildProfile::Debug,
            assets: None,
            save_directory: None,
        };
        let slot = reel_player::platform::desktop::ReloadSlot::default();
        let producer = slot.clone();
        for title in ["first", "second", "last"] {
            let mut story = compile_project_for_watch(&opts).unwrap();
            story.options.title = title.into();
            producer.publish(story);
        }
        assert_eq!(slot.take().unwrap().options.title, "last");
        assert!(slot.take().is_none());
    }

    #[test]
    fn watch_compile_error_preserves_running_session_and_recovers_on_fix() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        fs::create_dir_all(root.join("src")).unwrap();
        let v1 = r#"
fn main() {
    story.play("ch", {});
}
fn ch(state) {
    story.site("s1");
    narrator("First v1");
    story.site("s2");
    narrator("Second v1");
}
"#;
        fs::write(root.join("src/main.aside"), v1).unwrap();

        let opts = WatchBuildOptions {
            project_root: root.clone(),
            resource_target: ResourceTarget::default(),
            profile: BuildProfile::Debug,
            assets: None,
            save_directory: None,
        };
        let initial = compile_project_for_watch(&opts).expect("initial compile should succeed");
        let reading = Reading::new(SessionId(1), Epoch(1)).unwrap();
        let assets = initial.files.open().unwrap();
        let mut game = Game::from_compiled(
            reading,
            initial.story,
            &initial.options.locale,
            VmLimits::default(),
            assets,
            initial.options.translations.clone(),
        )
        .unwrap();
        drive_game(&mut game);
        advance_dialogue(&mut game);
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Second v1"
        ));

        // Introduce a compile error: rebuild fails cleanly while the running session stays alive.
        fs::write(root.join("src/main.aside"), "fn main( { broken syntax").unwrap();
        let err = compile_project_for_watch(&opts)
            .err()
            .expect("broken script must fail to compile");
        assert!(matches!(err, WatchCompileError::Source { .. }));
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Second v1"
        ));

        // Fix the script with updated text: rebuild succeeds and hot-reloads to exact site `s2`.
        let v2 = v1.replace("Second v1", "Second v2");
        fs::write(root.join("src/main.aside"), &v2).unwrap();
        let rebuilt = compile_project_for_watch(&opts).expect("fixed script should compile");
        let rebuilt_assets = rebuilt.files.open().unwrap();
        let report = game
            .hot_reload(
                rebuilt.story,
                rebuilt_assets,
                rebuilt.options.translations.clone(),
                &rebuilt.options,
                1_000,
            )
            .unwrap();
        assert_eq!(
            report,
            HotReloadReport::Restored(ReloadOutcome::ExactSite {
                site: "s2".into(),
                events_replayed: 1,
            })
        );
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Second v2"
        ));
    }
}
