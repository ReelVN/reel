use crate::install;
use reel_player::{distribution, platform::desktop, player::PlayerOptions};
use std::{
    error::Error,
    ffi::CString,
    io::{self, Read},
};
use winit::platform::android::activity::AndroidApp;

pub(super) fn run(app: AndroidApp) -> Result<(), Box<dyn Error>> {
    let data = app
        .internal_data_path()
        .ok_or("no app-private data directory")?;
    let assets = app.asset_manager();
    desktop::run_android(app, move || {
        let mut id = [0; 64];
        let mut marker = assets
            .open(c"reel.id")
            .ok_or_else(|| io::Error::other("missing reel.id"))?;
        if marker.length() != id.len() {
            return Err(io::Error::other("invalid reel.id length"));
        }
        marker.read_exact(&mut id)?;
        let files = assets
            .open_dir(c"reel")
            .ok_or_else(|| io::Error::other("missing reel assets"))?;
        let root = install::install(&data.join("reel"), &id, files, |name| {
            let path = CString::new(format!("reel/{name}"))?;
            let file = assets
                .open(&path)
                .ok_or_else(|| io::Error::other(format!("missing {name}")))?;
            Ok((file.length() as u64, file))
        })?;
        let loaded = distribution::load(&root.join("game.asb"), None)?;
        let story = distribution::story_from_package(loaded.package).map_err(io::Error::other)?;
        let mut options = PlayerOptions::default();
        options.assets.root = loaded.root;
        options.asset_packages = Some(loaded.packages);
        options.catalogs = loaded.catalogs.into();
        options.save_directory = Some(data.join("saves"));
        Ok((story, options))
    })
}
