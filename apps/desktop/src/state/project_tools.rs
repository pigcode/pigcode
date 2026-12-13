//! The global home workbench serves many hosts. Never bind a remote path to
//! this machine's filesystem, or a local process to a remote terminal tab.

use std::collections::HashMap;
use std::mem;
use std::path::PathBuf;

use pigcode_protocol::{
    HostId, ProjectId, WorktreeId,
    methods::{TerminalOpenParams, TerminalOpenResult},
};
use pigcode_terminal::TerminalSize;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use super::{
    BottomTerminalTab, DesktopState, HomeView, PrimaryNav, WorkbenchTab, WorkbenchTabKind,
};
use crate::host_bridge::BridgeCommand;
use crate::terminal_view::{RemoteTerminalInput, TerminalViewState};
use crate::ui::theme::ThemeMode;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct RemoteWorkspace {
    host: HostId,
    project: Option<ProjectId>,
    worktree: Option<WorktreeId>,
}

#[derive(Default)]
struct ParkedTerminals {
    drawer: Vec<BottomTerminalTab>,
    selected: Option<usize>,
    tabs: Vec<WorkbenchTab>,
    views: HashMap<usize, TerminalViewState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Location {
    Drawer,
    Workbench,
}

#[derive(Default)]
pub(crate) struct ProjectTools {
    // None denotes all local shell tabs. The existing local drawer retains
    // tabs across projects and selects the one with the matching directory.
    active: Option<RemoteWorkspace>,
    parked: HashMap<Option<RemoteWorkspace>, ParkedTerminals>,
    pending: Option<(Uuid, Location)>,
}

impl DesktopState {
    pub(crate) fn clear_local_workspace(&mut self) {
        self.workbench
            .switch_workspace_root_deferred_diff(PathBuf::new());
        self.workbench.workspace_git_request = None;
        self.workbench.checkpoints.clear();
        self.workbench.diff_base_checkpoint_id = None;
        self.workbench.diff_to_checkpoint_id = None;
        self.workbench.confirming_checkpoint_id = None;
        self.workbench.apply_patch_text("", true);
        self.workspace_is_git = false;
        self.workspace_branches.clear();
        self.selected_branch.clear();
        self.composer.workspace_files.clear();
        self.file_tree_context_menu = None;
        self.visible_tree_watch = None;
    }

    pub(crate) fn bind_remote_workspace(
        &mut self,
        host: HostId,
        project: Option<ProjectId>,
        worktree: Option<WorktreeId>,
    ) {
        if !self.live_mode {
            return;
        }
        self.switch_terminal_owner(Some(RemoteWorkspace {
            host,
            project,
            worktree,
        }));
        self.clear_local_workspace();
    }

    pub(crate) fn bind_local_workspace(&mut self) {
        self.switch_terminal_owner(None);
    }

    fn switch_terminal_owner(&mut self, next: Option<RemoteWorkspace>) {
        if next == self.project_tools.active {
            return;
        }
        self.project_tools.pending = None;
        self.unfocus_all_terminals();
        self.terminal_drawer_open = false;
        let previous = mem::replace(&mut self.project_tools.active, next);
        let is_terminal = |t: &WorkbenchTab| matches!(t.kind, WorkbenchTabKind::Terminal(_));
        let parked = ParkedTerminals {
            drawer: mem::take(&mut self.bottom_terminals),
            selected: self.active_bottom_terminal_seq.take(),
            tabs: self
                .workbench
                .tabs
                .extract_if(.., |tab| is_terminal(tab))
                .collect(),
            views: mem::take(&mut self.workbench.terminals),
        };
        self.workbench.recently_closed.retain(|t| !is_terminal(t));
        if !parked.drawer.is_empty() || !parked.views.is_empty() {
            self.project_tools.parked.insert(previous, parked);
        }
        if let Some(saved) = self.project_tools.parked.remove(&self.project_tools.active) {
            self.bottom_terminals = saved.drawer;
            self.active_bottom_terminal_seq = saved.selected;
            self.workbench.tabs.extend(saved.tabs);
            self.workbench.terminals = saved.views;
        }
        if self.workbench.active_tab().is_none() {
            self.workbench.active_tab_id = self.workbench.tabs.first().map(|tab| tab.id.clone());
        }
    }

