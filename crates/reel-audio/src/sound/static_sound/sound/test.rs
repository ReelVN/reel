use std::{sync::Arc, time::Duration};
mod rate;

use crate::{
	Decibels, Panning, StartTime, Tween,
	frame::Frame,
	info::MockInfoBuilder,
	sound::{
		PlaybackState, Sound,
		static_sound::{StaticSoundData, StaticSoundSettings},
	},
	test_helpers::expect_frame_soon,
};

fn queue_data(rate: u32, samples: &[f32]) -> StaticSoundData {
	StaticSoundData {
		sample_rate: rate,
		frames: samples
			.iter()
			.map(|sample| Frame::from_mono(*sample))
			.collect(),
		settings: StaticSoundSettings::new(),
		slice: None,
	}
}

#[test]
fn mixed_frame_storage_keeps_cross_rate_queue_samples_and_freezes_missing_seek() {
	use crate::sound::static_sound::{FrameSource, FrameStorage, QueuedStaticSound};
	use std::sync::atomic::{AtomicBool, Ordering};
	struct Window {
		frames: Arc<Vec<Frame>>,
		ready: AtomicBool,
	}
	impl FrameSource for Window {
		fn len(&self) -> usize {
			self.frames.len()
		}
		fn frame(&self, index: usize) -> Option<Frame> {
			self.ready
				.load(Ordering::Acquire)
				.then(|| self.frames.get(index).copied())
				.flatten()
		}
	}
	fn render(stream: bool) -> Vec<Frame> {
		let (mut sound, _, mut queue) =
			queue_data(4, &[1., 2., 3.]).into_sound_with_queue(2, Arc::new(()));
		let mut next = queue_data(8, &[4., 5., 6., 7., 8.]);
		if stream {
			next.frames = FrameStorage::Stream(Arc::new(Window {
				frames: next.frames.static_frames().unwrap().clone(),
				ready: AtomicBool::new(true),
			}));
		}
		queue.announce(1).unwrap();
		assert!(
			queue
				.push(QueuedStaticSound {
					index: 1,
					data: next,
					retention: None
				})
				.is_ok()
		);
		queue.start();
		let info = MockInfoBuilder::new().build();
		(0..50)
			.map(|_| {
				sound.on_start_processing();
				sound.process_one(0.125, &info)
			})
			.collect()
	}
	assert_eq!(
		render(true),
		render(false),
		"one interpolation path across static/stream and sample-rate boundaries"
	);
	let source = Arc::new(Window {
		frames: (0..100)
			.map(|n| Frame::from_mono(n as f32))
			.collect::<Vec<_>>()
			.into(),
		ready: AtomicBool::new(false),
	});
	let data = StaticSoundData {
		sample_rate: 1,
		frames: FrameStorage::Stream(source.clone()),
		settings: Default::default(),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();
	let info = MockInfoBuilder::new().build();
	for _ in 0..10 {
		sound.on_start_processing();
		assert_eq!(sound.process_one(1., &info), Frame::ZERO);
	}
	assert_eq!(handle.position(), 0.);
	source.ready.store(true, Ordering::Release);
	assert_eq!(
		sound.process_one(1., &info),
		Frame::from_mono(0.).panned(Panning::CENTER)
	);
	source.ready.store(false, Ordering::Release);
	handle.seek_to(15.);
	for _ in 0..10 {
		sound.on_start_processing();
		assert_eq!(sound.process_one(1., &info), Frame::ZERO);
	}
	assert_eq!(handle.position(), 15.);
	source.ready.store(true, Ordering::Release);
	assert_eq!(
		sound.process_one(1., &info),
		Frame::from_mono(15.).panned(Panning::CENTER)
	);
}

#[test]
fn full_queue_returns_original_pcm_and_residency_for_retry() {
	use crate::sound::static_sound::QueuedStaticSound;
	let (mut sound, _, mut queue) = queue_data(4, &[1., 2.]).into_sound_with_queue(1, Arc::new(()));
	queue.announce(2).unwrap();
	assert!(
		queue
			.push(QueuedStaticSound {
				index: 1,
				data: queue_data(4, &[3., 4.]),
				retention: None,
			})
			.is_ok()
	);
	let data = queue_data(4, &[5., 6.]);
	let frames = data.frames.clone();
	let retention: Arc<dyn Send + Sync> = Arc::new(());
	let rejected = queue
		.push(QueuedStaticSound {
			index: 2,
			data,
			retention: Some(retention.clone()),
		})
		.unwrap_err();
	assert_eq!(rejected.index, 2);
	assert!(Arc::ptr_eq(
		rejected.data.frames.static_frames().unwrap(),
		frames.static_frames().unwrap()
	));
	assert!(Arc::ptr_eq(
		rejected.retention.as_ref().unwrap(),
		&retention
	));
	queue.start();
	let info = MockInfoBuilder::new().build();
	assert_eq!(
		sound.process_one(0.25, &info),
		Frame::from_mono(1.).panned(Panning::CENTER)
	);
	assert!(queue.push(rejected).is_ok());
	for sample in 2..=6 {
		assert_eq!(
			sound.process_one(0.25, &info),
			Frame::from_mono(sample as f32).panned(Panning::CENTER)
		);
	}
}

#[test]
fn announced_late_queue_holds_position_and_resumes() {
	use crate::sound::static_sound::QueuedStaticSound;
	let (mut sound, handle, mut queue) =
		queue_data(4, &[1., 2., 3.]).into_sound_with_queue(2, Arc::new(()));
	queue.announce(1).unwrap();
	queue.start();
	let info = MockInfoBuilder::new().build();
	for _ in 0..12 {
		sound.process_one(0.25, &info);
	}
	sound.on_start_processing();
	let waiting = handle.queue_cursor();
	assert_eq!(waiting, (0, 0.75));
	for _ in 0..12 {
		assert_eq!(sound.process_one(0.25, &info), Frame::ZERO);
	}
	sound.on_start_processing();
	assert_eq!(handle.queue_cursor(), waiting);
	assert!(!sound.finished());
	assert!(
		queue
			.push(QueuedStaticSound {
				index: 1,
				data: queue_data(4, &[4., 5., 6.]),
				retention: None
			})
			.is_ok()
	);
	for sample in 4..=6 {
		assert_eq!(
			sound.process_one(0.25, &info),
			Frame::from_mono(sample as f32).panned(Panning::CENTER)
		);
	}
}

#[test]
fn queued_loop_exits_at_current_pass_end() {
	use crate::sound::static_sound::QueuedStaticSound;
	let data = queue_data(4, &[1., 2., 3., 4.]).loop_region(0.25..0.75);
	let (mut sound, _, mut queue) = data.into_sound_with_queue(2, Arc::new(()));
	queue.start();
	let info = MockInfoBuilder::new().build();
	for sample in [1., 2., 3., 2., 3.] {
		assert_eq!(
			sound.process_one(0.25, &info),
			Frame::from_mono(sample).panned(Panning::CENTER)
		);
	}
	queue.announce(1).unwrap();
	assert!(
		queue
			.push(QueuedStaticSound {
				index: 1,
				data: queue_data(4, &[5., 6., 7.]),
				retention: None
			})
			.is_ok()
	);
	let mut output = Vec::new();
	for _ in 0..8 {
		output.push(sound.process_one(0.25, &info).left);
	}
	let expected =
		[2., 3., 5., 6., 7.].map(|sample| Frame::from_mono(sample).panned(Panning::CENTER).left);
	assert_eq!(&output[..5], &expected);
}

#[test]
fn queue_seek_targets_current_source_even_when_successor_is_prefetched() {
	use crate::sound::static_sound::QueuedStaticSound;
	let (mut sound, mut handle, mut queue) =
		queue_data(4, &[1., 2., 3., 4.]).into_sound_with_queue(3, Arc::new(()));
	queue.announce(1).unwrap();
	assert!(
		queue
			.push(QueuedStaticSound {
				index: 1,
				data: queue_data(8, &[5., 6., 7., 8.]),
				retention: None
			})
			.is_ok()
	);
	queue.start();
	let info = MockInfoBuilder::new().build();
	for _ in 0..2 {
		sound.process_one(0.25, &info);
	}
	sound.on_start_processing();
	assert_eq!(handle.queue_cursor(), (0, 0.5));
	handle.seek_to(0.0);
	sound.on_start_processing();
	assert_eq!(handle.queue_cursor(), (0, 0.0));
	let output: Vec<_> = (0..6)
		.map(|_| sound.process_one(0.25, &info).left)
		.collect();
	let expected = [1., 2., 3., 4., 5., 7.]
		.map(|sample| Frame::from_mono(sample).panned(Panning::CENTER).left);
	assert_eq!(output, expected);
}

#[test]
fn queue_skips_exhausted_start_positions_without_inserting_silence() {
	use crate::sound::static_sound::QueuedStaticSound;
	for exhausted_first in [false, true] {
		let data = queue_data(4, &[1., 2.]).start_position(if exhausted_first { 0.5 } else { 0.0 });
		let (mut sound, _, mut queue) = data.into_sound_with_queue(8, Arc::new(()));
		queue.announce(7).unwrap();
		for index in 1..=7 {
			let data = if index == 7 {
				queue_data(4, &[3., 4.])
			} else {
				queue_data(4, &[9.]).start_position(0.25)
			};
			assert!(
				queue
					.push(QueuedStaticSound {
						index,
						data,
						retention: None
					})
					.is_ok()
			);
		}
		queue.start();
		let info = MockInfoBuilder::new().build();
		for sample in (if exhausted_first { 3 } else { 1 })..=4 {
			assert_eq!(
				sound.process_one(0.25, &info),
				Frame::from_mono(sample as f32).panned(Panning::CENTER)
			);
		}
	}
}

#[test]
fn pause_and_stop_fade_the_same_samples_but_only_pause_can_resume() {
	let info = MockInfoBuilder::new().build();
	let sample = |db| Frame::from_mono(Decibels(db).as_amplitude()).panned(Panning::CENTER);
	let fade = Tween {
		duration: Duration::from_secs(4),
		..Default::default()
	};
	for stop in [false, true] {
		let (mut sound, mut handle) = queue_data(1, &[1.; 100]).split();
		sound.process_one(1., &info);
		if stop {
			handle.stop(fade);
		} else {
			handle.pause(fade);
		}
		sound.on_start_processing();
		expect_frame_soon(sample(-15.), &mut sound);
		for db in [-30., -45.] {
			assert_eq!(sound.process_one(1., &info), sample(db));
		}
		sound.on_start_processing();
		let position = handle.position();
		for _ in 0..10 {
			assert_eq!(sound.process_one(1., &info), Frame::ZERO);
			sound.on_start_processing();
			assert_eq!(handle.position(), position);
			assert_eq!(sound.finished(), stop);
		}
		assert_eq!(
			handle.state(),
			if stop {
				PlaybackState::Stopped
			} else {
				PlaybackState::Paused
			}
		);
		if !stop {
			handle.resume(fade);
			sound.on_start_processing();
			expect_frame_soon(sample(-45.), &mut sound);
			for db in [-30., -15., 0.] {
				assert_eq!(sound.process_one(1., &info), sample(db));
			}
			sound.on_start_processing();
			assert_eq!(handle.state(), PlaybackState::Playing);
		}
	}
}

/// Tests that a `StaticSound` can be paused, resumed, and stopped immediately
/// even if it's waiting for its start time.
#[test]
fn immediate_playback_state_change_with_start_time() {
	let info = MockInfoBuilder::new().build();

	let data = StaticSoundData {
		sample_rate: 1,
		frames: (1..100).map(|_| Frame::from_mono(1.0)).collect(),
		settings: StaticSoundSettings::new().start_time(Duration::from_secs(10)),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();

	handle.pause(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Paused);

	handle.resume(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Playing);

	handle.stop(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Stopped);
}

/// Tests that a `StaticSound` can be set to resume at a certain start time.
#[test]
fn resume_at() {
	let info = MockInfoBuilder::new().build();

	let data = StaticSoundData {
		sample_rate: 1,
		frames: (1..100).map(|_| Frame::from_mono(1.0)).collect(),
		settings: StaticSoundSettings::new(),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();

	handle.pause(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Paused);

	handle.resume_at(
		StartTime::Delayed(Duration::from_secs(2)),
		Tween {
			duration: Duration::from_secs(1),
			..Default::default()
		},
	);
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::WaitingToResume);

	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Resuming);
	sound.process_one(1.0, &info);
	sound.on_start_processing();
	assert_eq!(handle.state(), PlaybackState::Playing);
}

/// Tests that starting a `StaticSound` past the end of the sound
/// will not cause a panic.
#[test]
#[allow(clippy::float_cmp)]
fn out_of_bounds_start_position() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: (0..10).map(|i| Frame::from_mono(i as f32)).collect(),
		settings: StaticSoundSettings::new().start_position(15.0),
		slice: None,
	};
	let (mut sound, _) = data.split();
	sound.process_one(1.0, &MockInfoBuilder::new().build());
}

