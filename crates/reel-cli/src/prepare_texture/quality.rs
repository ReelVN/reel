//! Select BC color fitting by displayed error while retaining its fixed GPU footprint.
use super::*;
use std::sync::LazyLock;

mod alpha;
mod color;
mod peak;
pub(super) mod precision;

#[cfg(test)]
mod probe;
#[cfg(test)]
mod shader_probe;

const MAX_TEXEL_ERROR: u16 = 24;
const TEXEL_P99_LIMIT: u16 = 8;
const PERCEPTUAL_P99_LIMIT: u16 = 4;

#[derive(serde::Serialize)]
pub(super) struct Metrics {
    display_rmse_codes: f64,
    p99_abs_error_codes: u16,
    max_abs_error_codes: u16,
    worst_region_rmse_codes: f64,
    perceptual_rmse_codes: f64,
    perceptual_p99_error_codes: u16,
    alpha_rmse_codes: f64,
    translucent_rmse_codes: f64,
    filtered_translucent_rmse_codes: f64,
    filtered_translucent_max_error_codes: u16,
    smooth_bias_rmse_codes: f64,
    smooth_gradient_rmse_codes: f64,
    #[serde(skip)]
    minimum_texels_to_repair: u64,
}

impl Metrics {
    pub(super) fn needs_refinement(&self) -> bool {
        // Fine texture can mask small texel errors. Flat colors, gradients and
        // translucent edges retain strict limits, with a separate absolute tail cap.
        self.perceptual_rmse_codes > 1.
            || self.perceptual_p99_error_codes > PERCEPTUAL_P99_LIMIT
            || self.p99_abs_error_codes > TEXEL_P99_LIMIT
            || self.max_abs_error_codes > MAX_TEXEL_ERROR
            || self.worst_region_rmse_codes > 6.
            || self.smooth_bias_rmse_codes > 0.5
            || self.smooth_gradient_rmse_codes > 0.5
            || self.translucent_rmse_codes > 1.
            || self.filtered_translucent_rmse_codes > 1.
            || self.filtered_translucent_max_error_codes > 8
    }

    pub(super) fn can_refit_palette(&self) -> bool {
        // A discrete centroid adjustment can recover candidates near the
        // quality limits without spending repeated fits on complex textures.
        self.perceptual_rmse_codes <= 2.
            && self.translucent_rmse_codes <= 2.
            && self.filtered_translucent_rmse_codes <= 2.
            && self.max_abs_error_codes <= MAX_TEXEL_ERROR * 2
    }

    fn score(&self) -> f64 {
        self.display_rmse_codes.powi(2)
            + self.smooth_bias_rmse_codes.powi(2)
            + self.smooth_gradient_rmse_codes.powi(2)
            + self.filtered_translucent_rmse_codes.powi(2)
    }

    fn improves(&self, baseline: &Self) -> bool {
        if self.needs_refinement() != baseline.needs_refinement() {
            return !self.needs_refinement();
        }
        self.score() < baseline.score()
            && self.p99_abs_error_codes <= baseline.p99_abs_error_codes
            && self.max_abs_error_codes <= baseline.max_abs_error_codes
            && self.translucent_rmse_codes <= baseline.translucent_rmse_codes
            && self.alpha_rmse_codes <= baseline.alpha_rmse_codes
    }
}

