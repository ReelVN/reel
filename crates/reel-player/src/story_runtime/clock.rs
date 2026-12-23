//! Convert between the host's monotonic clock and the current story's timeline.
use reel_core::clock::MonoTime;
use std::time::Duration;

pub(super) fn after(base_ns: u64, delay: Duration) -> u64 {
    base_ns.saturating_add(u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX))
}

pub(super) struct StoryClock {
    sampled_ns: u64,
    // An external wake can arrive while the last sample is still being
    // processed. Only taking the next sample consumes this request.
    sample_requested: bool,
    // These times describe the same instant. Pauses move only the host origin.
    host_origin_ns: u64,
    story_origin_ns: u64,
    pause: Pause,
}

#[derive(Clone, Copy)]
enum Pause {
    Running,
    // Input can release a capture without supplying the current host time.
    InterruptedCapture(u64),
    Suspended(u64),
}

impl StoryClock {
    pub(super) fn new() -> Self {
        Self {
            sampled_ns: 0,
            sample_requested: true,
            host_origin_ns: 0,
            story_origin_ns: 0,
            pause: Pause::Running,
        }
    }

    pub(super) fn rebase(&mut self, host_ns: u64, story_ns: u64) {
        self.sampled_ns = story_ns;
        self.request_sample();
        self.host_origin_ns = host_ns;
        self.story_origin_ns = story_ns;
        self.pause = if self.suspended() {
            Pause::Suspended(host_ns)
        } else {
            Pause::Running
        };
    }

    pub(super) fn at(&self, host_ns: u64) -> u64 {
        let host_ns = match self.pause {
            Pause::Running => host_ns,
            Pause::InterruptedCapture(start) | Pause::Suspended(start) => start,
        };
        self.sampled_ns.max(
            host_ns
                .saturating_add(self.story_origin_ns)
                .saturating_sub(self.host_origin_ns),
        )
    }

    pub(super) fn request_sample(&mut self) {
        self.sample_requested = true;
    }

    pub(super) fn sample_requested(&self) -> bool {
        self.sample_requested
    }

    pub(super) fn sample(&mut self, host_ns: u64) -> u64 {
        self.sampled_ns = self.at(host_ns);
        self.sample_requested = false;
        self.sampled_ns
    }

    pub(super) fn sampled_ns(&self) -> u64 {
        self.sampled_ns
    }

    pub(super) fn due(&self, host_ns: u64, delay: Duration) -> bool {
        self.at(host_ns) >= after(self.sampled_ns, delay)
    }

    pub(super) fn deadline(&self, delay: Duration) -> MonoTime {
        let sample = self
            .sampled_ns
            .saturating_add(self.host_origin_ns)
            .saturating_sub(self.story_origin_ns);
        MonoTime(after(sample, delay))
    }

    pub(super) fn suspended(&self) -> bool {
        matches!(self.pause, Pause::Suspended(_))
    }

    pub(super) fn suspend(&mut self, host_ns: u64) {
        // Suspension can continue a capture without a tick between the two.
        let start = match self.pause {
            Pause::Running => host_ns,
            Pause::InterruptedCapture(start) | Pause::Suspended(start) => start,
        };
        self.pause = Pause::Suspended(start);
    }

    pub(super) fn resume(&mut self, host_ns: u64) {
        self.request_sample();
        if let Pause::Suspended(start) = self.pause {
            self.account_pause(start, host_ns);
            self.pause = Pause::Running;
        }
    }

    pub(super) fn interrupt_capture(&mut self, start_ns: u64) {
        debug_assert!(matches!(self.pause, Pause::Running));
        self.pause = Pause::InterruptedCapture(start_ns);
    }

    pub(super) fn finish_interrupted_capture(&mut self, host_ns: u64) {
        if let Pause::InterruptedCapture(start) = self.pause {
            self.account_pause(start, host_ns);
            self.pause = Pause::Running;
            self.request_sample();
        }
    }

    pub(super) fn account_pause(&mut self, start_ns: u64, end_ns: u64) {
        self.host_origin_ns = self
            .host_origin_ns
            .saturating_add(end_ns.saturating_sub(start_ns));
    }
}
