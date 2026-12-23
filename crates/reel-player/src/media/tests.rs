use super::track::{Preparation, Segment, Startup};
use super::*;
use crate::{
    aside_session::{AsideSessionUi, StoryState},
    assets::AssetOptions,
    story_runtime::StoryRuntime,
};
use reel_core::budget::OwnedBytes;
use reel_engine::{
    Epoch, Session, SessionId,
    aside::{SliceBudget, VmLimits, source},
    audio::AudioLoopRegion,
};
use std::{cell::RefCell, rc::Rc, time::Instant};
mod idle;
mod rate;

#[derive(Clone)]
pub(super) struct Output(Rc<RefCell<Option<OfflineOutput>>>);
impl AudioOutput for Output {
    fn capabilities(&self) -> AudioCaps {
        self.0.borrow().as_ref().unwrap().capabilities()
    }
    fn configure(&mut self, r: reel_media::AudioRequest) -> Result<AudioFormat, AudioError> {
        self.0.borrow_mut().as_mut().unwrap().configure(r)
    }
    fn start(&mut self, fill: PcmFill) -> Result<(), reel_core::result::Rejected<PcmFill>> {
        self.0.borrow_mut().as_mut().unwrap().start(fill)
    }
    fn suspend(&mut self) -> Result<(), AudioError> {
        self.0.borrow_mut().as_mut().unwrap().suspend()
    }
    fn resume(&mut self) -> Result<(), AudioError> {
        self.0.borrow_mut().as_mut().unwrap().resume()
    }
    fn status(&self) -> AudioStatus {
        self.0.borrow().as_ref().unwrap().status()
    }
    fn clock_observation(&self) -> AudioClockObservation {
        self.0.borrow().as_ref().unwrap().clock_observation()
    }
    fn stop(&mut self) -> Result<(), AudioError> {
        self.0.borrow_mut().as_mut().unwrap().stop()
    }
}
impl Output {
    pub(super) fn render(&self) -> f32 {
        let mut pcm = [0_f32; 256];
        if let Some(output) = &mut *self.0.borrow_mut() {
            output.render(
                &mut pcm,
                CallbackTiming {
                    now: reel_core::clock::MonoTime(0),
                    latency_frames: None,
                    uncertainty_frames: None,
                },
            );
        }
        pcm.iter().map(|n| n.abs()).fold(0., f32::max)
    }
}
fn rig() -> (MediaPlayer, Output) {
    rig_at(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
        MediaOptions::default(),
    )
}
pub(super) fn rig_at(root: std::path::PathBuf, options: MediaOptions) -> (MediaPlayer, Output) {
    rig_assets(
        Assets::directory(
            AssetOptions::default(),
            reel_package::resource_target::ResourceTarget::default().directory(root),
        ),
        options,
    )
}
fn rig_assets(assets: Assets, options: MediaOptions) -> (MediaPlayer, Output) {
    let output = Output(Rc::new(RefCell::new(None)));
    let sink = output.clone();
    let player = MediaPlayer::new(assets, options, WakeSignal::new(|| {}), move |wake| {
        *sink.0.borrow_mut() = Some(
            OfflineOutput::new(
                AudioDeviceConfig {
                    sample_rate_hz: 48_000,
                    sample_format: SampleFormat::F32,
                    layout: ChannelLayout::Stereo,
                },
                wake,
            )
            .map_err(|e| e.to_string())?,
        );
        Ok(Box::new(sink))
    });
    (player, output)
}
#[track_caller]
pub(super) fn until(mut step: impl FnMut() -> bool) {
    let start = Instant::now();
    while !step() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "audio progress stalled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
pub(super) fn request(looping: bool) -> AudioRequest {
    AudioRequest {
        rate: Default::default(),
        source: "assets/chime.wav".into(),
        loop_region: looping.then(AudioLoopRegion::default),
        volume: 1.,
        group: AudioGroup::Effects,
        pan: 0.,
        fade_in: Duration::ZERO,
        start_position: Duration::ZERO,
        end_position: None,
    }
}

#[test]
fn initially_paused_audio_prepares_seeks_and_resumes_before_or_after_decode() {
    for resume_early in [false, true] {
        let (mut player, output) = rig();
        let id = player.play_audio(request(false), true).unwrap();
        player.commit_audio(id);
        assert!(player.entries[&id].paused);
        player
            .command(id, MediaCommand::Seek(Duration::from_millis(50)))
            .unwrap();
        if resume_early {
            player.command(id, MediaCommand::Resume).unwrap();
        } else {
            until(|| {
                player.maintain(Duration::from_secs(1));
                assert_eq!(output.render(), 0.);
                assert_eq!(player.position(id), Some(Duration::from_millis(50)));
                matches!(
                    player.entries[&id].phase,
                    Phase::Preparing(Preparation::Ready(_))
                )
            });
            assert!(player.entries[&id].paused);
            assert!(!player.started(id).unwrap());
            for _ in 0..120 {
                player.maintain(Duration::from_millis(16));
                assert_eq!(output.render(), 0.);
            }
            assert_eq!(player.position(id), Some(Duration::from_millis(50)));
            player.command(id, MediaCommand::Resume).unwrap();
        }
        until(|| {
            player.maintain(Duration::from_millis(1));
            output.render() > 0.1
        });
        assert!(player.started(id).unwrap());
        player.command(id, MediaCommand::Stop).unwrap();
        until(|| {
            player.maintain(Duration::ZERO);
            output.render();
            player.take_result(id).is_some_and(|result| {
                assert_eq!(result.result, MediaResult::Stopped);
                true
            })
        });
        player.close();
        until(|| player.poll_cleanup().unwrap());
    }
}

#[test]
fn initial_batch_waits_for_commit_and_fade_keeps_only_submitted_clips() {
    use reel_core::{
        identity::{AssetKey, ContentVersion},
        test_support::{MemoryAsset, MemoryAssetIo},
    };
    let mut control = None;
    let assets = crate::assets::tests::with_reader(AssetOptions::default(), |wake| {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 8 << 20,
        };
        let pool = BudgetPool::new(BudgetCategory::CpuInput, limits);
        let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
        let bytes = include_bytes!("../../../../tests/fixtures/assets/chime.wav");
        for source in ["assets/chime.wav", "slow.wav"] {
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey(source.into()),
                    version: ContentVersion([0; 32]),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(
                        bytes.to_vec(),
                        pool.reserve(bytes.len() as u64).unwrap(),
                    )
                    .unwrap(),
                    media_type: None,
                },
            )
            .unwrap();
        }
        let io = crate::assets::tests::memory_reader::MemoryReader::new(io, wake, false, None);
        control = Some(io.control());
        Box::new(io)
    });
    let control = control.unwrap();
    let (mut player, output) = rig_assets(assets, MediaOptions::default());
    // Native play returns; allow all preparation and PCM callbacks before queue.
    let id = player.play_audio(request(false), false).unwrap();
    until(|| {
        control.lock().unwrap().complete_next_read();
        player.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.0);
        matches!(player.entries[&id].phase, Phase::Attached(_))
    });
    assert!(!player.started(id).unwrap());
    player
        .queue_audio(
            id,
            AudioQueueItem {
                source: "slow.wav".into(),
                start_position: Duration::ZERO,
                end_position: None,
                loop_region: None,
            },
        )
        .unwrap();
    // Native queue returns; repeated polling cannot close the synchronous batch.
    for _ in 0..32 {
        player.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.0);
    }
    assert_eq!(player.entries[&id].startup, Startup::Uncommitted);
    // A real task wait commits. The second read is still deliberately unresolved.
    player.commit_audio(id);
    assert_eq!(player.entries[&id].startup, Startup::Waiting(1));
    for _ in 0..32 {
        player.maintain(Duration::ZERO);
        assert_eq!(output.render(), 0.0);
    }
    assert!(!player.started(id).unwrap());
    assert_eq!(player.position(id), Some(Duration::ZERO));
    player.command(id, MediaCommand::Pause).unwrap();
    until(|| {
        control.lock().unwrap().complete_next_read();
        player.maintain(Duration::ZERO);
        player.entries[&id].queue[0].pending.is_none()
    });
    assert!(!player.started(id).unwrap());
    assert_eq!(output.render(), 0.0);
    player.command(id, MediaCommand::Resume).unwrap();
    player.maintain(Duration::ZERO);
    assert!(player.started(id).unwrap());
    assert_eq!(player.position(id), Some(Duration::ZERO));
    until(|| output.render() > 0.1);
    // The mixer owns slow.wav. The next read is still blocked when the
    // fade begins and cannot be submitted to a stopping activity.
    let late = AudioQueueItem {
        source: "assets/chime.wav".into(),
        start_position: Duration::ZERO,
        end_position: None,
        loop_region: None,
    };
    player.queue_audio(id, late.clone()).unwrap();
    player.maintain(Duration::ZERO);
    assert_eq!(player.audio_snapshot(id).unwrap().queue.len(), 2);
    player
        .command(id, MediaCommand::FadeOut(Duration::from_millis(650)))
        .unwrap();
    assert!(player.queue_audio(id, late).is_err());
    assert_eq!(player.audio_snapshot(id).unwrap().queue.len(), 1);
    until(|| {
        control.lock().unwrap().complete_next_read();
        for _ in 0..8 {
            output.render();
        }
        player.maintain(Duration::ZERO);
        matches!(player.entries[&id].phase, Phase::Done(_))
    });
    assert!(player.started(id).unwrap());
    assert_eq!(
        player.audio_snapshot(id).unwrap().request.source,
        "slow.wav"
    );
    assert_eq!(player.take_result(id).unwrap().result, MediaResult::Stopped);
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
}

