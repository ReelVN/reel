//! Fit native P8 entries in displayed color on black, gray, and white.
use super::{Dither, pad_indices, quantize, repeat_unused_entries};
use crate::prepare_texture::quality::{decoded_pixel, display, indexed_metrics};
use image::Rgba32FImage;
use reel_core::texture::TextureDescriptor;
use std::collections::HashMap;
use std::ops::Range;

const MAX_COLORS: usize = 32_768;
const MAX_ENTRIES: usize = 256;
const BACKGROUNDS: [f32; 3] = [0., 0.18, 1.];
// Includes overlapping histogram and point arrays, remapping, and fit statistics.
pub(in crate::prepare_texture) const WORKSPACE_BYTES: u128 = 8 << 20;

type Color = [u8; 4];
type Appearance = [f32; 9];

struct Point {
    color: Color,
    count: u32,
    rounded: Appearance,
    original: [f32; 4],
}

struct Cell {
    points: Range<usize>,
    axis: usize,
    priority: f32,
    color: Color,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    rgba: [f64; 4],
    shown: [f64; 9],
    count: u32,
}

pub(in crate::prepare_texture) fn encode(
    source: &Rgba32FImage,
    descriptor: TextureDescriptor,
) -> Result<Option<Vec<u8>>, String> {
    let Some(mut points) = points(source) else {
        return Ok(None);
    };
    let mut areas = [0_u32; 3];
    for point in &points {
        areas[opacity(point.color)] += point.count;
    }
    // A thin edge can have few pixels and still dominate the compositing error.
    let balanced = (areas[2] as f32 / areas[1].max(1) as f32).clamp(1., 128.);
    let weights = [1., balanced];
    let trials = if areas[1] > 0 && balanced > 1. { 2 } else { 1 };
    let bytes = descriptor.byte_len().map_err(|error| error.to_string())?;
    let palette_at = descriptor
        .palette_offset()
        .ok_or("expected a P8 descriptor")? as usize;
    let mut payload = vec![0; bytes as usize];
    let [stride, rows] = descriptor.layout.storage_size.map(|size| size as usize);
    let width = source.width() as usize;
    let height = source.height() as usize;
    for &weight in &weights[..trials] {
        let mut colors = split_palette(&mut points, weight);
        for pass in 0..=2 {
            let assignments = assign(&points, &colors, pass > 0);
            let (indices, palette) = payload.split_at_mut(palette_at);
            let lookup: HashMap<_, _> = points
                .iter()
                .map(|p| p.color)
                .zip(assignments.iter().copied())
                .collect();
            for (row, pixels) in indices[..stride * rows]
                .chunks_mut(stride)
                .zip(source.rows())
            {
                for (index, pixel) in row.iter_mut().zip(pixels) {
                    *index = lookup[&quantize(pixel.0, Dither::None, [0, 0])];
                }
            }
            for (entry, &color) in palette.as_chunks_mut::<4>().0.iter_mut().zip(&colors) {
                *entry = color;
            }
            repeat_unused_entries(palette, colors.len());
            let error = indexed_metrics(source, descriptor, &payload);
            if !error.needs_refinement() {
                pad_indices(&mut payload[..stride * rows], stride, width, height);
                return Ok(Some(payload));
            }
            if pass == 2 || !error.can_refit_palette() {
                break;
            }
            refit(&points, &assignments, &mut colors);
        }
    }
    Ok(None)
}

fn opacity(color: Color) -> usize {
    match color[3] {
        0 => 0,
        255 => 2,
        _ => 1,
    }
}

fn composed(pixel: [f32; 4]) -> Appearance {
    std::array::from_fn(|i| {
        let background = BACKGROUNDS[i / 3];
        display(pixel[i % 3] + (1. - pixel[3]) * background) as f32
    })
}

fn distance(a: Appearance, b: Appearance) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum()
}

