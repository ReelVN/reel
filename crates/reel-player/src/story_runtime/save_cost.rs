//! Save and restore through storage, presented input and checkpoint scheduling.
use super::*;
use crate::saves::{DirectorySaves, RuntimeSaves, SaveService, SaveStorage, StorageError};
use reel_core::{
    budget::QueueLimits,
    identity::{FrameId, SurfaceEpoch},
    wake::WakeSignal,
};
use reel_engine::{
    Epoch, Session, SessionId,
    aside::{VmLimits, checkpoint::CheckpointRecord, data::DataDocument, saves::SaveSlot},
};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{
        BridgeLimits, NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome,
    },
    core::{
        PointerButton, PointerButtonEvent, PointerEvent, PointerId, PointerInfo, PointerState,
        PointerType, PointerUpdate, Widget, WidgetId,
    },
    dpi::{PhysicalPosition, PhysicalSize},
    stage::NodeKind,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct CountingStorage {
    directory: DirectorySaves,
    data_writes: AtomicUsize,
}
impl SaveStorage for CountingStorage {
    fn copy(&self, source: &str, destination: &str) -> Result<(), StorageError> {
        self.directory.copy(source, destination)
    }
    fn write(
        &self,
        slot: SaveSlot,
        checkpoint: &CheckpointRecord,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError> {
        self.directory.write(slot, checkpoint, thumbnail)
    }
    fn read(&self, slot: &str) -> Result<CheckpointRecord, StorageError> {
        self.directory.read(slot)
    }
    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.directory.thumbnail(slot)
    }
    fn delete(&self, slot: &str) -> Result<(), StorageError> {
        self.directory.delete(slot)
    }
    fn list(&self) -> Result<Vec<SaveSlot>, StorageError> {
        self.directory.list()
    }
    fn write_data(&self, key: &str, data: &DataDocument) -> Result<(), StorageError> {
        self.data_writes.fetch_add(1, Ordering::Relaxed);
        self.directory.write_data(key, data)
    }
    fn read_data(&self, key: &str) -> Result<Option<DataDocument>, StorageError> {
        self.directory.read_data(key)
    }
    fn delete_data(&self, key: &str) -> Result<(), StorageError> {
        self.directory.delete_data(key)
    }
}

pub(super) struct Screen {
    bridge: PresentationBridge,
    root: WidgetId,
    frame: u64,
}
impl Screen {
    pub(super) fn new(runtime: &StoryRuntime) -> Self {
        let widget = runtime.driver().widget().prepare();
        let root = widget.id();
        let tree = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(Default::default()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(800, 600),
                scale_factor: 1.,
                default_font: Some(reel_ui::peniko::Blob::new(Arc::new(
                    include_bytes!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests/fixtures/font-weight/400.ttf"
                    ))
                    .to_vec(),
                ))),
            },
        );
        Self {
            bridge: PresentationBridge::new(
                tree,
                SurfaceEpoch(1),
                BridgeLimits {
                    geometry: reel_ui::app::GeometryLimits { max_bytes: 1 << 20 },
                    max_candidates: 4,
                    max_bridge_bytes: 64 << 10,
                    max_snapshot_bytes: 8 << 20,
                },
            )
            .unwrap(),
            root,
            frame: 0,
        }
    }
    pub(super) fn present(&mut self, runtime: &mut StoryRuntime) -> bool {
        runtime
            .driver_mut()
            .unwrap()
            .sync(&mut self.bridge, self.root)
            .unwrap();
        self.frame += 1;
        let id = FrameId(self.frame);
        let Some((recording, receipt)) = runtime
            .driver()
            .record(&mut self.bridge, self.root, id)
            .unwrap()
        else {
            return false;
        };
        assert_eq!(
            self.bridge.resolve(PresentationNotice::new(
                recording.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(id)
            )),
            NoticeResult::Accepted
        );
        runtime
            .driver_mut()
            .unwrap()
            .presented(&self.bridge, &receipt)
            .unwrap();
        runtime.remember_dialogue(&receipt);
        runtime.wake_input();
        true
    }
    pub(super) fn click(&mut self, runtime: &mut StoryRuntime, x: f64) {
        let pointer = PointerInfo {
            pointer_id: Some(PointerId::PRIMARY),
            persistent_device_id: None,
            pointer_type: PointerType::Mouse,
        };
        let state = PointerState {
            position: PhysicalPosition::new(x, 20.),
            ..Default::default()
        };
        for event in [
            PointerEvent::Move(PointerUpdate {
                pointer,
                current: state.clone(),
                coalesced: vec![],
                predicted: vec![],
            }),
            PointerEvent::Down(PointerButtonEvent {
                pointer,
                state: state.clone(),
                button: Some(PointerButton::Primary),
            }),
            PointerEvent::Up(PointerButtonEvent {
                pointer,
                state,
                button: Some(PointerButton::Primary),
            }),
        ] {
            runtime
                .driver_mut()
                .unwrap()
                .handle_pointer(&mut self.bridge, event)
                .unwrap();
        }
        runtime.wake_input();
    }
}

