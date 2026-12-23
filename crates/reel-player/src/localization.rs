//! Catalog IO shares author assets; parsing uses the existing bounded resource worker.
use crate::assets::{AssetKind, Assets, LoadId, MaintenanceOwner};
use crate::worker::Worker;
use reel_core::{budget::OwnedBytes, identity::Priority, result::RejectCode};
use reel_engine::localization::{Catalog, CatalogLoader};
use std::{collections::BTreeMap, sync::Arc};

/// Validated canonical language tags mapped to logical catalog asset keys.
/// Sessions and their loaders share this immutable index across replacements.
pub type CatalogIndex = Arc<BTreeMap<String, String>>;

struct Parse {
    id: u64,
    locale: String,
    source: String,
    bytes: Arc<OwnedBytes>,
}
struct Parsed {
    id: u64,
    result: Result<Catalog, String>,
}
enum Pending {
    Reading {
        load: Option<LoadId>,
        locale: String,
        source: String,
    },
    Waiting(Parse),
    Parsing,
    Done(Result<Box<Catalog>, String>),
}
pub struct AssetCatalogLoader {
    assets: Assets,
    owner: MaintenanceOwner,
    catalogs: CatalogIndex,
    worker: Worker<Parse, Parsed>,
    pending: BTreeMap<u64, Pending>,
    events: Vec<Parsed>,
    next: u64,
}
impl AssetCatalogLoader {
    /// Create a standalone loader that advances IO and parsing once per batch.
    pub fn new(assets: Assets, catalogs: CatalogIndex) -> Self {
        Self::with_owner(assets, catalogs, MaintenanceOwner::Loader)
    }

    pub(crate) fn with_owner(
        assets: Assets,
        catalogs: CatalogIndex,
        owner: MaintenanceOwner,
    ) -> Self {
        let worker = Worker::new(
            assets.worker_limits(),
            assets.wake_signal(),
            |request: Parse, _| {
                let result = std::str::from_utf8(request.bytes.as_slice())
                    .map_err(|e| format!("{}: {e}", request.source))
                    .and_then(|text| Catalog::parse(&request.locale, &request.source, text.into()));
                Parsed {
                    id: request.id,
                    result,
                }
            },
            |event| event.result = Err("catalog load cancelled".into()),
        );
        Self {
            assets,
            owner,
            catalogs,
            worker,
            pending: BTreeMap::new(),
            events: Vec::new(),
            next: 0,
        }
    }
}
fn read(assets: &Assets, source: &str) -> Result<Option<LoadId>, String> {
    match assets.request(source, AssetKind::Bytes) {
        Ok(id) => Ok(Some(id)),
        Err(error) if error.code == RejectCode::Busy => Ok(None),
        Err(error) => Err(error.message),
    }
}

impl CatalogLoader for AssetCatalogLoader {
    fn resolve(&self, locale: &str) -> Option<&str> {
        self.catalogs.get(locale).map(String::as_str)
    }

