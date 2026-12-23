use super::*;
use crate::media::*;
use crate::video::{VideoPlaybackState, VideoRequest};
use reel_core::{
    identity::{AssetKey, ContentVersion, ResourceVersion},
    image::*,
};
use reel_ui::{
    resources::{ResourceLease, ResourceRegistry},
    stage::NodeKind,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

// Engine contracts use a deterministic host; real codec/mixer tests live in
// reel-media and reel-player and do not require a graphical device.
struct Entry {
    state: VideoPlaybackState,
    frame: bool,
}
struct Backend {
    entries: BTreeMap<MediaId, Entry>,
    next: u64,
    frame: ResourceLease,
    closed: bool,
    release: VecDeque<Result<bool, String>>,
}
impl Backend {
    fn new() -> Self {
        #[derive(Debug)]
        struct Planes;
        impl Yuv420Storage for Planes {
            fn plane(&self, i: usize) -> &[u8] {
                if i == 0 { &[16; 4] } else { &[128] }
            }
        }
        let mut registry = ResourceRegistry::new(4, 16 << 10).unwrap();
        let image = Yuv420Image::new(
            [2, 2],
            YuvColor {
                matrix: YuvMatrix::Bt709,
                full_range: false,
                transfer: YuvTransfer::Bt709,
            },
            Arc::new(Planes),
        )
        .unwrap();
        let handle = registry
            .register_yuv420(
                ResourceVersion {
                    key: AssetKey("frame".into()),
                    version: ContentVersion([1; 32]),
                },
                image,
            )
            .unwrap();
        let frame = registry.acquire(handle).unwrap();
        registry.release(handle);
        Self {
            entries: BTreeMap::new(),
            next: 0,
            frame,
            closed: false,
            release: VecDeque::new(),
        }
    }
}
impl MediaBackend for Backend {
    fn commit_audio(&mut self, _: MediaId) {}
    fn play_audio(&mut self, _: crate::audio::AudioRequest, _: bool) -> Result<MediaId, String> {
        Err("no audio fixture".into())
    }
    fn play_video(&mut self, request: VideoRequest, paused: bool) -> Result<MediaId, String> {
        // Replacing a node must release the previous transport even before
        // the old activity publishes its result to script.
        if !self.entries.is_empty() {
            return Err("the single video slot is still in use".into());
        }
        self.restore_video(VideoPlaybackState {
            position: request.start_position,
            request,
            paused,
            result: None,
        })
    }
    fn restore_video(&mut self, state: VideoPlaybackState) -> Result<MediaId, String> {
        self.next += 1;
        let id = MediaId(self.next);
        self.entries.insert(id, Entry { state, frame: true });
        Ok(id)
    }
    fn snapshot(&self, id: MediaId) -> Result<MediaPlayback, String> {
        Ok(MediaPlayback::Video(self.entries[&id].state.clone()))
    }
    fn position(&self, id: MediaId) -> Option<Duration> {
        self.entries.get(&id).map(|e| e.state.position)
    }
    fn command(&mut self, id: MediaId, cmd: MediaCommand) -> Result<(), String> {
        let entry = self.entries.get_mut(&id).unwrap();
        match cmd {
            MediaCommand::Seek(t) => {
                entry.state.position = t;
                entry.frame = true;
            }
            MediaCommand::Pause => entry.state.paused = true,
            MediaCommand::Resume => entry.state.paused = false,
            MediaCommand::Rate { value, duration } => {
                entry.state.request.set_rate(value, duration)?
            }
            MediaCommand::Stop => entry.state.result = Some(MediaResult::Stopped),
            MediaCommand::Finish if !entry.state.request.looping => {
                entry.state.position = entry
                    .state
                    .request
                    .end_position
                    .unwrap_or(Duration::from_secs(1));
                entry.state.result = Some(MediaResult::Completed);
                entry.frame = true;
            }
            _ => return Err("unsupported fixture command".into()),
        }
        Ok(())
    }
    fn take_video_frame(&mut self, id: MediaId) -> Option<ResourceLease> {
        let entry = self.entries.get_mut(&id)?;
        std::mem::take(&mut entry.frame).then(|| self.frame.clone())
    }
    fn group_volume(
        &mut self,
        _: Option<crate::audio::AudioGroup>,
        _: f64,
        _: Duration,
    ) -> Result<(), String> {
        Ok(())
    }
    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion> {
        Some(
            self.entries
                .remove(&id)?
                .state
                .into_completion(reason.into()),
        )
    }
    fn maintain(&mut self, elapsed: Duration) {
        for entry in self.entries.values_mut() {
            if entry.state.paused || entry.state.result.is_some() || elapsed.is_zero() {
                continue;
            }
            entry.state.position += elapsed.mul_f64(entry.state.request.rate.into());
            let end = entry
                .state
                .request
                .end_position
                .unwrap_or(Duration::from_secs(1));
            if entry.state.position >= end && !entry.state.request.looping {
                entry.state.position = end;
                entry.state.result = Some(MediaResult::Completed);
            }
            entry.frame = true;
        }
    }
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let result = self.entries.get_mut(&id)?.state.result.take()?;
        Some(self.entries.remove(&id)?.state.into_completion(result))
    }
    fn poll_after(&self) -> Option<Duration> {
        (!self.entries.is_empty()).then_some(Duration::from_millis(16))
    }
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
    fn close(&mut self) {
        assert!(!self.closed);
        self.closed = true;
        self.entries.clear();
    }
    fn poll_cleanup(&mut self) -> Result<bool, String> {
        assert!(self.closed);
        self.release.pop_front().unwrap_or(Ok(true))
    }
}

