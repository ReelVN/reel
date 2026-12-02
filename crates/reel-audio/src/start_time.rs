use std::time::Duration;

/// Describes when an action should occur.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum StartTime {
	/// The action should occur immediately.
	#[default]
	Immediate,
	/// The action should occur after the given delay.
	Delayed(Duration),
}

impl StartTime {
	pub(crate) fn update(&mut self, dt: f64) {
		if let Self::Delayed(remaining) = self {
			*remaining = remaining.saturating_sub(Duration::from_secs_f64(dt));
			if remaining.is_zero() {
				*self = Self::Immediate;
			}
		}
	}
}

impl From<Duration> for StartTime {
	fn from(value: Duration) -> Self {
		Self::Delayed(value)
	}
}
