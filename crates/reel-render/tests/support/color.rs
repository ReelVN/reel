//! Independent f64 test oracle; production conversion uses Peniko/color.
pub fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}
pub fn linear_premultiplied(srgb_straight: [f64; 4]) -> [f64; 4] {
    let [r, g, b, a] = srgb_straight;
    [
        srgb_to_linear(r) * a,
        srgb_to_linear(g) * a,
        srgb_to_linear(b) * a,
        a,
    ]
}
