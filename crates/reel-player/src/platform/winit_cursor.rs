//! One desktop client cursor. Explicit visibility and the UI cursor signal
//! both gate the idle timer. A hidden cursor never suppresses pointer input.
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use winit::{event::WindowEvent, window::Window};

#[derive(Clone, Copy)]
struct State {
    focused: bool,
    inside: bool,
    ui_visible: bool,
    visible: bool,
    delay: Duration,
    deadline: Option<Instant>,
    applied: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            focused: true,
            inside: false,
            ui_visible: true,
            visible: true,
            delay: Duration::ZERO,
            deadline: None,
            applied: true,
        }
    }
}

impl State {
    fn restart(&mut self, now: Instant) {
        self.deadline = if self.inside && self.focused && self.visible && !self.delay.is_zero() {
            now.checked_add(self.delay)
        } else {
            None
        };
    }

    fn update(&mut self, now: Instant) -> Option<bool> {
        let show = !self.focused
            || !self.inside
            || (self.visible && self.ui_visible && self.deadline.is_none_or(|t| now < t));
        if self.applied == show {
            return None;
        }
        self.applied = show;
        Some(show)
    }

    fn wake(&self, now: Instant) -> Option<Instant> {
        self.deadline.filter(|t| *t > now && self.applied)
    }
}

#[derive(Clone, Default)]
pub(super) struct Cursor(Rc<Cell<State>>);

impl Cursor {
    fn apply(&self, window: &Window, mut state: State, now: Instant) {
        let change = state.update(now);
        self.0.set(state);
        if let Some(show) = change {
            window.set_cursor_visible(show);
        }
    }

    pub(super) fn policy(&self) -> (bool, f64) {
        let state = self.0.get();
        (state.visible, state.delay.as_secs_f64())
    }

    pub(super) fn configure(&self, window: &Window, visible: Option<bool>, seconds: Option<f64>) {
        let mut state = self.0.get();
        if let Some(visible) = visible {
            state.visible = visible;
        }
        if let Some(seconds) = seconds {
            state.delay = Duration::from_secs_f64(seconds);
        }
        let now = Instant::now();
        state.restart(now);
        self.apply(window, state, now);
    }

    pub(super) fn ui_visible(&self, window: &Window, visible: bool) {
        let mut state = self.0.get();
        state.ui_visible = visible;
        self.apply(window, state, Instant::now());
    }

    pub(super) fn event(&self, window: &Window, event: &WindowEvent) {
        let mut state = self.0.get();
        match event {
            WindowEvent::Focused(focused) => state.focused = *focused,
            WindowEvent::CursorLeft { .. } => state.inside = false,
            WindowEvent::CursorEntered { .. }
            | WindowEvent::CursorMoved { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. } => state.inside = true,
            _ => return,
        }
        let now = Instant::now();
        state.restart(now);
        self.apply(window, state, now);
    }

    pub(super) fn poll(&self, window: &Window) -> Option<Instant> {
        let state = self.0.get();
        state.deadline?;
        let now = Instant::now();
        self.apply(window, state, now);
        self.0.get().wake(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_deadline_wakes_once_and_input_restarts_it() {
        let now = Instant::now();
        let second = Duration::from_secs(1);
        let mut s = State {
            inside: true,
            delay: 5 * second,
            ..Default::default()
        };
        s.restart(now);
        assert_eq!(s.wake(now), Some(now + 5 * second));
        s.restart(now + 4 * second);
        assert_eq!(s.update(now + 5 * second), None);
        assert_eq!(s.update(now + 9 * second), Some(false));
        assert_eq!(s.wake(now + 9 * second), None);
        assert_eq!(s.update(now + 10 * second), None);
        s.restart(now + 10 * second);
        assert_eq!(s.update(now + 10 * second), Some(true));
        s.delay = Duration::ZERO;
        s.restart(now + 11 * second);
        assert_eq!(s.wake(now + 11 * second), None);
        assert_eq!(s.update(now + 60 * second), None);
    }

    #[test]
    fn focus_and_boundary_release_but_do_not_forget_cursor_policy() {
        let now = Instant::now();
        let mut s = State {
            inside: true,
            visible: false,
            ..Default::default()
        };
        assert_eq!(s.update(now), Some(false));
        s.restart(now);
        assert_eq!(s.update(now), None);
        s.focused = false;
        assert_eq!(s.update(now), Some(true));
        s.focused = true;
        assert_eq!(s.update(now), Some(false));
        s.inside = false;
        assert_eq!(s.update(now), Some(true));
        s.inside = true;
        s.ui_visible = false;
        s.visible = true;
        assert_eq!(s.update(now), Some(false));
        s.ui_visible = true;
        assert_eq!(s.update(now), Some(true));
    }
}
