use super::*;
use crate::{audio::*, media::*, video::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
struct Entry {
    audio: Option<AudioRequest>,
    video: Option<VideoRequest>,
    volume: f64,
    queued: Vec<String>,
    position: Duration,
    paused: bool,
    result: Option<MediaResult>,
    retired: bool,
    started: bool,
    held: bool,
    duck: f64,
}
#[derive(Clone, Default)]
pub(super) struct Host(Rc<RefCell<Vec<Entry>>>, Rc<Cell<Option<usize>>>);
impl Host {
    pub(super) fn set(&self, index: usize, seconds: f64, result: Option<MediaResult>) {
        let mut entries = self.0.borrow_mut();
        entries[index].position = Duration::from_secs_f64(seconds);
        entries[index].result = result;
    }
    pub(super) fn start(&self, index: usize) {
        self.0.borrow_mut()[index].started = true;
    }
    fn push(&self, value: Entry) -> MediaId {
        let mut entries = self.0.borrow_mut();
        entries.push(value);
        MediaId(entries.len() as u64)
    }
}
impl MediaBackend for Host {
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        if self.0.borrow().iter().filter(|e| !e.retired).count() >= 64 {
            return Err("playback limit".into());
        }
        Ok(self.push(Entry {
            position: request.start_position,
            volume: request.volume,
            audio: Some(request),
            video: None,
            queued: Vec::new(),
            held: false,
            retired: false,
            paused,
            duck: 1.,
            result: None,
            started: false,
        }))
    }
    fn commit_audio(&mut self, _: MediaId) {}
    fn check_audio_queue(&self, queued: usize) -> Result<(), String> {
        if queued >= 1 {
            return Err("audio segment capacity exhausted".into());
        }
        Ok(())
    }
    fn queue_audio(&mut self, id: MediaId, item: AudioQueueItem) -> Result<(), String> {
        let mut entries = self.0.borrow_mut();
        let queue = &mut entries[id.0 as usize - 1].queued;
        self.check_audio_queue(queue.len())?;
        queue.push(item.source);
        Ok(())
    }
    fn play_video(&mut self, request: VideoRequest, paused: bool) -> Result<MediaId, String> {
        Ok(self.push(Entry {
            position: request.start_position,
            volume: request.volume,
            audio: None,
            video: Some(request),
            queued: Vec::new(),
            held: false,
            retired: false,
            paused,
            duck: 1.,
            result: None,
            started: false,
        }))
    }
    fn hold_video(&mut self, id: MediaId, held: bool) {
        self.0.borrow_mut()[id.0 as usize - 1].held = held;
    }
    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        Ok(self.0.borrow()[id.0 as usize - 1].started)
    }
    fn position(&self, id: MediaId) -> Option<Duration> {
        Some(self.0.borrow()[id.0 as usize - 1].position)
    }
    fn playhead(&self, id: MediaId) -> Option<(&str, Duration, u64)> {
        Some(("tone", self.position(id)?, 0))
    }
    fn same_music(&self, playing: MediaId, held: MediaId) -> bool {
        let entries = self.0.borrow();
        let a = &entries[playing.0 as usize - 1];
        let b = &entries[held.0 as usize - 1];
        a.duck == b.duck && a.audio.as_ref().unwrap().source == b.audio.as_ref().unwrap().source
    }
    fn duck_audio(&mut self, id: MediaId, gain: f64, _: Duration) -> Result<(), String> {
        self.0.borrow_mut()[id.0 as usize - 1].duck = gain;
        Ok(())
    }
    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        let mut entries = self.0.borrow_mut();
        let Entry {
            paused,
            position,
            volume,
            result,
            ..
        } = &mut entries[id.0 as usize - 1];
        match command {
            MediaCommand::Seek(target) => *position = target,
            MediaCommand::Pause => *paused = true,
            MediaCommand::Resume => *paused = false,
            MediaCommand::Volume { value, .. } => *volume = value,
            MediaCommand::Stop | MediaCommand::FadeOut(_) => *result = Some(MediaResult::Stopped),
            _ => return Err("unsupported fixture command".into()),
        }
        Ok(())
    }
    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion> {
        let pos = self.position(id).unwrap().as_secs_f64();
        self.set(id.0 as usize - 1, pos, Some(reason.into()));
        self.take_result(id)
    }
    fn group_volume(&mut self, _: Option<AudioGroup>, _: f64, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn maintain(&mut self, _: Duration) {
        if let Some(index) = self.1.take()
            && self
                .0
                .borrow()
                .get(index)
                .is_some_and(|e| e.audio.is_some() && e.result.is_none() && !e.paused)
        {
            self.start(index);
        }
    }
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let mut entries = self.0.borrow_mut();
        let e = &mut entries[id.0 as usize - 1];
        let result = e.result.clone()?;
        assert!(!e.retired);
        e.retired = true;
        Some(MediaCompletion::new(result, e.position))
    }
    fn poll_after(&self) -> Option<Duration> {
        None
    }
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
    fn close(&mut self) {}
    fn poll_cleanup(&mut self) -> Result<bool, String> {
        Ok(true)
    }
}