    fn load(&mut self, locale: &str, source: &str) -> Result<u64, String> {
        self.next = self
            .next
            .checked_add(1)
            .ok_or("catalog request identity exhausted")?;
        self.pending.insert(
            self.next,
            Pending::Reading {
                load: read(&self.assets, source)?,
                locale: locale.into(),
                source: source.into(),
            },
        );
        Ok(self.next)
    }
    fn maintain(&mut self) {
        if self.owner == MaintenanceOwner::Loader {
            self.assets.maintain();
        }
        self.worker.poll(&mut self.events, 32);
        for event in self.events.drain(..) {
            if let Some(pending) = self.pending.get_mut(&event.id) {
                *pending = Pending::Done(event.result.map(Box::new));
            }
        }
        for (&id, pending) in &mut self.pending {
            if let Pending::Reading {
                load,
                locale,
                source,
            } = pending
            {
                let Some(load) = *load else {
                    match read(&self.assets, source) {
                        Ok(id) => *load = id,
                        Err(error) => *pending = Pending::Done(Err(error)),
                    }
                    continue;
                };
                *pending = match self.assets.take_bytes(load) {
                    Ok(Some((_, bytes))) => Pending::Waiting(Parse {
                        id,
                        locale: std::mem::take(locale),
                        source: std::mem::take(source),
                        bytes,
                    }),
                    Err(error) => Pending::Done(Err(error)),
                    Ok(None) => continue,
                };
            }
            if matches!(pending, Pending::Waiting(_)) {
                let Pending::Waiting(request) = std::mem::replace(pending, Pending::Parsing) else {
                    unreachable!()
                };
                let size = request.bytes.as_slice().len() as u64;
                if let Err(error) = self.worker.accept(id, request, size, Priority::Normal) {
                    // Busy is retried when a parser slot drains. A failed worker
                    // startup has no running producer to wake us for another try.
                    *pending = if error.reason.code == RejectCode::Busy {
                        Pending::Waiting(error.request)
                    } else {
                        Pending::Done(Err(error.reason.message))
                    };
                }
            }
        }
    }
    fn poll(&mut self, id: u64) -> Option<Result<Catalog, String>> {
        use std::collections::btree_map::Entry;
        let Entry::Occupied(entry) = self.pending.entry(id) else {
            return None;
        };
        if !matches!(entry.get(), Pending::Done(_)) {
            return None;
        }
        let Pending::Done(result) = entry.remove() else {
            unreachable!()
        };
        Some(result.map(|catalog| *catalog))
    }
    fn cancel(&mut self, id: u64) {
        match self.pending.remove(&id) {
            Some(Pending::Reading {
                load: Some(load), ..
            }) => self.assets.cancel(load),
            Some(Pending::Parsing) => self.worker.cancel(id),
            _ => {}
        }
    }
}
impl Drop for AssetCatalogLoader {
    fn drop(&mut self) {
        for pending in self.pending.values() {
            if let Pending::Reading {
                load: Some(load), ..
            } = pending
            {
                self.assets.cancel(*load);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CatalogIndex;
    use crate::{
        aside_session::{AsideSessionUi, StoryState},
        assets::{AssetOptions, Assets},
        story_runtime::StoryRuntime,
    };
    use reel_engine::{
        Epoch, Session, SessionId,
        aside::{SliceBudget, VmLimits},
    };
    use std::{fs, sync::Arc};

    #[test]
    fn indexed_archives_select_exact_and_base_catalogs_across_new_sessions() {
        let temporary = tempfile::tempdir().unwrap();
        let script = r#"
            fn greeting(){tr("source",{en:"Base English",["en-US"]:"US English",fr:"Français"})}
            fn common(){tr("common",{en:"Base fallback"})}
            fn main() {
                localization.set_locale("en");
                if greeting()!="Base English" {throw "initial indexed catalog";}
                game.start(next);
            }
            fn next() {
                localization.set_locale("en-US");
                if greeting()!="US English" {throw "exact indexed catalog";}
                if common()!="Base fallback" {throw "base indexed catalog";}
                localization.set_locale("fr");
                if greeting()!="Français" {throw "new session indexed catalog";}
                localization.set_locale("de");
                if greeting()!="source" {throw "missing catalog fallback";}
            }
        "#;
        let mut story =
            reel_engine::aside::source::compile_story(script, "indexed", 1, "main").unwrap();
        let archive = temporary.path().join("languages.rtp");
        let mut writer = reel_package::archive::ArchiveWriter::new(
            fs::File::create(&archive).unwrap(),
            reel_package::archive::ArchiveKind::Text,
        )
        .unwrap();
        let catalogs: CatalogIndex = Arc::new(
            story
                .catalogs
                .catalogs
                .keys()
                .map(|locale| (locale.clone(), format!("__reel/catalogs/{locale}.ftl")))
                .collect(),
        );
        for (locale, text) in &story.catalogs.catalogs {
            writer.add(&catalogs[locale], &mut text.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        story.catalogs = Default::default();
        let assets = Assets::packaged(
            AssetOptions::default(),
            [archive],
            crate::assets::ArchiveOverlay::None,
        )
        .unwrap();
        let driver = AsideSessionUi::from_compiled(
            Session::new(SessionId(73), Epoch(1)).unwrap(),
            story,
            "en",
            VmLimits::default(),
            assets,
            catalogs.clone(),
        )
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while runtime.driver().state() != StoryState::Finished || runtime.needs_tick() {
            assert!(
                std::time::Instant::now() < deadline,
                "indexed runtime stalled"
            );
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            assert!(
                matches!(
                    runtime.driver().state(),
                    StoryState::Running | StoryState::Finished
                ),
                "indexed runtime failed: {:?} {:?}",
                runtime.driver().state(),
                runtime.driver().fault().unwrap()
            );
            if runtime.driver().adapter().localization_pending() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        assert_eq!(runtime.driver().ui().session().identity().epoch, Epoch(2));
        assert!(Arc::ptr_eq(&catalogs, &runtime.driver().catalogs()));
        drop(runtime);
        temporary.close().unwrap();
    }

    #[test]
    fn fresh_session_reuses_source_catalogs_and_compiled_effects() {
        let script = r#"
            fn greeting(){tr("原文",{en:"Source English",fr:"Français"})}
            fn main(){
                localization.set_locale("en-US");
                if greeting()!="Source English" {throw "source base fallback";}
                game.start(next);
            }
            fn next(){
                localization.set_locale("fr");
                if greeting()!="Français" {throw "source index lost on restart";}
                localization.set_locale("de");
                if greeting()!="原文" {throw "original fallback";}
            }
        "#;
        let story =
            reel_engine::aside::source::compile_story(script, "source_languages", 1, "main")
                .unwrap();
        let initializer = story.initializer;
        let catalogs = story.catalogs.clone();
        let effects = story.effects.clone();
        let driver = AsideSessionUi::from_compiled(
            Session::new(SessionId(74), Epoch(1)).unwrap(),
            story,
            "zh-CN",
            VmLimits::default(),
            crate::assets::tests::cwd_assets(Default::default()),
            Default::default(),
        )
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        for step in 0..10_000 {
            assert!(step < 9_999, "source catalog runtime stalled");
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            assert!(
                matches!(
                    runtime.driver().state(),
                    StoryState::Running | StoryState::Finished
                ),
                "{:?}",
                runtime.driver().fault().unwrap()
            );
            if runtime.driver().state() == StoryState::Finished && !runtime.needs_tick() {
                break;
            }
        }
        assert_eq!(runtime.driver().ui().session().identity().epoch, Epoch(2));
        let next = runtime.driver();
        let products = next
            .adapter()
            .story_for_entry(initializer, next.entry_function());
        assert!(Arc::ptr_eq(&catalogs, &products.catalogs));
        assert!(Arc::ptr_eq(&effects, &products.effects));
    }

    #[test]
    fn source_locale_switch_updates_reactive_text() {
        use crate::session::tests::{mount, mouse};
        use reel_core::identity::{FrameId, SurfaceEpoch};
        use reel_ui::{
            bridge::{NoticeResult, PresentationNotice, PresentationOutcome},
            stage::NodeKind,
        };
        let script = r#"fn main(){
            localization.set_locale("en");
            let translated=derive(||tr("原文",{en:"English",fr:"Français"}));
            stage.replace(stack(width:640,height:420){
                text(translated,y:60);
                button("French",width:100,height:50,on_click:||localization.set_locale("fr"));
            });
        }"#;
        let driver = AsideSessionUi::from_source(
            Session::new(SessionId(75), Epoch(1)).unwrap(),
            script,
            "source_reactive_locale",
            1,
            "main",
            "zh-CN",
            VmLimits::default(),
        )
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        for _ in 0..1000 {
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            if !runtime.needs_tick() {
                break;
            }
        }
        assert!(
            runtime
                .driver()
                .adapter()
                .stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("English".into()))
        );
        let (mut bridge, root) = mount(runtime.driver().ui());
        let driver = runtime.driver_mut().unwrap();
        driver.sync(&mut bridge, root).unwrap();
        let (recording, stamp) = driver
            .record(&mut bridge, root, FrameId(1))
            .unwrap()
            .unwrap();
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                recording.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(FrameId(1))
            )),
            NoticeResult::Accepted
        );
        driver.presented(&bridge, &stamp).unwrap();
        for kind in ["move", "down", "up"] {
            driver
                .handle_pointer(&mut bridge, mouse(kind, (50., 30.)))
                .unwrap();
        }
        runtime.wake_input();
        for _ in 0..1000 {
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            if !runtime.needs_tick() {
                break;
            }
        }
        assert!(
            runtime
                .driver()
                .adapter()
                .stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("Français".into())),
            "locale {:?}, story {:?}",
            runtime.driver().adapter().locale(),
            runtime.driver().state()
        );
    }

