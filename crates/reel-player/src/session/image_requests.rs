//! Visible stage image requests.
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
    /// Waiting for required images.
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
    /// Prepare only when demand or decoded pixels changed, or a previous
    /// upload needs another slice. Stage and transition masks share the pool.
    pub(crate) fn decoded_stage_images(
        &mut self,
    ) -> Option<Vec<reel_ui::resources::ResourceLease>> {
        if !self.images_block_presentation() && self.transitions.ready() {
            return None;
        }
        let mut masks = self.transitions.mask_images();
        let stage_changed = std::mem::take(&mut self.images.upload_dirty);
        let masks_changed = masks
            .as_mut()
            .is_some_and(|m| std::mem::take(&mut m.upload_dirty));
        (stage_changed || masks_changed).then(|| {
            self.images
                .upload_sources()
                .chain(masks.into_iter().flat_map(|m| m.upload_sources()))
                .cloned()
                .collect()
        })
    }

    pub(crate) fn wait_for_upload(&mut self) {
        self.images.upload_dirty = true;
        self.images.assets.wait_for_upload();
    }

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
        if ready {
            // A new service or shader format needs fresh leases even when the
            // script tree did not change.
            if self.pending_stage.is_none() {
                self.pending_stage = self.stage.clone();
            }
            if let Some(view) = &mut self.pending_stage {
                view.resolve_metadata(&self.images);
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
        if let (Some(candidate), Some(current)) = (&self.pending_stage, &self.stage)
            && candidate.same_stage(current)
            && candidate.input_scope() == current.input_scope()
            && let Some(view) = candidate.resolve_virtual_images(&self.images)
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
        let geometry = bridge.layout_geometry();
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
        layout.resolve_layout_images(&self.images);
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
}
