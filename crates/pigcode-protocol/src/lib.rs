//! Canonical protocol types shared by `pigcode-host`, `pigcode-client`, desktop, and mobile.

use serde::{Deserialize, Serialize};

/// Protocol major version negotiated during host handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum plaintext payload per Noise transport frame (64 KiB framing boundary).
pub const MAX_NOISE_FRAME_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    Desktop,
    Mobile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Queued,
    Running,
    NeedsAttention,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSummary {
    pub id: HostId,
    pub name: String,
    pub is_local: bool,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: ThreadId,
    pub host_id: HostId,
    pub title: String,
    pub status: ThreadStatus,
    pub unread: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostEvent {
    ThreadUpserted {
        thread: ThreadSummary,
    },
    RunOutputDelta {
        thread_id: ThreadId,
        run_id: RunId,
        delta: String,
    },
    RunStatusChanged {
        thread_id: ThreadId,
        run_id: RunId,
        status: ThreadStatus,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcEnvelope<T> {
    pub id: String,
    pub payload: T,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_event_roundtrips_as_tagged_json() {
        let event = HostEvent::ThreadUpserted {
            thread: ThreadSummary {
                id: ThreadId("th_1".into()),
                host_id: HostId("local".into()),
                title: "初始化 Rust 工作区".into(),
                status: ThreadStatus::Running,
                unread: true,
            },
        };
        let encoded = serde_json::to_string(&event).expect("serialize event");
        assert!(encoded.contains("\"type\":\"thread_upserted\""));
        let decoded: HostEvent = serde_json::from_str(&encoded).expect("deserialize event");
        assert_eq!(decoded, event);
    }
}
