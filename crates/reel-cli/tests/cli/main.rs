#[path = "../support"]
mod support {
    #[allow(dead_code, reason = "shared offline audio harness for scenario tests")]
    pub mod audio;
    #[allow(dead_code, reason = "shared author fixture helpers for scenario tests")]
    pub mod author;
    #[allow(dead_code, reason = "shared CLI invocation helpers")]
    pub mod cli;
    #[allow(dead_code, reason = "shared session/package runner helpers")]
    pub mod run;
    #[allow(dead_code, reason = "shared capture helpers for scenario tests")]
    pub mod scenario_capture;
}

mod api_schema;
mod asb;
#[cfg(all(
    feature = "native-tests",
    any(target_os = "windows", target_os = "linux", target_os = "macos")
))]
mod author_audio;
mod build;
mod build_targets;
mod check;
mod check_fix;
mod conversion_dependencies;
mod distribution;
mod editor;
mod effect_assets;
mod effect_products;
mod format;
mod large_script;
mod project_scenarios;
mod project_workflow;
mod render;
