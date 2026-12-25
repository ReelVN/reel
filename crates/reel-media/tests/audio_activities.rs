use reel_core::{
    budget::BudgetPool,
    clock::MonoTime,
    identity::{AssetKey, ContentVersion, Epoch, OwnerId, ResourceVersion, Scope, SessionId},
    result::RejectCode,
    wake::WakeSignal,
};
use reel_media::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn scope(owner: u64) -> Scope {
    Scope::Session {
        session_id: SessionId(1),
        epoch: Epoch(2),
        owner_id: OwnerId(owner),
    }
}
struct Rig {
    reclaim: AudioReclaimService,
    output: OfflineOutput,
    activities: Option<AudioActivityService>,
    pool: BudgetPool,
    wake: WakeSignal,
    control_wakes: Arc<AtomicUsize>,
}
impl Rig {
    fn new(slots: u32) -> Self {
        Self::with_mixer_capacity(slots, 64)
    }
    fn with_mixer_capacity(slots: u32, max_sounds: usize) -> Self {
        let control_wakes = Arc::new(AtomicUsize::new(0));
        let count = control_wakes.clone();
        let control_thread = std::thread::current().id();
        let wake = WakeSignal::new(move || {
            if std::thread::current().id() == control_thread {
                count.fetch_add(1, Ordering::Relaxed);
            }
        });
        let reclaim = AudioReclaimService::new(ReclaimLimits::default(), wake.clone()).unwrap();
        let mut output = OfflineOutput::new(
            AudioDeviceConfig {
                sample_rate_hz: 48_000,
                sample_format: SampleFormat::F32,
                layout: ChannelLayout::Stereo,
            },
            wake.clone(),
        )
        .unwrap();
        let format = output.configure(AudioRequest::default()).unwrap();
        let mixer = KiraMixer::new(
            &format,
            MixerLimits {
                max_sounds,
                ..MixerLimits::default()
            },
            &reclaim,
        )
        .unwrap();
        let mut activities = AudioActivityService::new(mixer, slots, MediaEpoch(7), wake.clone())
            .ok()
            .unwrap();
        assert!(output.start(activities.take_fill().unwrap()).is_ok());
        assert!(activities.take_fill().is_none());
        Self {
            reclaim,
            output,
            activities: Some(activities),
            wake,
            control_wakes,
            pool: BudgetPool::new(1_000_000),
        }
    }
    fn service(&mut self) -> &mut AudioActivityService {
        self.activities.as_mut().unwrap()
    }
    fn request(&mut self, owner: u64, looping: bool) -> AudioActivityRequest {
        let sound =
            DecodedSound::new(48_000, vec![Frame::new(0.25, -0.25); 64], &self.pool).unwrap();
        AudioActivityRequest {
            epoch: MediaEpoch(7),
            scope: scope(owner),
            resource: ResourceVersion {
                key: AssetKey("tone".into()),
                version: ContentVersion([9; 32]),
            },
            group: AudioGroup::Voice,
            sound: if looping { sound.looping() } else { sound },
        }
    }
    fn play(&mut self, owner: u64, looping: bool) -> MediaId {
        let request = self.request(owner, looping);
        self.service().play(request).unwrap()
    }
    fn render(&mut self) {
        self.output.render(
            &mut [0.0f32; 1024],
            CallbackTiming {
                now: MonoTime(1),
                latency_frames: Some(500),
                uncertainty_frames: None,
            },
        );
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.output.stop().unwrap();
        drop(self.activities.take());
        self.reclaim.drain_and_join().unwrap();
        assert_eq!(
            self.pool.usage().bytes,
            0,
            "accepted PCM releases through worker"
        );
    }
}

