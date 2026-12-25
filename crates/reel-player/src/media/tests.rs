use super::track::Startup;
use super::*;
use crate::{assets::AssetOptions};
use reel_core::budget::OwnedBytes;
use reel_engine::{audio::AudioLoopRegion};
use std::{cell::RefCell, rc::Rc, time::Instant};
mod idle;
mod rate;

#[derive(Clone)]
pub(crate) struct Output(Rc<RefCell<Option<OfflineOutput>>>);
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
    pub(crate) fn render(&self) -> f32 {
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
pub(crate) fn rig() -> (MediaPlayer, Output) {
    fixture_rig(MediaOptions::default())
}
fn fixture_rig(options: MediaOptions) -> (MediaPlayer, Output) {
    rig_assets(
        Assets::directory(
            AssetOptions::default(),
            crate::assets::tests::fixture_directory(),
        ),
        options,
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
        let pool = BudgetPool::new(limits.max_bytes);
        let mut io = MemoryAssetIo::new(limits, wake.clone());
        let bytes = crate::assets::tests::CHIME;
        for source in ["assets/chime.wav", "slow.wav"] {
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey(source.into()),
                    version: ContentVersion([0; 32]),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(
                        bytes.to_vec(),
                        &pool,
                        reel_core::budget::Domain::Archive,
                    )
                    .unwrap(),
                    media_type: None,
                },
            )
            .unwrap();
        }
        let io = crate::assets::tests::memory_reader::MemoryReader::new(io, wake, false);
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
    assert_eq!(player.entries[&id].queue.len(), 2);
    player
        .command(id, MediaCommand::FadeOut(Duration::from_millis(650)))
        .unwrap();
    assert!(player.queue_audio(id, late).is_err());
    assert_eq!(player.entries[&id].queue.len(), 1);
    until(|| {
        control.lock().unwrap().complete_next_read();
        for _ in 0..8 {
            output.render();
        }
        player.maintain(Duration::ZERO);
        matches!(player.entries[&id].phase, Phase::Done(_))
    });
    assert!(player.started(id).unwrap());
    assert_eq!(player.playhead(id).unwrap().0, "slow.wav");
    assert_eq!(player.take_result(id).unwrap().result, MediaResult::Stopped);
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
}

#[test]
fn long_audio_streams_seeks_and_retires_with_bounded_pcm() {
    use ogg::{
        reading::PacketReader,
        writing::{PacketWriter, PacketWriteEndInfo::*},
    };

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().to_owned();
    let source = "long.wav".to_owned();
    // Repeat 20 ms Opus packets to exceed the PCM budget without storing a long clip.
    {
        let mut stream = PacketReader::new(std::io::Cursor::new(crate::assets::tests::CHIME));
        let mut file = PacketWriter::new(std::fs::File::create(root.join(&source)).unwrap());
        for _ in 0..2 {
            file.write_packet(stream.read_packet_expected().unwrap().data, 1, EndPage, 0)
                .unwrap();
        }
        let audio = stream.read_packet_expected().unwrap().data;
        for n in 1..=1700 {
            let end = if n == 1700 {
                EndStream
            } else if n % 50 == 0 {
                EndPage
            } else {
                NormalPacket
            };
            file.write_packet(&audio[..], 1, end, n * 960).unwrap();
        }
    }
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
    assert!(!first.audio_prepared(id).unwrap());
    until(|| {
        first.maintain(Duration::ZERO);
        first.audio_prepared(id).unwrap()
    });
    assert!(!first.started(id).unwrap());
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
    first.close();
    until(|| first.poll_cleanup().unwrap());
    assert_eq!(first.pcm_usage().bytes, 0);
    let first_peak = first.pcm_usage().peak_bytes;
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
}

#[test]
fn music_continuation_requires_the_same_content_and_transport() {
    let (mut player, output) = rig();
    let mut track = request(true);
    track.group = AudioGroup::Music;
    let current = player.play_audio(track.clone(), false).unwrap();
    player.commit_audio(current);
    let target = player.play_audio(track, false).unwrap();
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        player.started(current).unwrap() && player.audio_prepared(target).unwrap()
    });
    player
        .command(target, MediaCommand::Seek(Duration::from_millis(26)))
        .unwrap();
    assert!(player.same_music(current, target));
    player.command(target, MediaCommand::Pause).unwrap();
    assert!(!player.same_music(current, target));
    player.command(target, MediaCommand::Resume).unwrap();
    player
        .queue_audio(
            target,
            AudioQueueItem {
                source: "assets/chime.wav".into(),
                start_position: Duration::ZERO,
                end_position: None,
                loop_region: None,
            },
        )
        .unwrap();
    assert!(!player.same_music(current, target));
    let queued = player.play_audio(request(false), false).unwrap();
    player
        .queue_audio(
            queued,
            AudioQueueItem {
                source: "assets/chime.wav".into(),
                start_position: Duration::ZERO,
                end_position: None,
                loop_region: None,
            },
        )
        .unwrap();
    assert!(player.select_segment(queued, 1, "assets/chime.wav"));
    let offset = Duration::from_millis(26);
    player.command(queued, MediaCommand::Seek(offset)).unwrap();
    player.commit_audio(queued);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        player.started(queued).unwrap()
    });
    let (name, cursor, index) = player.playhead(queued).unwrap();
    assert_eq!((name, index), ("assets/chime.wav", 1));
    assert!(cursor >= offset);
    player.close();
    until(|| player.poll_cleanup().unwrap());
}

#[test]
fn queue_capacity_rejection_keeps_original_and_missing_successor_fails_it_once() {
    let (mut player, output) = fixture_rig(MediaOptions {
        max_items: 2,
        mixer: MixerLimits {
            max_sounds: 2,
            max_queued_segments: 2,
            ..Default::default()
        },
        ..Default::default()
    });
    let intro = request(true);
    let id = player.play_audio(intro, false).unwrap();
    player.commit_audio(id);
    let missing = AudioQueueItem {
        source: "assets/missing.wav".into(),
        start_position: Duration::ZERO,
        end_position: None,
        loop_region: None,
    };
    player.queue_audio(id, missing.clone()).unwrap();
    assert!(
        player
            .queue_audio(id, missing)
            .unwrap_err()
            .contains("capacity")
    );
    assert_eq!(player.entries[&id].queue.len(), 1);
    until(|| {
        player.maintain(Duration::ZERO);
        output.render();
        matches!(player.entries[&id].phase, Phase::Done(_))
    });
    player.maintain(Duration::ZERO);
    assert!(matches!(
        player.take_result(id).unwrap().result,
        MediaResult::Failed(_)
    ));
    assert!(player.take_result(id).is_none());
    player.close();
    until(|| player.poll_cleanup().unwrap());
    assert_eq!(player.pcm_usage().bytes, 0);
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
