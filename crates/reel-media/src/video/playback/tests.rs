use super::*;
use crate::video::{
    AudioFrames, DecodeDemand, DecodedPacket, VideoDecoder, Yuv420Layout, YuvColor,
};
use reel_core::budget::{BudgetCategory, QueueLimits};
use std::{io::Cursor, task::Poll, time::Instant};

#[derive(Debug)]
struct InterleavedFactory {
    audio_first: bool,
    audio_frames: usize,
    duration: Option<f64>,
}
struct Interleaved {
    budget: BudgetPool,
    info: VideoInfo,
    audio_first: bool,
    audio_frames: usize,
    pictures: usize,
    audio_sent: bool,
}
impl VideoDecoderFactory for InterleavedFactory {
    fn open(
        &self,
        _: Box<dyn MediaRead>,
        budget: BudgetPool,
        _: Arc<AtomicBool>,
    ) -> Result<Box<dyn VideoDecoder>, String> {
        Ok(Box::new(Interleaved {
            budget,
            info: VideoInfo {
                width: 2,
                height: 2,
                duration: self.duration,
                audio_sample_rate: Some(4),
            },
            audio_first: self.audio_first,
            audio_frames: self.audio_frames,
            pictures: 0,
            audio_sent: false,
        }))
    }
}
impl VideoDecoder for Interleaved {
    fn info(&self) -> &VideoInfo {
        &self.info
    }
    fn audio_finished(&self) -> bool {
        self.audio_sent
    }
    fn set_end(&mut self, _: f64) {}
    fn seek(&mut self, _: f64) -> Result<(), String> {
        Ok(())
    }
    fn prepare_poster(&mut self, _: f64) -> Result<(), String> {
        self.info.audio_sample_rate = None;
        self.audio_sent = true;
        Ok(())
    }
    fn poll_packet(&mut self, demand: DecodeDemand) -> Result<Poll<Option<DecodedPacket>>, String> {
        let audio = demand.audio && !self.audio_sent;
        let video = demand.video && self.pictures < 3;
        if audio && (self.audio_first || !video) {
            self.audio_sent = true;
            return Ok(Poll::Ready(Some(DecodedPacket::Audio(AudioFrames {
                pts: 0.,
                sample_rate: 4,
                storage: self
                    .budget
                    .reserve(self.audio_frames as u64 * 8)
                    .map_err(|e| e.message)?,
                frames: (1..=self.audio_frames)
                    .map(|i| [i as f32, -(i as f32)])
                    .collect(),
            }))));
        }
        if video {
            self.pictures += 1;
            return Ok(Poll::Ready(Some(DecodedPacket::Video(VideoFrame {
                storage: None,
                pts: self.pictures as f64 / 2.,
                duration: 0.5,
                width: 2,
                height: 2,
                layout: Yuv420Layout::Planar,
                row_strides: [2, 1, 1],
                planes: [vec![0; 4], vec![128], vec![128]],
                color: YuvColor {
                    matrix: crate::video::YuvMatrix::Bt709,
                    full_range: false,
                    transfer: crate::video::YuvTransfer::Bt709,
                },
            }))));
        }
        if self.pictures == 3 && self.audio_sent {
            Ok(Poll::Ready(None))
        } else {
            Ok(Poll::Pending)
        }
    }
}
fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "decoder made no bounded progress"
        );
        thread::sleep(Duration::from_millis(1));
    }
}
fn movie(audio_first: bool) -> (VideoPlayback, BudgetPool) {
    movie_at(audio_first, Duration::ZERO)
}
fn movie_at(audio_first: bool, start: Duration) -> (VideoPlayback, BudgetPool) {
    interleaved(
        InterleavedFactory {
            audio_first,
            audio_frames: 8,
            duration: Some(2.),
        },
        VideoOptions {
            queued_video_frames: 2,
            queued_audio_frames: 2,
            start,
            ..Default::default()
        },
    )
}
fn interleaved(factory: InterleavedFactory, options: VideoOptions) -> (VideoPlayback, BudgetPool) {
    let budget = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 32,
            max_bytes: 32768,
        },
    );
    let movie = VideoPlayback::start_with_decoder(
        Box::new(Cursor::new(Vec::<u8>::new())),
        || {},
        options,
        budget.clone(),
        WakeSignal::new(|| {}),
        Arc::new(factory),
    )
    .unwrap();
    (movie, budget)
}

