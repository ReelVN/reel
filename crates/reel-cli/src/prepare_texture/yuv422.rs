//! Offline fitting of opaque YUV422 candidates against their filtered appearance.
use super::quality;
use image::{Rgba, Rgba32FImage};
use reel_core::texture::{TextureDescriptor, TextureStorageLayout, yuv422};

const VIEWS: [(f32, [f32; 2]); 4] = [
    (1., [0.5, 0.5]),
    (0.8, [0.5, 0.5]),
    (1.2, [0.25, 0.75]),
    (1.35, [0.625, 0.25]),
];

/// The largest filtered reference, one sampled-domain image, and pair fitting
/// scratch do not all overlap. Allow for row padding and metrics scratch.
pub(super) fn workspace_bytes(content: [u32; 2], storage: [u32; 2]) -> u128 {
    let pixels = u128::from(content[0]) * u128::from(content[1]);
    let render = content.map(|side| (side as f32 * 1.35).round().max(1.) as u32);
    pixels * 32
        + u128::from(render[0]) * u128::from(render[1]) * 16
        + u128::from(storage[0]) * u128::from(storage[1]) * 8
        + quality::scratch_bytes(render[0])
}

pub(super) fn encode(reference: &Rgba32FImage, descriptor: TextureDescriptor) -> Option<Vec<u8>> {
    let layout = descriptor.storage_layout;
    let [width, height] = descriptor.layout.content_size;
    let storage = descriptor.mip_size(0);
    let transformed = match layout {
        TextureStorageLayout::Yuv422Transposed => {
            Some(Rgba32FImage::from_fn(height, width, |x, y| {
                *reference.get_pixel(y, x)
            }))
        }
        TextureStorageLayout::Yuv422Shifted => {
            Some(Rgba32FImage::from_fn(width + 1, height, |x, y| {
                *reference.get_pixel(x.saturating_sub(1), y)
            }))
        }
        _ => None,
    };
    let source = transformed.as_ref().unwrap_or(reference);
    let pairs_per_row = storage[0] as usize / 2;
    let mut pairs = Vec::with_capacity(pairs_per_row * storage[1] as usize);
    for y in 0..storage[1] {
        for x in (0..storage[0]).step_by(2) {
            let a = source_codes(source, x, y);
            let b = source_codes(source, x + 1, y);
            pairs.push([
                round((a[2] + b[2]) * 0.5),
                round(a[0]),
                round((a[1] + b[1]) * 0.5),
                round(b[0]),
            ]);
        }
    }
    let acceptable =
        |pairs: &[[u8; 4]]| acceptable(reference, layout, source.width(), pairs_per_row, pairs);
    let pad = |pairs: &mut [[u8; 4]]| {
        repeat_padding(
            pairs,
            pairs_per_row,
            [source.width(), source.height()],
            layout,
        )
    };
    pad(&mut pairs);
    if acceptable(&pairs) {
        return Some(pairs.into_flattened());
    }
    let mut refitted = fit(source, pairs_per_row, &pairs);
    pad(&mut refitted);
    if !acceptable(&refitted) {
        refit_luma(source, pairs_per_row, &mut refitted);
        pad(&mut refitted);
        if !acceptable(&refitted) {
            return None;
        }
    }
    Some(refitted.into_flattened())
}

fn repeat_padding(
    pairs: &mut [[u8; 4]],
    stride: usize,
    [width, height]: [u32; 2],
    layout: TextureStorageLayout,
) {
    let (visible, bottom) = pairs.split_at_mut(stride * height as usize);
    let last = width.div_ceil(2) as usize - 1;
    for row in visible.chunks_exact_mut(stride) {
        if layout == TextureStorageLayout::Yuv422Shifted {
            row[0][1] = row[0][3];
        }
        if !width.is_multiple_of(2) {
            row[last][3] = row[last][1];
        }
        let [cr, _, cb, y] = row[last];
        row[last + 1..].fill([cr, y, cb, y]);
    }
    for row in bottom.chunks_exact_mut(stride) {
        row.copy_from_slice(&visible[visible.len() - stride..]);
    }
}