fn points(source: &Rgba32FImage) -> Option<Vec<Point>> {
    let mut histogram = HashMap::<Color, ([f64; 4], u32)>::new();
    for pixel in source.pixels() {
        let color = quantize(pixel.0, Dither::None, [0, 0]);
        let (sum, count) = histogram.entry(color).or_default();
        for (sum, value) in sum.iter_mut().zip(pixel.0) {
            *sum += f64::from(value);
        }
        *count += 1;
        if histogram.len() > MAX_COLORS {
            return None;
        }
    }
    Some(
        histogram
            .into_iter()
            .map(|(color, (sum, count))| Point {
                color,
                count,
                rounded: composed(decoded_pixel(color, false)),
                original: sum.map(|sum| (sum / f64::from(count)) as f32),
            })
            .collect(),
    )
}

fn cell(data: &[Point], range: Range<usize>, edge_weight: f32) -> Cell {
    let points = &data[range.clone()];
    let mut sum = [0.; 9];
    let mut square = [0.; 9];
    let mut min = [255_f32; 9];
    let mut max = [0_f32; 9];
    let mut count = 0.;
    for p in points {
        let weight = p.count as f32;
        count += weight;
        for (axis, value) in p.rounded.into_iter().enumerate() {
            sum[axis] += value * weight;
            square[axis] += value * value * weight;
            min[axis] = min[axis].min(value);
            max[axis] = max[axis].max(value);
        }
    }
    let mean = sum.map(|value| value / count);
    let variance: [f32; 9] =
        std::array::from_fn(|axis| (square[axis] / count - mean[axis].powi(2)).max(0.));
    let axis = (0..9)
        .max_by(|&a, &b| variance[a].total_cmp(&variance[b]))
        .unwrap();
    let color = points
        .iter()
        .min_by(|a, b| distance(a.rounded, mean).total_cmp(&distance(b.rounded, mean)))
        .unwrap()
        .color;
    let weight = if opacity(color) == 1 { edge_weight } else { 1. };
    // Balance frequent colors against rare but widely separated colors.
    let priority =
        weight * (variance.iter().sum::<f32>() * count.sqrt() + (max[axis] - min[axis]).powi(2));
    Cell {
        points: range,
        axis,
        priority,
        color,
    }
}

fn split_palette(points: &mut [Point], edge_weight: f32) -> Vec<Color> {
    points.sort_unstable_by_key(|point| (opacity(point.color), point.color));
    let mut cells = Vec::with_capacity(MAX_ENTRIES);
    let mut start = 0;
    // Never trade away fully transparent or fully opaque coverage.
    for group in 0..3 {
        let end = start + points[start..].partition_point(|point| opacity(point.color) == group);
        if end > start {
            cells.push(cell(points, start..end, edge_weight));
        }
        start = end;
    }
    while cells.len() < MAX_ENTRIES {
        let Some((index, selected)) = cells
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.points.len() > 1)
            .max_by(|a, b| a.1.priority.total_cmp(&b.1.priority))
        else {
            break;
        };
        let range = selected.points.clone();
        let data = &mut points[range.clone()];
        let axis = selected.axis;
        data.sort_unstable_by(|a, b| {
            a.rounded[axis]
                .total_cmp(&b.rounded[axis])
                .then_with(|| a.color.cmp(&b.color))
        });
        let half = data.iter().map(|p| p.count).sum::<u32>().div_ceil(2);
        let mut count = 0;
        let split = data
            .iter()
            .position(|p| {
                count += p.count;
                count >= half
            })
            .unwrap()
            + 1;
        let mid = range.start + split.min(range.len() - 1);
        cells[index] = cell(points, range.start..mid, edge_weight);
        cells.push(cell(points, mid..range.end, edge_weight));
    }
    cells.into_iter().map(|cell| cell.color).collect()
}