#[test]
fn level_tracks_the_processed_stereo_block_and_forgets_previous_peaks() {
	let frames = [
		Frame::new(0.2, -0.8),
		Frame::new(-0.3, 0.1),
		Frame::new(-0.5, 0.3),
		Frame::ZERO,
		Frame::from_mono(4.0),
		Frame::ZERO,
		Frame::ZERO,
		Frame::ZERO,
		Frame::ZERO,
	];
	let data = StaticSoundData {
		sample_rate: 8,
		frames: frames.to_vec().into(),
		settings: StaticSoundSettings::new().volume(-3.0),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();
	let info = MockInfoBuilder::new().build();
	let mut block = [Frame::ZERO; 2];
	handle.set_ducking(
		Decibels(-3.0),
		Tween {
			duration: Duration::ZERO,
			..Default::default()
		},
	);
	assert_eq!(handle.level(), 0.);
	for _ in 0..4 {
		sound.on_start_processing();
		sound.process(&mut block, 0.125, &info);
		// Ducking interpolates across the first block. Compare with actual PCM.
		let expected = block
			.iter()
			.flat_map(|frame| [frame.left.abs(), frame.right.abs()])
			.fold(0.0_f32, f32::max)
			.min(1.);
		let peak = handle.level();
		assert_eq!(peak, expected);
		assert_eq!(handle.level(), peak, "reads do not consume the peak");
	}
}

#[test]
fn ducking_scales_current_volume_without_overwriting_it() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: vec![Frame::from_mono(1.0); 32].into(),
		settings: StaticSoundSettings::new(),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();
	let now = Tween {
		duration: Duration::ZERO,
		..Default::default()
	};
	handle.set_ducking(Decibels(-6.0), now);
	handle.set_volume(-3.0, now);
	sound.on_start_processing();
	expect_frame_soon(
		Frame::from_mono(Decibels(-6.0).as_amplitude() * Decibels(-3.0).as_amplitude())
			.panned(Panning::CENTER),
		&mut sound,
	);
	handle.set_volume(-12.0, now);
	handle.set_ducking(Decibels::IDENTITY, now);
	sound.on_start_processing();
	expect_frame_soon(
		Frame::from_mono(Decibels(-12.0).as_amplitude()).panned(Panning::CENTER),
		&mut sound,
	);
}