fn source_codes(source: &Rgba32FImage, x: u32, y: u32) -> [f32; 3] {
    let Rgba([r, g, b, _]) =
        *source.get_pixel(x.min(source.width() - 1), y.min(source.height() - 1));
    yuv422::codes([r, g, b])
}

fn round(value: f32) -> u8 {
    value.round() as u8
}

fn row(pairs: &[[u8; 4]], stride: usize, y: u32, width: u32) -> &[[u8; 4]] {
    let first = y as usize * stride;
    &pairs[first..first + width.div_ceil(2) as usize]
}

fn linear_sample(image: &Rgba32FImage, x: f32, y: f32) -> [f32; 4] {
    let x = x.clamp(0., (image.width() - 1) as f32);
    let y = y.clamp(0., (image.height() - 1) as f32);
    let [left, top] = [x as u32, y as u32];
    let right = (left + 1).min(image.width() - 1);
    let bottom = (top + 1).min(image.height() - 1);
    let [a, b, c, d] = [(left, top), (right, top), (left, bottom), (right, bottom)]
        .map(|(x, y)| image.get_pixel(x, y).0);
    let mix = |a, b, t| a + (b - a) * t;
    std::array::from_fn(|i| {
        mix(
            mix(a[i], b[i], x.fract()),
            mix(c[i], d[i], x.fract()),
            y.fract(),
        )
    })
}