#[test]
fn stopping_held_audio_preserves_unstarted_result() {
    for command in [
        MediaCommand::Stop,
        MediaCommand::FadeOut(Duration::from_millis(10)),
    ] {
        let (mut player, output) = rig();
        let id = player.play_audio(request(false), false).unwrap();
        until(|| {
            player.maintain(Duration::ZERO);
            matches!(player.entries[&id].phase, Phase::Attached(_))
        });
        player.commit_audio(id);
        player.command(id, command).unwrap();
        until(|| {
            player.maintain(Duration::ZERO);
            assert!(!player.started(id).unwrap());
            assert_eq!(output.render(), 0.0);
            player.take_result(id).is_some_and(|completion| {
                assert_eq!(completion.result, MediaResult::Stopped);
                true
            })
        });
        player.close();
        until(|| player.poll_cleanup().unwrap());
    }
}

#[test]
fn queue_preserves_current_item_remaining_order_pause_and_content_restore() {
    queue_restore(MediaOptions::default());
}

#[test]
fn streaming_queue_preserves_current_item_remaining_order_pause_and_content_restore() {
    queue_restore(MediaOptions {
        static_pcm_threshold_bytes: 0,
        stream_window_frames: 256,
        ..Default::default()
    });
}

#[test]
fn long_audio_streams_seeks_restores_and_retires_with_bounded_pcm() {
    use std::io::Write;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().to_owned();
    let source = "long.wav".to_owned();
    let mut file = std::fs::File::create(root.join(&source)).unwrap();
    let sample_rate = 22_050u32;
    let data_len = sample_rate * 34 * 2;
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(data_len + 36).to_le_bytes()).unwrap();
    // PCM, mono, 16-bit. The decoded stream exceeds the PCM budget.
    file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0").unwrap();
    file.write_all(&sample_rate.to_le_bytes()).unwrap();
    file.write_all(&(sample_rate * 2).to_le_bytes()).unwrap();
    file.write_all(b"\x02\0\x10\0data").unwrap();
    file.write_all(&data_len.to_le_bytes()).unwrap();
    let second = [0, 64].repeat(sample_rate as usize);
    for _ in 0..34 {
        file.write_all(&second).unwrap();
    }
    drop(file);
    let options = MediaOptions {
        pcm_bytes: 2 << 20,
        static_pcm_threshold_bytes: 2 << 20,
        stream_window_frames: 4096,
        ..Default::default()
    };
    let (mut first, output) = rig_at(root.clone(), options.clone());
    let mut music = request(true);
    music.source = source.clone();
    music.group = AudioGroup::Music;
    let id = first.play_audio(music, false).unwrap();
    first.commit_audio(id);
    let mut peak = 0f32;
    until(|| {
        first.maintain(Duration::ZERO);
        peak = peak.max(output.render());
        if let Phase::Done(result) = &first.entries[&id].phase {
            panic!("long track ended during startup: {result:?}");
        }
        peak > 0.
            && first
                .position(id)
                .is_some_and(|p| p > Duration::from_millis(100))
    });
    first
        .command(id, MediaCommand::Seek(Duration::from_secs(30)))
        .unwrap();
    assert_eq!(first.position(id), Some(Duration::from_secs(30)));
    until(|| {
        first.maintain(Duration::ZERO);
        output.render();
        if let Phase::Done(result) = &first.entries[&id].phase {
            panic!("long track failed seeking: {result:?}");
        }
        first
            .position(id)
            .is_some_and(|p| p > Duration::from_millis(30_050))
    });
    first.command(id, MediaCommand::Pause).unwrap();
    output.render();
    first.maintain(Duration::ZERO);
    let saved = first.audio_snapshot(id).unwrap();
    let position = saved.request.start_position;
    first.close();
    until(|| first.poll_cleanup().unwrap());
    assert_eq!(first.pcm_usage().bytes, 0);
    let first_peak = first.pcm_usage().peak_bytes;
    let (mut restored, restored_output) = rig_at(root.clone(), options.clone());
    let second = restored.play_audio(saved.request, true).unwrap();
    restored.commit_audio(second);
    until(|| {
        restored.maintain(Duration::ZERO);
        matches!(
            restored.entries[&second].phase,
            Phase::Preparing(Preparation::Ready(_))
        )
    });
    assert_eq!(restored.position(second), Some(position));
    assert_eq!(restored_output.render(), 0.);
    restored.command(second, MediaCommand::Resume).unwrap();
    until(|| {
        restored.maintain(Duration::ZERO);
        restored_output.render();
        restored
            .position(second)
            .is_some_and(|p| p > position + Duration::from_millis(20))
    });
    restored.command(second, MediaCommand::Stop).unwrap();
    restored.close();
    until(|| restored.poll_cleanup().unwrap());
    assert_eq!(restored.pcm_usage().bytes, 0);
    let (mut looping, loop_output) = rig_at(root, options);
    let mut loop_request = request(true);
    loop_request.source = source;
    loop_request.loop_region = Some(AudioLoopRegion {
        start: Duration::from_millis(100),
        end: Some(Duration::from_millis(160)),
    });
    let loop_id = looping.play_audio(loop_request, false).unwrap();
    looping.commit_audio(loop_id);
    let mut previous = Duration::ZERO;
    let mut wraps = 0;
    until(|| {
        looping.maintain(Duration::ZERO);
        loop_output.render();
        if let Phase::Done(result) = &looping.entries[&loop_id].phase {
            panic!("long track loop failed: {result:?}");
        }
        let position = looping.position(loop_id).unwrap();
        if position < previous {
            wraps += 1;
        }
        previous = position;
        wraps >= 3
    });
    looping.close();
    until(|| looping.poll_cleanup().unwrap());
    assert_eq!(looping.pcm_usage().bytes, 0);
    assert!(first_peak <= 2 << 20);
    assert!(restored.pcm_usage().peak_bytes <= 2 << 20);
}

