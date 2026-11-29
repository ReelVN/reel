use super::*;
use crate::{audio::*, media::*, video::*};
use aside_vm::snapshot::SnapshotBudget;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

#[derive(Clone, Default)]
pub(super) struct Host(
    Rc<RefCell<Vec<MediaPlayback>>>,
    Rc<RefCell<Vec<bool>>>,
    Rc<Cell<Option<usize>>>,
);
impl Host {
    pub(super) fn set(&self, index: usize, seconds: f64, result: Option<MediaResult>) {
        let mut entries = self.0.borrow_mut();
        match &mut entries[index] {
            MediaPlayback::Audio(entry) => {
                entry.request.start_position = Duration::from_secs_f64(seconds);
                entry.result = result;
            }
            MediaPlayback::Video(entry) => {
                entry.position = Duration::from_secs_f64(seconds);
                entry.result = result;
            }
        }
    }
    pub(super) fn start(&self, index: usize) {
        self.1.borrow_mut()[index] = true;
    }
    pub(super) fn start_on_next_maintain(&self, index: usize) {
        self.2.set(Some(index));
    }
    fn push(&self, value: MediaPlayback) -> MediaId {
        self.1.borrow_mut().push(false);
        let mut entries = self.0.borrow_mut();
        entries.push(value);
        MediaId(entries.len() as u64)
    }
}
impl MediaBackend for Host {
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        Ok(self.push(MediaPlayback::Audio(AudioPlayback {
            request,
            queue: Vec::new(),
            paused,
            result: None,
        })))
    }
    fn commit_audio(&mut self, _: MediaId) {}
    fn play_video(&mut self, request: VideoRequest, paused: bool) -> Result<MediaId, String> {
        self.restore_video(VideoPlaybackState {
            position: request.start_position,
            request,
            paused,
            result: None,
        })
    }
    fn restore_video(&mut self, state: VideoPlaybackState) -> Result<MediaId, String> {
        Ok(self.push(MediaPlayback::Video(state)))
    }
    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        Ok(self.1.borrow()[id.0 as usize - 1])
    }
    fn snapshot(&self, id: MediaId) -> Result<MediaPlayback, String> {
        Ok(self.0.borrow()[id.0 as usize - 1].clone())
    }
    fn position(&self, id: MediaId) -> Option<Duration> {
        Some(match &self.0.borrow()[id.0 as usize - 1] {
            MediaPlayback::Audio(entry) => entry.request.start_position,
            MediaPlayback::Video(entry) => entry.position,
        })
    }
    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        let mut entries = self.0.borrow_mut();
        let (paused, position, result) = match &mut entries[id.0 as usize - 1] {
            MediaPlayback::Audio(e) => {
                (&mut e.paused, &mut e.request.start_position, &mut e.result)
            }
            MediaPlayback::Video(e) => (&mut e.paused, &mut e.position, &mut e.result),
        };
        match command {
            MediaCommand::Seek(target) => *position = target,
            MediaCommand::Pause => *paused = true,
            MediaCommand::Resume => *paused = false,
            MediaCommand::Stop | MediaCommand::FadeOut(_) => *result = Some(MediaResult::Stopped),
            _ => return Err("unsupported fixture command".into()),
        }
        Ok(())
    }
    fn cancel(&mut self, id: MediaId) {
        let pos = self.position(id).unwrap().as_secs_f64();
        self.set(id.0 as usize - 1, pos, Some(MediaResult::Cancelled));
    }
    fn group_volume(&mut self, _: Option<AudioGroup>, _: f64, _: Duration) -> Result<(), String> {
        Ok(())
    }
    fn maintain(&mut self, _: Duration) {
        if let Some(index) = self.2.take()
            && matches!(&self.0.borrow()[index], MediaPlayback::Audio(audio) if audio.result.is_none() && !audio.paused)
        {
            self.start(index);
        }
    }
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let result = match &self.0.borrow()[id.0 as usize - 1] {
            MediaPlayback::Audio(e) => e.result.clone(),
            MediaPlayback::Video(e) => e.result.clone(),
        };
        result.map(|result| MediaCompletion {
            result,
            position: self.position(id).unwrap(),
        })
    }
    fn poll_after(&self) -> Option<Duration> {
        None
    }
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
    fn close(&mut self) {}
    fn cleanup_pending(&self) -> bool {
        false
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
        let (mut session, mut vm) = models::prepared(&source, false);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        assert!(!vm.maintain_media().unwrap());
        for index in 0..count {
            host.set(index, 0.1, Some(MediaResult::Completed));
        }
        let batches = count.div_ceil(64);
        for _ in 0..batches {
            assert!(
                vm.maintain_media().unwrap(),
                "completion must request a clock turn"
            );
            assert_eq!(vm.media_poll_after(), Some(Duration::ZERO));
            vm.advance_time(&session, 0.1, 1024).unwrap();
            models::drive(&mut vm, &mut session, false);
        }
        assert!(!vm.media.active());
        assert!(!vm.maintain_media().unwrap());
        assert_eq!(vm.media_poll_after(), None);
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
                if await skipped.at(3) {
                    throw "omitted voice moved beyond its start";
                }
                let mut rejected = false;
                try { audio.queue(skipped, "queued"); }
                catch error { rejected = error == "audio has ended"; }
                if !rejected || audio.stop(skipped) != skipped || await skipped != "Stopped" {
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "known");
        say(&mut session);
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "known");
        assert!(session.reading().skipping());
        assert_eq!(host.0.borrow().len(), 3);
        assert!(matches!(
            &host.0.borrow()[0],
            MediaPlayback::Audio(audio) if audio.result.is_none()
        ));
        for next in ["unread", "protected"] {
            say(&mut session);
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, next);
        }
        let protected = session.view().interaction.unwrap().id();
        session
            .advance_reveal(session.root_owner(), protected, Duration::from_secs(1), 30.)
            .unwrap();
        assert_eq!(
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(protected))
                .unwrap(),
            crate::InputOutcome::Completed
        );
        flush(&mut vm, &mut session, 1.);
        dialogue(&session, "automatic");
        say(&mut session);
        flush(&mut vm, &mut session, 1.);
        dialogue(&session, "done");
        let entries = host.0.borrow();
        let sources: Vec<_> = entries
            .iter()
            .map(|entry| match entry {
                MediaPlayback::Audio(audio) => audio.request.source.as_str(),
                MediaPlayback::Video(_) => unreachable!(),
            })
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
}

