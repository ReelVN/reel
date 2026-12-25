//! Atlas view requests share one ordinary page load until their last waiter leaves.
use super::*;
use reel_core::prepared_atlas::PreparedAtlasView;
struct Page {
    load: LoadId,
    waiters: usize,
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
                        && let Some(backing) = self.storage.origins.stage_image(&view.page)
                    {
                        (view, Ok(backing))
                    } else {
                        match self.attach_atlas(id, &view.page) {
                            Ok(()) => {
                                self.loads.get_mut(&id).unwrap().phase = Phase::AtlasWait(view)
                            }
                            Err(error) => self.finish_atlas(id, Err(error)),
                        }
                        continue;
                    }
                }
                Phase::AtlasWait(view) => {
                    let page = &view.page;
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
        let path = path.to_owned();
        // A backing page cannot wait for its own view to retire.
        let load = self
            .enqueue(Load::named(path.clone(), AssetKind::Image))
            .map_err(|e| format!("atlas page {path:?}: {}", e.message))?;
        self.atlas_pages.0.insert(path, Page { load, waiters: 1 });
        self.wake.wake();
        Ok(())
    }
    fn register_atlas(
        &mut self,
        id: LoadId,
        view: PreparedAtlasView,
        backing: ResourceLease,
    ) -> Result<ResourceLease, String> {
        let load = &self.loads[&id];
        let resource = ResourceData::atlas_view(view, backing);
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
            let input = BudgetPool::new(limits.max_bytes);
            let mut io = MemoryAssetIo::new(limits, wake.clone());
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
                io.insert_asset(
                    version,
                    MemoryAsset {
                        bytes: OwnedBytes::new(bytes, &input, reel_core::budget::Domain::Archive)
                            .unwrap(),
                        media_type: None,
                    },
                )
                .unwrap();
            }
            Box::new(MemoryReader::new(io, wake, true, None))
        })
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
