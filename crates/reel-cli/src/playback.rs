//! Shared entry for author commands and the exported platform player.
use reel_engine::aside::source::CompiledStory;
use reel_package::resource_target::ResourceTarget;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

fn project_resources(path: &Path) -> io::Result<Option<PathBuf>> {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(crate::project::find(root)?.map(|project| project.root.join("resources")))
}

type ResourceFiles = BTreeMap<String, PathBuf>;

/// Prepare the current project's resource view, optionally selecting another
/// source directory through the same target rules and logical namespace.
pub fn prepare_assets(
    project_root: &Path,
    explicit: Option<PathBuf>,
    target: &ResourceTarget,
) -> io::Result<(PathBuf, Option<ResourceFiles>)> {
    let root = explicit.unwrap_or_else(|| project_root.join("resources"));
    let prepared =
        crate::resource_conversion::prepare_directory_if_configured(project_root, &root, target)?;
    Ok((root, prepared.map(|prepared| prepared.files)))
}

/// Prepare a compiled source session, including cached desktop effect shaders.
/// The material preview target remains independent of the executing backend.
pub fn prepare_story_assets(
    project_root: &Path,
    explicit: Option<PathBuf>,
    target: &ResourceTarget,
    effects: &reel_engine::aside::source::EffectProducts,
) -> io::Result<(PathBuf, Option<ResourceFiles>)> {
    let root = explicit.unwrap_or_else(|| project_root.join("resources"));
    let mut files = crate::resource_conversion::prepare_preview(project_root, &root, target)?
        .map(|prepared| prepared.files)
        .unwrap_or_default();
    if !effects.is_empty() {
        let loose = target.clone().directory(root.clone());
        crate::prepare_effects::merge(
            &mut files,
            crate::prepare_effects::prepare(
                project_root,
                effects,
                crate::prepare_effects::Target::Desktop,
            )?,
            Some(&loose),
        )?;
    }
    Ok((root, (!files.is_empty()).then_some(files)))
}

/// Refresh source preview hints for the actual selected or prepared resources.
pub fn select_story_image_hints(
    story: &mut CompiledStory,
    root: &Path,
    target: &ResourceTarget,
    files: Option<&ResourceFiles>,
) {
    story.visual_plan = crate::directory_visual_plan(
        &story.program,
        &target.clone().directory(root.to_path_buf()),
        files,
    )
    .map(Arc::new);
}

pub fn run(
    path: &Path,
    assets: Option<PathBuf>,
    saves: Option<PathBuf>,
    resource_target: ResourceTarget,
) -> Result<(), String> {
    let (story, mut options) = load(path, assets, resource_target)?;
    options.save_directory = saves;
    launch(story, options)
}

/// Prepare an ASB using the same resource selection as the platform player.
/// Embedding hosts can supply their own presentation, audio and storage services
/// while retaining the package's catalogs, shaders and resource conversions.
pub fn load(
    path: &Path,
    assets: Option<PathBuf>,
    resource_target: ResourceTarget,
) -> Result<
    (
        reel_engine::aside::source::CompiledStory,
        reel_player::player::PlayerOptions,
    ),
    String,
> {
    let project_resources = project_resources(path).map_err(|error| error.to_string())?;
    let loaded = reel_player::distribution::load(path, project_resources.as_deref())
        .map_err(|error| error.to_string())?;
    let assets = assets.or(loaded.loose);
    let (assets, resource_files) = if let Some(project_root) =
        project_resources.as_ref().and_then(|root| root.parent())
        && assets.is_some()
    {
        let (root, files) = prepare_assets(project_root, assets, &resource_target)
            .map_err(|error| error.to_string())?;
        (Some(root), files)
    } else {
        (assets, None)
    };
    let story = reel_player::distribution::story_from_package(loaded.package)
        .map_err(|error| error.to_string())?;
    let mut options = reel_player::player::PlayerOptions::default();
    options.assets.root = loaded.root;
    options.asset_packages = Some(loaded.packages);
    options.asset_overlay = assets;
    options.catalogs = std::sync::Arc::new(loaded.catalogs);
    options.resource_target = resource_target.as_str().to_owned();
    options.resource_files = resource_files;
    Ok((story, options))
}

pub fn standalone(executable: &Path, saves: Option<PathBuf>) -> Result<(), String> {
    use crate::distribution::desktop::{Identity, data_directory};
    let root = data_directory(executable).map_err(|error| error.to_string())?;
    let identity = Identity::read_release(&root).map_err(|error| error.to_string())?;
    let saves = match (saves, &identity) {
        (Some(saves), _) => saves,
        (None, Some(identity)) => identity.saves_path().map_err(|error| error.to_string())?,
        (None, None) => root.join("saves"),
    };
    let (story, mut options) = load(
        &root.join(reel_package::distribution::MAIN_PACKAGE),
        None,
        ResourceTarget::default(),
    )?;
    options.save_directory = Some(saves);
    if let Some(identity) = identity {
        options.title = identity.title;
        options.desktop_id = Some(identity.id);
    }
    launch(story, options)
}

/// Launch a compiled story with the shared player's resource and host settings.
pub fn launch(
    story: reel_engine::aside::source::CompiledStory,
    options: reel_player::player::PlayerOptions,
) -> Result<(), String> {
    #[cfg(feature = "window")]
    {
        reel_player::platform::desktop::run_story(story, options).map_err(|error| error.to_string())
    }
    #[cfg(not(feature = "window"))]
    {
        let _ = (story, options);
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
        let (_, files) = preview().unwrap();
        let files = files.unwrap();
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
        let overlay = |path: &Path, explicit| {
            load(path, explicit, ResourceTarget::default())
                .unwrap()
                .1
                .asset_overlay
        };
        assert_eq!(overlay(&package, None), Some(project.assets()));
        let standalone = temporary.path().join("single.asb");
        fs::copy(&package, &standalone).unwrap();
        assert_eq!(
            overlay(&standalone, None),
            Some(temporary.path().canonicalize().unwrap().join("resources"))
        );
        let options = crate::distribution::ExportOptions {
            output: root.join("build/export/debug"),
            overwrite: false,
            resources: vec![],
            text: vec![],
            resource_target: ResourceTarget::default(),
            pack_bytes: 4096.try_into().unwrap(),
            runtime: None,
        };
        crate::distribution::export(&project, &artifact, &options).unwrap();
        let exported = options.output.join("game.asb");
        assert_eq!(
            overlay(&exported, None),
            Some(options.output.canonicalize().unwrap().join("resources"))
        );
        let explicit = root.join("overrides");
        for path in [&package, &exported] {
            assert_eq!(
                overlay(path, Some(explicit.clone())),
                Some(explicit.clone())
            );
        }
    }
}
