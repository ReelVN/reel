//! Locate Reel projects for the native Aside language server.

use aside_lsp::ServerOptions;
use reel_engine::aside::source::{api, resource_literals};
use reel_package::resource_target::ResourceTarget;
use std::{collections::HashMap, sync::Arc};

pub use reel_editor::host_context;

/// Use Reel's editor declarations and discover source roots on the local disk.
pub fn options() -> ServerOptions {
    options_for_target(ResourceTarget::default())
}

/// Analyze the same target constants and resource overlays as `reel check`.
pub fn options_for_target(target: ResourceTarget) -> ServerOptions {
    let mut api = api().clone();
    let value = Some(Arc::new(aside_compiler::semantic::CompileConstant::Utf8(
        target.as_str().into(),
    )));
    api.modules
        .iter_mut()
        .find(|module| module.canonical_path == "reel::build")
        .expect("registered build module")
        .exports[0]
        .constant = value.clone();
    api.constants
        .iter_mut()
        .find(|declaration| {
            declaration
                .symbol
                .reference
                .as_ref()
                .is_some_and(|reference| {
                    reference.module == "reel::build"
                        && reference.export.as_deref() == Some("target")
                })
        })
        .expect("registered build target declaration")
        .symbol
        .constant = value;
    let mut options = reel_editor::options_with_api(&api);
    options.project_prefix = Some("game".into());
    options.source_root = Some(|directory, exists| {
        crate::project::locate_with(directory, exists)
            .ok()
            .map(|project| project.root.join("src"))
    });
    options.source_watch_root = Some(|path| {
        crate::project::locate_with(path.parent()?, &std::path::Path::is_file)
            .ok()
            .map(|project| project.root.join("resources"))
    });
    let analyze = options
        .source_analysis
        .take()
        .expect("Reel source analysis");
    let diagnostic_target = target.clone();
    options.source_analysis = Some(Arc::new(move |module, path| {
        let mut features = analyze(module, path);
        if let Some(directory) = path.and_then(std::path::Path::parent)
            && let Ok(project) = crate::project::locate(directory)
            && let Some(selected) = module.selected_branches()
        {
            let resources = diagnostic_target
                .clone()
                .directory(project.root.join("resources"));
            features
                .diagnostics
                .extend(crate::resource_files::literal_warnings(
                    module,
                    &selected,
                    &diagnostic_target,
                    &resources,
                    &mut HashMap::new(),
                ));
        }
        features
    }));
    options.source_completion = Some(Arc::new(move |module, path, offset| {
        let literal = resource_literals(module, None).find(|literal| {
            let start = u32::from(literal.range.start()) as usize;
            let end = u32::from(literal.range.end()) as usize;
            start < offset && offset <= end
        })?;
        let project = crate::project::locate(path.parent()?).ok()?;
        let values = crate::resource_files::complete_path(
            &project.root.join("resources"),
            &target,
            &literal.path,
        );
        Some((literal.range, values))
    }));
    options
}