#[test]
fn replay_restores_latched_start_and_position_after_a_seek_back() {
    let mut vm = models::prepared(r#"
        fn opening() { story.play("listen", null); }
        fn listen(s) {
            let p = audio.play("tone", looping: true);
            let start = p.started();
            let hit = p.at(0.5);
            if !(await start) || !(await hit) { throw "missed"; }
            p.pause();
            p.seek(0);
            narrator("save");
            if await start && await hit && await p.started() { narrator("resumed"); }
        }
    "#);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    host.start(0);
    host.set(0, 1., None);
    flush(&mut vm, &mut devices, 1.);
    dialogue(&vm.reading, "save");
    let save = vm.story_save(&devices).unwrap();
    vm.begin_jump(&mut devices, save).unwrap();
    assert!(vm.advance_jump(&mut devices, "en", SliceBudget::default(), || 0).unwrap());
    vm.commit_jump(&mut devices).unwrap();
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 1.);
    dialogue(&vm.reading, "resumed");
}

#[test]
fn replay_releases_stopped_loops_and_only_cues_the_surviving_track() {
    let mut vm = models::prepared(r#"
        fn opening() { story.play("listen", null); }
        fn listen(s) {
            for i in 0..65 {
                let previous = audio.play("tone", looping: true);
                previous.stop();
            }
            narrator("line");
            audio.play("tone", group: "music", looping: true);
            audio.play("tone");
            narrator("save");
        }
    "#);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "save");
    host.set(65, 4., None);
    host.set(66, 0.1, Some(MediaResult::Completed));
    flush(&mut vm, &mut devices, 0.);
    let save = vm.story_save(&devices).unwrap();
    vm.begin_jump(&mut devices, save).unwrap();
    assert!((0..8).any(|_| vm.advance_jump(&mut devices, "en", SliceBudget::default(), || 0).unwrap()));
    vm.commit_jump(&mut devices).unwrap();
    let entries = host.0.borrow();
    let held = &entries[67..];
    assert_eq!(held.len(), 2);
    assert_eq!(held[0].position, Duration::from_secs(4));
    assert!(held[0].result.is_none() && held[1].result.is_some());
}

#[test]
fn ducking_tracks_each_pair_across_continuous_music_handoff() {
    let mut vm = models::prepared(r#"
        fn opening() { story.play("listen", null); }
        fn listen(s) {
            let music = audio.play("tone", group: "music", looping: true, continuous: "bg");
            let effect = audio.play("tone");
            let a = audio.play("tone", group: "voice");
            let b = audio.play("tone", group: "voice");
            audio.duck(music, by: a, gain: 0.6);
            audio.duck(effect, by: a, gain: 0.25);
            audio.duck(music, by: a, gain: 0.5);
            audio.duck(music, by: b, gain: 0.5);
            narrator("playing");
        }
    "#);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    let gain = |n: usize| host.0.borrow()[n].duck;
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "playing");
    assert_eq!((gain(0), gain(1)), (0.25, 0.25));
    let save = vm.story_save(&devices).unwrap();
    vm.begin_jump(&mut devices, save).unwrap();
    assert!(vm.advance_jump(&mut devices, "en", SliceBudget::default(), || 0).unwrap());
    assert_eq!((gain(4), gain(5)), (0.25, 0.25));
    vm.commit_jump(&mut devices).unwrap();
    host.set(6, 1., Some(MediaResult::Completed));
    flush(&mut vm, &mut devices, 1.);
    assert_eq!((gain(0), gain(5)), (0.5, 1.));
    host.set(7, 2., Some(MediaResult::Completed));
    flush(&mut vm, &mut devices, 2.);
    assert_eq!(gain(0), 1.);
}

#[test]
fn grouped_dialogue_uses_one_voice_set_and_retains_media_on_the_first_history_line() {
    let source = r#"fn opening() {
        let actor = character("Mio");
        let speech = say([actor.line("unrecorded", history: false),
            actor.line("first recorded"), actor.line("second recorded")],
            wait: false, voice: ["first.ogg", {source: "second.ogg", volume: 0.75}],
            voice_volume: 0.25, portrait: {expression: "smile"});
        let lines = game.history()[0].lines;
        if lines.len() != 2 || lines[0].portrait.expression != "smile"
            || lines[1].portrait != null { throw "group portrait placement"; }
        speech.wait();
        narrator("done", history: false);
    }"#;

    let mut vm = models::prepared(source);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);

    let view = vm.reading.view();
    let Some(crate::InteractionView::Dialogue(live_dialogue)) = view.interaction else {
        panic!("grouped dialogue was not published");
    };
    assert_eq!(live_dialogue.lines().len(), 3);
    let lines = view.history.last().unwrap().lines();
    assert_eq!(lines[0].resolved_text(), "first recorded");
    assert_eq!(lines[0].voices(), ["first.ogg", "second.ogg"]);
    assert!(lines[1].voices().is_empty());

    let entries = host.0.borrow();
    assert_eq!(entries.len(), 2);
    for (entry, expected) in entries
        .iter()
        .zip([("first.ogg", 0.25), ("second.ogg", 0.75)])
    {
        let audio = entry.audio.as_ref().unwrap();
        assert_eq!((audio.source.as_str(), audio.volume), expected);
        assert_eq!(audio.group, AudioGroup::Voice);
    }
    drop(entries);
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "done");
}

