//! Analytic Gaussian-blurred rounded rectangle paint sharing the color pipeline.
use super::GpuError;
use reel_ui::{
    frame::RecordLocation,
    imaging::BlurredRoundedRect,
    kurbo::Affine,
    peniko::color::LinearSrgb,
};

pub(crate) type Uniform = [[f32; 4]; 10];

/// Pack a blurred rounded rectangle into the shared 10x4 paint uniform buffer.
///
/// `values[4].w == 5.0` selects the analytic blurred rounded rectangle branch in
/// `paint.wgsl` and `paint.cg`.
pub(crate) fn uniform(
    draw: &BlurredRoundedRect,
    transform: Affine,
    opacity: f32,
    at: RecordLocation,
) -> Result<Option<Uniform>, GpuError> {
    let half_w = (draw.rect.width() * 0.5) as f32;
    let half_h = (draw.rect.height() * 0.5) as f32;
    if half_w <= 0. || half_h <= 0. || transform.determinant() == 0. {
        return Ok(None);
    }
    let radius = (draw.radius as f32).max(0.).min(half_w.min(half_h));
    let std_dev = (draw.std_dev as f32).max(0.);
    let color = draw
        .color
        .convert::<LinearSrgb>()
        .premultiply()
        .components
        .map(|v| v * opacity);
    let center = draw.rect.center();
    let inverse = transform.inverse().as_coeffs();
    let mut values = [[0.; 4]; 10];
    values[0] = color;
    values[1] = [half_w, half_h, radius, std_dev];
    values[4] = [
        inverse[0] as f32,
        inverse[2] as f32,
        (inverse[4] - center.x) as f32,
        5.,
    ];
    values[5] = [
        inverse[1] as f32,
        inverse[3] as f32,
        (inverse[5] - center.y) as f32,
        0.,
    ];
    if values.iter().flatten().any(|v| !v.is_finite()) {
        return Err(GpuError::Unsupported {
            at,
            record: "invalid blurred rounded rect parameters",
        });
    }
    Ok(Some(values))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_ui::{kurbo::Rect, peniko::Color};

    #[test]
    fn uniform_encodes_mode_and_clamped_radius() {
        let draw = BlurredRoundedRect {
            rect: Rect::new(10., 20., 110., 70.),
            color: Color::from_rgba8(0x10, 0x20, 0x30, 0x80),
            radius: 100.,
            std_dev: 6.,
            transform: Affine::IDENTITY,
            composite: reel_ui::imaging::Composite::default(),
        };
        let at = RecordLocation {
            fragment: 0,
            command: 0,
            mask_depth: 0,
            owner: reel_ui::core::NewWidget::new(reel_ui::widgets::Label::new("")).id(),
        };
        let u = uniform(&draw, Affine::IDENTITY, 1.0, at)
            .unwrap()
            .unwrap();
        assert_eq!(u[4][3], 5.0);
        assert_eq!(u[1], [50.0, 25.0, 25.0, 6.0]);
        assert_eq!(u[4][2], -60.0);
        assert_eq!(u[5][2], -45.0);
    }
}
