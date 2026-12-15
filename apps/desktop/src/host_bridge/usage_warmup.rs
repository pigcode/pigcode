//! The local quota ring can start multiple CLI helpers at once. Give the
//! foreground editor priority on an already saturated machine. This gates
//! only eager startup work, never a command or an input event.
use super::{BridgeCommand, HostId};
use std::time::Duration;

const MAX_DEFERRAL: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(1);

pub(super) fn covers_local_quota(cmd: &BridgeCommand, local: &HostId) -> bool {
    matches!(cmd, BridgeCommand::AgentUsageCheck {
        host_id, instance_id: None, ..
    } if host_id == local)
}

fn retry_in(usage: f32, elapsed: Duration) -> Option<Duration> {
    (usage >= 85. && elapsed < MAX_DEFERRAL).then(|| RETRY.min(MAX_DEFERRAL - elapsed))
}

pub(super) async fn wait_for_capacity() {
    let Ok(mut system) = sysinfo::System::new() else {
        return;
    };
    // CPU usage needs two readings. No process scan or OS thread sleeps.
    let start = tokio::time::Instant::now();
    system.refresh_cpu_usage();
    tokio::time::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL).await;
    loop {
        system.refresh_cpu_usage();
        let Some(wait) = retry_in(system.global_cpu_usage(), start.elapsed()) else {
            break;
        };
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
