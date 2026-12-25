//! The low-density output remains live through full-grid reconstruction.
use super::*;
impl Scratch {
    pub(super) fn begin_resolution(
        &mut self,
        original: [u32; 2],
        effect: Option<&reel_ui::frame::FrameEffect>,
    ) -> Option<[u32; 2]> {
        let reduced = effect.and_then(|effect| {
            super::super::effect_resolution::reduced_size(original, effect.resolution_scale)
        });
        if let Some(size) = reduced {
            self.acquire(size);
        }
        reduced
    }
    pub(super) fn end_resolution(&mut self, reduced: Option<[u32; 2]>) {
        if let Some(size) = reduced {
            self.release(size);
        }
    }
}
