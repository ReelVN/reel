//! Repository validation and reproducible measurement commands.
#![cfg(not(target_os = "vita"))]

pub mod package_size;
pub mod performance;
pub mod process;
pub mod save_inspect;

use std::path::{Path, PathBuf};

/// Return the root of the checkout used to build the tools.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repository root")
        .to_owned()
}