fn queue_restore(options: MediaOptions) {
    let ms = Duration::from_millis;
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let (mut player, output) = rig_at(root.clone(), options.clone());
    let mut intro = request(false);
    intro.group = AudioGroup::Voice;
    intro.start_position = ms(200);
    intro.end_position = Some(ms(220));
    let id = player.play_audio(intro, false).unwrap();
    player
        .queue_audio(
            id,
            AudioQueueItem {
                source: "assets/chime.wav".into(),
                start_position: ms(20),
                end_position: Some(ms(100)),
                loop_region: Some(AudioLoopRegion {
                    start: ms(40),
                    end: Some(ms(90)),
                }),
            },
        )
        .unwrap();
    player
        .queue_audio(
            id,
            AudioQueueItem {
                source: "assets/chime.wav".into(),
                start_position: ms(120),
                end_position: Some(ms(180)),
                loop_region: None,
            },
        )
        .unwrap();
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        player.started(id).unwrap()
    });
    assert!(
        player.entries[&id]
            .queue
            .iter()
            .all(|segment| segment.pending.is_none()),
        "initial batch is prepared before first PCM"
    );
    assert_eq!(player.level(id), 0.);
    until(|| {
        output.render();
        player.maintain(Duration::ZERO);
        player.entries[&id].current.item == 1 && player.level(id) > 0.
    });
    player.command(id, MediaCommand::Pause).unwrap();
    assert_eq!(player.level(id), 0.);
    for _ in 0..4 {
        output.render();
    }
    let saved = player.audio_snapshot(id).unwrap();
    assert!(saved.paused);
    assert_eq!(saved.request.group, AudioGroup::Voice);
    assert!(saved.request.loop_region.is_some());
    assert_eq!(saved.request.end_position, Some(ms(100)));
    assert!((ms(20)..ms(90)).contains(&saved.request.start_position));
    assert_eq!(saved.queue.len(), 1);
    assert_eq!(saved.queue[0].start_position, ms(120));
    assert_eq!(saved.queue[0].end_position, Some(ms(180)));
    let position = saved.request.start_position;
    let (mut restored, second_output) = rig_at(root, options);
    let second = restored.play_audio(saved.request, false).unwrap();
    for item in saved.queue {
        restored.queue_audio(second, item).unwrap();
    }
    restored.commit_audio(second);
    restored.command(second, MediaCommand::Pause).unwrap();
    until(|| {
        restored.maintain(Duration::ZERO);
        matches!(
            restored.entries[&second].phase,
            Phase::Preparing(Preparation::Ready(_))
        )
    });
    assert_eq!(second_output.render(), 0.);
    assert_eq!(restored.position(second), Some(position));
    restored.command(second, MediaCommand::Resume).unwrap();
    let mut peak = 0_f32;
    until(|| {
        restored.maintain(Duration::ZERO);
        peak = peak.max(second_output.render());
        matches!(restored.entries[&second].phase, Phase::Done(_))
    });
    assert!(peak > 0.1);
    let done = restored.audio_snapshot(second).unwrap();
    assert_eq!(restored.level(second), 0.);
    assert!(done.queue.is_empty());
    assert_eq!(done.request.loop_region, None);
    assert_eq!(done.request.start_position, ms(180));
    assert_eq!(done.request.end_position, Some(ms(180)));
    assert_eq!(done.result, Some(MediaResult::Completed));
    assert!(
        restored
            .queue_audio(
                second,
                AudioQueueItem {
                    source: "assets/chime.wav".into(),
                    start_position: Duration::ZERO,
                    end_position: None,
                    loop_region: None
                }
            )
            .is_err()
    );
    player.close();
    restored.close();
    until(|| {
        let original_done = player.poll_cleanup().unwrap();
        let restored_done = restored.poll_cleanup().unwrap();
        original_done && restored_done
    });
    assert_eq!(player.pcm_usage().bytes + restored.pcm_usage().bytes, 0);
    assert_eq!(
        player.descriptors.usage().bytes + restored.descriptors.usage().bytes,
        0
    );
}

