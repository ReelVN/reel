use super::resources::ResourceSource;
use hashbrown::HashMap;
use reel_ui::{frame::FrameGlyphRun, resources::ResourceHandle};
use smallvec::SmallVec;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

/// A raster configuration uses one immutable font lease for all glyph IDs.
pub(crate) struct CachedRun<G> {
    pub source: ResourceSource,
    pub glyphs: HashMap<u32, G>,
}

impl<G> CachedRun<G> {
    pub fn new(source: ResourceSource) -> Self {
        Self {
            source,
            glyphs: HashMap::new(),
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&G) -> bool) -> bool {
        self.glyphs.retain(|_, glyph| keep(glyph));
        !self.glyphs.is_empty()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RunKey {
    hash: u64,
    fields: RunFields,
}
#[derive(Clone, PartialEq, Eq, Hash)]
struct RunFields {
    font: ResourceHandle,
    index: u32,
    size: u32,
    density: u64,
    hint: bool,
    coords: SmallVec<[i16; 4]>,
    transform: Option<[u64; 6]>,
    embolden: [u64; 2],
    style: StyleKey,
}
#[derive(Clone, PartialEq, Eq, Hash)]
enum StyleKey {
    Fill(bool),
    Stroke {
        width: u64,
        join: u8,
        miter: u64,
        caps: [u8; 2],
        offset: u64,
        dashes: SmallVec<[u64; 2]>,
    },
}
impl RunKey {
    pub fn new(run: &FrameGlyphRun, density: f64) -> Self {
        let fields = RunFields {
            font: run.font,
            index: run.font_index,
            size: run.font_size.to_bits(),
            density: density.to_bits(),
            hint: run.hint,
            coords: SmallVec::from_slice(&run.normalized_coords),
            transform: run.glyph_transform.map(|t| t.as_coeffs().map(f64::to_bits)),
            embolden: [run.font_embolden.x.to_bits(), run.font_embolden.y.to_bits()],
            style: match &run.style {
                reel_ui::peniko::Style::Fill(fill) => {
                    StyleKey::Fill(*fill == reel_ui::peniko::Fill::EvenOdd)
                }
                reel_ui::peniko::Style::Stroke(s) => StyleKey::Stroke {
                    width: s.width.to_bits(),
                    join: s.join as u8,
                    miter: s.miter_limit.to_bits(),
                    caps: [s.start_cap as u8, s.end_cap as u8],
                    offset: s.dash_offset.to_bits(),
                    dashes: s.dash_pattern.iter().map(|v| v.to_bits()).collect(),
                },
            },
        };
        let mut hasher = DefaultHasher::new();
        fields.hash(&mut hasher);
        Self {
            hash: hasher.finish(),
            fields,
        }
    }
}
impl Hash for RunKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Reuse the digest across batches. Equality still compares every raster field.
        state.write_u64(self.hash);
    }
}

#[cfg(test)]
mod tests;
