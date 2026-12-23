//! Stage image subscriptions over the host's shared resource service.
#[cfg(test)]
pub(crate) mod tests;
use crate::assets::{AssetKind, Assets, LoadId, LoadedAsset};
use crate::stage_widget::{ImageRequests, ResourceIndex};
use reel_core::{
    prepared_image::PreparedImage,
    result::{RejectCode, RejectReason},
};
use reel_ui::{
    kurbo::{Affine, Rect, Size},
    widgets::ImageTile,
};
pub(crate) mod tiles;
#[cfg(test)]
use reel_core::budget::BudgetPool;
use reel_ui::resources::{EffectShaderFormat, ResourceLease};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
pub(crate) use tiles::{ImageRegion, TileDemand};

struct Pending {
    source: String,
    id: LoadId,
}

pub(crate) struct Images {
    pub(crate) assets: Assets,
    #[cfg(test)]
    pub(crate) pool: BudgetPool,
    #[cfg(test)]
    pub(crate) work: BudgetPool,
    pub(crate) loaded: BTreeMap<String, ResourceLease>,
    pub(crate) manifests: BTreeMap<String, PreparedImage>,
    pub(crate) tiles: BTreeMap<String, TileDemand>,
    skipped: BTreeSet<String>,
    wanted: BTreeMap<String, Option<String>>,
    /// Current stage selection owns its viewport and the shared resource index.
    /// Transition masks use direct path requests and have no stage selection.
    pub(crate) stage: Option<ImageRequests>,
    pub(crate) shader_format: EffectShaderFormat,
    /// Advances when newly prepared content can affect the current projection.
    pub(crate) content_revision: u64,
    displayed: BTreeSet<String>,
    pending: Vec<Pending>,
    failure: Option<String>,
    closed: bool,
    settled: bool,
    /// After a memory warning, wait for new foreground demand before spending
    /// spare capacity again. Repeated layout of the current view is not demand.
    optional_paused: bool,
    /// Wanted metadata survives tile demand, displayed-lease retirement and
    /// commits. Only demand changes and completed source loads update readiness.
    metadata_ready: bool,
    #[cfg(test)]
    poll_scans: usize,
    #[cfg(test)]
    metadata_scans: usize,
    #[cfg(test)]
    pub(crate) loads: u64,
    #[cfg(test)]
    pub(crate) stage_requests: u64,
    #[cfg(test)]
    pub(crate) tile_requests: u64,
}
impl Images {
    pub fn new(assets: Assets) -> Self {
        Self {
            #[cfg(test)]
            pool: assets.output_pool(),
            #[cfg(test)]
            work: assets.temporary_pool(),
            assets,
            loaded: BTreeMap::new(),
            manifests: BTreeMap::new(),
            tiles: BTreeMap::new(),
            skipped: BTreeSet::new(),
            wanted: BTreeMap::new(),
            stage: None,
            shader_format: if cfg!(target_os = "vita") {
                EffectShaderFormat::Gxp
            } else {
                EffectShaderFormat::Wgsl
            },
            displayed: BTreeSet::new(),
            content_revision: 0,
            pending: Vec::new(),
            failure: None,
            closed: false,
            settled: false,
            optional_paused: false,
            metadata_ready: true,
            #[cfg(test)]
            poll_scans: 0,
            #[cfg(test)]
            metadata_scans: 0,
            #[cfg(test)]
            loads: 0,
            #[cfg(test)]
            stage_requests: 0,
            #[cfg(test)]
            tile_requests: 0,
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
        self.cancel_unused(false);
        let in_use = |source: &str| {
            self.wanted.contains_key(source)
                || self.displayed.contains(source)
                || self.tiles.get(source).is_some_and(|tile| tile.required)
                || self
                    .stage
                    .as_ref()
                    .is_some_and(|stage| stage.awaits_viewport(source))
        };
        self.loaded.retain(|source, _| in_use(source));
        self.manifests.retain(|source, _| in_use(source));
    }
    #[cfg(test)]
    pub fn request_stage(&mut self, view: &crate::stage_widget::StageView) {
        self.request_stage_images(view.image_requests(self.shader_format));
    }
    /// Return true when settled whole-image demand and diagnostics are unchanged.
    /// The caller may retain its resolved leases; tiled viewport work stays live.
    pub(crate) fn request_stage_images(&mut self, requests: ImageRequests) -> bool {
        #[cfg(test)]
        {
            self.stage_requests += 1;
        }
        if self.closed {
            return false;
        }
        let provisional_layout = requests.is_provisional_layout();
        let same_stage = self.stage.as_ref().is_some_and(|old| {
            Arc::ptr_eq(&old.index, &requests.index)
                && old.is_provisional_layout() == provisional_layout
        });
        if same_stage
            && self.failure.is_none()
            && self.manifests.is_empty()
            && requests.required().eq(self
                .wanted
                .iter()
                .map(|(source, origin)| (source.as_str(), origin.as_deref())))
        {
            // Different nodes can request the same path. Keep the new viewport
            // for virtual-row coverage even when all underlying loads are shared.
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
            self.loaded.contains_key(source)
                || self.manifests.contains_key(source)
                || self.pending_image_size(source).is_some()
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

    fn cancel_unused(&mut self, keep_nearby: bool) {
        self.pending.retain(|pending| {
            let source = &pending.source;
            if self.wanted.contains_key(source)
                || self
                    .tiles
                    .get(source)
                    .is_some_and(|tile| tile.required || keep_nearby)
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

    fn reconcile_requests(&mut self) {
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
        self.update_metadata_ready();
        self.tiles
            .retain(|_, tile| self.wanted.contains_key(&tile.owner));
        self.cancel_unused(self.metadata_ready && !self.optional_paused);
        self.skipped
            .retain(|source| self.tiles.contains_key(source));

        // Intrinsic measurement omits fixed images until viewport layout.
        // Preserve their in-flight work across that handoff without starting any.
        let awaits_viewport = |source: &str| {
            self.stage
                .as_ref()
                .is_some_and(|stage| stage.awaits_viewport(source))
        };
        self.manifests
            .retain(|source, _| self.wanted.contains_key(source) || awaits_viewport(source));
        self.failure = None;
        for (source, lease) in self.loaded.extract_if(.., |source, _| {
            !(self.wanted.contains_key(source)
                || self.displayed.contains(source)
                || self.tiles.contains_key(source)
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
        if self.settled {
            return Ok(true);
        }
        #[cfg(test)]
        {
            self.poll_scans += 1;
        }
        let mut index = 0;
        let mut metadata_completed = false;
        while index < self.pending.len() {
            let Some(result) = self.assets.take_asset(self.pending[index].id).transpose() else {
                index += 1;
                continue;
            };
            let source = self.pending.remove(index).source;
            let wanted = self.wanted.contains_key(&source);
            let tile = self.tiles.get(&source);
            let required = wanted || tile.is_some_and(|tile| tile.required);
            let is_tile = tile.is_some();
            match result.and_then(|asset| self.install(&source, asset)) {
                Ok(()) => {
                    metadata_completed |= !self.metadata_ready && wanted;
                    if required {
                        self.content_revision = self.content_revision.wrapping_add(1);
                    }
                }
                Err(error) if required => {
                    if metadata_completed {
                        self.update_metadata_ready();
                    }
                    return Err(self.fail(&source, &error));
                }
                Err(_) if is_tile => {
                    self.skipped.insert(source);
                }
                // Work from a previous viewport finished during measurement.
                // Retry only if the new viewport needs this source.
                Err(_) => {}
            }
        }
        if metadata_completed {
            self.update_metadata_ready();
        }
        let sources = if self.metadata_ready {
            Vec::new()
        } else {
            #[cfg(test)]
            {
                self.metadata_scans += 1;
            }
            self.wanted
                .keys()
                .filter(|source| {
                    !self.loaded.contains_key(*source)
                        && !self.manifests.contains_key(*source)
                        && self.pending_id(source).is_none()
                })
                .take(self.free_slots())
                .cloned()
                .collect::<Vec<_>>()
        };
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
            self.admit(source, request, true)?;
        }
        let measuring = self
            .stage
            .as_ref()
            .is_some_and(ImageRequests::is_provisional_layout);
        let ready = if !self.metadata_ready() {
            false
        } else if measuring {
            true
        } else {
            self.poll_tiles()?
        };
        // Loaded leases stay owned until demand changes. Optional tiles denied
        // by the resident budget remain unsettled so released capacity is retried.
        self.settled = ready
            && self.pending.is_empty()
            && (self.optional_paused
                || self.tiles.keys().all(|source| {
                    self.loaded.contains_key(source) || self.skipped.contains(source)
                }));
        Ok(ready)
    }
    fn install(&mut self, source: &str, asset: LoadedAsset) -> Result<(), String> {
        match asset {
            LoadedAsset::Tiled(manifest) => {
                if self
                    .stage_index()
                    .and_then(|index| index.entry(source))
                    .is_some_and(|entry| entry.shader)
                {
                    return Err("effect shaders require prepared shader data".into());
                }
                if self.tiles.contains_key(source) {
                    return Err("image tiles must contain raster data".into());
                }
                self.manifests.insert(source.to_owned(), manifest);
            }
            LoadedAsset::Lease(lease) => {
                if let Some(tile) = self.tiles.get(source)
                    && lease.image_size() != Some(tile.dimensions)
                {
                    return Err("tile dimensions differ from manifest".into());
                }
                self.loaded.insert(source.to_owned(), lease);
            }
        }
        Ok(())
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
        required: bool,
    ) -> Result<(), String> {
        match request {
            Ok(id) => {
                self.pending.push(Pending { source, id });
                #[cfg(test)]
                {
                    self.loads += 1;
                }
            }
            Err(error) if error.code == RejectCode::Busy => {}
            Err(error) if required => return Err(self.fail(&source, &error.message)),
            Err(_) => {
                self.skipped.insert(source);
            }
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
    pub(crate) fn metadata_ready(&self) -> bool {
        self.metadata_ready
    }
    fn update_metadata_ready(&mut self) {
        #[cfg(test)]
        {
            self.metadata_scans += 1;
        }
        self.metadata_ready = self
            .wanted
            .keys()
            .all(|source| self.loaded.contains_key(source) || self.manifests.contains_key(source));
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
        let owner = self
            .tiles
            .get(source)
            .map_or(source, |tile| tile.owner.as_str());
        let origin = self
            .wanted
            .get(owner)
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
    pub(crate) fn request_tiles(&mut self, tiles: BTreeMap<String, TileDemand>) -> bool {
        #[cfg(test)]
        {
            self.tile_requests += 1;
        }
        let changed = self.tiles != tiles;
        if changed {
            self.settled = false;
            if self.optional_paused
                && tiles.iter().any(|(source, tile)| {
                    tile.required
                        && !self.tiles.get(source).is_some_and(|old| old.required)
                        && !self.displayed.contains(source)
                })
            {
                self.optional_paused = false;
            }
        }
        self.tiles = tiles;
        let mut waiting_for_tiles = false;
        let mut missing_bytes = 0_u64;
        for (source, tile) in &self.tiles {
            if !tile.required || self.loaded.contains_key(source) {
                continue;
            }
            waiting_for_tiles = true;
            let bytes = match self.pending_id(source) {
                Some(id) => self.assets.unreserved_tile_bytes(id, &tile.plan),
                None => tile.plan.resident_bytes,
            };
            missing_bytes = missing_bytes.saturating_add(bytes);
        }
        // Leave all capacity to visible tiles until they are ready.
        self.cancel_unused(!waiting_for_tiles && !self.optional_paused);
        if missing_bytes != 0 && missing_bytes > self.assets.resident_available() {
            self.loaded.retain(|source, lease| {
                let retain = self.wanted.contains_key(source)
                    || self.displayed.contains(source)
                    || self.tiles.get(source).is_some_and(|tile| tile.required);
                if !retain {
                    lease.prohibit_new_leases();
                }
                retain
            });
        }
        self.skipped
            .retain(|source| self.tiles.contains_key(source));
        self.retain_loaded();
        changed
    }
    fn retain_loaded(&mut self) {
        self.loaded.retain(|source, _| {
            self.wanted.contains_key(source)
                || self.displayed.contains(source)
                || self.tiles.contains_key(source)
        });
    }
    fn poll_tiles(&mut self) -> Result<bool, String> {
        let required = self
            .tiles
            .iter()
            .any(|(source, tile)| tile.required && !self.loaded.contains_key(source));
        if !required && self.optional_paused {
            return Ok(true);
        }
        let sources = self
            .tiles
            .iter()
            .filter(|(source, tile)| {
                !self.loaded.contains_key(*source)
                    && self.pending_id(source).is_none()
                    && if required {
                        tile.required
                    } else {
                        !self.skipped.contains(*source)
                    }
            })
            .take(self.free_slots())
            .map(|(source, _)| source.clone())
            .collect::<Vec<_>>();
        if sources.is_empty() {
            return Ok(!required);
        }
        // Only pending reads without an output ticket still need headroom.
        let unreserved = self
            .pending
            .iter()
            .filter_map(|pending| {
                let tile = self.tiles.get(&pending.source)?;
                Some(self.assets.unreserved_tile_bytes(pending.id, &tile.plan))
            })
            .fold(0, u64::saturating_add);
        let mut available = self.assets.resident_available().saturating_sub(unreserved);
        for source in sources {
            let tile = &self.tiles[&source];
            if !tile.required {
                let bytes = tile.plan.resident_bytes;
                if bytes > available {
                    continue;
                }
                available -= bytes;
            }
            let request = self.assets.request_tile(source.clone(), &tile.plan);
            self.admit(source, request, tile.required)?;
        }
        Ok(!required)
    }
    pub(crate) fn tile_paint(&self, region: &ImageRegion) -> Vec<ImageTile> {
        region
            .tiles
            .iter()
            .filter_map(|key| {
                let tile = self.tiles.get(key)?;
                let lease = self.loaded.get(key)?;
                Some(ImageTile {
                    resource: lease.clone(),
                    transform: tile.transform,
                    clip: tile.clip,
                })
            })
            .collect()
    }
    pub fn commit(&mut self) {
        self.displayed.retain(|source| {
            self.wanted.contains_key(source)
                || self.tiles.get(source).is_some_and(|tile| tile.required)
        });
        for source in self.wanted.keys().chain(
            self.tiles
                .iter()
                .filter(|(_, tile)| tile.required)
                .map(|(source, _)| source),
        ) {
            if !self.displayed.contains(source) {
                self.displayed.insert(source.clone());
            }
        }
        if self.optional_paused {
            self.loaded
                .retain(|source, _| self.displayed.contains(source));
            return;
        }
        for (source, lease) in self.loaded.extract_if(.., |source, _| {
            !self.displayed.contains(source) && !self.tiles.contains_key(source)
        }) {
            self.assets.remember_stage_image(source, lease);
        }
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.cancel_pending();
        self.wanted.clear();
        self.metadata_ready = true;
        self.tiles.clear();
        self.manifests.clear();
        self.stage = None;
        self.skipped.clear();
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
