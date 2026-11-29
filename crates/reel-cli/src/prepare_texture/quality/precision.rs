//! Retain shadow precision without storing unnecessary half-float mantissa detail.
use super::{display, measure_samples};
use std::sync::LazyLock;

const BITS: [u32; 4] = [6, 7, 8, 10];
static RGB: LazyLock<[Box<[f32]>; 4]> = LazyLock::new(|| {
    BITS.map(|bits| {
        let maximum = (1 << bits) - 1;
        (0..=maximum)
            .map(|index| {
                let value = index as f32 / maximum as f32;
                let linear = if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                };
                half::f16::from_f32(linear).to_f32()
            })
            .collect()
    })
});

pub(crate) fn pixel(pixel: [f32; 4], bits: u32) -> [f32; 4] {
    let alpha = half::f16::from_f32(pixel[3]).to_f32();
    std::array::from_fn(|channel| {
        if channel == 3 {
            return alpha;
        }
        if bits == 16 {
            return half::f16::from_f32(pixel[channel]).to_f32().min(alpha);
        }
        let table = &RGB[BITS.iter().position(|&value| value == bits).unwrap()];
        let index = (display(pixel[channel]) / 255. * (table.len() - 1) as f64).round() as usize;
        table[index.min(table.len() - 1)].min(alpha)
    })
}

pub(crate) fn choose(reference: &image::Rgba32FImage) -> u32 {
    for bits in BITS {
        let metrics =
            measure_samples(reference, |x, y| pixel(reference.get_pixel(x, y).0, bits)).finish();
        if !metrics.needs_refinement() {
            return bits;
        }
    }
    16
}