#[test]
fn one_voice_accepts_a_bounded_batch_and_reuses_only_played_slots() {
    let (mut player, output) = rig_at(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
        MediaOptions {
            max_items: 4,
            mixer: MixerLimits {
                max_sounds: 1,
                max_queued_segments: 2,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut intro = request(false);
    intro.end_position = Some(Duration::from_millis(20));
    let intro_bytes = intro.source.capacity();
    let id = player.play_audio(intro, false).unwrap();
    let segment = AudioQueueItem {
        source: "assets/chime.wav".into(),
        start_position: Duration::ZERO,
        end_position: None,
        loop_region: None,
    };
    let mut first = segment.clone();
    first.source.reserve_exact(128);
    let first_bytes = first.source.capacity();
    player.queue_audio(id, first).unwrap();

    // During growth both queues must fit. A rejected replacement leaves the
    // first clip and all its accounting intact.
    let prior = player.descriptors.usage().bytes;
    let second = segment.clone();
    let growth = second.source.capacity() + 2 * size_of::<Segment>();
    let pressure = player
        .descriptors
        .reserve(player.descriptors.available_bytes() - growth as u64 + 1)
        .unwrap();
    assert!(player.queue_audio(id, second).is_err());
    drop(pressure);
    assert_eq!(player.descriptors.usage().bytes, prior);
    assert_eq!(player.entries[&id].queue.capacity(), 1);
    let second = segment.clone();
    let remaining =
        size_of::<Entry>() + first_bytes + second.source.capacity() + 2 * size_of::<Segment>();
    player.queue_audio(id, second).unwrap();
    assert!(player.play_audio(request(false), false).is_err());
    assert!(player.queue_audio(id, segment.clone()).is_err());
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        player.started(id).unwrap()
    });
    // Acceptance into the mixer has not consumed the pending items.
    assert_eq!(
        player.descriptors.usage().bytes,
        (remaining + intro_bytes) as u64
    );
    assert!(player.queue_audio(id, segment.clone()).is_err());
    until(|| {
        output.render();
        player.maintain(Duration::ZERO);
        player.audio_snapshot(id).unwrap().queue.len() == 1
    });
    assert_eq!(player.descriptors.usage().bytes, remaining as u64);
    player.queue_audio(id, segment).unwrap();
    player.close();
    until(|| player.poll_cleanup().unwrap());
}

#[test]
fn queue_capacity_rejection_keeps_original_and_missing_successor_fails_it_once() {
    let (mut player, output) = rig_at(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
        MediaOptions {
            max_items: 2,
            mixer: MixerLimits {
                max_sounds: 2,
                max_queued_segments: 2,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let intro = request(true);
    let entry_bytes = size_of::<Entry>() + intro.source.capacity();
    let id = player.play_audio(intro, false).unwrap();
    assert_eq!(player.entries[&id].queue.capacity(), 0);
    assert_eq!(player.descriptors.usage().bytes, entry_bytes as u64);
    player.commit_audio(id);
    let missing = AudioQueueItem {
        source: "assets/missing.wav".into(),
        start_position: Duration::ZERO,
        end_position: None,
        loop_region: None,
    };
    let queued = missing.clone();
    let path_bytes = queued.source.capacity();
    player.queue_audio(id, queued).unwrap();
    let entry = &player.entries[&id];
    assert_eq!(entry.queue.capacity(), 1);
    assert_eq!(
        player.descriptors.usage().bytes,
        (entry_bytes + path_bytes + size_of::<Segment>()) as u64,
    );
    assert!(
        player
            .queue_audio(id, missing)
            .unwrap_err()
            .contains("capacity")
    );
    assert_eq!(player.audio_snapshot(id).unwrap().queue.len(), 1);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        matches!(player.entries[&id].phase, Phase::Done(_))
    });
    player.maintain(Duration::ZERO);
    assert_eq!(player.descriptors.usage().bytes, entry_bytes as u64);
    assert!(matches!(
        player.take_result(id).unwrap().result,
        MediaResult::Failed(_)
    ));
    assert!(player.take_result(id).is_none());
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
    assert_eq!(player.descriptors.usage().bytes, 0);
}

#[test]
fn restored_music_starts_at_saved_content_position_before_output_resumes() {
    let (mut first, output) = rig();
    let mut music = request(true);
    music.group = AudioGroup::Music;
    let id = first.play_audio(music, false).unwrap();
    first.commit_audio(id);
    until(|| {
        first.maintain(Duration::ZERO);
        output.render();
        first.audio_snapshot(id).unwrap().request.start_position > Duration::from_millis(15)
    });
    first.suspend();
    first
        .command(id, MediaCommand::Seek(Duration::from_millis(49)))
        .unwrap();
    let saved = first.audio_snapshot(id).unwrap();
    assert_eq!(saved.request.start_position, Duration::from_millis(49));
    assert!(saved.result.is_none());
    let position = saved.request.start_position;
    let (mut restored, restored_output) = rig();
    restored.suspend();
    let id = restored.play_audio(saved.request, false).unwrap();
    restored.commit_audio(id);
    until(|| {
        restored.maintain(Duration::ZERO);
        matches!(restored.entries[&id].phase, Phase::Attached(_))
    });
    assert_eq!(restored_output.render(), 0.);
    restored.resume();
    until(|| {
        restored.maintain(Duration::ZERO);
        restored_output.render();
        restored.audio_snapshot(id).unwrap().request.start_position > position
    });
    first.close();
    restored.close();
    until(|| {
        let original_done = first.poll_cleanup().unwrap();
        let restored_done = restored.poll_cleanup().unwrap();
        original_done && restored_done
    });
}

#[test]
fn seek_preserves_activity_pause_loop_and_immediate_snapshot_through_decode() {
    let (mut player, output) = rig();
    let ms = Duration::from_millis;
    let mut music = request(true);
    music.group = AudioGroup::Music;
    music.end_position = Some(ms(60));
    music.volume = 0.5;
    music.pan = -0.5;
    music.loop_region = Some(AudioLoopRegion {
        start: ms(20),
        end: None,
    });
    let id = player.play_audio(music, false).unwrap();
    player.commit_audio(id);
    player.command(id, MediaCommand::Pause).unwrap();
    player.command(id, MediaCommand::Seek(ms(10))).unwrap();
    assert_eq!(player.position(id), Some(ms(10)));
    until(|| {
        player.maintain(Duration::ZERO);
        matches!(
            player.entries[&id].phase,
            Phase::Preparing(Preparation::Decoding(_))
        )
    });
    // The queued decode must use this newer request when it reaches the control thread.
    player.command(id, MediaCommand::Seek(ms(95))).unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        matches!(
            player.entries[&id].phase,
            Phase::Preparing(Preparation::Ready(_))
        )
    });
    assert_eq!(player.position(id), Some(ms(55)));
    player.command(id, MediaCommand::Seek(ms(5))).unwrap();
    assert_eq!(
        player.position(id),
        Some(ms(5)),
        "seeking back retains the loop intro"
    );
    player.command(id, MediaCommand::Resume).unwrap();
    player.maintain(Duration::ZERO);
    let Phase::Attached(media) = player.entries[&id].phase else {
        panic!("not admitted")
    };
    let residency = player.pcm.usage().bytes;
    assert!(residency > 0);
    assert!(output.render() > 0.);

    player.command(id, MediaCommand::Pause).unwrap();
    player.command(id, MediaCommand::Seek(ms(30))).unwrap();
    let saved = player.audio_snapshot(id).unwrap();
    assert!(saved.paused);
    assert_eq!(saved.request.start_position, ms(30));
    assert_eq!(saved.request.volume, 0.5);
    assert_eq!(saved.request.pan, -0.5);
    assert_eq!(saved.request.loop_region.unwrap().start, ms(20));
    assert_eq!(saved.request.end_position, Some(ms(60)));
    for _ in 0..4 {
        output.render();
    }
    assert_eq!(output.render(), 0.);
    assert_eq!(player.position(id), Some(ms(30)));

    player.suspend();
    for position in 0..1000 {
        player
            .command(id, MediaCommand::Seek(ms(position)))
            .unwrap();
    }
    assert_eq!(player.position(id), Some(ms(39)));
    assert_eq!(
        player.audio_snapshot(id).unwrap().request.start_position,
        ms(39)
    );
    assert!(matches!(player.entries[&id].phase, Phase::Attached(current) if current == media));
    assert_eq!(
        player.pcm.usage().bytes,
        residency,
        "seek must reuse decoded PCM"
    );
    player.resume();
    player.command(id, MediaCommand::Resume).unwrap();
    until(|| {
        output.render();
        player.maintain(Duration::ZERO);
        player.position(id).unwrap() > ms(39)
    });
    assert!(player.take_result(id).is_none());
    player.command(id, MediaCommand::Stop).unwrap();
    player.maintain(Duration::ZERO);
    assert_eq!(player.take_result(id).unwrap().result, MediaResult::Stopped);

    let mut bounded = request(false);
    bounded.start_position = ms(10);
    bounded.end_position = Some(ms(50));
    let ending = player.play_audio(bounded, false).unwrap();
    player.commit_audio(ending);
    until(|| {
        player.maintain(Duration::ZERO);
        matches!(player.entries[&ending].phase, Phase::Attached(_))
    });
    player.command(ending, MediaCommand::Pause).unwrap();
    player
        .command(ending, MediaCommand::Seek(ms(10_000)))
        .unwrap();
    assert_eq!(player.position(ending), Some(ms(50)));
    for _ in 0..4 {
        output.render();
        player.maintain(Duration::ZERO);
    }
    assert!(
        player.take_result(ending).is_none(),
        "paused end waits for resume"
    );
    player.command(ending, MediaCommand::Resume).unwrap();
    until(|| {
        output.render();
        player.maintain(Duration::ZERO);
        matches!(player.entries[&ending].phase, Phase::Done(_))
    });
    player
        .command(ending, MediaCommand::Seek(Duration::ZERO))
        .unwrap();
    let completion = player.take_result(ending).unwrap();
    assert_eq!(completion.result, MediaResult::Completed);
    assert_eq!(completion.position, ms(50));
    player.close();
    until(|| player.poll_cleanup().unwrap());
}