pub(super) fn flush(vm: &mut Session, devices: &mut MediaOutput, seconds: f64) {
    for _ in 0..10 {
        vm.maintain_media(devices).unwrap();
        vm.advance_time(seconds, 1024).unwrap();
        models::drive_devices(vm, devices, false);
    }
}
pub(super) fn dialogue(session: &Reading, expected: &str) {
    assert!(
        matches!(session.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == expected),
        "expected dialogue {expected}"
    );
}

#[test]
fn replay_reclaims_temporaries_and_retires_a_past_movie_without_decoding() {
    let mut vm = models::prepared(r#"
        fn opening() { story.play("visit", null); }
        fn visit(s) {
            let movie = video("intro");
            stage.replace(movie);
            await movie.play();
            let mut last = [0];
            for i in 0 .. 2048 { last = [i]; }
            narrator(f"{last[0]}");
        }"#);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    host.set(0, 1., Some(MediaResult::Completed));
    flush(&mut vm, &mut devices, 1.);
    let save = vm.story_save(&devices).unwrap();
    // Explicitly exercise full chapter replay from entry 0 (checkpoint miss).
    vm.set_checkpoint_config(super::super::story::CheckpointConfig {
        hot_capacity: 0,
        coarse_interval: 0,
        coarse_capacity: 0,
        max_bytes: 0,
    });
    collect(&mut vm);
    let before = vm.vm.heap().stats().collections;
    vm.begin_jump(&mut devices, save).unwrap();
    assert!((0..32).any(|_| vm.advance_jump(&mut devices, "en", SliceBudget::default(), || 0).unwrap()));
    assert!(vm.vm.heap().stats().collections > before);
    vm.commit_jump(&mut devices).unwrap();
    dialogue(&vm.reading, "2047");
    let entries = host.0.borrow();
    assert_eq!(entries.len(), 1);
}

#[test]
fn seek_updates_derived_position_and_freezes_repeated_cue_result() {
    for play in [r#"audio.play("track")"#, r#"video("movie").play()"#] {
        let source = format!(
            r#"fn opening() {{
            let media={play}; media.pause();
            let observed=derive(|| media.position());
            let marker=text("position",x:observed); stage.replace(marker);
            let cue=media.at(2);
            media.seek(3);
            if media.position()!=3 {{throw "seek not immediately visible";}}
            media.seek(0.5);
            if !(await cue) || !(await cue) {{throw "reusable reached result changed";}}
            narrator("seek");
            if marker.x!=0.5 {{throw "seek did not update binding";}}
            let before_end=media.at(0.75);
            media.stop();
            if await before_end {{throw "early stop reported arrival";}}
            if await media!="Stopped" {{throw "stop result";}}
            narrator("done");
        }}"#
        );

        let mut vm = models::prepared(&source);
        let mut devices: MediaOutput = Some(Box::new(Host::default()));
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, "seek");
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, "done");
        assert!(!vm.fg.media.active());
    }
}

