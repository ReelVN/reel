use std::time::Duration;

use crate::frame::Frame;

use super::StaticSoundData;

#[test]
fn slice_keeps_the_original_duration_and_offsets_frames() {
	let static_sound = StaticSoundData {
		sample_rate: 1,
		frames: (0..10).map(|i| Frame::from_mono(i as f32)).collect(),
		settings: Default::default(),
		slice: None,
	}
	.slice(3.0..6.0);
	assert_eq!(static_sound.duration(), Duration::from_secs(3));
	assert_eq!(static_sound.unsliced_duration(), Duration::from_secs(10));
	for i in 0..3 {
		assert_eq!(
			static_sound.frame_at_index(i),
			Some(Frame::from_mono(i as f32 + 3.0))
		);
	}
	assert!(static_sound.frame_at_index(3).is_none());
}
