use super::*;
fn state(output: &Output) -> AudioState {
    output.status().state
}
fn expire(player: &mut MediaPlayer) {
    player.audio.expire_idle_grace();
}
fn drain(player: &mut MediaPlayer, output: &Output) {
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        player.audio.live_sources() == 0
    });
}
#[test]
fn silent_session_and_paused_preparation_keep_native_output_unstarted() {
    let (mut player, output) = rig();
    for _ in 0..8 {
        player.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.);
    }
    assert_eq!(state(&output), AudioState::Stopped);
    assert_eq!(output.clock_observation().generated_frames, 0);
    let id = player.play_audio(request(true), true).unwrap();
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        matches!(
            player.entries[&id].phase,
            Phase::Preparing(Preparation::Ready(_))
        )
    });
    player.suspend();
    player.resume();
    assert_eq!(state(&output), AudioState::Stopped);
    player.command(id, MediaCommand::Resume).unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    assert_eq!(state(&output), AudioState::Running);
    player.retire(id, MediaRetirement::Cancelled);
    drain(&mut player, &output);
}
#[test]
fn paused_sleep_waits_past_an_inflight_callback_and_new_play_rearms_after_system_resume() {
    let (mut player, output) = rig();
    let id = player.play_audio(request(true), false).unwrap();
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    player.command(id, MediaCommand::Pause).unwrap();
    expire(&mut player);
    player.maintain(Duration::ZERO);
    assert_eq!(
        state(&output),
        AudioState::Running,
        "no post-command callback yet"
    );
    output.render();
    player.maintain(Duration::ZERO);
    let position = player.position(id).unwrap();
    assert_eq!(
        state(&output),
        AudioState::Running,
        "one short callback can still precede command observation"
    );
    until(|| {
        assert_eq!(output.render(), 0.);
        player.maintain(Duration::ZERO);
        state(&output) == AudioState::Suspended
    });
    assert_eq!(player.position(id), Some(position));
    let epoch = output.status().output_epoch;
    player.suspend();
    player.resume();
    assert_eq!(
        state(&output),
        AudioState::Suspended,
        "system resume preserves all-paused idle state"
    );
    let next = player.play_audio(request(false), false).unwrap();
    player.commit_audio(next);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    assert_eq!(player.position(id), Some(position));
    assert_eq!(output.status().output_epoch, epoch);
    player.retire(next, MediaRetirement::Cancelled);
    player.command(id, MediaCommand::Resume).unwrap();
    until(|| output.render() > 0.1);
    player.retire(id, MediaRetirement::Cancelled);
    drain(&mut player, &output);
}
#[test]
fn system_suspend_preserves_a_running_fade_out_instead_of_business_stopping_it() {
    let (mut player, output) = rig();
    let id = player.play_audio(request(true), false).unwrap();
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    player
        .command(id, MediaCommand::FadeOut(Duration::from_millis(100)))
        .unwrap();
    player.suspend();
    for _ in 0..10 {
        player.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.);
    }
    assert!(
        player.take_result(id).is_none(),
        "system suspension must not settle the fade-out"
    );
    assert!(!player.entries[&id].paused);
    player.resume();
    let mut result = None;
    until(|| {
        output.render();
        player.maintain(Duration::ZERO);
        result = player.take_result(id);
        result.is_some()
    });
    assert_eq!(result.unwrap().result, MediaResult::Stopped);
    drain(&mut player, &output);
}
type NativeRelease = Rc<std::cell::Cell<Result<bool, &'static str>>>;

