//! Only the benchmark generates scheduled input. A native window gets
//! events from the platform and never runs a high-frequency timer here.
#[cfg(target_os = "macos")]
use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
use std::time::Instant;

pub(super) enum InputClock {
    Sleep,
    #[cfg(target_os = "macos")]
    Deadline(Kqueue),
}

impl InputClock {
    pub(super) fn new() -> Self {
        match std::env::var("PIGCODE_KB_BENCH_PACING")
            .as_deref()
            .unwrap_or("auto")
        {
            "sleep" => Self::Sleep,
            #[cfg(target_os = "macos")]
            "auto" | "kqueue" => Self::Deadline(Kqueue::new().expect("input timer queue")),
            #[cfg(not(target_os = "macos"))]
            "auto" => Self::Sleep,
            value => panic!("unsupported benchmark pacing: {value}"),
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            #[cfg(target_os = "macos")]
            Self::Deadline(_) => "kqueue",
        }
    }

    pub(super) fn wait(&self, due: Instant) {
        match self {
            Self::Sleep => std::thread::sleep(due.saturating_duration_since(Instant::now())),
            #[cfg(target_os = "macos")]
            Self::Deadline(timer) => {
                // Keep the original deadline, including when interrupted.
                // NOTE_CRITICAL limits timer coalescing for this one input.
                // No spinning, worker priority changes or skipped samples.
                while let Some(delay) = due.checked_duration_since(Instant::now()) {
                    if delay.is_zero() {
                        return;
                    }
                    let request = KEvent::new(
                        1,
                        EventFilter::EVFILT_TIMER,
                        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
                        FilterFlag::from_bits_retain(
                            nix::libc::NOTE_CRITICAL | nix::libc::NOTE_NSECONDS,
                        ),
                        isize::try_from(delay.as_nanos()).expect("short input deadline"),
                        0,
                    );
                    let mut ready = [request];
                    match timer.kevent(&[request], &mut ready, None) {
                        Ok(1) => assert!(!ready[0].flags().contains(EvFlags::EV_ERROR)),
                        Err(nix::errno::Errno::EINTR) => {}
                        other => panic!("input timer event failed: {other:?}"),
                    }
                }
            }
        }
    }
}

#[test]
fn pacing_does_not_advance_an_input_or_shift_the_next_deadline() {
    use std::time::Duration;
    for clock in [InputClock::Sleep, InputClock::new()] {
        let start = Instant::now();
        for offset in [0, 2, 1, 4] {
            let at = start + Duration::from_millis(offset);
            clock.wait(at);
            assert!(Instant::now() >= at);
        }
    }
}