pub(crate) fn encode(
    linear: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
    repair_peaks: bool,
) -> Result<(Vec<u8>, bool), String> {
    let [width, height] = descriptor.layout.storage_size;
    let format = if matches!(
        descriptor.format,
        TextureFormat::Bc1Rgb | TextureFormat::SrgbBc1Rgb
    ) {
        rgbcx::Format::Bc1
    } else {
        rgbcx::Format::Bc3
    };
    let candidate = |quality| {
        let pixels = quantized_pixels(linear, descriptor, Dither::None);
        rgbcx::encode_parallel(width, height, pixels.as_raw(), format, quality)
            .map_err(|error| error.to_string())
    };
    let assess = |blocks: &[u8]| {
        let decoded =
            rgbcx::decode(width, height, blocks, format).map_err(|error| error.to_string())?;
        Ok::<_, String>(
            measure_samples(linear, |x, y| {
                let at = (y as usize * width as usize + x as usize) * 4;
                decoded_bc_pixel(decoded[at..at + 4].try_into().unwrap(), descriptor.format)
            })
            .finish(),
        )
    };
    let finish = |blocks: Vec<u8>, error: &Metrics| {
        // A repaired block can fix more than one quality limit. The histograms
        // still give a lower bound on how many texels must change to pass.
        if repair_peaks
            && error.max_abs_error_codes > MAX_TEXEL_ERROR
            && error.minimum_texels_to_repair <= peak::MAX_REPAIR_TEXELS
            && let Some(repaired) =
                peak::repair(linear, width, format, descriptor.format.is_srgb(), &blocks)?
            && !assess(&repaired)?.needs_refinement()
        {
            return Ok((repaired, true));
        }
        Ok::<_, String>((blocks, !error.needs_refinement()))
    };
    let baseline = candidate(rgbcx::Quality::Balanced)?;
    let baseline_error = assess(&baseline)?;
    if !baseline_error.needs_refinement() {
        return Ok((baseline, true));
    }
    // High fitting keeps the same format and payload length. Keep the
    // baseline blocks until displayed colors, tails and translucent edges agree.
    let high = candidate(rgbcx::Quality::High)?;
    let high_error = assess(&high)?;
    if !high_error.needs_refinement() {
        return Ok((high, true));
    }
    let refined = color::refine(
        linear,
        width,
        format,
        descriptor.format.is_srgb(),
        &baseline,
        &high,
    )?;
    let refined_error = assess(&refined)?;
    if !refined_error.needs_refinement() {
        return Ok((refined, true));
    }
    let prefer_refined = refined_error.improves(&baseline_error)
        && (!high_error.improves(&baseline_error) || refined_error.improves(&high_error));
    if prefer_refined {
        drop(baseline);
        drop(high);
        if format == rgbcx::Format::Bc3
            && let Some(adjusted) = alpha::refine(&refined, linear, width)
        {
            let adjusted_error = assess(&adjusted)?;
            if adjusted_error.improves(&refined_error) {
                return finish(adjusted, &adjusted_error);
            }
        }
        return finish(refined, &refined_error);
    }
    drop(refined);
    let prefer_high = high_error.improves(&baseline_error);
    let best_error = if prefer_high {
        &high_error
    } else {
        &baseline_error
    };
    if format == rgbcx::Format::Bc3
        && let Some(mut adjusted) = alpha::refine(&baseline, linear, width)
    {
        let baseline_adjusted_error = assess(&adjusted)?;
        if !baseline_adjusted_error.needs_refinement() {
            return Ok((adjusted, true));
        }
        // Both RGB modes start with identical alpha. Fit it once, then compare
        // both color encodings after the new alpha has been applied.
        replace_color(&mut adjusted, &high);
        let high_adjusted_error = assess(&adjusted)?;
        if high_adjusted_error.improves(&baseline_adjusted_error) {
            if high_adjusted_error.improves(best_error) {
                drop(baseline);
                drop(high);
                return finish(adjusted, &high_adjusted_error);
            }
        } else if baseline_adjusted_error.improves(best_error) {
            replace_color(&mut adjusted, &baseline);
            drop(baseline);
            drop(high);
            return finish(adjusted, &baseline_adjusted_error);
        }
    }
    finish(if prefer_high { high } else { baseline }, best_error)
}

fn replace_color(destination: &mut [u8], source: &[u8]) {
    for (dest, source) in destination
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(source.as_chunks::<16>().0)
    {
        dest[8..].copy_from_slice(&source[8..]);
    }
}

