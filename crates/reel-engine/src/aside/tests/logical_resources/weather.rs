//! A pure weather State rebuilds its native view outside the checkpoint graph.
use super::*;
use crate::aside::checkpoint::{CheckpointBinding, CheckpointLoad, CheckpointRecord};
use reel_ui::stage::NodeKind;

const CURRENT_RAIN: &str = r#"
class RainState {
    let near: int;
    let far: int;
    let seed: int;
    let mut intensity: float = 1000.0;
    let mut direction: float = 0.0;
    let mut speed: float = 1000.0;

    fn init(self, near: int, far: int, seed: int) {
        self.near = near;
        self.far = far;
        self.seed = seed;
    }
}
"#;

// The previous development implementation stored pure per-drop simulation data.
// These are its actual field names/types, including its mutable RNG seed.
const LEGACY_RAIN: &str = r#"
class RainState {
    let near: int;
    let far: int;
    let capacity: int;
    let particles: array = [];
    let order: array = [];
    let mut seed: int;
    let mut accumulator: float = 1.0;
    let mut alive: int = 0;
    let mut retired: int = 0;
    let mut warm: bool = true;
    let mut paused: bool = false;
    let mut debt_ticks: int = 0;
    let mut updating: bool = false;
    let mut failed: bool = false;

    fn init(self, near: int, far: int, seed: int) {
        self.near = near;
        self.far = far;
        self.capacity = 256;
        self.seed = seed;
        self.particles.append({x: 20.0, y: 40.0});
        self.order.append(0);
    }
}
"#;

fn fixture(version: i64, legacy: bool) -> String {
    let rain = if legacy { LEGACY_RAIN } else { CURRENT_RAIN };
    let normalize = if legacy {
        "let before = -1.0;"
    } else {
        "let before = w.rain.intensity;
         w.rain.intensity = w.properties.intensity;
         w.rain.direction = w.properties.direction;
         w.rain.speed = w.properties.speed;"
    };
    format!(
        r#"
use std::resume::{{state, root, flow, point}};
{rain}
class World {{
    let rain: RainState;
    let properties: table = {{intensity: 1500.0, direction: 20.0, speed: 500.0}};
    let mut visits: int = 0;
    let mut capture_allowed: bool = false;

    fn init(self) {{
        self.rain = model(RainState(500, 1500, 17));
    }}
}}
state(RainState, "umineko-ns.rain-state");
state(World, "weather.world");
root(main, "weather.game");

class Weather {{
    let node: Node;
    let sprites: ParticlesNode;
    let emissions: array<ParticleActivity> = [];
    let before: float;

    fn init(self, owner: Node, seed: int, before: float) {{
        self.before = before;
        self.node = stack(width: 1920, height: 1080);
        self.sprites = particles("rain.png", seed: seed, width: 1920, height: 0);
        self.node.add(self.sprites);
        owner.add(self.node);
    }}
    fn prepare(self) {{
        self.emissions.append(emit(self.sprites, burst: 0, rate: 2, lifetime: 3,
            size: 8, size_spread: 0, spread_x: 0, spread_y: 0,
            opacity_start: 1, opacity_end: 1, spin_spread: 0,
            prewarm: 3, owner: self.node));
    }}
}}
fn main(w: World = model(World())) {{
    reading(|| {{
        {normalize}
        let owner = stack(width: 1920, height: 1080);
        let weather = Weather(owner, w.rain.seed + {version} * 100, before);
        weather.prepare();
        let selection = completion(owner: owner);
        owner.add(button("probe", on_click: || {{
            w.capture_allowed = saves.can_capture();
        }}));
        owner.add(button("continue", on_click: || {{
            selection.resolve("done");
        }}));
        stage.replace(owner);
        run_flow(chapter, w, context: {{weather, selection}})
    }})
}}
fn chapter(w: World, context) {{
    flow("weather.chapter");
    let weather = context.weather;
    let alias = weather;
    let selection: Completion = context.selection;
    w.visits += 1;
    point("weather.wait");
    await selection;
    if weather != context.weather || alias != weather {{
        throw "weather context alias";
    }}
    return [w.visits, w.rain.seed, weather.sprites.seed,
        weather.emissions.len(), weather.before];
}}
"#
    )
}

fn fresh(code: &str, version: u64, encoded: bool) -> (Session, SessionVm) {
    let mut story = source::compile_story(code, "weather_checkpoint", version, "main").unwrap();
    if encoded {
        story.program = bc::VerifiedProgram::decode(
            &bc::encode(story.program.package(), Default::default()).unwrap(),
            Default::default(),
        )
        .unwrap();
        story.resume = story
            .program
            .verify_resume(
                story.resume.table().clone(),
                source::types(),
                Default::default(),
            )
            .unwrap();
    }
    let initializer = story.initializer;
    let session = Session::new(SessionId(704), Epoch(version)).unwrap();
    let mut vm = SessionVm::load_story(&session, story, VmLimits::default()).unwrap();
    vm.start(&session, initializer).unwrap();
    (session, vm)
}