    pub(crate) fn forget_remote_terminals(&mut self, host: &HostId) {
        self.project_tools
            .parked
            .retain(|key, _| key.as_ref().is_none_or(|owner| owner.host != *host));
        if self
            .project_tools
            .active
            .as_ref()
            .is_some_and(|owner| owner.host == *host)
        {
            self.project_tools.pending = None;
            self.terminal_drawer_open = false;
            self.bottom_terminals.clear();
            self.active_bottom_terminal_seq = None;
            self.workbench.terminals.clear();
            self.workbench
                .tabs
                .retain(|tab| !matches!(tab.kind, WorkbenchTabKind::Terminal(_)));
            if self.workbench.active_tab().is_none() {
                self.workbench.active_tab_id =
                    self.workbench.tabs.first().map(|tab| tab.id.clone());
            }
        }
    }

    /// Returns true whenever the request belongs to a remote target, even
    /// if it is offline or incomplete. Never fall through to local spawning.
    pub(super) fn request_project_terminal(&mut self, location: Location) -> bool {
        if !self.live_mode {
            return false;
        }
        let Some(owner) = &self.project_tools.active else {
            if self.is_active_workspace_remote() {
                self.show_toast("请重新选择远程项目");
                return true;
            }
            return false;
        };
        let Some(project_id) = owner.project.clone() else {
            self.show_toast("请先在远程主机选择项目");
            return true;
        };
        if self.project_tools.pending.is_some() {
            self.show_toast("正在连接远程终端…");
            return true;
        }
        let host_id = owner.host.clone();
        let worktree_id = owner.worktree.clone();
        if !self
            .host_meta(&host_id.0)
            .is_some_and(|host| host.online && !host.is_local)
        {
            self.show_toast("远程主机已离线，请重连后再打开终端");
            return true;
        }
        let request_id = Uuid::new_v4();
        self.project_tools.pending = Some((request_id, location));
        self.show_toast("正在连接远程终端…");
        self.send_bridge(BridgeCommand::ProjectTerminalOpen {
            request_id,
            host_id,
            params: TerminalOpenParams {
                project_id,
                worktree_id,
                cols: 80,
                rows: 24,
            },
        });
        true
    }

    pub(crate) fn finish_project_terminal(
        &mut self,
        request_id: Uuid,
        result: Result<(TerminalOpenResult, UnboundedSender<RemoteTerminalInput>), String>,
    ) {
        let Some((current, location)) = self.project_tools.pending else {
            return;
        };
        if current != request_id {
            return;
        }
        self.project_tools.pending = None;
        let Some(owner) = self.project_tools.active.as_ref() else {
            return;
        };
        let (opened, sender) = match result {
            Ok(pair) => pair,
            Err(error) => {
                self.show_toast(format!("无法打开远程终端：{error}"));
                return;
            }
        };
        if owner.project.as_ref() != Some(&opened.project_id)
            || owner.worktree != opened.worktree_id
        {
            self.show_toast("远程终端目录与当前项目不符，已关闭");
            return;
        }
        let name = self
            .host_meta(&owner.host.0)
            .map_or_else(|| "远程主机".to_owned(), |h| h.name.clone());
        if self.toast_message.as_deref() == Some("正在连接远程终端…") {
            self.toast_message = None;
            self.toast_expires_at = None;
        }
        let light = self.theme_mode != ThemeMode::Dark;
        let view = match location {
            Location::Drawer => {
                let seq = self.next_bottom_terminal_seq;
                self.next_bottom_terminal_seq += 1;
                self.bottom_terminals.push(BottomTerminalTab {
                    seq,
                    terminal: TerminalViewState::default(),
                });
                self.active_bottom_terminal_seq = Some(seq);
                self.terminal_drawer_open = true;
                self.active_bottom_terminal_mut()
            }
            Location::Workbench => {
                let seq = self
                    .workbench
                    .add_terminal_tab(TerminalViewState::default());
                self.workbench.terminals.get_mut(&seq)
            }
        };
        if let Some(view) = view {
            view.set_light_theme(light);
            view.shell_name = "远程".into();
            view.connect_remote(
                opened.session_id,
                format!("{name} · {}", opened.cwd_label),
                TerminalSize {
                    cols: opened.cols,
                    rows: opened.rows,
                },
                sender,
            );
        }
    }

