//! A project draft must not become the host's Settings catalog. Keep the
//! selected model, availability and fallback scoped to both host and project.
use super::{DesktopState, HomeView};
use crate::host_bridge::BridgeCommand;
use pigcode_protocol::{
    AgentInstanceOption, HostId, ProjectId,
    methods::{AgentDefaultsSetParams, ProjectAgentAvailability, ThreadDraftOptionsResult},
};
use std::collections::HashMap;

#[derive(Default)]
pub struct ProjectAgents {
    /// An active new-thread draft lost its selected account. A later refresh
    /// (even one that brings back the ID) cannot make the choice on its behalf.
    pub(crate) needs_choice: bool,
    by_host: HashMap<String, HashMap<String, ThreadDraftOptionsResult>>,
}

impl ProjectAgents {
    pub fn forget_host(&mut self, host: &str) {
        self.by_host.remove(host);
    }

    pub fn get(&self, host: &str, project: Option<&str>) -> Option<&ThreadDraftOptionsResult> {
        self.by_host.get(host)?.get(project?)
    }
}

impl DesktopState {
    pub(crate) fn switch_draft_host(&mut self, host: &str) {
        if self.selected_host_id == host {
            return;
        }
        if let Some(pending) = self.pending_capability_enable.take()
            && !self.composer.has_content()
        {
            self.composer.restore_draft(pending.draft_snapshot);
        }
        self.project_agents.needs_choice = matches!(self.home_view, HomeView::NewThread)
            && (self.composer.has_content() || self.composer.is_composing());
        self.selected_host_id = host.to_owned();
        self.selected_instance_id = None;
        self.selected_model_id = None;
        self.selected_effort = None;
        self.draft_model_explicitly_chosen = false;
        self.draft_fallback_notice = None;
        self.selected_agent_label = if self.project_agents.needs_choice {
            "请重新选择 Agent".into()
        } else {
            "Agent".into()
        };
    }

    pub(crate) fn keep_draft_account(&self) -> bool {
        matches!(self.home_view, HomeView::NewThread)
            && (self.project_agents.needs_choice
                || (self.selected_instance_id.is_some()
                    && (self.draft_model_explicitly_chosen
                        || self.composer.has_content()
                        || self.composer.is_composing()
                        || self.pending_capability_enable.is_some())))
    }

    /// Check before ComposerState::submit consumes text, pills and images.
    pub(crate) fn block_unavailable_draft(&mut self) -> bool {
        if !self.live_mode {
            return false;
        }
        if self.kb_block_unavailable_mentions() {
            return true;
        }
        if self
            .host_bridge
            .as_ref()
            .is_some_and(|bridge| bridge.is_closed())
        {
            self.show_toast("主机连接已关闭，草稿已保留");
            return true;
        }
        match &self.home_view {
            HomeView::PendingThread(_) => {
                self.show_toast("正在创建会话，请稍后再发送");
                return true;
            }
            HomeView::Thread(id) => {
                if self
                    .store
                    .thread(&pigcode_protocol::ThreadId(id.clone()))
                    .is_none()
                {
                    self.show_toast("当前会话尚未就绪，草稿已保留");
                    return true;
                }
                if let Some(host) = self.active_thread_offline_host() {
                    self.show_toast(format!("主机「{}」当前离线，重连后可继续发送", host.name));
                    return true;
                }
                return false;
            }
            HomeView::Schedules => return true,
            HomeView::NewThread => {}
        }
        if self.project_agents.needs_choice {
            self.show_toast("原实例已不可用，请重新选择 Agent");
        } else if self.selected_project_id.is_none() {
            self.show_toast("请先点击侧栏「添加项目」选择一个文件夹");
        } else if let Some(host) = self.host_meta(&self.selected_host_id)
            && !host.online
        {
            self.show_toast(format!("主机「{}」当前离线，重连后可继续发送", host.name));
        } else if self.selected_composer_agent().is_none() {
            self.show_toast("此项目暂无可用 Agent，请检查项目启停和登录状态");
        } else {
            return false;
        }
        true
    }

