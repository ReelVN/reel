//! Context shared by sounds and effects during one mixer block.

/// The context passed when processing audio.
pub struct Info;

/// Builds the context used by sound and effect tests.
#[derive(Default)]
pub struct MockInfoBuilder;

impl MockInfoBuilder {
	/// Creates a test audio context builder.
	#[must_use]
	pub fn new() -> Self {
		Self
	}

	/// Returns the audio context.
	#[must_use]
	pub fn build(self) -> Info {
		Info
	}
}
