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
    ) -> bool {
        use super::mesh::DirectPaint;
        self.0 && matches!(direct,Some(DirectPaint::Solid|DirectPaint::Rgba|DirectPaint::RegionalRgba))
    }
}

/// WGPU ordinary and instance color-only pipelines share this variant order.
#[cfg(feature = "wgpu")]
pub(crate) fn paint_index(paint: super::mesh::DirectPaint) -> usize {
    use super::mesh::DirectPaint;
    match paint {
        DirectPaint::Rgba => 0,
        DirectPaint::Solid => 1,
        DirectPaint::RegionalRgba => 2,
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
    #[cfg(feature = "wgpu")]
    #[test]
    fn bounded_paint_shader_validates_with_float_positions_and_uvs() {
        let source = include_str!("../gpu/paint_bounded.wgsl");
        crate::test_support::validate_wgsl("bounded paint", source);
        assert!(source.contains("position: vec4<f32>"));
        assert!(source.contains("uv: vec2<f32>"));
    }
    #[cfg(feature = "wgpu")]
    #[test]
    fn wgsl_precision_selection_retains_float_coordinates_and_hdr_fallback() {
        let source = include_str!("../gpu/composite.wgsl");
        for (unorm, f16) in [(false, false), (false, true), (true, false), (true, true)] {
            let generated = super::composite_wgsl(source, unorm, f16);
            assert_eq!(generated.starts_with("enable f16;"), unorm && f16);
            assert!(generated.contains("v.source_uv"));
            crate::test_support::validate_wgsl("composite", &generated);
        }
    }
}