#[test]
fn author_audio_source_and_bytecode_share_real_decode_playback_waits_and_retirement() {
    let text = r#"fn main() {
        let initial_master: float = audio.group_volume("master");
        if initial_master != 1 || audio.group_volume("music") != 1 { throw "initial bus gain"; }
        if audio.group_volume("music", 0.5, duration: 0.01) != null { throw "gain write result"; }
        if audio.group_volume("music") != 0.5 || audio.group_volume("master") != initial_master {
            throw "independent bus gain targets";
        }
        audio.group_volume("master", 0.625);
        let previous: float = audio.group_volume("master");
        try {
            try {
                audio.group_volume("master", 0);
                if audio.group_volume("master") != 0 { throw "temporary mute"; }
                throw "exit muted scope";
            } finally {
                audio.group_volume("master", previous);
            }
        } catch error {
            if error != "exit muted scope" { throw; }
        }
        if audio.group_volume("master") != 0.625 { throw "restore master gain"; }
        audio.group_volume("master", initial_master, duration: 0.01);
        let early = audio.play("assets/chime.wav", group: "ui", looping: true, pan: -1, fade_in: 0.01);
        audio.stop(early, fade: 0.1);
        if await early != "Stopped" || await early != "Stopped" { throw "early stop"; }
        let tiny = audio.play("assets/chime.wav", start: 0.1, end: 0.100000001);
        if await tiny != "Completed" || tiny.position() != 0.1 { throw "quantized empty segment"; }
        let crossfade = audio.play("assets/chime.wav", group: "music", looping: true, fade_in: 0.01);
        let sound = audio.play("assets/chime.wav", group: "voice", end: 0.2, rate: 0.5);
        let held: float = sound.level();
        if held != 0 { throw "unstarted audio level"; }
        if audio.queue(sound, "assets/chime.wav", start: 0.03, end: 0.12) != null { throw "queue result"; }
        audio.queue(sound, "assets/chime.wav", start: 0.1, end: 0.18);
        sound.pause();
        if sound.seek(0.02) != null || sound.position() != 0.02 { throw "seek result"; }
        sound.seek(0.01);
        if sound.position() != 0.01 { throw "latest seek"; }
        sound.resume();
        if audio.rate(sound, 2, duration: 0.02) != sound { throw "rate result"; }
        audio.pan(sound, 1, duration: 0.01);
        audio.volume(sound, 0.5, duration: 0.01);
        if !(await sound.at(0.05)) { throw "missing audio cue"; }
        let peak = sound.level();
        if peak <= 0 || peak > 1 { throw "live audio level"; }
        if await sound != "Completed" || await sound != "Completed" { throw "completion"; }
        if sound.level() != 0 { throw "completed audio level"; }
        if sound.position() != 0.18 { throw "queue end not retained"; }
        sound.seek(0);
        if await sound != "Completed" { throw "seek restarted completed activity"; }
        audio.stop(crossfade, fade: 0.01);
        if await crossfade != "Stopped" { throw "fade completion"; }
        let mut invalid = 0;
        try { audio.group_volume("typo", 1); } catch error { invalid += 1; }
        try { audio.play("assets/chime.wav", pan: 2); } catch error { invalid += 1; }
        try { audio.volume(crossfade, 1, duration: -1); } catch error { invalid += 1; }
        try { crossfade.seek(-1); } catch error { invalid += 1; }
        try { audio.queue(sound, "assets/chime.wav"); } catch error { invalid += 1; }
        try { audio.queue(crossfade, "assets/chime.wav", looping: false, loop_start: 1); } catch error { invalid += 1; }
        try { audio.play("assets/chime.wav", start: 0.1, end: 0.1); } catch error { invalid += 1; }
        try { audio.queue(sound, "assets/chime.wav", start: 0.1, end: 0.05); } catch error { invalid += 1; }
        try { await audio.play("assets/chime.wav", end: 1); } catch error { invalid += 1; }
        try { await audio.play("assets/chime.wav", end: 0.1, looping: true, loop_end: 0.2); } catch error { invalid += 1; }
        try { audio.play("assets/chime.wav", rate: 0.2); } catch error { invalid += 1; }
        try { audio.rate(crossfade, 4.1); } catch error { invalid += 1; }
        try { audio.rate(crossfade, 1, duration: -1); } catch error { invalid += 1; }
        if invalid != 13 { throw "audio validation"; }
        let music = audio.play("assets/chime.wav", looping: true);
        music.pause(); audio.volume(music, 0); music.resume();
        music.stop();
        if await music != "Stopped" { throw "loop stop"; }
        let node = text("owned sound"); stage.replace(node);
        let owned = audio.play("assets/chime.wav", looping: true, owner: node);
        audio.queue(owned, "assets/chime.wav");
        audio.queue(owned, "assets/chime.wav");
        stage.replace(text("replacement"));
        let mut cancelled = false;
        try { await owned; } catch error { cancelled = true; }
        if !cancelled { throw "owner cancellation"; }
        if owned.level() != 0 { throw "cancelled audio level"; }
        let mut failed = false;
        try { await audio.play("assets/not-present.wav"); } catch error { failed = true; }
        if !failed { throw "missing resource"; }
        let broken = audio.play("assets/chime.wav", looping: true);
        audio.queue(broken, "assets/not-present.wav");
        let mut failures = 0;
        try { await broken; } catch error { failures += 1; }
        try { await broken; } catch error { failures += 1; }
        if failures != 2 { throw "queued failure terminal"; }
    }"#;
    for binary in [false, true] {
        let (backend, output) = rig();
        let pcm = backend.pcm.clone();
        let mut story = source::compile_story(text, "audio_story", 1, "main").unwrap();
        if binary {
            let bytes =
                aside_vm::bytecode::encode(story.program.package(), Default::default()).unwrap();
            story.program =
                aside_vm::bytecode::VerifiedProgram::decode(&bytes, Default::default()).unwrap();
        }
        let driver = AsideSessionUi::from_compiled(
            Session::new(SessionId(1), Epoch(1)).unwrap(),
            story,
            "en",
            VmLimits::default(),
            backend.assets.clone(),
            Default::default(),
        )
        .unwrap()
        .with_media(Box::new(backend))
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        let mut peak = 0_f32;
        until(|| {
            peak = peak.max(output.render());
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            assert!(
                matches!(
                    runtime.driver().state(),
                    StoryState::Running | StoryState::Finished
                ),
                "state: {:?}, fault: {:?}",
                runtime.driver().state(),
                runtime.driver().fault()
            );
            runtime.driver().state() == StoryState::Finished && !runtime.needs_tick()
        });
        assert!(peak > 0.1, "real decoded PCM must reach output");
        assert_eq!(pcm.usage().bytes, 0);
        assert!(
            !runtime.needs_tick(),
            "retired audio must not keep the story polling"
        );
    }
}

