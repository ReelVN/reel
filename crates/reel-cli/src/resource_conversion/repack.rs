//! Lossless layout candidates for an ordinary Vita RGBA8 image.
use super::invalid;
use reel_core::{
    prepared_atlas::{PreparedAtlasView, RepackedImage, RepackedPiece},
    texture::{ImageView, TextureFormat, TextureHeader, TextureLayout},
};
use std::{
    fs,
    io::{self, BufWriter, Read, Write},
    path::Path,
};

const MAX_SIDE: u32 = 4096;
const PAGE: &str = "page.reel-texture";
const PIECE_BYTES: u64 = 256;

pub(super) fn page_name(key: &str) -> String {
    format!("__reel/repack/{key}/{PAGE}")
}

pub(super) fn page_file(view: &Path) -> std::path::PathBuf {
    view.with_file_name(PAGE)
}

#[derive(Clone, Copy)]
struct Region {
    origin: [u32; 2],
    size: [u32; 2],
}
impl Region {
    fn end(self) -> [u32; 2] {
        std::array::from_fn(|i| self.origin[i] + self.size[i])
    }
    fn includes(self, other: Self) -> bool {
        (0..2).all(|i| self.origin[i] <= other.origin[i] && self.end()[i] >= other.end()[i])
    }
    fn overlaps(self, other: Self) -> bool {
        (0..2).all(|i| self.origin[i] < other.end()[i] && other.origin[i] < self.end()[i])
    }
}

#[derive(Default)]
struct Plan {
    size: [u32; 2],
    pieces: Vec<RepackedPiece>,
    transposed: bool,
}
impl Plan {
    fn cost(&self) -> u64 {
        texture_bytes(self.size).next_multiple_of(4096) + self.pieces.len() as u64 * PIECE_BYTES
    }
}
fn texture_bytes([width, height]: [u32; 2]) -> u64 {
    4 * u64::from(width.next_multiple_of(8)) * u64::from(height)
}

fn place(bands: &[Region], width: u32, height: u32, transposed: bool) -> Option<Plan> {
    let mut free = vec![Region {
        origin: [0; 2],
        size: [width, height],
    }];
    let mut result = Plan {
        transposed,
        ..Plan::default()
    };
    for band in bands {
        let size = band.size.map(|v| v + 2);
        let slot = free
            .iter()
            .filter(|r| (0..2).all(|i| r.size[i] >= size[i]))
            .min_by_key(|r| {
                let [w, h] = r.size;
                (
                    (w - size[0]).min(h - size[1]),
                    w * h - size[0] * size[1],
                    r.origin[1],
                    r.origin[0],
                )
            })?;
        let used = Region {
            origin: slot.origin,
            size,
        };
        let mut updated = Vec::new();
        for space in free.drain(..) {
            if !space.overlaps(used) {
                updated.push(space);
                continue;
            }
            for i in 0..2 {
                if space.origin[i] < used.origin[i] {
                    let mut left = space;
                    left.size[i] = used.origin[i] - space.origin[i];
                    updated.push(left);
                }
                if used.end()[i] < space.end()[i] {
                    let mut right = space;
                    right.origin[i] = used.end()[i];
                    right.size[i] = space.end()[i] - right.origin[i];
                    updated.push(right);
                }
            }
        }
        for (i, &r) in updated.iter().enumerate() {
            if !updated
                .iter()
                .enumerate()
                .any(|(j, &s)| s.includes(r) && (j < i || !r.includes(s)))
            {
                free.push(r);
            }
        }
        result.size = std::array::from_fn(|i| result.size[i].max(used.end()[i]));
        result.pieces.push(RepackedPiece {
            source: band.origin,
            size: band.size,
            page: used.origin.map(|v| v + 1),
        });
    }
    result.size[0] = result.size[0].next_multiple_of(8);
    Some(result)
}