#[test]
fn cue_failure_and_cancellation_keep_the_media_fault_category() {
    for (result, kind) in [
        (MediaResult::Cancelled, FaultKind::Cancelled),
        (
            MediaResult::Failed("decoder".into()),
            FaultKind::InvalidState,
        ),
    ] {
        let mut vm =
            models::prepared(r#"fn opening(){let media=audio.play("track");await media.at(1);}"#);
        let host = Host::default();
        let mut devices: MediaOutput = Some(Box::new(host.clone()));
        models::drive_devices(&mut vm, &mut devices, false);
        host.set(0, 0., Some(result));
        vm.maintain_media(&mut devices).unwrap();
        vm.advance_time(0., 64).unwrap();
        let RunOutcome::Fault(id) = next(&mut vm) else {
            panic!("expected media fault");
        };
        assert_eq!(vm.vm.delivery_fault(id).unwrap().unwrap().kind, kind);
    }
}

#[test]
fn owner_retirement_and_waiter_cancellation_preserve_shared_sound() {
    let source = r#"fn opening() {
        let node=stack(); stage.replace(node);
        let media=audio.play("track",owner:node);
        let held={cue:null};
        scope(body:|| {held.cue=media.at(100);});
        let mut retired=false;
        try {await held.cue;} catch error {retired=error=="media position owner retired";}
        if !retired {throw "position owner survived";}
        let cue=media.at(1);
        let task=spawn(|| {await cue;});
        await delay(0.01).run();
        task.cancel();
        try {await task;} catch error {}
        media.seek(1);
        if !(await cue) {throw "shared cue cancelled";}
        if media.position()!=1 {throw "shared sound stopped";}
        narrator("alive");
    }"#;

    let mut vm = models::prepared(source);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    flush(&mut vm, &mut devices, 0.1);
    dialogue(&vm.reading, "alive");
    assert!(host.0.borrow()[0].result.is_none());
}