#[test]
fn content_terminal_once_without_claiming_presentation_and_without_vector_growth() {
    let mut rig = Rig::new(257);
    let id = rig.play(3, false);
    rig.render();
    // The controlled output has submitted a block but has presented none of it.
    assert_eq!(rig.output.clock_observation().presented_frames(), Some(0));
    rig.service().maintain(257, 1);
    assert!(matches!(
        rig.service().snapshot(id).unwrap().terminal,
        Some(AudioActivityTerminal::Completed { .. })
    ));
    assert!(!rig.service().stop(id));
    let mut no_capacity = Vec::new();
    let p = rig.service().drain(&mut no_capacity, 257, |_, _, _| true);
    assert_eq!(p.inspected, 257);
    assert!(!p.needs_turn);
    assert_eq!(no_capacity.capacity(), 0);
    let mut out = Vec::with_capacity(1);
    rig.service().drain(&mut out, 257, |_, _, _| true);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, id);
    assert_eq!(out[0].scope, scope(3));
    out.clear();
    rig.service().maintain(257, 1);
    rig.service().drain(&mut out, 257, |_, _, _| true);
    assert!(out.is_empty());
}

#[test]
fn draining_a_terminal_releases_its_slot_while_the_mixer_still_owns_pcm() {
    let mut rig = Rig::new(1);
    let first = rig.play(1, true);
    assert!(rig.service().stop(first));
    let request = rig.request(1, false);
    let ptr = request.resource.key.0.as_ptr();
    let bytes = request.sound.resident_bytes();
    let rejected = rig.service().play(request).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    assert_eq!(rejected.request.resource.key.0.as_ptr(), ptr);
    assert_eq!(rejected.request.sound.resident_bytes(), bytes);
    assert_eq!(rejected.request.scope, scope(1));
    let mut events = Vec::with_capacity(1);
    rig.service().drain(&mut events, 1, |_, _, _| true);
    assert_eq!(rig.service().occupied(), 0);
    let next = rig.service().play(rejected.request).unwrap();
    assert_ne!(first, next);
    assert_eq!(rig.pool.usage().bytes, 2 * bytes);
    assert_eq!(
        events[0].terminal,
        AudioActivityTerminal::Stopped {
            position_seconds: 0.0
        }
    );
}

#[test]
fn owner_sweep_is_bounded_preserves_prior_terminal_and_filters_revoked_results() {
    let mut rig = Rig::new(4);
    let a = rig.play(1, true);
    let b = rig.play(2, true);
    let c = rig.play(1, true);
    rig.service().stop(c);
    let mut cancel = AudioOwnerCancellation::new(scope(1));
    assert_eq!(rig.service().cancel_owner(&mut cancel, 0).inspected, 0);
    for i in 0..4 {
        let p = rig.service().cancel_owner(&mut cancel, 1);
        assert_eq!(p.inspected, 1);
        assert_eq!(p.needs_turn, i != 3);
    }
    assert_eq!(rig.service().cancel_owner(&mut cancel, 1).inspected, 0);
    assert_eq!(
        rig.service().snapshot(a).unwrap().terminal,
        Some(AudioActivityTerminal::Cancelled)
    );
    assert!(rig.service().snapshot(b).unwrap().terminal.is_none());
    assert!(matches!(
        rig.service().snapshot(c).unwrap().terminal,
        Some(AudioActivityTerminal::Stopped { .. })
    ));
    let mut events = Vec::with_capacity(4);
    for _ in 0..4 {
        rig.service().drain(&mut events, 1, |_, _, s| s == scope(2));
    }
    assert!(events.is_empty());
    assert_eq!(rig.service().occupied(), 1);
    assert!(rig.service().snapshot(a).is_none());
    assert!(rig.service().snapshot(c).is_none());
}