fn band(spans: &[[u32; 2]], top: u32, bottom: u32, width: u32) -> Option<Region> {
    // Include the neighboring rows when deciding what can be left undrawn.
    let nearby =
        &spans[top.saturating_sub(1) as usize..(bottom + 1).min(spans.len() as u32) as usize];
    let left = nearby.iter().map(|r| r[0]).min()?;
    let right = nearby.iter().map(|r| r[1]).max()?;
    if left >= right {
        return None;
    }
    let x = left.saturating_sub(1);
    Some(Region {
        origin: [x, top],
        size: [(right + 1).min(width) - x, bottom - top],
    })
}

fn split(spans: &[[u32; 2]], bands: &[[u32; 2]], width: u32) -> Option<(usize, u32)> {
    let cost = |rect: Option<Region>| {
        rect.map_or(0, |r| {
            let [w, h] = r.size.map(|n| n + 2);
            4 * u64::from(w) * u64::from(h) + PIECE_BYTES
        })
    };
    let mut best = (0, 0, 0);
    for (index, &[first, last]) in bands.iter().enumerate() {
        if last - first < 12 {
            continue;
        }
        let current = cost(band(spans, first, last, width));
        let mut suffix = vec![[width, 0]; (last - first + 1) as usize];
        let at = |i: u32| spans.get(i as usize).copied().unwrap_or([width, 0]);
        let join = |a: [u32; 2], b: [u32; 2]| [a[0].min(b[0]), a[1].max(b[1])];
        suffix[(last - first) as usize] = at(last);
        for i in (first..last).rev() {
            suffix[(i - first) as usize] = join(at(i), suffix[(i - first + 1) as usize]);
        }
        let region = |[left, right]: [u32; 2], top, bottom| {
            let origin = left.saturating_sub(1);
            (left < right).then(|| Region {
                origin: [origin, top],
                size: [(right + 1).min(width) - origin, bottom - top],
            })
        };
        let mut prefix = first.checked_sub(1).map_or([width, 0], at);
        for pivot in first + 1..last {
            prefix = join(prefix, at(pivot - 1));
            if pivot - first < 6 || last - pivot < 6 {
                continue;
            }
            let left = region(join(prefix, at(pivot)), first, pivot);
            let right = region(
                join(suffix[(pivot - first) as usize], at(pivot - 1)),
                pivot,
                last,
            );
            let gain = current.saturating_sub(cost(left) + cost(right));
            if gain > best.0 {
                best = (gain, index, pivot);
            }
        }
    }
    (best.0 > 0).then_some((best.1, best.2))
}