/// Tests that the panning of a `StaticSound` can be changed
/// after the sound is started.
#[test]
fn set_panning() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: vec![Frame::from_mono(1.0); 10].into(),
		settings: StaticSoundSettings::new(),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();

	assert_eq!(
		sound.process_one(1.0, &MockInfoBuilder::new().build()),
		Frame::from_mono(1.0).panned(Panning::CENTER)
	);
	handle.set_panning(
		Panning::LEFT,
		Tween {
			duration: Duration::ZERO,
			..Default::default()
		},
	);
	sound.on_start_processing();
	expect_frame_soon(Frame::from_mono(1.0).panned(Panning::LEFT), &mut sound);
}

/// Tests that a `StaticSound` outputs interpolated samples correctly
/// when looping.
#[test]
fn interpolates_samples_when_looping() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: vec![Frame::from_mono(10.0), Frame::from_mono(9.0)].into(),
		settings: StaticSoundSettings::new().loop_region(Some((..).into())),
		slice: None,
	};
	let (mut sound, _) = data.split();
	sound.process_one(1.5, &MockInfoBuilder::new().build());
	// because we're looping back to the first sample, which is 10.0,
	// the interpolated sample should be be tween 9.0 and 10.0
	let frame = sound.process_one(1.0, &MockInfoBuilder::new().build());
	assert!(frame.left > 9.0 && frame.left < 10.0);
}