fn acceptable(
    source: &Rgba32FImage,
    layout: TextureStorageLayout,
    physical_width: u32,
    stride: usize,
    pairs: &[[u8; 4]],
) -> bool {
    for centered_chroma in [false, true] {
        let carrier = Rgba32FImage::from_fn(source.width(), source.height(), |x, y| {
            let [x, y] = layout.physical_texel([x, y]);
            let [r, g, b] =
                yuv422::texel(row(pairs, stride, y, physical_width), x, centered_chroma);
            Rgba([r, g, b, 1.])
        });
        for (scale, phase) in VIEWS {
            let size = [source.width(), source.height()]
                .map(|side| (side as f32 * scale).round().max(1.) as u32);
            let location = |x, y| {
                [
                    (x as f32 + 0.5) / scale - phase[0],
                    (y as f32 + 0.5) / scale - phase[1],
                ]
            };
            let reference = Rgba32FImage::from_fn(size[0], size[1], |x, y| {
                let [x, y] = location(x, y);
                Rgba(linear_sample(source, x, y))
            });
            if !quality::sampled_acceptable(&reference, |x, y| {
                let [x, y] = location(x, y);
                let [r, g, b, _] = linear_sample(&carrier, x, y);
                [yuv422::linear(r), yuv422::linear(g), yuv422::linear(b), 1.]
            }) {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy, Default)]
struct Fit {
    residual: [f32; 4],
    weight: [f32; 4],
}

impl Fit {
    fn accumulate(&mut self, channel: usize, residual: f32, weight: f32) {
        self.residual[channel] += residual * weight;
        self.weight[channel] += weight;
    }
}

fn chroma_weights(x: u32, width: u32, centered: bool) -> [(u32, f32); 2] {
    if !centered {
        return [(x / 2, 1.), (0, 0.)];
    }
    let last = width.div_ceil(2) - 1;
    let at = (x as f32 * 0.5 - 0.25).clamp(0., last as f32);
    let left = at as u32;
    [(left, 1. - at.fract()), ((left + 1).min(last), at.fract())]
}

fn fit(source: &Rgba32FImage, stride: usize, pairs: &[[u8; 4]]) -> Vec<[u8; 4]> {
    let mut fitted = pairs.to_vec();
    let mut changes = vec![Fit::default(); pairs.len()];
    for _ in 0..2 {
        changes.fill(Fit::default());
        for y in 0..source.height() {
            for x in 0..source.width() {
                let right = (x + 1).min(source.width() - 1);
                let bottom = (y + 1).min(source.height() - 1);
                for (dx, dy, phase_weight) in
                    [(0., 0., 2.), (0.5, 0., 1.), (0., 0.5, 1.), (0.5, 0.5, 1.)]
                {
                    let [r, g, b, _] = linear_sample(source, x as f32 + dx, y as f32 + dy);
                    let target = yuv422::codes([r, g, b]);
                    let footprint = [
                        (x, y, (1. - dx) * (1. - dy)),
                        (right, y, dx * (1. - dy)),
                        (x, bottom, (1. - dx) * dy),
                        (right, bottom, dx * dy),
                    ];
                    let mut decoded = [[0.; 3]; 2];
                    for (px, py, weight) in footprint.into_iter().filter(|tap| tap.2 > 0.) {
                        let row = py as usize * stride;
                        let luma =
                            f32::from(fitted[row + px as usize / 2][1 + px as usize % 2 * 2]);
                        for (mode, value) in decoded.iter_mut().enumerate() {
                            value[0] += weight * luma;
                            for (column, mix) in chroma_weights(px, source.width(), mode == 1) {
                                let pair = fitted[row + column as usize];
                                value[1] += weight * mix * f32::from(pair[2]);
                                value[2] += weight * mix * f32::from(pair[0]);
                            }
                        }
                    }
                    for (px, py, weight) in footprint.into_iter().filter(|tap| tap.2 > 0.) {
                        let row = py as usize * stride;
                        let weight = weight * phase_weight;
                        changes[row + px as usize / 2].accumulate(
                            1 + px as usize % 2 * 2,
                            target[0] - decoded[0][0],
                            weight,
                        );
                        for (mode, rgb) in decoded.iter().enumerate() {
                            for (column, mix) in chroma_weights(px, source.width(), mode == 1) {
                                let change = &mut changes[row + column as usize];
                                change.accumulate(2, target[1] - rgb[1], weight * mix);
                                change.accumulate(0, target[2] - rgb[2], weight * mix);
                            }
                        }
                    }
                }
            }
        }
        for ((pair, original), change) in fitted.iter_mut().zip(pairs).zip(&changes) {
            for (i, value) in pair.iter_mut().enumerate() {
                let (step, high) = if i % 2 == 0 { (6., 240.) } else { (5., 235.) };
                let original = f32::from(original[i]);
                let delta = 0.85 * change.residual[i] / change.weight[i].max(f32::EPSILON);
                *value = round(
                    (f32::from(*value) + delta)
                        .clamp(original - step, original + step)
                        .clamp(16., high),
                );
            }
        }
    }
    fitted
}

fn refit_luma(source: &Rgba32FImage, stride: usize, pairs: &mut [[u8; 4]]) {
    for (x, y, pixel) in source.enumerate_pixels() {
        let width = source.width();
        let pair_index = y as usize * stride + x as usize / 2;
        let luma_index = 1 + x as usize % 2 * 2;
        let input = pairs[pair_index][luma_index];
        let target = pixel.0.map(quality::display);
        let score = |pairs: &[[u8; 4]], code| {
            let mut peak = 0_f64;
            let mut squared = 0.;
            for centered in [false, true] {
                let chroma = chroma_weights(x, width, centered);
                let [cb, cr] = [2, 0].map(|channel| {
                    chroma
                        .iter()
                        .map(|&(column, mix)| {
                            mix * f32::from(pairs[y as usize * stride + column as usize][channel])
                        })
                        .sum()
                });
                let rgb = yuv422::rgb(f32::from(code), cb, cr);
                for (channel, decoded) in rgb.into_iter().enumerate() {
                    let error = (quality::display(yuv422::linear(decoded)) - target[channel]).abs();
                    peak = peak.max(error);
                    squared += error * error;
                }
            }
            peak + 0.05 * (squared / 6.).sqrt() + 0.12 * f64::from(input.abs_diff(code))
        };
        let mut best = score(pairs, input);
        if best < 9. {
            continue;
        }
        let mut winner = input;
        for delta in [-2, 2, -4, 4, -6, 6, -8, 8] {
            let code = (i16::from(input) + delta).clamp(16, 235) as u8;
            let result = score(pairs, code);
            if result < best {
                best = result;
                winner = code;
            }
        }
        pairs[pair_index][luma_index] = winner;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_core::texture::{ColorEncoding, TextureFormat, TextureLayout};

    #[test]
    fn native_yuv_keeps_a_smooth_color_and_rejects_unrepresentable_chroma_edges() {
        let source = Rgba32FImage::from_pixel(17, 12, Rgba([0.20, 0.10, 0.06, 1.]));
        let mut descriptor = TextureDescriptor {
            format: TextureFormat::Yuv422,
            layout: TextureLayout {
                storage_size: [24, 12],
                ..TextureLayout::identity([17, 12])
            },
            storage_layout: TextureStorageLayout::Linear,
            mip_count: 1,
            source_encoding: ColorEncoding::Srgb,
        };
        let encoded = encode(&source, descriptor).expect("opaque smooth color");
        let row = encoded[..48].as_chunks::<4>().0;
        let [r, g, b] = yuv422::texel(row, 16, true).map(yuv422::linear);
        assert!((r - 0.20).abs() < 0.004);
        assert!((g - 0.10).abs() < 0.004);
        assert!((b - 0.06).abs() < 0.004);
        assert_eq!(row[8], row[11]);

        let source = Rgba32FImage::from_fn(32, 16, |x, _| {
            if x.is_multiple_of(2) {
                Rgba([1., 0., 0., 1.])
            } else {
                Rgba([0., 0., 1., 1.])
            }
        });
        descriptor.layout = TextureLayout::identity([32, 16]);
        assert!(encode(&source, descriptor).is_none());
    }

    #[test]
    fn alternative_pairings_preserve_visible_coordinates() {
        let content_size = [7, 12];
        let source = Rgba32FImage::from_fn(content_size[0], content_size[1], |x, y| {
            let value = 0.15 + x as f32 * 0.012 + y as f32 * 0.004;
            Rgba([value, value * 0.8, value * 0.6, 1.])
        });
        for (storage_layout, storage_size) in [
            (TextureStorageLayout::Yuv422Transposed, [7, 16]),
            (TextureStorageLayout::Yuv422Shifted, [8, 12]),
        ] {
            let descriptor = TextureDescriptor {
                format: TextureFormat::Yuv422,
                layout: TextureLayout {
                    storage_size,
                    ..TextureLayout::identity(content_size)
                },
                storage_layout,
                mip_count: 1,
                source_encoding: ColorEncoding::Srgb,
            };
            let encoded = encode(&source, descriptor).expect("smooth opaque image");
            descriptor.validate(encoded.len()).unwrap();
            let [width, height] = descriptor.mip_size(0);
            let stride = width as usize * 2;
            let texel = |x, y| {
                let row = &encoded[y as usize * stride..][..stride];
                yuv422::texel(row.as_chunks::<4>().0, x, false)
            };
            for (x, y, pixel) in source.enumerate_pixels() {
                let [u, v] = storage_layout.physical_texel([x, y]);
                let rgb = texel(u, v).map(yuv422::linear);
                assert!((rgb[0] - pixel[0]).abs() < 0.006);
            }
            let [left, top] = storage_layout.physical_texel([0, 0]);
            let [right, bottom] = storage_layout.physical_texel(content_size.map(|n| n - 1));
            for y in 0..height {
                for x in 0..width {
                    assert_eq!(
                        texel(x, y),
                        texel(x.clamp(left, right), y.clamp(top, bottom))
                    );
                }
            }
        }
    }
}
