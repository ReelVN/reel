//! Play Asset Delivery with install-time packs. The installed splits are
//! ordinary, uncompressed AssetManager entries for the native player.
use super::{ANDROID_BUNDLE, invalid, jdk, run};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

// Budget stored bytes with room for ZIP and signing overhead. Play's actual
// limits apply to compressed downloads: https://support.google.com/googleplay/android-developer/answer/9859372
pub(super) const PACK_BYTES: u64 = 1_490_000_000;
const BASE_BYTES: u64 = 490_000_000;
const INSTALL_BYTES: u64 = 3_990_000_000;

pub(super) fn bundletool() -> io::Result<PathBuf> {
    let path = env::var_os("BUNDLETOOL_JAR")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .ok_or_else(|| invalid(
            "set BUNDLETOOL_JAR to the bundletool-all JAR from https://github.com/google/bundletool/releases for Play delivery",
        ))?;
    std::path::absolute(path)
}

pub(super) fn check_size(base: u64, volumes: u64) -> io::Result<()> {
    if base > BASE_BYTES {
        return Err(invalid(
            "runtime, ASB and RTP exceed Reel's 490 MB Play base budget",
        ));
    }
    if volumes > INSTALL_BYTES - base {
        return Err(invalid(
            "game exceeds Reel's 3.99 GB install-time Play budget. Reduce the assets or use delivery = \"external\" for direct installation",
        ));
    }
    Ok(())
}

const BUNDLE_CONFIG: &str = r#"{
    "compression": { "uncompressedGlob": ["assets/reel/**"] },
    "optimizations": {
        "uncompressNativeLibraries": { "enabled": true, "alignment": "PAGE_ALIGNMENT_16K" }
    }
}"#;

fn pack_manifest(id: &str, pack: &str) -> String {
    format!(
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:dist="http://schemas.android.com/apk/distribution" package="{id}" split="{pack}">
    <dist:module dist:type="asset-pack">
        <dist:delivery><dist:install-time/></dist:delivery>
        <dist:fusing dist:include="true"/>
    </dist:module>
    <application android:hasCode="false"/>
</manifest>"#
    )
}

pub(super) fn build(
    root: &Path,
    id: &str,
    resources: &[String],
    tools: &Path,
    platform: &Path,
    jar: &Path,
) -> io::Result<()> {
    // Group small author-selected volumes too. Play counts asset packs, not files.
    let mut modules = vec!["base.zip".to_owned()];
    let mut remaining = 0;
    let mut pack = PathBuf::new();
    for name in resources {
        let source = root.join("assets/reel").join(name);
        let size = fs::metadata(&source)?.len();
        if size > PACK_BYTES {
            return Err(invalid(format!(
                "{name} exceeds Reel's 1.49 GB Play asset pack budget. Reduce the largest asset or use delivery = \"external\" for direct installation"
            )));
        }
        if size > remaining {
            let module = format!("reelpack{}", modules.len());
            pack = root.join(&module);
            fs::create_dir_all(pack.join("assets/reel"))?;
            fs::write(pack.join("AndroidManifest.xml"), pack_manifest(id, &module))?;
            modules.push(format!("{module}.zip"));
            remaining = PACK_BYTES;
        }
        fs::rename(source, pack.join("assets/reel").join(name))?;
        remaining -= size;
    }
    for module in &modules {
        let zip = root.join(module);
        let base = module == "base.zip";
        let directory = if base {
            root.to_owned()
        } else {
            zip.with_extension("")
        };
        compile_module(&directory, tools, platform, &zip, base)?;
    }
    fs::write(root.join("BundleConfig.json"), BUNDLE_CONFIG)?;
    run(Command::new(jdk("java"))
        .current_dir(root)
        .arg("-jar")
        .arg(jar)
        .arg("build-bundle")
        .arg(format!("--modules={}", modules.join(",")))
        .arg("--config=BundleConfig.json")
        .arg(format!("--output={ANDROID_BUNDLE}")))
}

fn compile_module(
    root: &Path,
    tools: &Path,
    platform: &Path,
    zip: &Path,
    base: bool,
) -> io::Result<()> {
    run(Command::new(tools.join("aapt2"))
        .current_dir(root)
        .args([
            "link",
            "--proto-format",
            "--manifest",
            "AndroidManifest.xml",
            "-I",
        ])
        .arg(platform)
        .args(["-o", "module.apk"]))?;
    let manifest = root.join("manifest");
    fs::create_dir(&manifest)?;
    run(Command::new(jdk("jar"))
        .current_dir(&manifest)
        .args([
            "--extract",
            "--file",
            "../module.apk",
            "AndroidManifest.xml",
        ])
        .args(base.then_some("resources.pb")))?;
    let mut module = Command::new(jdk("jar"));
    module
        .current_dir(root)
        .args(["--create", "--file"])
        .arg(zip)
        .args(["--no-manifest", "--no-compress", "manifest", "assets"]);
    if base {
        fs::rename(manifest.join("resources.pb"), root.join("resources.pb"))?;
        module.args(["resources.pb", "lib"]);
    }
    run(&mut module)?;
    // Drop the staged volumes before bundletool streams the module into the AAB.
    fs::remove_dir_all(root.join("assets"))
}