fn drain(runtime: &mut StoryRuntime) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while runtime.needs_tick() {
        assert!(Instant::now() < deadline, "save/load did not settle");
        runtime.tick(SliceBudget::default(), || 0).unwrap();
        std::thread::yield_now();
    }
}
pub(super) fn has_text(runtime: &StoryRuntime, expected: &str) {
    assert!(
        runtime
            .driver()
            .adapter()
            .stage()
            .nodes()
            .any(|n| matches!(&n.kind, NodeKind::Text(s) if s.as_ref() == expected)),
        "expected {expected}"
    );
}

fn save_flow(rows: usize) {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(CountingStorage {
        directory: DirectorySaves::new(folder.path(), 256 << 20),
        data_writes: AtomicUsize::new(0),
    });
    let source = format!(
        r#"
        use std::resume::{{state,root,flow,point}};
        class World {{
            let mut items:array=[];
            let mut resumes:int=0;
            let mut clicks:int=0;
            let mut restored:bool=false;
            let mut done:bool=false;
            let mut bootstraps:int=0;
        }}
        state(World,"cost-world");root(main,"save-cost");
        fn story(data:World) {{
            flow("cost-story");
            point("complete");choose([{{key:"complete",label:"Complete"}}]);
            data.clicks+=1;data.done=true;
            if data.items.len() != {rows} {{ throw f"restored item count: {{data.items.len()}}"; }}
            if data.items[{last}].amount != {rows} {{ throw "restored inventory changed"; }}
            let history = game.history();
            if history.len() != {rows} {{ throw f"restored history count: {{history.len()}}"; }}
            await stage.presented();
            if data.resumes != 1 || data.clicks != 1 {{ throw "continuation repeated"; }}
        }}
        fn main(data:World=model(World())) {{
            game.configure(width: 800, height: 600, history_limit: {rows}, history_bytes: 8 * 1024 * 1024);
            if data.bootstraps==0 {{
                for i in 0..{rows} {{
                    data.items.append({{id: i, name: f"Inventory {{i}}: the observatory map and a brass key.", amount: i + 1}});
                    game.record(f"History {{i}}: We crossed the courtyard and watched the last light leave the windows.");
                }}
            }}
            data.restored=data.bootstraps!=0;data.bootstraps+=1;
            let choice=game.choice();
            stage.replace(stack(width: 800, height: 600) {{
                button("Save", width: 90, height: 40, on_click: || {{
                    if !saves.can_capture() {{ throw "save point unavailable"; }}
                    await persistent.write("proof", {{rows: {rows}}});
                    data.resumes += 1;
                    await saves.save("slot", title: "Cost fixture");
                }});
                button("Load", x: 100, width: 90, height: 40, on_click: || {{ await saves.load("slot"); throw "old load callback resumed"; }});
                button("Complete", x: 200, width: 90, height: 40, on_click: || {{ choice.select(choice.options[0].id); }});
                text(value: derive(|| f"resumes={{data.resumes}} restored={{data.restored}} clicks={{data.clicks}} done={{data.done}}"), y: 50);
                column(y: 100, gap: 4) {{ for i in 0..12 {{ text(value: derive(|| f"{{data.items[i].name}} x{{data.items[i].amount}}")); }} }};
            }});
            run_flow(story,data);
        }}
    "#,
        last = rows - 1
    );
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(91), Epoch(1)).unwrap(),
        &source,
        "save_cost",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap();
    let service = SaveService::new(
        storage.clone(),
        QueueLimits {
            max_requests: 1,
            max_bytes: 256 << 20,
        },
        WakeSignal::new(|| {}),
    );
    let mut runtime = StoryRuntime::new(driver).with_saves(RuntimeSaves::new(service, 256 << 20));
    drain(&mut runtime);
    let mut screen = Screen::new(&runtime);
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);

    screen.click(&mut runtime, 40.);
    drain(&mut runtime);
    has_text(&runtime, "resumes=1 restored=false clicks=0 done=false");
    assert_eq!(storage.data_writes.load(Ordering::Relaxed), 1);
    assert!(screen.present(&mut runtime));

    let old_identity = runtime.driver().ui().session().identity();
    screen.click(&mut runtime, 140.);
    let deadline = Instant::now() + Duration::from_secs(120);
    while runtime.driver().ui().session().identity() == old_identity {
        assert!(Instant::now() < deadline, "load did not switch sessions");
        runtime.tick(SliceBudget::default(), || 0).unwrap();
        std::thread::yield_now();
    }
    has_text(&runtime, "resumes=1 restored=true clicks=0 done=false");
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);
    has_text(&runtime, "resumes=1 restored=true clicks=0 done=false");
    assert_eq!(
        storage.data_writes.load(Ordering::Relaxed),
        1,
        "external write replayed"
    );
    assert!(screen.present(&mut runtime));
    screen.click(&mut runtime, 240.);
    drain(&mut runtime);
    has_text(&runtime, "resumes=1 restored=true clicks=1 done=true");
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);
    runtime.close().unwrap();
    drain(&mut runtime);
    assert!(runtime.close_complete());
    assert_eq!(storage.data_writes.load(Ordering::Relaxed), 1);
    storage.delete("slot").unwrap();
    storage.delete_data("proof").unwrap();
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

