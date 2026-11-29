//! Native feedback sampling. Pixels and GPU leases belong to the renderer.
use reel_ui::frame::FrameFeedback;
use reel_ui::kurbo::Rect;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct FeedbackClock {
    lifetime: Option<Arc<()>>,
    generation: u64,
    tick: u64,
    phase: u64,
    paused: bool,
    skip_elapsed: bool,
    bounds: Option<Rect>,
}

impl FeedbackClock {
    pub(super) fn configure(&mut self, alpha: f32, paused: bool) {
        let enabled = alpha > 0.;
        if !enabled {
            self.lifetime = None;
            self.bounds = None;
            self.phase = 0;
            self.tick = 0;
        } else if self.lifetime.is_none() {
            self.restart();
        }
        if self.paused != paused {
            self.paused = paused;
            self.skip_elapsed = true;
        }
    }

    fn restart(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.lifetime = Some(Arc::new(()));
        self.phase = 0;
        self.tick = 0;
        self.skip_elapsed = true;
    }

    pub(super) fn running(&self) -> bool {
        self.lifetime.is_some() && !self.paused
    }

    /// Coalesce elapsed samples into one new tick; never replay absent pictures.
    pub(super) fn advance(&mut self, elapsed_ns: u64) -> bool {
        if !self.running() {
            return false;
        }
        if self.skip_elapsed {
            self.skip_elapsed = false;
            return false;
        }
        let elapsed = u128::from(self.phase) + u128::from(elapsed_ns) * 60;
        let ticks = (elapsed / 1_000_000_000) as u64;
        self.phase = (elapsed % 1_000_000_000) as u64;
        self.tick = self.tick.wrapping_add(ticks);
        ticks != 0
    }

    pub(super) fn sample(&mut self, alpha: f32, bounds: Rect) -> Option<FrameFeedback> {
        self.lifetime.as_ref()?;
        if self.bounds.is_some_and(|old| old != bounds) {
            self.restart();
        }
        self.bounds = Some(bounds);
        Some(FrameFeedback {
            lifetime: Arc::downgrade(self.lifetime.as_ref().unwrap()),
            generation: self.generation,
            tick: self.tick,
            alpha,
            bounds,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_clock_coalesces_at_sixty_hz_and_freezes_while_paused() {
        let mut clock = FeedbackClock::default();
        clock.configure(1., false);
        assert!(!clock.advance(0));
        assert!(!clock.advance(8_000_000));
        assert!(clock.advance(9_000_000));
        assert_eq!(clock.tick, 1);
        assert!(!clock.advance(0));
        clock.configure(1., true);
        assert!(!clock.advance(10_000_000_000));
        assert_eq!(clock.tick, 1);
        clock.configure(1., false);
        assert!(!clock.advance(10_000_000_000));
        assert!(clock.advance(50_000_000));
        assert_eq!(clock.tick, 4);
    }

    #[test]
    fn feedback_disable_and_resize_release_weak_ownership_without_frame_chains() {
        let mut clock = FeedbackClock::default();
        let bounds = Rect::new(0., 0., 1920., 1080.);
        clock.configure(1., false);
        let first = clock.sample(0.75, bounds).unwrap();
        assert!(first.is_live());
        clock.sample(0.75, Rect::new(0., 0., 960., 540.));
        assert!(!first.is_live());
        let second = clock.sample(1., bounds).unwrap();
        assert_ne!(first.generation, second.generation);
        clock.configure(1e-50_f64 as f32, false);
        assert!(!second.is_live());
        assert!(clock.sample(0., bounds).is_none());
    }
}