/// Tests that a `StaticSound` can seek to a position.
#[test]
fn seek_to() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: (0..100).map(|i| Frame::from_mono(i as f32)).collect(),
		settings: StaticSoundSettings::new(),
		slice: None,
	};
	let (mut sound, mut handle) = data.split();
	let info = MockInfoBuilder::new().build();
	sound.process_one(0.5, &info);
	handle.seek_to(15.0);
	assert_eq!(handle.position(), 15.0);
	// The output has consumed the old command, but has not applied it yet.
	let (sequence, position) = sound.command_readers.seek_to.read().unwrap();
	handle.seek_to(30.0);
	sound.apply_seek(sequence, position);
	assert_eq!(
		handle.position(),
		30.0,
		"old acknowledgement must not hide new seek"
	);
	sound.on_start_processing();
	assert_eq!(handle.position(), 30.0);
	assert_eq!(
		sound.process_one(1.0, &info),
		Frame::from_mono(30.0).panned(Panning::CENTER)
	);

	handle.pause(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	handle.seek_to(45.0);
	sound.on_start_processing();
	assert_eq!(sound.process_one(1.0, &info), Frame::ZERO);
	assert_eq!(handle.position(), 45.0);
	assert_eq!(handle.state(), PlaybackState::Paused);
	handle.seek_to(50.0);
	sound.on_start_processing();
	assert_eq!(sound.process_one(1.0, &info), Frame::ZERO);
	handle.resume(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	assert_eq!(
		sound.process_one(1.0, &info),
		Frame::from_mono(50.0).panned(Panning::CENTER)
	);

	handle.pause(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	handle.seek_to(100.0);
	sound.on_start_processing();
	assert_eq!(sound.process_one(1.0, &info), Frame::ZERO);
	assert_eq!(handle.position(), 100.0);
	assert_eq!(handle.state(), PlaybackState::Paused);
	handle.seek_to(5.0);
	sound.on_start_processing();
	handle.resume(Tween {
		duration: Duration::ZERO,
		..Default::default()
	});
	sound.on_start_processing();
	assert_eq!(
		sound.process_one(1.0, &info),
		Frame::from_mono(5.0).panned(Panning::CENTER)
	);
	handle.seek_to(100.0);
	sound.on_start_processing();
	sound.process_one(1.0, &info);
	assert!(sound.finished());
	handle.seek_to(0.0);
	assert_eq!(handle.position(), 100.0);
	assert!(sound.finished());
}

/// Tests that a `StaticSound` can play in reverse.
#[test]
fn reverse() {
	let data = StaticSoundData {
		sample_rate: 1,
		frames: (0..10).map(|i| Frame::from_mono(i as f32)).collect(),
		settings: StaticSoundSettings::new().reverse(true),
		slice: None,
	};
	let (mut sound, _) = data.split();

	for i in (4..=9).rev() {
		assert_eq!(
			sound.process_one(1.0, &MockInfoBuilder::new().build()),
			Frame::from_mono(i as f32).panned(Panning::CENTER)
		);
	}
}

#[test]
fn unknown_frame_count_adopts_eof_for_completion_and_whole_loop() {
	use crate::sound::static_sound::{FrameSource, FrameStorage};
	use std::sync::atomic::{AtomicUsize, Ordering};
	struct Unknown {
		length: AtomicUsize,
	}
	impl FrameSource for Unknown {
		fn len(&self) -> usize {
			self.length.load(Ordering::Acquire)
		}
		fn frame(&self, index: usize) -> Option<Frame> {
			(index < 8).then(|| Frame::from_mono(index as f32 + 1.))
		}
	}
	for looping in [false, true] {
		let source = Arc::new(Unknown {
			length: AtomicUsize::new(usize::MAX),
		});
		let mut data = StaticSoundData {
			sample_rate: 1,
			frames: FrameStorage::Stream(source.clone()),
			settings: Default::default(),
			slice: None,
		};
		if looping {
			data = data.loop_region(..);
		}
		let (mut sound, _) = data.split();
		let info = MockInfoBuilder::new().build();
		for _ in 0..3 {
			sound.process_one(1., &info);
		}
		source.length.store(8, Ordering::Release);
		sound.on_start_processing();
		for _ in 0..20 {
			sound.process_one(1., &info);
		}
		assert_eq!(sound.finished(), !looping);
		if looping {
			assert!(sound.process_one(1., &info) != Frame::ZERO);
		}
	}
}

#[test]
fn queued_stream_preroll_recovers_within_one_callback_without_skipping_samples() {
	use crate::sound::static_sound::{FrameSource, FrameStorage, QueuedStaticSound};
	use std::sync::atomic::{AtomicUsize, Ordering};
	struct Delayed {
		attempts: AtomicUsize,
		delay: usize,
	}
	impl FrameSource for Delayed {
		fn len(&self) -> usize {
			8
		}
		fn frame(&self, index: usize) -> Option<Frame> {
			if self.attempts.fetch_add(1, Ordering::Relaxed) < self.delay {
				return None;
			}
			(index < 8).then(|| Frame::from_mono(index as f32 + 3.))
		}
	}
	fn render(delay: usize) -> Vec<Frame> {
		let (mut sound, _, mut queue) =
			queue_data(4, &[1., 2., 3., 4., 5., 6., 7., 8.]).into_sound_with_queue(2, Arc::new(()));
		let next = StaticSoundData {
			sample_rate: 8,
			frames: FrameStorage::Stream(Arc::new(Delayed {
				attempts: AtomicUsize::new(0),
				delay,
			})),
			settings: Default::default(),
			slice: None,
		};
		queue.announce(1).unwrap();
		assert!(
			queue
				.push(QueuedStaticSound {
					index: 1,
					data: next,
					retention: None
				})
				.is_ok()
		);
		queue.start();
		sound.on_start_processing();
		let mut out = [Frame::ZERO; 128];
		sound.process(&mut out, 0.125, &MockInfoBuilder::new().build());
		out.into_iter().filter(|f| *f != Frame::ZERO).collect()
	}
	assert_eq!(render(10), render(0));
}
