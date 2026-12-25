//! Semantic test backends and shared recording fixtures.
#[cfg(test)]
mod contracts;
mod recording;

pub use recording::{ConsumerLimits, NullBackend, RecordingBackend};

#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
pub(crate) const LATIN_FONT: &[u8] = include_bytes!(
    "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
);
#[cfg(all(test, feature = "wgpu"))]
pub(crate) const SHAPING_FONT: &[u8] =
    include_bytes!("../../../tests/fixtures/fonts/reel-shaping/ReelShaping-Regular.ttf");

#[cfg(all(test, feature = "wgpu"))]
pub(crate) fn validate_wgsl(name: &str, source: &str) -> wgpu::naga::Module {
    use wgpu::naga::{
        front::wgsl,
        valid::{Validator, ValidationFlags, Capabilities},
    };
    let module =
        wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(source)));
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}\n{source}"));
    module
}

#[cfg(test)]
#[allow(dead_code, reason = "shared UI recording fixture")]
#[path = "../../reel-ui/tests/support/fixture.rs"]
pub(crate) mod fixture;
#[cfg(test)]
#[allow(dead_code, reason = "shared frame recording fixture")]
#[path = "../../reel-ui/tests/support/r01_fixture.rs"]
pub(crate) mod r01_fixture;

/// Build the legacy inline test brush from an explicit owning pixel reader.
#[cfg(all(test, any(feature = "wgpu", feature = "gxm")))]
pub(crate) fn image_data(lease: &reel_ui::resources::ResourceLease) -> reel_ui::peniko::ImageData {
    let image = lease.image_descriptor().expect("test image descriptor");
    let pixels = lease.read_pixels().expect("test image pixels");
    reel_ui::peniko::ImageData {
        data: pixels.blob(),
        format: reel_ui::peniko::ImageFormat::Rgba8,
        alpha_type: image.alpha_type,
        width: image.layout.storage_size[0],
        height: image.layout.storage_size[1],
    }
}