#[test]
fn failed_media_release_keeps_its_owner_while_vm_retirement_progresses() {
    let source = r#"fn opening() { stage.replace(text("retiring")); await completion(); }"#;
    let (mut session, mut vm) = models::prepared(source, true);
    let mut backend = Backend::new();
    backend.release = [Err("release failed".into()), Ok(false), Ok(true)].into();
    vm.set_media(Box::new(backend)).unwrap();
    models::drive(&mut vm, &mut session, false);
    let owner = session.root_owner();
    let unclaimed = session.create_owner().unwrap();
    let budget = SessionBudget::RetryMinimum(SliceBudget::default());

    vm.revoke(&mut session).unwrap();
    assert_eq!(
        session.owner_lifecycle(unclaimed),
        Some(OwnerLifecycle::Retired)
    );
    assert!(matches!(
        vm.cleanup_step(&mut session, 1, budget, || 0),
        Err(AdapterError::Asset(_))
    ));
    let progress = session.owner_retirement(owner).unwrap();
    assert_eq!(progress.root_cursor, 1);
    assert!(progress.external_resources_pending);

    vm.revoke(&mut session).unwrap();
    vm.cleanup_step(&mut session, u32::MAX, budget, || 0)
        .unwrap();
    assert!(vm.cleanup_pending());
    assert_eq!(
        session.owner_lifecycle(owner),
        Some(OwnerLifecycle::Revoked)
    );
    assert!(vm.task().is_none());
    assert_eq!(vm.cleanup_step(&mut session, 1, budget, || 0).unwrap(), 0);
    assert_eq!(
        session.owner_lifecycle(owner),
        Some(OwnerLifecycle::Retired)
    );
    assert!(!vm.cleanup_pending());
}

fn pump(vm: &mut SessionVm, session: &mut Session) {
    for _ in 0..50 {
        box_style::drive(vm, session);
        let media = vm.maintain_media().unwrap();
        let sampled = vm.advance_time(session, vm.logical_time(), 64).unwrap();
        if !media && !sampled.woke {
            return;
        }
    }
    panic!("media failed to settle");
}
fn advance(vm: &mut SessionVm, session: &mut Session) {
    reveal_and_advance(session);
    pump(vm, session);
}
fn has_frame(vm: &SessionVm) -> bool {
    vm.stage()
        .nodes()
        .any(|n| matches!(&n.kind, NodeKind::Image { source, .. } if source.lease().is_some()))
}
#[test]
fn terminal_video_collected_before_publication_retains_its_picture() {
    for encoded in [false, true] {
        let source = r#"fn opening(){
            let movie=video("movie.mp4",width:32,height:18); stage.replace(movie);
            let playing=movie.play(); narrator("playing");
            if await playing!="Completed" || playing.position()!=1 {throw "terminal position or result";}
            narrator("done");
        }"#;
        let (mut session, mut vm) = models::prepared(source, encoded);
        vm.set_media(Box::new(Backend::new())).unwrap();
        pump(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 2., 16);
        vm.maintain_media().unwrap();
        assert_eq!(vm.media_poll_after(), Some(Duration::ZERO));
        advance(&mut vm, &mut session);
        assert!(has_frame(&vm));
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="done")
        );
    }
}