#[test]
fn continuous_media_and_clock_settle_the_same_sliced_reactive_batch() {
    let source = r#"fn sample(media) {
        let before=media.position();
        let mut i=0; while i<8 {i+=1;}
        if before!=media.position() {throw "media changed during derived batch";}
        before
    }
    fn opening() {
        let media=audio.play("track");
        let timer=clock(interval:0.002);
        let root=stack();
        for i in 0..6 {
            root.add(text("sample",x:derive(||sample(media)),y:derive(||timer.elapsed)));
        }
        stage.replace(root);
        let delayed=spawn(|| {await delay(0.5).run(); root.opacity=0.5;});
        narrator("running");
    }"#;

    let mut vm = models::prepared(source);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    models::drive_devices(&mut vm, &mut devices, false);
    let mut publications = 0;
    let mut last = 0.;
    let budget = SessionBudget::Exact(instructions(3));
    for tick in 1..=4000 {
        let time = f64::from(tick) / 1000.;
        host.set(0, time, None);
        vm.maintain_media(&mut devices).unwrap();
        vm.advance_time(time, 1).unwrap();
        match vm.run_slice(&mut devices, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(&mut devices, ticket, "en", NativeBudget::Exact(1))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => panic!(
                "{:?}",
                vm.format_fault_value(vm.vm.delivery_fault(id).unwrap().unwrap())
            ),
            SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => panic!("{error:?}"),
            _ => {}
        }
        let mut nodes=vm.stage().nodes().filter(|node|matches!(&node.kind,reel_ui::stage::NodeKind::Text(text) if text.as_ref()=="sample"));
        let first = nodes.next().unwrap();
        for node in nodes {
            assert_eq!(node.props.x, first.props.x);
            assert_eq!(node.props.y, first.props.y);
        }
        if first.props.x != last {
            assert!(first.props.x > last);
            last = first.props.x;
            publications += 1;
        }
    }
    assert!(publications >= 2, "continuous media subscription starved");
    flush(&mut vm, &mut devices, 4.);
    for node in vm.stage().nodes() {
        if matches!(&node.kind,reel_ui::stage::NodeKind::Text(text) if text.as_ref()=="sample") {
            assert_eq!(node.props.x, 4.);
            assert_eq!(
                node.props.y, 4.,
                "media subscription starved ordinary clock"
            );
        }
    }
    assert!(
        vm.stage().nodes().any(|node| node.props.opacity == 0.5),
        "delay starved"
    );
}

#[test]
fn replay_virtualizes_transient_media_and_materializes_surviving_tracks_once() {
    let mut vm = models::prepared(
        r#"
        fn opening() { story.play("scene", null); }
        fn scene(s) {
            saves.track_history(true);
            let transient_bgm = audio.play("old_bgm", group: "music", looping: true);
            let transient_sfx = audio.play("click", group: "effects");
            let temp_video = video("intro.mp4");
            stage.replace(temp_video);
            let old_movie = temp_video.play(looping: true);
            narrator("past_1");

            transient_bgm.stop(fade: 0.5);
            transient_sfx.stop();
            old_movie.stop();

            let surviving_bgm = audio.play("theme", group: "music", looping: true);
            surviving_bgm.volume(0.4, duration: 0.2);
            surviving_bgm.seek(2.5);
            surviving_bgm.queue("theme_loop");
            surviving_bgm.pause();

            let live_video = video("loop.mp4");
            stage.replace(live_video);
            let surviving_video = live_video.play(looping: true, cover: "poster.png");
            surviving_video.seek(1.25);

            narrator("past_2");
            narrator("target");
        }
    "#,
    );
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "past_1");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "past_2");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "target");

    let live_count = host.0.borrow().len();
    let group = vm.reading.view().history[2].interaction_id().generation();
    vm.history_jump(&mut devices, group).unwrap();
    assert!(
        (0..16).any(|_| vm
            .advance_jump(&mut devices, "en", SliceBudget::default(), || 0)
            .unwrap())
    );
    vm.commit_jump(&mut devices).unwrap();
    dialogue(&vm.reading, "target");

    let entries = host.0.borrow();
    let replayed = &entries[live_count..];
    // Only the 2 surviving tracks (surviving_bgm + surviving_video) were opened on the backend.
    assert_eq!(replayed.len(), 2);
    let bgm = replayed
        .iter()
        .find(|e| e.audio.as_ref().is_some_and(|a| a.source == "theme"))
        .expect("surviving BGM materialized");
    assert_eq!(bgm.volume, 0.4);
    assert_eq!(bgm.position, Duration::from_secs_f64(2.5));
    assert!(bgm.paused);
    assert_eq!(bgm.queued, ["theme_loop"]);
    assert!(bgm.result.is_none());

    let movie = replayed
        .iter()
        .find(|e| e.video.as_ref().is_some_and(|v| v.source == "loop.mp4"))
        .expect("surviving video materialized");
    assert_eq!(movie.position, Duration::from_secs_f64(1.25));
    assert!(!movie.paused);
    assert!(movie.result.is_none());
}