#[test]
fn bounded_audio_reaches_the_real_transport_and_queue_endpoints_in_source_and_asb() {
    use reel_engine::InputAction;
    let text = r#"fn main() {
        let sound = audio.play("assets/chime.wav", start: 0.04, end: 0.08, rate: 0.5);
        audio.queue(sound, "assets/chime.wav", start: 0.02, end: 0.12);
        sound.pause();
        audio.rate(sound, 2, duration: 0.04);
        narrator("advance bounded audio");
        if sound.position() != 0.04 { throw "paused absolute position"; }
        sound.resume();
        if await sound != "Completed" || sound.position() != 0.12 { throw "queued absolute endpoint"; }
        if await sound != "Completed" { throw "terminal replay"; }
    }"#;
    for binary in [false, true] {
        let (backend, output) = rig();
        let pcm = backend.pcm.clone();
        let mut compiled = source::compile_story(text, "bounded_audio", 1, "main").unwrap();
        if binary {
            let bytes =
                aside_vm::bytecode::encode(compiled.program.package(), Default::default()).unwrap();
            compiled.program =
                aside_vm::bytecode::VerifiedProgram::decode(&bytes, Default::default()).unwrap();
        }
        let driver = AsideSessionUi::from_compiled(
            Session::new(SessionId(1), Epoch(1)).unwrap(),
            compiled,
            "en",
            VmLimits::default(),
            backend.assets.clone(),
            Default::default(),
        )
        .unwrap()
        .with_media(Box::new(backend))
        .unwrap();
        let mut runtime = StoryRuntime::new(driver, None);
        until(|| {
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            assert_eq!(runtime.driver().state(), StoryState::Running);
            assert_eq!(
                output.render(),
                0.,
                "paused initial batch must remain silent"
            );
            runtime.driver().ui().session().view().interaction.is_some() && pcm.usage().bytes > 0
        });
        let session = runtime.driver_mut().unwrap().ui_mut().session_mut();
        let interaction = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(interaction))
                .unwrap();
        }
        runtime.wake_input();
        let mut peak = 0_f32;
        until(|| {
            peak = peak.max(output.render());
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            assert!(
                matches!(
                    runtime.driver().state(),
                    StoryState::Running | StoryState::Finished
                ),
                "{:?}",
                runtime.driver().fault()
            );
            runtime.driver().state() == StoryState::Finished && !runtime.needs_tick()
        });
        assert!(peak > 0.1);
        runtime.close().unwrap();
        until(|| {
            runtime.tick(SliceBudget::default(), || 0).unwrap();
            runtime.close_complete()
        });
        assert_eq!(pcm.usage().bytes, 0);
    }
}

