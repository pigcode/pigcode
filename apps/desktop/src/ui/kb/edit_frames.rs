//! Protect interactive editing from long scheduling stalls on a saturated
//! Mac. With display-linked input the window already paces itself. Only a
//! sustained run of independently rebuilt, faster-than-display frames may
//! need to give time back to the scheduler between commits.
use std::cell::Cell;
use std::time::{Duration, Instant};
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, System};

// 180 Hz leaves ordinary keyboard repeat and display-synchronised editing
// alone. Always account for time already spent since the last update.
const FRAME_INTERVAL: Duration = Duration::from_micros(1_000_000 / 180);
const MAX_PAUSE: Duration = Duration::from_millis(4);
const SATURATED: f32 = 92.;

#[derive(Default)]
pub(super) struct EditFrames {
    monitor: Option<Box<System>>,
    sampled: Option<Instant>,
    saturated: bool,
    built: Cell<bool>,
    drawn: Cell<Option<Instant>>,
    last: Option<Instant>,
    burst: u8,
}

impl super::state::KbWorkspaceState {
    /// A window can run several input/layout passes before one Metal draw.
    /// The last completed draw identifies a single refresh opportunity.
    pub(crate) fn note_frame_drawn(&self) {
        self.edit_frames.drawn.set(Some(Instant::now()));
    }
}

impl EditFrames {
    // Establish a baseline only when the workspace is visible.
    // sysinfo computes CPU usage from two readings. It needs no polling
    // loop, per-process data or background task.
    pub(super) fn prime(&mut self) {
        self.last = None;
        self.burst = 0;
        self.saturated = false;
        if self.monitor.is_none() {
            self.monitor = System::new().ok().map(Box::new);
        }
        if let Some(system) = &mut self.monitor {
            system.refresh_cpu_usage();
            self.sampled = Some(Instant::now());
        }
    }

    pub(super) fn built(&self) {
        self.built.set(true);
    }

    pub(super) fn pace_burst(&mut self, queued: Option<Instant>) {
        let now = Instant::now();
        let Some(delay) = self.budget(now) else {
            return;
        };
        // Charge time already spent in the input queue toward the same
        // budget. The event loop must not make a late input wait twice.
        let remaining = delay.saturating_sub(queued.unwrap_or(now).min(now).elapsed());
        if !remaining.is_zero() {
            // Only hand back the remaining part of an oversubscribed frame
            // slot. This is on the measured path, with every edit, search
            // highlight and rendered frame still accounted for.
            std::thread::sleep(remaining);
            self.last = Some(Instant::now());
        }
    }

    fn budget(&mut self, now: Instant) -> Option<Duration> {
        let delay = self.interval(now)?;
        if let Some(system) = &mut self.monitor
            && self
                .sampled
                .is_some_and(|t| now.duration_since(t) >= MINIMUM_CPU_UPDATE_INTERVAL)
        {
            system.refresh_cpu_usage();
            self.sampled = Some(now);
            self.saturated = system.global_cpu_usage() >= SATURATED;
        }
        self.saturated.then_some(delay)
    }

    fn interval(&mut self, now: Instant) -> Option<Duration> {
        // Rune may commit multiple characters from one OS event. No pause
        // between those characters, even with the machine at capacity.
        if !self.built.take() {
            return None;
        }
        // When the host supplies a draw clock, intermediate views are
        // part of that same frame. Without a display clock the editor is
        // driven by independent commits and can use the local clock.
        let frame = self.drawn.get().unwrap_or(now);
        if self.last.is_some_and(|t| frame <= t) {
            return None;
        }
        let gap = frame.saturating_duration_since(self.last.replace(frame)?);
        if gap >= Duration::from_millis(12) {
            self.burst = 0;
            return None;
        }
        self.burst = self.burst.saturating_add(1);
        if self.burst < 3 || gap >= FRAME_INTERVAL {
            return None;
        }
        let remaining = FRAME_INTERVAL.saturating_sub(gap + now.saturating_duration_since(frame));
        (!remaining.is_zero()).then_some(remaining.min(MAX_PAUSE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_a_note_directly_primes_once_without_needing_sidebar_navigation() {
        use crate::{state::DesktopState, ui::view};
        use rune::{Env, Runtime};
        let mut state = DesktopState::default();
        state.load_kb_workspace_scene_fixture(false);
        assert!(state.kb.edit_frames.sampled.is_none());
        let mut rt = Runtime::new(state, view, (1280., 800.), Env::new(false, 1.));
        rt.frame(0.);
        let first = rt.state.kb.edit_frames.sampled;
        assert!(first.is_some());
        rt.update(|s, _| s.kb.inspector.open = true);
        rt.frame(0.);
        assert_eq!(rt.state.kb.edit_frames.sampled, first);
    }

    #[test]
    fn normal_typing_and_already_paced_input_take_no_budget() {
        let mut frames = EditFrames::default();
        let mut now = Instant::now();
        for us in [100000, 33333, 16666, 8333, 6944, 5556] {
            for _ in 0..120 {
                now += Duration::from_micros(us);
                frames.built();
                assert_eq!(frames.interval(now), None);
            }
        }
    }

    #[test]
    fn fast_frames_alone_do_not_trigger_pacing_and_the_first_key_never_waits() {
        let mut frames = EditFrames::default();
        let mut now = Instant::now();
        for _ in 0..240 {
            now += Duration::from_millis(1);
            frames.built();
            assert_eq!(frames.budget(now), None);
        }
        frames.saturated = true;
        frames.built();
        now += Duration::from_millis(1);
        assert_eq!(frames.budget(now), Some(MAX_PAUSE));
        frames.built();
        now += Duration::from_millis(20);
        assert_eq!(frames.budget(now), None);
    }

    #[test]
    fn multiple_view_builds_per_draw_do_not_add_up_to_a_frame_delay() {
        let mut frames = EditFrames {
            saturated: true,
            ..Default::default()
        };
        let mut now = Instant::now();
        for _ in 0..32 {
            frames.drawn.set(Some(now));
            for i in 0..10 {
                frames.built();
                assert_eq!(frames.budget(now + Duration::from_micros(i * 800)), None);
            }
            now += Duration::from_micros(16667);
        }

        for idx in 0..12 {
            frames.drawn.set(Some(now));
            for i in 0..5 {
                frames.built();
                let delay = frames.budget(now + Duration::from_micros(i * 200));
                assert_eq!(delay.is_some(), idx >= 3 && i == 0);
            }
            now += Duration::from_millis(2);
        }
    }
    #[test]
    fn at_most_one_slot_for_a_whole_batch_and_only_after_a_burst() {
        let mut frames = EditFrames::default();
        let mut now = Instant::now();
        for n in 0..10 {
            now += Duration::from_millis(1);
            frames.built();
            assert_eq!(frames.interval(now), (n >= 3).then_some(MAX_PAUSE));
            for _ in 0..32 {
                assert_eq!(frames.interval(now), None);
            }
        }
        now += FRAME_INTERVAL - Duration::from_millis(1);
        frames.built();
        assert_eq!(frames.interval(now), Some(Duration::from_millis(1)));
        now += Duration::from_millis(50);
        frames.built();
        assert_eq!(frames.interval(now), None);
        frames.built();
        assert_eq!(frames.interval(now + Duration::from_millis(1)), None);
    }
}
