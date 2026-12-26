//! Author playback with project discovery and target-specific resource preparation.
use reel_package::resource_target::ResourceTarget;
use reel_player::{
    assets::AssetOptions,
    distribution::{FileAssets, FileSource, FileStory},
};
use std::{
    io,
    path::{Path, PathBuf},
};

fn project_root(path: &Path) -> io::Result<Option<PathBuf>> {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(crate::project::find(root)?.map(|project| project.root))
}

/// Prepare desktop shaders and select source assets for conversion on first use.
/// The material preview target remains independent of the executing backend.
pub fn prepare_story_assets(
    project_root: &Path,
    explicit: Option<PathBuf>,
    target: &ResourceTarget,
    effects: &reel_engine::aside::source::EffectProducts,
) -> io::Result<FileAssets> {
    let root = explicit.unwrap_or_else(|| project_root.join("resources"));
    let effects = crate::prepare_effects::prepare(
        project_root,
        effects,
        crate::prepare_effects::Target::Desktop,
    )?;
    let mut files =
        crate::resource_conversion::prepare_preview(project_root, &root, target, effects)?;
    if let Ok(source) = root.canonicalize() {
        files.files.retain(|_, file| !file.starts_with(&source));
    }
    let directory = target.clone().directory(root);
    Ok(FileAssets {
        options: AssetOptions::default(),
        source: FileSource::Directory {
            directory,
            prepared: files,
        },
    })
}

/// Prepare and launch an ASB with optional resource and save directory overrides.
pub fn run(
    path: &Path,
    assets: Option<PathBuf>,
    saves: Option<PathBuf>,
    resource_target: ResourceTarget,
) -> Result<(), String> {
    let mut game = load(path, assets, resource_target)?;
    game.options.save_directory = saves;
    launch(game)
}

/// Prepare an ASB using the same resource selection as the platform player.
/// Embedding hosts can supply their own presentation, audio and storage services
/// while retaining the package's translations, shaders and resource conversions.
pub fn load(
    path: &Path,
    assets: Option<PathBuf>,
    resource_target: ResourceTarget,
) -> Result<FileStory, String> {
    let project = project_root(path).map_err(|error| error.to_string())?;
    let project_resources = project.as_ref().map(|root| root.join("resources"));
    let mut loaded = reel_player::distribution::load(path, project_resources.as_deref())
        .map_err(|error| error.to_string())?;
    let editable = assets.is_some()
        || !matches!(
            loaded.package.distribution().and_then(|d| d.loose.as_ref()),
            Some(reel_package::distribution::LooseResources::Directory(_))
        );
    loaded.loose = assets.or(loaded.loose);
    let resource_files = if let Some(resources) = loaded.loose.as_ref().filter(|_| editable) {
        let root = project.as_deref().unwrap_or_else(|| {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
        });
        let selection = crate::resource_conversion::prepare_preview(
            root,
            resources,
            &resource_target,
            Default::default(),
        )
        .map_err(|e| e.to_string())?;
        selection.prepare.is_some().then_some(selection)
    } else {
        None
    };
    loaded
        .into_file_story(resource_target, resource_files)
        .map_err(|error| error.to_string())
}

/// Launch a compiled story with its file selection and host settings.
pub fn launch(game: FileStory) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        reel_player::platform::desktop::run_story(game).map_err(|error| error.to_string())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = game;
        Err("playback requires the complete Reel tool package; download the package containing the platform player".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn playback_resolves_project_standalone_export_and_explicit_asset_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::create_dir_all(root.join("build/debug")).unwrap();
        fs::write(root.join("src/main.aside"), "fn main() { 1 }").unwrap();
        let project =
            crate::project::load(&root).unwrap_or_else(|error| panic!("{:?}", error.failure));
        let checked = project.check().unwrap();
        let artifact =
            crate::build_export(&checked, "main::main", crate::BuildProfile::Debug).unwrap();
        let package = root.join("build/debug/game.asb");
        fs::write(&package, artifact.encode(None).unwrap()).unwrap();
        let target = ResourceTarget::parse("preview").unwrap();
        let check = |path: &Path, game: FileStory, expected: PathBuf| {
            let root = path.parent().unwrap().canonicalize().unwrap();
            assert_eq!(game.files.save_identity(), root);
            let FileSource::Archives {
                overlay: reel_player::assets::ArchiveOverlay::Loose(directory),
                ..
            } = game.files.source
            else {
                panic!("expected the ASB's directory overlay");
            };
            let variant = expected.join("@preview");
            fs::create_dir_all(&variant).unwrap();
            let probe = variant.join("probe.bin");
            fs::write(&probe, b"preview").unwrap();
            assert_eq!(directory.find_file("probe.bin").unwrap(), Some(probe));
        };
        let overlay = |path: &Path, explicit| load(path, explicit, target.clone()).unwrap();
        check(&package, overlay(&package, None), project.assets());
        let installed = reel_player::distribution::load(&package, None)
            .unwrap()
            .into_file_story(target.clone(), None)
            .unwrap();
        check(
            &package,
            installed,
            root.join("build/debug")
                .canonicalize()
                .unwrap()
                .join("resources"),
        );
        let standalone = temporary.path().join("single.asb");
        fs::copy(&package, &standalone).unwrap();
        check(
            &standalone,
            overlay(&standalone, None),
            temporary.path().canonicalize().unwrap().join("resources"),
        );
        let options = crate::distribution::ExportOptions {
            progress: &|_, _| {},
            output: Some(root.join("build/export/debug")),
            overwrite: false,
            resources: vec![],
            text: vec![],
            resource_target: ResourceTarget::default(),
            runtime: None,
        };
        let (output, _) = crate::distribution::export(&project, &artifact, &options).unwrap();
        let exported = output.join("game.asb");
        check(
            &exported,
            overlay(&exported, None),
            output.canonicalize().unwrap().join("resources"),
        );
        let tables = project.assets().join("@preview/tl");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("de.jsonl"), "invalid").unwrap();
        let error = load(&package, None, target.clone()).err().unwrap();
        assert!(error.contains("tl/de.jsonl:1"), "{error}");

        let explicit = root.join("overrides");
        for path in [&package, &exported] {
            check(
                path,
                overlay(path, Some(explicit.clone())),
                explicit.clone(),
            );
        }
    }
}
