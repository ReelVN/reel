use super::*;
use crate::{audio::*, media::*, video::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
struct Entry {
    audio: Option<AudioRequest>,
    position: Duration,
    paused: bool,
    result: Option<MediaResult>,
    started: bool,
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
    pub(super) fn start_on_next_maintain(&self, index: usize) {
        self.1.set(Some(index));
    }
    fn push(&self, value: Entry) -> MediaId {
        let mut entries = self.0.borrow_mut();
        entries.push(value);
        MediaId(entries.len() as u64)
    }
}
impl MediaBackend for Host {
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        Ok(self.push(Entry {
            position: request.start_position,
            audio: Some(request),
            paused,
            result: None,
            started: false,
        }))
    }
    fn commit_audio(&mut self, _: MediaId) {}
    fn play_video(&mut self, request: VideoRequest, paused: bool) -> Result<MediaId, String> {
        Ok(self.push(Entry {
            position: request.start_position,
            audio: None,
            paused,
            result: None,
            started: false,
        }))
    }
    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        Ok(self.0.borrow()[id.0 as usize - 1].started)
    }
    fn position(&self, id: MediaId) -> Option<Duration> {
        Some(self.0.borrow()[id.0 as usize - 1].position)
    }
    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        let mut entries = self.0.borrow_mut();
        let Entry {
            paused,
            position,
            result,
            ..
        } = &mut entries[id.0 as usize - 1];
        match command {
            MediaCommand::Seek(target) => *position = target,
            MediaCommand::Pause => *paused = true,
            MediaCommand::Resume => *paused = false,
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
        let entries = self.0.borrow();
        let e = &entries[id.0 as usize - 1];
        Some(MediaCompletion::new(e.result.clone()?, e.position))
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
fn unawaited_sound_completion_requests_sampling_until_the_bounded_batch_is_drained() {
    for count in [1, 65] {
        let source = format!(
            r#"fn opening() {{
                for i in 0..{count} {{ audio.play("click"); }}
                await delay(2).run();
            }}"#
        );
        let mut vm = models::prepared(&source, false);
        let host = Host::default();
        let mut devices: MediaOutput = Some(Box::new(host.clone()));
        flush(&mut vm, &mut devices, 0.);
        assert!(!vm.maintain_media(&mut devices).unwrap());
        for index in 0..count {
            host.set(index, 0.1, Some(MediaResult::Completed));
        }
        let batches = count.div_ceil(64);
        for _ in 0..batches {
            assert!(
                vm.maintain_media(&mut devices).unwrap(),
                "completion must request a clock turn"
            );
            assert_eq!(vm.media_poll_after(&devices), Some(Duration::ZERO));
            vm.advance_time(0.1, 1024).unwrap();
            models::drive_devices(&mut vm, &mut devices, false);
        }
        assert!(!vm.media.active());
        assert!(!vm.maintain_media(&mut devices).unwrap());
        assert_eq!(vm.media_poll_after(&devices), None);
        assert!(
            vm.activities_need_time(),
            "the independent story delay remains pending"
        );
    }
}

#[test]
fn voice_omission_settles_before_transport_and_respects_reading_boundaries() {
    let source = r#"fn opening() {
        let node = stack();
        stage.replace(node);
        let earlier = audio.play("earlier", group: "voice", skip: "omit", owner: node);
        let mut skipped = null;
        for index in 0..2 {
            let line = narrator("known", wait: false);
            if index == 1 {
                game.reading().set_skip(true);
                skipped = audio.play("omitted", group: "voice", skip: "omit", start: 2, owner: node);
                if await skipped != "Stopped" || skipped.position() != 2 {
                    throw "omitted voice did not settle";
                }
                if skipped.level() != 0 { throw "omitted voice has a level"; }
                if await skipped.at(3) {
                    throw "omitted voice moved beyond its start";
                }
                let mut rejected = false;
                try { audio.queue(skipped, "queued"); }
                catch error { rejected = error == "audio has ended"; }
                if !rejected || skipped.stop(fade: 0.25) != skipped || await skipped != "Stopped" {
                    throw "terminal control changed the result";
                }
                let group = if game.reading().skipping { "music" } else { "voice" };
                let mut rejected_group = false;
                try { audio.play("music", group: group, skip: "omit"); }
                catch error { rejected_group = error == "audio skip omit requires group voice"; }
                if !rejected_group { throw "nonvoice omission was accepted"; }
                audio.play("music", group: "music");
                audio.play("replay", group: "voice");
            }
            line.wait();
        }
        let unread = narrator("unread", wait: false);
        audio.play("unread", group: "voice", skip: "omit");
        unread.wait();
        game.reading().set_skip(true, unread: true);
        let protected = narrator("protected", wait: false, reveal_skippable: false);
        audio.play("protected", group: "voice", skip: "omit");
        protected.wait();
        game.reading().set_auto(true);
        let automatic = narrator("automatic", wait: false);
        audio.play("automatic", group: "voice", skip: "omit");
        automatic.wait();
        stage.replace(stack());
        let mut retired = false;
        try { await earlier; } catch error { retired = error == "media owner retired"; }
        if !retired || await skipped != "Stopped" {
            throw "incorrect retirement result";
        }
        narrator("done");
    }"#;

    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "known");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "known");
    assert!(vm.reading.reading().skipping());
    assert_eq!(host.0.borrow().len(), 3);
    assert!(host.0.borrow()[0].result.is_none());
    for next in ["unread", "protected"] {
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, next);
    }
    let protected = vm.reading.view().interaction.unwrap().id();
    vm.reading
        .advance_reveal(
            vm.reading.root_owner(),
            protected,
            Duration::from_secs(1),
            30.,
        )
        .unwrap();
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(protected))
            .unwrap(),
        crate::InputOutcome::Completed
    );
    flush(&mut vm, &mut devices, 1.);
    dialogue(&vm.reading, "automatic");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 1.);
    dialogue(&vm.reading, "done");
    let entries = host.0.borrow();
    let sources: Vec<_> = entries
        .iter()
        .map(|e| e.audio.as_ref().unwrap().source.as_str())
        .collect();
    assert_eq!(
        sources,
        [
            "earlier",
            "music",
            "replay",
            "unread",
            "protected",
            "automatic"
        ]
    );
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

    let mut vm = models::prepared(source, false);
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

