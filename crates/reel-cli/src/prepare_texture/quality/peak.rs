//! Bounded RGB565 endpoint fitting for isolated displayed-color outliers.
use super::{MAX_TEXEL_ERROR, decoded_pixel, display};

const BACKGROUNDS: [f32; 3] = [0., 0.18, 1.];
const MAX_BLOCKS: usize = 64;
pub(super) const MAX_REPAIR_TEXELS: u64 = MAX_BLOCKS as u64 * 16;
const MAX_COMBINATIONS: usize = 2_000_000;
const SELECTOR_LOW_BITS: u64 = 0x1111_1111_1111_1111;

type Costs = [[f32; 256]; 16];

struct ChannelFit {
    selectors: u64,
    lower_bound: f32,
    endpoints: [u16; 2],
    palette: [u8; 4],
}

/// Refit only rejected blocks. BC3 keeps the decoded alpha ramp and scores RGB
/// against the same backgrounds as the final image check.
pub(super) fn repair(
    source: &image::Rgba32FImage,
    width: u32,
    format: rgbcx::Format,
    srgb: bool,
    blocks: &[u8],
) -> Result<Option<Vec<u8>>, String> {
    let block_bytes = if format == rgbcx::Format::Bc1 { 8 } else { 16 };
    let columns = width / 4;
    let mut outliers = Vec::new();
    let mut decoded = [0; 64];
    let lookup: [f32; 256] = std::array::from_fn(|i| decoded_pixel([i as u8, 0, 0, 255], srgb)[0]);
    let display_codes = lookup.map(display);
    for (index, block) in blocks.chunks_exact(block_bytes).enumerate() {
        let x = index as u32 % columns * 4;
        let y = index as u32 / columns * 4;
        if x >= source.width() || y >= source.height() {
            continue;
        }
        rgbcx::decode_into(4, 4, block, format, &mut decoded).map_err(|err| err.to_string())?;
        let exceeds_limit = decoded
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(i, pixel)| {
                let px = x + i as u32 % 4;
                let py = y + i as u32 / 4;
                if px >= source.width() || py >= source.height() {
                    return false;
                }
                let expected = source.get_pixel(px, py).0;
                if expected[3] == 1. && (format == rgbcx::Format::Bc1 || pixel[3] == 255) {
                    return (0..3).any(|channel| {
                        (display(expected[channel]) - display_codes[usize::from(pixel[channel])])
                            .abs()
                            > f64::from(MAX_TEXEL_ERROR)
                    });
                }
                let alpha = f32::from(pixel[3]) / 255.;
                (0..3).any(|channel| {
                    let signal = lookup[usize::from(pixel[channel])].min(alpha);
                    let target =
                        BACKGROUNDS.map(|bg| display(expected[channel] + bg * (1. - expected[3])));
                    !sample_cost(target, signal, alpha).is_finite()
                })
            });
        if exceeds_limit {
            if outliers.len() == MAX_BLOCKS {
                return Ok(None);
            }
            outliers.push(index);
        }
    }
    if outliers.is_empty() {
        return Ok(None);
    }

    let mut remaining = MAX_COMBINATIONS;
    let mut revised = blocks.to_vec();
    for index in outliers {
        if remaining == 0 {
            return Ok(None);
        }
        let x = index as u32 % columns * 4;
        let y = index as u32 / columns * 4;
        let block = &mut revised[index * block_bytes..][..block_bytes];
        rgbcx::decode_into(4, 4, block, format, &mut decoded).map_err(|err| err.to_string())?;
        let costs = block_costs(source, [x, y], &decoded, &lookup, &display_codes, format);
        let Some(color) = search(&costs, format, &mut remaining) else {
            return Ok(None);
        };
        block[block_bytes - 8..].copy_from_slice(&color);
    }
    Ok(Some(revised))
}

fn sample_cost(expected: [f64; 3], signal: f32, alpha: f32) -> f32 {
    let mut squared = 0.;
    for (background, expected) in BACKGROUNDS.into_iter().zip(expected) {
        let error = (display(signal + background * (1. - alpha)) - expected).abs();
        if error > f64::from(MAX_TEXEL_ERROR) {
            return f32::INFINITY;
        }
        squared += error * error;
    }
    squared as f32
}