struct PendingClose {
    output: Output,
    native_closed: NativeRelease,
    fills: Arc<std::sync::Mutex<Vec<usize>>>,
    owns: bool,
}
impl AudioOutput for PendingClose {
    fn capabilities(&self) -> AudioCaps {
        self.output.capabilities()
    }
    fn configure(&mut self, request: reel_media::AudioRequest) -> Result<AudioFormat, AudioError> {
        self.output.configure(request)
    }
    fn start(&mut self, request: PcmFill) -> Result<(), reel_core::result::Rejected<PcmFill>> {
        self.fills
            .lock()
            .unwrap()
            .push((&*request as *const dyn FnMut(&mut [f32]) as *const ()) as usize);
        if self.native_closed.get() != Ok(true) {
            return Err(reel_core::result::Rejected {
                request,
                reason: reel_core::result::RejectReason::new(
                    reel_core::result::RejectCode::Busy,
                    "old native port draining",
                ),
            });
        }
        self.output.start(request)?;
        self.owns = true;
        Ok(())
    }
    fn suspend(&mut self) -> Result<(), AudioError> {
        self.output.suspend()
    }
    fn resume(&mut self) -> Result<(), AudioError> {
        self.output.resume()
    }
    fn status(&self) -> AudioStatus {
        self.output.status()
    }
    fn clock_observation(&self) -> AudioClockObservation {
        self.output.clock_observation()
    }
    fn poll_close(&mut self) -> Result<bool, AudioError> {
        Ok(self.output.status().state == AudioState::Stopped
            && (!self.owns
                || self
                    .native_closed
                    .get()
                    .map_err(|reason| AudioError::new(AudioErrorKind::DeviceFailure, reason))?))
    }
    fn stop(&mut self) -> Result<(), AudioError> {
        if self.owns && self.output.status().state != AudioState::Stopped {
            self.native_closed.set(Ok(false));
        }
        self.output.stop()
    }
}
fn pending_rig(
    native_closed: NativeRelease,
    fills: Arc<std::sync::Mutex<Vec<usize>>>,
) -> (MediaPlayer, Output) {
    let output = Output(Rc::new(RefCell::new(None)));
    let sink = output.clone();
    let player = MediaPlayer::new(
        Assets::directory(
            AssetOptions::default(),
            crate::assets::tests::fixture_directory(),
        ),
        MediaOptions::default(),
        WakeSignal::new(|| {}),
        move |wake| {
            *sink.0.borrow_mut() = Some(
                OfflineOutput::new(
                    AudioDeviceConfig {
                        sample_rate_hz: 48000,
                        sample_format: SampleFormat::F32,
                        layout: ChannelLayout::Stereo,
                    },
                    wake,
                )
                .unwrap(),
            );
            Ok(Box::new(PendingClose {
                output: sink,
                native_closed,
                fills,
                owns: false,
            }))
        },
    );
    (player, output)
}
#[test]
fn session_switch_keeps_real_close_pending_and_retries_the_identical_uncalled_fill() {
    let closed = Rc::new(std::cell::Cell::new(Ok(true)));
    let (mut old, old_output) =
        pending_rig(closed.clone(), Arc::new(std::sync::Mutex::new(Vec::new())));
    let first = old.play_audio(request(true), false).unwrap();
    old.commit_audio(first);
    until(|| {
        old.maintain(Duration::ZERO);
        old_output.render() > 0.1
    });
    old.close();
    assert_eq!(closed.get(), Ok(false));
    assert!(
        !old.poll_cleanup().unwrap(),
        "logical Stopped must not claim native release"
    );
    assert_eq!(old_output.render(), 0.);
    let fills = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut next, output) = pending_rig(closed.clone(), fills.clone());
    let second = next.play_audio(request(true), false).unwrap();
    next.commit_audio(second);
    until(|| {
        next.maintain(Duration::ZERO);
        !fills.lock().unwrap().is_empty()
    });
    for _ in 0..8 {
        next.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.);
    }
    assert!(next.audio.ready().is_ok());
    assert_eq!(next.playing.len(), 1);
    assert_eq!(output.clock_observation().generated_frames, 0);
    let original = fills.lock().unwrap()[0];
    assert!(
        fills.lock().unwrap().iter().all(|&fill| fill == original),
        "Busy must preserve the same renderer ownership"
    );
    closed.set(Ok(true));
    until(|| old.poll_cleanup().unwrap());
    until(|| {
        next.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    assert_eq!(output.status().state, AudioState::Running);
    assert_eq!(next.playing.len(), 1);
    assert!(fills.lock().unwrap().iter().all(|&fill| fill == original));
    next.close();
    assert!(!next.poll_cleanup().unwrap());
    closed.set(Ok(true));
    until(|| next.poll_cleanup().unwrap());
    assert_eq!(old.pcm_usage().bytes + next.pcm_usage().bytes, 0);
}