struct Stats {
    pixels: u64,
    display_squared: f64,
    perceptual_squared: f64,
    worst_region: f64,
    alpha_squared: f64,
    translucent_squared: f64,
    translucent: u64,
    filtered_squared: f64,
    filtered_peak: f64,
    filtered: u64,
    histogram: [u64; 256],
    perceptual_histogram: [u64; 256],
    smooth_bias_squared: f64,
    smooth: u64,
    gradient_squared: f64,
    pairs: u64,
}
impl Default for Stats {
    fn default() -> Self {
        Self {
            pixels: 0,
            display_squared: 0.,
            perceptual_squared: 0.,
            worst_region: 0.,
            alpha_squared: 0.,
            translucent_squared: 0.,
            translucent: 0,
            filtered_squared: 0.,
            filtered_peak: 0.,
            filtered: 0,
            histogram: [0; 256],
            perceptual_histogram: [0; 256],
            smooth_bias_squared: 0.,
            smooth: 0,
            gradient_squared: 0.,
            pairs: 0,
        }
    }
}
impl Stats {
    fn finish(self) -> Metrics {
        let rmse = |sum: f64, count: u64| {
            if count == 0 {
                0.
            } else {
                (sum / count as f64).sqrt()
            }
        };
        let threshold = (self.pixels * 99).div_ceil(100);
        let percentile = |histogram: &[u64; 256]| {
            let mut count = 0;
            for (index, bin) in histogram.iter().enumerate() {
                count += bin;
                if count >= threshold {
                    return index as u16;
                }
            }
            255
        };
        let within_limit = |histogram: &[u64; 256], limit: u16| {
            histogram[..=usize::from(limit)].iter().sum::<u64>()
        };
        let minimum_texels_to_repair = (self.pixels
            - within_limit(&self.histogram, MAX_TEXEL_ERROR))
        .max(threshold.saturating_sub(within_limit(&self.histogram, TEXEL_P99_LIMIT)))
        .max(threshold.saturating_sub(within_limit(
            &self.perceptual_histogram,
            PERCEPTUAL_P99_LIMIT,
        )));
        Metrics {
            display_rmse_codes: rmse(self.display_squared, self.pixels * 9),
            p99_abs_error_codes: percentile(&self.histogram),
            max_abs_error_codes: self
                .histogram
                .iter()
                .rposition(|&count| count != 0)
                .unwrap_or(0) as u16,
            worst_region_rmse_codes: self.worst_region,
            perceptual_rmse_codes: rmse(self.perceptual_squared, self.pixels * 9),
            perceptual_p99_error_codes: percentile(&self.perceptual_histogram),
            alpha_rmse_codes: rmse(self.alpha_squared, self.pixels),
            translucent_rmse_codes: rmse(self.translucent_squared, self.translucent * 9),
            filtered_translucent_rmse_codes: rmse(self.filtered_squared, self.filtered * 9),
            filtered_translucent_max_error_codes: self.filtered_peak.ceil() as u16,
            smooth_bias_rmse_codes: rmse(self.smooth_bias_squared, self.smooth),
            smooth_gradient_rmse_codes: rmse(self.gradient_squared, self.pairs),
            minimum_texels_to_repair,
        }
    }
}

static DISPLAY: LazyLock<Box<[f32]>> = LazyLock::new(|| {
    (0..=65535)
        .map(|index| {
            let value = index as f32 / 65535.;
            255. * if value <= 0.0031308 {
                12.92 * value
            } else {
                1.055 * value.powf(1. / 2.4) - 0.055
            }
        })
        .collect()
});

static SRGB_LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|index| {
        let value = index as f32 / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    })
});

pub(super) fn decoded_pixel(pixel: [u8; 4], srgb: bool) -> [f32; 4] {
    std::array::from_fn(|channel| {
        if srgb && channel < 3 {
            SRGB_LINEAR[usize::from(pixel[channel])]
        } else {
            f32::from(pixel[channel]) / 255.
        }
    })
}

fn decoded_bc_pixel(mut pixel: [u8; 4], format: TextureFormat) -> [f32; 4] {
    // Both renderers supply opaque alpha for BC1's RGB format, including the
    // black selector in its three-interpolant mode.
    if matches!(format, TextureFormat::Bc1Rgb | TextureFormat::SrgbBc1Rgb) {
        pixel[3] = 255;
    }
    decoded_pixel(pixel, format.is_srgb())
}

pub(super) fn display(value: f32) -> f64 {
    let index = value.clamp(0., 1.) * 65535.;
    let lower = index as usize;
    let start = DISPLAY[lower];
    f64::from(start + (DISPLAY[(lower + 1).min(65535)] - start) * index.fract())
}

