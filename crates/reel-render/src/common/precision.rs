//! Shared precision domain for bounded target composition.
//!
//! Only UNORM source/coverage multiplied by opacity in [0,1] admits binary16.
//! Each input conversion or multiplication contributes at most 2^-12 absolute
//! error (including flushed subnormal inputs). Source-over has three such
//! steps; coverage composition has five. Coordinates, windows, arbitrary
//! authored expressions, transfer functions and HDR attachments remain float32.
//! GXM transitions also admit bounded UNORM interpolation. Including input,
//! progress, difference, product and sum rounding gives <=7*2^-12 absolute error.
/// Construction-time proof that all vertex color components lie in [0, 1].
/// Unknown, negative, HDR and non-finite inputs retain float32 paint arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BoundedColor(bool);
impl BoundedColor {
    pub const UNKNOWN: Self = Self(false);
    pub fn new(color: [f32; 4]) -> Self {
        Self(color.into_iter().all(|v| (0.0..=1.0).contains(&v)))
    }
    pub fn intersect(self, other: Self) -> Self {
        Self(self.0 && other.0)
    }
    pub fn paint(
        self,
        direct: Option<super::mesh::DirectPaint>,
        format: Option<reel_core::texture::TextureFormat>,
    ) -> bool {
        use super::mesh::DirectPaint;
        use reel_core::texture::TextureFormat;
        self.0
            && match direct {
                Some(DirectPaint::Solid) => true,
                Some(
                    DirectPaint::Rgba
                    | DirectPaint::Bc1
                    | DirectPaint::Bc3
                    | DirectPaint::RegionalRgba
                    | DirectPaint::RegionalBc1
                    | DirectPaint::RegionalBc3,
                ) => matches!(
                    format,
                    Some(
                        TextureFormat::Rgba8
                            | TextureFormat::Bgra8
                            | TextureFormat::Rgb8
                            | TextureFormat::Indexed8Rgba
                            | TextureFormat::Bc1Rgb
                            | TextureFormat::Bc3Rgba
                            | TextureFormat::SrgbBc1Rgb
                            | TextureFormat::SrgbBc3Rgba
                            | TextureFormat::SrgbRgb8
                            | TextureFormat::SrgbRgba8
                            | TextureFormat::Yuv422
                    )
                ),
                _ => false,
            }
    }
}

/// WGPU ordinary and instance color-only pipelines share this variant order.
#[cfg(feature = "wgpu")]
pub(crate) fn paint_index(paint: super::mesh::DirectPaint) -> usize {
    use super::mesh::DirectPaint;
    match paint {
        DirectPaint::Rgba => 0,
        DirectPaint::Bc1 => 1,
        DirectPaint::Bc3 => 2,
        DirectPaint::Solid => 3,
        DirectPaint::RegionalRgba => 4,
        DirectPaint::RegionalBc1 => 5,
        DirectPaint::RegionalBc3 => 6,
        DirectPaint::Coverage => unreachable!("coverage retains its ordinary precision"),
    }
}

#[cfg(feature = "wgpu")]
pub(crate) fn composite_wgsl(
    source: &str,
    unorm: bool,
    native_f16: bool,
) -> std::borrow::Cow<'_, str> {
    if !unorm || !native_f16 {
        return std::borrow::Cow::Borrowed(source);
    }
    let source = source.replace(
        "return textureSample(source, linear_sampler, v.source_uv) * params.opacity;",
        "return vec4<f32>(vec4<f16>(textureSample(source, linear_sampler, v.source_uv)) * f16(params.opacity));"
    ).replace(
        "return textureSample(source, linear_sampler, v.source_uv) * clamp(mask_alpha(v), 0.0, 1.0) * params.opacity;",
        "return vec4<f32>(vec4<f16>(textureSample(source, linear_sampler, v.source_uv)) * f16(mask_alpha(v)) * f16(params.opacity));"
    );
    std::borrow::Cow::Owned(format!("enable f16;\n{source}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn paint_proof_rejects_hdr_unknown_and_non_finite_inputs() {
        use super::BoundedColor;
        use crate::common::mesh::DirectPaint;
        use reel_core::texture::TextureFormat;
        for value in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
            assert!(!BoundedColor::new([value; 4]).paint(Some(DirectPaint::Solid), None));
        }
        let bounded = BoundedColor::new([0., 0.25, 0.5, 1.]);
        assert!(bounded.paint(Some(DirectPaint::Solid), None));
        assert!(bounded.paint(Some(DirectPaint::Rgba), Some(TextureFormat::Rgba8)));
        assert!(!bounded.paint(
            Some(DirectPaint::Rgba),
            Some(TextureFormat::LinearRgba16Float)
        ));
        assert!(!bounded.paint(Some(DirectPaint::Rgba), None));
        for paint in [
            DirectPaint::RegionalRgba,
            DirectPaint::RegionalBc1,
            DirectPaint::RegionalBc3,
        ] {
            assert!(bounded.paint(Some(paint), Some(TextureFormat::Rgba8)));
            assert!(!bounded.paint(Some(paint), Some(TextureFormat::LinearRgba16Float)));
        }
        assert!(
            !bounded
                .intersect(BoundedColor::UNKNOWN)
                .paint(Some(DirectPaint::Solid), None)
        );
    }
    #[cfg(feature = "wgpu")]
    #[test]
    fn bounded_paint_shader_validates_with_float_positions_and_uvs() {
        let source = include_str!("../gpu/paint_bounded.wgsl");
        let module = wgpu::naga::front::wgsl::parse_str(source).unwrap();
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
        assert!(source.contains("position: vec4<f32>"));
        assert!(source.contains("uv: vec2<f32>"));
    }
    #[cfg(feature = "wgpu")]
    #[test]
    fn wgsl_precision_selection_retains_float_coordinates_and_hdr_fallback() {
        use wgpu::naga;
        let source = include_str!("../gpu/composite.wgsl");
        for (unorm, f16) in [(false, false), (false, true), (true, false), (true, true)] {
            let generated = super::composite_wgsl(source, unorm, f16);
            assert_eq!(generated.starts_with("enable f16;"), unorm && f16);
            assert!(generated.contains("v.source_uv"));
            let module = naga::front::wgsl::parse_str(&generated).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
}
