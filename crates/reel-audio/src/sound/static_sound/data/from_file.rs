use std::io::Cursor;

use symphonia::core::io::MediaSource;
use crate::sound::{
	FromFileError,
	streaming::{Decoder, symphonia::SymphoniaDecoder},
};

use super::StaticSoundData;

impl StaticSoundData {
	/// Loads an audio file into a [`StaticSoundData`].
	#[cfg(not(target_arch = "wasm32"))]
	pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self, FromFileError> {
		Self::from_media_source(std::fs::File::open(path)?)
	}

	/// Loads a cursor wrapping audio file data into a [`StaticSoundData`].
	pub fn from_cursor<T: AsRef<[u8]> + Send + Sync + 'static>(
		cursor: Cursor<T>,
	) -> Result<StaticSoundData, FromFileError> {
		Self::from_media_source(cursor)
	}

	/// Loads an audio file from a type that implements Symphonia's [`MediaSource`]
	/// trait.
	pub fn from_media_source(
		media_source: impl MediaSource + 'static,
	) -> Result<Self, FromFileError> {
		let mut decoder = SymphoniaDecoder::new(Box::new(media_source))?;
		let sample_rate = decoder.sample_rate();
		let mut frames = Vec::new();
		let mut packet = Vec::new();
		while decoder.decode_reserved_into(&mut packet, |_| Ok(()))? {
			frames.extend_from_slice(&packet);
		}
		Ok(Self {
			sample_rate,
			frames: frames.into(),
			settings: Default::default(),
			slice: None,
		})
	}
}
