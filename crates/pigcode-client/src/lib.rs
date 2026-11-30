//! UI-agnostic multi-host client state machine.

use std::collections::BTreeMap;

use pigcode_protocol::{
    HostEvent, HostId, HostSummary, ProjectId, ProjectSummary, ThreadEventPayload, ThreadId,
    ThreadStatus, ThreadSummary,
};

#[derive(Debug, Default, Clone)]
pub struct ClientStore {
    hosts: BTreeMap<String, HostSummary>,
    projects: BTreeMap<String, ProjectSummary>,
    threads: BTreeMap<String, ThreadSummary>,
}

impl ClientStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_host(&mut self, host: HostSummary) {
        self.hosts.insert(host.id.0.clone(), host);
    }

    pub fn hosts(&self) -> impl Iterator<Item = &HostSummary> {
        self.hosts.values()
    }

    pub fn projects(&self) -> impl Iterator<Item = &ProjectSummary> {
        self.projects.values()
    }

    pub fn threads(&self) -> impl Iterator<Item = &ThreadSummary> {
        self.threads.values()
    }

    #[must_use]
    pub fn project(&self, id: &ProjectId) -> Option<&ProjectSummary> {
        self.projects.get(&id.0)
    }

    #[must_use]
    pub fn thread(&self, id: &ThreadId) -> Option<&ThreadSummary> {
        self.threads.get(&id.0)
    }

    #[must_use]
    pub fn host(&self, id: &HostId) -> Option<&HostSummary> {
        self.hosts.get(&id.0)
    }

    pub fn apply_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProjectChanged { project, removed } => {
                if removed {
                    self.projects.remove(&project.id.0);
                } else {
                    self.projects.insert(project.id.0.clone(), project);
                }
            }
            HostEvent::ThreadChanged { thread } => {
                self.threads.insert(thread.id.0.clone(), thread);
            }
            HostEvent::ThreadEvent { event } => {
                if let Some(thread) = self.threads.get_mut(&event.thread_id.0) {
                    thread.latest_seq = thread.latest_seq.max(event.seq);
                    match event.payload {
                        ThreadEventPayload::RunQueued { .. } => {
                            thread.status = ThreadStatus::Queued;
                        }
                        ThreadEventPayload::RunStarted { .. } => {
                            thread.status = ThreadStatus::Running;
                        }
                        ThreadEventPayload::RunCompleted { .. } => {
                            thread.status = ThreadStatus::Completed;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::RunFailed { .. } => {
                            thread.status = ThreadStatus::Failed;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::RunInterrupted { .. } => {
                            thread.status = ThreadStatus::Interrupted;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::ApprovalRequested { .. }
                        | ThreadEventPayload::QuestionRequested { .. } => {
                            thread.status = ThreadStatus::WaitingApproval;
                        }
                        _ => {}
                    }
                }
            }
            HostEvent::RequestPending { request } => {
                if let Some(thread) = self.threads.get_mut(&request.thread_id.0) {
                    thread.status = ThreadStatus::WaitingApproval;
                    thread.pending_kind = Some(request.kind);
                }
            }
            HostEvent::RequestResolved { thread_id, .. } => {
                if let Some(thread) = self.threads.get_mut(&thread_id.0) {
                    thread.pending_kind = None;
                }
            }
            HostEvent::ThreadDelta { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::{PROTOCOL_VERSION, PermissionMode, RunId, ThreadEvent};

    #[test]
    fn reducer_tracks_multi_host_threads_and_run_status() {
        let mut store = ClientStore::new();
        let host_id = HostId("nas-01".into());
        let project_id = ProjectId("proj_1".into());
        store.register_host(HostSummary {
            id: host_id.clone(),
            name: "NAS Host".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        let thread_id = ThreadId("th_42".into());
        store.apply_event(HostEvent::ThreadChanged {
            thread: ThreadSummary {
                id: thread_id.clone(),
                host_id: host_id.clone(),
                project_id,
                title: "验证多主机状态归约".into(),
                status: ThreadStatus::Queued,
                pinned: false,
                archived: false,
                unread: false,
                read_seq: 0,
                latest_seq: 1,
                default_agent_id: "claude".into(),
                default_instance_id: None,
                last_agent_id: None,
                last_model_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                last_run_id: Some(RunId("run_1".into())),
                worktree_id: None,
                pending_kind: None,
                updated_at: "2026-11-30T00:00:00Z".into(),
            },
        });
        store.apply_event(HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 2,
                thread_id: thread_id.clone(),
                run_id: Some(RunId("run_1".into())),
                created_at: "2026-11-30T00:00:05Z".into(),
                payload: ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            },
        });

        assert_eq!(store.host(&host_id).unwrap().name, "NAS Host");
        let thread = store.thread(&thread_id).unwrap();
        assert_eq!(thread.status, ThreadStatus::Completed);
        assert_eq!(thread.latest_seq, 2);
    }
}