    pub(crate) fn remote_terminal_output(
        &mut self,
        host: &HostId,
        session: &str,
        data: Option<&str>,
    ) {
        let matches = |term: &&mut TerminalViewState| term.remote_id.as_deref() == Some(session);
        if self
            .project_tools
            .active
            .as_ref()
            .is_some_and(|owner| owner.host == *host)
            && let Some(term) = self
                .bottom_terminals
                .iter_mut()
                .map(|t| &mut t.terminal)
                .chain(self.workbench.terminals.values_mut())
                .find(matches)
        {
            term.on_remote_output(data);
            return;
        }
        for (key, parked) in &mut self.project_tools.parked {
            if key.as_ref().is_some_and(|owner| owner.host == *host)
                && let Some(term) = parked
                    .drawer
                    .iter_mut()
                    .map(|t| &mut t.terminal)
                    .chain(parked.views.values_mut())
                    .find(matches)
            {
                term.on_remote_output(data);
                return;
            }
        }
        if let Some(term) = self
            .bot_workbench
            .iter_mut()
            .chain(self.bot_workbenches.values_mut())
            .filter(|pane| pane.host_id == *host)
            .flat_map(|pane| pane.panel.terminals.values_mut())
            .find(matches)
        {
            term.on_remote_output(data);
        }
    }

    pub(crate) fn remote_workspace_active(&self) -> bool {
        self.live_mode
            && self.nav != PrimaryNav::Bots
            && (self.project_tools.active.is_some() || self.is_active_workspace_remote())
    }

    pub(super) fn prepare_remote_tools(&mut self) -> bool {
        if let HomeView::Thread(id) = &self.home_view
            && let Some(th) = self.store.thread(&pigcode_protocol::ThreadId(id.clone()))
        {
            let owner = RemoteWorkspace {
                host: th.host_id.clone(),
                project: Some(th.project_id.clone()),
                worktree: th.worktree_id.clone(),
            };
            if self.project_tools.active.as_ref() != Some(&owner) {
                self.bind_remote_workspace(owner.host, owner.project, owner.worktree);
            }
        }
        if self
            .project_tools
            .active
            .as_ref()
            .is_none_or(|owner| owner.project.is_none())
        {
            self.show_toast("请先在远程主机选择项目");
            return false;
        }
        true
    }
}

impl DesktopState {
    pub(super) fn local_terminal_ready(&mut self) -> bool {
        if self.live_mode && self.host_bridge.is_some() && !self.workbench.files.root.is_dir() {
            self.show_toast("当前工作目录不可用，请重新选择项目或工作树");
            return false;
        }
        true
    }

