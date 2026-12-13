//! Repository validation and reproducible measurement commands.
#![cfg(not(target_os = "vita"))]

pub mod audio;
mod cargo_artifacts;
pub mod frame_cost;
pub mod maintenance;
pub mod package_size;
pub mod performance;
pub mod process;
pub mod render_cost;
pub mod save_inspect;

use std::path::{Path, PathBuf};

use cargo_artifacts::cargo_artifacts;

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repository root")
        .to_owned()
}
