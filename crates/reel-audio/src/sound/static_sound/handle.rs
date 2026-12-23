use std::sync::{Arc, atomic::Ordering};

use crate::{
	Decibels, Panning, PlaybackRate, StartTime, Tween,
	command::{ValueChangeCommand, handle_param_setters},
	sound::{IntoOptionalRegion, PlaybackState},
};

use super::{CommandWriters, RateChangeCommand, sound::Shared};

/// Controls a static sound.
#[derive(Debug)]
pub struct StaticSoundHandle {
	pub(super) command_writers: CommandWriters,
	pub(super) shared: Arc<Shared>,
	pub(super) pending_seek: (u64, f64),
	pub(super) pending_rate: Option<RateChangeCommand>,
}

impl StaticSoundHandle {
	/// Whether the host released the initial batch of this queued sound.
	/// Always false for sounds created without a queue.
	pub fn queue_started(&self) -> bool {
		self.shared.queue_started.load(Ordering::Acquire)
	}

	/// Set the independent temporary gain on this playback.
	pub fn set_ducking(&mut self, gain: Decibels, tween: Tween) {
		self.command_writers.set_ducking.write(ValueChangeCommand {
			target: gain.into(),
			tween,
		});
	}

	/// Source cursor and fixed-rate ramp from one callback publication. Pending
	/// absolute seeks and rate commands remain visible until acknowledged by PCM.
	pub fn playback(&self) -> super::StaticSoundPlayback {
		let (mut playback, applied_rate) = self.shared.playback();
		if self.state() != PlaybackState::Stopped {
			if self.pending_seek.0 != self.shared.applied_seek() {
				playback.position = self.pending_seek.1;
			}
			if let Some(command) = self.pending_rate
				&& command.sequence != applied_rate
			{
				let crate::Value::Fixed(target) = command.change.target;
				if let Some(baseline) = command.baseline_after(applied_rate) {
					playback.rate = baseline;
				}
				if command.change.tween.duration.is_zero() {
					playback.rate = target;
				}
				playback.rate_target = target;
				playback.rate_remaining = command.change.tween.duration;
			}
		}
		playback
	}
	/// Coherent segment identity and source-local content position.
	pub fn queue_cursor(&self) -> (u64, f64) {
		let (item, position) = self.shared.cursor();
		(
			item,
			if self.pending_seek.0 != self.shared.applied_seek()
				&& self.state() != PlaybackState::Stopped
			{
				self.pending_seek.1
			} else {
				position
			},
		)
	}
	/// Returns the current playback state of the sound.
	#[must_use]
	pub fn state(&self) -> PlaybackState {
		self.shared.state()
	}

	/// Absolute peak of the latest output block across channels, clamped to 0..1.
	/// Includes this sound's gain, ducking, fade and pan, before track mixing.
	#[must_use]
	pub fn level(&self) -> f32 {
		self.shared.level()
	}

	/// Returns the current playback position of the sound (in seconds).
	/// A pending absolute seek reports its target until the output applies it.
	#[must_use]
	pub fn position(&self) -> f64 {
		if self.pending_seek.0 != self.shared.applied_seek()
			&& self.state() != PlaybackState::Stopped
		{
			self.pending_seek.1
		} else {
			self.shared.position()
		}
	}

	handle_param_setters! {
		/// Sets the volume of the sound.
		volume: Decibels,
	}

	/// Sets the playback rate of the sound.
	pub fn set_playback_rate(&mut self, rate: impl Into<crate::Value<PlaybackRate>>, tween: Tween) {
		let sequence = self
			.pending_rate
			.map_or(0, |command| command.sequence)
			.wrapping_add(1);
		let target = rate.into();
		let mut baseline = self.pending_rate.and_then(|command| command.baseline);
		if tween.duration.is_zero() && tween.start_time == StartTime::Immediate {
			let crate::Value::Fixed(rate) = target;
			baseline = Some((sequence, rate));
		}
		let command = RateChangeCommand {
			sequence,
			baseline,
			change: crate::command::ValueChangeCommand { target, tween },
		};
		self.pending_rate = Some(command);
		self.command_writers.set_playback_rate.write(command);
	}