#[test]
fn epoch_fault_preserves_settled_terminal_and_fails_live_activity_once() {
    let mut rig = Rig::new(3);
    let old = rig.play(1, true);
    rig.service().stop(old);
    let active = rig.play(1, true);
    rig.output.stop().unwrap();
    let epoch = rig
        .service()
        .fail_output(AudioErrorKind::ReconfigureRequired)
        .unwrap();
    assert_eq!(epoch, MediaEpoch(8));
    assert_eq!(
        rig.service().announce(active, 1).unwrap_err().kind,
        AudioErrorKind::Unavailable
    );
    let incoming = rig.request(1, false).sound;
    let bytes = incoming.resident_bytes();
    let rejected = rig.service().queue(active, 1, incoming).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Unavailable);
    assert_eq!(rejected.request.resident_bytes(), bytes);
    assert_eq!(
        rig.service()
            .fail_output(AudioErrorKind::DeviceFailure)
            .unwrap(),
        epoch
    );
    for _ in 0..3 {
        assert!(rig.service().maintain(1, 1).activities.inspected <= 1);
    }
    let mut events = Vec::with_capacity(3);
    for _ in 0..3 {
        rig.service().drain(&mut events, 1, |_, _, _| true);
    }
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, old);
    assert_eq!(events[0].epoch, MediaEpoch(7));
    assert_eq!(
        events[0].terminal,
        AudioActivityTerminal::Stopped {
            position_seconds: 0.0
        }
    );
    assert_eq!(events[1].id, active);
    assert_eq!(events[1].epoch, MediaEpoch(7));
    assert_eq!(
        events[1].terminal,
        AudioActivityTerminal::Failed(AudioErrorKind::ReconfigureRequired)
    );
    let request = rig.request(1, false);
    let rejected = rig.service().play(request).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Unavailable);
    drop(rejected);
    events.clear();
    rig.service().maintain(3, 3);
    rig.service().drain(&mut events, 3, |_, _, _| true);
    assert!(events.is_empty());
}

#[test]
fn small_quota_scans_finish_and_suspend_retains_logical_position() {
    let mut rig = Rig::new(4);
    let mut request = rig.request(1, false);
    request.sound =
        DecodedSound::new(48_000, vec![Frame::new(0.25, -0.25); 4800], &rig.pool).unwrap();
    let id = rig.service().play(request).unwrap();
    rig.render();
    rig.output.suspend().unwrap();
    let position = rig.service().snapshot(id).unwrap().position_seconds;
    rig.render();
    assert_eq!(
        rig.service().snapshot(id).unwrap().position_seconds,
        position
    );
    let mut events = Vec::with_capacity(1);
    for i in 0..4 {
        rig.wake.acknowledge();
        let p = rig.service().maintain(1, 1);
        assert_eq!(p.activities.needs_turn, i != 3);
        let p = rig.service().drain(&mut events, 1, |_, _, _| true);
        assert_eq!(p.needs_turn, i != 3);
    }
    assert!(events.is_empty());
    rig.service()
        .set_volume_db(id, -6.0, std::time::Duration::ZERO)
        .unwrap();
    assert_eq!(rig.service().snapshot(id).unwrap().volume_db, -6.0);
    assert!(
        rig.service()
            .set_volume_db(id, f32::NAN, std::time::Duration::ZERO)
            .is_err()
    );
    rig.output.resume().unwrap();
    rig.render();
    assert_ne!(
        rig.service().snapshot(id).unwrap().position_seconds,
        position
    );
}

#[test]
fn cancellation_matches_complete_scope_and_stale_drain_needs_no_destination_space() {
    let mut rig = Rig::new(4);
    let cancelled = rig.play(1, true);
    let mut request = rig.request(1, true);
    request.scope = Scope::Session {
        session_id: SessionId(1),
        epoch: Epoch(3),
        owner_id: OwnerId(1),
    };
    let newer_session = rig.service().play(request).unwrap();
    let mut request = rig.request(1, true);
    request.scope = Scope::Process;
    let process = rig.service().play(request).unwrap();
    rig.wake.acknowledge();
    let mut cancel = AudioOwnerCancellation::new(scope(1));
    rig.service().cancel_owner(&mut cancel, 4);
    assert!(rig.wake.is_pending());
    assert!(
        rig.service()
            .snapshot(newer_session)
            .unwrap()
            .terminal
            .is_none()
    );
    assert!(rig.service().snapshot(process).unwrap().terminal.is_none());
    let mut out = Vec::new();
    rig.service().drain(&mut out, 4, |_, _, _| false);
    assert!(rig.service().snapshot(cancelled).is_none());
    assert_eq!(rig.service().occupied(), 2);
    assert_eq!(out.capacity(), 0);
    assert!(rig.service().poll_after().is_some());
    rig.service().stop(newer_session);
    rig.service().stop(process);
    assert!(rig.service().poll_after().is_none());
    rig.service().drain(&mut out, 4, |_, _, _| false);
    assert_eq!(rig.service().occupied(), 0);
}

