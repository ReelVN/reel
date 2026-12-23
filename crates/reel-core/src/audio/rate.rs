use std::time::Duration;

/// Source seconds per output second for audio and video, including soundtracks.
/// Bounds limit the source-frame work that one output sample can request.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(into = "f64", try_from = "f64")]
pub struct ContentRate(f64);

impl ContentRate {
    /// Minimum supported speed.
    pub const MIN: f64 = 0.25;
    /// Maximum supported speed.
    pub const MAX: f64 = 4.0;
}

impl From<ContentRate> for f64 {
    fn from(rate: ContentRate) -> Self {
        rate.0
    }
}

impl Default for ContentRate {
    fn default() -> Self {
        Self(1.)
    }
}

impl TryFrom<f64> for ContentRate {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err("playback rate must be finite and between 0.25 and 4")
        }
    }
}

/// Source-content speed and a linear transition measured in active playback time.
/// Pitch changes with speed.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioRate {
    /// Current source seconds consumed per output second.
    pub value: f64,
    /// Destination of the current linear transition.
    pub target: f64,
    /// Active playback time left in the transition.
    pub remaining: Duration,
}
impl AudioRate {
    /// Describe a constant rate. Validate author or restored input at admission.
    pub const fn constant(value: f64) -> Self {
        Self {
            value,
            target: value,
            remaining: Duration::ZERO,
        }
    }

    /// Whether both rates and the terminal transition state are valid.
    pub fn is_valid(self) -> bool {
        ContentRate::try_from(self.value).is_ok()
            && ContentRate::try_from(self.target).is_ok()
            && (!self.remaining.is_zero() || self.value == self.target)
    }

    /// Replace the transition, preserving the current value for a timed change.
    pub fn change(self, target: f64, duration: Duration) -> Self {
        Self {
            value: if duration.is_zero() {
                target
            } else {
                self.value
            },
            target,
            remaining: duration,
        }
    }
}
impl Default for AudioRate {
    fn default() -> Self {
        Self::constant(1.)
    }
}