#[test]
fn source_types_playback_and_position_cues_use_real_audio_and_video_handles() {
    for encoded in [false, true] {
        for video in [false, true] {
            let start = if video {
                r#"let movie:VideoNode=video("track");root.add(movie);let media:Playback=movie.play();"#
            } else {
                r#"let media:Playback=audio.play("track");"#
            };
            let code = format!(
                r#"fn opening() {{
                let root:Node=stack();stage.replace(root);{start}
                let cue:MediaCue=media.at(0);
                if !await cue {{throw "cue result";}}
                if media.pause()!=media || media.resume()!=media || media.stop()!=media {{throw "control identity";}}
                if await media!="Stopped" {{throw "playback result";}}
                true
            }}"#
            );
            let (mut session, mut vm) = models::prepared(&code, encoded);
            vm.set_media(Box::new(Host::default())).unwrap();
            flush(&mut vm, &mut session, 0.);
            assert!(vm.task().is_none());
        }
    }
}

#[test]
fn initially_paused_media_seeks_restores_and_resumes_shared_activity() {
    for encoded in [false, true] {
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
                if media!=alias || alias.position()!=2 || !(await reached) {{throw "restored paused state";}}
                media.resume();
                narrator("resumed");
                media.stop();
                if await media!="Stopped" {{throw "stop result";}}
                narrator("done");
            }}"#
            );
            let (mut session, mut vm) = models::prepared(&source, encoded);
            let host = Host::default();
            vm.set_media(Box::new(host.clone())).unwrap();
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "paused");
            let paused = |host: &Host| match &host.0.borrow()[0] {
                MediaPlayback::Audio(p) => p.paused,
                MediaPlayback::Video(p) => p.paused,
            };
            assert!(paused(&host));
            let program = vm.vm.program().clone();
            let mut capture = vm.snapshot_begin(&session).unwrap();
            while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
            let mut image =
                snapshot::SessionSnapshot::decode(&capture.finish().unwrap().encode().unwrap())
                    .unwrap();
            let restored = Host::default();
            let mut restore = SessionVm::restore_begin(
                &mut image,
                program,
                VmLimits::default(),
                SessionIdentity {
                    session_id: SessionId(45),
                    epoch: Epoch(23),
                },
                crate::ReadProgress::default(),
                Some(Box::new(restored.clone())),
                None,
            )
            .unwrap();
            while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
            let (mut session, mut vm) = restore.finish().unwrap();
            assert!(paused(&restored));
            flush(&mut vm, &mut session, 20.);
            assert_eq!(restored.position(MediaId(1)), Some(Duration::from_secs(2)));
            say(&mut session);
            flush(&mut vm, &mut session, 20.);
            dialogue(&session, "resumed");
            assert!(!paused(&restored));
            say(&mut session);
            flush(&mut vm, &mut session, 20.);
            dialogue(&session, "done");
        }
    }
}
#[test]
fn capture_keeps_its_initial_media_position_while_live_playback_advances() {
    for video in [false, true] {
        let start = if video {
            r#"let movie=video("track");root.add(movie);let media=movie.play(start:3);"#
        } else {
            r#"let media=audio.play("track",start:3);"#
        };
        let source = format!(
            r#"fn opening() {{let root=stack();stage.replace(root);{start}narrator("playing");}}"#
        );
        let (mut session, mut vm) = models::prepared(&source, true);
        let live = Host::default();
        vm.set_media(Box::new(live.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "playing");
        let program = vm.vm.program().clone();
        let mut capture = vm.snapshot_begin(&session).unwrap();
        live.set(0, 9., None);
        while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let mut image = capture.finish().unwrap();
        let restored = Host::default();
        let mut restore = SessionVm::restore_begin(
            &mut image,
            program,
            VmLimits::default(),
            SessionIdentity {
                session_id: SessionId(45),
                epoch: Epoch(24),
            },
            crate::ReadProgress::default(),
            Some(Box::new(restored.clone())),
            None,
        )
        .unwrap();
        while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let _restored_session = restore.finish().unwrap();
        assert_eq!(live.position(MediaId(1)), Some(Duration::from_secs(9)));
        assert_eq!(restored.position(MediaId(1)), Some(Duration::from_secs(3)));
        let paused = match &restored.0.borrow()[0] {
            MediaPlayback::Audio(value) => value.paused,
            MediaPlayback::Video(value) => value.paused,
        };
        assert!(!paused);
    }
}

pub(super) fn flush(vm: &mut SessionVm, session: &mut Session, seconds: f64) {
    for _ in 0..10 {
        vm.maintain_media().unwrap();
        vm.advance_time(session, seconds, 1024).unwrap();
        models::drive(vm, session, false);
    }
}
pub(super) fn say(session: &mut Session) {
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
}
pub(super) fn dialogue(session: &Session, expected: &str) {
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
        for encoded in [false, true] {
            let (mut session, mut vm) = models::prepared(&source, encoded);
            vm.set_media(Box::new(Host::default())).unwrap();
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "seek");
            say(&mut session);
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, "done");
            assert!(!vm.media.active());
        }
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
        for encoded in [false, true] {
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
            let (mut session, mut vm) = models::prepared(source, encoded);
            let host = Host::default();
            vm.set_media(Box::new(host.clone())).unwrap();
            models::drive(&mut vm, &mut session, false);
            host.set(0, 2., Some(result.clone()));
            vm.maintain_media().unwrap();
            assert_eq!(
                vm.media_poll_after(),
                Some(Duration::ZERO),
                "terminal needs publication without another clock"
            );
            flush(&mut vm, &mut session, 0.);
            dialogue(&session, expected);
        }
    }
}