	handle_param_setters! {
		/// Sets the panning of the sound, where `-1.0` is hard left,
		/// `0.0` is center, and `1.0` is hard right.
		panning: Panning,
	}

	/**
	Sets the portion of the sound that will play in a loop.

	# Examples

	Set the sound to loop the portion from 3 seconds in to the end:

	```no_run
	# #[cfg(feature = "symphonia")]
	# fn main() -> Result<(), Box<dyn std::error::Error>> {
	# use reel_audio::{
	# 	AudioManager, AudioManagerSettings, DefaultBackend,
	# 	sound::static_sound::{StaticSoundData, StaticSoundSettings},
	# };
	# let mut manager = AudioManager::<DefaultBackend>::new(AudioManagerSettings::default())?;
	# let mut sound = manager.play(StaticSoundData::from_file("sound.ogg")?)?;
	sound.set_loop_region(3.0..);
	# Result::<(), Box<dyn std::error::Error>>::Ok(())
	# }
	# #[cfg(not(feature = "symphonia"))]
	# fn main() {}
	```

	Set the sound to loop the portion from 2 to 4 seconds:

	```no_run
	# #[cfg(feature = "symphonia")]
	# fn main() -> Result<(), Box<dyn std::error::Error>> {
	# use reel_audio::{
	# 	AudioManager, AudioManagerSettings, DefaultBackend,
	# 	sound::static_sound::{StaticSoundData, StaticSoundSettings},
	# };
	# let mut manager = AudioManager::<DefaultBackend>::new(AudioManagerSettings::default())?;
	# let mut sound = manager.play(StaticSoundData::from_file("sound.ogg")?)?;
	sound.set_loop_region(2.0..4.0);
	# Result::<(), Box<dyn std::error::Error>>::Ok(())
	# }
	# #[cfg(not(feature = "symphonia"))]
	# fn main() {}
	```

	Set a sound that was previously looping to stop looping:

	```no_run
	# #[cfg(feature = "symphonia")]
	# fn main() -> Result<(), Box<dyn std::error::Error>> {
	# use reel_audio::{
	# 	AudioManager, AudioManagerSettings, DefaultBackend,
	# 	sound::static_sound::{StaticSoundData, StaticSoundSettings},
	# };
	# let mut manager = AudioManager::<DefaultBackend>::new(AudioManagerSettings::default())?;
	# let mut sound = manager.play(StaticSoundData::from_file("sound.ogg")?)?;
	sound.set_loop_region(None);
	# Result::<(), Box<dyn std::error::Error>>::Ok(())
	# }
	# #[cfg(not(feature = "symphonia"))]
	# fn main() {}
	```
	*/
	pub fn set_loop_region(&mut self, loop_region: impl IntoOptionalRegion) {
		self.command_writers
			.set_loop_region
			.write(loop_region.into_optional_region())
	}

	/// Fades out the sound to silence with the given tween and then
	/// pauses playback.
	pub fn pause(&mut self, tween: Tween) {
		self.command_writers.pause.write(tween)
	}

	/// Resumes playback and fades in the sound from silence
	/// with the given tween.
	pub fn resume(&mut self, tween: Tween) {
		self.resume_at(StartTime::Immediate, tween)
	}

	/// Resumes playback at the given start time and fades in
	/// the sound from silence with the given tween.
	pub fn resume_at(&mut self, start_time: StartTime, tween: Tween) {
		self.command_writers.resume.write((start_time, tween))
	}

	/// Fades out the sound to silence with the given tween and then
	/// stops playback.
	///
	/// Once the sound is stopped, it cannot be restarted.
	pub fn stop(&mut self, tween: Tween) {
		self.command_writers.stop.write(tween)
	}

	/// Sets the playback position to the specified time in seconds.
	pub fn seek_to(&mut self, position: f64) {
		if self.state() == PlaybackState::Stopped {
			return;
		}
		self.pending_seek = (self.pending_seek.0.wrapping_add(1), position);
		self.command_writers.seek_to.write(self.pending_seek)
	}

	/// Moves the playback position by the specified amount of time in seconds.
	pub fn seek_by(&mut self, amount: f64) {
		self.command_writers.seek_by.write(amount)
	}
}