#[test]
fn source_types_playback_and_position_cues_use_real_audio_and_video_handles() {
    for video in [false, true] {
        let start = if video {
            r#"let movie:VideoNode=video("track");root.add(movie);let media:Playback=movie.play();"#
        } else {
            r#"let media:Playback=audio.play("track");"#
        };
        let code = format!(
            r#"fn opening() {{
                let root:Node=stack();stage.replace(root);{start}
                let level: float = media.level();
                if level != 0 {{throw "missing audio meter must report silence";}}
                let cue:MediaCue=media.at(0);
                if !await cue {{throw "cue result";}}
                if media.pause()!=media || media.resume()!=media || media.stop()!=media {{throw "control identity";}}
                if await media!="Stopped" {{throw "playback result";}}
                true
            }}"#
        );
        let mut vm = models::prepared(&code, false);
        let mut devices: MediaOutput = Some(Box::new(Host::default()));
        flush(&mut vm, &mut devices, 0.);
        assert!(vm.task().is_none());
    }
}

#[test]
fn initially_paused_media_seeks_and_resumes_shared_activity() {
    for video in [false, true] {
        let start = if video {
            r#"let movie=video("track");root.add(movie);let media=movie.play(start:1,paused:true);"#
        } else {
            r#"let media=audio.play("track",start:1,paused:true);"#
        };
        let source = format!(
            r#"fn opening() {{
                let root=stack();stage.replace(root);
                {start}
                let alias=media;
                root.add(text("position",x:derive(|| media.position())));
                if media.position()!=1 {{throw "initial position";}}
                media.seek(2);
                let reached=media.at(2);
                if !(await reached) {{throw "paused seek";}}
                narrator("paused");
                if media!=alias || alias.position()!=2 || !(await reached) {{throw "shared paused state";}}
                media.resume();
                narrator("resumed");
                media.stop();
                if await media!="Stopped" {{throw "stop result";}}
                narrator("done");
            }}"#
        );
        let mut vm = models::prepared(&source, false);
        let host = Host::default();
        let mut devices: MediaOutput = Some(Box::new(host.clone()));
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, "paused");
        let paused = |host: &Host| host.0.borrow()[0].paused;
        assert!(paused(&host));
        flush(&mut vm, &mut devices, 20.);
        assert_eq!(host.position(MediaId(1)), Some(Duration::from_secs(2)));
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 20.);
        dialogue(&vm.reading, "resumed");
        assert!(!paused(&host));
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 20.);
        dialogue(&vm.reading, "done");
    }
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

        let mut vm = models::prepared(&source, false);
        let mut devices: MediaOutput = Some(Box::new(Host::default()));
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, "seek");
        reveal_and_advance(&mut vm.reading);
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, "done");
        assert!(!vm.media.active());
    }
}

