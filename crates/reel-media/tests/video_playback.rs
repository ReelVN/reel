#![cfg(feature = "video-software")]
use reel_core::{
    audio::ContentRate,
    budget::{BudgetCategory, BudgetPool, QueueLimits},
    clock::MonoTime,
    wake::WakeSignal,
};
use reel_media::{video::*, *};
use std::{
    thread,
    time::{Duration, Instant},
};
fn pool() -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 32,
            max_bytes: 1 << 20,
        },
    )
}
fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "background progress timed out");
        thread::sleep(Duration::from_millis(1));
    }
}
fn source() -> Box<dyn MediaRead> {
    Box::new(std::io::Cursor::new(
        include_bytes!("fixtures/baseline-aac.mp4").as_slice(),
    ))
}
#[test]
fn software_factory_respects_session_workspace_budget_and_stop_flag() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let factory = SoftwareVideoDecoderFactory;
    let tiny = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 32,
            max_bytes: 1,
        },
    );
    assert!(
        factory
            .open(source(), tiny.clone(), Arc::new(AtomicBool::new(false)))
            .is_err()
    );
    assert_eq!(tiny.usage().bytes, 0);

    let budget = pool();
    let stopped = Arc::new(AtomicBool::new(false));
    let mut decoder = factory
        .open(source(), budget.clone(), stopped.clone())
        .unwrap();
    assert!(budget.usage().bytes > 0);
    stopped.store(true, Ordering::Release);
    assert!(
        decoder
            .poll_packet(reel_media::video::DecodeDemand::ALL)
            .is_err()
    );
    drop(decoder);
    assert_eq!(budget.usage().bytes, 0);
}
#[test]
fn real_movie_shares_mixer_clock_pause_completion_and_reclaims_pcm() {
    let wake = WakeSignal::new(|| {});
    let budget = pool();
    let mut output = OfflineOutput::new(
        AudioDeviceConfig {
            sample_rate_hz: 48000,
            sample_format: SampleFormat::F32,
            layout: ChannelLayout::Stereo,
        },
        wake.clone(),
    )
    .unwrap();
    let format = output.configure(AudioRequest::default()).unwrap();
    let reclaim = AudioReclaimService::new(ReclaimLimits::default(), wake.clone()).unwrap();
    let mut mixer = KiraMixer::new(&format, MixerLimits::default(), &reclaim).unwrap();
    output.start(mixer.take_fill().unwrap()).ok().unwrap();
    let mut movie = VideoPlayback::start_with_decoder(
        source(),
        || {},
        VideoOptions::default(),
        budget.clone(),
        wake,
        std::sync::Arc::new(SoftwareVideoDecoderFactory),
    )
    .unwrap();
    let mut sound = None;
    wait(|| {
        sound = movie.take_audio();
        sound.is_some()
    });
    movie.pause(true);
    mixer
        .play_video_audio(AudioGroup::Music, sound.unwrap())
        .unwrap();
    let mut pcm = [0.0_f32; 512];
    for _ in 0..4 {
        output.render(
            &mut pcm,
            CallbackTiming {
                now: MonoTime(0),
                latency_frames: None,
                uncertainty_frames: None,
            },
        );
        movie.tick(Duration::from_millis(20));
    }
    assert_eq!(movie.position(), Duration::ZERO);
    assert!(pcm.iter().all(|&s| s == 0.));
    movie.pause(false);
    let mut energy = 0.;
    let mut images = 0;
    let mut previous = 0.;
    let deadline = Instant::now() + Duration::from_secs(5);
    while movie.terminal().is_none() {
        assert!(
            Instant::now() < deadline,
            "movie stalled at {:?}",
            movie.position()
        );
        output.render(
            &mut pcm,
            CallbackTiming {
                now: MonoTime(0),
                latency_frames: None,
                uncertainty_frames: None,
            },
        );
        energy += pcm.iter().map(|&x| f64::from(x * x)).sum::<f64>();
        movie.tick(Duration::from_secs_f64(256. / 48000.));
        if let Some(frame) = movie.take_frame() {
            assert!(frame.frame.pts >= previous);
            previous = frame.frame.pts;
            images += 1;
        }
        mixer.reclaim_unused(16);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(movie.terminal(), Some(VideoTerminal::Completed));
    assert_eq!(movie.position(), Duration::from_secs(1));
    assert!(images >= 10);
    assert!(energy > 100.);
    wait(|| movie.worker_finished());
    // Complete the mixer's ownership transfer; teardown never runs on PCM.
    output.stop().unwrap();
    drop(output);
    drop(mixer);
    drop(movie);
    wait(|| budget.usage().bytes == 0);
    drop(reclaim);
}
#[test]
fn cancelling_a_backpressured_movie_releases_queues_without_waiting_on_control() {
    let budget = pool();
    let mut movie = VideoPlayback::start(
        source(),
        || {},
        VideoOptions {
            queued_video_frames: 1,
            queued_audio_frames: 32,
            ..Default::default()
        },
        budget.clone(),
        WakeSignal::new(|| {}),
    )
    .unwrap();
    wait(|| movie.info().is_some());
    movie.cancel();
    assert_eq!(movie.terminal(), Some(VideoTerminal::Cancelled));
    wait(|| movie.worker_finished());
    drop(movie);
    assert_eq!(budget.usage().bytes, 0);
}

#[test]
fn silent_movie_uses_session_time_and_retains_its_first_frame_after_stop() {
    let budget = pool();
    let mut movie = VideoPlayback::start(
        Box::new(std::io::Cursor::new(
            include_bytes!("fixtures/baseline-srgb.mp4").as_slice(),
        )),
        || {},
        VideoOptions {
            rate: ContentRate::try_from(0.25).unwrap(),
            ..Default::default()
        },
        budget.clone(),
        WakeSignal::new(|| {}),
    )
    .unwrap();
    wait(|| movie.worker_finished());
    assert!(movie.take_audio().is_none());
    let first = movie.take_frame().unwrap();
    let first_planes: [Vec<u8>; 3] = std::array::from_fn(|index| first.frame.plane(index).to_vec());
    movie.pause(true);
    movie.tick(Duration::from_secs(2));
    assert_eq!(movie.position(), Duration::ZERO);
    movie.pause(false);
    movie.tick(Duration::from_millis(500));
    assert_eq!(movie.position(), Duration::from_millis(125));
    assert!(movie.take_frame().unwrap().frame.pts > first.frame.pts);
    movie.stop();
    movie.tick(Duration::from_secs(2));
    movie.cancel();
    assert_eq!(movie.terminal(), Some(VideoTerminal::Stopped));
    drop(movie);
    for (index, plane) in first_planes.iter().enumerate() {
        assert_eq!(first.frame.plane(index), plane);
    }
    let frame_bytes = first_planes.iter().map(Vec::len).sum::<usize>() as u64;
    assert_eq!(budget.usage().bytes, frame_bytes);
    assert_eq!(budget.usage().tickets, 1);
    drop(first);
    assert_eq!(budget.usage().bytes, 0);
    assert_eq!(budget.usage().tickets, 0);
}

mod video_decode {
    use reel_media::video::{DecodeDemand, DecodedPacket, MovieDecoder, VideoDecoder};
    fn next(decoder: &mut MovieDecoder) -> Option<DecodedPacket> {
        let std::task::Poll::Ready(packet) = decoder.poll_packet(DecodeDemand::ALL).unwrap() else {
            panic!("software decode has ready samples or ends");
        };
        packet
    }

    #[test]
    fn baseline_movie_decodes_every_picture_and_real_aac_samples() {
        let mut decoder = MovieDecoder::new(
            Box::new(std::io::Cursor::new(
                include_bytes!("fixtures/baseline-aac.mp4").as_slice(),
            )),
            super::pool(),
        )
        .unwrap();
        assert_eq!((decoder.info().width, decoder.info().height), (64, 48));
        assert_eq!(decoder.info().audio_sample_rate, Some(48000));
        let mut times = Vec::new();
        let mut audio_frames = 0;
        let mut energy = 0.;
        let mut first: Option<Vec<u8>> = None;
        let mut changed = false;
        let mut pcm_storage = None;
        while let Some(packet) = next(&mut decoder) {
            match packet {
                DecodedPacket::Video(frame) => {
                    let [y, u, v] = [0, 1, 2].map(|index| frame.plane(index));
                    assert_eq!([y.len(), u.len(), v.len()], [64 * 48, 32 * 24, 32 * 24]);
                    assert_eq!(y.as_ptr().wrapping_add(y.len()), u.as_ptr());
                    assert_eq!(u.as_ptr().wrapping_add(u.len()), v.as_ptr());
                    assert!((frame.duration - 1. / 12.).abs() < 0.00001);
                    changed |= first.as_deref().is_some_and(|v| v != y);
                    first.get_or_insert_with(|| y.to_vec());
                    times.push(frame.pts);
                }
                DecodedPacket::Audio(audio) => {
                    assert_eq!(audio.sample_rate, 48000);
                    assert_eq!(
                        *pcm_storage.get_or_insert(audio.frames.as_ptr()),
                        audio.frames.as_ptr()
                    );
                    audio_frames += audio.frames.len();
                    energy += audio
                        .frames
                        .iter()
                        .map(|[a, b]| f64::from(a * a + b * b))
                        .sum::<f64>();
                    decoder.recycle_audio(audio);
                }
            }
        }
        assert_eq!(times.len(), 12);
        assert!(times.windows(2).all(|t| t[1] > t[0]));
        assert!(changed);
        assert_eq!(audio_frames, 48000);
        assert!(energy > 100.);
        assert!(next(&mut decoder).is_none());
    }

    #[test]
    fn seek_decodes_from_idr_and_trims_audio_to_requested_sample() {
        let budget = super::pool();
        let mut decoder = MovieDecoder::new(
            Box::new(std::io::Cursor::new(
                include_bytes!("fixtures/baseline-aac.mp4").as_slice(),
            )),
            budget.clone(),
        )
        .unwrap();
        let mut retained = None;
        for (position, first_picture, pictures, samples) in
            [(0.625, 7. / 12., 5, 18000), (0.25, 0.25, 9, 36000)]
        {
            decoder.seek(position).unwrap();
            let mut video = Vec::new();
            let mut audio = 0;
            while let Some(packet) = next(&mut decoder) {
                match packet {
                    DecodedPacket::Video(frame) => {
                        video.push(frame.pts);
                        retained.get_or_insert_with(|| {
                            let luma = frame.plane(0).to_vec();
                            (frame, luma)
                        });
                    }
                    DecodedPacket::Audio(frame) => {
                        assert!(frame.pts >= position - 1e-9);
                        audio += frame.frames.len();
                        decoder.recycle_audio(frame);
                    }
                }
            }
            assert!((video[0] - first_picture).abs() < 1e-9);
            assert_eq!(video.len(), pictures);
            assert_eq!(audio, samples);
        }
        drop(decoder);
        let (frame, luma) = retained.unwrap();
        assert_eq!(frame.plane(0), luma);
        assert_eq!(budget.usage().bytes, 64 * 48 * 3 / 2);
        assert_eq!(budget.usage().tickets, 1);
        drop(frame);
        assert_eq!(budget.usage().bytes, 0);
    }

    #[test]
    fn video_preserves_declared_matrix_range_and_transfer() {
        use reel_media::video::{YuvMatrix, YuvTransfer};
        let mut decoder = MovieDecoder::new(
            Box::new(std::io::Cursor::new(
                include_bytes!("fixtures/baseline-srgb.mp4").as_slice(),
            )),
            super::pool(),
        )
        .unwrap();
        assert_eq!(decoder.info().audio_sample_rate, None);
        let Some(DecodedPacket::Video(frame)) = next(&mut decoder) else {
            panic!("video expected")
        };
        assert_eq!(frame.color.matrix, YuvMatrix::Bt709);
        assert_eq!(frame.color.transfer, YuvTransfer::Srgb);
        assert!(frame.color.full_range);
    }
    #[test]
    fn exclusive_segment_end_trims_real_aac_samples() {
        let mut decoder = MovieDecoder::new(
            Box::new(std::io::Cursor::new(
                include_bytes!("fixtures/baseline-aac.mp4").as_slice(),
            )),
            super::pool(),
        )
        .unwrap();
        decoder.seek(0.2).unwrap();
        decoder.set_end(0.4);
        let mut samples = 0;
        while let Some(packet) = next(&mut decoder) {
            if let DecodedPacket::Audio(audio) = packet {
                samples += audio.frames.len();
                assert!(audio.pts >= 0.2 - 1e-9);
            }
        }
        assert_eq!(samples, 9600);
    }
}