#[test]
fn cue_failure_and_cancellation_keep_the_media_fault_category() {
    for encoded in [false, true] {
        for (result, kind) in [
            (MediaResult::Cancelled, FaultKind::Cancelled),
            (
                MediaResult::Failed("decoder".into()),
                FaultKind::InvalidState,
            ),
        ] {
            let (mut session, mut vm) = models::prepared(
                r#"fn opening(){let media=audio.play("track");await media.at(1);}"#,
                encoded,
            );
            let host = Host::default();
            vm.set_media(Box::new(host.clone())).unwrap();
            models::drive(&mut vm, &mut session, false);
            host.set(0, 0., Some(result));
            vm.maintain_media().unwrap();
            vm.advance_time(&session, 0., 64).unwrap();
            let RunOutcome::Fault(id) = next(&mut vm, &mut session) else {
                panic!("expected media fault");
            };
            assert_eq!(vm.vm.delivery_fault(id).unwrap().unwrap().kind, kind);
        }
    }
}

#[test]
fn cue_waits_through_observed_loop_and_queue_position_rewinds() {
    for encoded in [false, true] {
        let source = r#"fn opening(){
            let sound=audio.play("track",looping:true);
            let cue=sound.at(2);
            if !(await cue) {throw "rewind ended the condition";}
            narrator("arrived");
        }"#;
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        models::drive(&mut vm, &mut session, false);
        for position in [1.5, 0.2, 1.8, 0.1] {
            host.set(0, position, None);
            flush(&mut vm, &mut session, 0.);
            assert!(session.view().interaction.is_none());
        }
        host.set(0, 2., None);
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "arrived");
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        flush(&mut vm, &mut session, 0.1);
        dialogue(&session, "alive");
        assert!(matches!(&host.0.borrow()[0],MediaPlayback::Audio(e) if e.result.is_none()));
        assert!(
            !vm.media
                .snapshot_records()
                .unwrap()
                .any(|record| matches!(record.unwrap().part, snapshot::Part::MediaCue))
        );
    }
}

