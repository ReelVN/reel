//! Measure position publication together with actual derived native reads.
#[path = "support/allocations.rs"]
mod allocations;

use allocations::drive;
use reel_engine::{
    Epoch, InputAction, Session, SessionId,
    aside::{self, NativeBudget, SessionVm, VmLimits},
    audio::{AudioGroup, AudioRequest},
    media::{MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaPlayback, MediaRetirement},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

struct Host(Rc<Cell<f64>>);
impl MediaBackend for Host {
    fn play_audio(&mut self, _: AudioRequest, _: bool) -> Result<MediaId, String> {
        Ok(MediaId(1))
    }
    fn commit_audio(&mut self, _: MediaId) {}
    fn snapshot(&self, _: MediaId) -> Result<MediaPlayback, String> {
        Err("not used".into())
    }
    fn position(&self, _: MediaId) -> Option<Duration> {
        Some(Duration::from_secs_f64(self.0.get()))
    }
    fn command(&mut self, _: MediaId, command: MediaCommand) -> Result<(), String> {
        if let MediaCommand::Seek(value) = command {
            self.0.set(value.as_secs_f64());
        }
        Ok(())
    }
    fn group_volume(&mut self, _: Option<AudioGroup>, _: f64, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion> {
        Some(MediaCompletion::new(reason.into(), self.position(id)?))
    }
    fn maintain(&mut self, _: Duration) {}
    fn take_result(&mut self, _: MediaId) -> Option<MediaCompletion> {
        None
    }
    fn poll_after(&self) -> Option<Duration> {
        Some(Duration::from_millis(10))
    }
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
    fn close(&mut self) {}
    fn poll_cleanup(&mut self) -> Result<bool, String> {
        Ok(true)
    }
}

fn initially_paused_activities_have_no_per_sample_allocation() {
    let source = r#"fn opening() {
        let node=stack();stage.replace(node);
        tween(node,x:100,duration:1).run(paused:true);
        clock(interval:0.01,paused:true);
        narrator("paused");
    }"#;
    let mut session = Session::new(SessionId(2), Epoch(1)).unwrap();
    let story = aside::source::compile_story(source, "paused_cost", 1, "opening").unwrap();
    let mut vm = SessionVm::load(&session, story.program, VmLimits::default()).unwrap();
    for entry in [story.initializer, story.entry] {
        vm.start(&session, entry).unwrap();
        drive(&mut vm, &mut session, NativeBudget::Exact(1024));
    }
    let before = vm.vm().heap().stats().chunk_allocations;
    let region = Region::new(GLOBAL);
    for i in 1..=120 {
        assert!(!vm.advance_time(&session, i as f64, 1024).unwrap().pending);
    }
    let measured = region.change();
    let chunks = vm.vm().heap().stats().chunk_allocations - before;
    eprintln!(
        "paused samples=120; allocations={}; reallocations={}; VM new_chunks={chunks}",
        measured.allocations, measured.reallocations
    );
    assert_eq!(
        (measured.allocations, measured.reallocations, chunks),
        (0, 0, 0)
    );
    assert!(!vm.activities_need_time());
    assert_eq!(vm.activities_poll_after(), None);
}

#[derive(Debug, PartialEq, Eq)]
struct ObserverCost {
    allocations: usize,
    reallocations: usize,
    bytes_allocated: usize,
    vm_chunks: u64,
}

fn measure_observers(consumers: usize, kind: &str, read: &str, expected: f64) -> ObserverCost {
    let source = format!(
        r#"fn opening() {{
            let media=audio.play("measure");
            let timer=clock(interval:0.000001);
            let root=stack();
            for i in 0..{consumers} {{
                root.add(stack(width:1,height:1,x:derive(||{read})));
            }}
            stage.replace(root); narrator("measure");
        }}"#
    );
    let position = Rc::new(Cell::new(0.));
    let mut session = Session::new(SessionId(1), Epoch(1)).unwrap();
    let story = aside::source::compile_story(&source, "media_allocations", 1, "opening").unwrap();
    let mut vm = SessionVm::load(&session, story.program, VmLimits::default()).unwrap();
    vm.set_media(Box::new(Host(position.clone()))).unwrap();
    for entry in [story.initializer, story.entry] {
        vm.start(&session, entry).unwrap();
        drive(&mut vm, &mut session, NativeBudget::Exact(1024));
    }
    for tick in 1..=16 {
        sample(&mut vm, &mut session, &position, tick);
    }
    let heap = vm.vm().heap().stats();
    let region = Region::new(GLOBAL);
    let started = Instant::now();
    let mut sample_allocations = 0;
    let mut sample_reallocations = 0;
    for tick in 17..=136 {
        let (allocations, reallocations) = sample(&mut vm, &mut session, &position, tick);
        sample_allocations += allocations;
        sample_reallocations += reallocations;
    }
    let elapsed = started.elapsed();
    let measured = region.change();
    let chunks = vm.vm().heap().stats().chunk_allocations - heap.chunk_allocations;

    let stage = vm.stage();
    let observers = &stage.node(stage.root().unwrap()).unwrap().children;
    assert_eq!(observers.len(), consumers, "{kind} observer count");
    for id in observers {
        let node = stage.node(*id).unwrap();
        assert_eq!(node.props.width, Some(1.));
        assert!(
            (node.props.x - expected).abs() < 1e-10,
            "{kind} observer {id:?} reported {}, expected {expected}",
            node.props.x
        );
    }
    assert_eq!(
        (sample_allocations, sample_reallocations),
        (0, 0),
        "position/time publication allocated"
    );
    eprintln!(
        "source={kind}; consumers={consumers}; samples=120; elapsed={elapsed:?}; publication allocations={sample_allocations}/{sample_reallocations}; observers allocations={}; reallocations={}; bytes={}; VM new_chunks={chunks}",
        measured.allocations, measured.reallocations, measured.bytes_allocated
    );
    ObserverCost {
        allocations: measured.allocations,
        reallocations: measured.reallocations,
        bytes_allocated: measured.bytes_allocated,
        vm_chunks: chunks,
    }
}