fn block_costs(
    source: &image::Rgba32FImage,
    [x, y]: [u32; 2],
    decoded: &[u8; 64],
    lookup: &[f32; 256],
    display_codes: &[f64; 256],
    format: rgbcx::Format,
) -> [Costs; 3] {
    let mut costs = [[[0.; 256]; 16]; 3];
    for (i, pixel) in decoded.as_chunks::<4>().0.iter().enumerate() {
        // Keep the repeated content edge fit when a block extends into padding.
        let px = (x + i as u32 % 4).min(source.width() - 1);
        let py = (y + i as u32 / 4).min(source.height() - 1);
        let expected = source.get_pixel(px, py).0;
        let alpha = if format == rgbcx::Format::Bc1 {
            1.
        } else {
            f32::from(pixel[3]) / 255.
        };
        for (channel, channel_costs) in costs.iter_mut().enumerate() {
            let texel = &mut channel_costs[i];
            if expected[3] == 1. && alpha == 1. {
                let target = display(expected[channel]);
                for (cost, &value) in texel.iter_mut().zip(display_codes) {
                    let error = (value - target).abs();
                    *cost = if error <= f64::from(MAX_TEXEL_ERROR) {
                        error.powi(2) as f32 * 3.
                    } else {
                        f32::INFINITY
                    };
                }
                continue;
            }
            let target = BACKGROUNDS.map(|bg| display(expected[channel] + bg * (1. - expected[3])));
            for (cost, &value) in texel.iter_mut().zip(lookup) {
                *cost = sample_cost(target, value.min(alpha), alpha);
            }
        }
    }
    costs
}

fn fits(channel: usize, costs: &Costs, four_interpolants: bool) -> Vec<ChannelFit> {
    let shift = [11, 5, 0][channel];
    let bits = [5, 6, 5][channel];
    let expand = |value: u16| (value << (8 - bits)) | (value >> (2 * bits - 8));
    let mut fits = Vec::with_capacity(1 << (bits * 2));
    for first in 0..1 << bits {
        let a = expand(first);
        'pair: for second in 0..1 << bits {
            let b = expand(second);
            let palette = if four_interpolants {
                [a, b, (2 * a + b) / 3, (a + 2 * b) / 3]
            } else {
                [a, b, (a + b) / 2, 0]
            }
            .map(|code| code as u8);
            let mut selectors = 0;
            let mut lower_bound = 0.;
            for (i, texel) in costs.iter().enumerate() {
                let mut mask = 0u64;
                let mut best = f32::INFINITY;
                for (selector, &code) in palette.iter().enumerate() {
                    let cost = texel[usize::from(code)];
                    if cost.is_finite() {
                        mask |= 1 << selector;
                        best = best.min(cost);
                    }
                }
                if mask == 0 {
                    continue 'pair;
                }
                selectors |= mask << (4 * i);
                lower_bound += best;
            }
            fits.push(ChannelFit {
                selectors,
                lower_bound,
                endpoints: [first << shift, second << shift],
                palette,
            });
        }
    }
    fits.sort_unstable_by(|a, b| a.lower_bound.total_cmp(&b.lower_bound));
    fits
}

fn all_texels_match(mask: u64) -> bool {
    (mask | mask >> 1 | mask >> 2 | mask >> 3) & SELECTOR_LOW_BITS == SELECTOR_LOW_BITS
}

