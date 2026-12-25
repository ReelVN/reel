use jni::{JValue, JavaVM, jni_sig, jni_str, objects::JObject, refs::Global};
use reel_player::platform::android::{self, GameFile};
use std::{error::Error, ffi::CString, fs::File, io, os::fd::FromRawFd};
use winit::platform::android::activity::AndroidApp;

pub(super) fn run(app: AndroidApp) -> Result<(), Box<dyn Error>> {
    let private = app
        .internal_data_path()
        .ok_or("no app-private data directory")?;
    let root = app.external_data_path().unwrap_or_else(|| private.clone());
    let assets = app.asset_manager();
    let activity = app.clone();
    android::run(app, move || {
        let external = assets.open(c"reel.volumes").is_some();
        let game = android::load_game(root, private.join("saves"), |name| {
            if external && name.ends_with(".rpk") {
                return open_document(&activity, name);
            }
            let path = CString::new(format!("reel/{name}"))?;
            let asset = assets.open(&path).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("missing APK asset {name}"))
            })?;
            let region = asset.open_file_descriptor().map_err(|error| {
                io::Error::other(format!("APK asset {name} must be uncompressed: {error}"))
            })?;
            GameFile::region(region.fd.into(), region.offset as u64, region.size as u64)
        })?;
        crate::cache::retire(&private);
        Ok(game)
    })
}

// The document picker grants access to these URIs. Only the loader calls into
// Java. All streaming reads use the transferred descriptor on the IO worker.
#[allow(unsafe_code)]
fn open_document(app: &AndroidApp, name: &str) -> io::Result<GameFile> {
    // SAFETY: AndroidApp keeps its JavaVM and global activity reference alive
    // throughout the attached call. Neither reference is taken into ownership.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let descriptor = vm
        .attach_current_thread(|env| -> jni::errors::Result<i32> {
            let raw = app.activity_as_ptr() as jni::sys::jobject;
            // SAFETY: This borrows the global reference from the live AndroidApp.
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            let filename = env.new_string(name)?;
            env.call_method(
                activity,
                jni_str!("openReelVolume"),
                jni_sig!("(Ljava/lang/String;)I"),
                &[JValue::Object(&filename)],
            )?
            .i()
        })
        .map_err(|error| io::Error::other(format!("cannot open {name}: {error}")))?;
    // SAFETY: openReelVolume returns a fresh descriptor from detachFd(), or
    // throws an exception caught by the JNI call above.
    let file = unsafe { File::from_raw_fd(descriptor) };
    GameFile::document(file)
}