#[test]
fn picture_slots_and_the_last_displayed_frame_have_independent_lifetimes() {
    let slot = size_of::<VideoFrameLease>() as u64;
    let budget = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 2,
            max_bytes: slot + 6,
        },
    );
    let start = |queued_video_frames, poster| {
        VideoPlayback::start_with_decoder(
            Box::new(Cursor::new(Vec::<u8>::new())),
            || {},
            VideoOptions {
                queued_video_frames,
                queued_audio_frames: usize::MAX,
                poster,
                ..Default::default()
            },
            budget.clone(),
            WakeSignal::new(|| {}),
            Arc::new(InterleavedFactory {
                audio_first: false,
                audio_frames: 8,
                duration: Some(2.),
            }),
        )
    };
    assert!(start(usize::MAX, true).is_err());
    assert!(start(3, true).is_err());
    assert_eq!(budget.usage().bytes, 0);

    let mut failed = start(1, false).unwrap();
    wait(|| failed.worker_finished());
    assert!(matches!(failed.terminal(), Some(VideoTerminal::Failed(_))));
    drop(failed);
    assert_eq!(budget.usage().bytes, 0);

    // A poster has no audio track. Its PCM limit never needs an allocation.
    let mut movie = start(1, true).unwrap();
    wait(|| movie.worker_finished());
    let picture = movie.take_frame().unwrap();
    assert_eq!(budget.usage().bytes, slot + 6);
    drop(movie);
    assert_eq!(budget.usage().bytes, 6);
    drop(picture);
    assert_eq!(budget.usage().bytes, 0);
}

#[test]
fn speed_changes_preserve_sample_phase_and_switch_clocks_after_the_last_pcm_block() {
    // Six 4 Hz samples cover the first 1.5 s of a 2 s movie.
    let (mut movie, _budget) = interleaved(
        InterleavedFactory {
            audio_first: true,
            audio_frames: 6,
            duration: Some(2.),
        },
        VideoOptions {
            queued_audio_frames: 6,
            queued_video_frames: 3,
            rate: ContentRate::try_from(2.).unwrap(),
            end: Some(Duration::from_secs(900)),
            ..Default::default()
        },
    );
    wait(|| movie.worker_finished());
    let (mut sound, ()) = movie.take_audio().unwrap().into_sound().unwrap();
    let info = reel_audio::info::MockInfoBuilder::new().build();
    let mut out = [Frame::ZERO];
    assert!(movie.take_frame().is_none());
    assert_eq!(movie.next_frame_after(), Some(Duration::from_millis(250)));
    sound.process(&mut out, 0.25, &info);
    assert_eq!(out[0], Frame::new(1., -1.));
    movie.tick(Duration::ZERO);
    assert_eq!(movie.position(), Duration::from_millis(500));
    assert_eq!(movie.take_frame().unwrap().frame.pts, 0.5);

    movie.pause(true);
    movie.set_rate(ContentRate::try_from(0.5).unwrap());
    sound.process(&mut out, 0.25, &info);
    movie.tick(Duration::from_secs(1));
    assert_eq!(out[0], Frame::ZERO);
    assert_eq!(movie.position(), Duration::from_millis(500));
    movie.pause(false);
    sound.process(&mut out, 0.25, &info);
    movie.tick(Duration::ZERO);
    assert_eq!(movie.position(), Duration::from_millis(625));
    movie.set_rate(ContentRate::try_from(1.5).unwrap());
    sound.process(&mut out, 0.25, &info);
    assert_eq!(out[0], Frame::new(3.5, -3.5));
    movie.tick(Duration::ZERO);
    assert_eq!(movie.take_frame().unwrap().frame.pts, 1.);

    movie.set_rate(ContentRate::try_from(4.).unwrap());
    sound.process(&mut out, 0.25, &info);
    assert!(sound.finished());
    movie.tick(Duration::from_millis(250));
    assert_eq!(movie.position(), Duration::from_millis(1500));
    assert_eq!(movie.take_frame().unwrap().frame.pts, 1.5);
    movie.tick(Duration::from_millis(125));
    assert_eq!(movie.position(), Duration::from_secs(2));
    assert_eq!(movie.terminal(), Some(VideoTerminal::Completed));
}