#[test]
fn save_flow_restores_input_wait_and_external_write_once() {
    for rows in [32, 10_000] {
        save_flow(rows);
    }
}

#[test]
fn capture_reuses_the_host_deadline_without_changing_single_slice_hosts() {
    use std::cell::Cell;

    const ROWS: usize = 4096;
    const HOST_SLICE_NS: u64 = 2_000_000;
    const CHECK_COST_NS: u64 = 100_000;
    let source = format!(
        r#"
        use std::resume::{{state,root,flow,point}};
        class World {{ let mut items:array=[]; }}
        state(World,"capture-world");root(main,"capture-schedule");
        fn story(data:World) {{
            flow("capture-story");
            point("hold");choose([{{key:"hold",label:"Hold"}}]);
        }}
        fn main(data:World=model(World())) {{
            game.configure(width:800,height:600);
            for i in 0..{ROWS} {{
                data.items.append({{id:i,name:f"Inventory {{i}}",amount:i+1}});
            }}
            stage.replace(stack(width:800,height:600) {{
                button("Save",width:90,height:40,on_click:|| {{
                    await saves.save("slot",title:"Capture scheduling");
                }});
            }});
            run_flow(story,data);
        }}
        "#
    );
    let mut results = Vec::new();
    for with_deadline in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
        let driver = AsideSessionUi::from_source(
            Session::new(SessionId(92), Epoch(1)).unwrap(),
            &source,
            "capture_schedule",
            1,
            "main",
            "en",
            VmLimits::default(),
        )
        .unwrap();
        let service = SaveService::new(
            storage.clone(),
            QueueLimits {
                max_requests: 1,
                max_bytes: 64 << 20,
            },
            WakeSignal::new(|| {}),
        );
        let mut runtime =
            StoryRuntime::new(driver).with_saves(RuntimeSaves::new(service, 64 << 20));
        drain(&mut runtime);
        let mut screen = Screen::new(&runtime);
        assert!(screen.present(&mut runtime));
        drain(&mut runtime);
        screen.click(&mut runtime, 40.);
        for _ in 0..1000 {
            if runtime.capturing() {
                break;
            }
            runtime.tick(SliceBudget::default(), || 0).unwrap();
        }
        assert!(
            runtime.capturing(),
            "the real save request must start capture"
        );

        // Charge deterministic time to each clock check. This models a bounded
        // host turn without relying on CPU speed or sleeping in the test.
        let now = Cell::new(0u64);
        let start = Instant::now();
        let mut turns = 0usize;
        let mut scheduled_wait_ns = 0u64;
        while runtime.capturing() {
            assert!(turns < 10000, "capture did not finish");
            turns += 1;
            runtime
                .tick(
                    SliceBudget {
                        deadline_ns: with_deadline.then(|| now.get() + HOST_SLICE_NS),
                        ..Default::default()
                    },
                    || {
                        let value = now.get();
                        now.set(value + CHECK_COST_NS);
                        value
                    },
                )
                .unwrap();
            if runtime.capturing() {
                let wake = runtime
                    .wake_deadline(reel_core::clock::MonoTime(now.get()))
                    .unwrap();
                let delay = wake.0.saturating_sub(now.get());
                scheduled_wait_ns += delay;
                now.set(now.get() + delay);
            }
        }
        let wall = start.elapsed();
        while runtime.needs_tick() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "save did not settle"
            );
            runtime.tick(SliceBudget::default(), || now.get()).unwrap();
            std::thread::yield_now();
        }
        let mut checkpoint = Vec::new();
        storage
            .read("slot")
            .unwrap()
            .write_to(&mut checkpoint)
            .unwrap();
        eprintln!(
            "capture_schedule,rows={ROWS},deadline={with_deadline},host_turns={turns},scheduled_wait_ns={scheduled_wait_ns},capture_cpu_wall_ns={},checkpoint_bytes={}",
            wall.as_nanos(),
            checkpoint.len()
        );
        results.push((turns, checkpoint));
        runtime.close().unwrap();
        while runtime.needs_tick() {
            runtime.tick(SliceBudget::default(), || now.get()).unwrap();
        }
        assert!(runtime.close_complete());
        storage.delete("slot").unwrap();
        assert!(folder.path().read_dir().unwrap().next().is_none());
    }
    assert!(results[0].0 > 20, "exercise a multi-slice persistent graph");
    assert!(
        results[1].0 * 4 < results[0].0,
        "a deadline host must use its remaining allowance instead of yielding after every 256 units"
    );
    assert_eq!(
        results[0].1, results[1].1,
        "scheduling must preserve the complete checkpoint"
    );
    eprintln!(
        "capture_schedule,single_slice_work_grant_upper={},deadline_work_unchanged=true",
        results[0].0 * 256
    );
}