#[test]
fn queue_releases_consumed_pcm_before_the_last_segment_stops() {
    let mut rig = Rig::with_mixer_capacity(4, 4);
    let request = rig.request(1, false);
    let id = rig.service().play_held(request).unwrap();
    rig.service().announce(id, 2).unwrap();
    let second = rig.request(1, false).sound;
    let third = rig.request(1, true).sound;
    rig.service().queue(id, 1, second).unwrap();
    rig.service().queue(id, 2, third).unwrap();
    assert_eq!(rig.pool.usage().bytes, 3 * 512);
    rig.service().start(id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while rig.pool.usage().bytes != 512 || rig.service().snapshot(id).unwrap().item != 2 {
        rig.render();
        rig.service().maintain(4, 4);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let state = rig.service().snapshot(id).unwrap();
    assert_eq!(state.item, 2);
    assert!(state.terminal.is_none());
    rig.service()
        .cancel_owner(&mut AudioOwnerCancellation::new(scope(1)), 4);
    assert!(rig.service().announce(id, 3).is_err());
    let mut discarded = Vec::new();
    while rig.pool.usage().bytes != 0 {
        rig.render();
        rig.service().maintain(4, 4);
        rig.service().drain(&mut discarded, 4, |_, _, _| false);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(rig.pool.usage().bytes, 0);
}

#[test]
fn mixer_rejection_preserves_the_request_and_activity_capacity() {
    let mut rig = Rig::with_mixer_capacity(3, 1);
    rig.play(1, true);
    let request = rig.request(2, false);
    let key_pointer = request.resource.key.0.as_ptr();
    let pcm_bytes = request.sound.resident_bytes();
    let rejected = rig.service().play(request).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    assert_eq!(rejected.request.resource.key.0.as_ptr(), key_pointer);
    assert_eq!(rejected.request.sound.resident_bytes(), pcm_bytes);
    assert_eq!(rig.service().occupied(), 1);
    assert_eq!(
        rig.pool.usage().bytes,
        2 * pcm_bytes,
        "rejection still owns its original PCM"
    );
    drop(rejected);
}

#[test]
fn observed_output_failure_precedes_later_stop_and_volume_commands() {
    let mut rig = Rig::new(2);
    let id = rig.play(1, true);
    rig.output.stop().unwrap();
    rig.service()
        .fail_output(AudioErrorKind::DeviceFailure)
        .unwrap();
    assert!(
        rig.service()
            .set_volume_db(id, -3.0, std::time::Duration::ZERO)
            .is_err()
    );
    assert!(rig.service().stop(id));
    assert!(!rig.service().stop(id));
    let mut events = Vec::with_capacity(1);
    rig.service().drain(&mut events, 2, |_, _, _| true);
    assert_eq!(events[0].epoch, MediaEpoch(7));
    assert_eq!(
        events[0].terminal,
        AudioActivityTerminal::Failed(AudioErrorKind::DeviceFailure)
    );
}

#[test]
fn completed_before_fault_survives_backpressure_and_exact_wait_validation_once() {
    let mut rig = Rig::new(2);
    let id = rig.play(1, false);
    rig.render();
    rig.service().maintain(2, 1);
    let terminal = rig.service().snapshot(id).unwrap().terminal.unwrap();
    assert!(matches!(terminal, AudioActivityTerminal::Completed { .. }));
    rig.output.stop().unwrap();
    rig.service()
        .fail_output(AudioErrorKind::DeviceFailure)
        .unwrap();
    let mut full = Vec::new();
    let exact =
        |actual_id, epoch, owner| actual_id == id && epoch == MediaEpoch(7) && owner == scope(1);
    assert!(!rig.service().drain(&mut full, 2, exact).needs_turn);
    assert_eq!(rig.service().snapshot(id).unwrap().terminal, Some(terminal));
    let mut events = Vec::with_capacity(1);
    rig.service().drain(&mut events, 2, exact);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].terminal, terminal);
    assert_eq!(events[0].epoch, MediaEpoch(7));
    events.clear();
    rig.service().maintain(2, 1);
    rig.service().drain(&mut events, 2, exact);
    assert!(events.is_empty());
}

#[test]
fn stale_exact_wait_is_disposed_without_discarding_another_live_old_epoch_wait() {
    let mut rig = Rig::new(2);
    let stale = rig.play(1, true);
    let live = rig.play(1, true);
    rig.service().stop(stale);
    rig.service().stop(live);
    rig.output.stop().unwrap();
    rig.service()
        .fail_output(AudioErrorKind::DeviceFailure)
        .unwrap();
    let mut events = Vec::with_capacity(1);
    rig.service().drain(&mut events, 2, |id, epoch, owner| {
        id == live && epoch == MediaEpoch(7) && owner == scope(1)
    });
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, live);
    assert_eq!(rig.service().occupied(), 0);
}

