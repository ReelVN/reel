fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // The APK contains one shared object. Resolve OpenH264's C++ symbols
        // against the NDK archives before considering a shared C++ runtime.
        println!("cargo:rustc-link-lib=static:-bundle=c++_static");
        println!("cargo:rustc-link-lib=static:-bundle=c++abi");
        // NDK r27 still defaults to 4 KiB. Support devices with 16 KiB pages too.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
        // API 28 and 29 support packed relative relocations under Android's
        // original ELF tags. Newer loaders also recognize those tags.
        println!(
            "cargo:rustc-link-arg-cdylib=-Wl,--pack-dyn-relocs=android+relr,--use-android-relr-tags"
        );
    }
}
