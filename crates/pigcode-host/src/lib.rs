//! Headless Pigcode host kernel.

use std::path::PathBuf;

use pigcode_protocol::{HostId, HostSummary, PROTOCOL_VERSION};

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub host_id: HostId,
    pub display_name: String,
    pub profile_dir: PathBuf,
}

impl HostConfig {
    pub fn local_default() -> Self {
        Self {
            host_id: HostId("local".into()),
            display_name: "Local Host".into(),
            profile_dir: PathBuf::from(".pigcode"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostRuntime {
    config: HostConfig,
}

impl HostRuntime {
    pub fn new(config: HostConfig) -> Self {
        Self { config }
    }

    pub fn summary(&self) -> HostSummary {
        HostSummary {
            id: self.config.host_id.clone(),
            name: self.config.display_name.clone(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        }
    }

    pub fn profile_dir(&self) -> &PathBuf {
        &self.config.profile_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_host_reports_current_protocol_version() {
        let host = HostRuntime::new(HostConfig::local_default());
        let summary = host.summary();
        assert_eq!(summary.id, HostId("local".into()));
        assert_eq!(summary.protocol_version, PROTOCOL_VERSION);
        assert!(summary.is_local);
    }
}
