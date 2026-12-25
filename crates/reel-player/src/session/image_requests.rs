//! Visible image and tile resource requests.
use std::collections::BTreeMap;
use super::*;
use crate::stage_widget::ImageRequests;

/// Image preparation can also run for a new viewport or asset service without
/// an authored tree change. Neither measurement nor partial coverage settles it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ImagePreparation {
    /// No outstanding demand. Paint-only edits inherit resolved leases.
    Current,
    /// Select requests for the latest tree, shader format and viewport.
    Inspect,
    /// Intrinsic sizes are needed before we can cull fixed-size images.
    Measuring,
    /// Waiting for required images or visible tiles.
    Loading,
    /// Missing images are confined to virtual rows outside the measured viewport.
    VisibleRows,
}

impl ImagePreparation {
    pub(super) fn invalidate_coverage(&mut self) {
        if *self == Self::VisibleRows {
            *self = Self::Loading;
        }
    }
}

impl Game {
    pub(super) fn sync_images(
        &mut self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
    ) -> Result<(), Error> {
        let revision = self.images.content_revision;
        self.prepare_image_requests(bridge, root_id)?;
        if self.image_preparation == ImagePreparation::Measuring {
            return Ok(());
        }
        let ready = self.images.sync()?;
        let content_changed = revision != self.images.content_revision;
        if self.image_preparation == ImagePreparation::Current && !content_changed {
            if ready {
                self.publish_pending_stage();
            }
            return Ok(());
        }

        self.image_preparation = ImagePreparation::Loading;
        if self.images.metadata_ready() && !self.images.manifests.is_empty() {
            if !self.prepare_tiles(bridge, root_id, content_changed)? {
                return Ok(());
            }
        } else if ready {
            // A new service or shader format needs fresh leases even when the
            // script tree did not change.
            if self.pending_stage.is_none() {
                self.pending_stage = self.stage.clone();
            }
            if let Some(view) = &mut self.pending_stage {
                view.resolve_metadata(&self.images)?;
            }
        } else {
            return self.prepare_visible_rows(bridge, root_id);
        }

        if self.pending_stage.is_some() {
            self.images.commit();
        }
        self.image_preparation = ImagePreparation::Current;
        self.publish_pending_stage();
        Ok(())
    }

    fn publish_pending_stage(&mut self) {
        if let Some(view) = self.pending_stage.take() {
            self.stage = Some(view);
            self.stage_dirty = true;
        }
    }

    /// Only the bridge's layout tree is updated here. Recording and input
    /// acceptance remain gated until the candidate has usable image coverage.
    pub(super) fn measure_view(
        &self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
        view: &StageView,
    ) {
        bridge.edit_widget(Self::stage_widget(bridge, root_id).unwrap(), |mut stage| {
            StageWidget::sync(&mut stage.downcast::<StageWidget>(), view);
        });
        self.sync_popup_view(bridge, root_id, Some(view));
    }

    fn prepare_visible_rows(
        &mut self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
    ) -> Result<(), Error> {
        if self.images.manifests.is_empty()
            && let (Some(candidate), Some(current)) = (&self.pending_stage, &self.stage)
            && candidate.same_stage(current)
            && candidate.input_scope() == current.input_scope()
            && let Some(view) = candidate.resolve_virtual_images(&self.images)?
        {
            self.measure_view(bridge, root_id, &view);
            if Self::visible_rows_ready(&view, bridge, root_id)? {
                // Keep the complete candidate and its loads pending. Only this
                // measured viewport can use the partial view.
                self.stage = Some(view);
                self.stage_dirty = true;
                self.image_preparation = ImagePreparation::VisibleRows;
            }
        }
        Ok(())
    }

    pub(super) fn visible_rows_ready(
        view: &StageView,
        bridge: &PresentationBridge,
        root: WidgetId,
    ) -> Result<bool, Error> {
        let geometry = bridge
            .layout_geometry()
            .map_err(crate::player::record_failure)?;
        Ok(view.virtual_images_visible_ready(
            bridge.root(),
            Self::physical_stages(bridge, root),
            &geometry,
        ))
    }

    /// Fixed image dimensions let the candidate layout decide raster demand
    /// before IO. Repeated polls of that candidate reuse the same demand.
    fn prepare_image_requests(
        &mut self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
    ) -> Result<(), Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiImageRequests);
        if !matches!(
            self.image_preparation,
            ImagePreparation::Inspect | ImagePreparation::Measuring
        ) {
            return Ok(());
        }
        let Some(candidate) = self.pending_stage.as_ref().or(self.stage.as_ref()) else {
            self.image_preparation = ImagePreparation::Current;
            return Ok(());
        };
        if self.image_preparation == ImagePreparation::Inspect {
            let requests = candidate.layout_image_requests(self.images.shader_format);
            if !requests.index.has_fixed_images {
                self.submit_images(requests);
                return Ok(());
            }
            if !self.images.layout_ready(&requests) {
                self.images.request_stage_images(requests);
                self.image_preparation = ImagePreparation::Measuring;
            }
        }
        if self.image_preparation == ImagePreparation::Measuring {
            self.images.sync()?;
            if !self
                .images
                .layout_ready(&candidate.layout_image_requests(self.images.shader_format))
            {
                return Ok(());
            }
        }
        let mut layout = candidate.clone();
        layout.resolve_layout_images(&self.images)?;
        self.measure_view(bridge, root_id, &layout);
        let outside = StageWidget::offscreen_images(bridge.root(), root_id);
        let requests = candidate.viewport_image_requests(outside, self.images.shader_format);
        if self.pending_stage.is_none() {
            self.pending_stage = Some(layout);
        }
        self.submit_images(requests);
        Ok(())
    }

    fn submit_images(&mut self, requests: ImageRequests) {
        self.image_preparation = if self.images.request_stage_images(requests) {
            ImagePreparation::Current
        } else {
            ImagePreparation::Loading
        };
    }

    fn prepare_tiles(
        &mut self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
        content_changed: bool,
    ) -> Result<bool, Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiImageTiles);
        if self.pending_stage.is_none() && content_changed {
            self.pending_stage = self.stage.clone();
        }
        if let Some(view) = &mut self.pending_stage {
            view.resolve_metadata(&self.images)?;
        }
        if let Some(view) = &self.pending_stage {
            self.measure_view(bridge, root_id, view);
        } else {
            self.sync_popups(bridge, root_id);
        }
        let geometry = bridge
            .layout_geometry()
            .map_err(crate::player::record_failure)?;
        let mut regions = BTreeMap::new();
        let mut demand = BTreeMap::new();
        for stage in Self::physical_stages(bridge, root_id) {
            StageWidget::visit_images(bridge.root(), stage, |id, image| {
                if let Some(manifest) = self.images.manifests.get(image.source) {
                    let region =
                        self.images
                            .visible_tiles(*manifest, &image, &geometry, &mut demand);
                    regions.insert(id, region);
                }
            });
        }
        let changed = self.images.request_tiles(demand);
        if self.pending_stage.is_none()
            && changed
            && let Some(current) = &self.stage
        {
            // A viewport-only change can select new tiles from the current
            // geometry. Rebuild the leases without retaining old tile resources.
            let view = self.pending_stage.insert(current.clone());
            view.resolve_metadata(&self.images)?;
        }
        if !self.images.sync()? {
            return Ok(false);
        }
        if let Some(view) = &mut self.pending_stage {
            view.resolve_tiles(&self.images, &regions);
        }
        Ok(true)
    }
}
