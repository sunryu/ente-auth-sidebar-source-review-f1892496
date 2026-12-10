use std::time::{Duration, Instant};

use crate::preferences::Behavior;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Hover,
    Manual,
    AutoHide,
}

#[derive(Clone, Copy, Debug)]
struct Motion {
    start: Instant,
    duration: Duration,
    from: f64,
    to: f64,
}

impl Motion {
    fn progress(self, now: Instant) -> f64 {
        let t = (now.saturating_duration_since(self.start).as_secs_f64()
            / self.duration.as_secs_f64())
        .min(1.0);
        self.from + (self.to - self.from) * (t * t * (3.0 - 2.0 * t))
    }

    fn done(self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= self.duration
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Hidden,
    Showing(Motion),
    Visible,
    Pinned,
    Hiding(Motion, Request),
}

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub visible: bool,
    pub moving: bool,
    pub fraction: f64,
}

pub struct Sidebar {
    phase: Phase,
    behavior: Behavior,
    entered: bool,
    left_at: Option<Instant>,
}

impl Sidebar {
    pub fn new(visible: bool, behavior: Behavior) -> Self {
        let mut sidebar = Self {
            phase: Phase::Hidden,
            behavior,
            entered: false,
            left_at: None,
        };
        sidebar.settle(visible);
        sidebar
    }

    pub fn target_visible(&self) -> bool {
        matches!(
            self.phase,
            Phase::Showing(_) | Phase::Visible | Phase::Pinned
        )
    }

    fn motion(&self) -> Option<Motion> {
        match self.phase {
            Phase::Showing(motion) | Phase::Hiding(motion, _) => Some(motion),
            _ => None,
        }
    }

    pub fn frame(&self, now: Instant) -> Frame {
        let motion = self.motion();
        Frame {
            visible: !matches!(self.phase, Phase::Hidden),
            moving: motion.is_some(),
            fraction: motion.map_or(if self.target_visible() { 1.0 } else { 0.0 }, |slide| {
                slide.progress(now)
            }),
        }
    }

    pub fn advance(&mut self, now: Instant) {
        if self.motion().is_some_and(|motion| motion.done(now)) {
            self.settle(self.target_visible());
        }
    }

    fn settle(&mut self, visible: bool) {
        self.phase = match (visible, self.behavior.pinned) {
            (false, _) => Phase::Hidden,
            (true, true) => Phase::Pinned,
            (true, false) => Phase::Visible,
        };
    }

    pub fn request(&mut self, visible: bool, reason: Request, now: Instant) {
        self.advance(now);
        if visible == self.target_visible() {
            if let Phase::Hiding(motion, Request::AutoHide) = self.phase
                && reason == Request::Manual
            {
                self.phase = Phase::Hiding(motion, Request::Manual);
            }
            return;
        }
        let from = self.frame(now).fraction;
        self.entered = visible && reason == Request::Hover;
        self.left_at = None;
        self.slide(from, visible, reason, now);
    }

    fn slide(&mut self, from: f64, visible: bool, reason: Request, now: Instant) {
        let to = if visible { 1.0 } else { 0.0 };
        if !self.behavior.animated || (to - from).abs() < 0.001 {
            self.settle(visible);
            return;
        }
        let duration = Duration::from_millis(
            (f64::from(self.behavior.animation_duration) * (to - from).abs())
                .round()
                .max(1.0) as u64,
        );
        let motion = Motion {
            start: now,
            duration,
            from,
            to,
        };
        self.phase = if visible {
            Phase::Showing(motion)
        } else {
            Phase::Hiding(motion, reason)
        };
    }

    pub fn finish_motion(&mut self) {
        self.settle(self.target_visible());
    }

    pub fn placed(&mut self) {
        self.entered = false;
        self.left_at = None;
    }

    pub fn configure(&mut self, next: Behavior, now: Instant) {
        if self.behavior == next {
            return;
        }
        self.advance(now);
        let old = std::mem::replace(&mut self.behavior, next);
        if old.pinned != next.pinned
            || old.auto_hide != next.auto_hide
            || old.leave_delay != next.leave_delay
        {
            self.left_at = None;
        }
        match self.phase {
            Phase::Visible | Phase::Pinned => self.settle(true),
            Phase::Hiding(_, Request::AutoHide) if next.pinned || !next.auto_hide => {
                self.request(true, Request::Hover, now)
            }
            Phase::Showing(motion) if old.animation_duration != next.animation_duration => {
                self.slide(motion.progress(now), true, Request::Manual, now);
            }
            Phase::Hiding(motion, reason) if old.animation_duration != next.animation_duration => {
                self.slide(motion.progress(now), false, reason, now);
            }
            _ => (),
        }
        if !next.animated {
            self.finish_motion();
        }
    }

    pub fn check_pointer(&self) -> bool {
        self.behavior.auto_hide
            && !self.behavior.pinned
            && matches!(
                self.phase,
                Phase::Visible | Phase::Hiding(_, Request::AutoHide)
            )
    }