#[test]
fn abort_jump_drops_virtualized_media_without_touching_parked_media_or_leaking_roots() {
    let mut vm = models::prepared(
        r#"
        fn opening() { story.play("scene", null); }
        fn scene(s) {
            saves.track_history(true);
            let bgm = audio.play("theme", group: "music", looping: true);
            narrator("one");
            let temp = audio.play("sfx", group: "effects");
            narrator("two");
            bgm.volume(0.8);
            narrator("three");
        }
    "#,
    );
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "three");
    host.set(0, 7.5, None);

    let before_entries = host.0.borrow().len();
    let before_roots = vm.vm.heap().stats().roots;
    let group = vm.reading.view().history[1].interaction_id().generation();
    vm.history_jump(&mut devices, group).unwrap();
    // Step turn by turn until replay admits virtual media during replaying_past without reaching target.
    let mut ready = false;
    for _ in 0..32 {
        let mut calls = 0u64;
        let budget = SliceBudget {
            deadline_ns: Some(1),
            ..Default::default()
        };
        ready = vm
            .advance_jump(&mut devices, "en", budget, || {
                calls += 1;
                u64::from(calls > 1)
            })
            .unwrap();
        if vm.fg.media.active() || ready {
            break;
        }
    }
    assert!(!ready);
    assert!(vm.jumping());
    assert!(vm.fg.media.active());
    // Virtualized replay must not have opened any new backend streams yet.
    assert_eq!(host.0.borrow().len(), before_entries);

    vm.abort_jump(&mut devices).unwrap();
    assert!(!vm.jumping());
    dialogue(&vm.reading, "three");

    // Parked foreground's live BGM must remain untouched and active.
    let entries = host.0.borrow();
    assert_eq!(entries.len(), before_entries);
    assert!(!entries[0].retired);
    assert!(entries[0].result.is_none());
    assert_eq!(entries[0].position, Duration::from_secs_f64(7.5));
    drop(entries);

    collect(&mut vm);
    assert_eq!(vm.vm.heap().stats().roots, before_roots);
}