#[test]
fn final_position_settles_cue_before_terminal_and_preserves_failures() {
    for (result, expected) in [
        (MediaResult::Completed, "true"),
        (MediaResult::Stopped, "true"),
        (MediaResult::Cancelled, "media owner retired"),
        (
            MediaResult::Failed("decode fixture".into()),
            "decode fixture",
        ),
    ] {
        let source = r#"fn opening() {
                let media=audio.play("track"); let cue=media.at(2);
                let mut value="";
                try { value=f"{await cue}"; }
                catch error {
                    value=error;
                }
                if media.position()!=2 {throw "terminal cursor";}
                narrator(value);
            }"#;
        let mut vm = models::prepared(source, false);
        let host = Host::default();
        let mut devices: MediaOutput = Some(Box::new(host.clone()));
        models::drive_devices(&mut vm, &mut devices, false);
        host.set(0, 2., Some(result.clone()));
        vm.maintain_media(&mut devices).unwrap();
        assert_eq!(
            vm.media_poll_after(&devices),
            Some(Duration::ZERO),
            "terminal needs publication without another clock"
        );
        flush(&mut vm, &mut devices, 0.);
        dialogue(&vm.reading, expected);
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
        let mut vm = models::prepared(
            r#"fn opening(){let media=audio.play("track");await media.at(1);}"#,
            false,
        );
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
fn cue_waits_through_observed_loop_and_queue_position_rewinds() {
    let source = r#"fn opening(){
            let sound=audio.play("track",looping:true);
            let cue=sound.at(2);
            if !(await cue) {throw "rewind ended the condition";}
            narrator("arrived");
        }"#;
    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    models::drive_devices(&mut vm, &mut devices, false);
    for position in [1.5, 0.2, 1.8, 0.1] {
        host.set(0, position, None);
        flush(&mut vm, &mut devices, 0.);
        assert!(vm.reading.view().interaction.is_none());
    }
    host.set(0, 2., None);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "arrived");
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

    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    flush(&mut vm, &mut devices, 0.1);
    dialogue(&vm.reading, "alive");
    assert!(host.0.borrow()[0].result.is_none());
}

#[test]
fn seeking_preserves_shared_media_and_completed_cue_results() {
    let source = r#"fn opening() {
        let media=audio.play("track");
        let alias=media;
        let reached=media.at(0);
        let cue=media.at(2);
        narrator("save");
        if alias!=media || !(await reached) {throw "shared identity/result";}
        alias.seek(2);
        if !(await cue) || !(await cue) {throw "pending cue";}
        media.seek(0);
        if !(await reached) || !(await cue) {throw "result rewound";}
        narrator("done");
    }"#;

    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "save");
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.);
    dialogue(&vm.reading, "done");
    assert_eq!(host.0.borrow().len(), 1);
}

#[test]
fn cue_round_does_not_restart_the_position_publication_barrier() {
    let source = r#"fn opening() {
        let media=audio.play("track"); let cues=[];
        for i in 0..128 {cues.append(media.at(1));}
        for cue in cues {if !(await cue) {throw "missed position";}}
        narrator("all reached");
    }"#;

    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    models::drive_devices(&mut vm, &mut devices, false);
    host.set(0, 2., None);
    // The player collects before sampling; task maintenance collects again.
    for _ in 0..12 {
        vm.maintain_media(&mut devices).unwrap();
        vm.advance_time(0., 1).unwrap();
        models::drive_devices(&mut vm, &mut devices, false);
        vm.maintain_media(&mut devices).unwrap();
    }
    dialogue(&vm.reading, "all reached");
}

#[test]
fn shared_cue_delivers_more_than_one_wait_slice_after_backend_stops_polling() {
    let source = r#"fn opening() {
        let root=stack();stage.replace(root);
        let sound=audio.play("track");
        let cue=sound.at(1);
        for i in 0..130 {
            spawn(|| {if !(await cue) {throw "cue result";} root.x+=1;});
        }
        let cancelled=spawn(|| {await cue;throw "cancelled waiter resumed";});
        await delay(0.01).run();
        cancelled.cancel();
        try {await cancelled;} catch error {}
        narrator("ready");
        if root.x!=130 {throw "waiters lost after backend stopped polling";}
        narrator("done");
    }"#;

    let mut vm = models::prepared(source, false);
    let host = Host::default();
    let mut devices: MediaOutput = Some(Box::new(host.clone()));
    flush(&mut vm, &mut devices, 0.);
    flush(&mut vm, &mut devices, 0.1);
    dialogue(&vm.reading, "ready");
    host.set(0, 1., Some(MediaResult::Completed));
    vm.maintain_media(&mut devices).unwrap();
    vm.advance_time(0.1, 1024).unwrap();
    assert_eq!(
        vm.media_poll_after(&devices),
        Some(Duration::from_millis(10)),
        "the remaining wait slice must wake a host whose backend stopped polling"
    );
    for _ in 0..12 {
        if vm.media_poll_after(&devices).is_none() {
            break;
        }
        vm.maintain_media(&mut devices).unwrap();
        vm.advance_time(0.1, 1024).unwrap();
        models::drive_devices(&mut vm, &mut devices, false);
    }
    reveal_and_advance(&mut vm.reading);
    flush(&mut vm, &mut devices, 0.1);
    dialogue(&vm.reading, "done");
    assert_eq!(vm.media_poll_after(&devices), None);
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

    let mut vm = models::prepared(source, false);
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
