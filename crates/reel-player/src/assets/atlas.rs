//! Atlas view requests share one ordinary page load until their last waiter leaves.
use super::*;
use reel_core::{budget::BudgetTicket, prepared_atlas::PreparedAtlasView};

pub(super) struct ViewRequest {
    pub(super) manifest: PreparedAtlasView,
    storage: BudgetTicket,
}
impl ViewRequest {
    pub(super) fn decode(input: &[u8], assets: &mut AssetStorage) -> Result<Self, String> {
        let bytes = input.len() as u64 + 512;
        assets.origins.make_metadata_room(bytes);
        let mut storage = assets.metadata.reserve(bytes).map_err(|e| e.message)?;
        let manifest = PreparedAtlasView::decode(input).map_err(str::to_owned)?;
        let pieces = manifest.repacked.as_ref().map_or(0, |layout| {
            layout.pieces.capacity() * size_of::<reel_core::prepared_atlas::RepackedPiece>()
        });
        storage
            .resize((manifest.page.capacity() + pieces + 512) as u64)
            .map_err(|e| e.message)?;
        Ok(Self { manifest, storage })
    }
}
struct Page {
    load: LoadId,
    waiters: usize,
    _storage: BudgetTicket,
}
#[derive(Default)]
pub(super) struct Pages(BTreeMap<String, Page>);
impl Pages {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}
impl Service {
    /// Remove one waiter. The shared IO/work request is cancelled only at zero.
    pub(super) fn release_atlas(&mut self, path: &str) {
        let Some(page) = self.atlas_pages.0.get_mut(path) else {
            return;
        };
        page.waiters -= 1;
        if page.waiters != 0 {
            return;
        }
        let page = self.atlas_pages.0.remove(path).unwrap();
        self.cancel_load(page.load);
    }
    /// Advance only the requests present at entry; page requests run next pump.
    pub(super) fn advance_atlases(&mut self) {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::AssetAtlas);
        let limit = LoadId(self.next);
        let mut after = LoadId(0);
        while let Some(id) = self.loads.next_atlas(after, limit) {
            let load = self.loads.get_mut(&id).unwrap();
            after = id;
            let phase = std::mem::take(&mut load.phase);
            let (view, result) = match phase {
                Phase::AtlasResolve(view) => {
                    // Stage views can share a device-resident page. CPU requests
                    // must go through the normal load to obtain readable pixels.
                    if load.image_use == ImageUse::Stage
                        && let Some(backing) = self.storage.origins.stage_image(&view.manifest.page)
                    {
                        (view, Ok(backing))
                    } else {
                        match self.attach_atlas(id, &view.manifest.page) {
                            Ok(()) => {
                                self.loads.get_mut(&id).unwrap().phase = Phase::AtlasWait(view)
                            }
                            Err(error) => self.finish_atlas(id, Err(error)),
                        }
                        continue;
                    }
                }
                Phase::AtlasWait(view) => {
                    let page = &view.manifest.page;
                    let backing = self.atlas_pages.0[page].load;
                    let result = match &self.loads[&backing].phase {
                        Phase::Done(result) => result.clone(),
                        Phase::ImageManifest(_) => Err("atlas page is a tiled image".into()),
                        _ => {
                            self.loads.get_mut(&id).unwrap().phase = Phase::AtlasWait(view);
                            continue;
                        }
                    };
                    self.release_atlas(page);
                    (view, result)
                }
                _ => unreachable!(),
            };
            let result = result.and_then(|backing| self.register_atlas(id, view, backing));
            self.finish_atlas(id, result);
        }
    }
    fn finish_atlas(&mut self, id: LoadId, result: Result<ResourceLease, String>) {
        self.loads.get_mut(&id).unwrap().phase = Phase::Done(result);
        self.loads.unschedule(id);
        self.wake.wake();
    }
    fn attach_atlas(&mut self, id: LoadId, path: &str) -> Result<(), String> {
        if self.atlas_pages.0.values().any(|page| page.load == id) {
            return Err("atlas page cannot reference another atlas view".into());
        }
        if let Some(page) = self.atlas_pages.0.get_mut(path) {
            page.waiters = page.waiters.checked_add(1).ok_or("atlas waiter capacity")?;
            return Ok(());
        }
        let bytes = (path.len() + 512) as u64;
        self.storage.origins.make_metadata_room(bytes);
        let storage = self
            .storage
            .metadata
            .reserve(bytes)
            .map_err(|e| e.message)?;
        let path = path.to_owned();
        // A backing page cannot wait for its own view to retire.
        let load = self
            .enqueue(Load::named(path.clone(), AssetKind::Image))
            .map_err(|e| format!("atlas page {path:?}: {}", e.message))?;
        self.atlas_pages.0.insert(
            path,
            Page {
                load,
                waiters: 1,
                _storage: storage,
            },
        );
        self.wake.wake();
        Ok(())
    }
    fn register_atlas(
        &mut self,
        id: LoadId,
        view: ViewRequest,
        backing: ResourceLease,
    ) -> Result<ResourceLease, String> {
        let load = &self.loads[&id];
        let resource =
            OwnedResource::atlas_view(&self.storage.metadata, view.manifest, backing, view.storage);
        self.storage.origins.publish(load, resource.prepare())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::tests::memory_reader::MemoryReader;
    use reel_core::{
        identity::ContentVersion,
        prepared_atlas::{RepackedImage, RepackedPiece},
        test_support::{MemoryAsset, MemoryAssetIo},
        texture::{
            ColorEncoding, ImageView, TextureDescriptor, TextureFormat, TextureHeader,
            TextureLayout,
        },
    };

    fn packed_layout() -> RepackedImage {
        RepackedImage {
            content_size: [6, 10],
            transposed: true,
            pieces: vec![
                RepackedPiece {
                    source: [0, 0],
                    size: [5, 4],
                    page: [1, 1],
                },
                RepackedPiece {
                    source: [5, 3],
                    size: [5, 3],
                    page: [8, 2],
                },
            ],
        }
    }

    fn atlas_assets() -> Assets {
        crate::assets::tests::with_reader(AssetOptions::default(), |wake| {
            let limits = QueueLimits {
                max_requests: 32,
                max_bytes: 1 << 20,
            };
            let input = BudgetPool::new(BudgetCategory::CpuInput, limits);
            let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
            let page = "__reel/atlas/key/page.reel-texture";
            let descriptor = TextureDescriptor {
                storage_layout: Default::default(),
                mip_count: 1,
                format: TextureFormat::Rgba8,
                source_encoding: ColorEncoding::Srgb,
                layout: TextureLayout::identity([16, 8]),
            };
            let mut data = TextureHeader::new(descriptor, 512)
                .unwrap()
                .encode()
                .to_vec();
            data.extend([255; 512]);
            let mut files = vec![(page.to_owned(), data)];
            for (i, name) in ["a.png", "b.png", "c.png"].into_iter().enumerate() {
                let view = PreparedAtlasView {
                    page: page.into(),
                    image: ImageView {
                        logical_size: [4, 4],
                        content_origin: [(i as u32) * 4, 2],
                        content_size: [4, 4],
                    },
                    encoding: ColorEncoding::Srgb,
                    repacked: None,
                };
                files.push((name.into(), view.encode().unwrap()));
            }
            let packed = PreparedAtlasView {
                page: page.into(),
                image: ImageView {
                    logical_size: [12, 20],
                    content_origin: [0, 0],
                    content_size: [16, 8],
                },
                encoding: ColorEncoding::Srgb,
                repacked: Some(packed_layout()),
            };
            files.push(("packed.png".into(), packed.encode().unwrap()));
            for (key, bytes) in files {
                let version = ResourceVersion {
                    key: AssetKey(key),
                    version: ContentVersion([1; 32]),
                };
                let ticket = input.reserve(bytes.capacity() as u64).unwrap();
                io.insert_asset(
                    version,
                    MemoryAsset {
                        bytes: OwnedBytes::new(bytes, ticket).unwrap(),
                        media_type: None,
                    },
                )
                .unwrap();
            }
            Box::new(MemoryReader::new(io, wake, true, None))
        })
    }

    #[test]
    fn repacked_view_keeps_one_layout_ticket_through_publication() {
        let assets = atlas_assets();
        let id = assets
            .request_stage_asset("packed.png".into(), AssetKind::Image)
            .unwrap();
        let original = crate::assets::tests::load_until_done(&assets, id).unwrap();
        let reel_ui::resources::ResourceView::AtlasView {
            image,
            encoding,
            backing: page,
            repacked: Some(layout),
        } = original.view()
        else {
            panic!("expected a repacked view");
        };
        let view = PreparedAtlasView {
            page: page.version().key.0.clone(),
            image,
            encoding,
            repacked: Some(layout.clone()),
        };
        let metadata = BudgetPool::new(
            BudgetCategory::Metadata,
            QueueLimits {
                max_requests: 1,
                max_bytes: original.descriptor_bytes(),
            },
        );
        let pieces = (layout.pieces.len() * size_of::<RepackedPiece>()) as u64;
        let ticket = metadata.reserve(pieces).unwrap();
        let resource = OwnedResource::atlas_view(&metadata, view, page.clone(), ticket);
        let lease = ResourceLease::from_owned(original.version().clone(), resource).unwrap();
        assert_eq!(lease.repacked_image().unwrap().0, layout);
        assert_eq!(metadata.usage().bytes, original.descriptor_bytes());
        drop(lease);
        assert_eq!(metadata.usage().bytes, 0);
    }

    #[test]
    fn uploaded_page_is_shared_by_stage_views_but_cpu_reads_restore_pixels() {
        use crate::assets::tests::load_until_done;

        let assets = atlas_assets();
        let first = assets
            .request_stage_asset("a.png".into(), AssetKind::Image)
            .unwrap();
        let first = load_until_done(&assets, first).unwrap();
        let backing = first.image_backing();
        let weak = backing.downgrade();
        let handle = backing.handle();
        assert!(backing.discard_uploaded_pixels());
        let resident = backing.retain_uploaded_image().unwrap();
        drop(first);

        let next = assets
            .request_stage_asset("b.png".into(), AssetKind::Image)
            .unwrap();
        let next = load_until_done(&assets, next).unwrap();
        assert_eq!(next.image_backing().handle(), handle);
        assert!(!next.pixels_resident());
        assert_eq!(next.image_view().unwrap().content_origin, [4, 2]);
        drop(next);

        let again = assets
            .request_stage_asset("a.png".into(), AssetKind::Image)
            .unwrap();
        let again = load_until_done(&assets, again).unwrap();
        assert_eq!(again.image_backing().handle(), handle);
        assert_eq!(again.image_view().unwrap().content_origin, [0, 2]);
        drop(again);

        let packed = assets
            .request_stage_asset("packed.png".into(), AssetKind::Image)
            .unwrap();
        let packed = load_until_done(&assets, packed).unwrap();
        let (layout, page) = packed.repacked_image().unwrap();
        assert_eq!(layout, &packed_layout());
        assert_eq!(page.handle(), handle);
        assert_eq!(assets.output_pool().usage().bytes, 0);
        assert!(assets.0.borrow().atlas_pages.0.is_empty());
        drop(packed);

        let cpu = assets.request("c.png", AssetKind::Image).unwrap();
        let cpu = load_until_done(&assets, cpu).unwrap();
        assert!(cpu.image_backing().read_pixels().is_some());
        assert_ne!(cpu.image_backing().handle(), handle);
        drop((resident, cpu));
        assert!(weak.is_released());

        let reload = assets
            .request_stage_asset("packed.png".into(), AssetKind::Image)
            .unwrap();
        let reload = load_until_done(&assets, reload).unwrap();
        let (layout, page) = reload.repacked_image().unwrap();
        assert_eq!(layout, &packed_layout());
        assert_ne!(page.handle(), handle);
        assert!(page.pixels_resident());
    }

    #[test]
    fn shared_page_survives_one_view_cancel_and_is_loaded_once() {
        let assets = atlas_assets();
        let a = assets
            .request_stage_asset("a.png".into(), AssetKind::Image)
            .unwrap();
        let b = assets
            .request_stage_asset("b.png".into(), AssetKind::Image)
            .unwrap();
        let c = assets
            .request_stage_asset("c.png".into(), AssetKind::Image)
            .unwrap();
        for _ in 0..20 {
            assets.maintain();
            if assets
                .0
                .borrow()
                .atlas_pages
                .0
                .values()
                .any(|page| page.waiters == 3)
            {
                break;
            }
        }
        assert_eq!(
            assets
                .0
                .borrow()
                .atlas_pages
                .0
                .values()
                .next()
                .unwrap()
                .waiters,
            3
        );
        assets.cancel(a);
        assert_eq!(
            assets
                .0
                .borrow()
                .atlas_pages
                .0
                .values()
                .next()
                .unwrap()
                .waiters,
            2
        );
        let b = crate::assets::tests::load_until_done(&assets, b).unwrap();
        let c = crate::assets::tests::load_until_done(&assets, c).unwrap();
        assert_eq!(b.image_backing().handle(), c.image_backing().handle());
        assert_ne!(
            b.image_view().unwrap().content_origin,
            c.image_view().unwrap().content_origin
        );
        assert_eq!(
            assets.output_pool().usage().bytes,
            512 + TextureHeader::LEN as u64
        );
        assert!(assets.0.borrow().atlas_pages.0.is_empty());
    }
}