    pub(super) fn toggle_bot_terminal(&mut self) {
        if self.show_workbench()
            && self
                .current_workbench()
                .active_tab()
                .is_some_and(|t| matches!(t.kind, WorkbenchTabKind::Terminal(_)))
        {
            self.toggle_workbench();
            return;
        }
        self.open_bot_workbench();
        if self.bot_workbench_target().is_none() {
            return;
        }
        let panel = self.current_workbench_mut();
        if let Some(tab) = panel.tabs.iter().rev().find(|t| matches!(t.kind,WorkbenchTabKind::Terminal(seq) if panel.terminals.get(&seq).is_some_and(|t| !t.is_exited()))) {
            let id = tab.id.clone();
            panel.select_tab(&id);
        } else {
            self.open_new_workbench_terminal();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::HostBridge;
    use crate::state::WorkbenchState;
    use tokio::sync::mpsc::unbounded_channel;

    fn remote() -> (DesktopState, HostId) {
        let mut s = DesktopState::default();
        let remote = s.hosts.iter().find(|h| !h.is_local && h.online).unwrap();
        let id = HostId(remote.id.clone());
        s.host_bridge = Some(HostBridge::mock_channel().0);
        s.live_mode = true;
        s.home_view = HomeView::NewThread;
        s.selected_host_id = id.0.clone();
        s.composer.workspace_files = vec!["private.txt".to_owned()];
        s.workbench.workspace_git_request = Some(Uuid::new_v4());
        s.bind_remote_workspace(id.clone(), Some(ProjectId("one".into())), None);
        (s, id)
    }

    fn terminal(project: &str, session: &str) -> TerminalOpenResult {
        TerminalOpenResult {
            session_id: session.into(),
            project_id: ProjectId(project.into()),
            worktree_id: None,
            cwd_label: "workspace".into(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn stale_terminal_result_after_switching_projects_releases_only_the_old_pty() {
        let (mut s, host) = remote();
        assert!(s.workbench.files.root.as_os_str().is_empty());
        assert!(s.composer.workspace_files.is_empty());
        assert!(s.workbench.workspace_git_request.is_none());
        assert!(s.bottom_terminals.is_empty());
        s.request_project_terminal(Location::Drawer);
        let old = s.project_tools.pending.unwrap().0;
        s.bind_remote_workspace(host.clone(), Some(ProjectId("two".into())), None);
        s.request_project_terminal(Location::Workbench);
        let current = s.project_tools.pending.unwrap().0;
        let (sender, mut old_pty) = unbounded_channel();
        s.finish_project_terminal(old, Ok((terminal("one", "a"), sender)));
        assert!(matches!(
            old_pty.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(s.bottom_terminals.is_empty());
        assert_eq!(s.project_tools.pending.unwrap().0, current);
        let (sender, _rx) = unbounded_channel();
        s.finish_project_terminal(current, Ok((terminal("two", "b"), sender)));
        assert!(
            s.workbench
                .terminals
                .values()
                .any(|t| t.remote_id.as_deref() == Some("b"))
        );
        s.bind_local_workspace();
        assert!(!s.bottom_terminals.is_empty());
        assert!(
            s.workbench
                .terminals
                .values()
                .all(|t| t.remote_id.is_none())
        );
        s.remote_terminal_output(&host, "b", Some("hello"));
        s.bind_remote_workspace(host.clone(), Some(ProjectId("two".into())), None);
        assert!(
            s.workbench
                .terminals
                .values()
                .any(|t| t.remote_id.as_deref() == Some("b") && t.snapshot.bytes_processed >= 5)
        );
        s.forget_remote_terminals(&host);
        assert!(s.workbench.terminals.is_empty());
    }

    #[test]
    fn remote_files_never_render_local_entries_or_accept_late_git_and_trace_paths() {
        let (mut s, host) = remote();
        let local = tempfile::tempdir().unwrap();
        let file = local.path().join("local-only.txt");
        std::fs::write(&file, "local").unwrap();
        s.workbench = WorkbenchState::empty_live();
        s.open_workspace_file_from_trace(&file.to_string_lossy());
        assert!(s.workbench.files.selected_path.is_none());
        s.workbench.open_or_focus(WorkbenchTab {
            id: "tab:files".into(),
            kind: WorkbenchTabKind::Files,
            title: "文件".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        let mut rt = rune::Runtime::new(s, crate::view, (960., 620.), rune::Env::default());
        rt.frame(0.);
        assert!(rt.find("wb-remote-files").is_some());
        assert!(rt.find("wb-file-tree").is_none());
        assert!(rt.find("remote-files-terminal").is_some());
        rt.update(|s, _| {
            s.hosts.iter_mut().find(|h| h.id == host.0).unwrap().online = false;
            s.open_new_bottom_terminal();
            assert!(s.project_tools.pending.is_none());
            assert!(!s.terminal_drawer_open);
        });
        rt.frame(0.1);
        assert!(rt.find("remote-files-reconnect").is_some());
    }

    #[test]
    fn failing_local_pty_launch_does_not_publish_a_sample_terminal_or_lose_reopen_history() {
        let root = tempfile::tempdir().unwrap();
        let mut state = DesktopState::default();
        let seq = state.open_new_workbench_terminal();
        state.workbench.close_tab(&format!("tab:terminal:{seq}"));
        let closed = state.workbench.recently_closed.len();
        let before = state.workbench.tabs.len();
        state.wake_cb = Some(std::sync::Arc::new(|| {}));
        state.workbench.files.root = root.path().join("no-such-dir");
        assert_eq!(state.open_new_workbench_terminal(), 0);
        assert_eq!(state.workbench.tabs.len(), before);
        assert!(
            state
                .toast_message
                .as_deref()
                .is_some_and(|msg| msg.contains("无法打开终端"))
        );
        state.reopen_last_closed_workbench_tab();
        assert_eq!(state.workbench.tabs.len(), before);
        assert_eq!(state.workbench.recently_closed.len(), closed);
        assert!(!state.workbench.terminals.contains_key(&seq));
    }
}