fn candidates(content: [u32; 2], pixel: &impl Fn(u32, u32) -> [u8; 4]) -> Vec<Plan> {
    let mut output = Vec::new();
    for transposed in [false, true] {
        let [width, height] = if transposed {
            [content[1], content[0]]
        } else {
            content
        };
        let mut spans = Vec::with_capacity(height as usize);
        for y in 0..height {
            let mut span = [width, 0];
            for x in 0..width {
                let p = if transposed { pixel(y, x) } else { pixel(x, y) };
                if p != [0; 4] {
                    span = [span[0].min(x), span[1].max(x + 1)];
                }
            }
            spans.push(span);
        }
        let Some(top) = spans.iter().position(|s| s[0] < s[1]) else {
            continue;
        };
        let bottom = spans.iter().rposition(|s| s[0] < s[1]).unwrap() as u32 + 1;
        let top = (top as u32).saturating_sub(1);
        let bottom = (bottom + 1).min(height);
        let extent = bottom - top;
        let limit = RepackedImage::MAX_PIECES as u32;
        let fixed = (1..=limit).map(|count| {
            (0..count)
                .filter_map(|i| {
                    let first = top + extent * i / count;
                    let last = top + extent * (i + 1) / count;
                    if first < last {
                        band(&spans, first, last, width)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        });
        let mut splits = vec![[top, bottom]];
        let adaptive = std::iter::from_fn(|| {
            let parts = splits
                .iter()
                .filter_map(|&[first, last]| band(&spans, first, last, width))
                .collect::<Vec<_>>();
            let Some((index, at)) = split(&spans, &splits, width) else {
                return (!splits.is_empty()).then(|| {
                    splits.clear();
                    parts
                });
            };
            let [first, last] = splits[index];
            splits.splice(index..=index, [[first, at], [at, last]]);
            Some(parts)
        })
        .take(limit as usize);
        for mut parts in fixed.chain(adaptive) {
            if parts.is_empty() {
                continue;
            }
            let lower = parts
                .iter()
                .map(|r| r.size[0] + 2)
                .max()
                .unwrap()
                .next_multiple_of(8);
            let upper = parts
                .iter()
                .map(|r| r.size[0] + 2)
                .sum::<u32>()
                .min(MAX_SIDE);
            let mut best = None;
            for by_height in [false, true] {
                parts.sort_by_key(|r| {
                    let [w, h] = r.size;
                    std::cmp::Reverse(if by_height { (h, w) } else { (w * h, h) })
                });
                for pitch in (lower..=upper).step_by(16) {
                    if let Some(packed) = place(&parts, pitch, MAX_SIDE, transposed)
                        && best
                            .as_ref()
                            .is_none_or(|p: &Plan| packed.cost() < p.cost())
                    {
                        best = Some(packed);
                    }
                }
            }
            output.extend(best);
        }
    }
    output
}

/// Pack a staged RGBA8 texture and publish its view beside the page.
pub(super) fn prepare(view: &Path, key: &str, memory_limit: u64) -> io::Result<u64> {
    let mut file = fs::File::open(view)?;
    let mut bytes = [0; TextureHeader::LEN];
    file.read_exact(&mut bytes)?;
    let header = TextureHeader::decode(&bytes).map_err(io::Error::other)?;
    let descriptor = header.descriptor();
    if !matches!(
        descriptor.format,
        TextureFormat::Rgba8 | TextureFormat::SrgbRgba8
    ) || descriptor.mip_count != 1
    {
        return Ok(0);
    }
    let workspace = header
        .payload_len()
        .saturating_mul(2)
        .saturating_add(2 << 20);
    if workspace > memory_limit {
        return Err(invalid(format!(
            "texture repacking needs {workspace} workspace bytes; limit is {memory_limit}"
        )));
    }
    let mut data = vec![0; header.payload_len() as usize];
    file.read_exact(&mut data)?;
    drop(file);
    let content = descriptor.layout.content_size;
    let row = descriptor.layout.storage_size[0] as usize * 4;
    let pixel = |x: u32, y: u32| {
        let at = y as usize * row + x as usize * 4;
        data[at..at + 4].try_into().unwrap()
    };
    if !(0..content[1]).any(|y| (0..content[0]).any(|x| pixel(x, y) == [0; 4])) {
        return Ok(workspace);
    }
    let baseline = header.payload_len().next_multiple_of(4096);
    let Some(plan) = candidates(content, &pixel)
        .into_iter()
        .min_by_key(|p| (p.cost(), p.pieces.len()))
    else {
        return Ok(workspace);
    };
    if plan.cost().saturating_add(4096) > baseline {
        return Ok(workspace);
    }
    let [width, height] = plan.size;
    let mut pixels = vec![0; (u64::from(width) * u64::from(height) * 4) as usize];
    for piece in &plan.pieces {
        for y in 0..piece.size[1] + 2 {
            for x in 0..piece.size[0] + 2 {
                let coordinates = [
                    (piece.source[0] + x).saturating_sub(1),
                    (piece.source[1] + y).saturating_sub(1),
                ];
                let p = if plan.transposed {
                    pixel(
                        coordinates[1].min(content[0] - 1),
                        coordinates[0].min(content[1] - 1),
                    )
                } else {
                    pixel(
                        coordinates[0].min(content[0] - 1),
                        coordinates[1].min(content[1] - 1),
                    )
                };
                let at = ((piece.page[1] + y - 1) as usize * width as usize
                    + (piece.page[0] + x - 1) as usize)
                    * 4;
                pixels[at..at + 4].copy_from_slice(&p);
            }
        }
    }
    let page = TextureHeader::new(
        reel_core::texture::TextureDescriptor {
            layout: TextureLayout::identity(plan.size),
            ..descriptor
        },
        pixels.len() as u64,
    )
    .map_err(io::Error::other)?;
    let view_data = PreparedAtlasView {
        page: page_name(key),
        image: ImageView {
            logical_size: descriptor.layout.logical_size,
            content_origin: [0; 2],
            content_size: plan.size,
        },
        encoding: descriptor.source_encoding,
        repacked: Some(RepackedImage {
            content_size: content,
            transposed: plan.transposed,
            pieces: plan.pieces,
        }),
    }
    .encode()
    .map_err(invalid)?;
    let mut output = BufWriter::new(fs::File::create(page_file(view))?);
    output.write_all(&page.encode())?;
    output.write_all(&pixels)?;
    output.flush()?;
    fs::write(view, view_data)?;
    Ok(workspace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_core::texture::{ColorEncoding, TextureDescriptor, TextureStorageLayout};

    #[test]
    fn packed_page_keeps_the_original_texels_and_sampling_neighbors() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("resource.reel-texture");
        let size = [240, 160];
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let margin = if y < 60 { 96 } else { 24 };
            if x >= margin && x < size[0] - margin && y >= 7 {
                [x as u8, y as u8, 37, if x == margin { 192 } else { 255 }]
            } else {
                [0; 4]
            }
        };
        let descriptor = TextureDescriptor {
            storage_layout: TextureStorageLayout::Linear,
            mip_count: 1,
            format: TextureFormat::SrgbRgba8,
            source_encoding: ColorEncoding::Srgb,
            layout: TextureLayout {
                logical_size: [480, 320],
                ..TextureLayout::identity(size)
            },
        };
        let mut original = TextureHeader::new(descriptor, texture_bytes(size))
            .unwrap()
            .encode()
            .to_vec();
        for y in 0..size[1] {
            for x in 0..size[0] {
                original.extend(pixel(x, y));
            }
        }
        fs::write(&path, &original)?;
        prepare(&path, "fixture", 16 << 20)?;
        let view = PreparedAtlasView::decode(&fs::read(&path)?).unwrap();
        assert_eq!(view.image.logical_size, [480, 320]);
        let repacked = view.repacked.unwrap();
        assert_eq!(repacked.content_size, size);
        assert!(repacked.pieces.len() > 1);
        let payload = fs::read(page_file(&path))?;
        let (page, page_bytes) = TextureHeader::parse(&payload).unwrap();
        assert_eq!(page.descriptor().format, descriptor.format);
        assert!(payload.len() < original.len());
        let stride = page.descriptor().layout.storage_size[0] as usize * 4;
        let orient = |p: [u32; 2]| if repacked.transposed { [p[1], p[0]] } else { p };
        let mut seen = vec![false; (size[0] * size[1]) as usize];
        for p in repacked.pieces {
            for y in 0..p.size[1] + 2 {
                for x in 0..p.size[0] + 2 {
                    let [sx, sy] = orient([
                        (p.source[0] + x).saturating_sub(1),
                        (p.source[1] + y).saturating_sub(1),
                    ]);
                    let offset =
                        (p.page[1] + y - 1) as usize * stride + (p.page[0] + x - 1) as usize * 4;
                    assert_eq!(
                        &page_bytes[offset..offset + 4],
                        &pixel(sx.min(size[0] - 1), sy.min(size[1] - 1))
                    );
                    if x > 0 && y > 0 && x <= p.size[0] && y <= p.size[1] {
                        seen[(sy * size[0] + sx) as usize] = true;
                    }
                }
            }
        }
        for y in 0..size[1] {
            for x in 0..size[0] {
                if pixel(x, y) != [0; 4] {
                    assert!(seen[(y * size[0] + x) as usize]);
                }
            }
        }
        Ok(())
    }
}
