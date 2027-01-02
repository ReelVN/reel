//! Measure only the calling audio thread, including the last callback for a sound.
use reel_core::{budget::BudgetPool, clock::MonoTime, wake::WakeSignal};
use reel_media::*;
use std::time::{Instant, Duration};

const TIMING: CallbackTiming = CallbackTiming {
    now: MonoTime(0),
    latency_frames: None,
    uncertainty_frames: None,
};

fn callback(f: impl FnOnce()) {
    let memory = allocation_counter::measure(f);
    // A zero total rules out allocation/reallocation, so a negative balance
    // would be a deallocation of storage previously owned by another thread.
    assert_eq!(
        (memory.count_total, memory.count_current),
        (0, 0),
        "{memory:?}"
    );
}

fn stereo(limits: MixerLimits) -> (AudioReclaimService, OfflineOutput, KiraMixer) {
    let service =
        AudioReclaimService::new(ReclaimLimits::default(), WakeSignal::new(|| {})).unwrap();
    let mut output = OfflineOutput::new(
        AudioDeviceConfig {
            sample_rate_hz: 48_000,
            sample_format: SampleFormat::F32,
            layout: ChannelLayout::Stereo,
        },
        WakeSignal::new(|| {}),
    )
    .unwrap();
    let format = output.configure(AudioRequest::default()).unwrap();
    let mixer = KiraMixer::new(&format, limits, &service).unwrap();
    (service, output, mixer)
}
fn decoded(pool: &BudgetPool, [l, r]: [f32; 2], frames: usize) -> DecodedSound {
    DecodedSound::new(48_000, vec![Frame::new(l, r); frames], pool).unwrap()
}
fn wait_for(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + std::time::Duration::from_secs(3);
    while !done() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn full_retirement_queue_keeps_pcm_until_the_worker_takes_it() {
    let (mut service, mut output, mut mixer) = stereo(MixerLimits {
        max_sounds: 1,
        max_queued_segments: 1,
        internal_buffer_frames: 64,
    });
    let pool = BudgetPool::new(1024);
    let a = mixer.play(decoded(&pool, [0.1, -0.2], 64)).unwrap();
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut data = [0.0f32; 1024];
    let mut render = || {
        callback(|| {
            output.render(&mut data, TIMING);
        })
    };
    render();
    render();
    assert!(a.is_stopped());
    let b = mixer.play(decoded(&pool, [0.3, -0.4], 64)).unwrap();
    for _ in 0..16 {
        render();
    }
    assert!(b.is_stopped());
    assert_eq!(pool.usage().bytes, 1024);
    assert_eq!(mixer.reclaim_unused(1).transferred_sounds, 1);
    render();
    assert_eq!(mixer.reclaim_unused(1).transferred_sounds, 1);
    wait_for(|| {
        mixer.reclaim_unused(1);
        pool.usage().bytes == 0
    });
    output.stop().unwrap();
    drop(mixer);
    service.drain_and_join().unwrap();
}

#[test]
fn a_single_pending_slot_keeps_streaming_past_the_retire_ring() {
    let pool = BudgetPool::new(16384);
    let (mut service, mut output, mut mixer) = stereo(MixerLimits {
        max_sounds: 1,
        max_queued_segments: 1,
        internal_buffer_frames: 64,
    });
    let segment = || decoded(&pool, [0.125, 0.125], 64);
    let mut voice = mixer.play(segment()).unwrap();
    voice.announce(11).unwrap();
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut pcm = [0f32; 128];
    let mut render = || {
        callback(|| {
            output.render(&mut pcm, TIMING);
        })
    };
    for index in 1..=11 {
        let mut pending = Some(segment());
        wait_for(|| match voice.queue(index, pending.take().unwrap()) {
            Ok(()) => true,
            Err(rejected) => {
                pending = Some(rejected.request);
                render();
                false
            }
        });
    }
    wait_for(|| {
        render();
        voice.is_stopped()
    });
    assert_eq!(voice.queue_cursor().0, 11);
    output.stop().unwrap();
    drop(mixer);
    service.drain_and_join().unwrap();
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn queued_segments_are_gapless_and_retire_outside_the_callback() {
    let pool = BudgetPool::new(8192);
    let (mut service, mut output, mut mixer) = stereo(MixerLimits {
        max_sounds: 4,
        max_queued_segments: 4,
        internal_buffer_frames: 64,
    });
    let segment = |frame| {
        decoded(&pool, frame, 128)
            .with_playback(
                std::time::Duration::ZERO,
                Some(std::time::Duration::from_secs_f64(64. / 48_000.)),
                None,
            )
            .unwrap()
    };
    let mut sound = mixer.play(segment([0.1, -0.1])).unwrap();
    sound.announce(3).unwrap();
    for index in 1..=3 {
        let amplitude = (index + 1) as f32 / 10.;
        sound
            .queue(index, segment([amplitude, -amplitude]))
            .unwrap();
    }
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut pcm = [0.0_f32; 1024];
    callback(|| {
        output.render(&mut pcm, TIMING);
    });
    for (index, frame) in pcm[..512].as_chunks::<2>().0.iter().enumerate() {
        let amplitude = (index / 64 + 1) as f32 / 10.;
        assert!(
            (frame[0] - amplitude).abs() < 1e-6 && (frame[1] + amplitude).abs() < 1e-6,
            "gap or order error at frame {index}"
        );
    }
    callback(|| {
        output.render(&mut pcm, TIMING);
    });
    wait_for(|| {
        mixer.reclaim_unused(4);
        pool.usage().bytes == 0
    });
    assert!(sound.is_stopped());
    output.stop().unwrap();
    drop(mixer);
    service.drain_and_join().unwrap();
}

#[test]
fn group_fades_and_rate_changes_use_prepared_storage() {
    let pool = BudgetPool::new(1 << 20);
    let (mut service, mut output, mut mixer) = stereo(MixerLimits::default());
    let mut voices = AudioGroup::ALL.map(|group| {
        mixer
            .play_in(group, decoded(&pool, [0.1, 0.1], 256).looping())
            .unwrap()
    });
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut pcm = [0.0_f32; 256];
    for block in 0..100 {
        let db = if block % 2 == 0 { -12.0 } else { 0.0 };
        for (group, voice) in AudioGroup::ALL.into_iter().zip(&mut voices) {
            mixer
                .set_group_volume_db(Some(group), db, Duration::from_millis(30))
                .unwrap();
            voice
                .set_pan(
                    if block % 2 == 0 { -1.0 } else { 1.0 },
                    Duration::from_millis(30),
                )
                .unwrap();
            voice.set_volume_db(db, Duration::from_millis(30)).unwrap();
            voice
                .set_playback_rate(
                    if block % 2 == 0 { 0.25 } else { 4.0 },
                    Duration::from_millis(30),
                )
                .unwrap();
            let (_, _, rate) = voice.snapshot();
            assert!(rate.is_valid());
            assert!((0.0..=1.0).contains(&voice.level()));
        }
        callback(|| {
            output.render(&mut pcm, TIMING);
        });
        assert!(pcm.iter().all(|v| v.is_finite()));
    }
    for voice in &mut voices {
        voice.fade_out(Duration::from_millis(20));
    }
    for _ in 0..20 {
        callback(|| {
            output.render(&mut pcm, TIMING);
        });
    }
    assert!(voices.iter().all(|voice| voice.is_stopped()));
    output.stop().unwrap();
    drop(mixer);
    service.drain_and_join().unwrap();
    assert_eq!(pool.usage().bytes, 0);
}

#[cfg(feature = "opus")]
#[test]
fn stream_seek_rate_and_stop_do_no_io_or_heap_work_on_the_callback() {
    use std::{
        io::{self, Cursor, SeekFrom},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };
    struct Reader {
        data: Cursor<&'static [u8]>,
        ready: Arc<AtomicBool>,
        callback: thread::ThreadId,
    }
    impl Reader {
        fn check(&self) {
            if self.ready.load(Ordering::Acquire) {
                assert_ne!(thread::current().id(), self.callback);
            }
        }
    }
    impl io::Read for Reader {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.check();
            self.data.read(data)
        }
    }
    impl io::Seek for Reader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.check();
            self.data.seek(pos)
        }
    }
    let bytes = include_bytes!("fixtures/stereo.opus");
    let ready = Arc::new(AtomicBool::new(false));
    let reader = Reader {
        data: Cursor::new(bytes),
        ready: ready.clone(),
        callback: thread::current().id(),
    };
    let length = bytes.len() as u64;
    let pool = BudgetPool::new(1 << 20);
    let sound = DecodedSound::prepare(
        reader,
        length,
        pool.clone(),
        reel_media::DecodeLimits {
            io_deadline: None,
            static_threshold: 0,
            window_frames: 1024,
        },
        Arc::new(|| {}),
        &AtomicBool::new(false),
        &reel_media::decode::SoftwareAudioDecoderFactory,
    )
    .unwrap()
    .looping();
    ready.store(true, Ordering::Release);
    let (mut service, mut output, mut mixer) = stereo(MixerLimits::default());
    let mut voice = mixer.play(sound).unwrap();
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut pcm = [0.0f32; 256];
    let mut audible = false;
    for block in 0..256 {
        if block == 128 {
            voice.seek(Duration::from_millis(20));
        }
        voice
            .set_playback_rate(if block % 2 == 0 { 0.25 } else { 4.0 }, Duration::ZERO)
            .unwrap();
        callback(|| {
            output.render(&mut pcm, TIMING);
        });
        audible |= pcm.iter().any(|v| *v != 0.);
        std::thread::sleep(Duration::from_micros(100));
    }
    assert!(
        audible,
        "stream position={} stopped={} error={:?}",
        voice.position_seconds(),
        voice.is_stopped(),
        voice.error()
    );
    voice.stop();
    callback(|| {
        output.render(&mut pcm, TIMING);
    });
    drop(voice);
    wait_for(|| {
        callback(|| {
            output.render(&mut pcm, TIMING);
        });
        mixer.reclaim_unused(64);
        pool.usage().bytes == 0
    });
    output.stop().unwrap();
    drop(mixer);
    service.drain_and_join().unwrap();
}

