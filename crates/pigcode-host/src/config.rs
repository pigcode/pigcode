//! Host configuration and profile directory resolution (populated in M1-04).

use std::path::PathBuf;

use pigcode_protocol::HostId;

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