    #[test]
    fn localization_resource_wait_wakes_runtime_and_then_becomes_idle() {
        let temporary = tempfile::tempdir().unwrap();
        let script = r#"
        fn phrase(){tr("雨停了。",{en:"The rain stopped."})}
        fn main() {
            localization.load("en", "en.ftl");localization.set_locale("en");
            if phrase()!="The rain stopped." {throw "external catalog";}
            let mut failed=false;
            try {localization.load("en","missing.ftl");}catch error{failed=true;}
            if !failed || phrase()!="The rain stopped." {throw "failed load changed catalog";}
        }"#;
        let mut story =
            reel_engine::aside::source::compile_story(script, "localized", 1, "main").unwrap();
        fs::write(
            temporary.path().join("en.ftl"),
            &story.catalogs.catalogs["en"],
        )
        .unwrap();
        story.catalogs = Default::default();
        let driver = AsideSessionUi::from_compiled(
            Session::new(SessionId(72), Epoch(1)).unwrap(),
            story,
            "zh-CN",
            VmLimits::default(),
            crate::assets::Assets::directory(
                AssetOptions::default(),
                reel_package::resource_target::ResourceTarget::default()
                    .directory(temporary.path().to_owned()),
            ),
            Default::default(),
        )
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut waited = false;
        while runtime.driver().state() != StoryState::Finished || runtime.needs_tick() {
            assert!(
                std::time::Instant::now() < deadline,
                "catalog runtime stalled"
            );
            assert!(matches!(
                runtime.driver().state(),
                StoryState::Running | StoryState::Finished
            ));
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            if runtime.driver().adapter().localization_pending() {
                waited = true;
                assert!(runtime.needs_tick());
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        assert!(waited);
        assert!(!runtime.needs_tick());
        drop(runtime);
        temporary.close().unwrap();
    }
}