#[test]
fn past_audio_reports_queue_capacity_before_the_target() {
    let mut vm = models::prepared(r#"
        fn opening() { story.play("scene", null); }
        fn scene(s) {
            let p = audio.play("theme", group: "music");
            p.queue("first");
            let mut full = false;
            try { p.queue("second"); } catch error { full = true; }
            if !full { throw "extra queue entry accepted"; }
            narrator("past");
            p.stop();
            narrator("target");
        }
    "#);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "past");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "target");
    let save = vm.story_save(&devices).unwrap();
    vm.begin_jump(&mut devices, save).unwrap();
    assert!(
        vm.advance_jump(&mut devices, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    vm.commit_jump(&mut devices).unwrap();
    dialogue(&vm.reading, "target");
    assert_eq!(host.0.borrow().len(), 1);
}

#[test]
fn checkpoint_hit_and_delta_replay_integrate_with_virtualization_and_abort() {
    let mut vm = models::prepared(
        r#"
        fn opening() { story.play("ch", { n: 0 }); }
        fn ch(s) {
            saves.track_history(true);
            s.n += 1;
            narrator("s0");
            s.n += 1;
            narrator("s1");
            s.n += 1;
            narrator("s2");
            let temp = audio.play("transient_bgm", group: "music", looping: true);
            s.n += 1;
            narrator("s3");
            temp.stop();
            let keep = audio.play("surviving_bgm", group: "music", looping: true);
            keep.volume(0.5);
            s.n += 1;
            narrator("s4");
            s.n += 1;
            narrator("s5");
        }
    "#,
    );
    // Capture coarse checkpoints every 2 interactions (cursors 0, 2) and no hot ring,
    // so jumping to s2 hits at 0 delta while jumping to s5 restores cursor 2 and replays delta 2..5.
    vm.set_checkpoint_config(super::super::story::CheckpointConfig {
        hot_capacity: 0,
        coarse_interval: 2,
        coarse_capacity: 8,
        max_bytes: 64 * 1024 * 1024,
    });
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    let mut save_s2 = None;
    for step in 0..5 {
        if step == 2 {
            dialogue(&vm.reading, "s2");
            save_s2 = Some(vm.story_save(&devices).unwrap());
        }
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 0.);
    }
    dialogue(&vm.reading, "s5");
    assert_eq!(host.0.borrow().len(), 2);

    // 1) Checkpoint hit at target (cursor 2, 0 delta events): tampered target state
    // is still rejected deterministically even on a 0-delta checkpoint hit.
    let mut bad_s2 = save_s2.unwrap();
    bad_s2.corrupt_target_state();
    vm.begin_jump(&mut devices, bad_s2).unwrap();
    vm.story.set_rollback(true);
    let err = vm
        .advance_jump(&mut devices, "en", SliceBudget::default(), || 0)
        .unwrap_err()
        .to_string();
    assert!(err.contains("chapter state changed"), "{err}");
    assert!(!vm.jumping());

    // 2) Coarse-checkpoint delta replay to s5 (restores cursor 2, replays delta 2..5):
    // - transient_bgm is virtualized and never opened on the backend
    // - surviving_bgm is materialized once at target
    // - rollback skips intermediate delta state hashes and verifies target once
    let before_entries = host.0.borrow().len();
    let group_s5 = vm.reading.view().history[5].interaction_id().generation();
    vm.history_jump(&mut devices, group_s5).unwrap();
    assert!(
        (0..16).any(|_| vm
            .advance_jump(&mut devices, "en", SliceBudget::default(), || 0)
            .unwrap())
    );
    assert_eq!(vm.last_jump_replayed_events(), 3);
    assert_eq!(vm.fg.story.state_hash_count(), 1);
    vm.commit_jump(&mut devices).unwrap();
    dialogue(&vm.reading, "s5");
    {
        let entries = host.0.borrow();
        let replayed = &entries[before_entries..];
        assert_eq!(replayed.len(), 1);
        assert_eq!(
            replayed[0].audio.as_ref().unwrap().source,
            "surviving_bgm"
        );
        assert_eq!(replayed[0].volume, 0.5);
    }

    // 3) Abort mid-delta from coarse checkpoint while virtualized media is active:
    // virtualized media is discarded without opening backend streams or leaking roots.
    let before_abort_entries = host.0.borrow().len();
    let before_roots = vm.vm.heap().stats().roots;
    let group_s5_after = vm.reading.view().history[5].interaction_id().generation();
    vm.history_jump(&mut devices, group_s5_after).unwrap();
    let mut ready = false;
    for _ in 0..64 {
        let mut calls = 0u64;
        let budget = SliceBudget {
            deadline_ns: Some(1),
            ..Default::default()
        };
        ready = vm
            .advance_jump(&mut devices, "en", budget, || {
                calls += 1;
                u64::from(calls > 1)
            })
            .unwrap();
        if vm.fg.media.active() || ready {
            break;
        }
    }
    assert!(!ready);
    assert!(vm.fg.media.active());
    assert_eq!(host.0.borrow().len(), before_abort_entries);
    vm.abort_jump(&mut devices).unwrap();
    assert!(!vm.jumping());
    assert_eq!(host.0.borrow().len(), before_abort_entries);
    dialogue(&vm.reading, "s5");
    collect(&mut vm);
    assert_eq!(vm.vm.heap().stats().roots, before_roots);
}