#[test]
fn full_destination_cannot_starve_cancelled_slots_or_self_wake_after_a_scan() {
    let mut rig = Rig::new(2);
    let blocked = rig.play(1, true);
    let cancelled = rig.play(2, true);
    rig.service().stop(blocked);
    rig.service()
        .cancel_owner(&mut AudioOwnerCancellation::new(scope(2)), 2);
    let mut out = Vec::new();
    for round in 0..8 {
        rig.wake.acknowledge();
        let notifications = rig.control_wakes.load(Ordering::Relaxed);
        let progress = rig.service().drain(&mut out, 1, |_, _, _| true);
        if round % 2 == 1 {
            assert_eq!(rig.control_wakes.load(Ordering::Relaxed), notifications);
        }
        assert_eq!(progress.inspected, 1);
        assert_eq!(progress.needs_turn, round % 2 == 0);
        if round >= 1 {
            assert!(rig.service().snapshot(cancelled).is_none());
        }
        assert!(rig.service().snapshot(blocked).is_some());
    }
    assert!(rig.service().poll_after().is_none());
    out.reserve_exact(1); // Consumer makes space and explicitly schedules drain.
    for _ in 0..2 {
        rig.service().drain(&mut out, 1, |_, _, _| true);
    }
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, blocked);
    assert_eq!(rig.service().occupied(), 0);
}

#[test]
fn faded_stop_waits_for_consumption_and_pause_or_failure_cannot_strand_it() {
    use std::time::Duration;
    let mut rig = Rig::new(4);
    let id = rig.play(1, true);
    rig.render();
    rig.service().fade_out(id, Duration::from_millis(100));
    for _ in 0..100 {
        rig.service().maintain(64, 64);
    }
    assert!(
        rig.service().snapshot(id).unwrap().terminal.is_none(),
        "control polling must not advance audio time"
    );
    for _ in 0..3 {
        rig.render();
        rig.service().maintain(64, 64);
    }
    assert!(rig.service().snapshot(id).unwrap().terminal.is_none());
    for _ in 0..10 {
        rig.render();
        rig.service().maintain(64, 64);
    }
    assert!(matches!(
        rig.service().snapshot(id).unwrap().terminal,
        Some(AudioActivityTerminal::Stopped { .. })
    ));
    assert!(!rig.service().stop(id), "terminal is immutable");

    let paused = rig.play(1, true);
    rig.render();
    rig.service().fade_out(paused, Duration::from_secs(10));
    rig.service().pause(paused);
    assert!(matches!(
        rig.service().snapshot(paused).unwrap().terminal,
        Some(AudioActivityTerminal::Stopped { .. })
    ));
    rig.service().resume(paused);
    assert!(matches!(
        rig.service().snapshot(paused).unwrap().terminal,
        Some(AudioActivityTerminal::Stopped { .. })
    ));

    let failed = rig.play(1, true);
    rig.render();
    rig.service().fade_out(failed, Duration::from_secs(10));
    rig.service()
        .fail_output(AudioErrorKind::DeviceFailure)
        .unwrap();
    rig.service().maintain(64, 64);
    assert_eq!(
        rig.service().snapshot(failed).unwrap().terminal,
        Some(AudioActivityTerminal::Failed(AudioErrorKind::DeviceFailure))
    );
}
