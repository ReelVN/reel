#[cfg(feature = "gxm")]
#[path = "src/common/effect/gxp_compiler.rs"]
#[allow(
    dead_code,
    reason = "the same SDK runner also fingerprints CLI cache products"
)]
mod gxp_compiler;
#[cfg(feature = "gxm")]
#[path = "build_support/shaders.rs"]
mod shaders;

// Both samplers decode sRGB before filtering. Bake the 256 x 256 possible
// straight channel/alpha pairs so uploads only move bytes on the render thread.
#[cfg(any(feature = "wgpu", feature = "gxm"))]
fn write_premultiplied_srgb(output: &std::path::Path) {
    use color::{AlphaColor, LinearSrgb, Srgb};
    let mut table = Vec::with_capacity(256 * 256);
    for a in 0..=255 {
        for c in 0..=255 {
            let rgba = AlphaColor::<Srgb>::new([c as f32 / 255., 0., 0., a as f32 / 255.]);
            let linear = rgba.convert::<LinearSrgb>().premultiply();
            let stored = AlphaColor::<LinearSrgb>::new(linear.components).convert::<Srgb>();
            table.push((stored.components[0] * 255.).round() as u8);
        }
    }
    std::fs::write(output.join("premul_srgb.bin"), table).unwrap();
}

fn main() {
    #[cfg(any(feature = "wgpu", feature = "gxm"))]
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    #[cfg(any(feature = "wgpu", feature = "gxm"))]
    write_premultiplied_srgb(&output);
    #[cfg(feature = "gxm")]
    {
        use gxp_compiler::{Compiler, Stage};
        println!("cargo:rerun-if-env-changed=REEL_PSP2CGC");
        println!("cargo:rerun-if-env-changed=SCE_PSP2_SDK_DIR");
        println!("cargo:rerun-if-env-changed=PATH");
        let compiler = Compiler::new().expect("locate Sony SDK offline shader compiler");
        for path in compiler.tool_files().unwrap() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
        for shader in shaders::sources() {
            let stage = if shader.vertex {
                Stage::Vertex
            } else {
                Stage::Fragment
            };
            let binary = compiler
                .compile(stage, &shader.source)
                .unwrap_or_else(|error| panic!("{}: {error}", shader.name));
            std::fs::write(output.join(format!("{}.gxp", shader.name)), binary).unwrap();
        }
    }
}
