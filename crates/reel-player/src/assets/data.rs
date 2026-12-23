//! Raw script data shares the image/media asset service and its IO budget.
use super::{AssetKind, Assets, Load, LoadId, MaintenanceOwner, Phase};
use reel_core::identity::{AssetKey, AssetSource, ContentVersion};
use reel_engine::assets::{AssetData, AssetLoader};
use std::collections::BTreeSet;

/// A session owns only the reads it accepted on the shared asset service.
pub struct AssetDataLoader {
    assets: Assets,
    owner: MaintenanceOwner,
    pending: BTreeSet<LoadId>,
}
impl AssetDataLoader {
    /// Create a standalone loader that advances the service in [`AssetLoader::maintain`].
    pub fn new(assets: Assets) -> Self {
        Self::with_owner(assets, MaintenanceOwner::Loader)
    }
    pub(crate) fn with_owner(assets: Assets, owner: MaintenanceOwner) -> Self {
        Self {
            assets,
            owner,
            pending: BTreeSet::new(),
        }
    }
}
impl AssetLoader for AssetDataLoader {
    fn needs_poll(&self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        let service = self.assets.0.borrow();
        // Both schedulers can ask before the next service turn. Collection
        // acknowledges the shared wake, then only our own results stay runnable.
        if service.adapters.is_none() || service.wake.is_pending() {
            return true;
        }
        self.pending.iter().any(|id| match service.loads[id].phase {
            Phase::Lookup => self.owner == MaintenanceOwner::Loader,
            Phase::WaitingForInput(len) => {
                service.storage.input.available_bytes() >= u64::from(len)
            }
            Phase::Bytes(_) | Phase::Done(Err(_)) => true,
            _ => false,
        })
    }
    fn maintain(&mut self) {
        if self.owner == MaintenanceOwner::Loader {
            self.assets.maintain();
        }
    }
    fn admission_revision(&self) -> u64 {
        self.assets.0.borrow().retired()
    }
    fn read(&mut self, path: &str, version: Option<ContentVersion>) -> Result<Option<u64>, String> {
        let source = AssetSource {
            key: AssetKey(path.into()),
            version,
        };
        match self.assets.enqueue(Load::new(source, AssetKind::Bytes)) {
            Ok(load) => {
                self.pending.insert(load);
                Ok(Some(load.0))
            }
            Err(error) if error.code == reel_core::result::RejectCode::Busy => Ok(None),
            Err(error) => Err(error.message),
        }
    }
    fn poll(&mut self, id: u64) -> Option<Result<AssetData, String>> {
        let load = *self.pending.get(&LoadId(id))?;
        match self.assets.take_bytes(load) {
            Ok(None) => None,
            result => {
                self.pending.remove(&load);
                Some(result.map(|value| {
                    let (version, bytes) = value.expect("completed asset bytes");
                    AssetData {
                        version: version.version,
                        bytes,
                    }
                }))
            }
        }
    }
    fn cancel(&mut self, id: u64) {
        let load = LoadId(id);
        if self.pending.remove(&load) {
            self.assets.cancel(load);
        }
    }
}
impl Drop for AssetDataLoader {
    fn drop(&mut self) {
        for load in std::mem::take(&mut self.pending) {
            self.assets.cancel(load);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        aside_session::AsideSessionUi, assets::AssetOptions, player::session::PlayerSession,
        story_runtime::StoryRuntime,
    };
    use reel_core::{
        budget::{BudgetCategory, BudgetPool, OwnedBytes, QueueLimits},
        identity::ResourceVersion,
        test_support::{MemoryAsset, MemoryAssetIo},
    };
    use reel_engine::{
        Epoch, Session, SessionId,
        aside::{SliceBudget, VmLimits},
    };
    use reel_package::archive::{ArchiveKind, ArchiveWriter};
    use std::{
        cell::RefCell,
        fs::File,
        rc::Rc,
        time::{Duration, Instant},
    };

    fn poll(loader: &mut AssetDataLoader, id: u64) -> Result<AssetData, String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            loader.maintain();
            if let Some(result) = loader.poll(id) {
                return result;
            }
            assert!(Instant::now() < deadline, "asset data worker stalled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn raw_data_uses_loose_and_packaged_io_with_version_and_budget_ownership() {
        let bytes: Vec<u8> = (0..8193).map(|i| (i % 256) as u8).collect();
        for packaged in [false, true] {
            let fixture = tempfile::tempdir().unwrap();
            let root = fixture.path();
            std::fs::create_dir(root.join("data")).unwrap();
            std::fs::write(root.join("data/sample.bin"), &bytes).unwrap();
            let options = AssetOptions {
                input_bytes: 16 << 10,
                ..Default::default()
            };
            let assets = if packaged {
                let path = root.join("resources.rpk");
                let mut writer =
                    ArchiveWriter::new(File::create(&path).unwrap(), ArchiveKind::Resources)
                        .unwrap();
                writer
                    .add("data/sample.bin", &mut bytes.as_slice())
                    .unwrap();
                writer.finish().unwrap();
                Assets::packaged(options, [path], crate::assets::ArchiveOverlay::None).unwrap()
            } else {
                Assets::directory(
                    options,
                    reel_package::resource_target::ResourceTarget::default()
                        .directory(root.to_owned()),
                )
            };
            let mut loader = AssetDataLoader::new(assets.clone());
            let request = loader.read("data/sample.bin", None).unwrap().unwrap();
            let result = poll(&mut loader, request).unwrap();
            assert_eq!(result.bytes.as_slice(), bytes);
            assert_eq!(
                assets.0.borrow().storage.input.usage().bytes,
                bytes.len() as u64
            );
            let version = result.version;
            drop(result);
            assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
            let pinned = loader
                .read("data/sample.bin", Some(version))
                .unwrap()
                .unwrap();
            assert_eq!(poll(&mut loader, pinned).unwrap().bytes.as_slice(), bytes);
            let wrong = loader
                .read("data/sample.bin", Some(ContentVersion([7; 32])))
                .unwrap()
                .unwrap();
            assert!(poll(&mut loader, wrong).is_err());
            let missing = loader.read("missing.bin", None).unwrap().unwrap();
            assert!(poll(&mut loader, missing).is_err());
            let cancelled = loader.read("data/sample.bin", None).unwrap().unwrap();
            loader.maintain();
            loader.cancel(cancelled);
            assert!(loader.poll(cancelled).is_none());
            let deadline = Instant::now() + Duration::from_secs(10);
            while assets.pending_io() {
                assets.maintain();
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
            let limited = Assets::directory(
                AssetOptions {
                    input_bytes: 1024,
                    ..Default::default()
                },
                reel_package::resource_target::ResourceTarget::default().directory(root.to_owned()),
            );
            let mut limited_loader = AssetDataLoader::new(limited.clone());
            let over_budget = limited_loader
                .read("data/sample.bin", None)
                .unwrap()
                .unwrap();
            let error = poll(&mut limited_loader, over_budget).err().unwrap();
            assert!(
                error.contains("ordinary input capacity is 768")
                    && error.contains("256 reserved for streaming"),
                "{error}"
            );
            assert_eq!(limited.0.borrow().storage.input.usage().bytes, 0);
        }
    }

    fn controlled_assets() -> (Assets, Rc<RefCell<MemoryAssetIo>>) {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 1 << 20,
        };
        let storage = BudgetPool::new(BudgetCategory::CpuInput, limits);
        let mut host = None;
        let assets = crate::assets::tests::with_reader(AssetOptions::default(), |wake| {
            let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey("data/sample.bin".into()),
                    version: ContentVersion([1; 32]),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(vec![7; 8193], storage.reserve(8193).unwrap()).unwrap(),
                    media_type: None,
                },
            )
            .unwrap();
            let io = Rc::new(RefCell::new(io));
            host = Some(io.clone());
            Box::new(crate::images::tests::ControlledIo(io))
        });
        (assets, host.unwrap())
    }

    #[test]
    fn unclaimed_results_only_wake_their_loader_across_vm_slices() {
        let (assets, host) = controlled_assets();
        let mut batch = AssetDataLoader::new(assets.clone());
        let mut other = AssetDataLoader::new(assets.clone());
        let settled = crate::images::Images::new(assets.clone());
        let requests: Vec<_> = (0..65)
            .map(|_| batch.read("missing.bin", None).unwrap().unwrap())
            .collect();
        assert!(batch.needs_poll());
        batch.maintain();
        assert!(!batch.needs_poll(), "a full IO queue waits for capacity");
        for _ in &requests {
            assert!(host.borrow_mut().complete_next_read());
            assets.maintain();
        }

        let blocked = other.read("data/sample.bin", None).unwrap().unwrap();
        other.maintain();
        assert!(!other.needs_poll());
        assert!(batch.needs_poll());
        batch.maintain();
        for &request in &requests[..64] {
            assert!(batch.poll(request).unwrap().is_err());
        }
        other.maintain();
        assert!(batch.needs_poll(), "last result still belongs to the batch");
        assert!(!settled.has_result_pending());
        assert!(!other.needs_poll());
        batch.maintain();
        assert!(batch.poll(requests[64]).unwrap().is_err());
        assert!(!batch.needs_poll());
        assets.close();
        assert!(other.needs_poll());
        assert!(other.poll(blocked).unwrap().is_err());
    }

    fn story_with_assets(assets: Assets, source: &str) -> AsideSessionUi {
        AsideSessionUi::from_compiled(
            Session::new(SessionId(74), Epoch(1)).unwrap(),
            reel_engine::aside::source::compile_story(source, "asset_reads", 1, "main").unwrap(),
            "en",
            VmLimits::default(),
            assets,
            Default::default(),
        )
        .unwrap()
    }

    #[test]
    fn a_blocked_read_resumes_when_the_vm_releases_its_first_input() {
        let (assets, host) = controlled_assets();
        let input = assets.0.borrow().storage.input.clone();
        let _pressure = input.reserve(input.available_bytes() - 8193).unwrap();
        let mut driver = story_with_assets(
            assets,
            r#"fn main() {
                let first = assets.read("data/sample.bin");
                let second = assets.read("data/sample.bin");
                let data = await second;
                let previous = await first;
                if data.len() != 8193 || previous.len() != 8193 { throw "short read"; }
                stage.replace(text("loaded"));
                narrator("ready");
            }"#,
        );
        // A replacement session has no stage to pump image work until it loads.
        driver.await_initial_stage();
        let (mut bridge, root) = driver.detached_presentation().unwrap();
        let mut session = PlayerSession::aside(StoryRuntime::new(driver, None));
        for _ in 0..1000 {
            let story = session.story_mut().unwrap();
            if host.borrow_mut().complete_next_read() {
                story.wake_input();
            }
            if !story.needs_tick() || story.driver().adapter().stage().root().is_some() {
                break;
            }
            story.tick(SliceBudget::default(), || 0).unwrap();
            session.sync(&mut bridge, root).unwrap();
        }
        let story = session.story_mut().unwrap();
        assert_eq!(input.available_bytes(), 8193);
        assert!(!story.driver().adapter().asset_reads_pending());
        assert!(story.driver().adapter().stage().root().is_some());
    }

    #[test]
    fn asset_worker_wake_resumes_maintenance_beside_waiting_dialogue() {
        use std::sync::{Arc, mpsc};
        let (assets, host) = controlled_assets();
        let source = r#"fn main() {
            stage.replace(text("waiting"));
            let request = assets.read("data/sample.bin");
            spawn(|| {
                let data = await request;
                if data.len() != 8193 || data[8192] != 7 { throw "asset bytes"; }
                stage.replace(text("loaded"));
            });
            narrator("waiting for input");
        }"#;
        let mut driver = story_with_assets(assets.clone(), source);
        let (send, receive) = mpsc::channel();
        driver.set_resource_waker(Arc::new(move || {
            let _ = send.send(());
        }));
        let (mut bridge, root) = driver.detached_presentation().unwrap();
        let mut session = PlayerSession::aside(StoryRuntime::new(driver, None));
        let clock = std::cell::Cell::new(0u64);
        let settle = |story: &mut StoryRuntime| {
            for _ in 0..10000 {
                if !story.needs_tick() {
                    return;
                }
                clock.set(clock.get() + 1_000_000_000);
                story.tick(SliceBudget::default(), || clock.get()).unwrap();
            }
            panic!("asset IO must sleep without a polling timer");
        };
        // A different consumer can leave a completed byte request in the same service.
        let unrelated = assets.request("missing.bin", AssetKind::Bytes).unwrap();
        assets.maintain();
        assert!(host.borrow_mut().complete_next_read());
        receive.recv_timeout(Duration::from_secs(1)).unwrap();
        assets.maintain();
        let story = session.story_mut().unwrap();
        settle(story);
        let initial_stage = story.driver().adapter().stage().root();
        assert!(initial_stage.is_some());
        assert!(story.driver().ui().session().view().interaction.is_some());
        assert!(story.driver().adapter().asset_reads_pending());
        for response in 0..2 {
            session.sync(&mut bridge, root).unwrap();
            let story = session.story_mut().unwrap();
            assert!(
                !story.needs_tick(),
                "projection sync must not wake blocked IO"
            );
            assert!(host.borrow_mut().complete_next_read(), "describe then read");
            receive.recv_timeout(Duration::from_secs(1)).unwrap();
            if response == 1 {
                // Another consumer can drain the worker before the story polls.
                assets.maintain();
            }
            assert!(
                story.needs_tick(),
                "resource completion wakes beside dialogue"
            );
            settle(story);
        }
        let story = session.story_mut().unwrap();
        assert!(!story.driver().adapter().asset_reads_pending());
        assert!(assets.take_bytes(unrelated).is_err());
        assert_ne!(
            story.driver().adapter().stage().root(),
            initial_stage,
            "asset waiter resumed"
        );
        assert!(story.driver().ui().session().view().interaction.is_some());
    }
}
