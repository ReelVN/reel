//! Stage image subscriptions over the host's shared resource service.
#[cfg(test)]
pub(crate) mod tests;
use crate::assets::{AssetKind, Assets, LoadId};
use crate::stage_widget::{ImageRequests, ResourceIndex};
use reel_core::result::{RejectCode, RejectReason};
use reel_ui::resources::{EffectShaderFormat, ResourceLease};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

struct Pending {
    source: String,
    id: LoadId,
}

pub(crate) struct Images {
    pub(crate) assets: Assets,
    pub(crate) loaded: BTreeMap<String, ResourceLease>,
    wanted: BTreeMap<String, Option<String>>,
    /// Current stage selection owns its viewport and the shared resource index.
    /// Transition masks use direct path requests and have no stage selection.
    pub(crate) stage: Option<ImageRequests>,
    pub(crate) shader_format: EffectShaderFormat,
    /// Advances when newly prepared content can affect the current projection.
    pub(crate) content_revision: u64,
    pub(crate) upload_dirty: bool,
    displayed: BTreeSet<String>,
    pending: Vec<Pending>,
    failure: Option<String>,
    closed: bool,
    settled: bool,
    /// After a memory warning, wait for new foreground demand before spending
    /// spare capacity again. Repeated layout of the current view is not demand.
    optional_paused: bool,
}
impl Images {
    pub fn new(assets: Assets) -> Self {
        Self {
            assets,
            loaded: BTreeMap::new(),
            wanted: BTreeMap::new(),
            stage: None,
            shader_format: if cfg!(target_os = "vita") {
                EffectShaderFormat::Gxp
            } else {
                EffectShaderFormat::Wgsl
            },
            displayed: BTreeSet::new(),
            content_revision: 0,
            upload_dirty: false,
            pending: Vec::new(),
            failure: None,
            closed: false,
            settled: false,
            optional_paused: false,
        }
    }
    pub fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.assets.set_waker(wake);
    }
    pub fn has_result_pending(&self) -> bool {
        self.assets
            .resources_ready(self.pending.iter().map(|request| request.id))
    }
    /// Relinquish only this view's optional work. An accepted frame and its
    /// replacement can both be live while the new viewport is being measured.
    #[cfg(any(feature = "window", test))]
    pub(crate) fn release_idle(&mut self) {
        self.optional_paused = true;
        self.cancel_unused();
        let in_use = |source: &str| {
            self.wanted.contains_key(source)
                || self.displayed.contains(source)
                || self
                    .stage
                    .as_ref()
                    .is_some_and(|stage| stage.awaits_viewport(source))
        };
        self.loaded.retain(|source, _| in_use(source));
    }
    #[cfg(test)]
    pub fn request_stage(&mut self, view: &crate::stage_widget::StageView) {
        self.request_stage_images(view.image_requests(self.shader_format));
    }
    /// Return true when settled whole-image demand and diagnostics are unchanged.
    pub(crate) fn request_stage_images(&mut self, mut requests: ImageRequests) -> bool {
        if self.closed {
            return false;
        }
        let provisional_layout = requests.is_provisional_layout();
        if self.failure.is_none()
            && self
                .stage
                .as_ref()
                .is_some_and(|old| requests.update_viewport(old))
        {
            self.stage = Some(requests);
            return self.settled;
        }
        self.wanted
            .retain(|source, _| requests.origin(source).is_some());
        for (source, origin) in requests.required() {
            if let Some(current) = self.wanted.get_mut(source) {
                if current.as_deref() != origin {
                    *current = origin.map(str::to_owned);
                }
            } else {
                if self.optional_paused && !provisional_layout && !self.displayed.contains(source) {
                    self.optional_paused = false;
                }
                self.wanted
                    .insert(source.to_owned(), origin.map(str::to_owned));
            }
        }
        self.stage = Some(requests);
        self.reconcile_requests();
        false
    }
    pub(crate) fn layout_ready(&self, requests: &ImageRequests) -> bool {
        requests.intrinsic_sources().all(|source| {
            self.loaded.contains_key(source) || self.pending_image_size(source).is_some()
        })
    }
    pub(crate) fn pending_image_size(&self, source: &str) -> Option<[u32; 2]> {
        self.assets.pending_image_size(self.pending_id(source)?)
    }
    pub(crate) fn is_required(&self, source: &str) -> bool {
        self.wanted.contains_key(source)
    }
    pub(crate) fn requested_paths(&self) -> impl Iterator<Item = &str> {
        self.wanted.keys().map(String::as_str)
    }

    pub(crate) fn request(&mut self, wanted: BTreeMap<String, Option<String>>) -> bool {
        if self.closed || (self.stage.is_none() && self.failure.is_none() && self.wanted == wanted)
        {
            return false;
        }
        self.stage = None;
        if self.optional_paused && wanted.keys().any(|key| !self.wanted.contains_key(key)) {
            self.optional_paused = false;
        }
        self.wanted = wanted;
        self.reconcile_requests();
        true
    }

    fn stage_index(&self) -> Option<&ResourceIndex> {
        self.stage.as_ref().map(|stage| stage.index.as_ref())
    }

    fn cancel_unused(&mut self) {
        self.pending.retain(|pending| {
            let source = &pending.source;
            if self.wanted.contains_key(source)
                || (!self.optional_paused
                    && self.stage.as_ref().and_then(ImageRequests::adjacent)
                        == Some(source.as_str()))
                || self
                    .stage
                    .as_ref()
                    .is_some_and(|stage| stage.awaits_viewport(source))
            {
                return true;
            }
            self.assets.cancel(pending.id);
            false
        });
    }

    pub(crate) fn upload_sources(&self) -> impl Iterator<Item = &ResourceLease> {
        self.requested_paths()
            .filter_map(|key| self.loaded.get(key))
            .filter(|source| source.image_descriptor().is_some())
    }

    fn reconcile_requests(&mut self) {
        self.upload_dirty = true;
        self.settled = false;
        // Reuse completed CPU work before requesting IO. Uploaded textures keep
        // their source addressable through the ordinary asset lookup.
        for source in self.wanted.keys() {
            if !self.loaded.contains_key(source)
                && let Some(lease) = self.assets.take_recent_image(source)
            {
                self.loaded.insert(source.clone(), lease);
                self.content_revision = self.content_revision.wrapping_add(1);
            }
        }
        self.cancel_unused();

        // Intrinsic measurement omits fixed images until viewport layout.
        // Preserve their in-flight work across that handoff without starting any.
        let awaits_viewport = |source: &str| {
            self.stage
                .as_ref()
                .is_some_and(|stage| stage.awaits_viewport(source))
        };
        self.failure = None;
        for (source, lease) in self.loaded.extract_if(.., |source, _| {
            !(self.wanted.contains_key(source)
                || self.displayed.contains(source)
                || awaits_viewport(source))
        }) {
            if !self.optional_paused {
                self.assets.remember_stage_image(source, lease);
            }
        }
    }
    /// Apply completed loads and queue current demand inside the host's asset turn.
    pub fn sync(&mut self) -> Result<bool, String> {
        if self.closed {
            return Ok(false);
        }
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        if self.settled && self.pending.is_empty() {
            return Ok(true);
        }
        let mut index = 0;
        while index < self.pending.len() {
            let Some(result) = self.assets.take_ready(self.pending[index].id).transpose() else {
                index += 1;
                continue;
            };
            let source = self.pending.remove(index).source;
            let wanted = self.wanted.contains_key(&source);
            match result {
                Ok(lease)
                    if !wanted
                        && !self
                            .stage
                            .as_ref()
                            .is_some_and(|s| s.awaits_viewport(&source)) =>
                {
                    self.assets.remember_stage_image(source, lease);
                }
                Ok(lease) => {
                    self.loaded.insert(source, lease);
                    if wanted {
                        self.upload_dirty = true;
                        self.content_revision = self.content_revision.wrapping_add(1);
                    }
                }
                Err(error) if wanted => return Err(self.fail(&source, &error)),
                // Work from a previous viewport finished during measurement.
                // Retry only if the new viewport needs this source.
                Err(_) => {}
            }
        }
        let sources = self
            .wanted
            .keys()
            .filter(|source| {
                !self.loaded.contains_key(*source) && self.pending_id(source).is_none()
            })
            .take(self.free_slots())
            .cloned()
            .collect::<Vec<_>>();
        for source in sources {
            let entry = self.stage_index().and_then(|index| index.entry(&source));
            let request = if let Some(bytes) = entry.and_then(|entry| entry.encoded.as_ref()) {
                self.assets.request_encoded(source.clone(), bytes)
            } else {
                self.assets.request_stage_asset(
                    source.clone(),
                    if entry.is_some_and(|entry| entry.shader) {
                        AssetKind::EffectShader
                    } else {
                        AssetKind::Image
                    },
                )
            };
            self.admit(source, request)?;
        }
        let ready = self
            .wanted
            .keys()
            .all(|source| self.loaded.contains_key(source));
        // A single adjacent page may use an idle request slot. It can be
        // promoted in flight, evicted like other recent images, or cancelled.
        // Its absence and any speculative failure never gate a visible frame.
        if ready
            && !self.settled
            && !self.optional_paused
            && self.free_slots() > 0
            && let Some(next) = self.stage.as_ref().and_then(ImageRequests::adjacent)
            && !self.loaded.contains_key(next)
            && self.pending_id(next).is_none()
            && let Ok(id) = self
                .assets
                .request_stage_asset(next.to_owned(), AssetKind::Image)
        {
            self.pending.push(Pending {
                source: next.to_owned(),
                id,
            });
        }
        self.settled = ready;
        Ok(ready)
    }
    fn pending_id(&self, source: &str) -> Option<LoadId> {
        self.pending
            .iter()
            .find(|pending| pending.source == source)
            .map(|pending| pending.id)
    }
    fn free_slots(&self) -> usize {
        (self.assets.worker_limits().max_requests as usize).saturating_sub(self.pending.len())
    }
    fn admit(
        &mut self,
        source: String,
        request: Result<LoadId, RejectReason>,
    ) -> Result<(), String> {
        match request {
            Ok(id) => {
                self.pending.push(Pending { source, id });
            }
            Err(error) if error.code == RejectCode::Busy => {}
            Err(error) => return Err(self.fail(&source, &error.message)),
        }
        Ok(())
    }

    fn cancel_pending(&mut self) {
        for pending in self.pending.drain(..) {
            self.assets.cancel(pending.id);
        }
    }

    fn fail(&mut self, source: &str, error: &str) -> String {
        let diagnostic = self.diagnostic(source, error);
        self.cancel_pending();
        self.failure = Some(diagnostic.clone());
        diagnostic
    }
    pub(crate) fn restore_diagnostic(&self, lease: &ResourceLease, error: &str) -> String {
        if let Some((source, _)) = self
            .loaded
            .iter()
            .find(|(_, candidate)| candidate.handle() == lease.handle())
        {
            self.diagnostic(source, error)
        } else {
            format!("image {:?}: {error}", lease.version().key.0)
        }
    }
    fn diagnostic(&self, source: &str, error: &str) -> String {
        let origin = self
            .wanted
            .get(source)
            .and_then(|origin| origin.as_deref())
            .unwrap_or("stage");
        let kind = if self
            .stage_index()
            .and_then(|index| index.entry(source))
            .is_some_and(|entry| entry.shader)
        {
            "effect shader"
        } else {
            "image"
        };
        format!("{origin}: {kind} {source:?}: {error}")
    }
    pub fn commit(&mut self) {
        self.displayed.retain(|key| self.wanted.contains_key(key));
        for source in self.wanted.keys() {
            if !self.displayed.contains(source) {
                self.displayed.insert(source.clone());
            }
        }
        if self.optional_paused {
            self.loaded
                .retain(|source, _| self.displayed.contains(source));
            return;
        }
        for (source, lease) in self
            .loaded
            .extract_if(.., |source, _| !self.displayed.contains(source))
        {
            self.assets.remember_stage_image(source, lease);
        }
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.cancel_pending();
        self.wanted.clear();
        self.stage = None;
        self.failure = None;
        self.displayed.clear();
        self.loaded.clear();
        // Assets belongs to the host. A replacement session and other consumers
        // keep using it after this stage has released its own requests and leases.
    }
}
impl Drop for Images {
    fn drop(&mut self) {
        self.close();
    }
}
