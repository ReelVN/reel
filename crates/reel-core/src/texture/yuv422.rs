//! Color and byte ordering for single-level opaque prepared YUV422.

/// The offset keeps the transfer curve's slope finite in the shadows.
pub const BIAS: f32 = 0.003;

/// Map linear RGB to unrounded BT.601 limited-range Y, Cb and Cr codes.
pub fn codes(rgb: [f32; 3]) -> [f32; 3] {
    let floor = BIAS.sqrt();
    let span = (1. + BIAS).sqrt() - floor;
    let [r, g, b] = rgb.map(|value| ((value.clamp(0., 1.) + BIAS).sqrt() - floor) / span);
    let y = 0.299 * r + 0.587 * g + 0.114 * b;
    [
        16. + 219. * y,
        128. + 224. * (b - y) / 1.772,
        128. + 224. * (r - y) / 1.402,
    ]
}

/// Decode native YUV components into the RGB values in the sampler's domain.
pub fn rgb(y: f32, cb: f32, cr: f32) -> [f32; 3] {
    let y = (y - 16.) / 219.;
    let b = (cb - 128.) * (1.772 / 224.);
    let r = (cr - 128.) * (1.402 / 224.);
    [y + r, y - (0.299 * r + 0.114 * b) / 0.587, y + b].map(|value| value.clamp(0., 1.))
}

/// Apply the same post-sampling transfer curve as the Vita fragment program.
pub fn linear(code: f32) -> f32 {
    let floor = BIAS.sqrt();
    let x = code.clamp(0., 1.) * ((1. + BIAS).sqrt() - floor);
    x * (x + 2. * floor)
}

/// Sample one texel from a row of native pairs. Centered chroma is an
/// alternative reconstruction used by the offline quality check.
pub fn texel(row: &[[u8; 4]], x: u32, centered_chroma: bool) -> [f32; 3] {
    let pair = row[x as usize / 2];
    let y = f32::from(pair[1 + (x as usize % 2) * 2]);
    let [cb, cr] = if centered_chroma {
        let at = (x as f32 * 0.5 - 0.25).clamp(0., (row.len() - 1) as f32);
        let left = row[at as usize];
        let right = row[(at as usize + 1).min(row.len() - 1)];
        [2, 0].map(|i| f32::from(left[i]) + at.fract() * (f32::from(right[i]) - f32::from(left[i])))
    } else {
        [pair[2], pair[0]].map(f32::from)
    };
    rgb(y, cb, cr)
}