#[test]
fn surround_resampling_keeps_the_callback_allocation_free() {
    let mut service =
        AudioReclaimService::new(ReclaimLimits::default(), WakeSignal::new(|| {})).unwrap();
    const BLOCKS: usize = if cfg!(debug_assertions) { 32 } else { 4096 };
    const FRAMES: usize = 512;
    let pool = BudgetPool::new(4 * 1024 * 1024);
    let mut output = OfflineOutput::new(
        AudioDeviceConfig {
            sample_rate_hz: 48_000,
            sample_format: SampleFormat::I16,
            layout: ChannelLayout::Surround71,
        },
        WakeSignal::new(|| {}),
    )
    .unwrap();
    let format = output
        .configure(AudioRequest {
            allowed_layouts: vec![ChannelLayout::Surround71],
            allowed_sample_formats: vec![SampleFormat::I16],
            max_pull_frames: FRAMES as u32,
            ..AudioRequest::default()
        })
        .unwrap();
    let mut mixer = KiraMixer::new(&format, MixerLimits::default(), &service).unwrap();
    let first = mixer
        .play(
            decoded(&pool, [0.8, -0.8], 48_000)
                .looping()
                .with_playback_rate(4.)
                .unwrap(),
        )
        .ok()
        .unwrap();
    let second = mixer
        .play(
            decoded(&pool, [0.7, -0.7], 48_000)
                .looping()
                .with_playback_rate(4.)
                .unwrap(),
        )
        .ok()
        .unwrap();
    // A finite sound exercises Kira's deferred retirement too.
    let _finite = mixer.play(decoded(&pool, [0.01, -0.01], 64)).ok().unwrap();
    assert!(output.start(mixer.take_fill().unwrap()).is_ok());
    let mut data = [42i16; FRAMES * 8];
    let mut times = vec![0u64; BLOCKS];

    for (block, elapsed) in times.iter_mut().enumerate() {
        let timing = CallbackTiming {
            now: MonoTime(block as u64 * FRAMES as u64 * 1_000_000_000 / 48_000),
            latency_frames: Some(FRAMES as u32),
            uncertainty_frames: Some(0),
        };
        callback(|| {
            let start = Instant::now();
            output.render(&mut data, timing);
            *elapsed = start.elapsed().as_nanos() as u64;
        });
        for frame in data.as_chunks::<8>().0.iter().skip(8) {
            assert_eq!(frame, &[i16::MAX, i16::MIN, 0, 0, 0, 0, 0, 0]);
        }
    }
    assert!(first.position_seconds() > 0. && second.position_seconds() > 0.);
    output.suspend().unwrap();
    callback(|| {
        output.render(&mut data, TIMING);
    });
    assert!(data.iter().all(|v| *v == 0));
    output.stop().unwrap();
    times.sort_unstable();
    println!(
        "Offline 7.1, 48 kHz, 4x, {BLOCKS} callbacks of {FRAMES} frames, alloc/free 0/0, p95 {} ns, p99 {} ns, max {} ns, PCM peak {} bytes",
        times[BLOCKS * 95 / 100],
        times[BLOCKS * 99 / 100],
        times[BLOCKS - 1],
        pool.usage().peak_bytes
    );
    drop(mixer);
    service.drain_and_join().unwrap();
    assert_eq!(pool.usage().bytes, 0);
}