#[test]
fn media_position_sampling_and_observer_cost() {
    // One test owns the process-wide allocator while all scenarios are measured.
    initially_paused_activities_have_no_per_sample_allocation();
    let seconds = 136_f64 / 60.;
    let clock_time = (seconds / 0.000001).floor() * 0.000001;
    let media_time = Duration::from_secs_f64(seconds).as_secs_f64();
    for consumers in [0, 1, 64] {
        let clock = measure_observers(consumers, "clock", "timer.elapsed", clock_time);
        let media = measure_observers(consumers, "media", "media.position()", media_time);
        assert_eq!(
            media, clock,
            "media reads added allocations with {consumers} observers"
        );
    }
    for pending in [0, 64, 1024] {
        let source = format!(
            r#"fn opening() {{
            let media=audio.play("measure");
            for i in 0..{pending} {{media.at(100000);}}
            narrator("ready");
            for i in 0..60 {{media.seek(1);media.seek(0);}}
            narrator("done");
        }}"#
        );
        let position = Rc::new(Cell::new(0.));
        let mut session = Session::new(SessionId(1), Epoch(1)).unwrap();
        let story = aside::source::compile_story(&source, "media_seek", 1, "opening").unwrap();
        let mut vm = SessionVm::load(&session, story.program, VmLimits::default()).unwrap();
        vm.set_media(Box::new(Host(position))).unwrap();
        for entry in [story.initializer, story.entry] {
            vm.start(&session, entry).unwrap();
            drive(&mut vm, &mut session, NativeBudget::Exact(1024));
        }
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        let region = Region::new(GLOBAL);
        let started = Instant::now();
        drive(&mut vm, &mut session, NativeBudget::Exact(1024));
        let elapsed = started.elapsed();
        let measured = region.change();
        eprintln!(
            "seek pending_cues={pending}; calls=120; elapsed={elapsed:?}; allocations={}; reallocations={}",
            measured.allocations, measured.reallocations
        );
        assert!(
            matches!(session.view().interaction,Some(reel_engine::InteractionView::Dialogue(d)) if d.text()=="done")
        );
    }
}
fn sample(
    vm: &mut SessionVm,
    session: &mut Session,
    position: &Cell<f64>,
    tick: u32,
) -> (usize, usize) {
    let time = f64::from(tick) / 60.;
    position.set(time);
    let region = Region::new(GLOBAL);
    vm.maintain_media().unwrap();
    vm.advance_time(session, time, 1024).unwrap();
    let publish = region.change();
    drive(vm, session, NativeBudget::Exact(1024));
    (publish.allocations, publish.reallocations)
}
