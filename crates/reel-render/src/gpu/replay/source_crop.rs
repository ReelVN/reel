//! Allocate a WGPU target on the selected source raster.
use super::*;
use crate::common::source_crop::Crop;

impl Context<'_> {
    pub(in crate::gpu) fn cropped_target(&mut self, crop: Crop) -> Result<Target, GpuError> {
        let size = self.size;
        self.size = crop.size;
        let result = self.target();
        self.size = size;
        let mut target = result?;
        target.size = size;
        target.source_crop = Some(crop);
        Ok(target)
    }
}