#[test]
fn video_alpha_layout_binds_and_configures_from_source_and_asb() {
    use reel_ui::frame::ImageAlphaLayout;
    let source = r#"fn opening() {
        let settings = model({alpha: "top_bottom"});
        let movie = video("movie.mp4", alpha_layout: bind(settings.alpha), source_rect: (0, 0, 1, 1));
        stage.replace(movie);
        let playing = movie.play(looping: true);
        narrator("packed");
        settings.alpha = "native";
        narrator("native");
        let _ = movie.with(alpha_layout: "top_bottom");
        let mut rejected = false;
        try { movie.alpha_layout = "invalid"; } catch error { rejected = true; }
        if !rejected || movie.alpha_layout != "top_bottom" { throw "alpha validation"; }
        narrator("configured");
    }"#;
    let layout = |vm: &SessionVm| {
        vm.stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Image {
                    alpha_layout,
                    source_rect,
                    source,
                    ..
                } => {
                    assert_eq!(
                        *source_rect,
                        Some(reel_ui::kurbo::Rect::new(0., 0., 1., 1.))
                    );
                    assert!(source.lease().is_some());
                    Some(*alpha_layout)
                }
                _ => None,
            })
            .unwrap()
    };
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        vm.set_media(Box::new(Backend::new())).unwrap();
        pump(&mut vm, &mut session);
        assert_eq!(layout(&vm), ImageAlphaLayout::TopBottom);
        advance(&mut vm, &mut session);
        assert_eq!(layout(&vm), ImageAlphaLayout::Native);
        advance(&mut vm, &mut session);
        assert_eq!(layout(&vm), ImageAlphaLayout::TopBottom);
    }
}
#[test]
fn video_nodes_share_activity_ownership_and_keep_terminal_frames() {
    source::compile_story(
        include_str!("../../../tests/fixtures/scripts/author_video.aside"),
        "author_video",
        1,
        "main",
    )
    .unwrap();
    let code = r#"fn opening() {
        let movie = video("movie.mp4", width: 320, height: 180);
        stage.replace(movie);
        let a = movie.play(start: 0.2, end: 0.8, rate: 0.25);
        let waiter = spawn(|| await a); waiter.cancel();
        narrator("playing");
        a.pause();
        if a.rate(2) != a { throw "rate result"; }
        let mut invalid = 0;
        try { a.rate(1, duration: 0.1); } catch error { invalid += 1; }
        try { a.rate(4.1); } catch error { invalid += 1; }
        try { movie.play(rate: 0); } catch error { invalid += 1; }
        if invalid != 3 { throw "invalid video rates"; }
        narrator("paused");
        a.seek(0.6);
        if a.position() != 0.6 { throw "seek position"; }
        a.resume();
        narrator("resumed");
        if await a != "Completed" || await a != "Completed" { throw "completion"; }
        narrator("finished");
        if a.position() != 0.8 { throw "terminal position"; }
        let looping = movie.play(looping: true);
        let mut rejected = false;
        try { looping.finish(); } catch error { rejected = true; }
        if !rejected { throw "infinite finish"; }
        let replacement = movie.play();
        if await looping != "Stopped" { throw "replacement"; }
        replacement.finish();
        if await replacement != "Completed" { throw "finish"; }
        let retired = movie.play();
        movie.remove();
        let mut cancelled = false;
        try { await retired; } catch error { cancelled = true; }
        if !cancelled { throw "node owner"; }
        let video2 = video("second.mp4"); stage.replace(video2);
        let owner = stack();
        let owned = video2.play(owner: owner); owner.remove();
        cancelled = false;
        try { await owned; } catch error { cancelled = true; }
        if !cancelled { throw "explicit owner"; }
        stage.replace(text("passed"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        vm.set_media(Box::new(Backend::new())).unwrap();
        pump(&mut vm, &mut session);
        assert!(has_frame(&vm));
        collect(&mut vm);
        if encoded {
            assert!(has_frame(&vm));
        }
        advance(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 10., 16);
        pump(&mut vm, &mut session);
        advance(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 10.3, 16);
        pump(&mut vm, &mut session);
        advance(&mut vm, &mut session);
        assert!(has_frame(&vm));
        advance(&mut vm, &mut session);
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text("passed".into()))
        );
        collect(&mut vm);
        vm.sync_stage(&session).unwrap();
        vm.maintain_media().unwrap();
        assert!(!vm.media.active());
    }
}

#[test]
fn reparent_preserves_video_transport_until_new_parent_retires() {
    let code = r#"fn opening() {
        let movie = video("movie.mp4", width: 320, height: 180);
        let first = stack { movie; };
        let second = stack();
        stage.replace(row { first; second; });
        let playing = movie.play(start: 0.2, end: 0.8, owner: movie);
        narrator("before");
        let moved = movie.reparent(second);
        if moved != movie { throw "changed video identity"; }
        first.remove();
        narrator("after");
        if playing.position() < 0.3 { throw "transport restarted"; }
        playing.finish();
        if await playing != "Completed" { throw "lost original transport"; }
        let next = movie.play(owner: movie);
        second.remove();
        let mut cancelled = false;
        try { await next; } catch error { cancelled = true; }
        if !cancelled { throw "new parent did not retire media"; }
        stage.replace(text("passed"));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        vm.set_media(Box::new(Backend::new())).unwrap();
        pump(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 0.2, 16);
        pump(&mut vm, &mut session);
        advance(&mut vm, &mut session);
        collect(&mut vm);
        vm.sync_stage(&session).unwrap();
        assert!(has_frame(&vm));
        assert!(vm.media.active());
        advance(&mut vm, &mut session);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("passed".into()))
        );
        collect(&mut vm);
        vm.maintain_media().unwrap();
        assert!(!vm.media.active());
    }
}
