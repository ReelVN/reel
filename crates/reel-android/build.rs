fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // The APK contains one shared object. Resolve OpenH264's C++ symbols
        // against the NDK archives before considering a shared C++ runtime.
        println!("cargo:rustc-link-lib=static:-bundle=c++_static");
        println!("cargo:rustc-link-lib=static:-bundle=c++abi");
        // NDK r27 still defaults to 4 KiB. Support devices with 16 KiB pages too.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
    }
}