    pub fn set_project_instance_availability(
        &mut self,
        project: &str,
        instance: &str,
        enabled: Option<bool>,
    ) {
        let host_id = self.settings_target_host_id();
        if !self
            .settings
            .agent_setup
            .catalog
            .as_ref()
            .is_some_and(|c| c.supports_project_availability)
            || !self
                .settings
                .agents
                .iter()
                .any(|agent| agent.id == instance)
            || !self
                .projects
                .iter()
                .any(|p| p.host_id == host_id.0 && p.id == project)
        {
            return;
        }
        if !self.live_mode {
            self.agent_defaults_by_host
                .entry(host_id.0.clone())
                .or_default()
                .set_instance_enabled(project, instance, enabled);
            let instances = self
                .store
                .host_slot(&host_id)
                .map(|slot| slot.agents.clone())
                .unwrap_or_default();
            let defaults = self.active_agent_defaults(&host_id.0);
            let instances = instances
                .into_iter()
                .map(|mut option| {
                    option.enabled =
                        defaults.instance_enabled(Some(project), &option.id, option.enabled);
                    option
                })
                .collect();
            self.receive_agent_draft(
                host_id,
                Some(ProjectId(project.to_owned())),
                ThreadDraftOptionsResult {
                    instances,
                    default_instance_id: None,
                    default_model_id: None,
                    fallback_notice: None,
                },
            );
            return;
        }
        self.send_bridge(BridgeCommand::AgentDefaultsSet {
            host_id,
            params: AgentDefaultsSetParams {
                project_availability: Some(ProjectAgentAvailability {
                    project_id: ProjectId(project.to_owned()),
                    instance_id: instance.to_owned(),
                    enabled,
                }),
                ..Default::default()
            },
        });
    }

    #[must_use]
    pub fn scoped_picker_agents(
        &self,
        host_id: &str,
        project: Option<&str>,
    ) -> Vec<AgentInstanceOption> {
        let defaults = self.agent_defaults_by_host.get(host_id);
        self.project_agent_options(host_id, project)
            .iter()
            .filter(|option| {
                option.is_selectable()
                    && defaults
                        .is_none_or(|d| d.instance_enabled(project, &option.id, option.enabled))
            })
            .cloned()
            .collect()
    }

    pub fn project_agent_options(
        &self,
        host: &str,
        project: Option<&str>,
    ) -> &[AgentInstanceOption] {
        if let Some(snapshot) = self.project_agents.get(host, project) {
            &snapshot.instances
        } else {
            self.store
                .host_slot(&HostId(host.to_owned()))
                .map_or(&[], |slot| slot.agents.as_slice())
        }
    }

    pub(crate) fn receive_agent_draft(
        &mut self,
        host: HostId,
        project: Option<ProjectId>,
        mut draft: ThreadDraftOptionsResult,
    ) {
        let Some(slot) = self.store.host_slot_mut(&host) else {
            return;
        };
        for instance in &mut draft.instances {
            if instance.usage_limits.is_none() {
                instance.usage_limits = slot
                    .agents
                    .iter()
                    .find(|a| a.id == instance.id)
                    .and_then(|a| a.usage_limits.clone());
            }
        }
        let active = host.0 == self.selected_host_id
            && project.as_ref().map(|id| id.0.as_str()) == self.selected_project_id.as_deref();
        let default_id = draft.default_instance_id.clone();
        let default_model = draft.default_model_id.clone();
        let notice = draft.fallback_notice.clone();
        if let Some(project) = project {
            let projects = self.project_agents.by_host.entry(host.0).or_default();
            // Discard unused snapshots rather than retaining a full catalog per
            // project on hosts with hundreds of workspaces.
            if projects.len() >= 16 && !projects.contains_key(&project.0) {
                projects.retain(|id, _| self.selected_project_id.as_ref() == Some(id));
            }
            projects.insert(project.0, draft);
        } else {
            slot.default_instance_id = default_id.clone();
            slot.agents = draft.instances;
            self.draft_default_model_by_host
                .insert(host.0, default_model.clone());
        }
        if active && matches!(self.home_view, HomeView::NewThread) {
            if self.keep_draft_account() {
                self.draft_fallback_notice = None;
                self.ensure_selected_agent_valid();
            } else {
                self.draft_fallback_notice = notice;
                if let Some(id) = default_id {
                    self.select_composer_agent_keep_open(&id, default_model);
                } else {
                    self.ensure_selected_agent_valid();
                }
                self.draft_model_explicitly_chosen = false;
            }
        }
    }

    pub fn request_agent_options_for_project(&self, host: &str, project: &str) {
        if self.live_mode && !project.is_empty() && !host.is_empty() {
            self.send_bridge(BridgeCommand::FetchDraftOptions {
                host_id: HostId(host.to_owned()),
                project_id: Some(ProjectId(project.to_owned())),
            });
        }
    }

    pub(crate) fn invalidate_project_agents(&mut self, host: &HostId) {
        self.project_agents.forget_host(&host.0);
        if host.0 == self.selected_host_id
            && let Some(project) = self.selected_project_id.as_deref()
        {
            self.request_agent_options_for_project(&host.0, project);
        }
    }
}