#[test]
fn real_audio_controls_freeze_position_mute_loop_and_reclaim_on_output_failure() {
    let (mut player, output) = rig();
    let id = player.play_audio(request(true), false).unwrap();
    player.commit_audio(id);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render() > 0.1
    });
    assert!(player.level(id) > 0.);
    player
        .group_volume(Some(AudioGroup::Effects), 0., Duration::ZERO)
        .unwrap();
    for _ in 0..4 {
        output.render();
    }
    assert_eq!(output.render(), 0.);
    assert!(
        player.level(id) > 0.,
        "bus mute must preserve the source level"
    );
    player
        .group_volume(Some(AudioGroup::Effects), 1., Duration::ZERO)
        .unwrap();
    player.command(id, MediaCommand::Pause).unwrap();
    assert_eq!(player.level(id), 0.);
    // Flush the renderer's already-generated block; paused playback remains live.
    for _ in 0..4 {
        output.render();
    }
    assert_eq!(output.render(), 0.);
    assert!(player.take_result(id).is_none());
    player.command(id, MediaCommand::Resume).unwrap();
    until(|| output.render() > 0.1);
    player
        .command(
            id,
            MediaCommand::Volume {
                value: 0.,
                duration: Duration::ZERO,
            },
        )
        .unwrap();
    for _ in 0..4 {
        output.render();
    }
    assert_eq!(output.render(), 0.);
    assert_eq!(player.level(id), 0.);
    player
        .command(
            id,
            MediaCommand::Volume {
                value: 1.,
                duration: Duration::ZERO,
            },
        )
        .unwrap();
    until(|| output.render() > 0.1);
    player.suspend();
    assert_eq!(player.level(id), 0.);
    let before = output.clock_observation().generated_frames;
    for _ in 0..20 {
        assert_eq!(output.render(), 0.);
        player.maintain(Duration::ZERO);
    }
    assert_eq!(output.clock_observation().generated_frames, before);
    player.resume();
    until(|| output.render() > 0.1);
    output.0.borrow_mut().as_mut().unwrap().fail_device();
    let result = loop {
        player.maintain(Duration::ZERO);
        if let Some(completion) = player.take_result(id) {
            break completion.result;
        }
    };
    assert!(matches!(result, MediaResult::Failed(_)));
    assert!(player.take_result(id).is_none());
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
    assert!(player.poll_after().is_none());
}