#[test]
fn pending_cue_snapshot_preserves_shared_media_and_completed_result() {
    let source = r#"fn opening() {
        let media=audio.play("track");
        let alias=media;
        let reached=media.at(0);
        let cue=media.at(2);
        narrator("save");
        if alias!=media || !(await reached) {throw "restored identity/result";}
        alias.seek(2);
        if !(await cue) || !(await cue) {throw "restored pending cue";}
        media.seek(0);
        if !(await reached) || !(await cue) {throw "restored result rewound";}
        narrator("restored");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        vm.set_media(Box::new(Host::default())).unwrap();
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "save");
        let program = vm.vm.program().clone();
        let mut capture = vm.snapshot_begin(&session).unwrap();
        while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let mut image =
            snapshot::SessionSnapshot::decode(&capture.finish().unwrap().encode().unwrap())
                .unwrap();
        let host = Host::default();
        let mut restore = SessionVm::restore_begin(
            &mut image,
            program,
            VmLimits::default(),
            SessionIdentity {
                session_id: SessionId(41),
                epoch: Epoch(30),
            },
            crate::ReadProgress::default(),
            Some(Box::new(host.clone())),
            None,
        )
        .unwrap();
        while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let (mut session, mut vm) = restore.finish().unwrap();
        say(&mut session);
        flush(&mut vm, &mut session, 0.);
        dialogue(&session, "restored");
        assert_eq!(host.0.borrow().len(), 1);
        assert!(
            !vm.media
                .snapshot_records()
                .unwrap()
                .any(|record| matches!(record.unwrap().part, snapshot::Part::MediaCue))
        );
    }
}

#[test]
fn cue_round_does_not_restart_the_position_publication_barrier() {
    let source = r#"fn opening() {
        let media=audio.play("track"); let cues=[];
        for i in 0..128 {cues.append(media.at(1));}
        for cue in cues {if !(await cue) {throw "missed position";}}
        narrator("all reached");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        models::drive(&mut vm, &mut session, false);
        host.set(0, 2., None);
        // StoryRuntime collects before sampling; task maintenance collects again.
        for _ in 0..12 {
            vm.maintain_media().unwrap();
            vm.advance_time(&session, 0., 1).unwrap();
            models::drive(&mut vm, &mut session, false);
            vm.maintain_media().unwrap();
        }
        dialogue(&session, "all reached");
    }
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        flush(&mut vm, &mut session, 0.);
        flush(&mut vm, &mut session, 0.1);
        dialogue(&session, "ready");
        host.set(0, 1., Some(MediaResult::Completed));
        vm.maintain_media().unwrap();
        vm.advance_time(&session, 0.1, 1024).unwrap();
        assert_eq!(
            vm.media_poll_after(),
            Some(Duration::from_millis(10)),
            "the remaining wait slice must wake a host whose backend stopped polling"
        );
        for _ in 0..12 {
            if vm.media_poll_after().is_none() {
                break;
            }
            vm.maintain_media().unwrap();
            vm.advance_time(&session, 0.1, 1024).unwrap();
            models::drive(&mut vm, &mut session, false);
        }
        say(&mut session);
        flush(&mut vm, &mut session, 0.1);
        dialogue(&session, "done");
        assert_eq!(vm.media_poll_after(), None);
        assert!(
            !vm.media
                .snapshot_records()
                .unwrap()
                .any(|record| matches!(record.unwrap().part, snapshot::Part::MediaWait))
        );
    }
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        let host = Host::default();
        vm.set_media(Box::new(host.clone())).unwrap();
        models::drive(&mut vm, &mut session, false);
        let mut publications = 0;
        let mut last = 0.;
        for tick in 1..=4000 {
            let time = f64::from(tick) / 1000.;
            host.set(0, time, None);
            vm.maintain_media().unwrap();
            vm.advance_time(&session, time, 1).unwrap();
            match vm
                .step(
                    &mut session,
                    SessionBudget::Exact(SliceBudget {
                        instructions: 3,
                        ..Default::default()
                    }),
                    || 0,
                )
                .unwrap()
            {
                SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                    vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(1))
                        .unwrap();
                }
                SessionStep::Vm(RunOutcome::Returned(_)) => {
                    vm.discard_delivery(&mut session).unwrap()
                }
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
        flush(&mut vm, &mut session, 4.);
        for node in vm.stage().nodes() {
            if matches!(&node.kind,reel_ui::stage::NodeKind::Text(text) if text.as_ref()=="sample")
            {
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
}