fn settle(vm: &mut SessionVm, session: &mut Session) -> RunOutcome {
    for _ in 0..50_000 {
        match next(vm, session) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(session, ticket, "en", NativeBudget::RetryMinimum(64))
                    .unwrap();
            }
            outcome => return outcome,
        }
    }
    panic!("weather fixture did not settle");
}

fn click(vm: &mut SessionVm, session: &mut Session, label: &str) -> RunOutcome {
    let button = vm
        .stage()
        .nodes()
        .find(|node| {
            matches!(&node.kind,
            NodeKind::Button { label: Some(value), .. } if value == label)
        })
        .unwrap()
        .id;
    assert!(vm.click(session, button).unwrap());
    settle(vm, session)
}

fn checkpoint(legacy: bool, encoded: bool) -> Vec<u8> {
    let (mut session, mut vm) = fresh(&fixture(1, legacy), 1, encoded);
    assert!(matches!(
        settle(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    vm.discard_delivery(&mut session).unwrap();
    vm.start_root(&session, None).unwrap();
    assert!(matches!(
        settle(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(vm.stage().nodes().any(|node| matches!(&node.kind,
        NodeKind::Particles(value) if value.batches.len() == 1)));
    assert!(matches!(
        click(&mut vm, &mut session, "probe"),
        RunOutcome::Waiting(_)
    ));
    let world = vm.flow_root_state().unwrap().unwrap();
    assert_eq!(field(&vm, world, "capture_allowed").as_bool(), Some(true));

    let mut capture = vm.capture_checkpoint_begin(&session).unwrap();
    assert!((0..100_000).any(|_| {
        capture
            .step(&mut vm, &session, NativeBudget::RetryMinimum(1), 1)
            .unwrap()
    }));
    let captured = capture.finish(&mut vm).unwrap();
    assert!(
        captured
            .record()
            .bindings()
            .iter()
            .flatten()
            .any(|binding| matches!(
                binding,
                CheckpointBinding::CurrentContextMember { member, .. } if member == "weather"
            ))
    );
    let mut bytes = Vec::new();
    captured.record().write_to(&mut bytes).unwrap();
    bytes
}

fn restore(bytes: &[u8], encoded: bool) -> (Session, SessionVm) {
    let (mut session, mut vm) = fresh(&fixture(2, false), 2, encoded);
    let mut load = CheckpointLoad::new(CheckpointRecord::decode(bytes).unwrap(), &vm).unwrap();
    assert!((0..100_000).any(|_| {
        load.step(
            &mut vm,
            &mut session,
            "en",
            NativeBudget::RetryMinimum(1),
            1,
            SliceBudget {
                instructions: 1,
                ..Default::default()
            },
            || 0,
        )
        .unwrap()
    }));
    assert!(vm.stage().nodes().any(|node| matches!(&node.kind,
        NodeKind::Particles(value) if value.seed == 217 && value.batches.len() == 1)));
    assert!(matches!(
        click(&mut vm, &mut session, "probe"),
        RunOutcome::Waiting(_)
    ));
    let world = vm.flow_root_state().unwrap().unwrap();
    assert_eq!(field(&vm, world, "capture_allowed").as_bool(), Some(true));
    let rain = field(&vm, world, "rain");
    assert_eq!(vm.vm.heap().instance_field_count(rain).unwrap(), 6);
    assert_eq!(field(&vm, rain, "near").as_int(), Some(500));
    assert_eq!(field(&vm, rain, "far").as_int(), Some(1500));
    assert_eq!(field(&vm, rain, "intensity").as_float(), Some(1500.));
    assert_eq!(field(&vm, rain, "direction").as_float(), Some(20.));
    assert_eq!(field(&vm, rain, "speed").as_float(), Some(500.));
    (session, vm)
}

#[test]
fn native_weather_service_is_rebuilt_outside_the_logical_checkpoint_source_asb() {
    for encoded in [false, true] {
        for legacy in [false, true] {
            let bytes = checkpoint(legacy, encoded);
            let (mut session, mut vm) = restore(&bytes, encoded);
            let RunOutcome::Returned(delivery) = click(&mut vm, &mut session, "continue") else {
                panic!("restored weather wait did not resume");
            };
            let result = vm.vm.delivery_value(delivery).unwrap();
            let heap = vm.vm.heap();
            for (index, expected) in [1, 17, 217, 1].into_iter().enumerate() {
                assert_eq!(
                    heap.sequence_get(result, index as u32).unwrap().as_int(),
                    Some(expected)
                );
            }
            // Removed fields are skipped. Newly added profile fields use pure
            // defaults, then Root normalizes them from saved layer properties.
            assert_eq!(
                heap.sequence_get(result, 4).unwrap().as_float(),
                Some(if legacy { 1000. } else { 1500. })
            );
        }
    }
}
