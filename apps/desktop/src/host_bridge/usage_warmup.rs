//! The local quota ring can start multiple CLI helpers at once. Give the
//! foreground editor priority on an already saturated machine. This gates
//! only eager startup work, never a command or an input event.
use super::{BridgeCommand, HostId};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_DEFERRAL: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(1);
// Allow the editor's save debounce to finish before spawning CLI probes.
const INPUT_QUIET: Duration = Duration::from_secs(1);

/// Per bridge, never process-wide. A keystroke only updates a monotonic
/// deadline. No channel traffic, process sampling or timers on the UI thread.
#[derive(Clone)]
pub(super) struct RecentInput {
    origin: Instant,
    until_ms: Arc<AtomicU64>,
}

impl Default for RecentInput {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            until_ms: Arc::default(),
        }
    }
}

impl RecentInput {
    pub(super) fn record(&self, now: Instant) {
        let until = now.saturating_duration_since(self.origin) + INPUT_QUIET;
        self.until_ms
            .store(until.as_millis() as u64, Ordering::Relaxed);
    }

    fn remaining(&self, now: Instant) -> Duration {
        let deadline = Duration::from_millis(self.until_ms.load(Ordering::Relaxed));
        deadline.saturating_sub(now.saturating_duration_since(self.origin))
    }
}

pub(super) fn covers_local_quota(cmd: &BridgeCommand, local: &HostId) -> bool {
    matches!(cmd, BridgeCommand::AgentUsageCheck {
        host_id, instance_id: None, ..
    } if host_id == local)
}

fn retry_in(usage: f32, elapsed: Duration) -> Option<Duration> {
    (usage >= 85. && elapsed < MAX_DEFERRAL).then(|| RETRY.min(MAX_DEFERRAL - elapsed))
}

pub(super) async fn wait_for_capacity(input: &RecentInput) {
    let mut system = sysinfo::System::new().ok();
    let start = Instant::now();
    if let Some(monitor) = &mut system {
        monitor.refresh_cpu_usage();
        tokio::time::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL).await;
    }
    loop {
        let now = Instant::now();
        // Ten seconds caps the CPU-only backoff. It must not force a
        // background probe into a live burst. Recheck after every wake.
        let idle = input.remaining(now);
        if !idle.is_zero() {
            tokio::time::sleep(idle).await;
            continue;
        }
        let Some(monitor) = &mut system else { break };
        if start.elapsed() >= MAX_DEFERRAL {
            break;
        }
        monitor.refresh_cpu_usage();
        let Some(wait) = retry_in(monitor.global_cpu_usage(), start.elapsed()) else {
            break;
        };
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_edits_guard_the_cpu_deadline_and_a_pause_releases_the_check() {
        let input = RecentInput::default();
        let editor = input.clone();
        let start = input.origin;
        assert!(input.remaining(start).is_zero());
        for step in 0..240 {
            let now = start + Duration::from_millis(step * 67);
            editor.record(now);
            assert_eq!(
                input.remaining(now + Duration::from_millis(60)),
                INPUT_QUIET - Duration::from_millis(60)
            );
        }
        let last = start + Duration::from_millis(239 * 67);
        assert!(last.duration_since(start) > MAX_DEFERRAL);
        assert!(input.remaining(last + INPUT_QUIET).is_zero());
        assert!(RecentInput::default().remaining(last).is_zero());
    }

    #[test]
    fn starts_on_headroom_and_never_postpones_the_ring_indefinitely() {
        assert_eq!(retry_in(20., Duration::ZERO), None);
        assert_eq!(retry_in(f32::NAN, Duration::ZERO), None);
        assert_eq!(retry_in(98., Duration::ZERO), Some(RETRY));
        let last = Duration::from_millis(125);
        assert_eq!(retry_in(100., MAX_DEFERRAL - last), Some(last));
        assert_eq!(retry_in(100., MAX_DEFERRAL), None);
        assert_eq!(retry_in(100., MAX_DEFERRAL + RETRY), None);
    }

    #[test]
    fn only_a_full_local_request_supersedes_the_background_check() {
        let host = HostId("local".into());
        let command = |host_id, instance_id, force_refresh| BridgeCommand::AgentUsageCheck {
            host_id,
            instance_id,
            force_refresh,
        };
        for force in [true, false] {
            assert!(covers_local_quota(
                &command(host.clone(), None, force),
                &host
            ));
            assert!(!covers_local_quota(
                &command(HostId("remote".into()), None, force),
                &host
            ));
            assert!(!covers_local_quota(
                &command(host.clone(), Some("agent".into()), force),
                &host
            ));
        }
        assert!(!covers_local_quota(&BridgeCommand::Shutdown, &host));
    }
}