#[test]
fn clip_end_stays_absolute_after_seek_and_preserves_the_last_picture() {
    for (duration, limit, audio_frames, end, last_picture) in [
        (Some(2.), Some(1.25), 8, 1.25, 1.),
        (None, Some(900.), 4, 2., 1.5),
        (None, None, 8, 2.5, 1.5),
    ] {
        let (mut movie, _) = interleaved(
            InterleavedFactory {
                audio_first: false,
                audio_frames,
                duration,
            },
            VideoOptions {
                start: Duration::from_millis(500),
                end: limit.map(Duration::from_secs_f64),
                queued_audio_frames: 8,
                queued_video_frames: 3,
                ..Default::default()
            },
        );
        wait(|| movie.worker_finished());
        assert_eq!(movie.info().unwrap().duration, Some(end));
        let (mut sound, ()) = movie.take_audio().unwrap().into_sound().unwrap();
        let info = reel_audio::info::MockInfoBuilder::new().build();
        sound.process(&mut [Frame::ZERO; 8], 0.25, &info);
        assert!(sound.finished());
        movie.tick(Duration::ZERO);
        movie.tick(Duration::from_secs(3));
        assert_eq!(movie.position(), Duration::from_secs_f64(end));
        assert_eq!(movie.terminal(), None);
        assert_eq!(movie.take_frame().unwrap().frame.pts, last_picture);
        movie.tick(Duration::ZERO);
        assert_eq!(movie.terminal(), Some(VideoTerminal::Completed));
    }
}

#[test]
fn future_picture_backpressure_keeps_pcm_advancing_and_retires_partial_packet() {
    let (mut movie, budget) = movie(false);
    let mut audio = None;
    wait(|| {
        audio = movie.take_audio();
        audio.is_some()
    });
    let mut audio = audio.unwrap();
    // No picture is due at clock zero. Filling that queue must still reach PCM.
    wait(|| audio.consumer.slots() == 2);
    assert_eq!(movie.shared.state.lock().unwrap().frames.len(), 2);
    assert!(movie.take_frame().is_none());
    assert_eq!(movie.next_frame_after(), Some(Duration::from_millis(500)));
    movie.pause(true);
    assert_eq!(movie.next_frame_after(), None);
    movie.pause(false);
    assert!(!movie.shared.transport.audio_end.load(Ordering::Acquire));
    let mut pictures = Vec::new();
    for expected in 1..=8 {
        if expected == 2 {
            // A near deadline requests another host tick without selecting a
            // picture until the mixer publishes the rest of its PCM position.
            movie
                .shared
                .transport
                .position_bits
                .store(0.499_999_f64.to_bits(), Ordering::Release);
            movie.tick(Duration::ZERO);
            assert!(movie.take_frame().is_none());
            assert_eq!(movie.next_frame_after(), Some(Duration::from_millis(1)));
        }
        let mut sample = None;
        wait(|| {
            sample = audio.consumer.pop().ok();
            sample.is_some()
        });
        let sample = sample.unwrap();
        assert_eq!(
            sample.frame,
            Frame::new(expected as f32, -(expected as f32))
        );
        movie
            .shared
            .transport
            .position_bits
            .store(sample.end.to_bits(), Ordering::Release);
        movie.tick(Duration::ZERO);
        if let Some(frame) = movie.take_frame() {
            pictures.push(frame.frame.pts);
        }
    }
    wait(|| movie.worker_finished());
    if let Some(frame) = movie.take_frame() {
        pictures.push(frame.frame.pts);
    }
    assert_eq!(pictures, [0.5, 1., 1.5]);
    assert!(movie.shared.transport.audio_end.load(Ordering::Acquire));
    movie
        .shared
        .transport
        .audio_drained
        .store(true, Ordering::Release);
    movie.tick(Duration::ZERO);
    assert_eq!(movie.terminal(), Some(VideoTerminal::Completed));
    assert_eq!(movie.next_frame_after(), None);
    drop(audio);
    drop(movie);
    assert_eq!(budget.usage().bytes, 0);
}