#[derive(Clone, Copy, Default)]
struct Region {
    reference: f64,
    decoded: f64,
    smooth: bool,
}

pub(super) fn scratch_bytes(width: u32) -> u128 {
    u128::from(width.div_ceil(8)) * size_of::<Region>() as u128
}

#[cfg(test)]
fn measure(reference: &image::Rgba32FImage, decoded: &[u8], stride: u32) -> Stats {
    measure_samples(reference, |x, y| {
        let at = (y as usize * stride as usize + x as usize) * 4;
        let pixel: [u8; 4] = decoded[at..at + 4].try_into().unwrap();
        pixel.map(|value| f32::from(value) / 255.)
    })
}

pub(super) fn indexed_acceptable(
    reference: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
    payload: &[u8],
) -> bool {
    !indexed_metrics(reference, descriptor, payload).needs_refinement()
}

pub(super) fn sampled_acceptable(
    reference: &image::Rgba32FImage,
    sample: impl Fn(u32, u32) -> [f32; 4],
) -> bool {
    !measure_samples(reference, sample)
        .finish()
        .needs_refinement()
}

pub(super) fn indexed_metrics(
    reference: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
    payload: &[u8],
) -> Metrics {
    let stride = descriptor.layout.storage_size[0] as usize;
    let palette = payload[descriptor.palette_offset().unwrap() as usize..]
        .as_chunks::<4>()
        .0;
    measure_samples(reference, |x, y| {
        palette[usize::from(payload[y as usize * stride + x as usize])]
            .map(|value| f32::from(value) / 255.)
    })
    .finish()
}

pub(super) fn rgba8_acceptable(reference: &image::Rgba32FImage, srgb: bool) -> bool {
    !measure_samples(reference, |x, y| {
        let source = reference.get_pixel(x, y).0;
        let pixel = if srgb {
            quantize_srgb(source)
        } else {
            quantize(source, Dither::None, [x, y])
        };
        decoded_pixel(pixel, srgb)
    })
    .finish()
    .needs_refinement()
}

fn measure_samples(
    reference: &image::Rgba32FImage,
    sample: impl Fn(u32, u32) -> [f32; 4],
) -> Stats {
    // Compare displayed colors after compositing, including translucent edges.
    // Region means capture banding that a pixel-only average can hide. Padding
    // contributes no samples because its repeated edge is outside the content.
    let mut stats = Stats::default();
    let filtered_edges = reference.pixels().any(|pixel| pixel[3] < 1.);
    let mut above = vec![Region::default(); reference.width().div_ceil(8) as usize];
    for block_y in (0..reference.height()).step_by(8) {
        let mut left = Region::default();
        for (column, block_x) in (0..reference.width()).step_by(8).enumerate() {
            let mut region = Region::default();
            let mut minimum = f64::INFINITY;
            let mut maximum = f64::NEG_INFINITY;
            let mut count = 0;
            let mut region_squared = 0.;
            let mut errors = [0.; 64];
            for y in block_y..(block_y + 8).min(reference.height()) {
                for x in block_x..(block_x + 8).min(reference.width()) {
                    // Keep the reference before UNORM8 rounding: otherwise its
                    // own missing shadow levels disappear from every quality check.
                    let original = reference.get_pixel(x, y).0;
                    if filtered_edges {
                        measure_filtered_edges(reference, &sample, x, y, &mut stats);
                    }
                    let sample = sample(x, y);
                    let mut squared = 0.;
                    let mut max_error = 0f64;
                    let mut luma = [0.; 2];
                    for background in [0., 0.18, 1.] {
                        for (channel, weight) in [0.2126, 0.7152, 0.0722].into_iter().enumerate() {
                            let expected =
                                display(original[channel] + background * (1. - original[3]));
                            // Both renderers clamp BC3's independently fitted
                            // RGB to alpha before compositing the sampled color.
                            let actual = display(
                                sample[channel].min(sample[3]) + background * (1. - sample[3]),
                            );
                            let error = actual - expected;
                            squared += error * error;
                            max_error = max_error.max(error.abs());
                            if background == 0.18 {
                                luma[0] += expected * weight;
                                luma[1] += actual * weight;
                            }
                        }
                    }
                    stats.display_squared += squared;
                    region_squared += squared;
                    errors[count as usize] = max_error;
                    stats.alpha_squared += f64::from((sample[3] - original[3]) * 255.).powi(2);
                    if original[3] > 0. && original[3] < 1. {
                        stats.translucent += 1;
                        stats.translucent_squared += squared;
                    }
                    stats.histogram[(max_error.ceil() as usize).min(255)] += 1;
                    stats.pixels += 1;
                    minimum = minimum.min(luma[0]);
                    maximum = maximum.max(luma[0]);
                    region.reference += luma[0];
                    region.decoded += luma[1];
                    count += 1;
                }
            }
            region.reference /= f64::from(count);
            region.decoded /= f64::from(count);
            // Only the source's own detail increases tolerance, by at most 2x.
            // A candidate's block noise cannot hide its own error this way.
            let tolerance = (1. + (maximum - minimum) / 32.).min(2.);
            stats.worst_region = stats
                .worst_region
                .max((region_squared / f64::from(count * 9)).sqrt() / tolerance);
            stats.perceptual_squared += region_squared / (tolerance * tolerance);
            for error in &errors[..count as usize] {
                stats.perceptual_histogram[((error / tolerance).ceil() as usize).min(255)] += 1;
            }
            region.smooth = maximum - minimum <= 8.;
            if region.smooth {
                stats.smooth += 1;
                stats.smooth_bias_squared += (region.decoded - region.reference).powi(2);
                for other in [left, above[column]] {
                    if other.smooth && (region.reference - other.reference).abs() <= 8. {
                        stats.pairs += 1;
                        stats.gradient_squared += ((region.decoded - other.decoded)
                            - (region.reference - other.reference))
                            .powi(2);
                    }
                }
            }
            above[column] = region;
            left = region;
        }
    }
    stats
}