    pub fn pointer(&mut self, inside: bool, busy: bool, now: Instant) {
        if matches!(self.phase, Phase::Hiding(_, Request::AutoHide)) && (inside || busy) {
            self.request(true, Request::Hover, now);
            return;
        }
        if !self.check_pointer() || !matches!(self.phase, Phase::Visible) {
            return;
        }
        if inside || busy {
            self.entered |= inside;
            self.left_at = None;
        } else if self.entered {
            let left = *self.left_at.get_or_insert(now);
            if now.saturating_duration_since(left)
                >= Duration::from_millis(self.behavior.leave_delay.into())
            {
                self.request(false, Request::AutoHide, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(visible: bool, animated: bool) -> Sidebar {
        Sidebar::new(
            visible,
            Behavior {
                animated,
                ..Behavior::default()
            },
        )
    }

    fn pin(sidebar: &mut Sidebar, pinned: bool, now: Instant) {
        sidebar.configure(
            Behavior {
                pinned,
                ..sidebar.behavior
            },
            now,
        );
    }

    #[test]
    fn reversing_mid_slide_preserves_the_current_position() {
        let start = Instant::now();
        let split = start + Duration::from_millis(72);
        let mut sidebar = new(false, true);
        sidebar.request(true, Request::Hover, start);
        let distance = sidebar.frame(split).fraction;
        assert!(distance > 0.0 && distance < 1.0);
        sidebar.request(false, Request::Manual, split);
        assert_eq!(sidebar.frame(split).fraction, distance);
        sidebar.advance(split + Duration::from_millis(200));
        assert!(!sidebar.frame(split + Duration::from_millis(200)).visible);
    }

    #[test]
    fn active_input_restarts_the_leave_delay_and_pin_keeps_the_window_open() {
        let start = Instant::now();
        let mut sidebar = new(true, false);
        sidebar.pointer(true, false, start);
        sidebar.pointer(false, false, start);
        sidebar.pointer(false, true, start + Duration::from_secs(1));
        sidebar.pointer(false, false, start + Duration::from_secs(2));
        pin(&mut sidebar, true, start + Duration::from_secs(2));
        sidebar.pointer(false, false, start + Duration::from_secs(3));
        assert!(sidebar.target_visible());
        pin(&mut sidebar, false, start + Duration::from_secs(3));
        sidebar.pointer(false, false, start + Duration::from_secs(3));
        sidebar.pointer(false, false, start + Duration::from_millis(3499));
        assert!(sidebar.target_visible());
        sidebar.pointer(false, false, start + Duration::from_millis(3500));
        assert!(!sidebar.target_visible());
    }

    #[test]
    fn pointer_can_reverse_only_an_automatic_close() {
        let now = Instant::now();
        for reason in [Request::AutoHide, Request::Manual] {
            let mut sidebar = new(true, true);
            sidebar.request(false, reason, now);
            sidebar.pointer(true, false, now + Duration::from_millis(55));
            assert_eq!(sidebar.target_visible(), reason == Request::AutoHide);
        }
    }

    #[test]
    fn manual_open_waits_for_a_visit_and_a_return_cancels_the_leave_delay() {
        let start = Instant::now();
        let mut sidebar = new(false, false);
        sidebar.request(true, Request::Manual, start);
        sidebar.pointer(false, false, start);
        sidebar.pointer(false, false, start + Duration::from_secs(1));
        assert!(sidebar.target_visible());

        sidebar.pointer(true, false, start + Duration::from_millis(1100));
        sidebar.pointer(false, false, start + Duration::from_millis(1200));
        sidebar.pointer(true, false, start + Duration::from_millis(1699));
        sidebar.pointer(false, false, start + Duration::from_millis(1701));
        sidebar.pointer(false, false, start + Duration::from_millis(2200));
        assert!(sidebar.target_visible());
        sidebar.pointer(false, false, start + Duration::from_millis(2201));
        assert!(!sidebar.target_visible());
    }

    #[test]
    fn pinning_a_hidden_sidebar_leaves_it_hidden() {
        let start = Instant::now();
        let mut sidebar = new(false, true);
        pin(&mut sidebar, true, start);
        assert!(sidebar.behavior.pinned);
        assert!(!sidebar.frame(start).visible);
        sidebar.request(true, Request::Hover, start);
        sidebar.configure(
            Behavior {
                animated: false,
                ..sidebar.behavior
            },
            start,
        );
        assert!(matches!(sidebar.phase, Phase::Pinned));
        assert_eq!(sidebar.frame(start).fraction, 1.0);
    }

    #[test]
    fn live_timing_changes_use_the_new_delay_and_preserve_the_slide_position() {
        let start = Instant::now();
        let mut sidebar = new(true, true);
        sidebar.configure(
            Behavior {
                leave_delay: 800,
                ..Behavior::default()
            },
            start,
        );
        sidebar.pointer(true, false, start);
        sidebar.pointer(false, false, start);
        sidebar.pointer(false, false, start + Duration::from_millis(799));
        assert!(sidebar.target_visible());
        sidebar.pointer(false, false, start + Duration::from_millis(800));
        assert!(!sidebar.target_visible());
        let halfway = start + Duration::from_millis(900);
        let fraction = sidebar.frame(halfway).fraction;
        sidebar.configure(
            Behavior {
                animation_duration: 600,
                ..sidebar.behavior
            },
            halfway,
        );
        assert_eq!(sidebar.frame(halfway).fraction, fraction);
        sidebar.advance(halfway + Duration::from_millis(299));
        assert!(sidebar.frame(halfway + Duration::from_millis(299)).visible);
        sidebar.advance(halfway + Duration::from_millis(300));
        assert!(!sidebar.frame(halfway + Duration::from_millis(300)).visible);
    }
}
