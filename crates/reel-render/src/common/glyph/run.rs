//! CPU-only glyph preparation; device adapters own atlas allocation and uploads.
use super::{GlyphBitmap, GpuError, Rasterizer};
use reel_ui::{
    frame::{FrameDrawing, FrameGlyphRun, RecordLocation},
    resources::ResourceLease,
};

/// Renderer-owned contexts retain parsed font data across batches and release
/// their scratch storage with the renderer. Small runs use the first context.
pub(crate) struct Rasterizers {
    lanes: Box<[std::sync::Mutex<Rasterizer>]>,
    #[cfg(not(target_arch = "wasm32"))]
    min_per_lane: usize,
}
#[cfg(feature = "wgpu")]
impl Default for Rasterizers {
    fn default() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let lanes = rayon::current_num_threads().min(8);
        #[cfg(target_arch = "wasm32")]
        let lanes = 1;
        Self::new(lanes, 4)
    }
}

impl Rasterizers {
    pub(crate) fn new(lanes: usize, min_per_lane: usize) -> Self {
        debug_assert!(min_per_lane != 0 && lanes != 0);
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            min_per_lane,
            lanes: (0..lanes)
                .map(|_| std::sync::Mutex::new(Rasterizer::default()))
                .collect(),
        }
    }
}

/// Resolve the font lease once for all glyphs in a shaped run.
pub(crate) struct RasterRun<'a> {
    pub source: &'a ResourceLease,
    run: &'a FrameGlyphRun,
    density: f64,
    at: RecordLocation,
}

impl<'a> RasterRun<'a> {
    pub fn new(
        drawing: &'a FrameDrawing,
        run: &'a FrameGlyphRun,
        density: f64,
        at: RecordLocation,
    ) -> Result<Self, GpuError> {
        let source = drawing
            .resources()
            .lease(run.font)
            .ok_or(GpuError::Unsupported {
                at,
                record: "missing font lease",
            })?;
        Ok(Self {
            source,
            run,
            density,
            at,
        })
    }

    #[cfg(test)]
    pub fn glyph(
        &self,
        context: &mut Rasterizer,
        index: usize,
        max_dimension: u32,
    ) -> Result<Option<GlyphBitmap>, GpuError> {
        let mut result = Ok(None);
        self.rasterize(
            context,
            std::slice::from_ref(&index),
            std::slice::from_mut(&mut result),
            max_dimension,
        );
        result
    }

    fn rasterize(
        &self,
        context: &mut Rasterizer,
        indices: &[usize],
        results: &mut [Result<Option<GlyphBitmap>, GpuError>],
        max_dimension: u32,
    ) {
        let mut prepared = match context.prepare(self.source, self.run, self.density) {
            Ok(prepared) => prepared,
            Err(record) => {
                for result in results {
                    *result = Err(GpuError::Unsupported {
                        at: self.at,
                        record,
                    });
                }
                return;
            }
        };
        for (result, &index) in results.iter_mut().zip(indices) {
            *result = super::rasterize_glyph(
                &mut prepared,
                self.run,
                self.density,
                index,
                self.at,
                max_dimension.clone(),
            );
        }
    }

    /// Rasterize distinct missing glyphs, returning results in input order.
    pub fn batch(
        &self,
        contexts: &Rasterizers,
        indices: &[usize],
        max_dimension: u32,
    ) -> smallvec::SmallVec<[Result<Option<GlyphBitmap>, GpuError>; 32]> {
        let mut results: smallvec::SmallVec<[_; 32]> = indices.iter().map(|_| Ok(None)).collect();
        #[cfg(not(target_arch = "wasm32"))]
        if indices.len() >= 2 * contexts.min_per_lane {
            use rayon::prelude::*;
            let lanes = (indices.len() / contexts.min_per_lane).min(contexts.lanes.len());
            let chunk = indices.len().div_ceil(lanes);
            results
                .par_chunks_mut(chunk)
                .zip(indices.par_chunks(chunk))
                .zip(contexts.lanes.par_iter())
                .for_each(|((results, indices), context)| {
                    let mut context = context.lock().unwrap();
                    self.rasterize(&mut context, indices, results, max_dimension.clone());
                });
            return results;
        }
        let mut context = contexts.lanes[0].lock().unwrap();
        self.rasterize(&mut context, indices, &mut results, max_dimension);
        results
    }
}