fn assign(points: &[Point], palette: &[Color], unrounded: bool) -> Vec<u8> {
    let centers = palette
        .iter()
        .map(|&color| (opacity(color), composed(decoded_pixel(color, false))))
        .collect::<Vec<_>>();
    points
        .iter()
        .map(|point| {
            let group = opacity(point.color);
            let reference = if unrounded {
                composed(point.original)
            } else {
                point.rounded
            };
            centers
                .iter()
                .enumerate()
                .filter(|(_, (coverage, _))| *coverage == group)
                .map(|(index, (_, color))| (index, distance(reference, *color)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap()
                .0 as u8
        })
        .collect()
}

fn refit(points: &[Point], assignments: &[u8], colors: &mut [Color]) {
    let mut totals = [Totals::default(); MAX_ENTRIES];
    for (point, &index) in points.iter().zip(assignments) {
        let total = &mut totals[usize::from(index)];
        let count = f64::from(point.count);
        total.count += point.count;
        for (sum, value) in total.rgba.iter_mut().zip(point.original) {
            *sum += f64::from(value) * count;
        }
        for (sum, value) in total.shown.iter_mut().zip(composed(point.original)) {
            *sum += f64::from(value) * count;
        }
    }
    for (color, total) in colors.iter_mut().zip(totals) {
        if total.count != 0 && color[3] != 0 {
            *color = fit_entry(*color, total);
        }
    }
}

fn fit_entry(previous: Color, total: Totals) -> Color {
    let count = f64::from(total.count);
    let native = total.rgba.map(|sum| (sum / count * 255.).round() as u8);
    let target = total.shown.map(|sum| (sum / count) as f32);
    let alphas = if previous[3] == 255 {
        255..=255
    } else {
        native[3].saturating_sub(2).max(1)..=native[3].saturating_add(2).min(254)
    };
    let mut best = (
        distance(composed(decoded_pixel(previous, false)), target),
        previous,
    );
    for alpha in alphas {
        let mut color = [0, 0, 0, alpha];
        let mut squared = 0.;
        for channel in 0..3 {
            let center = native[channel].min(alpha);
            let (error, selected) = (center.saturating_sub(2)
                ..=center.saturating_add(2).min(alpha))
                .map(|code| {
                    let value = f32::from(code) / 255.;
                    let alpha = f32::from(alpha) / 255.;
                    let error = BACKGROUNDS
                        .into_iter()
                        .enumerate()
                        .map(|(i, bg)| {
                            (display(value + (1. - alpha) * bg) as f32 - target[i * 3 + channel])
                                .powi(2)
                        })
                        .sum::<f32>();
                    (error, code)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            squared += error;
            color[channel] = selected;
        }
        if squared < best.0 {
            best = (squared, color);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use crate::prepare_texture::{Fallback, Options, encode_fallback, palette, texture_descriptor};
    use reel_core::texture::{TextureFormat, TextureLayout};

    #[test]
    fn vita_auto_fits_translucent_colors_beyond_the_exact_palette() {
        let source = image::Rgba32FImage::from_fn(290, 8, |x, _| {
            let group = x / 2;
            let rgba = [
                135 + group % 36 * 2,
                132 + group / 36 * 12,
                140 + x % 2,
                219,
            ];
            image::Rgba(rgba.map(|v| v as f32 / 255.))
        });
        let layout = TextureLayout::identity([290, 8]);
        let options = Options {
            gxm_layout: true,
            fallback: Some(Fallback::Rgba8),
            ..Options::default()
        };
        let descriptor = texture_descriptor(layout, options, TextureFormat::Indexed8Rgba).unwrap();
        assert!(
            palette::encode(&source, descriptor, true)
                .unwrap()
                .is_none()
        );
        let (selected, payload) = encode_fallback(&source, layout, options, true, &[]).unwrap();
        assert_eq!(selected, descriptor);
        assert!(crate::prepare_texture::quality::indexed_acceptable(
            &source, selected, &payload
        ));
    }
}