fn search(costs: &[Costs; 3], format: rgbcx::Format, remaining: &mut usize) -> Option<[u8; 8]> {
    let mut best = None;
    let mut best_cost = f32::INFINITY;
    let modes: &[bool] = if format == rgbcx::Format::Bc1 {
        &[true, false]
    } else {
        &[true]
    };
    for &four_interpolants in modes {
        let channels = [0, 1, 2].map(|channel| fits(channel, &costs[channel], four_interpolants));
        let mut order = [0, 1, 2];
        order.sort_unstable_by_key(|&channel| channels[channel].len());
        let [first, second, third] = order.map(|channel| &channels[channel]);
        if first.is_empty() {
            continue;
        }
        let [first_costs, second_costs, third_costs] = order.map(|channel| &costs[channel]);
        for a in first {
            if a.lower_bound + second[0].lower_bound + third[0].lower_bound >= best_cost {
                break;
            }
            for b in second {
                let lower_bound = a.lower_bound + b.lower_bound;
                if lower_bound + third[0].lower_bound >= best_cost {
                    break;
                }
                let Some(left) = remaining.checked_sub(1) else {
                    return best;
                };
                *remaining = left;
                let shared = a.selectors & b.selectors;
                if !all_texels_match(shared) {
                    continue;
                }
                for c in third {
                    if lower_bound + c.lower_bound >= best_cost {
                        break;
                    }
                    let Some(left) = remaining.checked_sub(1) else {
                        return best;
                    };
                    *remaining = left;
                    let joint = shared & c.selectors;
                    if !all_texels_match(joint) {
                        continue;
                    }
                    let mut start = a.endpoints[0] | b.endpoints[0] | c.endpoints[0];
                    let mut end = a.endpoints[1] | b.endpoints[1] | c.endpoints[1];
                    if start == end && four_interpolants && format == rgbcx::Format::Bc1 {
                        continue;
                    }
                    let mut indices = 0u32;
                    let mut score = 0.;
                    for i in 0..16 {
                        let mask = (joint >> (i * 4)) & 15;
                        let (selector, squared) = (0..4)
                            .filter(|j| mask & (1 << j) != 0)
                            .map(|j| {
                                (
                                    j,
                                    first_costs[i][usize::from(a.palette[j])]
                                        + second_costs[i][usize::from(b.palette[j])]
                                        + third_costs[i][usize::from(c.palette[j])],
                                )
                            })
                            .min_by(|a, b| a.1.total_cmp(&b.1))
                            .expect("a shared selector for each texel");
                        indices |= (selector as u32) << (i * 2);
                        score += squared;
                    }
                    if score < best_cost {
                        if start != end && (start > end) != four_interpolants {
                            std::mem::swap(&mut start, &mut end);
                            // With four colors all selectors swap in pairs. In
                            // BC1's black mode the midpoint and black stay fixed.
                            let low_bits = 0x5555_5555;
                            indices ^= if four_interpolants {
                                low_bits
                            } else {
                                !(indices >> 1) & low_bits
                            };
                        }
                        let mut color = [0; 8];
                        color[..2].copy_from_slice(&start.to_le_bytes());
                        color[2..4].copy_from_slice(&end.to_le_bytes());
                        color[4..].copy_from_slice(&indices.to_le_bytes());
                        best = Some(color);
                        best_cost = score;
                    }
                }
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_changes_only_outlier_colors_and_preserves_bc3_alpha() {
        for format in [rgbcx::Format::Bc1, rgbcx::Format::Bc3] {
            let mut correct = Vec::new();
            if format == rgbcx::Format::Bc3 {
                // Every other texel uses 64/255 coverage.
                correct.extend_from_slice(&[255, 64, 8, 130, 32, 8, 130, 32]);
            }
            correct.extend_from_slice(&[0xff, 0xff, 0, 0, 0xe4, 0xe4, 0xe4, 0xe4]);
            let mut blocks = correct.repeat(2);
            let reference = rgbcx::decode(8, 4, &blocks, format).unwrap();
            let source = image::Rgba32FImage::from_fn(8, 4, |x, y| {
                let at = (y * 8 + x) as usize * 4;
                let mut pixel = decoded_pixel(reference[at..at + 4].try_into().unwrap(), true);
                for channel in 0..3 {
                    pixel[channel] = pixel[channel].min(pixel[3]);
                }
                image::Rgba(pixel)
            });
            let damaged_color = blocks.len() - 8;
            blocks[damaged_color..].fill(0);
            let repaired = repair(&source, 8, format, true, &blocks).unwrap().unwrap();
            assert_eq!(&repaired[..damaged_color], &blocks[..damaged_color]);
            let actual = rgbcx::decode(8, 4, &repaired, format).unwrap();
            let texture_format = if format == rgbcx::Format::Bc1 {
                super::super::TextureFormat::SrgbBc1Rgb
            } else {
                super::super::TextureFormat::SrgbBc3Rgba
            };
            let metrics = super::super::measure_samples(&source, |x, y| {
                let at = (y * 8 + x) as usize * 4;
                super::super::decoded_bc_pixel(
                    actual[at..at + 4].try_into().unwrap(),
                    texture_format,
                )
            })
            .finish();
            assert!(metrics.max_abs_error_codes <= MAX_TEXEL_ERROR);
        }
    }

    #[test]
    fn opaque_bc1_can_keep_black_and_three_colors_in_one_block() {
        let data = [0xe0, 0x07, 0xe0, 0xff, 0xe4, 0xe4, 0xe4, 0xe4];
        let pixels = rgbcx::decode(4, 4, &data, rgbcx::Format::Bc1).unwrap();
        let source = image::Rgba32FImage::from_fn(4, 4, |x, y| {
            let at = (y * 4 + x) as usize * 4;
            image::Rgba(super::super::decoded_bc_pixel(
                pixels[at..at + 4].try_into().unwrap(),
                super::super::TextureFormat::SrgbBc1Rgb,
            ))
        });
        let repaired = repair(&source, 4, rgbcx::Format::Bc1, true, &[0; 8])
            .unwrap()
            .unwrap();
        assert_eq!(repaired, data);
    }
}