#[test]
fn loading_cancellation_and_pcm_budget_failure_leave_no_resident_requests() {
    let (mut player, output) = rig();
    let id = player.play_audio(request(false), false).unwrap();
    player.commit_audio(id);
    player.retire(id, MediaRetirement::Cancelled);
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
    assert_eq!(output.render(), 0.);

    // A successful decoder can still lose admission while handing off its
    // prepared sound. Its PCM must be freed before the result is collected.
    let (mut player, _) = rig();
    let id = player.play_audio(request(false), true).unwrap();
    let pressure = player
        .descriptors
        .reserve(player.descriptors.available_bytes())
        .unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        matches!(player.entries[&id].phase, Phase::Done(_))
    });
    assert!(player.pcm_usage().peak_bytes > 0);
    assert_eq!(player.pcm_usage().bytes, 0);
    drop(pressure);
    assert!(matches!(
        player.take_result(id).unwrap().result,
        MediaResult::Failed(_)
    ));
    assert_eq!(player.descriptors.usage().bytes, 0);

    let (mut player, _) = rig();
    player.pcm = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 8,
            max_bytes: 64,
        },
    );
    let id = player.play_audio(request(false), false).unwrap();
    player.commit_audio(id);
    let mut result = None;
    until(|| {
        player.maintain(Duration::ZERO);
        result = player.take_result(id).map(|completion| completion.result);
        result.is_some()
    });
    assert!(
        matches!(result, Some(MediaResult::Failed(error)) if error.starts_with("assets/chime.wav: "))
    );
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
}