#[test]
fn partial_pcm_backpressure_keeps_picture_queue_filled_and_cancel_reclaims_storage() {
    let (mut movie, budget) = movie(true);
    // The first PCM packet exceeds the entire ring. Its remainder cannot stop
    // picture publication, including while the mixer has not admitted the stream.
    wait(|| movie.shared.state.lock().unwrap().frames.len() == 2);
    assert!(!movie.shared.transport.audio_end.load(Ordering::Acquire));
    assert!(
        movie
            .shared
            .state
            .lock()
            .unwrap()
            .audio
            .as_ref()
            .unwrap()
            .consumer
            .slots()
            == 2
    );
    movie.cancel();
    wait(|| movie.worker_finished());
    assert_eq!(movie.terminal(), Some(VideoTerminal::Cancelled));
    drop(movie);
    assert_eq!(budget.usage().bytes, 0);
}

#[test]
fn each_seek_uses_its_own_last_pcm_position_while_the_mixer_is_idle() {
    for start in [1.25, 0.25] {
        let (mut movie, budget) = movie_at(false, Duration::from_secs_f64(start));
        let mut audio = None;
        wait(|| {
            audio = movie.take_audio();
            audio.is_some()
        });
        let (mut sound, ()) = audio.unwrap().into_sound().unwrap();
        let info = reel_audio::info::MockInfoBuilder::new().build();
        movie.tick(Duration::from_secs(1));
        assert_eq!(movie.position(), Duration::from_secs_f64(start));
        sound.process(&mut [Frame::ZERO], 0.125, &info);
        for _ in 0..2 {
            movie.tick(Duration::from_secs(1));
            assert_eq!(movie.position(), Duration::from_secs_f64(start + 0.125));
            assert_eq!(movie.shared.state.lock().unwrap().position, start + 0.125);
        }
        movie.cancel();
        wait(|| movie.worker_finished());
        drop(sound);
        drop(movie);
        assert_eq!(budget.usage().bytes, 0);
    }
}

#[test]
fn owned_picture_storage_retains_its_budget_through_shared_cpu_views() {
    #[derive(Debug)]
    struct Owned {
        y: [u8; 4],
        uv: [u8; 2],
        _ticket: BudgetTicket,
    }
    impl reel_core::image::Yuv420Storage for Owned {
        fn plane(&self, index: usize) -> &[u8] {
            match index {
                0 => &self.y,
                1 => &self.uv,
                _ => &[],
            }
        }
        fn native_storage(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
            Some(self)
        }
    }
    let budget = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 4,
            max_bytes: 16,
        },
    );
    let source = Arc::new(Owned {
        y: [3; 4],
        uv: [128; 2],
        _ticket: budget.reserve(6).unwrap(),
    });
    let frame = Arc::new(ResidentFrame {
        frame: VideoFrame {
            storage: Some(source),
            pts: 0.,
            duration: 1.,
            width: 2,
            height: 2,
            layout: Yuv420Layout::Nv12,
            row_strides: [2, 2, 0],
            planes: std::array::from_fn(|_| Vec::new()),
            color: YuvColor {
                matrix: crate::video::YuvMatrix::Bt709,
                full_range: false,
                transfer: crate::video::YuvTransfer::Bt709,
            },
        },
        _ticket: None,
    });
    let image = reel_core::image::Yuv420Image::with_layout(
        [2, 2],
        frame.frame.color,
        Yuv420Layout::Nv12,
        [2, 2, 0],
        frame.clone(),
    )
    .unwrap();
    drop(frame);
    assert_eq!(image.plane(0), [3; 4]);
    assert!(image.native_storage().unwrap().is::<Owned>());
    assert_eq!(budget.usage().bytes, 6);
    drop(image);
    assert_eq!(budget.usage().bytes, 0);
}
