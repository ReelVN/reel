mod block;
#[cfg(test)]
mod test;
pub(crate) use block::Amplitude;

use std::time::Duration;

use crate::{
	StartTime, Tween, Tweenable, Value,
	command::{CommandReader, ValueChangeCommand},
	info::Info,
};

/// A mixer parameter with a start delay and an interpolated transition.
#[derive(Clone)]
pub struct Parameter<T: Tweenable = f64> {
	state: State<T>,
	raw_value: T,
	previous_raw_value: T,
}

impl<T: Tweenable> Parameter<T> {
	/// Creates a parameter with a fixed initial value.
	#[must_use]
	pub fn new(Value::Fixed(value): Value<T>) -> Self {
		Self {
			state: State::Idle,
			raw_value: value,
			previous_raw_value: value,
		}
	}

	/// Returns the current actual value of the parameter.
	#[must_use]
	pub fn value(&self) -> T {
		self.raw_value
	}

	/// Fixed target and remaining tween time, for transport snapshot publication.
	pub(crate) fn fixed_transition(&self) -> Option<(T, Duration)> {
		match self.state {
			State::Tweening {
				target: Value::Fixed(target),
				time,
				tween,
				..
			} => Some((
				target,
				// Rounding elapsed seconds to nanoseconds must not publish a
				// finished snapshot while the f64 tween is still in progress.
				tween
					.duration
					.saturating_sub(Duration::from_secs_f64(time))
					.max(Duration::from_nanos(1)),
			)),
			_ => None,
		}
	}

	/// Returns the previous actual value of the parameter.
	#[must_use]
	pub fn previous_value(&self) -> T {
		self.previous_raw_value
	}

	/// Returns the interpolated value between the previous and current
	/// actual value of the parameter.
	#[must_use]
	pub fn interpolated_value(&self, amount: f64) -> T {
		T::interpolate(self.previous_raw_value, self.raw_value, amount)
	}

	/// Starts a transition from the current value to the target value.
	pub fn set(&mut self, target: Value<T>, tween: Tween) {
		self.state = State::Tweening {
			start: self.value(),
			target,
			time: 0.0,
			tween,
		};
	}

	/// Reads a [`ValueChangeCommand`] from a [`CommandReader`], and if there is one,
	/// sets the parameter with the value and tween.
	pub fn read_command(&mut self, command_reader: &mut CommandReader<ValueChangeCommand<T>>)
	where
		T: Send,
	{
		if let Some(ValueChangeCommand { target, tween }) = command_reader.read() {
			self.set(target, tween);
		}
	}

	/// Updates the parameter and returns whether its transition just finished.
	pub fn update(&mut self, dt: f64, _info: &Info) -> bool {
		self.previous_raw_value = self.raw_value;
		let State::Tweening {
			start,
			target: Value::Fixed(target),
			time,
			tween,
		} = &mut self.state
		else {
			return false;
		};
		if let StartTime::Delayed(remaining) = &mut tween.start_time
			&& !remaining.is_zero()
		{
			*remaining = remaining.saturating_sub(Duration::from_secs_f64(dt));
			return false;
		}
		*time += dt;
		if *time >= tween.duration.as_secs_f64() {
			self.raw_value = *target;
			self.state = State::Idle;
			true
		} else {
			self.raw_value = T::interpolate(*start, *target, tween.value(*time));
			false
		}
	}
}

#[derive(Clone)]
enum State<T: Tweenable> {
	Idle,
	Tweening {
		start: T,
		target: Value<T>,
		time: f64,
		tween: Tween,
	},
}