fn measure_filtered_edges(
    reference: &image::Rgba32FImage,
    sample: &impl Fn(u32, u32) -> [f32; 4],
    x: u32,
    y: u32,
    stats: &mut Stats,
) {
    // Check half-texel positions in both axes and at four-texel centers.
    // BC3 clamps independently fitted RGB to alpha *after* filtering, so
    // invisible RGB in a transparent texel can still leak into its neighbors.
    for [dx, dy] in [[1, 0], [0, 1], [1, 1]] {
        if x + dx >= reference.width() || y + dy >= reference.height() {
            continue;
        }
        let coordinates = [[x, y], [x + dx, y], [x, y + dy], [x + dx, y + dy]];
        let originals = coordinates.map(|[x, y]| reference.get_pixel(x, y).0);
        if originals.iter().all(|pixel| pixel[3] >= 1.)
            || originals.iter().all(|pixel| pixel[3] <= 0.)
        {
            continue;
        }
        let candidates = coordinates.map(|[x, y]| sample(x, y));
        let original: [f32; 4] = std::array::from_fn(|channel| {
            originals.iter().map(|pixel| pixel[channel]).sum::<f32>() * 0.25
        });
        let candidate: [f32; 4] = std::array::from_fn(|channel| {
            candidates.iter().map(|pixel| pixel[channel]).sum::<f32>() * 0.25
        });
        for background in [0., 0.18, 1.] {
            for channel in 0..3 {
                let expected = display(original[channel] + background * (1. - original[3]));
                let actual = display(
                    candidate[channel].min(candidate[3]) + background * (1. - candidate[3]),
                );
                let error = actual - expected;
                stats.filtered_squared += error * error;
                stats.filtered_peak = stats.filtered_peak.max(error.abs());
            }
        }
        stats.filtered += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_rgb_must_not_leak_after_bilinear_filtering() {
        let reference =
            image::Rgba32FImage::from_fn(2, 2, |x, _| image::Rgba([0., 0., 0., x as f32]));
        let metrics = measure_samples(&reference, |x, y| {
            let mut pixel = reference.get_pixel(x, y).0;
            if x == 0 {
                pixel[0] = 1.;
            }
            pixel
        })
        .finish();
        assert_eq!(metrics.display_rmse_codes, 0.);
        assert!(metrics.filtered_translucent_max_error_codes > 8);
        assert!(metrics.needs_refinement());
    }

    #[test]
    fn texture_detail_does_not_relax_flat_color_or_gradient_limits() {
        let linear = |code: f32| {
            let encoded = code / 255.;
            if encoded <= 0.04045 {
                encoded / 12.92
            } else {
                ((encoded + 0.055) / 1.055).powf(2.4)
            }
        };
        for textured in [false, true] {
            let reference = image::Rgba32FImage::from_fn(16, 16, |x, y| {
                let code = if textured && (x + y) % 2 == 0 {
                    208.
                } else {
                    96.
                };
                image::Rgba([linear(code), linear(code), linear(code), 1.])
            });
            let metrics = measure_samples(&reference, |x, y| {
                let code = if textured && (x + y) % 2 == 0 {
                    208.
                } else {
                    96.
                };
                let error = if (x + y) % 2 == 0 { 1.5 } else { -1.5 };
                [
                    linear(code + error),
                    linear(code + error),
                    linear(code + error),
                    1.,
                ]
            })
            .finish();
            assert!(metrics.display_rmse_codes > 1.4);
            assert_eq!(!metrics.needs_refinement(), textured);
        }
    }

    #[test]
    fn source_precision_check_rejects_rounding_away_dark_gradients() {
        let source = RgbaImage::from_fn(256, 16, |x, _| {
            let value = (8 + x / 4) as u8;
            image::Rgba([value, value, value, 255])
        });
        let options = Options {
            gxm_layout: true,
            fallback: Some(Fallback::Rgba8),
            ..Default::default()
        };
        let (descriptor, linear) = prepare_linear(source.into(), options, 1.).unwrap();
        assert!(!rgba8_acceptable(&linear, false));
        let (yuv, _) = super::super::yuv422_candidates(descriptor.layout, options, u64::MAX);
        let (selected, bytes) =
            encode_fallback(&linear, descriptor.layout, options, true, &yuv).unwrap();
        assert_eq!(selected.format, TextureFormat::SrgbRgb8);
        let stride = selected.layout.storage_size[0] as usize;
        let error = measure_samples(&linear, |x, y| {
            let at = (y as usize * stride + x as usize) * 3;
            decoded_pixel([bytes[at], bytes[at + 1], bytes[at + 2], 255], true)
        })
        .finish();
        assert!(!error.needs_refinement());
        assert!(error.display_rmse_codes < 0.7);
        assert_eq!(bytes.len() as u64, selected.byte_len().unwrap());

        let explicit = Options {
            format: Format::Bc1,
            ..options
        };
        let (selected, _) = encode_texture(&linear, descriptor, explicit, &[]).unwrap();
        assert_ne!(selected.format, TextureFormat::LinearRgba16Float);
    }

    #[test]
    fn small_corrupt_regions_do_not_hide_in_global_averages() {
        let original = SRGB_LINEAR[128];
        let wrong = SRGB_LINEAR[148];
        let reference = image::Rgba32FImage::from_pixel(
            512,
            512,
            image::Rgba([original, original, original, 1.]),
        );
        let metrics = measure_samples(&reference, |x, y| {
            let value = if (4..8).contains(&x) && (4..8).contains(&y) {
                wrong
            } else {
                original
            };
            [value, value, value, 1.]
        })
        .finish();
        assert!(metrics.display_rmse_codes < 1.);
        assert_eq!(metrics.p99_abs_error_codes, 0);
        assert!(metrics.worst_region_rmse_codes > 6.);
        assert!(metrics.needs_refinement());
    }

    #[test]
    fn alpha_error_is_measured_after_compositing_and_padding_is_excluded() {
        let reference = image::Rgba32FImage::from_pixel(
            1,
            1,
            image::Rgba([64. / 255., 64. / 255., 64. / 255., 128. / 255.]),
        );
        let exact = measure(&reference, &[64, 64, 64, 128, 255, 0, 0, 0], 2);
        let wrong = measure(&reference, &[64, 64, 64, 255, 0, 0, 0, 0], 2);
        assert_eq!(exact.pixels, 1);
        assert_eq!(exact.display_squared, 0.);
        assert_eq!(wrong.translucent, 1);
        assert!(wrong.display_squared > exact.display_squared * 100.);
        assert!(wrong.alpha_squared > exact.alpha_squared * 100.);
        let clamped = measure(&reference, &[128, 80, 64, 128], 1);
        let overshot = measure(&reference, &[255, 80, 64, 128], 1);
        assert_eq!(overshot.display_squared, clamped.display_squared);
        assert_eq!(overshot.translucent_squared, clamped.translucent_squared);
        assert_eq!(overshot.histogram, clamped.histogram);
        assert_eq!(overshot.alpha_squared, exact.alpha_squared);
    }

    #[test]
    fn selected_blocks_preserve_format_and_display_quality() {
        for format in [Format::Bc1, Format::Bc3] {
            let original = RgbaImage::from_fn(64, 32, |x, y| {
                image::Rgba([
                    (16 + x * 2) as u8,
                    (32 + y * 3) as u8,
                    (48 + x + y) as u8,
                    if matches!(format, Format::Bc3) {
                        (16 + x * 3) as u8
                    } else {
                        255
                    },
                ])
            });
            let (descriptor, linear) = prepare_linear(
                original.into(),
                Options {
                    format,
                    ..Default::default()
                },
                1.,
            )
            .unwrap();
            let codec = if matches!(format, Format::Bc1) {
                rgbcx::Format::Bc1
            } else {
                rgbcx::Format::Bc3
            };
            let pixels = quantized_pixels(&linear, descriptor, Dither::None);
            let baseline =
                rgbcx::encode(64, 32, pixels.as_raw(), codec, rgbcx::Quality::Balanced).unwrap();
            let (selected, _) = encode(&linear, descriptor, false).unwrap();
            assert_eq!(selected.len(), baseline.len());
            let assess = |blocks: &[u8]| {
                measure(&linear, &rgbcx::decode(64, 32, blocks, codec).unwrap(), 64).finish()
            };
            let before = assess(&baseline);
            let after = assess(&selected);
            let serial = if before.needs_refinement() {
                let refined =
                    rgbcx::encode(64, 32, pixels.as_raw(), codec, rgbcx::Quality::High).unwrap();
                if assess(&refined).improves(&before) {
                    refined
                } else {
                    baseline
                }
            } else {
                baseline
            };
            if selected != serial {
                assert!(after.improves(&assess(&serial)));
            }
            assert!(after.score() <= before.score());
            assert!(after.p99_abs_error_codes <= before.p99_abs_error_codes);
            assert!(after.translucent_rmse_codes <= before.translucent_rmse_codes);
            assert!(after.alpha_rmse_codes <= before.alpha_rmse_codes);
        }
    }

    #[test]
    fn bc3_alpha_refines_soft_edges_without_changing_color_blocks() {
        let edge = [
            0, 0, 14, 51, 0, 14, 51, 105, 14, 51, 105, 170, 51, 105, 170, 255,
        ];
        let original = RgbaImage::from_fn(4, 4, |x, y| {
            image::Rgba([0, 0, 0, edge[(y * 4 + x) as usize]])
        });
        let (descriptor, linear) = prepare_linear(
            original.into(),
            Options {
                format: Format::Bc3,
                ..Default::default()
            },
            1.,
        )
        .unwrap();
        let pixels = quantized_pixels(&linear, descriptor, Dither::None);
        let baseline = rgbcx::encode(
            4,
            4,
            pixels.as_raw(),
            rgbcx::Format::Bc3,
            rgbcx::Quality::High,
        )
        .unwrap();
        let (selected, _) = encode(&linear, descriptor, false).unwrap();
        assert_eq!(selected.len(), baseline.len());
        assert_eq!(selected[8..], baseline[8..]);
        assert!(selected[0] < selected[1]);
        let decode = |blocks: &[u8]| rgbcx::decode(4, 4, blocks, rgbcx::Format::Bc3).unwrap();
        let decoded = decode(&selected);
        assert_eq!(decoded[3], 0);
        assert_eq!(decoded[63], 255);
        let before = measure(&linear, &decode(&baseline), 4).finish();
        let after = measure(&linear, &decoded, 4).finish();
        assert!(after.improves(&before));
        assert!(after.alpha_rmse_codes < 0.35 * before.alpha_rmse_codes);
    }
}
