//! UI-agnostic multi-host client state machine.

use std::collections::BTreeMap;

use pigcode_protocol::{HostEvent, HostId, HostSummary, ThreadId, ThreadSummary};

#[derive(Debug, Default, Clone)]
pub struct ClientStore {
    hosts: BTreeMap<String, HostSummary>,
    threads: BTreeMap<String, ThreadSummary>,
}

impl ClientStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_host(&mut self, host: HostSummary) {
        self.hosts.insert(host.id.0.clone(), host);
    }

    pub fn hosts(&self) -> impl Iterator<Item = &HostSummary> {
        self.hosts.values()
    }

    pub fn threads(&self) -> impl Iterator<Item = &ThreadSummary> {
        self.threads.values()
    }

    pub fn thread(&self, id: &ThreadId) -> Option<&ThreadSummary> {
        self.threads.get(&id.0)
    }

    pub fn host(&self, id: &HostId) -> Option<&HostSummary> {
        self.hosts.get(&id.0)
    }

    pub fn apply_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ThreadUpserted { thread } => {
                self.threads.insert(thread.id.0.clone(), thread);
            }
            HostEvent::RunStatusChanged {
                thread_id, status, ..
            } => {
                if let Some(thread) = self.threads.get_mut(&thread_id.0) {
                    thread.status = status;
                }
            }
            HostEvent::RunOutputDelta { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::{PROTOCOL_VERSION, RunId, ThreadStatus};

    #[test]
    fn reducer_tracks_multi_host_threads_and_run_status() {
        let mut store = ClientStore::new();
        let host_id = HostId("nas-01".into());
        store.register_host(HostSummary {
            id: host_id.clone(),
            name: "NAS Host".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        let thread_id = ThreadId("th_42".into());
        store.apply_event(HostEvent::ThreadUpserted {
            thread: ThreadSummary {
                id: thread_id.clone(),
                host_id: host_id.clone(),
                title: "验证多主机状态归约".into(),
                status: ThreadStatus::Queued,
                unread: false,
            },
        });
        store.apply_event(HostEvent::RunStatusChanged {
            thread_id: thread_id.clone(),
            run_id: RunId("run_1".into()),
            status: ThreadStatus::Completed,
        });

        assert_eq!(store.host(&host_id).unwrap().name, "NAS Host");
        assert_eq!(store.thread(&thread_id).unwrap().status, ThreadStatus::Completed);
    }
}
