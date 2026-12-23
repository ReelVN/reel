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

/// Prepare a compiled source session, including cached desktop effect shaders.
/// The material preview target remains independent of the executing backend.
pub fn prepare_story_assets(
    project_root: &Path,
    explicit: Option<PathBuf>,
    target: &ResourceTarget,
    effects: &reel_engine::aside::source::EffectProducts,
) -> io::Result<FileAssets> {
    let root = explicit.unwrap_or_else(|| project_root.join("resources"));
    let mut files = crate::resource_conversion::prepare_preview(project_root, &root, target)?
        .map(|prepared| prepared.files)
        .unwrap_or_default();
    let directory = target.clone().directory(root);
    if !effects.is_empty() {
        crate::prepare_effects::merge(
            &mut files,
            crate::prepare_effects::prepare(
                project_root,
                effects,
                crate::prepare_effects::Target::Desktop,
            )?,
            Some(&directory),
        )?;
    }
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
/// while retaining the package's catalogs, shaders and resource conversions.
pub fn load(
    path: &Path,
    assets: Option<PathBuf>,
    resource_target: ResourceTarget,
) -> Result<FileStory, String> {
    let project = project_root(path).map_err(|error| error.to_string())?;
    let project_resources = project.as_ref().map(|root| root.join("resources"));
    let mut loaded = reel_player::distribution::load(path, project_resources.as_deref())
        .map_err(|error| error.to_string())?;
    loaded.loose = assets.or(loaded.loose);
    let resource_files = if let (Some(project), Some(resources)) = (&project, &loaded.loose) {
        crate::resource_conversion::prepare_directory_if_configured(
            project,
            resources,
            &resource_target,
        )
        .map_err(|error| error.to_string())?
        .map(|prepared| prepared.files)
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
    fn shader_preview_maps_only_products_and_rejects_loose_conflicts() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let resources = root.join("resources");
        fs::create_dir(&resources).unwrap();
        fs::write(resources.join("ordinary.txt"), "loose source").unwrap();
        let checked = crate::check(
            "fn sample(pixel, amount: float = 0.5) -> float { amount }\nfn main() { effect(sample); }",
            "src/main.aside",
        )
        .unwrap();
        let target = ResourceTarget::parse("windows").unwrap();
        let preview = || prepare_story_assets(root, None, &target, &checked.effects);
        let FileSource::Directory {
            prepared: files, ..
        } = preview().unwrap().source
        else {
            panic!("source preview must keep directory fallback");
        };
        assert_eq!(files.len(), 1);
        let (name, shader) = files.first_key_value().unwrap();
        assert!(shader.is_file());
        let conflict = resources.join("@windows").join(name);
        fs::create_dir_all(conflict.parent().unwrap()).unwrap();
        let different_case = conflict.with_file_name("WGSL.reel-effect");
        fs::write(&different_case, "a different logical name").unwrap();
        preview().unwrap();
        fs::remove_file(different_case).unwrap();
        fs::write(conflict, "loose resource with a reserved name").unwrap();
        assert!(preview().unwrap_err().to_string().contains(name));
    }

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
            output: Some(root.join("build/export/debug")),
            overwrite: false,
            resources: vec![],
            text: vec![],
            resource_target: ResourceTarget::default(),
            pack_bytes: 4096.try_into().unwrap(),
            runtime: None,
        };
        let (output, _) = crate::distribution::export(&project, &artifact, &options).unwrap();
        let exported = output.join("game.asb");
        check(
            &exported,
            overlay(&exported, None),
            output.canonicalize().unwrap().join("resources"),
        );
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
