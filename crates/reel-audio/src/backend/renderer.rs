use std::sync::{
	Arc,
	atomic::{AtomicU32, Ordering},
};

use crate::Frame;

use super::resources::mixer::Mixer;

#[derive(Debug)]
pub(crate) struct RendererShared {
	pub(crate) sample_rate: AtomicU32,
}

impl RendererShared {
	#[must_use]
	pub fn new(sample_rate: u32) -> Self {
		Self {
			sample_rate: AtomicU32::new(sample_rate),
		}
	}
}

/// Produces [`Frame`]s of audio data to be consumed by a
/// low-level audio API.
///
/// You will probably not need to interact with [`Renderer`]s
/// directly unless you're writing a [`Backend`](super::Backend).
pub struct Renderer {
	dt: f64,
	shared: Arc<RendererShared>,
	mixer: Mixer,
	temp_buffer: Vec<Frame>,
}

impl Renderer {
	#[must_use]
	pub(crate) fn new(
		shared: Arc<RendererShared>,
		internal_buffer_size: usize,
		mixer: Mixer,
	) -> Self {
		Self {
			dt: 1.0 / shared.sample_rate.load(Ordering::SeqCst) as f64,
			shared,
			mixer,
			temp_buffer: vec![Frame::ZERO; internal_buffer_size],
		}
	}

	/// Called by the backend when the sample rate of the
	/// audio output changes.
	pub fn on_change_sample_rate(&mut self, sample_rate: u32) {
		self.dt = 1.0 / sample_rate as f64;
		self.shared.sample_rate.store(sample_rate, Ordering::SeqCst);
		self.mixer.on_change_sample_rate(sample_rate);
	}

	/// Called by the backend when it's time to process
	/// a new batch of samples.
	pub fn on_start_processing(&mut self) {
		self.mixer.on_start_processing();
	}

	/// Mix complete interleaved frames. A partial final frame is silenced
	/// without advancing playback. Zero channels or zero mixer capacity
	/// produce silence.
	pub fn process(&mut self, out: &mut [f32], num_channels: u16) {
		let channels = usize::from(num_channels);
		if channels == 0 || self.temp_buffer.is_empty() {
			out.fill(0.0);
			return;
		}
		let complete = out.len() - out.len() % channels;
		let (frames, remainder) = out.split_at_mut(complete);
		remainder.fill(0.0);
		for chunk in frames.chunks_mut(self.temp_buffer.len().saturating_mul(channels)) {
			self.process_chunk(chunk, channels);
		}
	}

	fn process_chunk(&mut self, chunk: &mut [f32], num_channels: usize) {
		let num_frames = chunk.len() / num_channels;

		self.mixer
			.process(&mut self.temp_buffer[..num_frames], self.dt);

		// convert from frames to requested number of channels
		for (i, channels) in chunk.chunks_exact_mut(num_channels).enumerate() {
			let mut frame = self.temp_buffer[i];
			frame.left = frame.left.clamp(-1.0, 1.0);
			frame.right = frame.right.clamp(-1.0, 1.0);
			if num_channels == 1 {
				channels[0] = (frame.left + frame.right) / 2.0;
			} else {
				channels[0] = frame.left;
				channels[1] = frame.right;
				channels[2..].fill(0.0);
			}
		}
		self.temp_buffer[..num_frames].fill(Frame::ZERO);
	}
}
