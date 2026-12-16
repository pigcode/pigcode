//! Pigcode native GPU desktop shell (Rust + Rune).
//!
//! Integrates M0 Gates (Chinese IME Composer + Embedded GPU PTY Terminal) with the M2 Desktop UI
//! design system specified in RFC 04 (`docs/rfcs/04-m2-desktop-ui-design-system.md`):
//! - Frosted outer ring (40px topbar + drag-resizable 48px<->176px icon rail + 6px right/bottom)
//!   backed by native macOS `NSVisualEffectView(.sidebar)` (`WindowOptions { transparent: true }`)
//!   and Windows 11 Mica.
//! - Single unified rounded-12, 0.5px hairline, zero-shadow content container with draggable
//!   splitters (sidebar, right workbench, bottom terminal) and synchronized panel collapse motion.
//! - Primary left rail: Home + Settings (bottom).
//! - Mixed local/remote projects & flat thread sidebar, New Thread & Active Thread views,
//!   `anomalyco/opencode-rune`-inspired dynamic multi-tab right workbench, collapsible PTY drawer,
//!   Settings pages (with live Light/Dark/System & Accent switching), and `⌘K` Command Palette.

mod app_update;
mod bots_bridge;
mod bots_state;
mod bots_sync;
mod bots_types;
mod browser_pane;
mod composer;
mod computer_use_pane;
mod host_bridge;
mod kb_poc;
mod local_html_preview;
mod state;
mod state_sync;
mod terminal_view;
mod ui;
mod workspace_fs;

use std::sync::Arc;

use rune::{App, AppSpec, ColorScheme, Ime, Titlebar, WindowBackdrop, WindowOptions};

use crate::host_bridge::HostBridge;
use crate::state::{DesktopState, HomeView, SettingsSection};
use crate::ui::theme::ThemeMode;
use crate::ui::view;

fn scene_ime_preedit(s: &mut DesktopState) {
    s.composer.edit.replace_text("请帮我重构 ");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer
        .edit
        .ime(&Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
}

fn scene_mention_popup(s: &mut DesktopState) {
    s.composer.edit.replace_text("请查看 @pig");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer.sync_after_change();
}

fn scene_terminal_50k(s: &mut DesktopState) {
    s.composer.edit.focused = false;
    s.terminal_drawer_open = true;
    if let Some(term) = s.active_bottom_terminal_mut() {
        term.focused = true;
        term.run_50k_stress();
    }
}

fn scene_new_thread(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.terminal_drawer_open = false;
    s.workbench.open = false;
}

fn scene_home_first_use_light(s: &mut DesktopState) {
    *s = DesktopState::new_live();
    s.theme_mode = ThemeMode::Light;
    s.selected_host_id = "local".into();
    s.local_host_id = Some(pigcode_protocol::HostId("local".into()));
    s.selected_host_name = "我的电脑".into();
    s.hosts.push(state::HostUiMeta {
        id: "local".into(),
        name: "我的电脑".into(),
        is_local: true,
        online: true,
        channel_label: "本机".into(),
        dot: ui::theme::HostDotColor::Blue,
    });
}

fn scene_home_first_use_dark(s: &mut DesktopState) {
    scene_home_first_use_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_assistant_create_light(s: &mut DesktopState) {
    scene_home_first_use_light(s);
    s.open_bots_page();
    s.open_create_bot_modal();
}

fn scene_assistant_create_dark(s: &mut DesktopState) {
    scene_assistant_create_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_new_thread_narrow(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.sidebar_open = true;
    s.workbench.open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_workbench_terminal();
}

fn scene_single_tab_new_thread(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.sidebar_open = true;
    s.workbench.open = true;
    s.terminal_drawer_open = false;
    s.composer
        .edit
        .replace_text("为核心状态机补充单元与回归测试");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    // Leave ONLY the single Files tab open to verify compact non-stretched tab + adjacent `+`.
    let to_close: Vec<String> = s
        .workbench
        .tabs
        .iter()
        .filter(|t| t.id != "tab:files")
        .map(|t| t.id.clone())
        .collect();
    for id in to_close {
        s.workbench.close_tab(&id);
    }
    s.workbench.select_tab("tab:files");
}

fn scene_workbench_terminal(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_workbench_terminal();
}

fn scene_workbench_empty(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    let ids: Vec<String> = s.workbench.tabs.iter().map(|t| t.id.clone()).collect();
    for id in ids {
        s.workbench.close_tab(&id);
    }
}

fn scene_workbench_code_and_checkpoints(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.workbench.files.select_file("Cargo.toml");
    s.workbench.select_tab("tab:files");
}

fn scene_thread_details_and_bottom_tabs(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.thread_details_open = true;
    s.thread_details_popover_open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_bottom_terminal();
}

fn scene_workbench_closed(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = false;
    s.workbench.maximized = false;
    s.terminal_drawer_open = false;
}

fn scene_workbench_maximized(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.workbench.maximized = true;
    s.workbench.select_tab("tab:files");
}

fn scene_settings(s: &mut DesktopState) {
    s.open_settings(SettingsSection::Agents);
}

fn scene_dark_diff(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    for tab in &mut s.bottom_terminals {
        tab.terminal.set_light_theme(false);
    }
    for term in s.workbench.terminals.values_mut() {
        term.set_light_theme(false);
    }
    s.workbench.open = true;
    s.workbench.select_tab("tab:diff");
}

fn scene_command_palette(s: &mut DesktopState) {
    s.palette.open = true;
    s.palette.query.focused = true;
}

fn configure_sample_expanded_work(s: &mut DesktopState, expand_last_group: bool) {
    let turns = crate::ui::transcript::sample_showcase_timeline().projected_turns();
    for (idx, turn) in turns.iter().enumerate() {
        let wkey = crate::ui::transcript::work_block_key("th_showcase", &turn.key);
        s.transcript_block_expanded.insert(wkey, true);
        let group_keys: Vec<String> = turn
            .grouped_work()
            .into_iter()
            .filter_map(|e| match e {
                pigcode_client::WorkEntry::SummaryGroup { key, .. } => Some(key),
                _ => None,
            })
            .collect();
        let last_group_idx = group_keys.len().saturating_sub(1);
        for (gidx, key) in group_keys.into_iter().enumerate() {
            let skey = crate::ui::transcript::summary_block_key("th_showcase", &turn.key, &key);
            // Keep earlier SummaryGroups collapsed (showing stats header `已查阅 2 项，已修改 1 文件 ›`),
            // and expand Turn 2's trailing 8-command SummaryGroup (showing 1px hairline scrollable trace).
            s.transcript_block_expanded.insert(
                skey,
                idx == 1 && expand_last_group && gidx == last_group_idx,
            );
        }
    }
}

fn scene_active_thread_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.workbench.open = true;
    s.workbench.select_tab("tab:diff");
    s.terminal_drawer_open = false;
    s.transcript_block_expanded.clear();
}

fn scene_active_thread_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    for tab in &mut s.bottom_terminals {
        tab.terminal.set_light_theme(false);
    }
    for term in s.workbench.terminals.values_mut() {
        term.set_light_theme(false);
    }
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.workbench.open = true;
    s.workbench.select_tab("tab:diff");
    s.terminal_drawer_open = false;
    s.transcript_block_expanded.clear();
}

fn scene_active_thread_centered(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.transcript_block_expanded.clear();
    configure_sample_expanded_work(s, true);
}

fn scene_turn_collapsed_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
}

fn scene_turn_collapsed_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
}

fn scene_turn_expanded_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    configure_sample_expanded_work(s, true);
}

fn scene_turn_expanded_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    configure_sample_expanded_work(s, true);
}

fn configure_sample_work_showcase(s: &mut DesktopState) {
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    configure_sample_expanded_work(s, true);
    let t1_group = crate::ui::transcript::summary_block_key(
        "th_showcase",
        "run:run_sample_1",
        "group-tool-sample-tool-read-0",
    );
    s.transcript_block_expanded.insert(t1_group, true);
    // Expand one shell command into its two-section terminal console card inside the group.
    let shell_key = crate::ui::transcript::tool_block_key("th_showcase", "sample-tool-shell-1");
    s.transcript_block_expanded.insert(shell_key, true);
}

fn scene_turn_work_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_sample_work_showcase(s);
}

fn scene_turn_work_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_sample_work_showcase(s);
}

fn scene_turn_approval_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::Pending;
}

fn scene_turn_files_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_block_expanded
        .insert("files:th_showcase:run:run_sample_2".into(), true);
}

fn scene_turn_middle_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    configure_sample_expanded_work(s, false);
}

fn enrich_model_picker_sample(s: &mut DesktopState) {
    use pigcode_protocol::{AgentModelOption, HostId};

    let mut agents = s.composer_agent_options().to_vec();
    if let Some(oc) = agents.iter_mut().find(|a| a.id == "opencode") {
        let low_med_high = || crate::state::sample_effort_options(&["low", "medium", "high"]);
        oc.models = vec![
            AgentModelOption {
                id: "big-pickle".into(),
                display_name: "Big Pickle".into(),
                context_window: Some(200),
                efforts: low_med_high(),
                default_effort: None,
            },
            AgentModelOption {
                id: "glm-5".into(),
                display_name: "GLM-5".into(),
                context_window: Some(200),
                efforts: low_med_high(),
                default_effort: None,
            },
            AgentModelOption {
                id: "glm-5-1".into(),
                display_name: "GLM-5.1".into(),
                context_window: Some(256),
                efforts: low_med_high(),
                default_effort: None,
            },
            AgentModelOption {
                id: "deepseek-r1".into(),
                display_name: "DeepSeek R1".into(),
                context_window: Some(128),
                efforts: crate::state::sample_effort_options(&["none", "low", "high", "max"]),
                default_effort: None,
            },
            AgentModelOption {
                id: "deepseek-v3-2".into(),
                display_name: "DeepSeek V3.2".into(),
                context_window: Some(128),
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "deepseek-v4-1-flash".into(),
                display_name: "DeepSeek V4.1 Flash Free".into(),
                context_window: Some(128),
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "qwen-3-coder".into(),
                display_name: "Qwen 3 Coder".into(),
                context_window: Some(256),
                efforts: low_med_high(),
                default_effort: None,
            },
            AgentModelOption {
                id: "kimi-k2-5".into(),
                display_name: "Kimi K2.5".into(),
                context_window: Some(256),
                efforts: low_med_high(),
                default_effort: None,
            },
        ];
        oc.default_model_id = Some("big-pickle".into());
        oc.supports_plan_mode = true;
    }
    let host_id = HostId(s.selected_host_id.clone());
    s.store
        .set_host_agents(&host_id, agents, Some("opencode".into()));
    s.selected_instance_id = Some("opencode".into());
    s.selected_model_id = Some("big-pickle".into());
    s.selected_agent_label = "Big Pickle".into();
}

fn scene_model_picker_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    enrich_model_picker_sample(s);
    s.agent_picker_open = true;
    s.model_picker_tab = "opencode".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("medium".into());
}

fn scene_model_picker_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    enrich_model_picker_sample(s);
    s.agent_picker_open = true;
    s.model_picker_tab = "opencode".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("high".into());
    s.selected_plan_mode = true;
}

fn scene_sidebar_menu_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.sidebar_menu_open = true;
}

fn scene_sidebar_menu_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.workbench.open = false;
    s.sidebar_menu_open = true;
}

fn scene_new_thread_host_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.home_view = HomeView::NewThread;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.host_picker_open = true;
}

fn scene_new_thread_host_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.home_view = HomeView::NewThread;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.host_picker_open = true;
}

fn scene_new_thread_project_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.home_view = HomeView::NewThread;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.project_picker_open = true;
}

fn scene_settings_hsv_picker_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Appearance);
    s.select_theme_preset("chatgpt", false);
    s.toggle_appearance_color_picker(crate::state::AppearanceHexField::Accent, false);
}

fn scene_settings_hsv_picker_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::Appearance);
    s.select_theme_preset("chatgpt", true);
    s.toggle_appearance_color_picker(crate::state::AppearanceHexField::Accent, true);
}

fn scene_wave7_appearance_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Appearance);
    s.settings.appearance_advanced_open = true;
}

fn scene_wave7_appearance_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::Appearance);
    s.settings.appearance_advanced_open = true;
}

fn configure_wave7_work_shell_scene(s: &mut DesktopState) {
    use pigcode_protocol::{
        HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId, ThreadStatus,
    };
    use serde_json::json;

    let scope = "th_wave7_shell";
    let tid = ThreadId(scope.into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            pigcode_protocol::HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(RunId("run_w7_shell".into())),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-01T10:15:00Z",
        ThreadEventPayload::MessageUser {
            text: "检查项目离线构建并核对失败命令的单卡输出与退出码".into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        "2026-12-01T10:15:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "2026-12-01T10:15:01Z",
        ThreadEventPayload::Reasoning {
            text: "先核对工作区 Cargo.toml 并运行离线编译检查，若存在缺失符号或依赖错误则保留完整 stderr 与非零退出码，再确认 git 工作区状态。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:02Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "wave7-read-cargo".into(),
            tool_name: "Read".into(),
            summary: Some("Cargo.toml".into()),
            input: Some(json!({ "file_path": "Cargo.toml" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:02Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "wave7-read-cargo".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("[workspace]\nmembers = [\"crates/*\", \"apps/desktop\"]".into()),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:03Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "wave7-shell-fail".into(),
            tool_name: "Bash".into(),
            summary: Some("cargo check --offline -p pigcode-desktop".into()),
            input: Some(json!({ "command": "cargo check --offline -p pigcode-desktop" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:05Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "wave7-shell-fail".into(),
            tool_name: "Bash".into(),
            is_error: true,
            output: Some(
                "error[E0433]: failed to resolve: could not find `legacy_stub` in `crate::ui`\n  --> apps/desktop/src/ui/transcript.rs:142:5\nerror: could not compile `pigcode-desktop` due to 1 previous error\nexit code 1".into(),
            ),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:06Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "wave7-shell-ok".into(),
            tool_name: "Bash".into(),
            summary: Some("git status --short".into()),
            input: Some(json!({ "command": "git status --short" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:07Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "wave7-shell-ok".into(),
            tool_name: "Bash".into(),
            is_error: false,
            output: Some(
                " M apps/desktop/src/ui/transcript.rs\n M apps/desktop/src/ui/theme.rs".into(),
            ),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:09Z",
        ThreadEventPayload::MessageAssistant {
            text: "已完成离线检查：定位到 `legacy_stub` 残留引用导致 `exit code 1`，工作区仅改动了桌面端主题与消息流文件。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:15:10Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    let turns = s
        .store
        .timeline(&tid)
        .map(|tl| tl.projected_turns())
        .unwrap_or_default();
    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "离线构建与单卡 Shell 校验".into(),
            subtitle: "检查项目离线构建并核对失败命令的单卡输出与退出码".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();

    if let Some(turn) = turns.first() {
        let wkey = crate::ui::transcript::work_block_key(scope, &turn.key);
        s.transcript_block_expanded.insert(wkey, true);
        for entry in turn.grouped_work() {
            if let pigcode_client::WorkEntry::SummaryGroup { key, .. } = entry {
                let skey = crate::ui::transcript::summary_block_key(scope, &turn.key, &key);
                s.transcript_block_expanded.insert(skey, true);
            }
        }
    }
    s.transcript_block_expanded.insert(
        crate::ui::transcript::tool_block_key(scope, "wave7-shell-fail"),
        true,
    );
}

fn scene_wave7_work_shell_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave7_work_shell_scene(s);
}

fn scene_wave7_work_shell_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave7_work_shell_scene(s);
}

fn configure_wave7_user_menu_tooltip_scene(s: &mut DesktopState) {
    use pigcode_protocol::{
        CheckpointId, CheckpointPhase, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId,
        ThreadStatus,
    };

    let scope = "th_wave7_user_menu";
    let tid = ThreadId(scope.into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let prompt = "帮我分析一下当前项目";
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            pigcode_protocol::HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(RunId("run_w7_menu".into())),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-01T10:02:00Z",
        ThreadEventPayload::MessageUser {
            text: prompt.into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        "2026-12-01T10:02:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "2026-12-01T10:02:01Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_w7_base".into()),
            phase: CheckpointPhase::Baseline,
            label: Some("分析前".into()),
        },
    );
    push(
        "2026-12-01T10:02:03Z",
        ThreadEventPayload::MessageAssistant {
            text: "当前工作区是一个以 **Rust + Rune** 原生 GPU 桌面端为核心的多端 Agent 工程：\n\n- `crates/pigcode-protocol`：统一协议与事件类型定义\n- `crates/pigcode-host`：本机守护进程、PTY 会话与远程盲转中继桥接\n- `apps/desktop`：原生 Rune 桌面端（支持流式气泡飞入、单卡 Shell 输出与完整文本选择）\n\n悬停任意图标按钮可查看即时文字提示，悬停或右键用户气泡可展开操作菜单。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:02:04Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_w7_final".into()),
            phase: CheckpointPhase::Final,
            label: Some("项目结构分析完成".into()),
        },
    );
    push(
        "2026-12-01T10:02:04Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: Some(CheckpointId("cp_w7_final".into())),
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "项目结构与架构分析".into(),
            subtitle: prompt.into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.workbench.diff_file_count = 0;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();

    s.user_message_menu = Some(crate::state::UserMessageMenuState {
        message_key: "turn-user-1".into(),
        anchor_key: "user-menu-turn-user-1".into(),
        body: prompt.into(),
        timestamp_label: "今天, 10:02".into(),
        checkpoint_id: Some("cp_w7_base".into()),
        user_seq: Some(1),
        fork_through_seq: None,
        skill_refs: Vec::new(),
    });
    s.force_tooltip_key = Some("turn-answer-run:run_w7_menu-copy-btn".into());
}

fn scene_wave7_user_menu_tooltip_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave7_user_menu_tooltip_scene(s);
}

fn scene_wave7_user_menu_tooltip_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave7_user_menu_tooltip_scene(s);
}

fn configure_wave8_streaming_scene(s: &mut DesktopState, show_command_preview: bool) {
    use chrono::{Duration, Utc};
    use pigcode_protocol::{
        DeltaKind, HostEvent, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId,
        ThreadStatus,
    };
    use serde_json::json;

    let scope = if show_command_preview {
        "th_wave8_command"
    } else {
        "th_wave8_marquee"
    };
    let tid = ThreadId(scope.into());
    let rid = RunId("run_w8_stream".into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let started_ts =
        (Utc::now() - Duration::seconds(if show_command_preview { 12 } else { 11 })).to_rfc3339();
    let now_ts = Utc::now().to_rfc3339();
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(rid.clone()),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        &started_ts,
        ThreadEventPayload::MessageUser {
            text: "帮我分析一下当前项目".into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        &started_ts,
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        &started_ts,
        ThreadEventPayload::MessageAssistant {
            text: "I'll analyze the current project. Let me start by exploring the directory structure.".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        &now_ts,
        ThreadEventPayload::ToolStarted {
            tool_id: "w8-cmd-1".into(),
            tool_name: "Bash".into(),
            summary: Some("List files in workspace root".into()),
            input: Some(json!({ "command": "ls -la" })),
            parent_tool_use_id: None,
        },
    );
    push(
        &now_ts,
        ThreadEventPayload::ToolCompleted {
            tool_id: "w8-cmd-1".into(),
            tool_name: "Bash".into(),
            is_error: false,
            output: Some("total 0\n.DS_Store".into()),
            parent_tool_use_id: None,
        },
    );

    if show_command_preview {
        push(
            &now_ts,
            ThreadEventPayload::Reasoning {
                text: "Let me look at what demo5/demo6 etc contain briefly to characterize the workspace.".into(),
                parent_tool_use_id: None,
            },
        );
        push(
            &now_ts,
            ThreadEventPayload::ToolStarted {
                tool_id: "w8-cmd-2".into(),
                tool_name: "Bash".into(),
                summary: Some("Peek at sibling demo directories".into()),
                input: Some(json!({ "command": "ls -la ../demo5 ../demo6" })),
                parent_tool_use_id: None,
            },
        );
        push(
            &now_ts,
            ThreadEventPayload::ToolCompleted {
                tool_id: "w8-cmd-2".into(),
                tool_name: "Bash".into(),
                is_error: false,
                output: Some("demo5: index.html\ndemo6: index.html".into()),
                parent_tool_use_id: None,
            },
        );
    } else {
        // Active streaming reasoning line overflowing the marquee viewport with soft left/right fade.
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadDelta {
                thread_id: tid.clone(),
                run_id: rid.clone(),
                revision: 1,
                kind: DeltaKind::Reasoning,
                delta: "Let me look at what demo5/demo6 etc contain briefly to characterize the workspace - that helps give useful analysis rather than just \"it's empty\".".into(),
                tool_id: None,
            },
        );
    }

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "帮我分析一下当前项目".into(),
            subtitle: "帮我分析一下当前项目".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Running,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.workbench.diff_file_count = 0;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();
}

fn scene_wave8_marquee_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave8_streaming_scene(s, false);
}

fn scene_wave8_marquee_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave8_streaming_scene(s, false);
}

fn scene_wave8_command_preview_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave8_streaming_scene(s, true);
}

fn scene_wave8_command_preview_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave8_streaming_scene(s, true);
}

fn configure_wave8_clean_bubble_scene(s: &mut DesktopState) {
    use pigcode_protocol::{
        HostEvent, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId, ThreadStatus,
    };
    use serde_json::json;

    let scope = "th_wave8_clean";
    let tid = ThreadId(scope.into());
    let rid = RunId("run_w8_clean".into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(rid.clone()),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-01T10:00:00Z",
        ThreadEventPayload::MessageUser {
            text: "帮我分析一下当前项目".into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        "2026-12-01T10:00:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "2026-12-01T10:00:12Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w8-clean-read".into(),
            tool_name: "Read".into(),
            summary: Some("README.md".into()),
            input: Some(json!({ "file_path": "README.md" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:00:13Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w8-clean-read".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("# Pigcode".into()),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:01:26Z",
        ThreadEventPayload::MessageAssistant {
            text: "## Pigcode 项目分析\n\n### 一、项目是什么\n\n一句话：基于 **Rust + Rune** 原生 GPU 渲染架构的本地优先多主机 Agent 工作台，支持本机守护进程、远程盲转中继以及端到端加密会话同步。\n\n| 维度 | 现状 |\n| --- | --- |\n| 桌面端 | `apps/desktop`（Rust + Rune GPU 原生壳，支持单行跑马灯与流畅切换动效） |\n| 核心协议 | `crates/pigcode-protocol`（统一 RPC / 事件投影与 Schema 定义） |\n| 本机守护 | `crates/pigcode-host`（Agent 运行时、PTY 终端与检查点管理） |\n| 手机端 | `apps/mobile`（Flutter 远程协同与审批） |".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-01T10:01:27Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "帮我分析一下当前项目".into(),
            subtitle: "帮我分析一下当前项目".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.workbench.diff_file_count = 0;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();
}

fn scene_wave8_clean_bubble_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave8_clean_bubble_scene(s);
}

fn scene_wave8_clean_bubble_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave8_clean_bubble_scene(s);
}

fn scene_wave9_marquee_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave8_streaming_scene(s, false);
}

fn scene_wave9_marquee_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave8_streaming_scene(s, false);
}

fn configure_wave9_markdown_scene(s: &mut DesktopState) {
    use pigcode_protocol::{
        HostEvent, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId, ThreadStatus,
    };
    use serde_json::json;

    let scope = "th_wave9_markdown";
    let tid = ThreadId(scope.into());
    let rid = RunId("run_w9_md".into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(rid.clone()),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-02T09:00:00Z",
        ThreadEventPayload::MessageUser {
            text: "总结桌面端 Markdown 排版、语法高亮与字体打包方案".into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        "2026-12-02T09:00:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "2026-12-02T09:00:04Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w9-read-theme".into(),
            tool_name: "Read".into(),
            summary: Some("apps/desktop/src/ui/theme.rs".into()),
            input: Some(json!({ "file_path": "apps/desktop/src/ui/theme.rs" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T09:00:05Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w9-read-theme".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("pub struct CodeSyntaxPalette".into()),
            parent_tool_use_id: None,
        },
    );

    let rich_md = "\
# 排版与语法高亮对齐摘要

已完成 **InterVariable**（可变字重 `440/530/600/670`）与 `OpenMono` 内置打包，并将 `transcript_markdown_style` 对齐至 OpenCode 规范：

- 行内代码与正文保持 `1.0x` 等高并锁定 `530` 字重，嵌套列表缩进 `16 / 28px`
  - [x] 内置 OFL 字体并自动回退系统中文（PingFang SC / 思源黑体）

> 未着色代码基底采用中性灰（Light `#6F6F6F` / Dark `#A0A0A0`），与 13 色语法高亮保持平衡对比。

## 核心代码实现

```rust
// Syncs OpenCode 13-token syntax palette & variable weights
#[must_use]
pub fn build_markdown_theme(dark: bool, width: f32) -> SyntaxConfig {
    let retries: usize = 3;
    let family = \"OpenMono\";
    SyntaxConfig::new(dark, width.max(240.0), family, retries)
}
```

### 规范参数对照表

| 模块 | 对齐参数 | 效果说明 |
| --- | --- | --- |
| 行内与列表 | `inline_code_font(1.0, 530.0)` / `list(32, 8)` | 与 `14px` 正文齐平，外置项目符号与 `0.5px` 引用边栏 |
| 代码与表格 | `code_margin(12, 24)` / `table_margin(12, 16)` | 13 色语法高亮与零投影自适应折行表格 |";

    push(
        "2026-12-02T09:00:18Z",
        ThreadEventPayload::MessageAssistant {
            text: rich_md.into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T09:00:18Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "Markdown 排版与字体方案".into(),
            subtitle: "已完成 InterVariable 与 13 色语法高亮对齐".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.workbench.diff_file_count = 0;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();
}

fn scene_wave9_markdown_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave9_markdown_scene(s);
}

fn scene_wave9_markdown_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave9_markdown_scene(s);
}

fn configure_wave10_alignment_scene(s: &mut DesktopState, expand_showcase_items: bool) {
    use pigcode_protocol::{
        HostEvent, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId, ThreadStatus,
    };
    use serde_json::json;

    let scope = "th_wave10_align";
    let tid = ThreadId(scope.into());
    let rid = RunId("run_w10_align".into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(rid.clone()),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-02T10:00:00Z",
        ThreadEventPayload::MessageUser {
            text: "对齐全端表面色、活动标签填充、折叠思考与 Markdown 样式".into(),
            attachments: Vec::new(),

            skill_refs: Vec::new(),
        },
    );
    push(
        "2026-12-02T10:00:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    // Group item 1: Reasoning #1 (stays default-collapsed as `🧠 思考 · 检查主题与表格边框 >`)
    push(
        "2026-12-02T10:00:02Z",
        ThreadEventPayload::Reasoning {
            text: "**检查主题与表格边框**\n确认 `table_frame` 切换至 `code_inset_bg` 后在浅色与深色下都无投影。".into(),
            parent_tool_use_id: None,
        },
    );
    // Group item 2: Read tool
    push(
        "2026-12-02T10:00:03Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w10-read-theme".into(),
            tool_name: "Read".into(),
            summary: Some("apps/desktop/src/ui/theme.rs".into()),
            input: Some(json!({ "file_path": "apps/desktop/src/ui/theme.rs" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T10:00:03Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w10-read-theme".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("pub surface_active: Color".into()),
            parent_tool_use_id: None,
        },
    );
    // Group item 3: Reasoning #2 (explicitly expanded in showcase snap to demonstrate muted Markdown + inline code)
    push(
        "2026-12-02T10:00:05Z",
        ThreadEventPayload::Reasoning {
            text: "**核对 Surface 与 Ink 层次**\n将 `surface_active` 对齐至 `cv_user_fill`（`#F2F2F2` / `#2E2E2E`），同时在展开思考内使用静谧灰 `cv_subtle` 渲染 Markdown 与行内代码芯片。".into(),
            parent_tool_use_id: None,
        },
    );
    // Group item 4: Shell ok (explicitly expanded in showcase snap to demonstrate `#FAFAFA`/`#242424` r=8 0.5px card)
    push(
        "2026-12-02T10:00:07Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w10-shell-ok".into(),
            tool_name: "Bash".into(),
            summary: Some("cargo test -p pigcode-desktop".into()),
            input: Some(json!({ "command": "cargo test -p pigcode-desktop" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T10:00:08Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w10-shell-ok".into(),
            tool_name: "Bash".into(),
            is_error: false,
            output: Some("test result: ok. 39 passed; 0 failed".into()),
            parent_tool_use_id: None,
        },
    );
    // Group item 5: Failed Shell (stays default-collapsed even on error inside SummaryGroup!)
    push(
        "2026-12-02T10:00:09Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w10-shell-err".into(),
            tool_name: "Bash".into(),
            summary: Some("cargo check --offline".into()),
            input: Some(json!({ "command": "cargo check --offline" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T10:00:10Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w10-shell-err".into(),
            tool_name: "Bash".into(),
            is_error: true,
            output: Some("error: failed to select a version\nexit code 101".into()),
            parent_tool_use_id: None,
        },
    );
    // Group item 6: Failed generic tool (also default-collapsed even on error inside SummaryGroup!)
    push(
        "2026-12-02T10:00:11Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "w10-browser-err".into(),
            tool_name: "browser_navigate".into(),
            summary: Some("https://opencode.ai/docs".into()),
            input: Some(json!({ "url": "https://opencode.ai/docs" })),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T10:00:11Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "w10-browser-err".into(),
            tool_name: "browser_navigate".into(),
            is_error: true,
            output: Some("ERR_CONNECTION_REFUSED".into()),
            parent_tool_use_id: None,
        },
    );

    let answer_md = "\
已完成全端表面色、活动标签与 Markdown 对齐，参考 [OpenCode Theme](https://opencode.ai) 规范：

- [x] `surface_active` 统一四处活动标签与消息气泡（`#F2F2F2` / `#2E2E2E`）
- [ ] 待视觉复核后进入下一阶段

> 引用块内的行内代码 `code_inset_bg` 自动继承静谧灰，与正文形成清晰层级。

```rust
pub fn active_pill_fill(dark: bool) -> &'static str {
    if dark { \"#2E2E2E\" } else { \"#F2F2F2\" }
}
```

| 表面角色 | Light / Dark | 适用组件 |
| --- | --- | --- |
| `surface_active` | `#F2F2F2` / `#2E2E2E` | 侧栏会话行、会话/工作台/终端活动标签、用户气泡 |
| `code_inset_bg` | `#FAFAFA` / `#242424` | 展开命令卡片（`0.5px` 细边）与 Markdown 表格外框 |";

    push(
        "2026-12-02T10:00:16Z",
        ThreadEventPayload::MessageAssistant {
            text: answer_md.into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-02T10:00:16Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "Wave 10 视觉与表面色对齐".into(),
            subtitle: "已完成 surface_active 与静谧思考 Markdown 对齐".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = true;
    s.workbench.width = 276.0;
    s.workbench.rendered_width = 276.0;
    s.workbench.select_tab("tab:files");
    s.terminal_drawer_open = true;
    s.terminal_drawer_frac = 0.16;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_block_expanded.clear();

    // Open WorkHeader + SummaryGroup so inner items are visible.
    s.transcript_block_expanded.insert(
        crate::ui::transcript::work_block_key(scope, "run:run_w10_align"),
        true,
    );
    s.transcript_block_expanded.insert(
        crate::ui::transcript::summary_block_key(scope, "run:run_w10_align", "group-reasoning-3"),
        true,
    );
    if expand_showcase_items {
        // Expand Reasoning #2 (seq=6) + Shell ok (`w10-shell-ok`) while leaving Reasoning #1 &
        // both error tools collapsed to showcase both default-collapsed rows & expanded cards!
        s.transcript_block_expanded.insert(
            crate::ui::transcript::reasoning_block_key(scope, "run:run_w10_align", "reasoning-6"),
            true,
        );
        s.transcript_block_expanded.insert(
            crate::ui::transcript::tool_block_key(scope, "w10-shell-ok"),
            true,
        );
    }
}

fn scene_wave10_alignment_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave10_alignment_scene(s, true);
}

fn scene_wave10_alignment_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave10_alignment_scene(s, true);
}

fn scene_wave10_markdown_light(s: &mut DesktopState) {
    scene_wave10_alignment_light(s);
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.transcript_stick_bottom = true;
}

fn scene_wave10_markdown_dark(s: &mut DesktopState) {
    scene_wave10_alignment_dark(s);
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.transcript_stick_bottom = true;
}

fn scene_wave11_polish_light(s: &mut DesktopState) {
    scene_wave10_alignment_light(s);
}

fn scene_wave11_polish_dark(s: &mut DesktopState) {
    scene_wave10_alignment_dark(s);
}

fn configure_wave13_nav_docked_scene(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.workbench.open = false;
    s.workbench.maximized = false;
    s.terminal_drawer_open = false;
    s.thread_details_open = true;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_follow_bottom = false;
    s.transcript_at_bottom_exact
        .store(false, std::sync::atomic::Ordering::Relaxed);
    s.main_col_width = 1132.0;
    s.transcript_stage_width = 844.0;
    // Expand Turn 1's accurate per-turn FileSummary (`改了 1 个文件 +3 -1`), while read-only
    // Turn 2 renders NO FileSummary even though workbench has sample dirty diff stats.
    s.transcript_block_expanded
        .insert("files:th_showcase:run:run_sample_1".into(), true);
    // Add two follow-up user messages below Turn 2 so the left minimap shows a 4-turn fisheye
    // staircase while Turn 1 (with FileSummary) and read-only Turn 2 (no FileSummary) sit on screen.
    s.composer.messages.push(crate::composer::SentMessage {
        kb_mentions: Vec::new(),
        id: 2,
        text: "顺便检查下工作台最后标签页关闭后的面板状态".into(),
        pills: Vec::new(),
        attachments: Vec::new(),
        skill_refs: Vec::new(),
    });
    s.composer.messages.push(crate::composer::SentMessage {
        kb_mentions: Vec::new(),
        id: 3,
        text: "把新标签页启动器的网格间距再收紧一点".into(),
        pills: Vec::new(),
        attachments: Vec::new(),
        skill_refs: Vec::new(),
    });
    s.bookmarked_turns
        .insert(("th_showcase".into(), "run:run_sample_1".into()));
    s.turn_nav_active_idx = 0;
    s.force_turn_nav_preview_idx = Some(0);
}

fn scene_wave13_nav_docked_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave13_nav_docked_scene(s);
}

fn scene_wave13_nav_docked_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave13_nav_docked_scene(s);
}

fn configure_wave13_workbench_newtab_scene(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.terminal_drawer_open = false;
    s.thread_details_open = false;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.workbench.open = true;
    s.workbench.maximized = false;
    s.workbench.width = 460.0;
    s.workbench.rendered_width = 460.0;
    s.workbench.tabs.clear();
    s.workbench.active_tab_id = None;
    s.workbench.recently_closed = vec![crate::state::WorkbenchTab {
        id: "tab:diff".into(),
        kind: crate::state::WorkbenchTabKind::Diff,
        title: "改动".into(),
        badge: Some("3".into()),
        closable: true,
        preview: false,
    }];
    s.workbench.open_new_tab();
}

fn scene_wave13_workbench_newtab_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave13_workbench_newtab_scene(s);
}

fn scene_wave13_workbench_newtab_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave13_workbench_newtab_scene(s);
}

fn configure_wave14_files_syntax_scene(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.terminal_drawer_open = false;
    s.thread_details_open = false;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.workbench.open = true;
    s.workbench.maximized = false;
    // Stretched well past the old 680px cap (`780px` at 1440x920) while keeping the transcript visible.
    s.workbench.width = 780.0;
    s.workbench.rendered_width = 780.0;
    s.workbench.active_tab_id = Some("tab:files".into());
    s.workbench.files.explorer_open = true;
    s.workbench.files.explorer_width = 232.0;
    s.workbench.files.reveal_dir("crates/pigcode-client/src");
    s.workbench
        .files
        .select_file("crates/pigcode-client/src/timeline.rs");
    s.workbench.files.wrap_lines = Some(false);
    s.workbench.files.selected_lines = Some((12, 18));
    s.workbench.files.find_open = true;
    s.workbench.files.find_query.replace_text("pub");
    s.workbench.files.find_active_idx = 0;
    // Guarantee deterministic Git `M` status indicators in the tree regardless of repo cleanliness.
    let has_timeline = s
        .workbench
        .diff_state
        .files()
        .iter()
        .any(|f| f.new_path.as_deref() == Some("crates/pigcode-client/src/timeline.rs"));
    if !has_timeline {
        let patch = "\
diff --git a/Cargo.toml b/Cargo.toml
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -1,2 +1,2 @@
 [workspace]
-resolver = \"2\"
+resolver = \"3\"
diff --git a/crates/pigcode-client/src/timeline.rs b/crates/pigcode-client/src/timeline.rs
--- a/crates/pigcode-client/src/timeline.rs
+++ b/crates/pigcode-client/src/timeline.rs
@@ -1,2 +1,2 @@
-// old
+// updated
";
        s.workbench.apply_patch_text(patch, false);
    }
}

fn scene_wave14_files_syntax_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave14_files_syntax_scene(s);
}

fn scene_wave14_files_syntax_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave14_files_syntax_scene(s);
}

fn configure_wave14_files_markdown_scene(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.terminal_drawer_open = false;
    s.thread_details_open = false;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.workbench.open = true;
    s.workbench.maximized = false;
    s.workbench.width = 780.0;
    s.workbench.rendered_width = 780.0;
    s.workbench.active_tab_id = Some("tab:files".into());
    s.workbench.files.explorer_open = true;
    s.workbench.files.explorer_width = 216.0;
    s.workbench.files.find_open = false;
    s.workbench.files.markdown_preview = true;
    s.workbench.files.select_file("README.md");
}

fn scene_wave14_files_markdown_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave14_files_markdown_scene(s);
}

fn scene_wave14_files_markdown_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave14_files_markdown_scene(s);
}

fn configure_wave15_file_edit_diff_scene(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.sidebar_open = true;
    s.terminal_drawer_open = false;
    s.thread_details_open = false;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    // Expand Turn 1's FileSummary on the left transcript so file-row + 审查 jump affordance is visible.
    s.transcript_stick_bottom = false;
    s.transcript_follow_bottom = false;
    s.transcript_block_expanded
        .insert("files:th_showcase:run:run_sample_1".into(), true);

    s.workbench.open = true;
    s.workbench.maximized = false;
    s.workbench.width = 760.0;
    s.workbench.rendered_width = 760.0;

    let rel = "crates/pigcode-protocol/src/lib.rs";
    s.workbench.files.reveal_dir("crates/pigcode-protocol/src");
    s.workbench.open_file_preview(rel, true);
    let tab_id = format!("tab:file:{rel}");
    s.workbench.select_tab(&tab_id);
    if s.workbench.files.start_editing(rel) {
        if let Some(draft) = s.workbench.files.drafts.get_mut(rel) {
            let mut next = String::from("// Wave 15 inline syntax-highlighted edit draft\n");
            next.push_str(&draft.original);
            draft.edit.replace_text(&next);
            draft.edit.set_caret(next.find('\n').unwrap_or(0));
            draft.edit.focused = false;
        }
        s.workbench.files.sync_draft_dirty(rel);
        // Exercise the dirty-tab confirmation above the live syntax editor.
        s.workbench.files.pending_close_dirty_tab = Some(tab_id);
    }
}

fn scene_wave15_file_edit_diff_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave15_file_edit_diff_scene(s);
}

fn scene_wave15_file_edit_diff_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave15_file_edit_diff_scene(s);
}

/// Synthesizes a crisp, deterministic monochrome/accent UI mockup PNG via `ClipboardImage::from_rgba`
/// so Wave 16 snapshots and tests render real, high-contrast decoded images without external fixtures.
fn make_demo_ui_png(width: u32, height: u32, variant: u8) -> Arc<[u8]> {
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let (bg, panel, border, accent, bar) = match variant {
        0 => (
            [246, 246, 247, 255],
            [255, 255, 255, 255],
            [218, 220, 224, 255],
            [28, 29, 32, 255],
            [92, 134, 214, 255],
        ),
        1 => (
            [24, 25, 28, 255],
            [36, 38, 43, 255],
            [62, 65, 72, 255],
            [236, 238, 242, 255],
            [74, 178, 128, 255],
        ),
        2 => (
            [30, 31, 34, 255],
            [42, 44, 49, 255],
            [72, 74, 80, 255],
            [220, 172, 92, 255],
            [118, 152, 230, 255],
        ),
        _ => (
            [242, 243, 246, 255],
            [252, 252, 253, 255],
            [208, 211, 216, 255],
            [56, 59, 66, 255],
            [184, 92, 92, 255],
        ),
    };
    let set_px = |buf: &mut [u8], x: u32, y: u32, c: [u8; 4]| {
        if x < width && y < height {
            let i = ((y * width + x) as usize) * 4;
            buf[i..i + 4].copy_from_slice(&c);
        }
    };
    for y in 0..height {
        for x in 0..width {
            set_px(&mut rgba, x, y, bg);
        }
    }
    let pad = (width.min(height) / 14).max(6);
    let top_h = (height / 8).max(16);
    let side_w = (width / 4).max(28);
    // Top window chrome bar
    for y in pad..(pad + top_h).min(height - pad) {
        for x in pad..(width - pad) {
            set_px(&mut rgba, x, y, panel);
        }
    }
    // Left sidebar card + main content panel
    let body_top = (pad + top_h + 6).min(height - pad);
    for y in body_top..(height - pad) {
        for x in pad..(width - pad) {
            let is_border = x == pad
                || x + 1 == width - pad
                || y == body_top
                || y + 1 == height - pad
                || x == pad + side_w;
            set_px(&mut rgba, x, y, if is_border { border } else { panel });
        }
    }
    // Sidebar placeholder rows & main content bars
    let mut ry = body_top + 14;
    for row_i in 0..5u32 {
        let bar_h = 8u32.min(height.saturating_sub(ry + pad));
        if bar_h < 3 {
            break;
        }
        let col = if row_i == 1 { bar } else { border };
        for y in ry..(ry + bar_h) {
            for x in (pad + 10)..(pad + side_w - 10).min(width - pad) {
                set_px(&mut rgba, x, y, col);
            }
        }
        let content_x0 = pad + side_w + 16;
        let span = ((width.saturating_sub(content_x0 + pad + 12)) * (5 - (row_i % 3))) / 5;
        let main_col = if row_i == 0 {
            accent
        } else if row_i == 2 {
            bar
        } else {
            border
        };
        for y in ry..(ry + bar_h + 2).min(height - pad - 4) {
            for x in content_x0..(content_x0 + span).min(width - pad - 4) {
                set_px(&mut rgba, x, y, main_col);
            }
        }
        ry += 24;
    }
    let img = rune::ClipboardImage::from_rgba(width, height, &rgba)
        .expect("demo UI mockup PNG must encode cleanly");
    Arc::from(img.png())
}

fn configure_wave16_attachments_scene(s: &mut DesktopState, open_lightbox: bool) {
    use pigcode_protocol::{
        AttachmentId, HostEvent, HostId, ImageAttachmentRef, RunId, ThreadEvent,
        ThreadEventPayload, ThreadId, ThreadStatus,
    };

    let scope = "th_wave16_attach";
    let tid = ThreadId(scope.into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());

    let png_spec = make_demo_ui_png(480, 320, 0);
    let png_dark = make_demo_ui_png(280, 220, 1);
    let png_term = make_demo_ui_png(280, 220, 2);
    let png_draft_1 = make_demo_ui_png(240, 180, 3);
    let png_draft_2 = make_demo_ui_png(240, 180, 1);

    let att_spec = ImageAttachmentRef {
        id: AttachmentId("att_w16_spec".into()),
        mime_type: "image/png".into(),
        file_name: "ui-layout-spec.png".into(),
        size_bytes: png_spec.len() as u64,
        width: Some(480),
        height: Some(320),
    };
    let att_dark = ImageAttachmentRef {
        id: AttachmentId("att_w16_dark".into()),
        mime_type: "image/png".into(),
        file_name: "dark-palette.png".into(),
        size_bytes: png_dark.len() as u64,
        width: Some(280),
        height: Some(220),
    };
    let att_term = ImageAttachmentRef {
        id: AttachmentId("att_w16_term".into()),
        mime_type: "image/png".into(),
        file_name: "terminal-grid.png".into(),
        size_bytes: png_term.len() as u64,
        width: Some(280),
        height: Some(220),
    };

    let img_spec = s.cache_canonical_attachment_bytes(&att_spec.id.0, Arc::clone(&png_spec));
    let img_dark = s.cache_canonical_attachment_bytes(&att_dark.id.0, Arc::clone(&png_dark));
    let img_term = s.cache_canonical_attachment_bytes(&att_term.id.0, Arc::clone(&png_term));

    let mut seq = 0u64;
    let mut push = |run_id: &str, ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(RunId(run_id.into())),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    // Turn 1: User prompt + single crisp attached screenshot.
    push(
        "run_w16_1",
        "2026-12-02T11:00:00Z",
        ThreadEventPayload::MessageUser {
            text: "帮我核对这张桌面工作台布局草图，确认顶部栏与右侧面板的边距是否符合 RFC 04"
                .into(),
            attachments: vec![att_spec.clone()],

            skill_refs: Vec::new(),
        },
    );
    push(
        "run_w16_1",
        "2026-12-02T11:00:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "run_w16_1",
        "2026-12-02T11:00:06Z",
        ThreadEventPayload::MessageAssistant {
            text: "已核对 `ui-layout-spec.png`：\n\n- 顶部磨砂标题栏高度 `40px` 与外环 `6px` 边距符合 RFC 04；\n- 内容区统一圆角 `12px` + `0.5px` 发丝线无投影，层级清晰。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "run_w16_1",
        "2026-12-02T11:00:06Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    // Turn 2: Pure-image message (empty text + 2 thumbnails -> 84x84 wrapped tiles + `2 张图片` Turn Navigator fallback).
    push(
        "run_w16_2",
        "2026-12-02T11:02:00Z",
        ThreadEventPayload::MessageUser {
            text: String::new(),
            attachments: vec![att_dark, att_term],

            skill_refs: Vec::new(),
        },
    );
    push(
        "run_w16_2",
        "2026-12-02T11:02:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "run_w16_2",
        "2026-12-02T11:02:04Z",
        ThreadEventPayload::MessageAssistant {
            text: "收到两张暗色主题对比截图，终端网格字符间距与发丝线对比度均已对齐。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "run_w16_2",
        "2026-12-02T11:02:04Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "核对桌面端布局草图与图片附件".into(),
            subtitle: "已核对 ui-layout-spec.png 与暗色对比截图".into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.sidebar_open = true;
    s.workbench.open = false;
    s.workbench.maximized = false;
    s.terminal_drawer_open = false;
    s.thread_details_open = false;
    s.thread_details_popover_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;
    s.transcript_follow_bottom = false;

    // Stage 2 pending images in the composer preview strip with × remove buttons.
    assert!(s.attach_image_bytes("diff-baseline.png".into(), png_draft_1));
    assert!(s.attach_image_bytes("pasted-image.png".into(), png_draft_2));
    s.composer
        .edit
        .replace_text("再帮我看看这两张新截的 Diff 对比图");
    s.composer.edit.focused = false;
    s.composer.sync_after_change();

    // Synchronously wait for every decoded handle so headless `--snap` paints crisp pixels on frame 1.
    let _ = img_spec.wait().ok();
    let _ = img_dark.wait().ok();
    let _ = img_term.wait().ok();
    for img in s.composer_image_handles.values() {
        let _ = img.wait().ok();
    }

    if open_lightbox {
        s.window_size = [1440.0, 920.0];
        s.open_image_lightbox(att_spec.file_name, img_spec);
    }
}

fn scene_wave16_attachments_composer_bubble_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    configure_wave16_attachments_scene(s, false);
    s.composer_attach_menu_open = true;
}

fn scene_wave16_attachments_composer_bubble_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave16_attachments_scene(s, false);
}

fn scene_wave16_attachments_lightbox_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    configure_wave16_attachments_scene(s, true);
}

fn scene_m3_settings_mcp_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Mcp);
}

fn scene_m3_settings_mcp_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::Mcp);
}

fn scene_settings_browser_use_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::BrowserUse);
    s.settings.cef_runtime_ready = true;
}

fn scene_settings_browser_use_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::BrowserUse);
    s.settings.cef_runtime_ready = true;
}

fn scene_settings_browser_use_advanced_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::BrowserUse);
    s.settings.cef_runtime_ready = true;
    s.settings.browser_default_browser_menu_open = true;
}

fn scene_settings_computer_use_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::ComputerUse);
}

fn scene_settings_computer_use_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::ComputerUse);
}

fn scene_m3_settings_mcp_editor_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Mcp);
    s.open_mcp_edit_modal("mcp_managed_linear");
}

fn scene_m3_settings_skills_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Skills);
}

fn scene_m3_settings_skills_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::Skills);
}

fn scene_m3_settings_skills_editor_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Skills);
    s.open_skill_detail("project-agents:tdd-workflow");
}

fn configure_m3_composer_dollar_skills(s: &mut DesktopState, dark: bool) {
    use pigcode_protocol::{
        HostEvent, HostId, RunId, SkillRef, ThreadEvent, ThreadEventPayload, ThreadId, ThreadStatus,
    };

    if dark {
        scene_active_thread_dark(s);
    } else {
        scene_active_thread_light(s);
    }

    let scope = "th_m3_dollar_skills";
    let tid = ThreadId(scope.into());
    let host_id_str = s.selected_host_id.clone();
    let host_id = HostId(host_id_str.clone());
    let user_prompt = "为 MCP 能力插件编写单元与集成测试，确保密钥不落明文";
    let mut seq = 0u64;
    let mut push = |ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq,
                    thread_id: tid.clone(),
                    run_id: Some(RunId("run_m3_skills".into())),
                    created_at: ts.into(),
                    payload,
                },
            },
        );
    };

    push(
        "2026-12-03T10:15:00Z",
        ThreadEventPayload::MessageUser {
            text: user_prompt.into(),
            attachments: Vec::new(),
            skill_refs: vec![
                SkillRef {
                    id: "project-agents:tdd-workflow".into(),
                    name: "tdd-workflow".into(),
                },
                SkillRef {
                    id: "managed-global:rust-review".into(),
                    name: "rust-review".into(),
                },
            ],
        },
    );
    push(
        "2026-12-03T10:15:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        "2026-12-03T10:15:04Z",
        ThreadEventPayload::MessageAssistant {
            text: "已按 `$tdd-workflow` 与 `$rust-review` 规范完成检查与测试覆盖：\n\n- **秘密封装**：所有 `envSecrets` / `headerSecrets` 均以 `local:v1:` 密文落盘，RPC 返回仅暴露键名清单。\n- **作用域合并**：`项目托管 > 全局托管 > 外部发现`，并在配置冲突时输出诊断提示。\n- **验证结果**：`cargo test -p pigcode-desktop` 全部通过，无明文泄漏风险。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        "2026-12-03T10:15:05Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: None,
        },
    );

    s.live_mode = true;
    s.threads.insert(
        0,
        crate::state::ThreadDisplay {
            id: scope.into(),
            project_id: "proj_pigcode".into(),
            host_id: host_id_str,
            title: "M3 能力插件测试与审计".into(),
            subtitle: user_prompt.into(),
            time_label: "刚刚".into(),
            agent_id: "claude".into(),
            instance_id: Some("claude".into()),
            agent_name: "Claude Code".into(),
            worktree_id: None,
            worktree_branch: Some("main".into()),
            status: ThreadStatus::Idle,
            pinned: false,
            archived: false,
            unread: false,
            updated_rank: 0,
        },
    );
    s.home_view = HomeView::Thread(scope.into());
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.transcript_stick_bottom = false;

    s.composer.pending_skills.clear();
    s.composer.push_pending_skill(SkillRef {
        id: "project-agents:tdd-workflow".into(),
        name: "tdd-workflow".into(),
    });
    s.composer.edit.replace_text("请顺便检查迁移脚本 $");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer.sync_after_change();
}

fn scene_m3_composer_dollar_skills_light(s: &mut DesktopState) {
    configure_m3_composer_dollar_skills(s, false);
}

fn scene_m3_composer_dollar_skills_dark(s: &mut DesktopState) {
    configure_m3_composer_dollar_skills(s, true);
}

fn scene_m3_settings_agents_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
}

fn scene_m3_settings_agents_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.open_settings(SettingsSection::Agents);
}

fn scene_m3_settings_custom_acp_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.open_custom_acp_create();
    s.settings
        .custom_acp
        .display_name_edit
        .replace_text("Codex Internal ACP");
    s.settings.custom_acp.command_edit.replace_text("npx");
    s.settings
        .custom_acp
        .args_edit
        .replace_text("-y @zed-industries/codex-acp");
    s.settings.custom_acp.env_rows = vec![
        crate::state::SecretKvRow::new(1, "RUST_LOG", "info", false, false),
        crate::state::SecretKvRow::new(2, "OPENAI_API_KEY", "", true, true),
    ];
    s.settings.custom_acp.next_env_id = 3;
    s.probe_custom_acp_draft();
}

fn scene_m3_settings_custom_acp_dark(s: &mut DesktopState) {
    scene_m3_settings_custom_acp_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_rfc06_agents_detail_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.select_agent_instance("claude-glm");
    s.probe_agent_instance("claude-glm");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_rfc06_agents_detail_dark(s: &mut DesktopState) {
    scene_rfc06_agents_detail_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_per_instance_auth_antigravity_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.open_add_agent_wizard();
    s.select_new_instance_provider(crate::state::MultiInstanceProvider::Antigravity);
    s.settings
        .new_instance_draft
        .display_name_edit
        .replace_text("Antigravity · 工作");
    s.settings
        .new_instance_draft
        .instance_id_edit
        .replace_text("antigravity-work");
    s.settings.new_instance_draft.custom_id_edited = true;
    s.settings.new_instance_draft.accent_color = Some("#2563EB".into());
    s.save_new_agent_instance_with_auth(true);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_per_instance_auth_antigravity_dark(s: &mut DesktopState) {
    scene_per_instance_auth_antigravity_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_per_instance_auth_claude_gateway_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    if let Some(a) = s.settings.agents.iter_mut().find(|a| a.id == "codex") {
        a.auth_state = Some(pigcode_protocol::AgentAuthState::Unauthenticated);
        a.auth_summary = Some("未登录".into());
    }
    s.select_agent_instance("claude-glm");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_per_instance_auth_claude_gateway_dark(s: &mut DesktopState) {
    scene_per_instance_auth_claude_gateway_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_wizard_step1_select_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.open_add_agent_wizard();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_wizard_step1_select_dark(s: &mut DesktopState) {
    scene_wizard_step1_select_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_wizard_step2_identity_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.open_add_agent_wizard();
    s.select_new_instance_provider(crate::state::MultiInstanceProvider::Antigravity);
    s.wizard_confirm_agent_type();
    s.settings
        .new_instance_draft
        .display_name_edit
        .replace_text("Antigravity · 工作");
    s.settings
        .new_instance_draft
        .instance_id_edit
        .replace_text("antigravity-work");
    s.settings.new_instance_draft.accent_color = Some("#2563EB".into());
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_wizard_step2_identity_dark(s: &mut DesktopState) {
    scene_wizard_step2_identity_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_wizard_step3_auth_light(s: &mut DesktopState) {
    scene_wizard_step2_identity_light(s);
    s.wizard_advance_from_identity();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_wizard_step3_auth_dark(s: &mut DesktopState) {
    scene_wizard_step3_auth_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_wizard_step4_auth_agy_light(s: &mut DesktopState) {
    scene_wizard_step3_auth_light(s);
    s.save_new_agent_instance_with_auth(true);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_wizard_step4_auth_agy_dark(s: &mut DesktopState) {
    scene_wizard_step4_auth_agy_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_version_control_update_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.select_agent_instance("claude");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_version_control_update_dark(s: &mut DesktopState) {
    scene_version_control_update_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_version_control_picker_light(s: &mut DesktopState) {
    scene_version_control_update_light(s);
    s.settings.agent_version_picker_open = true;
}

fn scene_version_control_picker_dark(s: &mut DesktopState) {
    scene_version_control_picker_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_limits_detail_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_usage_page();
    s.usage.top_tab = crate::state::UsageTopTab::Analytics;
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_usage_limits_detail_dark(s: &mut DesktopState) {
    scene_usage_limits_detail_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_detail_drawer_light(s: &mut DesktopState) {
    scene_usage_limits_detail_light(s);
    s.usage.top_tab = crate::state::UsageTopTab::Analytics;
    s.usage.detail_tab = crate::state::UsageDetailTab::RecentLogs;
    if let Some(first_id) = s
        .usage
        .summary
        .as_ref()
        .and_then(|sum| sum.recent_logs.first())
        .map(|l| l.id.clone())
    {
        s.usage.selected_log_id = Some(first_id);
    }
}

fn scene_usage_detail_drawer_dark(s: &mut DesktopState) {
    scene_usage_detail_drawer_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_quotas_light(s: &mut DesktopState) {
    scene_usage_limits_detail_light(s);
    s.usage.top_tab = crate::state::UsageTopTab::Quotas;
}

fn scene_usage_quotas_dark(s: &mut DesktopState) {
    scene_usage_quotas_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_quotas_antigravity_light(s: &mut DesktopState) {
    scene_usage_quotas_light(s);
    s.select_quota_instance("antigravity".to_owned());
    s.select_quota_window("gemini-5h".to_owned());
}

fn scene_usage_quotas_antigravity_dark(s: &mut DesktopState) {
    scene_usage_quotas_antigravity_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_quotas_unavailable_light(s: &mut DesktopState) {
    scene_usage_quotas_light(s);
    s.select_quota_instance("claude-glm".to_owned());
}

fn scene_usage_date_picker_light(s: &mut DesktopState) {
    scene_usage_limits_detail_light(s);
    s.toggle_usage_date_picker();
}

fn scene_usage_ring_menu_light(s: &mut DesktopState) {
    scene_usage_limits_detail_light(s);
    s.usage.ring_menu_open = true;
}

fn scene_usage_hover_card_collapsed_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.rail_width = crate::state::RAIL_COLLAPSED_W;
    s.usage_ring_instance_id = Some("antigravity".to_owned());
    s.usage.ring_menu_open = false;
    s.rail_hovered = Some(crate::state::PrimaryNav::Usage);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_usage_hover_card_collapsed_dark(s: &mut DesktopState) {
    scene_usage_hover_card_collapsed_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_hover_card_expanded_light(s: &mut DesktopState) {
    scene_usage_hover_card_collapsed_light(s);
    s.rail_width = crate::state::RAIL_EXPANDED_W;
}

fn seed_showcase_thread_context_usage(s: &mut DesktopState, used: u64, window: u64) {
    let tid = pigcode_protocol::ThreadId("th_showcase".to_owned());
    let cache_read = used.saturating_mul(84) / 100;
    let cache_create = used.saturating_mul(10) / 100;
    let fresh_input = used.saturating_sub(cache_read).saturating_sub(cache_create);
    s.store
        .apply_event(pigcode_protocol::HostEvent::ThreadContextUsageUpdated {
            thread_id: tid,
            usage: pigcode_protocol::ThreadContextUsage {
                prompt_cache_expires_at_ms: None,
                context_used_tokens: used,
                context_window: Some(window),
                last_input_tokens: fresh_input,
                last_cache_read_tokens: cache_read,
                last_cache_creation_tokens: cache_create,
                last_output_tokens: 680,
                last_reasoning_tokens: 140,
                turn_count: 4,
                total_input_tokens: used.saturating_mul(2),
                total_output_tokens: 2_340,
                total_cost_usd: Some(0.0186),
                model_id: Some("claude-sonnet-4-6".to_owned()),
                source: pigcode_protocol::ThreadContextUsageSource::Live,
                updated_at_ms: Some(crate::state::now_unix_ms()),
            },
        });
}

fn scene_composer_context_popover_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.usage.ring_menu_open = false;
    s.rail_hovered = None;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    seed_showcase_thread_context_usage(s, 42_300, 200_000);
    s.composer_context_popover_open = true;
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_composer_context_popover_dark(s: &mut DesktopState) {
    scene_composer_context_popover_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_composer_context_high_light(s: &mut DesktopState) {
    scene_composer_context_popover_light(s);
    seed_showcase_thread_context_usage(s, 174_000, 200_000);
}

fn scene_automation_live_preview_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.composer_context_popover_open = false;
    s.usage.ring_menu_open = false;
    s.toast_message = None;
    s.toast_expires_at = None;
    let active_tid = match &s.home_view {
        crate::state::HomeView::Thread(tid) => tid.clone(),
        _ => "th_demo".to_owned(),
    };
    let tab_id = format!("workbench-browser-{active_tid}");
    // Paint a crisp synthetic webpage frame onto browser_pane.pixels so visual QA verifies GPU preview fit.
    let (w, h) = (320u32, 200u32);
    let mut rgba = vec![248u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let (r, g, b) = if y < 28 {
                (238, 241, 246)
            } else if (48..76).contains(&y) && (40..280).contains(&x) {
                (255, 255, 255)
            } else if (50..74).contains(&y) && (226..278).contains(&x) {
                (56, 114, 242)
            } else if (96..112).contains(&y) && (40..220).contains(&x) {
                (48, 86, 180)
            } else if (120..132).contains(&y) && (40..260).contains(&x) {
                (176, 184, 198)
            } else if (146..162).contains(&y) && (40..200).contains(&x) {
                (48, 86, 180)
            } else if (170..182).contains(&y) && (40..250).contains(&x) {
                (190, 198, 210)
            } else {
                (250, 251, 253)
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    s.workbench.browser_pane.tab_id = tab_id.clone();
    s.workbench.browser_pane.rendered_tab_id = Some(tab_id.clone());
    s.workbench.browser_pane.title = "Rust CEF_百度搜索".to_owned();
    s.workbench.browser_pane.url = "https://www.baidu.com/s?wd=Rust+CEF".to_owned();
    s.workbench.browser_pane.connected = true;
    s.workbench.browser_pane.frame_count = 12;
    s.workbench.browser_pane.control_state =
        pigcode_browser_engine::TabControlState::AgentControlled {
            thread_id: active_tid.clone(),
            run_id: "run_qa".to_owned(),
        };
    s.workbench
        .browser_pane
        .pixels
        .update_rects(w, h, &rgba, &[[0, 0, w, h]]);
    let _ = s.cua_pip.upsert_browser_window(
        &active_tid,
        &tab_id,
        Some("run_qa".to_owned()),
        None,
        "Rust CEF_百度搜索".to_owned(),
        Some("https://www.baidu.com/s?wd=Rust+CEF".to_owned()),
        "正在执行页面操作".to_owned(),
        true,
    );
}

fn scene_automation_live_preview_dark(s: &mut DesktopState) {
    scene_automation_live_preview_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_thread_details_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.thread_details_open = true;
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_usage_thread_details_dark(s: &mut DesktopState) {
    scene_usage_thread_details_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_settings_general_defaults_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::General);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_settings_general_defaults_dark(s: &mut DesktopState) {
    scene_settings_general_defaults_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_usage_composer_banner_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.select_composer_agent("claude", None);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_usage_composer_banner_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.nav = crate::state::PrimaryNav::Home;
    s.workbench.open = false;
    s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
    s.select_composer_agent("claude", None);
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_rfc06v2_agents_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.select_agent_instance("opencode");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_rfc06v2_agents_dark(s: &mut DesktopState) {
    scene_rfc06v2_agents_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_rfc06v2_model_picker_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
    s.set_composer_effort(Some("high".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_rfc06v2_model_picker_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
    s.set_composer_effort(Some("high".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_effort_picker_neon_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
    s.set_composer_effort(Some("xhigh".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_effort_picker_neon_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
    s.set_composer_effort(Some("xhigh".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_effort_picker_orchestrator_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-pro-orchestrator".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_effort_picker_orchestrator_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.select_composer_agent_keep_open("antigravity", Some("gemini-pro-orchestrator".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "antigravity".into();
    s.model_picker_permission_open = false;
}

fn scene_effort_agents_antigravity_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.select_agent_instance("antigravity");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_effort_agents_antigravity_dark(s: &mut DesktopState) {
    scene_effort_agents_antigravity_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_rfc06_agents_add_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    // Simulate Codex CLI detected locally before installing ACP bridge so the highlight shines.
    s.settings.agents.retain(|a| a.id != "codex");
    if let Some(entry) = s
        .settings
        .acp_registry_entries
        .iter_mut()
        .find(|e| e.id == "codex-acp")
    {
        entry.installed_instance_id = None;
        entry.installed_version = None;
        entry.update_available = false;
        entry.local_cli_detected = true;
    }
    s.open_add_agent_wizard();
    s.settings.add_agent_wizard.more_sources_open = true;
    s.settings.add_agent_wizard.more_sources_tab =
        crate::state::AddAgentMoreSourceTab::OfficialRegistry;
}

fn scene_rfc06_agents_add_dark(s: &mut DesktopState) {
    scene_rfc06_agents_add_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_t3mi_agents_list_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.select_agent_instance("opencode-company");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_t3mi_agents_list_dark(s: &mut DesktopState) {
    scene_t3mi_agents_list_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_t3mi_add_instance_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Agents);
    s.open_add_agent_wizard();
    s.select_new_instance_provider(crate::state::MultiInstanceProvider::OpenCode);
    s.wizard_advance_from_select_type();
    s.settings
        .new_instance_draft
        .display_name_edit
        .replace_text("OpenCode · 个人");
    s.settings
        .new_instance_draft
        .instance_id_edit
        .replace_text("opencode-personal");
    s.settings
        .new_instance_draft
        .config_dir_edit
        .replace_text("~/.opencode-personal");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_opencode_server_light(s: &mut DesktopState) {
    scene_t3mi_add_instance_light(s);
    s.wizard_advance_from_identity();
}

fn scene_opencode_server_dark(s: &mut DesktopState) {
    scene_opencode_server_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_claude_setup_light(s: &mut DesktopState) {
    scene_wizard_step1_select_light(s);
    s.select_new_instance_provider(crate::state::MultiInstanceProvider::Claude);
    s.wizard_confirm_agent_type();
    s.wizard_advance_from_identity();
    s.settings
        .new_instance_draft
        .claude_compaction
        .window
        .replace_text("300000");
}
fn scene_claude_setup_dark(s: &mut DesktopState) {
    scene_claude_setup_light(s);
    s.theme_mode = ThemeMode::Dark;
    s.settings.new_instance_draft.claude_compaction.idle =
        pigcode_protocol::domain::ClaudeIdleCompaction::BeforeCacheExpires;
}

fn scene_agent_references_dark(s: &mut DesktopState) {
    scene_m3_settings_agents_dark(s);
    s.request_agent_catalog();
    s.select_agent_instance("claude-glm");
    if let Some(catalog) = &mut s.settings.agent_setup.catalog {
        catalog
            .references
            .push(pigcode_protocol::methods::AgentInstanceReferences {
                instance_id: "claude-glm".to_owned(),
                threads: 12,
                bots: 1,
                project_defaults: 2,
                ..Default::default()
            });
    }
    s.confirm_agent_removal("claude-glm");
}

fn scene_agent_projects_light(s: &mut DesktopState) {
    scene_m3_settings_agents_light(s);
    s.request_agent_catalog();
    // The older ACP fixture remains useful for compatibility tests. The
    // project preferences scene shows today's built-in, CLI-backed Codex.
    s.settings.agent_probes.remove("codex");
    if let Some(codex) = s.settings.agents.iter_mut().find(|a| a.id == "codex") {
        codex.driver_kind = Some("codex".into());
        codex.version = Some("0.166.0".into());
        codex.status_message = Some("主机 CLI 已就绪".into());
        if let Some(version) = codex.version_info.as_mut() {
            version.current_version = codex.version.clone();
            version.latest_version = codex.version.clone();
            version.install_method = pigcode_protocol::AgentInstallMethod::HomebrewCask;
            version.install_method_label = Some("Homebrew".into());
            version.package_name = Some("codex".into());
        }
    }
    s.select_agent_instance("codex");
    s.settings.agent_setup.projects_expanded_for = Some("codex".into());
    if let Some(project) = s.settings_host_projects().first() {
        s.set_project_instance_availability(&project.id, "codex", Some(false));
    }
}
fn scene_agent_projects_dark(s: &mut DesktopState) {
    scene_agent_projects_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_managed_codex_light(s: &mut DesktopState) {
    scene_wizard_step1_select_light(s);
    s.open_managed_codex();
}
fn scene_managed_codex_dark(s: &mut DesktopState) {
    scene_managed_codex_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_enterprise_setup_dark(s: &mut DesktopState) {
    scene_wizard_step3_auth_dark(s);
    s.settings.new_instance_draft.antigravity_auth_mode =
        crate::state::AntigravityAuthMode::OAuthBusiness;
}

fn scene_agent_full_width_light(s: &mut DesktopState) {
    scene_m3_settings_agents_light(s);
    s.appearance.full_width_page = true;
}

fn scene_manual_registry_light(s: &mut DesktopState) {
    scene_wizard_step1_select_light(s);
    s.wizard_toggle_more_sources();
    s.wizard_select_more_sources_tab(crate::state::AddAgentMoreSourceTab::ManualId);
    if let Some(entry) = s
        .settings
        .acp_registry_entries
        .iter_mut()
        .find(|e| e.id == "goose-acp")
    {
        entry.id = "goose".into();
        entry.version = "1.63.0".into();
        entry.license = Some("Apache-2.0".into());
        entry.repository = Some("https://github.com/block/goose".into());
        entry.distribution_kind = pigcode_protocol::AcpDistributionKind::Binary;
    }
    s.settings.agent_setup.manual_id.replace_text("goose");
}

fn scene_local_command_dark(s: &mut DesktopState) {
    scene_wizard_step1_select_dark(s);
    s.wizard_toggle_more_sources();
    s.wizard_select_more_sources_tab(crate::state::AddAgentMoreSourceTab::CustomCommand);
    s.settings.custom_acp.command_edit.replace_text("goose");
    s.settings
        .agent_setup
        .local_args
        .push(rune::TextEdit::new("acp"));
}

fn scene_t3mi_add_instance_dark(s: &mut DesktopState) {
    scene_t3mi_add_instance_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_t3mi_model_picker_opencode_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.select_composer_agent_keep_open("opencode", Some("deepseek/deepseek-v4-pro".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "opencode".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("high".into());
}

fn scene_t3mi_model_picker_opencode_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.select_composer_agent_keep_open("opencode", Some("deepseek/deepseek-v4-pro".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "opencode".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("high".into());
}

fn scene_rfc06_model_picker_accounts_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.select_composer_agent_keep_open("claude-glm", Some("glm-5".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "claude-glm".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("medium".into());
}

fn scene_rfc06_model_picker_accounts_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.select_composer_agent_keep_open("claude-glm", Some("glm-5".into()));
    s.agent_picker_open = true;
    s.model_picker_tab = "claude-glm".into();
    s.model_picker_permission_open = false;
    s.selected_effort = Some("medium".into());
}

fn scene_onboarding_modal_light(s: &mut DesktopState) {
    scene_active_thread_light(s);
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.open_onboarding_modal();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_onboarding_modal_dark(s: &mut DesktopState) {
    scene_active_thread_dark(s);
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.open_onboarding_modal();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_settings_general_update_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::General);
    s.settings.app_update.phase = crate::state::AppUpdatePhase::Available(
        crate::app_update::AppUpdateRelease {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            published_at: Some("2026-12-04T09:00:00Z".into()),
            notes_url: Some("https://github.com/pigcode/pigcode/releases/tag/v0.2.0".into()),
            summary: "新增首次使用引导向导、桌面端 SHA-256 校验更新以及手机端离线推送与远程终端状态同步。"
                .into(),
            asset: Some(crate::app_update::AppUpdateAsset {
                file_name: format!(
                    "pigcode-desktop-v0.2.0-{}.dmg",
                    crate::app_update::current_target_triple()
                ),
                url: "https://github.com/pigcode/pigcode/releases/download/v0.2.0/pigcode-desktop.dmg"
                    .into(),
                sha256: Some("a".repeat(64)),
                size_bytes: Some(24 * 1024 * 1024),
            }),
            allow_loopback_http: false,
        },
    );
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_settings_general_update_dark(s: &mut DesktopState) {
    scene_settings_general_update_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn scene_settings_mobile_apns_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.open_settings(SettingsSection::Mobile);
    s.settings.relay_view = Some(pigcode_protocol::methods::RelayViewResult {
        configured: true,
        relay_url: Some("wss://relay.pigcode.dev/ws/v1/connect".into()),
        relay_revision: Some("rev-2026-12".into()),
        connected: true,
    });
    s.settings.host_m3_status.insert(
        s.settings.active_host_id.clone(),
        crate::host_bridge::HostM3Status {
            apns_enabled: true,
            apns_environments: vec![
                pigcode_protocol::relay::RelayApnsEnvironment::Production,
                pigcode_protocol::relay::RelayApnsEnvironment::Sandbox,
            ],
            remote_terminal_enabled: true,
        },
    );
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_settings_mobile_apns_dark(s: &mut DesktopState) {
    scene_settings_mobile_apns_light(s);
    s.theme_mode = ThemeMode::Dark;
}

fn seed_p0_1_live_thread(
    s: &mut DesktopState,
    thread_id: &str,
    status: pigcode_protocol::ThreadStatus,
    plan_mode: bool,
    events: Vec<pigcode_protocol::ThreadEventPayload>,
) {
    use pigcode_protocol::{
        HostEvent, HostId, PermissionMode, ProjectId, RunId, ThreadEvent, ThreadId, ThreadSummary,
    };

    s.live_mode = true;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.nav = crate::state::PrimaryNav::Home;
    s.theme_mode = ThemeMode::Light;
    let host_id = HostId(s.selected_host_id.clone());
    let tid = ThreadId(thread_id.to_owned());
    let pid = ProjectId(
        s.selected_project_id
            .clone()
            .unwrap_or_else(|| "proj_pigcode".into()),
    );
    let run_id = RunId("run_p0_1".to_owned());
    let latest_seq = events.len() as u64;
    s.store.apply_event_for_host(
        &host_id,
        HostEvent::ThreadChanged {
            thread: ThreadSummary {
                id: tid.clone(),
                host_id: host_id.clone(),
                project_id: pid,
                parent_thread_id: None,
                title: "重构运行时交互内循环".into(),
                status,
                pinned: false,
                archived: false,
                unread: false,
                read_seq: latest_seq,
                latest_seq,
                default_agent_id: "claude".into(),
                default_instance_id: Some("claude".into()),
                last_agent_id: Some("claude".into()),
                last_model_id: Some("claude-sonnet-4-5".into()),
                observed_model_id: None,
                observed_model_run_id: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode,
                last_run_id: Some(run_id.clone()),
                worktree_id: None,
                pending_kind: None,
                updated_at: "2026-12-05T06:00:00Z".into(),
            },
        },
    );
    for (idx, payload) in events.into_iter().enumerate() {
        s.store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: (idx + 1) as u64,
                    thread_id: tid.clone(),
                    run_id: Some(run_id.clone()),
                    created_at: "2026-12-05T06:00:01Z".into(),
                    payload,
                },
            },
        );
    }
    s.home_view = crate::state::HomeView::Thread(thread_id.to_owned());
    s.selected_plan_mode = plan_mode;
    s.sync_from_store();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_p0_1_queue_plan_running_light(s: &mut DesktopState) {
    use pigcode_protocol::{PlanStep, PlanStepStatus, ThreadEventPayload, ThreadStatus};

    seed_p0_1_live_thread(
        s,
        "th_p0_1_queue",
        ThreadStatus::Running,
        false,
        vec![
            ThreadEventPayload::MessageUser {
                text: "帮我重构 run.steer 协议和桌面端运行中排队体验".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
            ThreadEventPayload::RunStarted {
                agent_id: Some("codex".into()),
                instance_id: Some("codex".into()),
                model_id: Some("gpt-5.3-codex".into()),
            },
            ThreadEventPayload::PlanUpdated {
                steps: vec![
                    PlanStep {
                        id: Some("1".into()),
                        title: "扩展 pigcode-protocol 新增 run.steer RPC".into(),
                        status: PlanStepStatus::Completed,
                    },
                    PlanStep {
                        id: Some("2".into()),
                        title: "接入 Codex 原生 turn/steer 与桌面端队列条".into(),
                        status: PlanStepStatus::InProgress,
                    },
                    PlanStep {
                        id: Some("3".into()),
                        title: "补充无头单测并实机截图验证".into(),
                        status: PlanStepStatus::Pending,
                    },
                ],
            },
            ThreadEventPayload::MessageAssistant {
                text: "已完成协议层 `run.steer` 扩展，正在为桌面端补齐运行中队列条与实时插话回退逻辑。".into(),
                parent_tool_use_id: None,
            },
        ],
    );
    s.plan_bar_expanded = true;
    s.enqueue_follow_up(
        "th_p0_1_queue",
        crate::state::QueuedFollowUp {
            kb_mentions: Vec::new(),
            id: 1,
            text: "顺便给设置 → 通用加上默认排队 / 立即插话选项".into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            instance_id: Some("codex".into()),
            model_id: Some("gpt-5.3-codex".into()),
            effort: None,
            permission_mode: pigcode_protocol::PermissionMode::FullAccess,
            plan_mode: false,
        },
    );
    s.enqueue_follow_up(
        "th_p0_1_queue",
        crate::state::QueuedFollowUp {
            kb_mentions: Vec::new(),
            id: 2,
            text: "改完后顺便跑一下 clippy 和全量单测".into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            instance_id: Some("codex".into()),
            model_id: Some("gpt-5.3-codex".into()),
            effort: None,
            permission_mode: pigcode_protocol::PermissionMode::FullAccess,
            plan_mode: false,
        },
    );
    s.next_follow_up_id = 3;
    s.composer.edit.replace_text("第三条待补充的跟进要求");
    s.composer.sync_after_change();
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_p0_1_plan_approval_light(s: &mut DesktopState) {
    use pigcode_protocol::{ApprovalPayload, RequestId, ThreadEventPayload, ThreadStatus};

    seed_p0_1_live_thread(
        s,
        "th_p0_1_plan",
        ThreadStatus::WaitingApproval,
        true,
        vec![
            ThreadEventPayload::MessageUser {
                text: "先制定一套运行中排队与实时插话的改造计划".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: Some("claude".into()),
                model_id: Some("claude-sonnet-4-5".into()),
            },
            ThreadEventPayload::ApprovalRequested {
                request_id: RequestId("req_exit_plan_1".into()),
                approval: ApprovalPayload {
                    tool_name: "ExitPlanMode".into(),
                    summary: Some("退出计划模式并开始实施".into()),
                    command: None,
                    input: Some(serde_json::json!({
                        "plan": "## 实施计划\n\n1. **协议与 Host 层**：新增 `run.steer` 共享 RPC，Codex 走原生 `turn/steer`。\n2. **桌面端设置与队列**：在 `设置 → 通用` 增加「默认排队 / 立即插话」，支持 `⌘↩` 切换。\n3. **审批与计划闭环**：升级 Diff 预览、拒绝附带反馈、以及 `ExitPlanMode` 专属审阅卡。"
                    })),
                    risk_level: Some("low".into()),
                    allows_session_grant: true,
                },
            },
        ],
    );
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn scene_p0_1_diff_approval_light(s: &mut DesktopState) {
    use pigcode_protocol::{ApprovalPayload, RequestId, ThreadEventPayload, ThreadStatus};

    seed_p0_1_live_thread(
        s,
        "th_p0_1_diff",
        ThreadStatus::WaitingApproval,
        false,
        vec![
            ThreadEventPayload::MessageUser {
                text: "把默认运行中发送模式改为 Queue 并透传拒绝原因".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: Some("claude".into()),
                model_id: Some("claude-sonnet-4-5".into()),
            },
            ThreadEventPayload::ApprovalRequested {
                request_id: RequestId("req_edit_diff_1".into()),
                approval: ApprovalPayload {
                    tool_name: "Edit".into(),
                    summary: Some("apps/desktop/src/state.rs".into()),
                    command: None,
                    input: Some(serde_json::json!({
                        "file_path": "apps/desktop/src/state.rs",
                        "old_string": "pub default_permission_mode: PermissionMode,",
                        "new_string": "pub default_permission_mode: PermissionMode,\npub running_send_mode: RunningSendMode,"
                    })),
                    risk_level: Some("medium".into()),
                    allows_session_grant: true,
                },
            },
        ],
    );
    s.approval_deny_feedback_open = true;
    s.approval_deny_feedback_edit
        .replace_text("请同时把默认序列化值设为 kebab-case");
    s.toast_message = None;
    s.toast_expires_at = None;
}

fn configure_settings_subagents_editor_scene(
    s: &mut DesktopState,
    dark: bool,
    open_model_picker: bool,
) {
    s.theme_mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    enrich_model_picker_sample(s);
    s.open_settings(SettingsSection::Subagents);
    s.open_subagent_editor_existing("builtin:explore");
    if open_model_picker {
        s.subagent_editor.open_menu = Some(state::SubagentEditorMenu::ModelPicker);
        s.subagent_editor.model_picker_tab = "opencode".into();
    }
}

fn scene_settings_subagents_editor_light(s: &mut DesktopState) {
    configure_settings_subagents_editor_scene(s, false, false);
}

fn scene_settings_subagents_editor_dark(s: &mut DesktopState) {
    configure_settings_subagents_editor_scene(s, true, false);
}

fn scene_settings_subagents_model_picker_light(s: &mut DesktopState) {
    configure_settings_subagents_editor_scene(s, false, true);
}

fn scene_settings_subagents_model_picker_dark(s: &mut DesktopState) {
    configure_settings_subagents_editor_scene(s, true, true);
}

fn scene_kb_workspace_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_workspace_scene_fixture(false);
}

fn scene_kb_workspace_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.load_kb_workspace_scene_fixture(false);
}

fn scene_kb_question_search(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    ui::kb::quick_switcher::scene(s, false);
}

fn scene_kb_property_search(s: &mut DesktopState) {
    scene_kb_workspace_dark(s);
    ui::kb::quick_switcher::scene(s, true);
}

fn scene_kb_workspace_inspector_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_workspace_scene_fixture(false);
    s.kb.inspector.open = true;
}

fn scene_kb_note_find(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    if let Some(tab) = s.kb.pane_active_tab_mut(0) {
        tab.editor.find.open = true;
        tab.editor.find.query.replace_text("知识库");
        tab.editor.find.refresh(&tab.editor.doc);
    }
}

fn scene_kb_workspace_settings_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_workspace_scene_fixture(true);
}

fn scene_kb_library(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    s.kb.tabs.clear();
    s.kb.panes = Default::default();
    s.kb.quick_switcher.recent.clear();
}

fn scene_kb_split(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    s.kb_set_split_mode(crate::ui::kb::state::KbSplitMode::Horizontal);
    s.kb.inspector.open = true;
}

fn scene_kb_properties(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    if let Some(tab) = s.kb.pane_active_tab_mut(0) {
        tab.editor.frontmatter_expanded = true;
    }
}

fn scene_kb_search(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    s.kb.quick_switcher.open = true;
}

fn scene_kb_ask(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    ui::kb::ask::scene(s, false);
}

fn scene_kb_ask_conflict(s: &mut DesktopState) {
    scene_kb_workspace_dark(s);
    ui::kb::ask::scene(s, true);
}

fn scene_kb_settings_wide(s: &mut DesktopState) {
    scene_kb_workspace_settings_light(s);
    s.appearance.full_width_page = true;
    s.kb.settings_tab = crate::ui::kb::state::KbSettingsTab::Writing;
}

fn scene_kb_workspace_settings_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.load_kb_workspace_scene_fixture(true);
}

fn scene_kb_graph_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_graph_scene_fixture();
}

fn scene_kb_graph_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.load_kb_graph_scene_fixture();
}

fn scene_kb_dataview_board_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_dataview_scene_fixture(pigcode_protocol::kb::KbViewLayout::Board);
}

fn scene_kb_dataview_table_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_dataview_scene_fixture(pigcode_protocol::kb::KbViewLayout::Table);
}

fn scene_kb_approval_diff_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_approval_diff_scene_fixture();
}

fn scene_kb_distill(s: &mut DesktopState) {
    scene_kb_workspace_light(s);
    let thread = pigcode_protocol::ThreadId("kb-release".into());
    let run = pigcode_protocol::RunId("kb-verify".into());
    let body = "## 本次运行最后回复 · #33\n\n暂停发布，等待离线恢复核验。\n\n## 所选回答（后续有回复） · #2\n\n初步判断可以发布。";
    s.kb_open_distill_replies(
        thread.clone(),
        Some(run.clone()),
        body.into(),
        vec![
            (2, "初步判断可以发布。".into()),
            (33, "暂停发布，等待离线恢复核验。".into()),
        ],
    );
    let d = &mut s.kb.distill;
    d.selected_seq = Some(2);
    d.loading = false;
    d.apply_preview(pigcode_protocol::KbDistillDraft {
        kb_id: d.kb_id.clone().unwrap(),
        title: "离线恢复验收".into(),
        suggested_rel_path: "复盘/离线恢复验收.md".into(),
        note_type: None,
        tags: vec!["发布".into(), "离线".into()],
        body: body.into(),
        source: pigcode_protocol::KbNoteSource {
            host_id: d.host_id.clone(),
            thread_id: Some(thread),
            run_id: Some(run),
            selected_seq: Some(2),
            final_seq: Some(33),
            ..Default::default()
        },
        properties: Default::default(),
        diagnostics: vec![],
        extraction: Some(pigcode_protocol::KbDistillExtraction {
            omitted_items: 0,
            truncated_items: 0,
            run_status: Some(pigcode_protocol::RunStatus::Completed),
            applied_template: None,
        }),
    });
}

fn scene_kb_distill_review(s: &mut DesktopState) {
    scene_kb_distill(s);
    s.theme_mode = ThemeMode::Dark;
    s.appearance.full_width_page = true;
    s.kb.distill.kept_body = true;
    s.kb.distill.body_edit.replace_text(
        "## 发布前检查\n\n请在两台设备上分别修改同一条便签，重连后逐字核对两份内容。",
    );
}

fn scene_kb_import_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_import_scene_fixture(false);
}

fn scene_kb_import_dark(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    s.load_kb_import_scene_fixture(false);
}

fn scene_kb_import_report_light(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Light;
    s.load_kb_import_scene_fixture(true);
}

const BASE_SINGLE_INSTANCE_ID: &str = "dev.pigcode.desktop";

fn desktop_single_instance_id_for_paths(
    resolved_profile_dir: &std::path::Path,
    default_profile_dir: Option<&std::path::Path>,
) -> String {
    let normalize = |p: &std::path::Path| -> std::path::PathBuf {
        std::fs::canonicalize(p).unwrap_or_else(|_| {
            // Strip redundant trailing separators / `.` components so equivalent paths match.
            p.components().collect()
        })
    };
    let norm_resolved = normalize(resolved_profile_dir);
    if let Some(def) = default_profile_dir
        && normalize(def) == norm_resolved
    {
        return BASE_SINGLE_INSTANCE_ID.to_owned();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(norm_resolved.to_string_lossy().as_bytes());
    let short_hex = hex::encode(&digest[..6]);
    format!("{BASE_SINGLE_INSTANCE_ID}.p{short_hex}")
}

fn desktop_single_instance_id() -> String {
    let Ok(resolved) = pigcode_host::config::resolve_profile_dir(None) else {
        return BASE_SINGLE_INSTANCE_ID.to_owned();
    };
    let default_dir = pigcode_host::config::resolve_profile_dir_with(
        None,
        pigcode_host::config::TargetPlatform::current(),
        |k| {
            if k == "PIGCODE_PROFILE_DIR" {
                None
            } else {
                std::env::var(k).ok()
            }
        },
    )
    .ok();
    desktop_single_instance_id_for_paths(&resolved, default_dir.as_deref())
}

fn configure_bots_scene(
    s: &mut DesktopState,
    dark: bool,
    drawer_open: bool,
    page: crate::state::BotDrawerPage,
) {
    s.theme_mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    s.sidebar_open = true;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    s.populate_sample_bots();
    s.open_bots_page();
    if drawer_open {
        s.open_bot_drawer_page(page);
    }
}

fn scene_bots_collapsed_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, false, crate::state::BotDrawerPage::Root);
}

fn scene_bots_collapsed_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, false, crate::state::BotDrawerPage::Root);
}

fn scene_bots_topics_light(s: &mut DesktopState) {
    scene_bots_collapsed_light(s);
    s.open_bot_workbench_tool(crate::state::WorkbenchTabKind::BotTopics);
}

fn scene_browser_start_dark(s: &mut DesktopState) {
    scene_wave13_workbench_newtab_dark(s);
    s.open_workbench_browser(None);
}

fn scene_bots_drawer_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Root);
}

fn scene_bots_drawer_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Root);
}

fn scene_bots_drawer_subpage_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Routines);
}

fn scene_bots_drawer_subpage_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Routines);
}

fn scene_bots_welcome_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Root);
    // Select a Bot whose home thread has 0 messages to showcase the OpenBot welcome card.
    if let Some((hid, bid)) = s
        .store
        .bots()
        .all_bots()
        .into_iter()
        .find(|b| b.slug == "research-brief")
        .map(|b| (b.host_id.clone(), b.id.clone()))
    {
        s.select_bot(hid, bid);
    }
}

fn scene_bots_routine_picker_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Routines);
    s.bots.routine_draft.open = true;
    s.bots.routine_draft.schedule_preset = crate::state::BotRoutineSchedulePreset::Weekly;
    s.bots.routine_draft.weekdays = [true, false, true, false, true, false, false];
    s.bots.routine_draft.hour = 9;
    s.bots.routine_draft.minute = 30;
    s.bots.routine_draft.sync_schedule_from_visual();
    s.set_bot_reply_quote(
        "bot:turn_1".into(),
        "代码值班助手".into(),
        "已完成夜间 clippy 巡检，发现 1 处待确认的依赖升级方案…".into(),
    );
}

fn scene_bots_learning_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Memory);
}

fn scene_bots_learning_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Memory);
}

fn scene_bots_skills_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Skills);
}

fn scene_bots_skills_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Skills);
}

fn scene_bots_connectors_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, true, crate::state::BotDrawerPage::Connectors);
}

fn scene_bots_connectors_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, true, crate::state::BotDrawerPage::Connectors);
}

fn scene_bots_channel_light(s: &mut DesktopState) {
    configure_bots_scene(s, false, false, crate::state::BotDrawerPage::Root);
    if let Some((hid, cid)) = s
        .store
        .bots()
        .all_channels()
        .first()
        .map(|c| (c.host_id.clone(), c.id.clone()))
    {
        s.select_bot_channel(hid, cid);
        s.toggle_workbench();
    }
}

fn configure_home_schedules_scene(s: &mut DesktopState, dark: bool, populate: bool) {
    s.theme_mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    s.sidebar_open = true;
    s.workbench.open = false;
    s.terminal_drawer_open = false;
    if populate {
        s.populate_sample_bots();
    } else {
        *s.store.bots_mut() = Default::default();
    }
    s.open_schedules();
}

fn scene_home_schedules_empty_light(s: &mut DesktopState) {
    configure_home_schedules_scene(s, false, false);
}

fn scene_home_schedules_empty_dark(s: &mut DesktopState) {
    configure_home_schedules_scene(s, true, false);
}

fn scene_home_schedules_light(s: &mut DesktopState) {
    configure_home_schedules_scene(s, false, true);
}

fn scene_home_schedules_dark(s: &mut DesktopState) {
    configure_home_schedules_scene(s, true, true);
}

fn scene_home_schedules_form_light(s: &mut DesktopState) {
    configure_home_schedules_scene(s, false, true);
    s.open_new_home_schedule_form();
}

fn scene_home_schedules_form_dark(s: &mut DesktopState) {
    configure_home_schedules_scene(s, true, true);
    s.open_new_home_schedule_form();
}

fn configure_home_schedules_model_picker_scene(s: &mut DesktopState, dark: bool) {
    configure_home_schedules_scene(s, dark, true);
    s.open_new_home_schedule_form();
    let hid = s.home_schedule_active_host_id();
    let opts = s.home_schedule_agent_options_for_host(&hid);
    if let Some(inst) = opts.first() {
        let model = inst
            .models
            .iter()
            .find(|m| !m.efforts.is_empty())
            .or_else(|| inst.models.first());
        let mid = model.map(|m| m.id.clone());
        s.select_home_schedule_model(&hid, &inst.id, mid);
        if let Some(eff) = model
            .and_then(|m| m.efforts.last())
            .map(|e| e.value.clone())
        {
            s.set_home_schedule_effort(&hid, Some(eff));
        }
        s.home_schedules.model_picker_tab = inst.id.clone();
    }
    s.home_schedules.open_popover = Some(crate::state::HomeSchedulePopover::FormAgentModel);
}

fn scene_home_schedules_model_picker_light(s: &mut DesktopState) {
    configure_home_schedules_model_picker_scene(s, false);
}

fn scene_home_schedules_model_picker_dark(s: &mut DesktopState) {
    configure_home_schedules_model_picker_scene(s, true);
}

fn scene_home_schedules_edit_light(s: &mut DesktopState) {
    configure_home_schedules_scene(s, false, true);
    if let Some((hid, bid, routine)) = s
        .home_schedule_entries()
        .first()
        .map(|(b, r)| (b.host_id.clone(), b.id.clone(), (*r).clone()))
    {
        s.edit_home_schedule(hid, bid, &routine);
    }
}

fn scene_home_schedules_history_dark(s: &mut DesktopState) {
    configure_home_schedules_scene(s, true, true);
    if let Some((hid, bid, routine)) = s
        .home_schedule_entries()
        .first()
        .map(|(b, r)| (b.host_id.clone(), b.id.clone(), (*r).clone()))
    {
        s.edit_home_schedule(hid, bid, &routine);
        s.home_schedules.editor_tab = crate::state::HomeScheduleEditorTab::History;
    }
}

fn scene_bots_channel_dark(s: &mut DesktopState) {
    configure_bots_scene(s, true, false, crate::state::BotDrawerPage::Root);
    if let Some((hid, cid)) = s
        .store
        .bots()
        .all_channels()
        .first()
        .map(|c| (c.host_id.clone(), c.id.clone()))
    {
        s.select_bot_channel(hid, cid);
        s.toggle_workbench();
    }
}

fn handle_app_reopen(s: &mut DesktopState, has_visible: bool, _tx: &mut rune::Tx) -> bool {
    if has_visible && let Some(cb) = s.focus_window_cb.as_ref() {
        cb();
        return true;
    }
    false
}

fn requested_scene_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--scene" {
            return args.next();
        }
        if let Some(val) = arg.strip_prefix("--scene=") {
            return Some(val.to_owned());
        }
    }
    None
}

fn main() {
    if let Some(scene) = requested_scene_arg()
        && kb_poc::is_kb_poc_scene(&scene)
    {
        kb_poc::run_scene(&scene);
        return;
    }
    let is_snap_mode = std::env::args().any(|arg| arg == "--snap" || arg == "--scene");
    if !is_snap_mode {
        rune::url_schemes(["pigcode"]);
        let instance_id = desktop_single_instance_id();
        if !rune::single_instance(&instance_id) {
            return;
        }
    }
    rune::text::set_face_weights(ui::theme::BUNDLED_FACE_WEIGHTS);

    let mut spec = AppSpec::<DesktopState>::new(
        "Pigcode",
        (1360.0, 860.0),
        if is_snap_mode {
            DesktopState::default
        } else {
            DesktopState::new_live
        },
        view,
    );
    spec.min_size = Some((960.0, 620.0));
    spec.fonts = ui::theme::BUNDLED_FONTS;
    spec.families = ui::theme::BUNDLED_FONT_FAMILIES;
    spec.scenes = &[
        ("ime-preedit", scene_ime_preedit),
        ("mention-popup", scene_mention_popup),
        ("terminal-50k", scene_terminal_50k),
        ("new-thread", scene_new_thread),
        ("new-thread-narrow", scene_new_thread_narrow),
        ("single-tab-new-thread", scene_single_tab_new_thread),
        ("workbench-terminal", scene_workbench_terminal),
        ("workbench-empty", scene_workbench_empty),
        ("workbench-code", scene_workbench_code_and_checkpoints),
        ("thread-details", scene_thread_details_and_bottom_tabs),
        ("workbench-closed", scene_workbench_closed),
        ("workbench-maximized", scene_workbench_maximized),
        ("settings", scene_settings),
        ("dark-diff", scene_dark_diff),
        ("command-palette", scene_command_palette),
        ("active-thread-light", scene_active_thread_light),
        ("active-thread-dark", scene_active_thread_dark),
        ("active-thread-centered", scene_active_thread_centered),
        ("turn-collapsed-light", scene_turn_collapsed_light),
        ("turn-collapsed-dark", scene_turn_collapsed_dark),
        ("turn-expanded-light", scene_turn_expanded_light),
        ("turn-expanded-dark", scene_turn_expanded_dark),
        ("turn-work-light", scene_turn_work_light),
        ("turn-work-dark", scene_turn_work_dark),
        ("turn-approval-light", scene_turn_approval_light),
        ("turn-files-light", scene_turn_files_light),
        ("turn-middle-light", scene_turn_middle_light),
        ("model-picker-light", scene_model_picker_light),
        ("model-picker-dark", scene_model_picker_dark),
        ("sidebar-menu-light", scene_sidebar_menu_light),
        ("sidebar-menu-dark", scene_sidebar_menu_dark),
        ("new-thread-host-light", scene_new_thread_host_light),
        ("new-thread-host-dark", scene_new_thread_host_dark),
        ("new-thread-project-light", scene_new_thread_project_light),
        ("settings-hsv-picker-light", scene_settings_hsv_picker_light),
        ("settings-hsv-picker-dark", scene_settings_hsv_picker_dark),
        ("wave7-appearance-light", scene_wave7_appearance_light),
        ("wave7-appearance-dark", scene_wave7_appearance_dark),
        ("wave7-work-shell-light", scene_wave7_work_shell_light),
        ("wave7-work-shell-dark", scene_wave7_work_shell_dark),
        (
            "wave7-user-menu-tooltip-light",
            scene_wave7_user_menu_tooltip_light,
        ),
        (
            "wave7-user-menu-tooltip-dark",
            scene_wave7_user_menu_tooltip_dark,
        ),
        ("wave8-marquee-light", scene_wave8_marquee_light),
        ("wave8-marquee-dark", scene_wave8_marquee_dark),
        (
            "wave8-command-preview-light",
            scene_wave8_command_preview_light,
        ),
        (
            "wave8-command-preview-dark",
            scene_wave8_command_preview_dark,
        ),
        ("wave8-clean-bubble-light", scene_wave8_clean_bubble_light),
        ("wave8-clean-bubble-dark", scene_wave8_clean_bubble_dark),
        ("wave9-marquee-light", scene_wave9_marquee_light),
        ("wave9-marquee-dark", scene_wave9_marquee_dark),
        ("wave9-markdown-light", scene_wave9_markdown_light),
        ("wave9-markdown-dark", scene_wave9_markdown_dark),
        ("wave10-alignment-light", scene_wave10_alignment_light),
        ("wave10-alignment-dark", scene_wave10_alignment_dark),
        ("wave10-markdown-light", scene_wave10_markdown_light),
        ("wave10-markdown-dark", scene_wave10_markdown_dark),
        ("wave11-polish-light", scene_wave11_polish_light),
        ("wave11-polish-dark", scene_wave11_polish_dark),
        ("wave13-nav-docked-light", scene_wave13_nav_docked_light),
        ("wave13-nav-docked-dark", scene_wave13_nav_docked_dark),
        (
            "wave13-workbench-newtab-light",
            scene_wave13_workbench_newtab_light,
        ),
        (
            "wave13-workbench-newtab-dark",
            scene_wave13_workbench_newtab_dark,
        ),
        ("wave14-files-syntax-light", scene_wave14_files_syntax_light),
        ("wave14-files-syntax-dark", scene_wave14_files_syntax_dark),
        (
            "wave14-files-markdown-light",
            scene_wave14_files_markdown_light,
        ),
        (
            "wave14-files-markdown-dark",
            scene_wave14_files_markdown_dark,
        ),
        (
            "wave15-file-edit-diff-light",
            scene_wave15_file_edit_diff_light,
        ),
        (
            "wave15-file-edit-diff-dark",
            scene_wave15_file_edit_diff_dark,
        ),
        ("wave15-schedules-light", scene_bots_drawer_subpage_light),
        ("wave15-schedules-dark", scene_bots_drawer_subpage_dark),
        (
            "wave16-attachments-composer-bubble-light",
            scene_wave16_attachments_composer_bubble_light,
        ),
        (
            "wave16-attachments-composer-bubble-dark",
            scene_wave16_attachments_composer_bubble_dark,
        ),
        (
            "wave16-attachments-lightbox-dark",
            scene_wave16_attachments_lightbox_dark,
        ),
        ("m3-settings-mcp-light", scene_m3_settings_mcp_light),
        ("m3-settings-mcp-dark", scene_m3_settings_mcp_dark),
        (
            "m3-settings-mcp-editor-light",
            scene_m3_settings_mcp_editor_light,
        ),
        ("m3-settings-skills-light", scene_m3_settings_skills_light),
        ("m3-settings-skills-dark", scene_m3_settings_skills_dark),
        (
            "m3-settings-skills-editor-light",
            scene_m3_settings_skills_editor_light,
        ),
        (
            "m3-composer-dollar-skills-light",
            scene_m3_composer_dollar_skills_light,
        ),
        (
            "m3-composer-dollar-skills-dark",
            scene_m3_composer_dollar_skills_dark,
        ),
        ("m3-settings-agents-light", scene_m3_settings_agents_light),
        ("m3-settings-agents-dark", scene_m3_settings_agents_dark),
        (
            "m3-settings-custom-acp-light",
            scene_m3_settings_custom_acp_light,
        ),
        (
            "m3-settings-custom-acp-dark",
            scene_m3_settings_custom_acp_dark,
        ),
        ("rfc06-agents-detail-light", scene_rfc06_agents_detail_light),
        ("rfc06-agents-detail-dark", scene_rfc06_agents_detail_dark),
        (
            "per-instance-auth-antigravity-light",
            scene_per_instance_auth_antigravity_light,
        ),
        (
            "per-instance-auth-antigravity-dark",
            scene_per_instance_auth_antigravity_dark,
        ),
        (
            "per-instance-auth-claude-gateway-light",
            scene_per_instance_auth_claude_gateway_light,
        ),
        (
            "per-instance-auth-claude-gateway-dark",
            scene_per_instance_auth_claude_gateway_dark,
        ),
        ("wizard-step1-select-light", scene_wizard_step1_select_light),
        ("wizard-step1-select-dark", scene_wizard_step1_select_dark),
        (
            "wizard-step2-identity-light",
            scene_wizard_step2_identity_light,
        ),
        (
            "wizard-step2-identity-dark",
            scene_wizard_step2_identity_dark,
        ),
        ("wizard-step3-auth-light", scene_wizard_step3_auth_light),
        ("wizard-step3-auth-dark", scene_wizard_step3_auth_dark),
        (
            "wizard-step4-auth-agy-light",
            scene_wizard_step4_auth_agy_light,
        ),
        (
            "wizard-step4-auth-agy-dark",
            scene_wizard_step4_auth_agy_dark,
        ),
        (
            "version-control-update-light",
            scene_version_control_update_light,
        ),
        (
            "version-control-update-dark",
            scene_version_control_update_dark,
        ),
        (
            "version-control-picker-light",
            scene_version_control_picker_light,
        ),
        (
            "version-control-picker-dark",
            scene_version_control_picker_dark,
        ),
        ("usage-limits-detail-light", scene_usage_limits_detail_light),
        ("usage-limits-detail-dark", scene_usage_limits_detail_dark),
        ("usage-detail-drawer-light", scene_usage_detail_drawer_light),
        ("usage-detail-drawer-dark", scene_usage_detail_drawer_dark),
        ("usage-quotas-light", scene_usage_quotas_light),
        ("usage-quotas-dark", scene_usage_quotas_dark),
        (
            "settings-browser-use-light",
            scene_settings_browser_use_light,
        ),
        ("settings-browser-use-dark", scene_settings_browser_use_dark),
        (
            "settings-browser-use-advanced-light",
            scene_settings_browser_use_advanced_light,
        ),
        (
            "settings-computer-use-light",
            scene_settings_computer_use_light,
        ),
        (
            "settings-computer-use-dark",
            scene_settings_computer_use_dark,
        ),
        (
            "usage-quotas-antigravity-light",
            scene_usage_quotas_antigravity_light,
        ),
        (
            "usage-quotas-antigravity-dark",
            scene_usage_quotas_antigravity_dark,
        ),
        (
            "usage-quotas-unavailable-light",
            scene_usage_quotas_unavailable_light,
        ),
        ("usage-date-picker-light", scene_usage_date_picker_light),
        ("usage-ring-menu-light", scene_usage_ring_menu_light),
        (
            "usage-hover-card-collapsed-light",
            scene_usage_hover_card_collapsed_light,
        ),
        (
            "usage-hover-card-collapsed-dark",
            scene_usage_hover_card_collapsed_dark,
        ),
        (
            "usage-hover-card-expanded-light",
            scene_usage_hover_card_expanded_light,
        ),
        (
            "composer-context-popover-light",
            scene_composer_context_popover_light,
        ),
        (
            "composer-context-popover-dark",
            scene_composer_context_popover_dark,
        ),
        (
            "composer-context-high-light",
            scene_composer_context_high_light,
        ),
        (
            "automation-live-preview-light",
            scene_automation_live_preview_light,
        ),
        (
            "automation-live-preview-dark",
            scene_automation_live_preview_dark,
        ),
        (
            "usage-thread-details-light",
            scene_usage_thread_details_light,
        ),
        ("usage-thread-details-dark", scene_usage_thread_details_dark),
        (
            "settings-general-defaults-light",
            scene_settings_general_defaults_light,
        ),
        (
            "settings-general-defaults-dark",
            scene_settings_general_defaults_dark,
        ),
        (
            "usage-composer-banner-light",
            scene_usage_composer_banner_light,
        ),
        (
            "usage-composer-banner-dark",
            scene_usage_composer_banner_dark,
        ),
        ("rfc06-agents-add-light", scene_rfc06_agents_add_light),
        ("rfc06-agents-add-dark", scene_rfc06_agents_add_dark),
        (
            "rfc06-model-picker-accounts-light",
            scene_rfc06_model_picker_accounts_light,
        ),
        (
            "rfc06-model-picker-accounts-dark",
            scene_rfc06_model_picker_accounts_dark,
        ),
        ("rfc06v2-agents-light", scene_rfc06v2_agents_light),
        ("rfc06v2-agents-dark", scene_rfc06v2_agents_dark),
        (
            "rfc06v2-model-picker-light",
            scene_rfc06v2_model_picker_light,
        ),
        ("rfc06v2-model-picker-dark", scene_rfc06v2_model_picker_dark),
        ("effort-picker-neon-light", scene_effort_picker_neon_light),
        ("effort-picker-neon-dark", scene_effort_picker_neon_dark),
        (
            "effort-picker-orchestrator-light",
            scene_effort_picker_orchestrator_light,
        ),
        (
            "effort-picker-orchestrator-dark",
            scene_effort_picker_orchestrator_dark,
        ),
        (
            "effort-agents-antigravity-light",
            scene_effort_agents_antigravity_light,
        ),
        (
            "effort-agents-antigravity-dark",
            scene_effort_agents_antigravity_dark,
        ),
        ("t3mi-agents-list-light", scene_t3mi_agents_list_light),
        ("t3mi-agents-list-dark", scene_t3mi_agents_list_dark),
        ("t3mi-add-instance-light", scene_t3mi_add_instance_light),
        ("opencode-server-light", scene_opencode_server_light),
        ("opencode-server-dark", scene_opencode_server_dark),
        ("agent-full-width-light", scene_agent_full_width_light),
        ("claude-config-light", scene_claude_setup_light),
        ("claude-config-dark", scene_claude_setup_dark),
        ("agent-references-dark", scene_agent_references_dark),
        ("agent-projects-light", scene_agent_projects_light),
        ("agent-projects-dark", scene_agent_projects_dark),
        ("agent-managed-codex-light", scene_managed_codex_light),
        ("agent-managed-codex-dark", scene_managed_codex_dark),
        ("agent-enterprise-dark", scene_enterprise_setup_dark),
        ("agent-local-command-dark", scene_local_command_dark),
        ("agent-manual-registry-light", scene_manual_registry_light),
        ("t3mi-add-instance-dark", scene_t3mi_add_instance_dark),
        (
            "t3mi-model-picker-opencode-light",
            scene_t3mi_model_picker_opencode_light,
        ),
        (
            "t3mi-model-picker-opencode-dark",
            scene_t3mi_model_picker_opencode_dark,
        ),
        ("onboarding-modal-light", scene_onboarding_modal_light),
        ("onboarding-modal-dark", scene_onboarding_modal_dark),
        (
            "settings-general-update-light",
            scene_settings_general_update_light,
        ),
        (
            "settings-general-update-dark",
            scene_settings_general_update_dark,
        ),
        (
            "settings-mobile-apns-light",
            scene_settings_mobile_apns_light,
        ),
        ("settings-mobile-apns-dark", scene_settings_mobile_apns_dark),
        (
            "p0-1-queue-plan-running-light",
            scene_p0_1_queue_plan_running_light,
        ),
        ("p0-1-plan-approval-light", scene_p0_1_plan_approval_light),
        ("p0-1-diff-approval-light", scene_p0_1_diff_approval_light),
        ("bots-collapsed-light", scene_bots_collapsed_light),
        ("bots-collapsed-dark", scene_bots_collapsed_dark),
        ("bots-topics-light", scene_bots_topics_light),
        ("browser-start-dark", scene_browser_start_dark),
        ("bots-drawer-light", scene_bots_drawer_light),
        ("bots-drawer-dark", scene_bots_drawer_dark),
        ("bots-drawer-subpage-light", scene_bots_drawer_subpage_light),
        ("bots-drawer-subpage-dark", scene_bots_drawer_subpage_dark),
        ("bots-welcome-dark", scene_bots_welcome_dark),
        ("bots-routine-picker-light", scene_bots_routine_picker_light),
        ("bots-learning-light", scene_bots_learning_light),
        ("bots-learning-dark", scene_bots_learning_dark),
        ("bots-skills-light", scene_bots_skills_light),
        ("bots-skills-dark", scene_bots_skills_dark),
        ("bots-connectors-light", scene_bots_connectors_light),
        ("bots-connectors-dark", scene_bots_connectors_dark),
        ("bots-channel-light", scene_bots_channel_light),
        ("bots-channel-dark", scene_bots_channel_dark),
        (
            "home-schedules-empty-light",
            scene_home_schedules_empty_light,
        ),
        ("home-schedules-empty-dark", scene_home_schedules_empty_dark),
        ("home-schedules-light", scene_home_schedules_light),
        ("home-schedules-dark", scene_home_schedules_dark),
        ("home-schedules-form-light", scene_home_schedules_form_light),
        ("home-schedules-form-dark", scene_home_schedules_form_dark),
        (
            "home-schedules-model-picker-light",
            scene_home_schedules_model_picker_light,
        ),
        (
            "home-schedules-model-picker-dark",
            scene_home_schedules_model_picker_dark,
        ),
        ("home-schedules-edit-light", scene_home_schedules_edit_light),
        (
            "home-schedules-history-dark",
            scene_home_schedules_history_dark,
        ),
        (
            "settings-subagents-editor-light",
            scene_settings_subagents_editor_light,
        ),
        (
            "settings-subagents-editor-dark",
            scene_settings_subagents_editor_dark,
        ),
        (
            "settings-subagents-model-picker-light",
            scene_settings_subagents_model_picker_light,
        ),
        (
            "settings-subagents-model-picker-dark",
            scene_settings_subagents_model_picker_dark,
        ),
        ("home-first-use-light", scene_home_first_use_light),
        ("home-first-use-dark", scene_home_first_use_dark),
        ("assistant-create-light", scene_assistant_create_light),
        ("assistant-create-dark", scene_assistant_create_dark),
        ("kb-workspace-light", scene_kb_workspace_light),
        ("kb-note-find", scene_kb_note_find),
        ("kb-search", scene_kb_search),
        ("kb-ask-light", scene_kb_ask),
        ("kb-ask-conflict-dark", scene_kb_ask_conflict),
        ("kb-library", scene_kb_library),
        ("kb-properties", scene_kb_properties),
        ("kb-split", scene_kb_split),
        ("kb-settings-wide", scene_kb_settings_wide),
        ("kb-workspace-dark", scene_kb_workspace_dark),
        (
            "kb-workspace-inspector-light",
            scene_kb_workspace_inspector_light,
        ),
        (
            "kb-workspace-settings-light",
            scene_kb_workspace_settings_light,
        ),
        (
            "kb-workspace-settings-dark",
            scene_kb_workspace_settings_dark,
        ),
        ("kb-graph-light", scene_kb_graph_light),
        ("kb-graph-dark", scene_kb_graph_dark),
        ("kb-dataview-board-light", scene_kb_dataview_board_light),
        ("kb-dataview-table-light", scene_kb_dataview_table_light),
        ("kb-approval-diff-light", scene_kb_approval_diff_light),
        ("kb-distill-light", scene_kb_distill),
        ("kb-manual-sections", ui::kb::manual::scene::sections),
        ("kb-manual-edit", ui::kb::manual::scene::edit),
        ("kb-manual-light", ui::kb::manual::scene::light),
        ("kb-manual-dark", ui::kb::manual::scene::dark),
        ("kb-review-light", ui::kb::review::scene::queue),
        ("kb-setup-start", ui::kb::setup::start),
        ("kb-setup-transfer", ui::kb::setup::transfer),
        ("kb-setup-transfer-dark", ui::kb::setup::transfer_dark),
        ("kb-setup-preview", ui::kb::setup::preview),
        ("kb-review-sidebar", ui::kb::review::scene::sidebar),
        ("kb-review-menu", ui::kb::review::scene::menu),
        ("kb-review-detail", ui::kb::review::scene::detail),
        ("kb-review-dark", ui::kb::review::scene::dark),
        ("kb-review-cases", ui::kb::review::scene::cases),
        ("kb-search-light", scene_kb_question_search),
        ("kb-property-search-dark", scene_kb_property_search),
        ("kb-distill-review-dark", scene_kb_distill_review),
        ("kb-import-light", scene_kb_import_light),
        ("kb-import-dark", scene_kb_import_dark),
        ("kb-import-report-light", scene_kb_import_report_light),
    ];
    spec.poll = Some(|s: &mut DesktopState, now, tx| {
        s.workbench.browser_pane.set_scale_factor(tx.scale());
        let mut changed = s.poll_runtime();
        changed |= s.kb_poll_write_deadlines(tx);
        changed |= s.poll_pairing(tx);
        let (ghost_status, telemetry_changed) = s.poll_cua_visual_telemetry_with_change();
        changed |= telemetry_changed;
        match ghost_status {
            ui::cua_ghost_cursor_overlay::GhostTickStatus::Animating => {
                tx.wake_after(std::time::Duration::from_millis(16));
            }
            ui::cua_ghost_cursor_overlay::GhostTickStatus::VisibleIdle => {
                tx.wake_after(std::time::Duration::from_millis(100));
            }
            ui::cua_ghost_cursor_overlay::GhostTickStatus::Idle => {}
        }
        changed |= s.poll_image_lightbox(now, tx);
        changed |= s.sync_runtime_font_families(tx);
        changed |= s.sync_runtime_color_scheme(tx);
        changed |= s.drain_pending_transcript_scroll(tx);
        changed |= s.try_drain_pending_diff_scroll(tx);
        changed |= s.poll_desktop_activity_heartbeat(std::time::Instant::now());
        changed
    });
    spec.on_key = Some(ui::handle_global_shortcut);

    let mut app = App::new(spec)
        .titlebar(Titlebar::new(40.0).traffic_lights(14.0, 14.0))
        .color_scheme(ColorScheme::Light)
        .on_key_capture(|s: &mut DesktopState, _ev, _tx| {
            s.record_user_interaction(std::time::Instant::now());
            false
        })
        .on_focus(|s: &mut DesktopState, focused, _tx| {
            let became_focused = focused && !s.window_focused;
            s.window_focused = focused;
            if !focused {
                s.workbench.browser_pane.handle_focus_change(false);
            }
            s.sync_cua_pip_overlays();
            if became_focused
                && ((s.nav == state::PrimaryNav::Settings
                    && s.settings.section == SettingsSection::ComputerUse)
                    || s.workbench.computer_use_pane.awaiting_permission.is_some())
            {
                s.workbench.computer_use_pane.refresh_permissions_only();
            }
            let now = std::time::Instant::now();
            if focused {
                s.record_user_interaction(now);
            }
            let _ = s.poll_desktop_activity_heartbeat(now);
        })
        .on_close_request(|s: &mut DesktopState, tx| {
            if s.kb_request_exit(ui::kb::ExitIntent::Close, tx) {
                rune::CloseResponse::Close
            } else {
                rune::CloseResponse::Defer
            }
        })
        .on_quit_request(|s: &mut DesktopState, tx| {
            if s.kb_request_exit(ui::kb::ExitIntent::Quit, tx) {
                rune::QuitResponse::Quit
            } else {
                rune::QuitResponse::Defer
            }
        })
        .on_reopen(handle_app_reopen)
        .on_ime(DesktopState::on_ime);

    let start_in_kb = !is_snap_mode
        && std::env::var("PIGCODE_KB_INITIAL")
            .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true"));
    // The dedicated editor favours keystroke latency. Other launches
    // retain Rune's standard frame queue, including animation-heavy views.
    if cfg!(target_os = "macos") && start_in_kb {
        app = app.frame_latency(1);
    }
    // Enable native transparent window surface on macOS (for `NSVisualEffectView(.sidebar)`)
    // and Windows 11 (for `WindowBackdrop::Mica`).
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        app = app.window_options(WindowOptions {
            transparent: true,
            ..Default::default()
        });
    }
    if cfg!(target_os = "windows") {
        app = app.window_backdrop(WindowBackdrop::Mica);
    }

    let handle = app.handle();
    let wake_handle = handle.clone();
    let focus_handle = handle.clone();
    let shared_excluded_windows = pigcode_computer_use_native::ExcludedWindowRegistry::new();
    let cua_pip_window_overlays = if !is_snap_mode {
        ui::cua_pip_window_overlay::register_cua_pip_window_overlays(
            &mut app,
            shared_excluded_windows.clone(),
        )
    } else {
        Vec::new()
    };
    let cua_indicator_overlay = if !is_snap_mode {
        Some(ui::cua_pip_overlay::register_cua_indicator_overlay(
            &mut app,
            shared_excluded_windows.clone(),
        ))
    } else {
        None
    };
    let ghost_cursor_overlays = if !is_snap_mode {
        ui::cua_ghost_cursor_overlay::register_ghost_cursor_overlays(
            &mut app,
            shared_excluded_windows.clone(),
        )
    } else {
        Vec::new()
    };

    app.on_ready(move |win| {
        let wh = wake_handle.clone();
        let fh = focus_handle.clone();
        let eh = win.clone();
        let own_win_num = win.window_number();
        let cua_pip_windows_ready = cua_pip_window_overlays.clone();
        let cua_indicator_ready = cua_indicator_overlay.clone();
        let ghost_overlays_ready = ghost_cursor_overlays.clone();
        let shared_excluded_ready = shared_excluded_windows.clone();
        handle.update(move |s, _tx| {
            let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wh.wake());
            let set_exclude_cb: Arc<dyn Fn(bool) + Send + Sync> =
                Arc::new(move |exclude| eh.set_exclude_from_capture(exclude));
            s.wake_cb = Some(Arc::clone(&wake_cb));
            s.focus_window_cb = Some(Arc::new(move || fh.focus()));
            s.workbench.files.attach_wake_cb(Arc::clone(&wake_cb));
            let resolved_profile_dir = pigcode_host::HostConfig::resolve(None)
                .unwrap_or_else(|_| pigcode_host::HostConfig::local_default())
                .profile_dir;
            s.local_profile_dir = Some(resolved_profile_dir.clone());
            s.workbench
                .browser_pane
                .attach_runtime_context(resolved_profile_dir, Arc::clone(&wake_cb));
            s.workbench
                .computer_use_pane
                .replace_excluded_windows(shared_excluded_ready);
            s.workbench.computer_use_pane.attach_window_context(
                Arc::clone(&wake_cb),
                set_exclude_cb,
                own_win_num,
            );
            s.set_cua_pip_window_overlays(cua_pip_windows_ready);
            if let Some(ind_ov) = cua_indicator_ready {
                s.attach_cua_indicator_overlay(ind_ov);
            }
            let cua_visual_bus = pigcode_computer_use::CuaVisualEventBus::new();
            cua_visual_bus.set_wake(Arc::clone(&wake_cb));
            s.cua_visual_bus = Arc::clone(&cua_visual_bus);
            s.set_ghost_cursor_overlays(ghost_overlays_ready);
            s.attach_attachment_wake_cb(Arc::clone(&wake_cb));
            if !is_snap_mode {
                s.allow_startup_update_check = true;
                let bridge = HostBridge::start_default_with_computer_use(
                    Arc::clone(&wake_cb),
                    Some(s.workbench.computer_use_pane.kill_switch.clone()),
                    Some(s.workbench.computer_use_pane.excluded_windows.clone()),
                    Some(cua_visual_bus),
                );
                s.attach_host_bridge(bridge);
                if start_in_kb && s.kb_feature_enabled() {
                    s.nav = state::PrimaryNav::KnowledgeBase;
                }
            }
        });
    })
    .run();

    if !is_snap_mode {
        rune::release_instance();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        MAIN_MIN_W, PaletteFilter, PrimaryNav, RAIL_COLLAPSED_W, RAIL_EXPANDED_W,
        SIDEBAR_DEFAULT_W, WORKBENCH_DEFAULT_W, WorkbenchTab, WorkbenchTabKind,
    };
    use crate::ui::command_palette::{filtered_entries, handle_palette_key};
    use rune::{Cursor, Env, Key, KeyEvent, Mods, Runtime, SystemMaterial};

    fn key(k: Key) -> KeyEvent {
        KeyEvent {
            key: k,
            mods: Mods::default(),
        }
    }

    #[test]
    fn gate1_chinese_ime_preedit_never_triggers_submit_or_popup_collision() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);

        // Type "@" to open the mention popup.
        rt.key(key(Key::Text("@".into())));
        rt.frame(0.0);
        assert!(rt.state.composer.active_trigger().is_some());
        assert!(!rt.state.composer.filtered_candidates().is_empty());

        // Start Chinese IME composition while popup trigger is active.
        rt.ime(Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
        rt.frame(0.0);
        assert!(rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.submit_count, 0);

        // Pressing Enter, Escape, or Down during Preedit must NEVER submit or change popup index.
        rt.key(key(Key::Enter));
        rt.key(key(Key::Escape));
        rt.key(key(Key::Down));
        rt.frame(0.0);
        assert_eq!(
            rt.state.composer.submit_count, 0,
            "Preedit Enter must never send message"
        );
        assert_eq!(
            rt.state.composer.popup_active, 0,
            "Preedit Down must not hijack popup selection"
        );

        // Commit Chinese text via IME.
        rt.ime(Ime::Commit("中文".into()));
        rt.frame(0.0);
        assert!(!rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.edit.text, "@中文");

        // Clear and test @ mention insertion + Shift+Enter newline + Enter submit.
        rt.update(|s, _| {
            s.composer.edit.replace_text("检查 @ter");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.filtered_candidates().len(), 2);

        // Down selects second match, Enter inserts atomic pill.
        rt.key(key(Key::Down));
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(
            rt.state.composer.submit_count, 0,
            "Enter on popup chooses candidate, not submit"
        );
        assert_eq!(rt.state.composer.edit.pills().count(), 1);

        // Shift+Enter inserts newline without submitting.
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 0);
        assert!(rt.state.composer.edit.text.contains('\n'));

        // Plain Enter now submits the message with its pill preserved.
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 1);
        let last = rt
            .state
            .composer
            .messages
            .last()
            .expect("submitted message");
        assert_eq!(last.pills.len(), 1);
        assert!(rt.state.composer.edit.text.is_empty());
    }

    #[test]
    fn file_tree_catches_terminal_writes_on_entry_and_while_visible_without_losing_drafts() {
        use std::{fs, time::Duration};
        let profile = tempfile::tempdir().unwrap();
        let root = profile.path().join("draft-workspace");
        fs::create_dir(&root).unwrap();
        let mut state = DesktopState::new_live();
        state.local_profile_dir = Some(profile.path().to_owned());
        state.wake_cb = Some(std::sync::Arc::new(|| {}));
        state.workbench.files = crate::workspace_fs::WorkspaceFilesState::from_root(root.clone());
        state.workbench.open_new_tab();
        state.workbench.open = true;
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
        let wait_for = |rt: &mut Runtime<DesktopState>, file: &str| {
            assert!(
                poll_until(rt, Duration::from_secs(5), |s| {
                    s.workbench
                        .files
                        .visible_tree_rows()
                        .iter()
                        .any(|(entry, _)| entry.rel_path == file)
                }),
                "missing file {file}"
            );
        };
        fs::write(root.join("first.txt"), "saved").unwrap();
        rt.click("wb-launch-files");
        wait_for(&mut rt, "first.txt");
        rt.update(|s, _| {
            let files = &mut s.workbench.files;
            assert!(files.start_editing("first.txt"));
            files
                .drafts
                .get_mut("first.txt")
                .unwrap()
                .edit
                .replace_text("unsaved");
            files.sync_draft_dirty("first.txt");
        });
        fs::write(root.join("second.txt"), "from another terminal").unwrap();
        wait_for(&mut rt, "second.txt");
        rt.click("workbench-add-tab-btn");
        rt.update(|s, _| {
            s.poll_runtime();
        });
        assert!(rt.state.visible_tree_watch.is_none());
        fs::write(root.join("third.txt"), "while hidden").unwrap();
        rt.click("wb-tab-tab:files");
        wait_for(&mut rt, "third.txt");
        let draft = &rt.state.workbench.files.drafts["first.txt"];
        assert!(draft.dirty);
        assert_eq!(draft.edit.text, "unsaved");
        assert_eq!(fs::read_to_string(root.join("first.txt")).unwrap(), "saved");
    }

    #[test]
    fn paste_reaches_only_the_visible_focused_terminal() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::default(),
        );
        rt.click("terminal_surface");
        rt.paste("echo 测试");
        rt.frame(0.0);
        let bottom = rt.state.active_bottom_terminal().unwrap();
        assert_eq!(
            bottom.sent_bytes_log.last().unwrap(),
            "echo 测试".as_bytes()
        );
        let mut seq = 0;
        rt.update(|s, _| seq = s.open_new_workbench_terminal());
        rt.frame(0.3);
        rt.click(&format!("wb_terminal_surface_{seq}"));
        rt.update(|s, _| {
            let term = s.workbench.terminals.get_mut(&seq).unwrap();
            if let crate::terminal_view::TerminalBackend::InMemory(emu) = &mut term.backend {
                emu.feed(b"\x1b[?2004h");
            }
            term.refresh_snapshot();
        });
        rt.paste("one\r\ntwo\x1b[201~");
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.terminals[&seq]
                .sent_bytes_log
                .last()
                .unwrap(),
            b"\x1b[200~one\ntwo[201~\x1b[201~"
        );
        assert_eq!(
            rt.state
                .active_bottom_terminal()
                .unwrap()
                .sent_bytes_log
                .len(),
            1
        );
        rt.click("workbench-right-toggle");
        rt.frame(0.3);
        rt.paste("should not be sent to a hidden terminal");
        rt.frame(0.0);
        assert_eq!(rt.state.workbench.terminals[&seq].sent_bytes_log.len(), 1);
        assert_eq!(
            rt.state
                .active_bottom_terminal()
                .unwrap()
                .sent_bytes_log
                .len(),
            1
        );
    }

    #[test]
    fn gate2_terminal_grid_renders_cjk_stress_resize_and_ctrl_c_headlessly() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        assert!(rt.find("terminal_surface").is_some());
        assert!(rt.find("terminal_grid").is_some());
        assert!(
            rt.state
                .active_bottom_terminal()
                .expect("bottom terminal")
                .resize_count
                >= 1,
            "on_layout should fit terminal to pane size"
        );
        let initial_size = rt
            .state
            .active_bottom_terminal()
            .expect("bottom terminal")
            .size;

        // Shrink window and confirm terminal cols/rows shrink cleanly without grid_el blocking flex shrink.
        rt.set_viewport((960.0, 600.0), 2.0);
        rt.frame(2.0 / 60.0);
        rt.frame(3.0 / 60.0);
        let shrunk_size = rt
            .state
            .active_bottom_terminal()
            .expect("bottom terminal")
            .size;
        assert!(
            shrunk_size.cols < initial_size.cols && shrunk_size.rows < initial_size.rows,
            "expected terminal to shrink from {:?}, got {:?}",
            initial_size,
            shrunk_size
        );

        // Trigger 50k throughput burst and verify grid renders cleanly with row-level reuse on next frame.
        rt.update(|s, _| {
            s.active_bottom_terminal_mut()
                .expect("term")
                .run_50k_stress()
        });
        rt.frame(4.0 / 60.0);
        assert!(
            rt.state
                .active_bottom_terminal()
                .expect("term")
                .snapshot
                .history_lines
                > 1000
        );
        let misses_after_burst = rt
            .state
            .active_bottom_terminal()
            .expect("term")
            .cache_misses;
        assert!(misses_after_burst > 0);

        // Rebuilding with no new bytes hits 100% of cached Rc<GridRow> rows.
        rt.update(|s, _| {
            s.active_bottom_terminal_mut()
                .expect("term")
                .rebuild_grid_rows()
        });
        let term = rt.state.active_bottom_terminal().expect("term");
        assert_eq!(term.cache_misses, 0);
        assert_eq!(term.cache_hits, term.snapshot.rows);

        // Focus terminal and send Ctrl+C and Escape.
        rt.update(|s, tx| s.focus_terminal(tx));
        rt.frame(5.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        rt.key(key(Key::Escape));
        rt.frame(6.0 / 60.0);
        let term = rt.state.active_bottom_terminal().expect("term");
        assert!(term.sent_bytes_log.iter().any(|b| b == &[0x03]));
        assert!(term.sent_bytes_log.iter().any(|b| b == &[0x1b]));

        // Verify CJK selection extraction works cleanly on the rendered grid.
        rt.update(|s, _| {
            let t = s.active_bottom_terminal_mut().expect("term");
            if let terminal_view::TerminalBackend::InMemory(emu) = &mut t.backend {
                emu.feed("\x1b[2J\x1b[H你好世界 Rust\r\n".as_bytes());
            }
            t.refresh_snapshot();
            t.selection_anchor = Some((0, 0));
            t.selection_head = Some((0, 12));
            t.rebuild_grid_rows();
        });
        assert_eq!(
            rt.state
                .active_bottom_terminal()
                .expect("term")
                .selected_text()
                .as_deref(),
            Some("你好世界 Rust")
        );
    }

    #[test]
    fn m2_primary_rail_only_has_home_and_settings_and_snaps_cleanly() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        assert!(rt.find("rail-nav-home").is_some());
        assert!(rt.find("rail-nav-settings").is_some());
        assert!(rt.find("topbar-search-pill").is_some());
        assert!(rt.find("unified-content-container").is_some());

        rt.update(|s, _| {
            s.rail_width = 130.0;
            s.snap_rail_after_drag();
        });
        assert_eq!(rt.state.rail_width, RAIL_EXPANDED_W);
        assert!(rt.state.rail_is_expanded());

        rt.update(|s, _| {
            s.rail_width = 80.0;
            s.snap_rail_after_drag();
        });
        assert_eq!(rt.state.rail_width, RAIL_COLLAPSED_W);
        assert!(!rt.state.rail_is_expanded());
    }

    #[test]
    fn m2_new_thread_fits_inside_center_column_with_sidebar_and_workbench_open() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);

        // Simulate clicking "新会话" in sidebar while BOTH sidebar & workbench & terminal are open.
        let (nx, ny) = rt
            .find("sidebar-new-thread")
            .expect("sidebar-new-thread button");
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(0.0);
        assert_eq!(rt.state.home_view, HomeView::NewThread);

        let (main_rect, _) = rt.presented("home-main-column").expect("home-main-column");
        let (frame_rect, _) = rt
            .presented("new-thread-composer-frame")
            .expect("new-thread-composer-frame");
        let (send_rect, _) = rt
            .presented("composer-send-btn")
            .expect("composer-send-btn");

        assert!(
            frame_rect[0] >= main_rect[0] - 0.5,
            "composer left {} overflowed past main column left {}",
            frame_rect[0],
            main_rect[0]
        );
        assert!(
            frame_rect[0] + frame_rect[2] <= main_rect[0] + main_rect[2] + 0.5,
            "composer right {} overflowed past main column right {}",
            frame_rect[0] + frame_rect[2],
            main_rect[0] + main_rect[2]
        );
        assert!(
            send_rect[0] + send_rect[2] <= frame_rect[0] + frame_rect[2] + 0.5,
            "send button right {} clipped outside composer frame right {}",
            send_rect[0] + send_rect[2],
            frame_rect[0] + frame_rect[2]
        );
    }

    #[test]
    fn m2_splitters_drag_sidebar_workbench_and_terminal_within_bounds() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Drag sidebar splitter right by +60pt.
        let (sx, sy) = rt
            .find("sidebar-splitter-handle")
            .expect("sidebar-splitter-handle");
        rt.pointer_down(sx, sy);
        rt.frame(0.0);
        rt.pointer_move(sx + 60.0, sy);
        rt.frame(0.0);
        rt.pointer_up(sx + 60.0, sy);
        rt.frame(0.0);
        assert!(
            (rt.state.sidebar_width - (SIDEBAR_DEFAULT_W + 60.0)).abs() < 2.0,
            "expected sidebar_width ~{}, got {}",
            SIDEBAR_DEFAULT_W + 60.0,
            rt.state.sidebar_width
        );

        // Drag workbench splitter left by -70pt (widens right workbench by +70pt).
        let (wx, wy) = rt
            .find("workbench-splitter-handle")
            .expect("workbench-splitter-handle");
        rt.pointer_down(wx, wy);
        rt.frame(0.0);
        rt.pointer_move(wx - 70.0, wy);
        rt.frame(0.0);
        rt.pointer_up(wx - 70.0, wy);
        rt.frame(0.0);
        assert!(
            (rt.state.workbench.width - (WORKBENCH_DEFAULT_W + 70.0)).abs() < 2.0,
            "expected workbench.width ~{}, got {}",
            WORKBENCH_DEFAULT_W + 70.0,
            rt.state.workbench.width
        );

        // Extreme drag must still keep center pane >= MAIN_MIN_W.
        rt.update(|s, _| s.set_workbench_width(2000.0));
        rt.frame(0.0);
        let (main_rect, _) = rt.presented("home-main-column").expect("home-main-column");
        assert!(
            main_rect[2] >= MAIN_MIN_W - 2.0,
            "center pane crushed below MAIN_MIN_W: {}",
            main_rect[2]
        );

        // Drag bottom terminal splitter up by -80pt (increases drawer fraction).
        let before_frac = rt.state.terminal_drawer_frac;
        let (tx, ty) = rt
            .find("terminal-splitter-handle")
            .expect("terminal-splitter-handle");
        rt.pointer_down(tx, ty);
        rt.frame(0.0);
        rt.pointer_move(tx, ty - 80.0);
        rt.frame(0.0);
        rt.pointer_up(tx, ty - 80.0);
        rt.frame(0.0);
        assert!(
            rt.state.terminal_drawer_frac > before_frac + 0.05,
            "expected terminal_drawer_frac to increase from {before_frac}, got {}",
            rt.state.terminal_drawer_frac
        );
    }

    #[test]
    fn m2_terminal_collapse_and_expand_stays_locked_to_composer_every_frame() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Click the thread-header terminal toggle button to collapse.
        let (bx, by) = rt
            .find("panel-terminal-toggle")
            .expect("panel-terminal-toggle");
        let stack = rt.elements_at(bx, by);
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.state.terminal_drawer_open,
            "click at ({bx}, {by}) did not toggle terminal; stack={stack:?}"
        );

        let mut saw_mid_frame = false;
        for step in 0..40 {
            rt.frame(1.0 / 60.0);
            let (body_r, _) = rt
                .presented("active-thread-body")
                .expect("active-thread-body");
            let (dock_r, _) = rt
                .presented("thread-composer-dock")
                .expect("thread-composer-dock");
            let (term_r, _) = rt.presented("terminal-drawer").expect("terminal-drawer");
            if term_r[3] > 10.0 && term_r[3] < 160.0 {
                saw_mid_frame = true;
            }
            let body_bottom = body_r[1] + body_r[3];
            let dock_bottom = dock_r[1] + dock_r[3];
            assert!(
                (term_r[1] - body_bottom).abs() <= 2.0,
                "collapse frame {step}: body_bottom={body_bottom}, term_top={}",
                term_r[1]
            );
            assert!(
                (term_r[1] - dock_bottom).abs() <= 2.0,
                "collapse frame {step}: composer_dock_bottom={dock_bottom}, term_top={}",
                term_r[1]
            );
        }
        assert!(
            saw_mid_frame,
            "expected smooth intermediate collapse animation frames"
        );

        // Click the real topbar terminal toggle button again to expand.
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.terminal_drawer_open);

        let mut saw_expand_mid = false;
        for step in 0..40 {
            rt.frame(1.0 / 60.0);
            let (body_r, _) = rt
                .presented("active-thread-body")
                .expect("active-thread-body");
            let (dock_r, _) = rt
                .presented("thread-composer-dock")
                .expect("thread-composer-dock");
            let (term_r, _) = rt.presented("terminal-drawer").expect("terminal-drawer");
            if term_r[3] > 10.0 && term_r[3] < 160.0 {
                saw_expand_mid = true;
            }
            let body_bottom = body_r[1] + body_r[3];
            let dock_bottom = dock_r[1] + dock_r[3];
            assert!(
                (term_r[1] - body_bottom).abs() <= 2.0,
                "expand frame {step}: body_bottom={body_bottom}, term_top={}",
                term_r[1]
            );
            assert!(
                (term_r[1] - dock_bottom).abs() <= 2.0,
                "expand frame {step}: composer_dock_bottom={dock_bottom}, term_top={}",
                term_r[1]
            );
        }
        assert!(
            saw_expand_mid,
            "expected smooth intermediate expand animation frames"
        );
    }

    #[test]
    fn m2_frosted_chrome_registers_light_popover_material_and_omits_sidebar_host_footer() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        if cfg!(target_os = "macos") {
            let mats = rt.system_materials();
            assert!(
                mats.iter().any(|m| m.material == SystemMaterial::Popover),
                "expected lighter SystemMaterial::Popover on frosted outer ring, got {mats:?}"
            );
        }

        // Duplicate collapse button inside workbench and host footer in sidebar must both be gone.
        assert!(rt.find("workbench-collapse-btn").is_none());
        assert!(rt.find("sidebar-host-footer").is_none());

        rt.update(|s, _| s.frosted_chrome = false);
        rt.frame(0.0);
        assert!(rt.system_materials().is_empty());

        // Restoring persisted Dark mode via UiPrefsLoaded must immediately synchronize Rune's
        // native window ColorScheme (`NSAppearance`) and switch macOS frosted chrome to the deeper
        // `Sidebar` material so the dark shell never launches with bright Light Aqua vibrancy.
        rt.update(|s, tx| {
            s.frosted_chrome = true;
            s.apply_ui_prefs(host_bridge::DesktopUiPrefs {
                theme_mode: Some("Dark".into()),
                ..Default::default()
            });
            assert!(
                s.sync_runtime_color_scheme(tx),
                "expected cold-start Dark UiPrefsLoaded to push ColorScheme::Dark"
            );
            assert_eq!(s.applied_color_scheme, ColorScheme::Dark);
            assert!(
                !s.sync_runtime_color_scheme(tx),
                "subsequent sync with unchanged theme_mode must be a no-op"
            );
        });
        rt.frame(0.0);
        if cfg!(target_os = "macos") {
            let mats = rt.system_materials();
            assert!(
                mats.iter().any(|m| m.material == SystemMaterial::Sidebar),
                "expected deeper SystemMaterial::Sidebar on dark frosted outer ring, got {mats:?}"
            );
        }
    }

    #[test]
    fn openbot_window_glass_inner_container_border_and_macos_settings_cards() {
        let appearance = ui::theme::AppearanceConfig::default();
        let dark_solid = ui::theme::PigcodeTheme::build_with_appearance_and_glass(
            true,
            ui::theme::AccentPreset::Graphite,
            &appearance,
            false,
        );
        let dark_glass = ui::theme::PigcodeTheme::build_with_appearance_and_glass(
            true,
            ui::theme::AccentPreset::Graphite,
            &appearance,
            true,
        );
        let light_glass = ui::theme::PigcodeTheme::build_with_appearance_and_glass(
            false,
            ui::theme::AccentPreset::Graphite,
            &appearance,
            true,
        );

        // Chrome and controls share the native backdrop, with stronger tint for floating surfaces.
        assert_eq!(dark_solid.pane_bg.a, 1.0);
        assert_eq!(dark_solid.container_bg.a, 1.0);
        assert_eq!(dark_solid.settings_card_bg.a, 1.0);
        assert!(dark_solid.container_border.a > 0.05);
        assert!(dark_solid.settings_card_border.a > 0.05);

        assert_eq!(dark_glass.pane_bg.a, 0.0);
        assert!(dark_glass.container_bg.a > 0.02 && dark_glass.container_bg.a < 0.20);
        assert!(dark_glass.settings_card_bg.a > 0.02 && dark_glass.settings_card_bg.a < 0.20);
        assert!(dark_glass.content_bg.a < 1.0 && dark_glass.content_bg.a > 0.0);
        assert!(dark_glass.elevated_bg.a < 1.0 && dark_glass.elevated_bg.a > 0.0);

        assert_eq!(light_glass.pane_bg.a, 0.0);
        assert!(light_glass.container_bg.a > 0.35 && light_glass.container_bg.a < 0.75);
        assert!(light_glass.settings_card_bg.a > 0.45 && light_glass.settings_card_bg.a < 0.80);
        assert!(
            light_glass.composer_tray_bg.a > 0.03 && light_glass.composer_tray_bg.a < 0.15,
            "light glass new-thread composer outer tray must use a subtle translucent tint so it stays visible over frosted light container_bg"
        );
        assert!(light_glass.content_bg.a < 1.0 && light_glass.content_bg.a > 0.0);
        assert!(light_glass.elevated_bg.a < 1.0 && light_glass.elevated_bg.a > 0.0);

        // Mounted unified inner container always renders its dedicated top border rim, and
        // Settings -> 外观 exposes the primary `透明窗口` toggle (`appearance-window-glass-toggle`).
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        assert!(
            rt.find("unified-content-container-border").is_some(),
            "expected unified inner container 1px border rim to be mounted"
        );

        rt.update(|s, _| s.open_settings(state::SettingsSection::Appearance));
        rt.frame(0.0);
        assert!(rt.state.frosted_chrome);
        assert!(
            rt.find("appearance-window-glass-toggle").is_some(),
            "expected 透明窗口 toggle in primary Appearance card"
        );
        rt.click("appearance-window-glass-toggle");
        rt.frame(0.0);
        assert!(
            !rt.state.frosted_chrome,
            "toggling 透明窗口 switch must turn frosted_chrome off"
        );
        rt.click("appearance-window-glass-toggle");
        rt.frame(0.0);
        assert!(
            rt.state.frosted_chrome,
            "toggling 透明窗口 switch again must turn frosted_chrome back on"
        );
    }

    #[test]
    fn m2_bottom_terminal_drawer_multi_tab_new_close_and_reopen_matches_electron() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.bottom_terminals.len(), 1);
        assert_eq!(rt.state.workbench.tabs.len(), 3);

        // Clicking `+` inside the bottom terminal drawer creates a second tab IN the bottom drawer
        // (NOT in the right workbench), with deduplicated folder title `pigcode (2)`.
        let (px, py) = rt
            .find("terminal-drawer-new-tab")
            .expect("terminal-drawer-new-tab");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert_eq!(rt.state.bottom_terminals.len(), 2);
        assert_eq!(rt.state.workbench.tabs.len(), 3);
        let titles = rt.state.bottom_terminal_titles();
        assert_eq!(titles.len(), 2);
        assert!(
            titles[1].ends_with("(2)"),
            "expected deduplicated second title ending with (2), got {titles:?}"
        );

        // Closing all bottom terminal tabs collapses the drawer; reopening spawns a fresh tab.
        let seqs: Vec<usize> = rt.state.bottom_terminals.iter().map(|t| t.seq).collect();
        rt.update(|s, _| {
            for seq in seqs {
                s.close_bottom_terminal(seq);
            }
        });
        assert!(!rt.state.terminal_drawer_open);
        assert!(rt.state.bottom_terminals.is_empty());

        rt.update(|s, _| s.toggle_terminal_drawer());
        assert!(rt.state.terminal_drawer_open);
        assert_eq!(rt.state.bottom_terminals.len(), 1);
    }

    #[test]
    fn m2_sidebar_project_collapse_menu_and_thread_header_details_work() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Clicking a project row collapses and re-expands its thread list.
        assert!(rt.find("thread-row-th_showcase").is_some());
        let (px, py) = rt
            .find("proj-row-proj_pigcode")
            .expect("proj-row-proj_pigcode");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert!(!rt.state.expanded_projects.contains("proj_pigcode"));
        assert!(rt.find("thread-row-th_showcase").is_none());

        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert!(rt.state.expanded_projects.contains("proj_pigcode"));
        assert!(rt.find("thread-row-th_showcase").is_some());

        // Thread header has compact main tab + details toggle popover (no legacy "已就绪" status).
        assert!(rt.find("thread-tab-main").is_some());
        let (dx, dy) = rt
            .find("thread-details-toggle")
            .expect("thread-details-toggle");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.0);
        assert!(rt.state.is_thread_details_visible());
        assert!(rt.find("thread-details-card").is_some());
    }

    #[test]
    fn m2_panel_layout_controls_relocate_maximize_and_use_trailing_tab_close() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Panel toggles no longer live in the outer window titlebar.
        assert!(rt.find("topbar-terminal-toggle").is_none());
        assert!(rt.find("topbar-workbench-toggle").is_none());

        // When workbench is open: main header has terminal toggle only; workbench bar has maximize + right toggle.
        assert!(rt.find("panel-terminal-toggle").is_some());
        assert!(rt.find("panel-right-toggle").is_none());
        assert!(rt.find("workbench-maximize-btn").is_some());
        assert!(rt.find("workbench-right-toggle").is_some());

        // Right workbench active tab close button sits on the TRAILING (right) side, unified with bottom terminal.
        let (tab_r, _) = rt.presented("wb-tab-tab:files").expect("wb-tab-tab:files");
        let (close_r, _) = rt
            .presented("wb-tab-close-tab:files")
            .expect("wb-tab-close-tab:files");
        assert!(
            close_r[0] > tab_r[0] + tab_r[2] * 0.5,
            "close button ({close_r:?}) should sit at trailing right of tab ({tab_r:?})"
        );

        // Clicking maximize hides main pane & workbench splitter and expands workbench full width.
        let (before_wb, _) = rt.presented("right-workbench").expect("right-workbench");
        let (mx, my) = rt
            .find("workbench-maximize-btn")
            .expect("workbench-maximize-btn");
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        for _ in 0..35 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.workbench.maximized);
        assert!(rt.find("home-main-column").is_none());
        // Maximized workbench keeps a left-edge drag handle inset inside its left border so
        // users can drag back right to restore split view without shadowing the sidebar splitter.
        assert!(rt.find("workbench-splitter-handle").is_some());
        assert!(rt.find("sidebar-splitter-handle").is_some());
        let (max_wb, _) = rt
            .presented("right-workbench")
            .expect("maximized workbench");
        assert!(
            max_wb[2] > before_wb[2] + 300.0,
            "expected maximized workbench width ({}) > docked width ({}) + 300",
            max_wb[2],
            before_wb[2]
        );

        // In Side Pane Full View, `workbench-right-toggle` is hidden in favor of
        // the `退出全视图` button (`workbench-maximize-btn`); exiting Full View restores it.
        assert!(rt.find("workbench-right-toggle").is_none());
        let (ex, ey) = rt
            .find("workbench-maximize-btn")
            .expect("exit full view button");
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        for _ in 0..35 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.workbench.maximized);

        // Clicking workbench-right-toggle closes workbench and moves right toggle into main header.
        let (rx, ry) = rt
            .find("workbench-right-toggle")
            .expect("workbench-right-toggle");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        for _ in 0..35 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.workbench.open);
        assert!(!rt.state.workbench.maximized);
        assert!(rt.find("home-main-column").is_some());
        assert!(rt.find("panel-right-toggle").is_some());

        // Clicking panel-right-toggle in main header re-opens workbench cleanly.
        let (ox, oy) = rt.find("panel-right-toggle").expect("panel-right-toggle");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.0);
        assert!(rt.state.workbench.open);
        assert!(rt.find("panel-right-toggle").is_none());
        assert!(rt.find("workbench-right-toggle").is_some());
    }

    #[test]
    fn m2_workbench_multi_tab_preview_close_and_reopen_stack() {
        let mut state = DesktopState::default();
        assert_eq!(state.workbench.tabs.len(), 3);

        // Preview tab replaces existing preview tab instead of accumulating duplicates.
        state.workbench.open_file_preview("Cargo.toml", false);
        assert_eq!(state.workbench.tabs.len(), 3);
        assert_eq!(
            state.workbench.active_tab_id.as_deref(),
            Some("tab:file:Cargo.toml")
        );

        // Promoting preview turns it into a pinned tab; next preview appends a new slot.
        state.workbench.promote_preview("tab:file:Cargo.toml");
        state.workbench.open_file_preview("src/index.ts", false);
        assert_eq!(state.workbench.tabs.len(), 4);

        // Closing pushes into recently_closed; reopen restores it cleanly.
        state.workbench.close_tab("tab:diff");
        assert_eq!(state.workbench.tabs.len(), 3);
        assert_eq!(state.workbench.recently_closed.len(), 1);

        state.reopen_last_closed_workbench_tab();
        assert_eq!(state.workbench.tabs.len(), 4);
        assert_eq!(state.workbench.active_tab_id.as_deref(), Some("tab:diff"));

        // Opening multiple terminal instances creates unique tab ids and real TerminalViewState entries.
        let seq1 = state.open_new_workbench_terminal();
        let seq2 = state.open_new_workbench_terminal();
        assert_ne!(seq1, seq2);
        assert!(state.workbench.terminals.contains_key(&seq1));
        assert!(state.workbench.terminals.contains_key(&seq2));
        assert!(
            state
                .workbench
                .tabs
                .iter()
                .filter(|t| matches!(t.kind, WorkbenchTabKind::Terminal(_)))
                .count()
                == 2
        );

        // Closing the last tab immediately closes the right workbench panel; toggling open spawns
        // a monochrome `"新标签页"` launcher whose surface choice replaces it in-place.
        let ids: Vec<String> = state.workbench.tabs.iter().map(|t| t.id.clone()).collect();
        for id in ids {
            state.workbench.close_tab(&id);
        }
        assert!(!state.workbench.open);
        assert!(state.workbench.tabs.is_empty());
        assert!(state.workbench.terminals.is_empty());
        state.toggle_workbench();
        assert!(state.workbench.open);
        assert_eq!(state.workbench.tabs.len(), 1);
        assert!(matches!(
            state.workbench.tabs[0].kind,
            WorkbenchTabKind::NewTab
        ));
        state.workbench.open_or_replace_new_tab(WorkbenchTab {
            id: "tab:files".into(),
            kind: WorkbenchTabKind::Files,
            title: "文件".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        assert!(state.workbench.open);
        assert_eq!(state.workbench.tabs.len(), 1);
        assert!(matches!(
            state.workbench.tabs[0].kind,
            WorkbenchTabKind::Files
        ));
    }

    #[test]
    fn m2_splitter_hover_sets_resize_cursor_matching_left_rail() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        for (key, expected) in [
            ("icon-rail-resize-grip", Cursor::ResizeEw),
            ("sidebar-splitter-handle", Cursor::ResizeEw),
            ("workbench-splitter-handle", Cursor::ResizeEw),
            ("terminal-splitter-handle", Cursor::ResizeNs),
        ] {
            let (cx, cy) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
            rt.pointer_move(cx, cy);
            rt.frame(0.0);
            assert_eq!(
                rt.cursor(),
                expected,
                "hovering center of {key} at ({cx}, {cy}) should set {expected:?}"
            );
            // Also verify +/- 2.5pt offset inside the unoccluded 9px grip zone for splitters.
            if key != "icon-rail-resize-grip" {
                let (ox, oy) = if expected == Cursor::ResizeEw {
                    (cx + 2.5, cy)
                } else {
                    (cx, cy + 2.5)
                };
                rt.pointer_move(ox, oy);
                rt.frame(0.0);
                assert_eq!(
                    rt.cursor(),
                    expected,
                    "hovering offset of {key} at ({ox}, {oy}) should remain {expected:?}"
                );
            }
        }
    }

    #[test]
    fn m2_workbench_single_tab_stays_compact_with_adjacent_add_button() {
        let env = Env::new(false, 2.0);
        let mut state = DesktopState::default();
        scene_single_tab_new_thread(&mut state);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let (tab_r, _) = rt.presented("wb-tab-tab:files").expect("wb-tab-tab:files");
        let (add_r, _) = rt
            .presented("workbench-add-tab-btn")
            .expect("workbench-add-tab-btn");
        let (bar_r, _) = rt
            .presented("workbench-top-bar")
            .expect("workbench-top-bar");

        assert!(
            tab_r[2] <= 172.0,
            "single tab must stay compact (<= 172pt), got width={}",
            tab_r[2]
        );
        let tab_right = tab_r[0] + tab_r[2];
        assert!(
            (add_r[0] - tab_right).abs() < 16.0,
            "+ button ({}) must sit immediately next to single tab right ({tab_right})",
            add_r[0]
        );
        assert!(
            add_r[0] + add_r[2] <= bar_r[0] + bar_r[2] + 0.5,
            "+ button must remain inside top bar"
        );

        // Open 6 more terminal tabs to force horizontal overflow; `+` must stay inside top bar.
        rt.update(|s, _| {
            for _ in 0..6 {
                let _ = s.open_new_workbench_terminal();
            }
        });
        rt.frame(0.0);
        let (add_r_many, _) = rt
            .presented("workbench-add-tab-btn")
            .expect("workbench-add-tab-btn after overflow");
        assert!(
            add_r_many[0] + add_r_many[2] <= bar_r[0] + bar_r[2] + 0.5,
            "+ button clipped past workbench top bar on tab overflow: {add_r_many:?} vs {bar_r:?}"
        );
    }

    #[test]
    fn m2_real_files_viewer_and_workbench_terminal_render_cleanly() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Real workspace directory entries are loaded from disk.
        let rows = rt.state.workbench.files.visible_tree_rows();
        assert!(
            rows.iter().any(|(e, _)| e.name == "Cargo.toml"),
            "expected real workspace Cargo.toml in tree, got {rows:?}"
        );
        assert!(rt.find("wb-files-toolbar").is_some());
        assert!(rt.find("wb-file-explorer").is_some());

        // Select Cargo.toml and confirm real file contents load into the code viewer.
        rt.update(|s, _| s.workbench.files.select_file("Cargo.toml"));
        rt.frame(0.0);
        let loaded = rt
            .state
            .workbench
            .files
            .loaded_file("Cargo.toml")
            .expect("Cargo.toml loaded");
        assert!(!loaded.lines.is_empty());
        assert!(loaded.content.contains("[workspace]"));
        assert!(rt.find("wb-file-viewer-code-Cargo.toml").is_some());

        // Open a real GPU terminal tab in the right workbench and verify its surface & grid mount.
        let mut seq = 0;
        rt.update(|s, _| {
            seq = s.open_new_workbench_terminal();
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find(&format!("wb_terminal_surface_{seq}")).is_some());
        assert!(rt.find(&format!("wb_terminal_grid_{seq}")).is_some());

        // Closing the last tab closes the right workbench panel; re-opening spawns `"新标签页"`.
        rt.update(|s, _| {
            let ids: Vec<String> = s.workbench.tabs.iter().map(|t| t.id.clone()).collect();
            for id in ids {
                s.workbench.close_tab(&id);
            }
        });
        rt.frame(0.0);
        assert!(!rt.state.workbench.open);
        rt.update(|s, _| s.toggle_workbench());
        rt.frame(0.0);
        assert!(rt.state.workbench.open);
        assert!(rt.find("wb-new-tab-home").is_some());
    }

    #[test]
    fn m2_views_and_command_palette_render_across_light_dark_and_settings() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        // Switch to New Thread empty state.
        rt.update(|s, tx| s.open_new_thread(tx));
        rt.frame(0.1);
        assert!(rt.find("new-thread-composer-frame").is_some());
        assert!(rt.find("composer_box").is_some());

        // Switch to Settings -> Appearance & RemoteHosts & Agents.
        rt.update(|s, _| s.open_settings(SettingsSection::Appearance));
        rt.frame(0.2);
        assert_eq!(rt.state.nav, PrimaryNav::Settings);
        assert!(rt.find("settings-appearance-card").is_some());

        rt.update(|s, _| s.settings.section = SettingsSection::RemoteHosts);
        rt.frame(0.3);
        assert!(rt.find("settings-pairing-card").is_some());

        rt.update(|s, _| {
            s.settings.section = SettingsSection::Agents;
            s.theme_mode = ThemeMode::Dark;
        });
        rt.frame(0.4);
        assert!(rt.find("settings-agents-card").is_some());

        // Open Command Palette, filter via Tab + query, execute action.
        rt.update(|s, tx| s.open_command_palette(tx));
        rt.frame(0.5);
        assert!(rt.find("command-palette-card").is_some());
        assert!(!filtered_entries(&rt.state).is_empty());

        rt.update(|s, tx| {
            let _ = handle_palette_key(s, &key(Key::Tab), tx);
        });
        assert_eq!(rt.state.palette.filter, PaletteFilter::Threads);

        rt.update(|s, tx| {
            let _ = handle_palette_key(s, &key(Key::Escape), tx);
        });
        assert!(!rt.state.palette.open);
    }

    struct MockDesktopAgent;

    impl pigcode_host::agents::AgentAdapter for MockDesktopAgent {
        fn id(&self) -> &str {
            "mock-e2e"
        }

        fn display_name(&self) -> &str {
            "Mock E2E Agent"
        }

        fn features(&self) -> pigcode_host::agents::AgentFeatures {
            pigcode_host::agents::AgentFeatures::default()
        }

        fn detect<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::AgentDetection, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async {
                Ok(pigcode_host::agents::AgentDetection {
                    available: true,
                    version: Some("1.0.0".into()),
                    ..Default::default()
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<Vec<pigcode_protocol::AgentModelOption>, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async {
                Ok(vec![pigcode_protocol::AgentModelOption {
                    id: "mock-v1".into(),
                    display_name: "Mock V1".into(),
                    context_window: Some(128_000),
                    efforts: vec![
                        pigcode_protocol::ModelEffortOption {
                            value: "low".into(),
                            label: "Low".into(),
                        },
                        pigcode_protocol::ModelEffortOption {
                            value: "high".into(),
                            label: "High".into(),
                        },
                    ],
                    default_effort: None,
                }])
            })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<Vec<pigcode_host::agents::AgentSlashCommand>, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: pigcode_host::agents::CreateSessionRequest,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::AdapterSessionHandle, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async move {
                Ok(pigcode_host::agents::AdapterSessionHandle {
                    session_id: format!("sess-{}", request.host_session_id),
                    native_session_id: Some("native-e2e-1".into()),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: pigcode_host::agents::SendTurnRequest,
            sink: Arc<dyn pigcode_host::agents::RunEventSink>,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::TurnOutcome, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async move {
                use pigcode_host::agents::{AgentEvent, ApprovalRequest};
                use pigcode_protocol::{ApprovalPayload, DeltaKind, PlanStep, PlanStepStatus};
                use serde_json::json;

                sink.emit(AgentEvent::PlanUpdated {
                    steps: vec![
                        PlanStep {
                            id: Some("1".into()),
                            title: "读取 README.md".into(),
                            status: PlanStepStatus::Completed,
                        },
                        PlanStep {
                            id: Some("2".into()),
                            title: "执行回归测试".into(),
                            status: PlanStepStatus::InProgress,
                        },
                    ],
                })
                .await?;
                sink.emit(AgentEvent::ToolStarted {
                    tool_id: "tool_read_1".into(),
                    tool_name: "Read".into(),
                    summary: Some("README.md".into()),
                    input: Some(json!({ "file_path": "README.md" })),
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::ToolCompleted {
                    tool_id: "tool_read_1".into(),
                    tool_name: "Read".into(),
                    is_error: false,
                    output: Some("# Demo Repo".into()),
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "正在验证测试命令…".into(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;

                let decision = request
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("mock-appr-1".into()),
                        payload: ApprovalPayload {
                            tool_name: "Bash".into(),
                            summary: Some("运行单元测试".into()),
                            command: Some("cargo test".into()),
                            input: Some(json!({ "command": "cargo test" })),
                            risk_level: Some("medium".into()),
                            allows_session_grant: true,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;

                let reply = if decision.is_allowed() {
                    "## 验证完成\n\n已通过 `cargo test`，所有检查通过。"
                } else {
                    "已按用户要求跳过命令执行。"
                };
                sink.emit(AgentEvent::MessageAssistant {
                    text: reply.into(),
                    parent_tool_use_id: None,
                })
                .await?;

                Ok(pigcode_host::agents::TurnOutcome {
                    native_session_id: Some("native-e2e-1".into()),
                    final_text: Some(reply.into()),
                    stop_reason: Some("end_turn".into()),
                    dispose_after_turn: false,
                    usage: None,
                })
            })
        }

        fn compaction_support(
            &self,
            _config: &pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::AgentCompactionSupport {
            pigcode_host::agents::AgentCompactionSupport {
                supported: true,
                supports_instructions: true,
            }
        }

        fn compact_turn<'a>(
            &'a self,
            request: pigcode_host::agents::CompactTurnRequest,
            sink: Arc<dyn pigcode_host::agents::RunEventSink>,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::TurnOutcome, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async move {
                use pigcode_host::agents::AgentEvent;
                sink.emit(AgentEvent::ContextCompacted {
                    pre_tokens: Some(36_000),
                    post_tokens: Some(8_400),
                    summary: request
                        .instructions
                        .map(|f| format!("已按「{f}」压缩上下文")),
                    usage_fresh: true,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome {
                    native_session_id: request.native_session_id,
                    final_text: None,
                    stop_reason: Some("compacted".into()),
                    dispose_after_turn: false,
                    usage: None,
                })
            })
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a pigcode_protocol::RunId,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), pigcode_host::agents::AgentError>>
        {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), pigcode_host::agents::AgentError>>
        {
            Box::pin(async { Ok(()) })
        }
    }

    fn poll_until(
        rt: &mut Runtime<DesktopState>,
        timeout: std::time::Duration,
        pred: impl Fn(&DesktopState) -> bool,
    ) -> bool {
        let start = std::time::Instant::now();
        let mut t = 0.0_f64;
        while start.elapsed() < timeout {
            rt.update(|s, _| {
                let _ = s.poll_runtime();
            });
            rt.frame(t);
            t += 1.0 / 60.0;
            if pred(&rt.state) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        false
    }

    fn hydration_diagnostics(s: &DesktopState) -> String {
        let agents: Vec<String> = s
            .composer_agent_options()
            .iter()
            .map(|a| format!("{}(avail={})", a.id, a.available))
            .collect();
        let settings_agents: Vec<String> = s
            .settings
            .agents
            .iter()
            .map(|a| format!("{}(installed={})", a.id, a.installed))
            .collect();
        let hosts: Vec<String> = s
            .hosts
            .iter()
            .map(|h| format!("{}(online={})", h.id, h.online))
            .collect();
        format!(
            "local_host_id={:?}, local_host_error={:?}, hosts={hosts:?}, projects={}, composer_agents={agents:?}, settings_agents={settings_agents:?}",
            s.local_host_id.as_ref().map(|h| h.0.as_str()),
            s.local_host_error,
            s.projects.len(),
        )
    }

    fn init_temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp git repo");
        std::fs::write(dir.path().join("README.md"), "# Pigcode E2E Repo\n").expect("write readme");
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@pigcode.local"]);
        run_git(&["config", "user.name", "Pigcode Test"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn m2_live_host_end_to_end_project_thread_stream_approval_and_checkpoint() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::{
            ApprovalDecision as ProtoApprovalDecision, PermissionMode, ThreadStatus,
        };

        let profile_dir = tempfile::tempdir().expect("temp profile dir");
        let repo_dir = init_temp_git_repo();

        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile_dir.path().to_path_buf();
        cfg.runtime = "desktop".into();
        cfg.display_name = "Test Mac".into();
        cfg.lan_port = None;

        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));
        rt.frame(0.0);

        // 1. Local host hydrates cleanly with our mock adapter available.
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host and mock adapter should hydrate: {}",
            hydration_diagnostics(&rt.state)
        );

        // 2. A project can appear before the asynchronous branch scan. A
        // non-default branch makes it impossible to pass on placeholder data.
        assert!(
            std::process::Command::new("git")
                .current_dir(repo_dir.path())
                .args(["branch", "-m", "review-fixture"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(repo_path_str, Some("e2e-repo".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "e2e-repo")
                    && s.workspace_is_git
                    && s.workbench.workspace_git_request.is_none()
            }),
            "new project should appear and its branch probe should finish"
        );
        assert_eq!(rt.state.selected_project_name, "e2e-repo");
        assert_eq!(rt.state.selected_branch, "review-fixture");
        assert!(!rt.state.composer.workspace_files.is_empty());

        // 3. Select mock-e2e agent with ApprovalRequired and submit New Thread prompt.
        rt.update(|s, _| {
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::ApprovalRequired;
            s.composer.edit.replace_text("请检查 README 并运行测试");
            s.submit_composer();
        });

        // 4. Thread is created, live timeline populates, and interactive Approval card renders!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(s.home_view, HomeView::Thread(_))
                    && s.active_timeline()
                        .and_then(|tl| tl.first_pending_request())
                        .is_some()
            }),
            "live agent turn should pause at real pending approval card"
        );
        rt.frame(1.0);
        assert!(
            rt.find("thread-approval-card").is_some(),
            "real Approval card must render above composer"
        );
        assert!(
            rt.find("composer-stop-btn").is_some(),
            "running turn must show Stop button"
        );

        // 5. Approve once -> agent finishes and renders final Markdown answer.
        rt.update(|s, _| s.respond_pending_approval(ProtoApprovalDecision::AllowOnce));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.active_thread()
                    .is_some_and(|th| th.status == ThreadStatus::Completed)
                    && s.active_timeline()
                        .is_some_and(|tl| tl.first_pending_request().is_none())
            }),
            "approved run should complete cleanly"
        );
        rt.frame(2.0);
        assert!(rt.find("thread-approval-card").is_none());
        let projected = rt
            .state
            .active_timeline()
            .expect("timeline")
            .projected_items();
        assert!(
            projected.iter().any(|item| matches!(
                item,
                pigcode_client::TimelineItem::AssistantMessage { text, streaming: false, .. }
                    if text.contains("验证完成")
            )),
            "final assistant Markdown message should be present in timeline"
        );

        // 6. Create manual zero-pollution Git checkpoint and confirm it loads into Checkpoints tab.
        rt.update(|s, _| s.create_manual_checkpoint());
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.workbench
                    .checkpoints
                    .iter()
                    .any(|cp| cp.phase == crate::state::CheckpointPhase::Manual)
            }),
            "manual checkpoint should appear in workbench checkpoints tab"
        );

        // 7. Graceful shutdown releases `host.lock`.
        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
        assert!(
            !profile_dir.path().join("host.lock").exists(),
            "host.lock must be released after graceful HostBridge shutdown"
        );
    }

    #[test]
    fn m2_remote_host_lan_noise_ik_pairing_and_mixed_sidebar() {
        use pigcode_host::transport::LanServerConfig;
        use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
        use pigcode_protocol::DeviceRole;
        use pigcode_protocol::methods::{
            PairingConfirmParams, PairingStartParams, PairingStartResult, ProjectAddParams,
            desktop_only,
        };
        use pigcode_protocol::rpc::{RpcMessage, RpcRequest};

        let remote_profile = tempfile::tempdir().expect("remote profile");
        let remote_repo = init_temp_git_repo();
        let local_profile = tempfile::tempdir().expect("local profile");

        // Boot real Remote Host B on ephemeral LAN port (loopback allowed for test).
        let remote_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("remote tokio rt");

        let (mut remote_host, pair_uri, remote_host_id) = remote_rt.block_on(async {
            let mut cfg = HostConfig::local_default();
            cfg.profile_dir = remote_profile.path().to_path_buf();
            cfg.runtime = "headless".into();
            cfg.display_name = "Remote Linux Build".into();
            cfg.lan_port = Some(0);

            let mut opts = HostStartOptions::new(cfg);
            opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
            opts.relay_connect_options.allow_insecure_loopback = true;
            opts.disable_ambient_cli_discovery = true;

            let host = HostRuntime::start_with_options(opts)
                .await
                .expect("start remote host");
            let lan_local = host
                .transport()
                .and_then(|t| t.lan_local_addr())
                .expect("remote LAN local addr");
            let rpc = host.desktop_rpc().expect("remote desktop rpc").clone();

            // Register a project on Remote Host B.
            let add_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "add-1",
                    desktop_only::PROJECT_ADD,
                    Some(
                        serde_json::to_value(ProjectAddParams {
                            root_path: remote_repo.path().to_string_lossy().into_owned(),
                            name: Some("remote-svc".into()),
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            assert!(matches!(add_reply, RpcMessage::Success(_)));

            // Start Desktop pairing invitation on Remote Host B.
            let pair_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "pair-1",
                    desktop_only::PAIRING_START,
                    Some(
                        serde_json::to_value(PairingStartParams {
                            role: DeviceRole::Desktop,
                            ttl_seconds: Some(120),
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            let RpcMessage::Success(ok) = pair_reply else {
                panic!("expected pairing.start success: {pair_reply:?}");
            };
            let started: PairingStartResult =
                serde_json::from_value(ok.result).expect("decode pairing.start");
            let mut payload =
                pigcode_protocol::DesktopPairPayload::from_uri_or_json(&started.payload_json)
                    .expect("parse desktop pair payload");
            // Point the pairing payload directly at the loopback test socket.
            payload.lan_addresses = vec![format!("ws://{lan_local}/ws")];
            let uri = payload.to_uri().expect("encode pair uri");
            let hid = host.host_id();
            (host, uri, hid)
        });

        // Boot Local Desktop A with HostBridge and initiate pairing with Remote Host B.
        let mut local_cfg = HostConfig::local_default();
        local_cfg.profile_dir = local_profile.path().to_path_buf();
        local_cfg.runtime = "desktop".into();
        local_cfg.display_name = "Local Mac".into();
        local_cfg.lan_port = None;

        let mut local_opts = HostStartOptions::new(local_cfg);
        local_opts.lan_config_override = Some(None);
        local_opts.relay_connect_options.allow_insecure_loopback = true;
        local_opts.disable_ambient_cli_discovery = true;

        let bridge = HostBridge::start_with_options(local_opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
            }),
            "local desktop host should boot: {}",
            hydration_diagnostics(&rt.state)
        );

        // Open Orca-style Add Host modal, paste loopback pairing URI, verify loopback guard,
        // enable SSH tunnel override, and connect.
        rt.update(|s, _| {
            s.open_add_remote_host_dialog(None);
            s.settings.remote_pair_input.replace_text(&pair_uri);
            s.start_remote_host_pairing();
            assert!(
                matches!(
                    s.settings.remote_pairing_banner,
                    Some(crate::state::RemotePairingBanner::Failed(_))
                ),
                "loopback-only URI must require explicit SSH tunnel confirmation"
            );
            s.settings.remote_pair_allow_loopback = true;
            s.start_remote_host_pairing();
        });

        // Wait for Desktop A to reach Stage 3 approval and surface the 6-digit code.
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(
                    s.settings.remote_pairing_banner,
                    Some(crate::state::RemotePairingBanner::AwaitingApproval { .. })
                )
            }),
            "desktop should reach AwaitingApproval over LAN Noise IK"
        );
        let verification_code = match &rt.state.settings.remote_pairing_banner {
            Some(crate::state::RemotePairingBanner::AwaitingApproval {
                verification_code, ..
            }) => verification_code.clone(),
            other => panic!("unexpected banner state: {other:?}"),
        };
        assert_eq!(verification_code.len(), 6);

        // Confirm the 6-digit verification code on Remote Host B!
        remote_rt.block_on(async {
            let rpc = remote_host.desktop_rpc().expect("rpc").clone();
            let confirm_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "confirm-1",
                    desktop_only::PAIRING_CONFIRM,
                    Some(
                        serde_json::to_value(PairingConfirmParams {
                            session_id: None,
                            verification_code,
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            assert!(
                matches!(confirm_reply, RpcMessage::Success(_)),
                "pairing.confirm must succeed: {confirm_reply:?}"
            );
        });

        // Desktop A finishes handshake, hydrates Remote Host B, and mixes `remote-svc` into sidebar!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.hosts
                    .iter()
                    .any(|h| h.id == remote_host_id.0 && !h.is_local && h.online)
                    && s.projects
                        .iter()
                        .any(|p| p.name == "remote-svc" && p.host_id == remote_host_id.0)
            }),
            "remote host and its project should appear live in mixed multi-host sidebar"
        );

        // Render Home sidebar & Settings -> Remote Hosts frames to ensure zero UI panics.
        rt.update(|s, _| s.nav = PrimaryNav::Home);
        rt.frame(1.0);
        assert!(rt.find("work-sidebar").is_some());

        // A remote workspace must never re-use the previous local explorer or
        // launch a local PTY. Exercise the same command as the drawer button.
        rt.update(|s, tx| {
            let local = s.local_host_id.clone().unwrap();
            s.select_draft_host(&local.0);
            s.open_new_thread(tx);
            assert!(s.prepare_home_tool_workspace());
            assert!(!s.workbench.files.root.as_os_str().is_empty());
            let project = s
                .projects
                .iter()
                .find(|p| p.host_id == remote_host_id.0)
                .unwrap()
                .id
                .clone();
            s.open_new_thread_for_project(&project, tx);
            assert!(s.is_active_workspace_remote());
            assert!(s.workbench.files.root.as_os_str().is_empty());
            assert!(s.composer.workspace_files.is_empty());
            assert!(s.workbench.workspace_git_request.is_none());
            s.toggle_terminal_drawer();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.terminal_drawer_open
                    && s.active_bottom_terminal()
                        .is_some_and(|t| t.remote_id.is_some())
            }),
            "remote PTY should be connected: {:?}",
            rt.state.toast_message
        );
        #[cfg(unix)]
        {
            rt.update(|s, _| {
                let term = s.active_bottom_terminal_mut().unwrap();
                assert!(term.launch_directory.is_none());
                term.send_bytes(b"printf '%s' pigcode-remote > .pigcode-terminal-smoke\r");
            });
            assert!(
                poll_until(&mut rt, std::time::Duration::from_secs(5), |_| {
                    std::fs::read_to_string(remote_repo.path().join(".pigcode-terminal-smoke"))
                        .is_ok_and(|text| text == "pigcode-remote")
                }),
                "the authenticated host PTY must run inside its own project"
            );
        }

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
        remote_rt.block_on(async {
            remote_host.shutdown().await;
        });
    }

    #[test]
    fn m2_global_command_shortcuts_work_without_focus() {
        let mut s = DesktopState::new_live();
        let mut tx = rune::Tx::default();

        // Cmd+K toggles Command Palette
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('k'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert!(s.palette.open, "Cmd+K must open Command Palette");

        // Esc closes Command Palette
        assert!(ui::handle_global_shortcut(
            &mut s,
            &key(Key::Escape),
            &mut tx,
        ));
        assert!(!s.palette.open, "Escape must close Command Palette");

        // Cmd+J toggles bottom terminal drawer
        let before_term = s.terminal_drawer_open;
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('j'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_ne!(
            s.terminal_drawer_open, before_term,
            "Cmd+J must toggle bottom terminal"
        );

        // Shift+Cmd+R toggles right workbench
        let before_wb = s.workbench.open;
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('r'),
                mods: Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_ne!(
            s.workbench.open, before_wb,
            "Shift+Cmd+R must toggle right workbench"
        );

        // Cmd+, toggles Settings
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command(','),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_eq!(s.nav, PrimaryNav::Settings);
    }

    #[test]
    fn m2_new_thread_triggers_and_chatgpt_appearance_menus_work() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing `{key}`"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. New Thread view: Host, Workdir, and Branch triggers must all open interactive menus.
        rt.update(|s, _| {
            s.home_view = HomeView::NewThread;
            s.workbench.open = false;
            s.terminal_drawer_open = false;
        });
        rt.frame(0.0);

        assert!(rt.find("trig-project").is_some());
        assert!(rt.find("trig-host").is_some());
        assert!(rt.find("trig-workdir").is_some());
        assert!(rt.find("trig-branch").is_some());

        // Clicking Project trigger opens the custom project popover (zero keycap boxes).
        tap(&mut rt, "trig-project");
        rt.frame(0.05);
        assert!(
            rt.state.project_picker_open,
            "trig-project must open project popover"
        );
        assert!(rt.find("draft-project-popover").is_some());
        rt.update(|s, _| s.project_picker_open = false);
        rt.frame(0.08);

        // Clicking Host trigger opens the custom host popover (zero keycap boxes).
        tap(&mut rt, "trig-host");
        rt.frame(0.1);
        assert!(rt.state.host_picker_open, "trig-host must open host menu");
        assert!(rt.find("draft-host-popover").is_some());

        // Clicking Workdir opens workdir popover.
        rt.update(|s, _| s.host_picker_open = false);
        rt.frame(0.2);
        tap(&mut rt, "trig-workdir");
        rt.frame(0.3);
        assert!(rt.state.workdir_picker_open);
        assert!(rt.find("draft-workdir-popover").is_some());

        // Clicking Branch trigger opens branch search + create popover.
        rt.update(|s, _| s.workdir_picker_open = false);
        rt.frame(0.4);
        tap(&mut rt, "trig-branch");
        rt.frame(0.5);
        assert!(rt.state.branch_picker_open);
        assert!(rt.find("draft-branch-popover").is_some());

        // When no project is selected, workdir and branch triggers must be hidden (legacy behavior).
        rt.update(|s, _| {
            s.branch_picker_open = false;
            s.selected_project_id = None;
        });
        rt.frame(0.6);
        assert!(rt.find("trig-workdir").is_none());
        assert!(rt.find("trig-branch").is_none());

        // 2. ChatGPT-style Appearance Studio: 3 color-mode cards, 8 presets, hex capsules,
        // JSON import/export, expandable Advanced controls, and Reset to Defaults.
        rt.update(|s, _| s.open_settings(SettingsSection::Appearance));
        rt.frame(0.7);
        assert!(rt.find("appearance-mode-card-System").is_some());
        assert!(rt.find("appearance-mode-card-Light").is_some());
        assert!(rt.find("appearance-mode-card-Dark").is_some());

        // Clicking Dark mini card switches to Dark mode and syncs hex input to dark slot.
        tap(&mut rt, "appearance-mode-card-Dark");
        rt.frame(0.8);
        assert_eq!(rt.state.theme_mode, ThemeMode::Dark);
        assert_eq!(rt.state.settings.appearance_bg_hex_edit.text, "#1A1A1A");

        // Switch back to Light and pick the ChatGPT preset from the Theme dropdown.
        tap(&mut rt, "appearance-mode-card-Light");
        rt.frame(0.9);
        assert_eq!(rt.state.theme_mode, ThemeMode::Light);

        tap(&mut rt, "appearance-preset-trigger");
        rt.frame(1.0);
        assert_eq!(
            rt.state.settings.appearance_open_menu,
            Some(crate::state::AppearanceMenuKind::ThemePreset)
        );
        assert!(rt.find("appearance-preset-popover").is_some());

        tap(&mut rt, "appearance-preset-opt-chatgpt");
        rt.frame(1.1);
        assert_eq!(rt.state.appearance.light.preset_id, "chatgpt");
        assert_eq!(rt.state.settings.appearance_accent_hex_edit.text, "#0169CC");
        assert!(rt.state.settings.appearance_open_menu.is_none());

        // Accent dropdown selects Rose preset.
        tap(&mut rt, "appearance-accent-trigger");
        rt.frame(1.2);
        assert_eq!(
            rt.state.settings.appearance_open_menu,
            Some(crate::state::AppearanceMenuKind::AccentPreset)
        );
        assert!(rt.find("appearance-accent-popover").is_some());

        tap(&mut rt, "appearance-accent-opt-Rose");
        rt.frame(1.3);
        assert_eq!(rt.state.accent, crate::ui::theme::AccentPreset::Rose);
        assert_eq!(rt.state.settings.appearance_accent_hex_edit.text, "#DB2777");
        assert!(rt.state.settings.appearance_open_menu.is_none());

        // Custom Hex override + JSON export/import round-trip.
        rt.update(|s, _| {
            s.settings.appearance_bg_hex_edit.replace_text("#FAF9F5");
            s.apply_appearance_hex_input(crate::state::AppearanceHexField::Background, false);
        });
        assert_eq!(rt.state.appearance.light.bg_hex.as_deref(), Some("#FAF9F5"));
        let exported = rt.state.export_appearance_theme_json();
        rt.update(|s, _| {
            s.select_theme_preset("nord", false);
            assert_eq!(s.appearance.light.preset_id, "nord");
            s.import_appearance_theme_json(&exported, false)
                .expect("exported theme JSON must import cleanly");
        });
        assert_eq!(rt.state.appearance.light.bg_hex.as_deref(), Some("#FAF9F5"));

        // Expand Advanced (`高级 >`) and verify advanced controls mount & mutate state.
        assert!(!rt.state.settings.appearance_advanced_open);
        assert!(rt.find("settings-appearance-advanced").is_none());
        tap(&mut rt, "appearance-advanced-toggle");
        rt.frame(1.4);
        assert!(rt.state.settings.appearance_advanced_open);
        assert!(rt.find("settings-appearance-advanced").is_some());
        assert!(rt.find("appearance-contrast-slider").is_some());

        // Toggle reduce motion (`开启`), diff markers (`+/-`), contrast (`75`), and font size.
        tap(&mut rt, "appearance-motion-pref-1");
        rt.frame(1.5);
        assert_eq!(
            rt.state.appearance.reduce_motion,
            crate::ui::theme::MotionPref::On
        );
        rt.update(|s, _| {
            s.set_appearance_contrast(75, true);
            s.set_appearance_diff_marker_style(crate::ui::theme::DiffMarkerStyle::PlusMinus);
            s.settings.appearance_ui_size_edit.replace_text("15");
            s.apply_appearance_font_size(crate::state::AppearanceFontSizeField::Ui);
        });
        assert_eq!(rt.state.appearance.contrast, 75);
        assert_eq!(rt.state.appearance.ui_font_size, 15);
        assert_eq!(
            rt.state.appearance.diff_marker_style,
            crate::ui::theme::DiffMarkerStyle::PlusMinus
        );

        // Reset to defaults restores everything cleanly.
        tap(&mut rt, "appearance-reset-btn");
        rt.frame(1.6);
        assert_eq!(rt.state.theme_mode, ThemeMode::Light);
        assert_eq!(rt.state.accent, crate::ui::theme::AccentPreset::Graphite);
        assert_eq!(
            rt.state.appearance,
            crate::ui::theme::AppearanceConfig::default()
        );
        assert_eq!(rt.state.settings.appearance_bg_hex_edit.text, "#FFFFFF");
    }

    #[test]
    fn m2_orca_style_add_and_share_remote_host_modals() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected key `{key}` to be rendered"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        rt.update(|s, _| s.open_settings(SettingsSection::RemoteHosts));
        rt.frame(0.0);
        assert!(rt.find("settings-add-host-btn").is_some());
        assert!(rt.find("settings-share-host-btn").is_some());
        assert!(rt.find("settings-default-host-trigger").is_some());
        assert!(rt.find("add-host-modal-dialog").is_none());

        // 1. Clicking `+ 添加主机` opens the Orca-style Add Server modal.
        tap(&mut rt, "settings-add-host-btn");
        rt.frame(0.1);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer)
        );
        assert!(rt.find("add-host-modal-dialog").is_some());

        // Clicking blank non-input, non-button area inside the modal MUST NOT close it!
        let (dx, dy) = rt.find("add-host-modal-dialog").expect("modal center");
        rt.pointer_down(dx - 160.0, dy - 120.0);
        rt.pointer_up(dx - 160.0, dy - 120.0);
        rt.frame(0.12);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "clicking blank padding inside modal must never dismiss the modal"
        );

        // Clicking outside on the dimmed backdrop closes a CLEAN modal.
        rt.pointer_down(16.0, 16.0);
        rt.pointer_up(16.0, 16.0);
        rt.frame(0.15);
        assert!(
            rt.state.settings.remote_host_dialog.is_none(),
            "clicking dimmed backdrop outside a clean modal should close it"
        );

        // Reopen modal for dirty-form + loopback verification.
        tap(&mut rt, "settings-add-host-btn");
        rt.frame(0.18);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer)
        );

        // 2. Live link parsing preview + loopback guard + dirty-form backdrop guard.
        let future_exp = chrono::Utc::now().timestamp_millis() + 180_000;
        let loopback_payload = pigcode_protocol::pairing::DesktopPairPayload {
            kind: pigcode_protocol::pairing::DESKTOP_PAIR_TYPE.into(),
            version: pigcode_protocol::pairing::PAIRING_PAYLOAD_VERSION,
            relay_url: None,
            relay_token: None,
            lan_addresses: vec!["ws://127.0.0.1:39871/ws".into()],
            host_key: pigcode_protocol::noise::StaticKeypair::generate()
                .unwrap()
                .public
                .to_base64url(),
            host_name: "gpu-box".into(),
            secret: pigcode_protocol::pairing::generate_pairing_secret().to_string(),
            expires_at: future_exp,
        };
        let loopback_uri = loopback_payload.to_uri().expect("encode loopback uri");
        rt.update(|s, _| s.settings.remote_pair_input.replace_text(&loopback_uri));
        rt.frame(0.2);
        assert!(rt.find("add-host-link-preview").is_some());
        assert!(rt.find("add-host-loopback-warning").is_some());
        assert!(rt.find("add-host-loopback-toggle-row").is_some());

        // Dirty form ignores BOTH real outside pointer clicks and `close_remote_host_dialog(false)`.
        rt.pointer_down(16.0, 16.0);
        rt.pointer_up(16.0, 16.0);
        rt.frame(0.25);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "dirty Add Host form must ignore real pointer clicks outside the dialog"
        );
        rt.update(|s, _| s.close_remote_host_dialog(false));
        rt.frame(0.3);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "dirty Add Host form must ignore accidental backdrop clicks"
        );

        // Cancel button forces close and resets fields.
        tap(&mut rt, "add-host-cancel-btn");
        rt.frame(0.4);
        assert!(rt.state.settings.remote_host_dialog.is_none());
        assert!(rt.state.settings.remote_pair_input.text.is_empty());

        // 3. Clicking `共享` / `管理` opens the Share This Computer modal; blank inside click keeps it open.
        tap(&mut rt, "settings-share-host-btn");
        rt.frame(0.5);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ShareComputer)
        );
        assert!(rt.find("share-host-modal-dialog").is_some());
        let (sx, sy) = rt
            .find("share-host-modal-dialog")
            .expect("share modal center");
        rt.pointer_down(sx - 180.0, sy - 140.0);
        rt.pointer_up(sx - 180.0, sy - 140.0);
        rt.frame(0.55);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ShareComputer),
            "clicking blank area inside Share Computer modal must keep it open"
        );
        tap(&mut rt, "share-host-done-btn");
        rt.frame(0.6);
        assert!(rt.state.settings.remote_host_dialog.is_none());

        // 4. Removing a remote host prompts the safe confirmation modal first.
        let before_count = rt.state.hosts.len();
        tap(&mut rt, "host-remove-host_linux_build");
        rt.frame(0.7);
        assert!(matches!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ConfirmRemove { ref host_id, .. })
                if host_id == "host_linux_build"
        ));
        assert!(rt.find("remove-host-modal-dialog").is_some());
        tap(&mut rt, "remove-host-confirm-btn");
        rt.frame(0.8);
        assert!(rt.state.settings.remote_host_dialog.is_none());
        assert_eq!(rt.state.hosts.len(), before_count - 1);
    }

    #[test]
    fn m2_new_thread_selected_worktree_persists_into_thread_create() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::PermissionMode;

        let profile_dir = tempfile::tempdir().expect("profile dir");
        let repo_dir = init_temp_git_repo();

        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile_dir.path().to_path_buf();
        cfg.runtime = "desktop".into();
        cfg.display_name = "Local Worktree E2E".into();
        cfg.lan_port = None;

        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));
        rt.frame(0.0);

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host should hydrate: {}",
            hydration_diagnostics(&rt.state)
        );

        let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(repo_path_str, Some("wt-repo".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "wt-repo")
            }),
            "project should appear"
        );

        // Create and auto-select a draft worktree in New Thread.
        rt.update(|s, _| s.create_draft_worktree("feat/e2e-wt-bind"));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.selected_worktree_id.is_some()
            }),
            "newly created worktree should become selected draft worktree"
        );
        let expected_wt_id = rt
            .state
            .selected_worktree_id
            .clone()
            .expect("selected worktree id");

        // Submit New Thread -> resulting thread must bind `worktree_id` end-to-end.
        rt.update(|s, _| {
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::FullAccess;
            s.composer.edit.replace_text("在独立 worktree 中执行任务");
            s.submit_composer();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(s.home_view, HomeView::Thread(_))
            }),
            "thread should open after creation"
        );
        let HomeView::Thread(tid) = rt.state.home_view.clone() else {
            unreachable!();
        };
        let created = rt
            .state
            .store
            .thread(&pigcode_protocol::ThreadId(tid))
            .expect("thread in store");
        assert_eq!(
            created.worktree_id.as_ref().map(|w| w.0.as_str()),
            Some(expected_wt_id.as_str()),
            "thread.create must persist the selected worktree_id"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn m2_offline_host_thread_renders_readonly_banner_and_mention_button_opens_popup() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}` to be rendered"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Clicking `+` in New Thread composer opens the flat attach menu (image / mention / command)
        //    with zero duplicate image icon button; choosing mention inserts `@`, choosing command inserts `/`.
        rt.update(|s, _| {
            s.home_view = HomeView::NewThread;
            s.composer.edit.clear();
        });
        rt.frame(0.1);
        assert!(rt.find("composer-image-btn").is_none());
        tap(&mut rt, "new-composer-attach");
        rt.frame(0.15);
        assert!(rt.state.composer_attach_menu_open);
        assert!(rt.find("composer-attach-menu").is_some());
        assert!(rt.find("composer-attach-image").is_some());
        assert!(rt.find("composer-attach-mention").is_some());
        assert!(rt.find("composer-attach-command").is_some());
        tap(&mut rt, "composer-attach-mention");
        rt.frame(0.2);
        assert!(!rt.state.composer_attach_menu_open);
        assert_eq!(rt.state.composer.edit.text, "@");
        assert!(rt.state.composer.active_trigger().is_some());
        assert!(!rt.state.composer.filtered_candidates().is_empty());
        let (nt_frame_rect, _) = rt
            .presented("new-thread-composer-frame")
            .expect("new-thread-composer-frame rect");
        let (nt_mention_rect, _) = rt
            .presented("composer_popup")
            .expect("new-thread @ mention popup rect");
        assert!(
            (nt_mention_rect[0] - nt_frame_rect[0]).abs() <= 1.0
                && (nt_mention_rect[2] - nt_frame_rect[2]).abs() <= 1.0,
            "new-thread @ popup must align horizontally with composer frame: popup={nt_mention_rect:?}, frame={nt_frame_rect:?}"
        );
        assert!(
            nt_mention_rect[1] + nt_mention_rect[3] <= nt_frame_rect[1] + 0.5,
            "new-thread @ popup must sit above the outer composer frame without covering triggers"
        );

        // Clear editor and verify `+` -> 快捷命令 inserts `/` and aligns command popup with composer frame.
        rt.update(|s, _| {
            s.composer.edit.clear();
            s.composer.sync_after_change();
        });
        rt.frame(0.22);
        tap(&mut rt, "new-composer-attach");
        rt.frame(0.24);
        tap(&mut rt, "composer-attach-command");
        rt.frame(0.26);
        assert!(!rt.state.composer_attach_menu_open);
        assert_eq!(rt.state.composer.edit.text, "/");
        assert!(rt.state.composer.active_trigger().is_some());
        let (nt_cmd_rect, _) = rt
            .presented("composer_popup")
            .expect("new-thread / command popup rect");
        assert!(
            (nt_cmd_rect[0] - nt_frame_rect[0]).abs() <= 1.0
                && (nt_cmd_rect[2] - nt_frame_rect[2]).abs() <= 1.0,
            "new-thread / popup must align horizontally with composer frame: popup={nt_cmd_rect:?}, frame={nt_frame_rect:?}"
        );

        // 1b. Active-thread `@` mention & `/` command popups also match `composer_box` width in
        //     both centered and full-width modes.
        rt.update(|s, _| {
            s.home_view = HomeView::Thread("th_showcase".into());
            s.workbench.open = false;
            s.composer.edit.replace_text("@");
            s.composer.edit.set_caret(1);
            s.composer.popup_dismissed_at = None;
            s.composer.sync_after_change();
        });
        rt.frame(0.27);
        rt.frame(0.28);
        let (box_rect, _) = rt
            .presented("composer_box")
            .expect("active composer_box rect");
        let (at_popup_rect, _) = rt.presented("composer_popup").expect("active @ popup rect");
        assert!(
            (at_popup_rect[0] - box_rect[0]).abs() <= 1.0
                && (at_popup_rect[2] - box_rect[2]).abs() <= 1.0,
            "active-thread @ popup must align horizontally with composer_box: popup={at_popup_rect:?}, box={box_rect:?}"
        );
        rt.update(|s, _| {
            s.appearance.full_width_page = true;
            s.composer.edit.replace_text("/");
            s.composer.edit.set_caret(1);
            s.composer.popup_dismissed_at = None;
            s.composer.sync_after_change();
        });
        rt.frame(0.29);
        rt.frame(0.30);
        let (full_box_rect, _) = rt
            .presented("composer_box")
            .expect("full-width composer_box rect");
        let (full_cmd_rect, _) = rt
            .presented("composer_popup")
            .expect("full-width / popup rect");
        assert!(
            full_box_rect[2] > 800.0,
            "expected full-width composer > 800px"
        );
        assert!(
            (full_cmd_rect[0] - full_box_rect[0]).abs() <= 1.0
                && (full_cmd_rect[2] - full_box_rect[2]).abs() <= 1.0,
            "full-width / popup must align horizontally with composer_box: popup={full_cmd_rect:?}, box={full_box_rect:?}"
        );
        rt.update(|s, _| {
            s.appearance.full_width_page = false;
            s.composer.edit.clear();
            s.composer.sync_after_change();
        });

        // 2. Switching to a thread on an offline remote host displays the flat readonly banner
        //    and disables composer submission until reconnect.
        let offline_thread_id = rt
            .state
            .threads
            .iter()
            .find(|th| rt.state.host_meta(&th.host_id).is_some_and(|h| !h.is_local))
            .map(|th| (th.id.clone(), th.host_id.clone()))
            .expect("showcase remote thread");
        rt.update(|s, _| {
            if let Some(h) = s.hosts.iter_mut().find(|h| h.id == offline_thread_id.1) {
                h.online = false;
            }
            s.home_view = HomeView::Thread(offline_thread_id.0.clone());
        });
        rt.frame(0.3);
        assert!(rt.find("thread-offline-banner").is_some());
        assert!(rt.find("thread-offline-retry-btn").is_some());
        assert!(rt.find("composer_offline_readonly").is_some());
        assert!(rt.find("composer_input").is_none());

        // Clicking retry in showcase mode brings the host back online and restores composer input.
        tap(&mut rt, "thread-offline-retry-btn");
        rt.frame(0.4);
        assert!(rt.find("thread-offline-banner").is_none());
        assert!(rt.find("composer_input").is_some());
    }

    #[test]
    fn m2_transcript_selection_code_frame_copy_and_independent_collapse() {
        use pigcode_protocol::{HostEvent, ThreadEvent, ThreadEventPayload, ThreadId};

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1440.0, 900.0), env);
        let clip = rune::clipboard::memory();
        rt.use_clipboard(&clip);
        rt.update(|s, _| {
            s.workbench.open = false;
            s.terminal_drawer_open = false;
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}` to be rendered"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Centered readable column caps width at TRANSCRIPT_MAX_W (780pt), and expands in full-width mode.
        let (scroll_r, _) = rt
            .presented("thread-transcript-scroll")
            .expect("thread-transcript-scroll");
        let (col_r, _) = rt
            .presented("thread-transcript-column")
            .expect("thread-transcript-column");
        assert!(
            scroll_r[2] > 900.0,
            "expected wide scroll viewport, got {}",
            scroll_r[2]
        );
        assert!(
            col_r[2] <= 780.5,
            "centered transcript column should cap at 780pt, got {}",
            col_r[2]
        );
        rt.update(|s, _| s.appearance.full_width_page = true);
        rt.frame(0.1);
        let (full_r, _) = rt
            .presented("thread-transcript-column")
            .expect("thread-transcript-column full");
        assert!(
            full_r[2] > 850.0,
            "full_width_page should uncap transcript width, got {}",
            full_r[2]
        );
        rt.update(|s, _| s.appearance.full_width_page = false);
        rt.frame(0.15);

        // 2. Custom Markdown code_frame renders with working Copy and Wrap buttons on Turn 1's answer
        //    even while Turn 1's outer `WorkHeader` is collapsed by default.
        //    Scroll to top so Turn 1's code frame is visible inside the scroll viewport.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(0.18);
        let md_key = "turn-answer-run:run_sample_1";
        let code_header = format!("code-header-{md_key}:0");
        let code_copy = format!("code-copy-{md_key}:0");
        let code_wrap = format!("code-wrap-{md_key}:0");
        assert!(rt.find(&code_header).is_some());
        tap(&mut rt, &code_copy);
        rt.frame(0.2);
        let copied_code = clip.text().expect("code frame copy should write clipboard");
        assert!(
            copied_code.contains("pub fn build_client"),
            "expected Rust code in clipboard, got: {copied_code:?}"
        );
        assert_eq!(
            rt.state.copied_feedback_key.as_deref(),
            Some(format!("code-copy:{md_key}:0").as_str())
        );

        tap(&mut rt, &code_wrap);
        rt.frame(0.25);
        assert!(
            rt.state
                .wrapped_code_blocks
                .contains(&format!("{md_key}:0"))
        );

        // 3. Cross-message text selection via selection_group(true) + Cmd/Ctrl+A + Cmd/Ctrl+C.
        let (md_r, _) = rt.presented(md_key).expect("turn-answer rect");
        let px0 = md_r[0] + 16.0;
        let px1 = md_r[0] + 140.0;
        let py = md_r[1] + 12.0;
        rt.pointer_move(px0, py);
        rt.pointer_down(px0, py);
        rt.pointer_move(px1, py);
        rt.pointer_up(px1, py);
        rt.frame(0.3);
        let dragged = rt.selected_text();
        assert!(
            dragged.as_deref().is_some_and(|s| !s.is_empty()),
            "drag on assistant paragraph at ({px0},{py})..({px1},{py}) (md_r={md_r:?}, hit={:?}) should select text",
            rt.elements_at(px0, py),
        );
        // Rune normalizes Cmd (macOS) and Ctrl (Windows/Linux) into `Mods.cmd` for `Key::Command`.
        let primary_mods = Mods {
            cmd: true,
            ..Mods::default()
        };
        rt.key(KeyEvent {
            key: Key::Command('a'),
            mods: primary_mods,
        });
        rt.frame(0.35);
        let selected = rt
            .selected_text()
            .expect("Cmd/Ctrl+A inside selection_group should select transcript text");
        assert!(
            selected.contains("检查 README") && selected.contains("build_client"),
            "cross-message selection must span user bubble AND assistant Markdown code block, got: {selected:?}"
        );
        rt.key(KeyEvent {
            key: Key::Command('c'),
            mods: primary_mods,
        });
        rt.frame(0.4);
        assert!(
            clip.text()
                .is_some_and(|t| t.contains("检查 README") && t.contains("build_client")),
            "Cmd/Ctrl+C must copy the cross-message transcript selection"
        );

        // 4. Two-layer independent collapse in showcase mode:
        //    both completed turns start with Layer 1 (`WorkHeader`) collapsed; expanding Turn 1's
        //    WorkHeader reveals its collapsed SummaryGroup without expanding Turn 2.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(0.42);
        let t1_work_key = crate::ui::transcript::work_block_key("th_showcase", "run:run_sample_1");
        let t2_work_key = crate::ui::transcript::work_block_key("th_showcase", "run:run_sample_2");
        let t1_summary_key = crate::ui::transcript::summary_block_key(
            "th_showcase",
            "run:run_sample_1",
            "group-tool-sample-tool-read-0",
        );
        assert!(!rt.state.is_transcript_block_expanded(&t1_work_key, false));
        assert!(!rt.state.is_transcript_block_expanded(&t2_work_key, false));
        assert!(
            rt.find("summary-toggle-run:run_sample_1-group-tool-sample-tool-read-0")
                .is_none(),
            "SummaryGroup must be hidden while outer WorkHeader is collapsed"
        );

        tap(&mut rt, "work-toggle-run:run_sample_1");
        rt.frame(0.46);
        assert!(rt.state.is_transcript_block_expanded(&t1_work_key, false));
        assert!(
            !rt.state.is_transcript_block_expanded(&t2_work_key, false),
            "expanding Turn 1 WorkHeader must never expand Turn 2"
        );
        assert!(
            rt.find("summary-toggle-run:run_sample_1-group-tool-sample-tool-read-0")
                .is_some(),
            "expanding Turn 1 WorkHeader must reveal merged SummaryGroup"
        );
        assert!(
            !rt.state
                .is_transcript_block_expanded(&t1_summary_key, false),
            "Layer 2 SummaryGroup must default to collapsed"
        );

        tap(
            &mut rt,
            "summary-toggle-run:run_sample_1-group-tool-sample-tool-read-0",
        );
        rt.frame(0.5);
        assert!(
            rt.state
                .is_transcript_block_expanded(&t1_summary_key, false)
        );
        assert!(
            rt.find("summary-scroll-run:run_sample_1-group-tool-sample-tool-read-0")
                .is_some(),
            "expanding SummaryGroup must reveal scrollable inner trace"
        );

        // 5. Independent per-turn & per-group collapse state on a live two-turn timeline.
        rt.update(|s, _| {
            s.live_mode = true;
            s.transcript_block_expanded.clear();
            let tid = ThreadId("th_showcase".into());
            let mk = |seq: u64, payload: ThreadEventPayload| ThreadEvent {
                seq,
                thread_id: tid.clone(),
                run_id: None,
                created_at: "2026-12-01T00:00:00Z".into(),
                payload,
            };
            for ev in [
                mk(
                    1,
                    ThreadEventPayload::MessageUser {
                        text: "第一轮问题".into(),
                        attachments: Vec::new(),

                        skill_refs: Vec::new(),
                    },
                ),
                mk(
                    2,
                    ThreadEventPayload::Reasoning {
                        text: "第一轮思考内容".into(),
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    3,
                    ThreadEventPayload::ToolStarted {
                        tool_id: "t_bash_1".into(),
                        tool_name: "Bash".into(),
                        summary: Some("echo one".into()),
                        input: None,
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    4,
                    ThreadEventPayload::ToolCompleted {
                        tool_id: "t_bash_1".into(),
                        tool_name: "Bash".into(),
                        is_error: false,
                        output: Some("one".into()),
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    5,
                    ThreadEventPayload::MessageAssistant {
                        text: "第一轮回答".into(),
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    6,
                    ThreadEventPayload::MessageUser {
                        text: "第二轮问题".into(),
                        attachments: Vec::new(),

                        skill_refs: Vec::new(),
                    },
                ),
                mk(
                    7,
                    ThreadEventPayload::Reasoning {
                        text: "第二轮思考内容".into(),
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    8,
                    ThreadEventPayload::ToolStarted {
                        tool_id: "t_read_2".into(),
                        tool_name: "Read".into(),
                        summary: Some("Cargo.toml".into()),
                        input: None,
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    9,
                    ThreadEventPayload::ToolCompleted {
                        tool_id: "t_read_2".into(),
                        tool_name: "Read".into(),
                        is_error: false,
                        output: Some("[workspace]".into()),
                        parent_tool_use_id: None,
                    },
                ),
                mk(
                    10,
                    ThreadEventPayload::MessageAssistant {
                        text: "第二轮回答".into(),
                        parent_tool_use_id: None,
                    },
                ),
            ] {
                s.store.apply_event(HostEvent::ThreadEvent { event: ev });
            }
            s.home_view = HomeView::Thread("th_showcase".into());
        });
        rt.frame(0.6);

        // Both live turns are completed with answers -> Layer 1 WorkHeader collapsed by default.
        let live_w1 = crate::ui::transcript::work_block_key("th_showcase", "seq:1");
        let live_w2 = crate::ui::transcript::work_block_key("th_showcase", "seq:6");
        assert!(!rt.state.is_transcript_block_expanded(&live_w1, false));
        assert!(!rt.state.is_transcript_block_expanded(&live_w2, false));

        // Expand ONLY Turn 1's WorkHeader, then expand Turn 1's merged SummaryGroup (reasoning + bash).
        tap(&mut rt, "work-toggle-seq:1");
        rt.frame(0.65);
        assert!(rt.state.is_transcript_block_expanded(&live_w1, false));
        assert!(!rt.state.is_transcript_block_expanded(&live_w2, false));
        assert!(
            rt.find("summary-toggle-seq:1-group-reasoning-2").is_some(),
            "Turn 1 reasoning + bash must fold into ONE SummaryGroup"
        );
        assert!(
            rt.find("summary-toggle-seq:6-group-reasoning-7").is_none(),
            "Turn 2 work must remain collapsed"
        );

        tap(&mut rt, "summary-toggle-seq:1-group-reasoning-2");
        rt.frame(0.7);
        let live_s1 =
            crate::ui::transcript::summary_block_key("th_showcase", "seq:1", "group-reasoning-2");
        let live_s2 =
            crate::ui::transcript::summary_block_key("th_showcase", "seq:6", "group-reasoning-7");
        assert!(rt.state.is_transcript_block_expanded(&live_s1, false));
        assert!(!rt.state.is_transcript_block_expanded(&live_s2, false));
    }

    #[test]
    fn m2_two_layer_turn_work_header_and_merged_summary_group() {
        use pigcode_protocol::{
            CheckpointId, CheckpointPhase, HostEvent, NoticeLevel, RunId, ThreadEvent,
            ThreadEventPayload, ThreadId,
        };
        use serde_json::json;

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| {
            s.live_mode = true;
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.transcript_block_expanded.clear();

            let tid = ThreadId("th_showcase".into());
            let rid = Some(RunId("run_waves".into()));
            let mut seq = 0u64;
            let mut push = |ts: &str, payload: ThreadEventPayload| {
                seq += 1;
                s.store.apply_event(HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq,
                        thread_id: tid.clone(),
                        run_id: rid.clone(),
                        created_at: ts.into(),
                        payload,
                    },
                });
            };

            push(
                "2026-12-01T10:00:00Z",
                ThreadEventPayload::MessageUser {
                    text: "多波次检查并汇报结果".into(),
                    attachments: Vec::new(),

                    skill_refs: Vec::new(),
                },
            );
            push(
                "2026-12-01T10:00:01Z",
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: None,
                    model_id: None,
                },
            );
            push(
                "2026-12-01T10:00:01Z",
                ThreadEventPayload::CheckpointCreated {
                    checkpoint_id: CheckpointId("cp_w_base".into()),
                    phase: CheckpointPhase::Baseline,
                    label: None,
                },
            );
            push(
                "2026-12-01T10:00:02Z",
                ThreadEventPayload::Notice {
                    key: Some("info".into()),
                    message: "外层提示在折叠时保持可见".into(),
                    level: Some(NoticeLevel::Info),
                },
            );
            push(
                "2026-12-01T10:00:03Z",
                ThreadEventPayload::Reasoning {
                    text: "前置分析".into(),
                    parent_tool_use_id: None,
                },
            );
            push(
                "2026-12-01T10:00:04Z",
                ThreadEventPayload::MessageAssistant {
                    text: "我先按批次运行验证命令。".into(),
                    parent_tool_use_id: None,
                },
            );
            for i in 1..=6usize {
                if i == 4 {
                    push(
                        "2026-12-01T10:00:08Z",
                        ThreadEventPayload::Reasoning {
                            text: "前半段通过，继续执行后半段命令".into(),
                            parent_tool_use_id: None,
                        },
                    );
                }
                let tool_id = format!("wave_cmd_{i}");
                push(
                    "2026-12-01T10:00:10Z",
                    ThreadEventPayload::ToolStarted {
                        tool_id: tool_id.clone(),
                        tool_name: "Bash".into(),
                        summary: Some(format!("cargo test --case {i}")),
                        input: Some(json!({ "command": format!("cargo test --case {i}") })),
                        parent_tool_use_id: None,
                    },
                );
                push(
                    "2026-12-01T10:00:11Z",
                    ThreadEventPayload::ToolCompleted {
                        tool_id,
                        tool_name: "Bash".into(),
                        is_error: false,
                        output: Some("passed".into()),
                        parent_tool_use_id: None,
                    },
                );
            }
            push(
                "2026-12-01T10:00:15Z",
                ThreadEventPayload::MessageAssistant {
                    text: "全部 6 条命令验证通过。".into(),
                    parent_tool_use_id: None,
                },
            );
            push(
                "2026-12-01T10:00:16Z",
                ThreadEventPayload::CheckpointCreated {
                    checkpoint_id: CheckpointId("cp_w_final".into()),
                    phase: CheckpointPhase::Final,
                    label: None,
                },
            );
            push(
                "2026-12-01T10:00:16Z",
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: Some(CheckpointId("cp_w_final".into())),
                },
            );
            s.home_view = HomeView::Thread("th_showcase".into());
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}` to be rendered"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Completed turn defaults to Layer 1 collapsed: WorkHeader + final answer + notice visible,
        //    while intermediate message & merged SummaryGroup stay hidden until clicked.
        assert!(rt.find("work-toggle-run:run_waves").is_some());
        assert!(rt.find("turn-answer-run:run_waves").is_some());
        assert!(rt.find("turn-notice-run:run_waves-notice-4").is_some());
        assert!(rt.find("work-list-run:run_waves").is_none());

        // 2. Expanding Layer 1 reveals intermediate message + ONE merged SummaryGroup (collapsed).
        tap(&mut rt, "work-toggle-run:run_waves");
        rt.frame(0.1);
        assert!(rt.find("work-list-run:run_waves").is_some());
        assert!(rt.find("turn-msg-run:run_waves-msg-6").is_some());
        assert!(
            rt.find("summary-toggle-run:run_waves-group-tool-wave_cmd_1")
                .is_some()
        );
        assert!(
            rt.find("summary-scroll-run:run_waves-group-tool-wave_cmd_1")
                .is_none(),
            "SummaryGroup must default to collapsed when Layer 1 opens"
        );

        // 3. Expanding Layer 2 SummaryGroup reveals height-capped scrollable inner trace & all 6 cmds.
        tap(
            &mut rt,
            "summary-toggle-run:run_waves-group-tool-wave_cmd_1",
        );
        rt.frame(0.2);
        assert!(
            rt.find("summary-scroll-run:run_waves-group-tool-wave_cmd_1")
                .is_some()
        );
        assert!(rt.find("live-tool-row-wave_cmd_1").is_some());
        assert!(rt.find("live-tool-row-wave_cmd_6").is_some());
    }

    #[test]
    fn stall_notice_renders_live_then_archives_into_work_when_completed() {
        use pigcode_protocol::{
            HostEvent, NoticeLevel, RunId, ThreadEvent, ThreadEventPayload, ThreadId,
        };

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);

        let tid = ThreadId("th_showcase".into());
        let rid = RunId("run_stall_ui".into());
        rt.update(|s, _| {
            s.live_mode = true;
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.transcript_block_expanded.clear();
            let mut seq = 0u64;
            let mut push = |created_at: &str, payload: ThreadEventPayload| {
                seq += 1;
                s.store.apply_event(HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: created_at.into(),
                        payload,
                    },
                });
            };
            push(
                "2026-12-07T05:00:00Z",
                ThreadEventPayload::MessageUser {
                    text: "请测试悬浮预览".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            );
            push(
                "2026-12-07T05:00:01Z",
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: None,
                    model_id: None,
                },
            );
            push(
                "2026-12-07T05:00:02Z",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tool_stall_1".into(),
                    tool_name: "browser_open".into(),
                    summary: Some("打开 example.com".into()),
                    input: None,
                    parent_tool_use_id: None,
                },
            );
            push(
                "2026-12-07T05:02:02Z",
                ThreadEventPayload::Notice {
                    key: Some("run.stalled".into()),
                    message: "Run run_stall_ui has produced no events for 120s.".into(),
                    level: Some(NoticeLevel::Warning),
                },
            );
            s.home_view = HomeView::Thread("th_showcase".into());
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // 1. While actively stalled, the localized warning banner is visible in the live turn.
        assert!(
            rt.find("turn-notice-run:run_stall_ui-notice-4").is_some(),
            "active stalled turn must show live warning banner"
        );
        assert!(rt.find("work-stall-note-run:run_stall_ui").is_none());

        // 2. Once tool finishes, assistant answers, and run completes, the loud banner clears from
        //    the main answer area and is archived quietly inside the collapsible work section.
        rt.update(|s, _| {
            let mut push = |seq: u64, created_at: &str, payload: ThreadEventPayload| {
                s.store.apply_event(HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: created_at.into(),
                        payload,
                    },
                });
            };
            push(
                5,
                "2026-12-07T05:05:00Z",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tool_stall_1".into(),
                    tool_name: "browser_open".into(),
                    is_error: false,
                    output: Some("ok".into()),
                    parent_tool_use_id: None,
                },
            );
            push(
                6,
                "2026-12-07T05:05:01Z",
                ThreadEventPayload::MessageAssistant {
                    text: "已打开 https://example.com。".into(),
                    parent_tool_use_id: None,
                },
            );
            push(
                7,
                "2026-12-07T05:05:02Z",
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            );
        });
        rt.frame(0.1);
        rt.frame(0.15);

        assert!(
            rt.find("turn-notice-run:run_stall_ui-notice-4").is_none(),
            "completed turn must NOT keep the orange stall banner above the final answer"
        );
        assert!(rt.find("turn-answer-run:run_stall_ui").is_some());
        assert!(rt.find("work-stall-note-run:run_stall_ui").is_none());

        // 3. Expanding Layer 1 work header reveals the quiet archived stall note inside work.
        let (x, y) = rt
            .find("work-toggle-run:run_stall_ui")
            .expect("work toggle header should be rendered");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);

        assert!(
            rt.find("work-stall-note-run:run_stall_ui").is_some(),
            "expanding work process must show the quiet archived stall recovery note"
        );
    }

    #[test]
    fn m2_sidebar_thread_hover_actions_pin_and_archive() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Hover over `th_approve` so its quick-action Pin & Archive icons fade in.
        let (rx, ry) = rt
            .find("thread-row-th_approve")
            .expect("thread-row-th_approve");
        rt.pointer_move(rx, ry);
        rt.frame(0.2);

        let (px, py) = rt
            .find("thread-pin-th_approve")
            .expect("thread-pin-th_approve");
        rt.pointer_move(px, py);
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.3);
        assert!(
            rt.state
                .threads
                .iter()
                .any(|th| th.id == "th_approve" && th.pinned),
            "clicking hover Pin action should pin the thread"
        );
        assert!(
            rt.find("sidebar-pinned-group").is_some(),
            "pinned section should appear once a thread is pinned"
        );

        // Hover and archive `th_docker` -> hidden when `sidebar_show_archived` is false.
        let (dx, dy) = rt
            .find("thread-row-th_docker")
            .expect("thread-row-th_docker");
        rt.pointer_move(dx, dy);
        rt.frame(0.4);
        let (ax, ay) = rt
            .find("thread-archive-th_docker")
            .expect("thread-archive-th_docker");
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(0.5);
        assert!(
            rt.state
                .threads
                .iter()
                .any(|th| th.id == "th_docker" && th.archived),
            "clicking hover Archive action should archive the thread"
        );
        assert!(
            rt.find("thread-row-th_docker").is_none(),
            "archived thread should hide from sidebar while show_archived is false"
        );
    }

    #[test]
    fn m2_sidebar_git_project_worktree_hierarchy_and_non_git_flat() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Git project `proj_pigcode` renders Project -> Worktree -> Thread hierarchy.
        assert!(rt.find("proj-row-proj_pigcode").is_some());
        assert!(rt.find("wt-row-proj_pigcode-main").is_some());
        assert!(rt.find("wt-row-proj_pigcode-wt_feat_desktop").is_some());
        assert!(rt.find("thread-row-th_showcase").is_some());
        assert!(rt.find("thread-row-th_worktree_ui").is_some());

        // 2. Non-git project `proj_homelab` renders threads directly under project without worktree rows.
        assert!(rt.find("proj-row-proj_homelab").is_some());
        assert!(rt.find("wt-row-proj_homelab-main").is_none());
        assert!(rt.find("thread-row-th_docker").is_some());

        // 3. Collapsing one worktree hides ONLY its threads without collapsing sibling worktrees.
        tap(&mut rt, "wt-row-proj_pigcode-wt_feat_desktop");
        rt.frame(0.1);
        assert!(
            !rt.state
                .is_worktree_expanded("proj_pigcode", Some("wt_feat_desktop"))
        );
        assert!(rt.find("thread-row-th_worktree_ui").is_none());
        assert!(
            rt.find("thread-row-th_showcase").is_some(),
            "main worktree threads must stay visible when sibling worktree collapses"
        );

        // 4. Re-expand and click hover `+` on linked worktree -> opens New Thread bound to that worktree.
        tap(&mut rt, "wt-row-proj_pigcode-wt_feat_desktop");
        rt.frame(0.2);
        assert!(rt.find("thread-row-th_worktree_ui").is_some());

        let (wx, wy) = rt
            .find("wt-row-proj_pigcode-wt_feat_desktop")
            .expect("wt row");
        rt.pointer_move(wx, wy);
        rt.frame(0.25);
        tap(&mut rt, "wt-add-proj_pigcode-wt_feat_desktop");
        rt.frame(0.3);
        assert_eq!(rt.state.home_view, HomeView::NewThread);
        assert_eq!(
            rt.state.selected_project_id.as_deref(),
            Some("proj_pigcode")
        );
        assert_eq!(
            rt.state.selected_worktree_id.as_deref(),
            Some("wt_feat_desktop")
        );
    }

    #[test]
    fn m2_model_picker_two_pane_search_favorites_and_footer_controls() {
        use pigcode_protocol::PermissionMode;

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}`"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // Open the two-pane picker from the composer chip.
        tap(&mut rt, "composer-agent-chip");
        rt.frame(0.1);
        assert!(rt.state.agent_picker_open);
        assert!(rt.find("model-picker-popover").is_some());
        assert!(rt.find("model-rail-favorites").is_some());
        assert!(rt.find("model-rail-agent-claude").is_some());
        assert!(rt.find("model-rail-agent-codex").is_some());
        assert!(rt.find("model-rail-agent-antigravity").is_some());

        // `Cmd/Ctrl+2` selects the 2nd visible row (`Claude Opus 4.1`) while search is focused.
        let primary_mods = Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Mods::default()
        };
        tap(&mut rt, "model-picker-search-input");
        rt.frame(0.11);
        rt.key(KeyEvent {
            key: Key::Command('2'),
            mods: primary_mods,
        });
        rt.frame(0.12);
        assert!(rt.state.agent_picker_open);
        assert_eq!(rt.state.selected_instance_id.as_deref(), Some("claude"));
        assert_eq!(
            rt.state.selected_model_id.as_deref(),
            Some("claude-opus-4-1")
        );
        assert_eq!(rt.state.selected_agent_label, "Claude Opus 4.1");

        // `Cmd/Ctrl+1` also works via global shortcut handler when no input inside picker is focused.
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(
                s,
                &KeyEvent {
                    key: Key::Command('1'),
                    mods: primary_mods,
                },
                tx,
            ));
        });
        rt.frame(0.13);
        assert_eq!(
            rt.state.selected_model_id.as_deref(),
            Some("claude-sonnet-4-5")
        );

        // Searching `"haiku"` and pressing `Enter` selects the first matching row (`Claude Haiku 3.5`).
        tap(&mut rt, "model-picker-search-input");
        rt.update(|s, _| s.model_picker_search.replace_text("haiku"));
        rt.frame(0.14);
        rt.key(key(Key::Enter));
        rt.frame(0.145);
        assert_eq!(
            rt.state.selected_model_id.as_deref(),
            Some("claude-haiku-3-5")
        );
        assert_eq!(rt.state.selected_agent_label, "Claude Haiku 3.5");
        rt.update(|s, _| s.model_picker_search.replace_text(""));
        rt.frame(0.148);

        // Switch to Codex rail tab and search for `o4`.
        tap(&mut rt, "model-rail-agent-codex");
        rt.frame(0.15);
        assert!(rt.find("model-row-codex-gpt-5.3-codex").is_some());
        assert!(rt.find("model-row-codex-o4-mini").is_some());

        rt.update(|s, _| s.model_picker_search.replace_text("o4"));
        rt.frame(0.2);
        assert!(rt.find("model-row-codex-gpt-5.3-codex").is_none());
        assert!(rt.find("model-row-codex-o4-mini").is_some());

        // Select `o4-mini`: updates composer immediately while keeping picker open for footer tweaks.
        tap(&mut rt, "model-row-codex-o4-mini");
        rt.frame(0.25);
        assert!(rt.state.agent_picker_open);
        assert_eq!(rt.state.selected_instance_id.as_deref(), Some("codex"));
        assert_eq!(rt.state.selected_model_id.as_deref(), Some("o4-mini"));
        assert_eq!(rt.state.selected_agent_label, "o4-mini");

        // Star `o4-mini`, clear search, switch to Favorites tab, verify it appears.
        tap(&mut rt, "model-star-codex-o4-mini");
        rt.update(|s, _| s.model_picker_search.replace_text(""));
        rt.frame(0.3);
        assert!(rt.state.is_favorite_model("codex", "o4-mini"));
        tap(&mut rt, "model-rail-favorites");
        rt.frame(0.35);
        assert!(rt.find("model-row-codex-o4-mini").is_some());

        // Tune footer effort, Plan toggle, and upward Permission submenu.
        tap(&mut rt, "model-effort-high");
        tap(&mut rt, "model-plan-toggle");
        tap(&mut rt, "model-permission-btn");
        rt.frame(0.4);
        assert_eq!(rt.state.selected_effort.as_deref(), Some("high"));
        assert!(rt.state.selected_plan_mode);
        assert!(rt.state.model_picker_permission_open);
        assert!(rt.find("model-permission-menu").is_some());

        // Pressing Escape (via AppSpec global key handler or search input focus) closes ONLY the
        // permission submenu first, keeping ModelPicker open.
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.45);
        assert!(!rt.state.model_picker_permission_open);
        assert!(rt.state.agent_picker_open);

        // Reopen permission menu and pick `ApprovalRequired`.
        tap(&mut rt, "model-permission-btn");
        rt.frame(0.5);
        tap(&mut rt, "model-perm-opt-ApprovalRequired");
        rt.frame(0.55);
        assert_eq!(
            rt.state.selected_permission_mode,
            PermissionMode::ApprovalRequired
        );
        assert!(!rt.state.model_picker_permission_open);

        // Focus search inside picker and press Escape -> `on_key_preview` closes ModelPicker cleanly.
        tap(&mut rt, "model-picker-search-input");
        rt.frame(0.58);
        rt.key(key(Key::Escape));
        rt.frame(0.6);
        assert!(!rt.state.agent_picker_open);
    }

    #[test]
    fn m2_active_thread_composer_single_line_to_multiline_wrap_and_narrow_bottom_bar() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // 1. In split view (sidebar + right workbench open), composer automatically uses expanded
        //    2-row layout with internal bottom action bar so input text is never crowded.
        assert!(rt.state.workbench.open);
        assert!(rt.state.composer.is_expanded(false));
        assert!(rt.find("composer-bottom-bar").is_some());

        // 2. When workbench closes in a wide viewport, empty composer settles into compact 1-line mode.
        rt.update(|s, _| {
            s.workbench.open = false;
            s.composer.edit.clear();
            s.composer.wrapped = false;
        });
        rt.frame(0.1);
        rt.frame(0.15);
        assert!(
            rt.state.composer.last_box_width >= 660.0,
            "wide center column composer width should be >= 660px, got {}",
            rt.state.composer.last_box_width
        );
        assert!(!rt.state.composer.is_expanded(false));
        assert!(rt.find("composer-bottom-bar").is_none());

        // 3. Pressing Shift+Enter wraps into 2-row expanded layout with bottom bar and preserves typing.
        let (ix, iy) = rt.find("composer_input").expect("composer_input");
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(0.2);
        rt.key(key(Key::Text("第一行".into())));
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        rt.frame(0.25);
        assert!(rt.state.composer.wrapped);
        assert!(rt.state.composer.is_expanded(false));
        assert!(rt.find("composer-bottom-bar").is_some());

        // Continued typing after layout transition still lands in `composer_input`.
        rt.key(key(Key::Text("第二行".into())));
        rt.frame(0.3);
        assert_eq!(rt.state.composer.edit.text, "第一行\n第二行");

        // 4. Editing back to single non-empty line stays expanded (sticky), clearing collapses back.
        rt.update(|s, _| {
            s.composer.edit.replace_text("短文本");
            s.composer.sync_after_change();
        });
        rt.frame(0.35);
        assert!(
            rt.state.composer.wrapped,
            "sticky wrap must stay expanded until composer is emptied"
        );
        rt.update(|s, _| {
            s.composer.edit.clear();
            s.composer.sync_after_change();
        });
        rt.frame(0.4);
        assert!(!rt.state.composer.wrapped);
        assert!(!rt.state.composer.is_expanded(false));
    }

    #[test]
    fn m2_agent_brand_icon_detection_covers_official_providers() {
        use crate::ui::icons::{AgentBrand, detect_agent_brand};

        assert_eq!(
            detect_agent_brand("claude", Some("claude"), "Claude Code"),
            Some(AgentBrand::Claude)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("codex"), "Codex"),
            Some(AgentBrand::Codex)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("antigravity"), "Antigravity"),
            Some(AgentBrand::Antigravity)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("agy"), "Antigravity (ACP)"),
            Some(AgentBrand::Antigravity)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("google-antigravity"), "Google Antigravity"),
            Some(AgentBrand::Antigravity)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("gemini-cli"), "Gemini CLI"),
            Some(AgentBrand::Gemini)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("opencode"), "OpenCode"),
            Some(AgentBrand::OpenCode)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("cursor-agent"), "Cursor"),
            Some(AgentBrand::Cursor)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("grok"), "Grok"),
            Some(AgentBrand::Grok)
        );
        assert_eq!(
            detect_agent_brand("acp", Some("kiro"), "Kiro"),
            Some(AgentBrand::Kiro)
        );
        assert_eq!(detect_agent_brand("acp", Some("fake"), "Fake Agent"), None);
    }

    #[test]
    fn m2_appearance_hsv_color_picker_math_and_live_drag_work() {
        use crate::state::{AppearanceHexField, AppearanceMenuKind};
        use crate::ui::theme::{format_rgb_hex, hsv_to_rgb, rgb_to_hsv};

        // 1. Round-trip HSV math accuracy on saturated & edge colors.
        for &(r, g, b) in &[
            (255u8, 0u8, 0u8),
            (0, 255, 0),
            (0, 0, 255),
            (1, 105, 204),
            (219, 39, 119),
            (255, 255, 255),
            (0, 0, 0),
        ] {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            let (rr, gg, bb) = hsv_to_rgb(h, s, v);
            assert!(
                rr.abs_diff(r) <= 1 && gg.abs_diff(g) <= 1 && bb.abs_diff(b) <= 1,
                "HSV round-trip mismatch for ({r},{g},{b}): got ({rr},{gg},{bb})"
            );
        }
        assert_eq!(format_rgb_hex(1, 105, 204), "#0169CC");

        // 2. Clicking the accent swatch opens the HSV popover, dragging Hue/SV updates live,
        //    and Escape dismisses it cleanly.
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Appearance);
            s.select_theme_preset("chatgpt", false);
        });
        rt.frame(0.0);

        let (sx, sy) = rt
            .find("appearance-accent-hex-swatch")
            .expect("accent color swatch must exist");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.05);
        assert_eq!(
            rt.state.settings.appearance_open_menu,
            Some(AppearanceMenuKind::ColorPicker(AppearanceHexField::Accent))
        );
        assert!(rt.find("appearance-hsv-picker-popover").is_some());
        assert!(rt.find("hsv-sv-plane").is_some());
        assert!(rt.find("hsv-hue-strip").is_some());

        // Dragging on the SV plane updates the accent hex live.
        let before_hex = rt.state.settings.appearance_accent_hex_edit.text.clone();
        let (px, py) = rt.find("hsv-sv-plane").expect("hsv-sv-plane");
        rt.pointer_down(px + 30.0, py - 24.0);
        rt.pointer_move(px + 42.0, py - 30.0);
        rt.pointer_up(px + 42.0, py - 30.0);
        rt.frame(0.1);
        assert_ne!(
            rt.state.settings.appearance_accent_hex_edit.text, before_hex,
            "dragging SV plane must update accent hex live"
        );
        assert_eq!(
            rt.state.appearance.light.accent_hex.as_deref(),
            Some(rt.state.settings.appearance_accent_hex_edit.text.as_str())
        );

        // Dragging on the Hue strip shifts the hue angle live.
        let (hx, hy) = rt.find("hsv-hue-strip").expect("hsv-hue-strip");
        let before_hue = rt.state.settings.appearance_picker_hsv.0;
        rt.pointer_down(hx - 60.0, hy);
        rt.pointer_up(hx - 60.0, hy);
        rt.frame(0.15);
        assert!(
            (rt.state.settings.appearance_picker_hsv.0 - before_hue).abs() > 1.0,
            "dragging Hue strip must shift hue"
        );

        // Escape closes the HSV popover cleanly.
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.2);
        assert!(rt.state.settings.appearance_open_menu.is_none());
        assert!(rt.find("appearance-hsv-picker-popover").is_none());
    }

    #[test]
    fn m2_sidebar_customize_popover_toggles_preferences_cleanly() {
        use crate::state::{SidebarGrouping, SidebarStatusScope, SidebarThreadOrder};

        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing `{key}`"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };
        rt.frame(0.0);

        tap(&mut rt, "sidebar-filter-btn");
        rt.frame(0.05);
        assert!(rt.state.sidebar_menu_open);
        assert!(rt.find("sidebar-customize-popover").is_some());
        assert!(rt.find("sidebar-group-project").is_some());
        assert!(rt.find("sidebar-group-updated").is_some());

        tap(&mut rt, "sidebar-group-updated");
        rt.frame(0.1);
        assert_eq!(rt.state.sidebar_grouping, SidebarGrouping::Updated);

        tap(&mut rt, "sidebar-order-status");
        rt.frame(0.15);
        assert_eq!(rt.state.sidebar_thread_order, SidebarThreadOrder::Status);

        tap(&mut rt, "sidebar-filter-unread");
        rt.frame(0.2);
        assert_eq!(rt.state.sidebar_status_scope, SidebarStatusScope::Unread);
        assert!(rt.find("sidebar-customize-reset").is_some());

        tap(&mut rt, "sidebar-customize-reset");
        rt.frame(0.25);
        assert_eq!(rt.state.sidebar_grouping, SidebarGrouping::Project);
        assert_eq!(rt.state.sidebar_status_scope, SidebarStatusScope::All);
    }

    #[test]
    fn m2_checkpoint_label_normalization_and_phase_labels() {
        use crate::state::{CheckpointPhase, normalize_checkpoint_label};

        assert_eq!(CheckpointPhase::Baseline.label(), "运行前基线");
        assert_eq!(CheckpointPhase::Final.label(), "运行后快照");
        assert_eq!(CheckpointPhase::Manual.label(), "手动检查点");

        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Baseline, Some("before run")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Final, Some("After Run")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Baseline, Some("  baseline  ")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Final, Some("final")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Manual, Some("manual")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Manual, Some("")),
            None
        );
        assert_eq!(
            normalize_checkpoint_label(CheckpointPhase::Manual, Some("重构前检查点")),
            Some("重构前检查点".to_owned())
        );
    }

    #[test]
    fn m2_wave5_electron_typography_sections_and_orca_sidebar() {
        use crate::ui::theme::PigcodeTheme;

        // 1. Verify exact `anomalyco/opencode-rune` native Rune/Parley typography tokens on Light & Dark.
        let sample = DesktopState::default();
        for dark in [false, true] {
            let t = PigcodeTheme::build_with_appearance(dark, sample.accent, &sample.appearance);
            assert!((t.ty_transcript.size - 14.0).abs() < 0.01);
            assert!((t.ty_transcript.line_height - 22.4).abs() < 0.01);
            assert!((t.ty_transcript.weight - 440.0).abs() < 0.01);
            assert!((t.ty_user_bubble.size - 14.0).abs() < 0.01);
            assert!((t.ty_user_bubble.line_height - 21.0).abs() < 0.01);
            assert!((t.ty_thought.size - 13.0).abs() < 0.01);
            assert!((t.ty_thought.line_height - 20.0).abs() < 0.01);
            assert!((t.ty_cv_ui.size - 13.0).abs() < 0.01);
            assert!((t.ty_cv_ui.line_height - 16.0).abs() < 0.01);
            assert!((t.ty_cv_ui.tracking + 0.04).abs() < 0.005);
            assert!((t.ty_cv_mono.size - 13.0).abs() < 0.01);
            assert!((t.ty_cv_mono.line_height - 20.0).abs() < 0.01);
            assert!((t.ty_tool_code.size - 13.0).abs() < 0.01);
            assert!((t.ty_tool_code.line_height - 20.0).abs() < 0.01);
            assert!((t.ty_ui_semibold.size - 13.0).abs() < 0.01);
            assert!((t.ty_ui_semibold.weight - 600.0).abs() < 0.01);
        }

        // 2. Verify PlanCard, inline Subagent, and expandable FileSummary in transcript.
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing `{key}`"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };
        rt.update(|s, _| {
            s.workbench.open = false;
            s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
            configure_sample_expanded_work(s, true);
        });
        rt.frame(0.0);
        rt.frame(0.05);

        assert!(
            rt.find("plan-card-sample-tool-plan-1").is_some(),
            "Turn 1 expanded work must render dedicated PlanCard"
        );
        assert!(
            rt.find("live-subagent-sample-subagent-explore-1").is_some(),
            "Turn 2 expanded work must render inline Subagent row"
        );
        assert!(
            rt.find("turn-files-run:run_sample_1-head").is_some(),
            "Turn 1 (which edits protocol.rs) must render expandable per-turn FileSummary header"
        );
        assert!(
            rt.find("turn-files-run:run_sample_2-head").is_none()
                && rt.find("thread-changes-card-head").is_none(),
            "read-only Turn 2 must NOT render a FileSummary card even when workspace has dirty diff"
        );
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_key_to("turn-files-run:run_sample_1-head", 120.0);
        });
        rt.frame(0.0);
        rt.frame(0.35);
        tap(&mut rt, "turn-files-run:run_sample_1-head");
        rt.frame(0.1);
        assert!(
            rt.state
                .is_transcript_block_expanded("files:th_showcase:run:run_sample_1", false),
            "clicking Turn 1 FileSummary header must expand per-file list"
        );

        // 3. Verify Orca-inspired sidebar Worktree Cards and compact single-line thread rows.
        let (wt_r, _) = rt
            .presented("wt-group-proj_pigcode-wt_feat_desktop")
            .expect("Orca worktree card must render");
        assert!(wt_r[2] > 180.0 && wt_r[3] >= 48.0);
        let (th_r, _) = rt
            .presented("thread-row-th_showcase")
            .expect("compact thread row inside worktree card must render");
        assert!(
            th_r[3] <= 30.0,
            "compact single-line thread row should stay <= 30pt tall, got {}",
            th_r[3]
        );
    }

    #[test]
    fn m2_wave6_opencode_table_wrap_launch_and_inline_thinking() {
        use crate::ui::theme::MotionPref;
        use std::sync::atomic::Ordering;

        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| {
            s.workbench.open = false;
            s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
        });
        rt.frame(0.0);
        rt.frame(0.05);

        // 1. Multi-column Chinese + long inline-code Markdown Table fits 100% inside TRANSCRIPT_MAX_W
        //    (696pt) with wrapped cells and zero horizontal right-edge cutoff.
        let (col_r, _) = rt
            .presented("thread-transcript-column")
            .expect("transcript column");
        assert!(
            col_r[2] <= crate::ui::transcript::TRANSCRIPT_MAX_W + 0.5,
            "opencode-rune transcript column should cap at 696pt, got {}",
            col_r[2]
        );
        let (ans_r, _) = rt
            .presented("turn-answer-run:run_sample_2")
            .expect("Turn 2 rich Markdown answer");
        assert!(
            ans_r[2] <= col_r[2] + 1.0,
            "Markdown answer with wide Chinese + inline-code table must fit inside column ({} <= {})",
            ans_r[2],
            col_r[2]
        );
        // Verify narrow width with Workbench open still computes smaller text_width cleanly.
        rt.update(|s, _| s.workbench.open = true);
        rt.frame(0.08);
        let narrow_tw = crate::ui::transcript::transcript_text_width(&rt.state);
        assert!(
            narrow_tw < crate::ui::transcript::TRANSCRIPT_MAX_W,
            "opening workbench should narrow text_width below 696pt, got {narrow_tw}"
        );
        rt.update(|s, _| s.workbench.open = false);
        rt.frame(0.1);

        // 2. Composer-to-transcript `Tx::launch` bubble flight:
        //    submitting from active thread mounts `u-local-{id}/bubble` in the same commit
        //    and triggers `tx.launch("composer_input", "u-local-{id}/bubble")`.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("测试气泡从输入框飞入对话列表");
            s.composer.sync_after_change();
            s.submit_composer_tx(tx);
        });
        rt.frame(0.15);
        assert_eq!(
            rt.state.last_launched_bubble_key.as_deref(),
            Some("u-local-1/bubble"),
            "submitting from active composer at bottom must trigger Tx::launch to u-local-1/bubble"
        );
        assert!(
            rt.find("u-local-1").is_some(),
            "submitted user message row u-local-1 must mount immediately in transcript"
        );

        // Reduce motion disables `Tx::launch` cleanly.
        rt.update(|s, tx| {
            s.appearance.reduce_motion = MotionPref::On;
            s.composer.edit.replace_text("减少动态效果下跳过飞行动画");
            s.composer.sync_after_change();
            s.submit_composer_tx(tx);
        });
        rt.frame(0.2);
        assert!(
            rt.state.last_launched_bubble_key.is_none(),
            "reduce_motion = On must skip Tx::launch"
        );
        assert!(rt.find("u-local-2").is_some());

        // Scrolled-up state skips launch and jumps cleanly to bottom.
        rt.update(|s, tx| {
            s.appearance.reduce_motion = MotionPref::Off;
            s.transcript_at_bottom.store(false, Ordering::Relaxed);
            s.composer.edit.replace_text("上滚浏览时发送直接回到底部");
            s.composer.sync_after_change();
            s.submit_composer_tx(tx);
        });
        rt.frame(0.25);
        assert!(
            rt.state.last_launched_bubble_key.is_none(),
            "submitting while scrolled up must jump to bottom instead of flying offscreen"
        );
        assert!(rt.state.transcript_at_bottom.load(Ordering::Relaxed));

        // 3. Expanded multi-command SummaryGroup renders inline thinking/reasoning DEFAULT-COLLAPSED
        //    (`default_open = false`, Wave 10 clean-by-default spec) with a clickable `思考 · ... >`
        //    toggle that expands into muted Markdown independently alongside unified Shell cards.
        rt.update(|s, _| {
            configure_sample_work_showcase(s);
        });
        rt.frame(0.3);
        let t1_turns = crate::ui::transcript::sample_showcase_timeline().projected_turns();
        let t1_reasoning_key = t1_turns[0]
            .grouped_work()
            .into_iter()
            .find_map(|e| match e {
                pigcode_client::WorkEntry::SummaryGroup { items, .. } => {
                    items.into_iter().find_map(|it| match it {
                        pigcode_client::TurnWorkItem::Reasoning { key, .. } => Some(key),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("Turn 1 SummaryGroup should contain a reasoning item");
        let inline_toggle_key =
            format!("group-reasoning-toggle-run:run_sample_1-{t1_reasoning_key}");
        let inline_body_key = format!("group-reasoning-run:run_sample_1-{t1_reasoning_key}-body");
        assert!(
            rt.find(&inline_toggle_key).is_some(),
            "expanded SummaryGroup must expose a clickable collapsible thinking toggle `{inline_toggle_key}`"
        );
        assert!(
            rt.presented(&inline_body_key).is_none(),
            "expanded SummaryGroup must default-collapse inline thinking `{inline_body_key}`"
        );
        assert!(
            rt.find("tool-inset-sample-tool-shell-1").is_some(),
            "explicitly expanded unified single-card Shell output must render inside expanded group"
        );
    }

    #[test]
    fn m2_wave7_bubble_fly_in_live_active_and_new_thread() {
        use pigcode_protocol::{
            HostId, PermissionMode, ProjectId, RunId, ThreadEvent, ThreadEventPayload, ThreadId,
            ThreadStatus, ThreadSummary,
        };
        use std::sync::atomic::Ordering;

        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected clickable node `{key}`"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        let push_ev = |s: &mut DesktopState,
                       host: &HostId,
                       thread: &str,
                       run: &str,
                       seq: u64,
                       ts: &str,
                       payload: ThreadEventPayload| {
            s.store.apply_event_for_host(
                host,
                pigcode_protocol::HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq,
                        thread_id: ThreadId(thread.into()),
                        run_id: Some(RunId(run.into())),
                        created_at: ts.into(),
                        payload,
                    },
                },
            );
        };

        // Seed a live-mode active thread with one completed turn.
        let tid = "th_live_flight";
        let host_id_str = rt.state.selected_host_id.clone();
        let host = HostId(host_id_str.clone());
        let project_id_str = rt
            .state
            .selected_project_id
            .clone()
            .unwrap_or_else(|| "proj_pigcode".into());
        rt.update(|s, _| {
            s.live_mode = true;
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
            push_ev(
                s,
                &host,
                tid,
                "run_0",
                1,
                "2026-12-01T10:00:00Z",
                ThreadEventPayload::MessageUser {
                    text: "上一轮问题".into(),
                    attachments: Vec::new(),

                    skill_refs: Vec::new(),
                },
            );
            push_ev(
                s,
                &host,
                tid,
                "run_0",
                2,
                "2026-12-01T10:00:01Z",
                ThreadEventPayload::MessageAssistant {
                    text: "上一轮已完成。".into(),
                    parent_tool_use_id: None,
                },
            );
            push_ev(
                s,
                &host,
                tid,
                "run_0",
                3,
                "2026-12-01T10:00:02Z",
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            );
            s.store.set_host_threads(
                &host,
                vec![ThreadSummary {
                    id: ThreadId(tid.into()),
                    host_id: host.clone(),
                    project_id: ProjectId(project_id_str.clone()),
                    parent_thread_id: None,
                    title: "飞入动画回归测试".into(),
                    status: ThreadStatus::Idle,
                    pinned: false,
                    archived: false,
                    unread: false,
                    read_seq: 3,
                    latest_seq: 3,
                    default_agent_id: "claude".into(),
                    default_instance_id: Some("claude".into()),
                    last_agent_id: Some("claude".into()),
                    last_model_id: Some("claude-sonnet-4-5".into()),
                    observed_model_id: None,
                    observed_model_run_id: None,
                    permission_mode: PermissionMode::ApprovalRequired,
                    plan_mode: false,
                    last_run_id: Some(RunId("run_0".into())),
                    worktree_id: None,
                    pending_kind: None,
                    updated_at: "2026-12-01T10:00:02Z".into(),
                }],
            );
            s.threads.insert(
                0,
                crate::state::ThreadDisplay {
                    id: tid.into(),
                    project_id: project_id_str.clone(),
                    host_id: host_id_str.clone(),
                    title: "飞入动画回归测试".into(),
                    subtitle: "上一轮问题".into(),
                    time_label: "刚刚".into(),
                    agent_id: "claude".into(),
                    instance_id: Some("claude".into()),
                    agent_name: "Claude Code".into(),
                    worktree_id: None,
                    worktree_branch: Some("main".into()),
                    status: ThreadStatus::Idle,
                    pinned: false,
                    archived: false,
                    unread: false,
                    updated_rank: 0,
                },
            );
            s.open_thread(tid);
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Scenario A: Active Thread submit via Enter + mid-flight daemon poll echo
        // (`MessageUser` + `RunStarted`) MUST NOT destroy or snap the flying bubble.
        rt.update(|s, _| {
            s.composer.edit.replace_text("检查 active thread 飞入动画");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.edit.focused = true;
            s.composer.sync_after_change();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let composer_y = rt
            .presented("composer_input")
            .expect("composer_input must be presented before submit")
            .0[1];

        tap(&mut rt, "composer_input");
        rt.frame(1.0 / 60.0);
        rt.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: rune::Mods::default(),
        });
        let anim_0 = rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.last_launched_bubble_key.as_deref(),
            Some("u-local-1/bubble"),
            "active-thread live submit must invoke Tx::launch"
        );
        let y_step0 = rt
            .presented("u-local-1/bubble")
            .expect("u-local-1/bubble must mount immediately")
            .0[1];
        assert!(anim_0, "bubble launch must be animating on frame 0");
        assert!(
            (y_step0 - composer_y).abs() < 120.0,
            "bubble frame 0 (y={y_step0}) must start near composer_input (y={composer_y})"
        );

        // Simulate daemon echoing `MessageUser` + `RunStarted` ~16ms later (mid-flight!).
        // Because `u-local-1` stays a direct child of `thread-transcript-column` with invariant
        // `bubble.local`, Rune keeps the flight alive instead of snapping it to rest.
        rt.update(|s, _| {
            push_ev(
                s,
                &host,
                tid,
                "run_1",
                4,
                "2026-12-01T10:01:00Z",
                ThreadEventPayload::MessageUser {
                    text: "检查 active thread 飞入动画".into(),
                    attachments: Vec::new(),

                    skill_refs: Vec::new(),
                },
            );
            push_ev(
                s,
                &host,
                tid,
                "run_1",
                5,
                "2026-12-01T10:01:00Z",
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: Some("claude".into()),
                    model_id: Some("claude-sonnet-4-5".into()),
                },
            );
            s.reconcile_live_sends();
        });

        let anim_after_echo = rt.frame(1.0 / 60.0);
        let y_after_echo = rt
            .presented("u-local-1/bubble")
            .expect("u-local-1/bubble must remain presented after echo")
            .0[1];
        let _ = rt.frame(1.0 / 60.0);
        let y_mid = rt
            .presented("u-local-1/bubble")
            .expect("u-local-1/bubble mid-flight")
            .0[1];
        for _ in 0..75 {
            rt.frame(1.0 / 60.0);
        }
        let y_rest = rt
            .presented("u-local-1/bubble")
            .expect("u-local-1/bubble at rest")
            .0[1];

        eprintln!(
            "WAVE7 ACTIVE-THREAD FLIGHT: composer_y={composer_y:.1} -> step0={y_step0:.1} -> after_echo={y_after_echo:.1} -> mid={y_mid:.1} -> rest={y_rest:.1}"
        );
        assert!(
            anim_after_echo,
            "flight must keep animating after mid-flight MessageUser + RunStarted echo"
        );
        assert!(
            y_after_echo > y_rest + 40.0,
            "bubble MUST NOT snap to rest (y={y_rest}) on mid-flight daemon echo (got y={y_after_echo})"
        );
        assert!(
            y_mid < y_step0 && y_mid > y_rest + 10.0,
            "bubble must glide monotonically upward from composer (step0={y_step0} -> mid={y_mid} -> rest={y_rest})"
        );

        // Scenario B: Live `NewThread` -> `PendingThread` -> `ThreadCreated` + `MessageUser` via
        // clicking `composer-send-btn`.
        rt.update(|s, tx| {
            s.open_new_thread(tx);
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.composer.edit.replace_text("帮我分析一下当前项目");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let new_composer_y = rt
            .presented("composer_input")
            .expect("centered NewThread composer_input must be presented")
            .0[1];
        assert!(
            new_composer_y > 300.0,
            "NewThread composer should be vertically centered (got y={new_composer_y})"
        );

        tap(&mut rt, "composer-send-btn");
        let new_anim_0 = rt.frame(1.0 / 60.0);
        assert!(
            matches!(rt.state.home_view, HomeView::PendingThread(_)),
            "NewThread submit must immediately enter HomeView::PendingThread in the input commit"
        );
        let launched_key = rt
            .state
            .last_launched_bubble_key
            .clone()
            .expect("NewThread submit must invoke Tx::launch");

        let new_y0 = rt
            .presented(&launched_key)
            .expect("pending-thread bubble must be presented on frame 0")
            .0[1];
        assert!(
            new_anim_0,
            "NewThread bubble launch must animate on frame 0"
        );
        assert!(
            new_y0 > 240.0,
            "NewThread bubble must start near centered composer (got y={new_y0}, composer_y={new_composer_y})"
        );

        // Simulate `ThreadCreated` + `MessageUser` + `RunStarted` arriving mid-flight!
        let new_tid = "th_live_new_2";
        rt.update(|s, _| {
            s.store.set_host_threads(
                &host,
                vec![ThreadSummary {
                    id: ThreadId(new_tid.into()),
                    host_id: host.clone(),
                    project_id: ProjectId("proj_pigcode".into()),
                    parent_thread_id: None,
                    title: "帮我分析一下当前项目".into(),
                    status: ThreadStatus::Running,
                    pinned: false,
                    archived: false,
                    unread: false,
                    read_seq: 2,
                    latest_seq: 2,
                    default_agent_id: "claude".into(),
                    default_instance_id: Some("claude".into()),
                    last_agent_id: Some("claude".into()),
                    last_model_id: Some("claude-sonnet-4-5".into()),
                    observed_model_id: None,
                    observed_model_run_id: None,
                    permission_mode: PermissionMode::ApprovalRequired,
                    plan_mode: false,
                    last_run_id: Some(RunId("run_new_1".into())),
                    worktree_id: None,
                    pending_kind: None,
                    updated_at: "2026-12-01T10:02:00Z".into(),
                }],
            );
            s.threads.insert(
                0,
                crate::state::ThreadDisplay {
                    id: new_tid.into(),
                    project_id: project_id_str.clone(),
                    host_id: host_id_str.clone(),
                    title: "帮我分析一下当前项目".into(),
                    subtitle: "帮我分析一下当前项目".into(),
                    time_label: "刚刚".into(),
                    agent_id: "claude".into(),
                    instance_id: Some("claude".into()),
                    agent_name: "Claude Code".into(),
                    worktree_id: None,
                    worktree_branch: Some("main".into()),
                    status: ThreadStatus::Running,
                    pinned: false,
                    archived: false,
                    unread: false,
                    updated_rank: 0,
                },
            );
            push_ev(
                s,
                &host,
                new_tid,
                "run_new_1",
                1,
                "2026-12-01T10:02:00Z",
                ThreadEventPayload::MessageUser {
                    text: "帮我分析一下当前项目".into(),
                    attachments: Vec::new(),

                    skill_refs: Vec::new(),
                },
            );
            push_ev(
                s,
                &host,
                new_tid,
                "run_new_1",
                2,
                "2026-12-01T10:02:00Z",
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: Some("claude".into()),
                    model_id: Some("claude-sonnet-4-5".into()),
                },
            );
            for opt in &mut s.pending_live_sends {
                if opt.thread_id.is_none() {
                    opt.thread_id = Some(new_tid.into());
                }
            }
            s.home_view = HomeView::Thread(new_tid.into());
            s.reconcile_live_sends();
        });

        let new_anim_after = rt.frame(1.0 / 60.0);
        let new_y_after = rt
            .presented(&launched_key)
            .expect("bubble must survive PendingThread -> Thread transition")
            .0[1];
        for _ in 0..75 {
            rt.frame(1.0 / 60.0);
        }
        let new_y_rest = rt
            .presented(&launched_key)
            .expect("bubble settled at top of new thread")
            .0[1];

        eprintln!(
            "WAVE7 NEW-THREAD FLIGHT: composer_y={new_composer_y:.1} -> step0={new_y0:.1} -> after_created={new_y_after:.1} -> rest={new_y_rest:.1}"
        );
        assert!(
            new_anim_after,
            "NewThread flight must continue smoothly after ThreadCreated + MessageUser echo"
        );
        assert!(
            new_y_after > new_y_rest + 40.0,
            "NewThread bubble must NOT snap on ThreadCreated (y_after={new_y_after}, rest={new_y_rest})"
        );
        assert!(
            new_y_rest < 180.0,
            "NewThread bubble must settle at the top of the transcript (got rest={new_y_rest})"
        );

        // Scenario C: `open_thread` must reset stale `transcript_at_bottom` so switching threads
        // never silently suppresses future bubble launches.
        rt.update(|s, _| {
            s.transcript_at_bottom.store(false, Ordering::Relaxed);
            s.open_thread(tid);
        });
        assert!(
            rt.state.transcript_at_bottom.load(Ordering::Relaxed),
            "open_thread must reset transcript_at_bottom to true"
        );
    }

    #[test]
    fn m2_wave7_collapsible_thinking_unified_shell_user_menu_and_migration() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected clickable node `{key}`"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
        };

        // 1. Inline thinking inside expanded SummaryGroup is default-open AND independently collapsible.
        rt.update(|s, _| {
            configure_sample_work_showcase(s);
        });
        rt.frame(0.0);
        let t1_turns = crate::ui::transcript::sample_showcase_timeline().projected_turns();
        let t1_reasoning_key = t1_turns[0]
            .grouped_work()
            .into_iter()
            .find_map(|e| match e {
                pigcode_client::WorkEntry::SummaryGroup { items, .. } => {
                    items.into_iter().find_map(|it| match it {
                        pigcode_client::TurnWorkItem::Reasoning { key, .. } => Some(key),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("Turn 1 SummaryGroup reasoning item");
        let toggle_key = format!("group-reasoning-toggle-run:run_sample_1-{t1_reasoning_key}");
        let body_key = format!("group-reasoning-run:run_sample_1-{t1_reasoning_key}-body");
        assert!(rt.find(&toggle_key).is_some());
        assert!(
            rt.presented(&body_key).is_none(),
            "inline reasoning inside expanded SummaryGroup must default to collapsed (Wave 10)"
        );
        tap(&mut rt, &toggle_key);
        assert!(
            rt.presented(&body_key).is_some(),
            "clicking inline thinking toggle must expand muted Markdown thinking body"
        );
        assert!(
            rt.find("tool-inset-sample-tool-shell-1").is_some(),
            "toggling inline thinking must leave the enclosing SummaryGroup & tools open"
        );
        tap(&mut rt, &toggle_key);
        rt.frame(0.25);
        assert!(
            rt.presented(&body_key).is_none(),
            "clicking inline thinking toggle again must re-collapse only that thinking block"
        );

        // 2. Unified single-card Shell output (single Copy button + exit code footer).
        rt.update(|s, _| {
            configure_wave7_work_shell_scene(s);
            s.transcript_block_expanded.insert(
                crate::ui::transcript::tool_block_key("th_wave7_shell", "wave7-shell-ok"),
                true,
            );
        });
        rt.frame(0.05);
        assert!(rt.find("tool-inset-wave7-shell-fail").is_some());
        assert!(
            rt.find("tool-copy-btn-wave7-shell-fail").is_some(),
            "unified Shell card must expose a single top-right Copy button"
        );
        assert!(
            rt.find("tool-copy-out-btn-wave7-shell-fail").is_none(),
            "unified Shell card must NOT render a duplicate second Copy button"
        );
        assert!(
            rt.find("tool-inset-footer-wave7-shell-fail").is_some(),
            "failed Shell card with exit code 1 must render bottom-right exit-code footer"
        );
        assert!(
            rt.find("tool-inset-wave7-shell-ok").is_some()
                && rt.find("tool-inset-footer-wave7-shell-ok").is_none(),
            "successful Shell card must render cleanly without an error footer"
        );

        // 3. User bubble chevron popover menu (`复制消息` / `从此消息创建新会话` / `撤销`) + tooltip.
        rt.update(|s, _| {
            configure_wave7_user_menu_tooltip_scene(s);
        });
        rt.frame(0.1);
        assert!(
            rt.find("user-message-menu-popover").is_some(),
            "user bubble chevron menu popover must open cleanly"
        );
        assert!(rt.find("user-menu-copy").is_some());
        assert!(rt.find("user-menu-fork").is_some());
        assert!(rt.find("user-menu-undo").is_some());

        // Click `复制消息` -> closes popover and sets copied feedback.
        tap(&mut rt, "user-menu-copy");
        assert!(
            rt.state.user_message_menu.is_none(),
            "clicking 复制消息 must dismiss popover"
        );
        assert!(
            rt.state.copied_feedback_key.is_some(),
            "clicking 复制消息 must mark copy feedback"
        );

        // Re-open menu and click `从此消息创建新会话` -> opens NewThread pre-filled with prompt.
        rt.update(|s, _| {
            configure_wave7_user_menu_tooltip_scene(s);
        });
        rt.frame(0.15);
        tap(&mut rt, "user-menu-fork");
        assert!(
            matches!(rt.state.home_view, HomeView::NewThread),
            "从此消息创建新会话 must navigate to HomeView::NewThread"
        );
        assert!(
            rt.state.composer.edit.text.contains("帮我分析一下当前项目"),
            "从此消息创建新会话 must pre-fill the composer with the user message"
        );

        // 4. `opencode-rune` Appearance defaults (13 / 14 / 13) + one-time legacy migration.
        let def = crate::ui::theme::AppearanceConfig::default();
        assert_eq!(def.ui_font_size, 13);
        assert_eq!(def.content_font_size, 14);
        assert_eq!(def.code_font_size, 13);
        assert_eq!(
            def.defaults_version,
            crate::ui::theme::APPEARANCE_DEFAULTS_VERSION
        );

        let legacy_prefs: crate::host_bridge::DesktopUiPrefs = serde_json::from_str(
            r#"{
                "themeMode": "System",
                "appearance": {
                    "uiFontSize": 13,
                    "contentFontSize": 13,
                    "codeFontSize": 12
                }
            }"#,
        )
        .expect("legacy UI prefs JSON");
        let mut s_legacy = DesktopState::default();
        s_legacy.apply_ui_prefs(legacy_prefs);
        assert_eq!(s_legacy.appearance.ui_font_size, 13);
        assert_eq!(
            s_legacy.appearance.content_font_size, 14,
            "untouched legacy 13/13/12 prefs must auto-migrate content font size to 14"
        );
        assert_eq!(
            s_legacy.appearance.code_font_size, 13,
            "untouched legacy 13/13/12 prefs must auto-migrate code font size to 13"
        );
        assert_eq!(
            s_legacy.appearance.defaults_version,
            crate::ui::theme::APPEARANCE_DEFAULTS_VERSION
        );

        let custom_prefs: crate::host_bridge::DesktopUiPrefs = serde_json::from_str(
            r#"{
                "themeMode": "Dark",
                "appearance": {
                    "uiFontSize": 15,
                    "contentFontSize": 16,
                    "codeFontSize": 14
                }
            }"#,
        )
        .expect("custom UI prefs JSON");
        let mut s_custom = DesktopState::default();
        s_custom.apply_ui_prefs(custom_prefs);
        assert_eq!(
            (
                s_custom.appearance.ui_font_size,
                s_custom.appearance.content_font_size,
                s_custom.appearance.code_font_size,
            ),
            (15, 16, 14),
            "explicit user-customized font sizes must NOT be overwritten during migration"
        );
    }

    #[test]
    fn m2_wave8_marquee_preview_roll_and_no_model_caption() {
        use pigcode_protocol::{
            DeltaKind, HostEvent, HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId,
            ThreadStatus,
        };
        use serde_json::json;

        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);

        // 1. Verify zero model caption below user bubbles on showcase threads.
        rt.frame(0.0);
        assert!(
            rt.find("model-caption").is_none() && rt.find("meta-room").is_none(),
            "showcase thread must NOT render any model caption below user bubbles"
        );

        // 2. Live streaming turn with active SummaryGroup: start with completed Read + short
        //    streaming Reasoning, then stream more tokens to verify real horizontal leftward
        //    marquee translation across frames.
        let scope = "th_wave8_motion";
        let tid = ThreadId(scope.into());
        let rid = RunId("run_w8_test".into());
        let host_id_str = rt.state.selected_host_id.clone();
        let host = HostId(host_id_str.clone());
        let turn_key = "run:run_w8_test";
        let group_key = "group-tool-w8-read-0";
        let marquee_viewport_key = format!("summary-in-{turn_key}-{group_key}-marquee-viewport");
        let marquee_track_key = format!("summary-in-{turn_key}-{group_key}-marquee-track");

        rt.update(|s, _| {
            s.live_mode = true;
            s.workbench.open = false;
            s.workbench.diff_file_count = 0;
            s.terminal_drawer_open = false;
            s.approval_decision = crate::state::ApprovalDecision::AllowedOnce;
            s.appearance.reduce_motion = crate::ui::theme::MotionPref::Off;
            s.transcript_stick_bottom = false;
            s.transcript_block_expanded.clear();
            let events = [
                (
                    1,
                    ThreadEventPayload::MessageUser {
                        text: "帮我分析一下当前项目".into(),
                        attachments: Vec::new(),

                        skill_refs: Vec::new(),
                    },
                ),
                (
                    2,
                    ThreadEventPayload::RunStarted {
                        agent_id: Some("claude".into()),
                        instance_id: Some("claude".into()),
                        model_id: Some("claude-sonnet-4-5".into()),
                    },
                ),
                (
                    3,
                    ThreadEventPayload::ToolStarted {
                        tool_id: "w8-read-0".into(),
                        tool_name: "Read".into(),
                        summary: Some("README.md".into()),
                        input: Some(json!({ "file_path": "README.md" })),
                        parent_tool_use_id: None,
                    },
                ),
                (
                    4,
                    ThreadEventPayload::ToolCompleted {
                        tool_id: "w8-read-0".into(),
                        tool_name: "Read".into(),
                        is_error: false,
                        output: Some("# Demo".into()),
                        parent_tool_use_id: None,
                    },
                ),
            ];
            for (seq, payload) in events {
                s.store.apply_event_for_host(
                    &host,
                    HostEvent::ThreadEvent {
                        event: ThreadEvent {
                            seq,
                            thread_id: tid.clone(),
                            run_id: Some(rid.clone()),
                            created_at: "2026-12-01T10:00:00Z".into(),
                            payload,
                        },
                    },
                );
            }
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadDelta {
                    thread_id: tid.clone(),
                    run_id: rid.clone(),
                    revision: 1,
                    kind: DeltaKind::Reasoning,
                    delta: "Let me look at the project".into(),
                    tool_id: None,
                },
            );
            s.threads.insert(
                0,
                crate::state::ThreadDisplay {
                    id: scope.into(),
                    project_id: "proj_pigcode".into(),
                    host_id: host_id_str.clone(),
                    title: "流式动效测试".into(),
                    subtitle: "帮我分析一下当前项目".into(),
                    time_label: "刚刚".into(),
                    agent_id: "claude".into(),
                    instance_id: Some("claude".into()),
                    agent_name: "Claude Code".into(),
                    worktree_id: None,
                    worktree_branch: Some("main".into()),
                    status: ThreadStatus::Running,
                    pinned: false,
                    archived: false,
                    unread: false,
                    updated_rank: 0,
                },
            );
            s.open_thread(scope);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        assert!(
            rt.find("model-caption").is_none() && rt.find("meta-room").is_none(),
            "live thread must NOT render any model caption below user bubbles"
        );
        let vp_x = rt
            .presented(&marquee_viewport_key)
            .expect("marquee viewport must mount")
            .0[0];
        let x_short = rt
            .presented(&marquee_track_key)
            .expect("marquee track must mount")
            .0[0];
        assert!(
            (x_short - vp_x).abs() < 2.0,
            "short streaming reasoning line must sit flush at viewport left (track={x_short}, vp={vp_x})"
        );

        // Stream a long reasoning continuation (simulating live daemon tokens via poll):
        rt.update(|s, _| {
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadDelta {
                    thread_id: tid.clone(),
                    run_id: rid.clone(),
                    revision: 2,
                    kind: DeltaKind::Reasoning,
                    delta: " structure and check what demo5/demo6/demo7 etc contain briefly to characterize the workspace so we give a genuinely useful analysis rather than just saying it is empty.".into(),
                    tool_id: None,
                },
            );
        });
        let anim_m1 = rt.frame(1.0 / 60.0);
        let x_f1 = rt
            .presented(&marquee_track_key)
            .expect("marquee track frame 1")
            .0[0];
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        let x_mid = rt
            .presented(&marquee_track_key)
            .expect("marquee track mid-glide")
            .0[0];
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        let x_end = rt
            .presented(&marquee_track_key)
            .expect("marquee track settled")
            .0[0];
        eprintln!(
            "WAVE8 MARQUEE HORIZONTAL GLIDE: vp_x={vp_x:.1} short={x_short:.1} -> f1={x_f1:.1} -> mid={x_mid:.1} -> end={x_end:.1}"
        );
        assert!(
            anim_m1,
            "streaming marquee must animate leftward when new tokens overflow the viewport"
        );
        assert!(
            x_mid < x_short - 5.0 && x_end < x_mid - 10.0 && x_end < vp_x - 40.0,
            "marquee text must progressively glide leftward across frames (short={x_short} -> mid={x_mid} -> end={x_end}, vp={vp_x})"
        );

        // Under `reduce_motion = On`, streaming more text must snap immediately with zero glide.
        rt.update(|s, _| {
            s.appearance.reduce_motion = crate::ui::theme::MotionPref::On;
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadDelta {
                    thread_id: tid.clone(),
                    run_id: rid.clone(),
                    revision: 3,
                    kind: DeltaKind::Reasoning,
                    delta: " Adding even more trailing reasoning text while reduced motion is enabled to verify immediate snap.".into(),
                    tool_id: None,
                },
            );
        });
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let x_rm_settled = rt
            .presented(&marquee_track_key)
            .expect("marquee track reduced-motion settled")
            .0[0];
        let _ = rt.frame(1.0 / 60.0);
        let x_rm_next = rt
            .presented(&marquee_track_key)
            .expect("marquee track reduced-motion next")
            .0[0];
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let x_rm_later = rt
            .presented(&marquee_track_key)
            .expect("marquee track reduced-motion later")
            .0[0];
        assert!(
            x_rm_settled < x_end - 20.0
                && (x_rm_next - x_rm_settled).abs() < 0.01
                && (x_rm_later - x_rm_settled).abs() < 0.01,
            "reduce_motion = On must snap marquee immediately without gliding (end={x_end} -> rm={x_rm_settled} -> next={x_rm_next} -> later={x_rm_later})"
        );

        // 3. Active tail SummaryGroup preview type-switch vertical roll (`Reasoning` -> `Tool` -> `Reasoning`).
        rt.update(|s, _| {
            s.appearance.reduce_motion = crate::ui::theme::MotionPref::Off;
        });
        rt.frame(1.0 / 60.0);
        let (in_rest_rect, in_rest_op) = rt
            .presented("preview-in")
            .expect("preview-in must be presented");
        let rest_y = in_rest_rect[1];
        assert!(in_rest_op > 0.99);

        // Switch from streaming Reasoning -> Command Tool (`Peek at sibling demo directories`)!
        rt.update(|s, _| {
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 5,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: "2026-12-01T10:00:05Z".into(),
                        payload: ThreadEventPayload::Reasoning {
                            text: "Let me look at the project...".into(),
                            parent_tool_use_id: None,
                        },
                    },
                },
            );
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 6,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: "2026-12-01T10:00:06Z".into(),
                        payload: ThreadEventPayload::ToolStarted {
                            tool_id: "w8-cmd-peek".into(),
                            tool_name: "Bash".into(),
                            summary: Some("Peek at sibling demo directories".into()),
                            input: Some(json!({ "command": "ls ../demo5 ../demo6" })),
                            parent_tool_use_id: None,
                        },
                    },
                },
            );
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 7,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: "2026-12-01T10:00:07Z".into(),
                        payload: ThreadEventPayload::ToolCompleted {
                            tool_id: "w8-cmd-peek".into(),
                            tool_name: "Bash".into(),
                            is_error: false,
                            output: Some("demo5\ndemo6".into()),
                            parent_tool_use_id: None,
                        },
                    },
                },
            );
        });
        let anim_r1 = rt.frame(1.0 / 60.0);
        let (in_f1_rect, in_f1_op) = rt
            .presented("preview-in")
            .expect("preview-in frame 1 of Reasoning -> Command roll");
        let (out_f1_rect, out_f1_op) = rt
            .presented("preview-out")
            .expect("preview-out frame 1 of Reasoning -> Command roll");
        for _ in 0..45 {
            rt.frame(1.0 / 60.0);
        }
        let (in_settled_rect, in_settled_op) = rt
            .presented("preview-in")
            .expect("preview-in settled after Reasoning -> Command");
        let (_, out_settled_op) = rt
            .presented("preview-out")
            .expect("preview-out settled after Reasoning -> Command");
        eprintln!(
            "WAVE8 ROLL (Reasoning->Command): rest_y={rest_y:.1} in_f1=(y={:.1}, op={:.2}) out_f1=(y={:.1}, op={:.2}) settled=(in_y={:.1}, in_op={:.2}, out_op={:.2})",
            in_f1_rect[1],
            in_f1_op,
            out_f1_rect[1],
            out_f1_op,
            in_settled_rect[1],
            in_settled_op,
            out_settled_op,
        );
        assert!(anim_r1, "Reasoning -> Command preview switch must animate");
        assert!(
            in_f1_rect[1] > rest_y + 4.0 && in_f1_op < 0.95,
            "incoming command preview must roll upward from below (rest_y={rest_y}, f1_y={}, op={in_f1_op})",
            in_f1_rect[1]
        );
        assert!(
            out_f1_rect[1] < rest_y - 0.5 && out_f1_op > 0.05 && out_f1_op < 0.99,
            "outgoing reasoning preview must roll upward and fade out (rest_y={rest_y}, out_y={}, op={out_f1_op})",
            out_f1_rect[1]
        );
        assert!(
            (in_settled_rect[1] - rest_y).abs() < 0.5
                && in_settled_op > 0.99
                && out_settled_op < 0.02,
            "roll transition must settle cleanly"
        );

        // Switch BACK from Command -> Reasoning (`So I shouldn't over-ask...`)!
        rt.update(|s, _| {
            s.store.apply_event_for_host(
                &host,
                HostEvent::ThreadDelta {
                    thread_id: tid.clone(),
                    run_id: rid.clone(),
                    revision: 4,
                    kind: DeltaKind::Reasoning,
                    delta: "So I shouldn't over-ask. Let me give a clear analysis.".into(),
                    tool_id: None,
                },
            );
        });
        let anim_r2 = rt.frame(1.0 / 60.0);
        let (in_b1_rect, in_b1_op) = rt
            .presented("preview-in")
            .expect("preview-in frame 1 of Command -> Reasoning roll");
        let (out_b1_rect, out_b1_op) = rt
            .presented("preview-out")
            .expect("preview-out frame 1 of Command -> Reasoning roll");
        eprintln!(
            "WAVE8 ROLL (Command->Reasoning): rest_y={rest_y:.1} in_f1=(y={:.1}, op={:.2}) out_f1=(y={:.1}, op={:.2})",
            in_b1_rect[1], in_b1_op, out_b1_rect[1], out_b1_op,
        );
        assert!(anim_r2, "Command -> Reasoning preview switch must animate");
        assert!(
            in_b1_rect[1] > rest_y + 4.0 && in_b1_op < 0.95,
            "incoming reasoning preview must roll upward from below on Command -> Reasoning switch"
        );
        assert!(
            out_b1_rect[1] < rest_y - 0.5 && out_b1_op > 0.05 && out_b1_op < 0.99,
            "outgoing command preview must roll upward and fade out on Command -> Reasoning switch"
        );
    }

    #[test]
    fn m2_wave9_bundled_fonts_widened_marquee_and_opencode_markdown_parity() {
        use crate::ui::theme::{
            AccentPreset, AppearanceConfig, BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES,
            BUNDLED_FONTS, CodeFontChoice, CodeSyntaxPalette, PigcodeTheme, UiFontChoice, hex_rgb,
        };
        use rune::{Family, TextStyle};
        use rune_kit::syntax::Syntax;

        // 1. Bundled OFL fonts (`InterVariable` + `OpenMono` Regular/Bold/Italic) load cleanly and
        //    shape bilingual Latin + digits + Chinese text across variable weights `440/530/670`
        //    while preserving explicit Settings font overrides.
        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        assert_eq!(BUNDLED_FONTS.len(), 4);
        assert!(BUNDLED_FONTS.iter().all(|bytes| bytes.len() > 100_000));
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);
        for (label, style, sample) in [
            (
                "InterVariable w440",
                TextStyle::new(14.0, 440.0).family(Family::Sans).lh(22.4),
                "InterVariable 440 中文排版测试 123",
            ),
            (
                "InterVariable w670",
                TextStyle::new(14.0, 670.0).family(Family::Sans).lh(22.4),
                "Bold 670 粗体标题 456",
            ),
            (
                "OpenMono inline w530",
                TextStyle::new(14.0, 530.0).family(Family::Mono).lh(22.0),
                "transcript_markdown_style(696.0) 中文",
            ),
            (
                "OpenMono bold w700",
                TextStyle::new(13.0, 700.0).family(Family::Mono).lh(20.0),
                "pub fn main() -> usize",
            ),
            (
                "Explicit PingFang override",
                TextStyle::new(14.0, 440.0)
                    .family(UiFontChoice::PingFang.family())
                    .lh(22.0),
                "苹方显式字体覆盖测试",
            ),
            (
                "Explicit JetBrains Mono override",
                TextStyle::new(13.0, 440.0)
                    .family(CodeFontChoice::JetBrainsMono.family())
                    .lh(20.0),
                "let ok = true;",
            ),
            (
                "Explicit SF Mono override",
                TextStyle::new(13.0, 440.0)
                    .family(CodeFontChoice::SfMono.family())
                    .lh(20.0),
                "cargo test -p pigcode-desktop",
            ),
        ] {
            let (w, h) = rune::text::measure(sample, &[], style, None);
            assert!(
                w > 40.0 && h >= style.size,
                "{label} failed to shape cleanly: ({w}, {h})"
            );
        }
        assert_eq!(UiFontChoice::System.family(), Family::Sans);
        assert_eq!(CodeFontChoice::System.family(), Family::Mono);
        assert_eq!(CodeFontChoice::System.slot_family(), "OpenMono");
        assert_eq!(
            CodeFontChoice::JetBrainsMono.slot_family(),
            "JetBrains Mono, OpenMono"
        );
        assert_eq!(
            CodeFontChoice::SfMono.slot_family(),
            "ui-monospace, OpenMono"
        );

        // 2. Exact 1:1 `opencode-rune` 13-token syntax palette & calm unhighlighted code ink in
        //    both Light and Dark modes (plus bold Markdown syntax headings).
        let light_theme = PigcodeTheme::build_with_appearance(
            false,
            AccentPreset::Graphite,
            &AppearanceConfig::default(),
        );
        let dark_theme = PigcodeTheme::build_with_appearance(
            true,
            AccentPreset::Graphite,
            &AppearanceConfig::default(),
        );
        assert_eq!(light_theme.code_syntax, CodeSyntaxPalette::opencode(false));
        assert_eq!(dark_theme.code_syntax, CodeSyntaxPalette::opencode(true));

        let light_syn = light_theme.syntax_theme();
        assert_eq!(light_syn.color(Syntax::Comment), hex_rgb(0x5C, 0x5C, 0x5C));
        assert_eq!(light_syn.color(Syntax::String), hex_rgb(0x19, 0x8B, 0x43));
        assert_eq!(light_syn.color(Syntax::Keyword), hex_rgb(0xC8, 0x3D, 0x8B));
        assert_eq!(light_syn.color(Syntax::Function), hex_rgb(0xC8, 0x3D, 0x8B));
        assert_eq!(
            light_syn.color(Syntax::Attribute),
            hex_rgb(0xD1, 0x64, 0x27)
        );
        assert_eq!(light_syn.color(Syntax::Type), hex_rgb(0x52, 0x30, 0xC2));
        assert_eq!(light_syn.color(Syntax::Number), hex_rgb(0x00, 0x7B, 0x80));
        assert_eq!(
            light_syn.color(Syntax::Punctuation),
            hex_rgb(0x6F, 0x6F, 0x6F)
        );
        assert_eq!(light_syn.color(Syntax::Variable), hex_rgb(0x17, 0x17, 0x17));
        assert_eq!(light_syn.color(Syntax::Property), hex_rgb(0x17, 0x17, 0x17));
        assert_eq!(
            light_syn.color(Syntax::Parameter),
            hex_rgb(0x6F, 0x6F, 0x6F)
        );
        assert_eq!(light_syn.color(Syntax::Link), hex_rgb(0x8C, 0x18, 0x96));
        assert_eq!(light_syn.color(Syntax::Operator), hex_rgb(0x6F, 0x6F, 0x6F));
        assert_eq!(light_syn.color(Syntax::Regex), hex_rgb(0x6F, 0x6F, 0x6F));
        assert_eq!(light_syn.color(Syntax::Inserted), hex_rgb(0x19, 0x8B, 0x43));
        assert_eq!(light_syn.color(Syntax::Deleted), hex_rgb(0xB8, 0x2D, 0x35));
        assert_eq!(light_syn.weight(Syntax::Heading), Some(700.0));

        let dark_syn = dark_theme.syntax_theme();
        assert_eq!(dark_syn.color(Syntax::Comment), hex_rgb(0xAE, 0xAE, 0xAE));
        assert_eq!(dark_syn.color(Syntax::String), hex_rgb(0x96, 0xE3, 0xA6));
        assert_eq!(dark_syn.color(Syntax::Keyword), hex_rgb(0xF7, 0x99, 0xC6));
        assert_eq!(dark_syn.color(Syntax::Function), hex_rgb(0xF7, 0x99, 0xC6));
        assert_eq!(dark_syn.color(Syntax::Attribute), hex_rgb(0xFF, 0xC1, 0xA4));
        assert_eq!(dark_syn.color(Syntax::Type), hex_rgb(0x9E, 0x99, 0xF7));
        assert_eq!(dark_syn.color(Syntax::Number), hex_rgb(0x93, 0xE9, 0xF6));
        assert_eq!(
            dark_syn.color(Syntax::Punctuation),
            hex_rgb(0x70, 0x70, 0x70)
        );
        assert_eq!(dark_syn.color(Syntax::Variable), hex_rgb(0xED, 0xED, 0xED));
        assert_eq!(dark_syn.color(Syntax::Property), hex_rgb(0xED, 0xED, 0xED));
        assert_eq!(dark_syn.color(Syntax::Parameter), hex_rgb(0xA0, 0xA0, 0xA0));
        assert_eq!(dark_syn.color(Syntax::Link), hex_rgb(0xFA, 0xCF, 0xFE));
        assert_eq!(dark_syn.color(Syntax::Operator), hex_rgb(0x70, 0x70, 0x70));
        assert_eq!(dark_syn.color(Syntax::Regex), hex_rgb(0xA0, 0xA0, 0xA0));
        assert_eq!(dark_syn.color(Syntax::Inserted), hex_rgb(0x6B, 0xD5, 0x86));
        assert_eq!(dark_syn.color(Syntax::Deleted), hex_rgb(0xF1, 0x74, 0x71));
        assert_eq!(dark_syn.weight(Syntax::Heading), Some(700.0));

        // 3. Widened streaming reasoning marquee fills full remaining row width cleanly in BOTH
        //    centered (696px) and full-width modes (no 512px artificial cap) with zero right clip.
        let mut s = DesktopState::default();
        scene_wave9_marquee_light(&mut s);
        let centered_budget = crate::ui::transcript::marquee_max_width(&s);
        assert!(
            centered_budget > 580.0 && centered_budget <= 620.0,
            "centered 696px marquee budget must exceed old 512px cap (got {centered_budget})"
        );

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(s, view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        let vp_key = "summary-in-run:run_w8_stream-group-tool-w8-cmd-1-marquee-viewport";
        let track_key = "summary-in-run:run_w8_stream-group-tool-w8-cmd-1-marquee-track";
        let verb_key = "summary-in-run:run_w8_stream-group-tool-w8-cmd-1-verb";
        let (verb_rect, _) = rt
            .presented(verb_key)
            .expect("shimmering verb label must mount");
        assert!(
            verb_rect[2] >= 28.0,
            "streaming verb '正在思考' must never collapse or ellipsize beside widened marquee (got {:.1}px)",
            verb_rect[2]
        );
        let (vp_centered, _) = rt
            .presented(vp_key)
            .expect("centered wave9 marquee viewport must mount");
        let (track_centered, _) = rt
            .presented(track_key)
            .expect("centered wave9 marquee track must mount");
        let vp_right_centered = vp_centered[0] + vp_centered[2];
        let track_right_centered = track_centered[0] + track_centered[2];
        assert!(
            vp_centered[2] > 560.0,
            "centered marquee viewport must widen past old 512px cap (got {:.1}px)",
            vp_centered[2]
        );
        assert!(
            (track_right_centered - vp_right_centered).abs() < 2.0,
            "marquee tail must align flush to viewport right without clipping (track_r={track_right_centered:.1}, vp_r={vp_right_centered:.1})"
        );

        // Toggle `full_width_page = true` and stream a longer continuation (>1100px) so the
        // marquee expands well past 512px / 696px right up to the full-width trailing chevron!
        rt.update(|st, _| {
            st.appearance.full_width_page = true;
            st.store.apply_event_for_host(
                &pigcode_protocol::HostId(st.selected_host_id.clone()),
                pigcode_protocol::HostEvent::ThreadDelta {
                    thread_id: pigcode_protocol::ThreadId("th_wave8_marquee".into()),
                    run_id: pigcode_protocol::RunId("run_w8_stream".into()),
                    revision: 2,
                    kind: pigcode_protocol::DeltaKind::Reasoning,
                    delta: " Checking Cargo.toml, workspace crates, mobile app layout, and release scripts so the final summary covers every active package cleanly.".into(),
                    tool_id: None,
                },
            );
        });
        rt.frame(1.0 / 60.0);
        for _ in 0..35 {
            rt.frame(1.0 / 60.0);
        }
        let full_budget = crate::ui::transcript::marquee_max_width(&rt.state);
        assert!(
            full_budget > 850.0,
            "full-width marquee budget must remove the 512px hard ceiling (got {full_budget})"
        );
        let (verb_full, _) = rt
            .presented(verb_key)
            .expect("shimmering verb label must remain mounted in full-width mode");
        assert!(
            (verb_full[2] - verb_rect[2]).abs() < 1.0,
            "streaming verb width must stay invariant across centered ({:.1}px) and full-width ({:.1}px) marquee",
            verb_rect[2],
            verb_full[2]
        );
        let (vp_full, _) = rt
            .presented(vp_key)
            .expect("full-width wave9 marquee viewport must mount");
        let (track_full, _) = rt
            .presented(track_key)
            .expect("full-width wave9 marquee track must mount");
        assert!(
            vp_full[2] > 850.0 && vp_full[2] > vp_centered[2] + 250.0,
            "full-width marquee viewport ({:.1}) must expand well beyond centered ({:.1}) with zero 512px cap",
            vp_full[2],
            vp_centered[2]
        );
        assert!(
            ((track_full[0] + track_full[2]) - (vp_full[0] + vp_full[2])).abs() < 2.0,
            "full-width marquee tail must align flush to viewport right without clipping"
        );

        // 4. Rich Wave 9 Markdown showcase renders cleanly in both Light & Dark themes with
        //    bundled fonts and wrapped table inside the transcript column.
        for dark in [false, true] {
            let mut md_state = DesktopState::default();
            if dark {
                scene_wave9_markdown_dark(&mut md_state);
            } else {
                scene_wave9_markdown_light(&mut md_state);
            }
            let mut md_rt = Runtime::new(md_state, view, (1360.0, 860.0), Env::new(dark, 2.0));
            md_rt.frame(0.0);
            md_rt.frame(1.0 / 60.0);
            let (col_rect, _) = md_rt
                .presented("thread-transcript-column")
                .expect("thread-transcript-column must render");
            assert!(
                col_rect[2] <= crate::ui::transcript::TRANSCRIPT_MAX_W + 2.0,
                "markdown showcase column must stay within centered reading width (got {:.1})",
                col_rect[2]
            );
            assert!(
                md_rt
                    .presented("code-header-turn-answer-run:run_w9_md:0")
                    .is_some()
                    && md_rt
                        .find("code-copy-turn-answer-run:run_w9_md:0")
                        .is_some(),
                "syntax-highlighted fenced Rust code header and copy button must render (dark={dark})"
            );
        }

        // 5. Verifier #46 regressions:
        //    (a) Short incremental streaming tokens (< max_viewport_w) must stay pinned at x = 0
        //        on EVERY frame with zero leftward bounce or spurious fade;
        //    (b) Standalone streaming `TurnWorkItem::Reasoning` (`render_reasoning_block`) must
        //        shrink cleanly within `thread-transcript-column` bounds with flush right tail.
        let mut sa = DesktopState::default();
        scene_active_thread_light(&mut sa);
        let sa_scope = "th_wave9_standalone";
        let sa_tid = pigcode_protocol::ThreadId(sa_scope.into());
        let sa_rid = pigcode_protocol::RunId("run_w9_standalone".into());
        let sa_host = pigcode_protocol::HostId(sa.selected_host_id.clone());
        sa.store.apply_event_for_host(
            &sa_host,
            pigcode_protocol::HostEvent::ThreadEvent {
                event: pigcode_protocol::ThreadEvent {
                    seq: 1,
                    thread_id: sa_tid.clone(),
                    run_id: Some(sa_rid.clone()),
                    created_at: "2026-12-02T09:10:00Z".into(),
                    payload: pigcode_protocol::ThreadEventPayload::MessageUser {
                        text: "检查独立思考流式行".into(),
                        attachments: Vec::new(),

                        skill_refs: Vec::new(),
                    },
                },
            },
        );
        sa.store.apply_event_for_host(
            &sa_host,
            pigcode_protocol::HostEvent::ThreadEvent {
                event: pigcode_protocol::ThreadEvent {
                    seq: 2,
                    thread_id: sa_tid.clone(),
                    run_id: Some(sa_rid.clone()),
                    created_at: "2026-12-02T09:10:00Z".into(),
                    payload: pigcode_protocol::ThreadEventPayload::RunStarted {
                        agent_id: Some("claude".into()),
                        instance_id: Some("claude".into()),
                        model_id: Some("claude-sonnet-4-5".into()),
                    },
                },
            },
        );
        sa.store.apply_event_for_host(
            &sa_host,
            pigcode_protocol::HostEvent::ThreadDelta {
                thread_id: sa_tid.clone(),
                run_id: sa_rid.clone(),
                revision: 1,
                kind: pigcode_protocol::DeltaKind::Reasoning,
                delta: "Let".into(),
                tool_id: None,
            },
        );
        sa.live_mode = true;
        sa.threads.insert(
            0,
            crate::state::ThreadDisplay {
                id: sa_scope.into(),
                project_id: "proj_pigcode".into(),
                host_id: sa.selected_host_id.clone(),
                title: "检查独立思考流式行".into(),
                subtitle: "检查独立思考流式行".into(),
                time_label: "刚刚".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                agent_name: "Claude Code".into(),
                worktree_id: None,
                worktree_branch: Some("main".into()),
                status: pigcode_protocol::ThreadStatus::Running,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 0,
            },
        );
        sa.home_view = HomeView::Thread(sa_scope.into());
        sa.workbench.open = false;
        sa.terminal_drawer_open = false;
        sa.transcript_stick_bottom = false;

        let mut sa_rt = Runtime::new(sa, view, (1360.0, 860.0), Env::new(false, 2.0));
        sa_rt.frame(0.0);
        sa_rt.frame(1.0 / 60.0);

        let sa_item_key = "stream-reasoning-run:run_w9_standalone";
        let sa_block_key = crate::ui::transcript::reasoning_block_key(
            sa_scope,
            "run:run_w9_standalone",
            sa_item_key,
        );
        let sa_toggle_key = format!("reasoning-toggle-run:run_w9_standalone-{sa_item_key}");
        let sa_vp_key = format!("reasoning-marquee-{sa_block_key}-viewport");
        let sa_track_key = format!("reasoning-marquee-{sa_block_key}-track");

        // (a) Short incremental tokens must never bounce leftward (< max_viewport_w).
        for (rev, chunk) in [
            (2u64, " me inspect Cargo.toml"),
            (3u64, " and verify workspace crates cleanly"),
        ] {
            sa_rt.update(|st, _| {
                st.store.apply_event_for_host(
                    &sa_host,
                    pigcode_protocol::HostEvent::ThreadDelta {
                        thread_id: sa_tid.clone(),
                        run_id: sa_rid.clone(),
                        revision: rev,
                        kind: pigcode_protocol::DeltaKind::Reasoning,
                        delta: chunk.into(),
                        tool_id: None,
                    },
                );
            });
            for frame_i in 0..8 {
                sa_rt.frame(1.0 / 60.0);
                let (vp_r, _) = sa_rt
                    .presented(&sa_vp_key)
                    .expect("standalone short marquee viewport");
                let (tr_r, _) = sa_rt
                    .presented(&sa_track_key)
                    .expect("standalone short marquee track");
                assert!(
                    (tr_r[0] - vp_r[0]).abs() < 0.5,
                    "short streaming token rev={rev} frame={frame_i} must stay pinned at x=0 with zero bounce (track_x={:.2}, vp_x={:.2}, vp_w={:.1})",
                    tr_r[0],
                    vp_r[0],
                    vp_r[2]
                );
            }
        }

        // (b) Overflowing standalone streaming reasoning stays inside `thread-transcript-column`
        //     with flush right tail alignment (verified at default 13px and larger 16px UI font).
        sa_rt.update(|st, _| {
            st.store.apply_event_for_host(
                &sa_host,
                pigcode_protocol::HostEvent::ThreadDelta {
                    thread_id: sa_tid.clone(),
                    run_id: sa_rid.clone(),
                    revision: 4,
                    kind: pigcode_protocol::DeltaKind::Reasoning,
                    delta: " before summarizing the full crate architecture, bundled OFL InterVariable & OpenMono weight tables, and streaming transcript motion guarantees across Light and Dark modes.".into(),
                    tool_id: None,
                },
            );
        });
        for ui_sz in [13u8, 16u8] {
            sa_rt.update(|st, _| st.appearance.ui_font_size = ui_sz);
            for _ in 0..35 {
                sa_rt.frame(1.0 / 60.0);
            }
            let (col_r, _) = sa_rt
                .presented("thread-transcript-column")
                .expect("standalone transcript column");
            let (tog_r, _) = sa_rt
                .presented(&sa_toggle_key)
                .expect("standalone reasoning toggle");
            let (vp_r, _) = sa_rt
                .presented(&sa_vp_key)
                .expect("standalone overflowing marquee viewport");
            let (tr_r, _) = sa_rt
                .presented(&sa_track_key)
                .expect("standalone overflowing marquee track");
            assert!(
                tog_r[0] + tog_r[2] <= col_r[0] + col_r[2] + 1.0,
                "standalone reasoning toggle must stay within transcript column at ui_sz={ui_sz} (toggle_r={:.1}, col_r={:.1}, toggle_w={:.1})",
                tog_r[0] + tog_r[2],
                col_r[0] + col_r[2],
                tog_r[2]
            );
            assert!(
                ((tr_r[0] + tr_r[2]) - (vp_r[0] + vp_r[2])).abs() < 2.0,
                "standalone overflowing marquee tail must align flush at ui_sz={ui_sz} (track_r={:.1}, vp_r={:.1})",
                tr_r[0] + tr_r[2],
                vp_r[0] + vp_r[2]
            );
        }
    }

    #[test]
    fn m2_wave10_surface_active_colors_default_collapse_and_thought_markdown() {
        use crate::ui::theme::{
            AccentPreset, AppearanceConfig, BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES,
            BUNDLED_FONTS, PigcodeTheme, hex_rgb,
        };

        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);

        // 1. Exact Light & Dark color token parity (`opencode-rune` + unified `surface_active`).
        let light = PigcodeTheme::build_with_appearance(
            false,
            AccentPreset::Graphite,
            &AppearanceConfig::default(),
        );
        let dark = PigcodeTheme::build_with_appearance(
            true,
            AccentPreset::Graphite,
            &AppearanceConfig::default(),
        );

        assert_eq!(light.cv_user_fill, hex_rgb(0xF2, 0xF2, 0xF2));
        assert_eq!(light.surface_active, light.cv_user_fill);
        assert_eq!(light.code_inset_bg, hex_rgb(0xFA, 0xFA, 0xFA));
        assert_eq!(light.cv_code_block_bg, hex_rgb(0xFC, 0xFC, 0xFC));
        assert_eq!(light.cv_inline_code, light.text_primary.alpha(0.08));
        assert_eq!(light.md_link, hex_rgb(0x3B, 0x5C, 0xF6));
        assert_eq!(light.md_link_hover, hex_rgb(0x0B, 0x34, 0xF4));
        assert_eq!(light.md_checkbox_checked, hex_rgb(0xD2, 0xD2, 0xD2));
        assert_eq!(light.md_checkbox_mark, hex_rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(light.md_checkbox_unchecked, hex_rgb(0xF9, 0xF9, 0xF9));
        assert_eq!(light.md_checkbox_border, hex_rgb(0xD1, 0xD1, 0xD1));

        assert_eq!(dark.cv_user_fill, hex_rgb(0x2A, 0x2A, 0x2A));
        assert_eq!(dark.surface_active, dark.cv_user_fill);
        assert_eq!(dark.code_inset_bg, hex_rgb(0x14, 0x14, 0x14));
        assert_eq!(dark.cv_code_block_bg, hex_rgb(0x14, 0x14, 0x14));
        assert_eq!(dark.cv_inline_code, dark.text_primary.alpha(0.08));
        assert_eq!(dark.md_link, hex_rgb(0xA2, 0xBC, 0xFF));
        assert_eq!(dark.md_link_hover, hex_rgb(0xC3, 0xD4, 0xFD));
        assert_eq!(dark.md_checkbox_checked, hex_rgb(0x75, 0x75, 0x75));
        assert_eq!(dark.md_checkbox_mark, hex_rgb(0x3B, 0x3B, 0x3B));
        assert_eq!(dark.md_checkbox_unchecked, hex_rgb(0x3B, 0x3B, 0x3B));
        assert_eq!(dark.md_checkbox_border, hex_rgb(0x62, 0x62, 0x62));

        let color_eq = |a: rune::Color, b: rune::Color| {
            (a.r - b.r).abs() < 1e-3
                && (a.g - b.g).abs() < 1e-3
                && (a.b - b.b).abs() < 1e-3
                && (a.a - b.a).abs() < 1e-3
        };

        // 2 & 3. Default-collapsed SummaryGroup items (reasoning + error shell + error tool),
        //        click-to-expand muted Markdown reasoning with inline code chips, AND unified
        //        opaque `surface_active` across all 4 active chrome pills/rows in Light & Dark!
        for (is_dark, expected_theme) in [(false, &light), (true, &dark)] {
            let mut s = DesktopState::default();
            if is_dark {
                scene_active_thread_dark(&mut s);
            } else {
                scene_active_thread_light(&mut s);
            }
            // Verify opaque `surface_active` with transparent window glass turned off.
            s.frosted_chrome = false;
            // Do NOT pre-expand inner items so we verify default-collapsed behavior first!
            configure_wave10_alignment_scene(&mut s, false);

            let mut rt = Runtime::new(s, view, (1360.0, 860.0), Env::new(is_dark, 2.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);

            // Verify all 4 active chrome pills/rows paint exact `surface_active` (`#F2F2F2`/`#2E2E2E`).
            let elements = rt.elements();
            for active_key in [
                "thread-row-th_wave10_align",
                "thread-tab-main",
                "wb-tab-tab:files",
                "bottom-term-tab-1",
            ] {
                let info = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(active_key))
                    .unwrap_or_else(|| {
                        panic!("expected active chrome element `{active_key}` (dark={is_dark})")
                    });
                assert!(
                    color_eq(info.fill, expected_theme.surface_active),
                    "`{active_key}` fill {:?} must equal opaque surface_active {:?} (dark={is_dark})",
                    info.fill,
                    expected_theme.surface_active
                );
            }

            // Inside expanded SummaryGroup, ALL collapsible items (reasoning + error shell +
            // error generic tool + ok shell) MUST default-collapse cleanly.
            let r1_toggle = "group-reasoning-toggle-run:run_w10_align-reasoning-3";
            let r1_body = "group-reasoning-run:run_w10_align-reasoning-3-body";
            let r2_toggle = "group-reasoning-toggle-run:run_w10_align-reasoning-6";
            let r2_body = "group-reasoning-run:run_w10_align-reasoning-6-body";
            assert!(rt.find(r1_toggle).is_some());
            assert!(rt.find(r2_toggle).is_some());
            assert!(
                rt.presented(r1_body).is_none() && rt.presented(r2_body).is_none(),
                "inline reasoning inside SummaryGroup must default-collapse (dark={is_dark})"
            );
            assert!(
                rt.presented("tool-inset-w10-shell-ok").is_none()
                    && rt.presented("tool-inset-w10-shell-err").is_none()
                    && rt.presented("tool-inset-w10-browser-err").is_none(),
                "all tool cards inside SummaryGroup (including errors) must default-collapse (dark={is_dark})"
            );

            // Click Reasoning #2 to expand muted Markdown reasoning (with inline code chips).
            let (rx, ry) = rt.find(r2_toggle).expect("r2_toggle clickable");
            rt.pointer_move(rx, ry);
            rt.pointer_down(rx, ry);
            rt.pointer_up(rx, ry);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.presented(r2_body).is_some(),
                "clicking collapsed reasoning row must expand muted Markdown reasoning body"
            );
            assert!(
                rt.presented(r1_body).is_none(),
                "expanding one reasoning block must not open sibling reasoning blocks"
            );
            // Verify muted Markdown rendered child text nodes in `cv_subtle` (not full `text_primary`).
            let elems_after = rt.elements();
            let thought_text = elems_after
                .iter()
                .find(|e| {
                    e.text.as_deref().is_some_and(|txt| {
                        txt.contains("surface_active") && txt.contains("cv_user_fill")
                    })
                })
                .expect("expanded thought Markdown must render reasoning prose & inline code");
            assert!(
                thought_text
                    .text_color
                    .is_some_and(|c| color_eq(c, expected_theme.cv_subtle)),
                "expanded thought Markdown text color {:?} must match muted cv_subtle {:?} (dark={is_dark})",
                thought_text.text_color,
                expected_theme.cv_subtle
            );

            // Clicking the failed Shell row expands its unified `#FAFAFA`/`#242424` r=8 card cleanly.
            let (sx, sy) = rt
                .find("live-tool-row-w10-shell-err")
                .expect("failed shell row clickable");
            rt.pointer_move(sx, sy);
            rt.pointer_down(sx, sy);
            rt.pointer_up(sx, sy);
            rt.frame(1.0 / 60.0);
            let shell_card = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("tool-inset-w10-shell-err"))
                .expect("clicking failed shell row must expand its inset card");
            assert!(
                color_eq(shell_card.fill, expected_theme.code_inset_bg),
                "expanded shell card fill {:?} must equal code_inset_bg {:?} (dark={is_dark})",
                shell_card.fill,
                expected_theme.code_inset_bg
            );
            assert!(
                (shell_card.radius - 8.0).abs() < 0.1,
                "expanded shell card radius must be 8.0 (got {})",
                shell_card.radius
            );
        }
    }

    #[test]
    fn m2_wave11_instant_sidebar_uniform_font_and_nested_thought_rail() {
        use crate::state::SidebarGrouping;
        use crate::ui::theme::{BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES, BUNDLED_FONTS};

        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);

        // 1. Sidebar compact & full thread rows keep IDENTICAL font size & weight between active
        //    and inactive (and unread) states, with instant 0ms hover swap (zero ghost overlap).
        let mut s = DesktopState::default();
        scene_wave11_polish_light(&mut s);
        if let Some(inactive) = s.threads.iter_mut().find(|t| t.id == "th_showcase") {
            inactive.unread = true;
        }
        let mut rt = Runtime::new(s, view, (1440.0, 920.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        for grouping in [SidebarGrouping::Project, SidebarGrouping::Updated] {
            rt.update(|st, tx| {
                tx.instant();
                st.sidebar_grouping = grouping;
            });
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);

            let elems = rt.elements();
            let active_title = elems
                .iter()
                .find(|e| e.key.as_deref() == Some("thread-title-th_wave10_align"))
                .expect("active thread title must render");
            let inactive_title = elems
                .iter()
                .find(|e| e.key.as_deref() == Some("thread-title-th_showcase"))
                .expect("inactive thread title must render");
            let a_ty = active_title
                .text_style
                .as_ref()
                .expect("active title style");
            let i_ty = inactive_title
                .text_style
                .as_ref()
                .expect("inactive title style");
            assert!(
                (a_ty.size - i_ty.size).abs() < 0.01 && (a_ty.weight - i_ty.weight).abs() < 0.01,
                "active & inactive sidebar thread titles must keep identical font size & weight in {grouping:?} (active={a_ty:?}, inactive={i_ty:?})"
            );

            // Hovering inactive thread row must swap timestamp -> hover actions INSTANTLY (0ms)
            // on the very first frame (zero cross-fade overlap).
            let (hx, hy) = rt
                .find("thread-row-th_showcase")
                .expect("inactive thread row hit");
            rt.pointer_move(hx, hy);
            rt.frame(1.0 / 60.0);
            let (_, actions_op) = rt
                .presented("thread-hover-actions-th_showcase")
                .expect("hover actions presented");
            let (_, time_op) = rt
                .presented("thread-time-th_showcase")
                .expect("time row presented");
            assert!(
                actions_op > 0.99 && time_op < 0.01,
                "sidebar hover timestamp <-> actions swap must be instant in {grouping:?} (actions_op={actions_op:.3}, time_op={time_op:.3})"
            );
            // Move pointer away and verify instant snap back.
            rt.pointer_move(800.0, 20.0);
            rt.frame(1.0 / 60.0);
            let (_, actions_off) = rt
                .presented("thread-hover-actions-th_showcase")
                .expect("hover actions off");
            let (_, time_on) = rt
                .presented("thread-time-th_showcase")
                .expect("time row restored");
            assert!(
                actions_off < 0.01 && time_on > 0.99,
                "sidebar hover exit must restore timestamp instantly in {grouping:?} (actions_off={actions_off:.3}, time_on={time_on:.3})"
            );
        }

        // 2. Expanded inline group reasoning has 13px (`ty_cv_ui`) header matching sibling tool
        //    rows, sits inside a 14px second-level nested rail that brightens on hover, and
        //    collapses cleanly when clicking the nested rail strip.
        rt.update(|st, tx| {
            tx.instant();
            st.sidebar_grouping = SidebarGrouping::Project;
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let root_key = "group-reasoning-run:run_w10_align-reasoning-6";
        let toggle_key = "group-reasoning-toggle-run:run_w10_align-reasoning-6";
        let body_key = "group-reasoning-run:run_w10_align-reasoning-6-body";
        let rail_key = "group-reasoning-run:run_w10_align-reasoning-6-rail";
        let rail_line_key = "group-reasoning-run:run_w10_align-reasoning-6-rail-line";

        let elems = rt.elements();
        let toggle_idx = elems
            .iter()
            .position(|e| e.key.as_deref() == Some(toggle_key))
            .expect("inline reasoning toggle");
        let header_text = elems
            .iter()
            .find(|e| e.parent == Some(toggle_idx) && e.text.as_deref() == Some("思考"))
            .expect("inline reasoning `思考` header text");
        let header_sz = header_text
            .text_style
            .as_ref()
            .expect("header text style")
            .size;
        assert!(
            (header_sz - 13.0).abs() < 0.1,
            "inline reasoning header must match 13px ty_cv_ui sibling tool rows (got {header_sz})"
        );

        let (root_rect, _) = rt.presented(root_key).expect("group reasoning root");
        let (body_rect, _) = rt.presented(body_key).expect("group reasoning body");
        let (rail_rect, _) = rt.presented(rail_key).expect("group reasoning nested rail");
        assert!(
            ((body_rect[0] - root_rect[0]) - 14.0).abs() < 0.6,
            "expanded inline group reasoning body must be indented 14px inside second-level nested rail (body_x={:.1}, root_x={:.1})",
            body_rect[0],
            root_rect[0]
        );
        assert!(
            (rail_rect[2] - 14.0).abs() < 0.5 && (rail_rect[0] - root_rect[0]).abs() < 0.5,
            "nested rail hit strip must sit at root left with 14px width (rail={rail_rect:?}, root={root_rect:?})"
        );

        // Rail line spans the expanded body height, rests at 0.5 opacity, and brightens
        // instantaneously to 1.0 on hover.
        let (line_rect, line_rest_op) = rt.presented(rail_line_key).expect("nested rail line rest");
        assert!(
            (line_rect[2] - 1.0).abs() < 0.2 && line_rect[3] > 20.0,
            "nested rail vertical line must be 1px wide and span the expanded thought height (rect={line_rect:?})"
        );
        assert!(
            (line_rest_op - 0.5).abs() < 0.05,
            "nested rail line must rest at 0.5 opacity (got {line_rest_op})"
        );
        let rail_cx = rail_rect[0] + rail_rect[2] * 0.5;
        let rail_cy = rail_rect[1] + rail_rect[3] * 0.5;
        rt.pointer_move(rail_cx, rail_cy);
        rt.frame(1.0 / 60.0);
        let (_, line_hover_op) = rt
            .presented(rail_line_key)
            .expect("nested rail line hovered");
        assert!(
            line_hover_op > 0.95,
            "nested rail line must brighten instantaneously to 1.0 on hover (got {line_hover_op})"
        );

        // Clicking the nested rail collapses the thought cleanly.
        rt.pointer_down(rail_cx, rail_cy);
        rt.pointer_up(rail_cx, rail_cy);
        rt.frame(0.0);
        assert!(
            !rt.state.is_transcript_block_expanded(
                "th_wave10_align:run:run_w10_align:reasoning:reasoning-6",
                false
            ),
            "clicking the second-level nested rail strip must toggle the thought collapsed"
        );
        rt.frame(0.35);
        assert!(
            rt.presented(body_key).is_none(),
            "collapsed thought body must finish unmounting after clicking the nested rail strip"
        );
    }

    #[test]
    fn m2_wave12_transcript_scroll_preserved_across_settle_and_refocus() {
        use crate::ui::theme::MotionPref;
        use std::sync::atomic::Ordering;

        let scroll_y = |rt: &Runtime<DesktopState>| -> f32 {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("thread-transcript-column"))
                .expect("transcript column must render")
                .scrolled[1]
        };

        let s = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            transcript_stick_bottom: true,
            ..Default::default()
        };
        let mut rt = Runtime::new(s, view, (1360.0, 860.0), Env::new(false, 2.0));
        let dt = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(dt);

        // 1. Initial mount opens pinned at bottom (`y > 100.0`).
        let bottom_y = scroll_y(&rt);
        assert!(
            bottom_y > 100.0,
            "initial mount with transcript_stick_bottom=true must open at bottom (got y={bottom_y:.1})"
        );
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "initial mount at bottom must track bottom-following as true"
        );

        // 2. Scroll to top -> verify offset < 1.0 and follow_bottom == false.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(dt);
        rt.frame(dt);
        let top_y = scroll_y(&rt);
        assert!(
            top_y < 1.0,
            "scroll_to_y(0.0) must move transcript to top (got y={top_y:.1})"
        );
        assert!(
            !rt.state.transcript_follow_bottom,
            "scrolling to top must clear transcript_follow_bottom via on_at_bottom_if"
        );
        assert!(
            !rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "scrolling to top must clear transcript_at_bottom_exact"
        );

        // 3. Simulate macOS app-switch / window occlusion + uncover (`settle_all()` + refocus).
        rt.window_focus(false);
        rt.frame(dt);
        rt.settle_all();
        rt.window_focus(true);
        rt.frame(dt);
        rt.frame(dt);
        let after_refocus_top = scroll_y(&rt);
        assert!(
            after_refocus_top < 1.0,
            "window uncover/settle_all must preserve top scroll position instead of snapping to bottom (got y={after_refocus_top:.1}, bottom={bottom_y:.1})"
        );

        // 4. Mid-scroll (`y = 120.0`) must also survive `settle_all()` + refocus within 1px.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 120.0));
        rt.frame(dt);
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - 120.0).abs() < 1.0,
            "scroll_to_y(120.0) must land near 120.0 (got {:.1})",
            scroll_y(&rt)
        );
        rt.window_focus(false);
        rt.frame(dt);
        rt.settle_all();
        rt.window_focus(true);
        rt.frame(dt);
        rt.frame(dt);
        let after_refocus_mid = scroll_y(&rt);
        assert!(
            (after_refocus_mid - 120.0).abs() < 1.0,
            "window uncover/settle_all must preserve mid-scroll position (expected 120.0, got {after_refocus_mid:.1})"
        );

        // 5. Clicking `transcript-jump-bottom-btn` returns cleanly to bottom and restores
        //    bottom-following so subsequent `settle_all()` stays pinned to bottom.
        let (jx, jy) = rt
            .find("transcript-jump-bottom-btn")
            .expect("jump-to-bottom pill must be hit-testable when scrolled up");
        rt.pointer_move(jx, jy);
        rt.pointer_down(jx, jy);
        rt.pointer_up(jx, jy);
        for _ in 0..60 {
            rt.frame(dt);
        }
        let jumped_y = scroll_y(&rt);
        assert!(
            (jumped_y - bottom_y).abs() < 1.5,
            "clicking jump-to-bottom must return to bottom (got {jumped_y:.1}, expected ~{bottom_y:.1})"
        );
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "jumping to bottom must restore transcript_follow_bottom and exact flag"
        );
        rt.settle_all();
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - bottom_y).abs() < 1.5,
            "settle_all while following bottom must stay cleanly at bottom (got {:.1})",
            scroll_y(&rt)
        );

        // 6. Immediate scroll-to-top followed directly by `settle_all()` BEFORE a separate
        //    `Action::AtBottom` frame drains must STILL keep the viewport at top because
        //    `on_scroll_offset` updates `transcript_at_bottom_exact` synchronously.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(dt);
        assert!(
            !rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "on_scroll_offset must clear transcript_at_bottom_exact on the very first scrolled frame"
        );
        rt.settle_all();
        rt.frame(dt);
        rt.frame(dt);
        let immediate_settle_y = scroll_y(&rt);
        assert!(
            immediate_settle_y < 1.0,
            "settle_all immediately after scrolling up must not snap back to bottom (got {immediate_settle_y:.1})"
        );

        // 7. Manual scroll back down to bottom re-engages `transcript_follow_bottom` and stays
        //    pinned across subsequent `settle_all()`.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", bottom_y));
        rt.frame(dt);
        rt.frame(dt);
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "scrolling manually back to bottom must re-engage transcript_follow_bottom"
        );
        rt.settle_all();
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - bottom_y).abs() < 1.5,
            "subsequent settle_all after returning to bottom must stay pinned (got {:.1})",
            scroll_y(&rt)
        );

        // 8. Submitting under `reduce_motion = On` while scrolled up resets follow-bottom flags
        //    and jumps cleanly to bottom.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(dt);
        rt.frame(dt);
        assert!(scroll_y(&rt) < 1.0);
        rt.update(|st, tx| {
            st.appearance.reduce_motion = MotionPref::On;
            st.composer
                .edit
                .replace_text("减弱动态效果下上滚发送回到底部");
            st.composer.sync_after_change();
            st.submit_composer_tx(tx);
        });
        rt.frame(dt);
        rt.frame(dt);
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "submitting while scrolled up under reduce_motion must re-enable follow-bottom"
        );
        assert!(
            scroll_y(&rt) >= bottom_y - 1.5,
            "submitting while scrolled up under reduce_motion must scroll to bottom (got {:.1}, prev bottom={bottom_y:.1})",
            scroll_y(&rt)
        );

        // 9. Slightly scrolled up (~30px, within 72px threshold so `transcript_at_bottom == true`
        //    but `transcript_at_bottom_exact == false`) with `reduce_motion = Off`, then submitting:
        //    must still snap & re-pin to the new bottom so subsequent replies keep auto-scrolling.
        let before_nudge_bottom = scroll_y(&rt);
        let nudged_target = (before_nudge_bottom - 30.0).max(10.0);
        rt.update(|st, tx| {
            st.appearance.reduce_motion = MotionPref::Off;
            tx.scroll_to_y("thread-transcript-scroll", nudged_target);
        });
        rt.frame(dt);
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - nudged_target).abs() < 1.5,
            "nudge scroll must land ~30px above bottom (got {:.1}, expected {nudged_target:.1})",
            scroll_y(&rt)
        );
        assert!(
            rt.state.transcript_at_bottom.load(Ordering::Relaxed)
                && !rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed)
                && !rt.state.transcript_follow_bottom,
            "30px above bottom must be within 72px pill threshold yet not at exact bottom"
        );
        rt.update(|st, tx| {
            st.composer
                .edit
                .replace_text("微调上滚30px后发送仍应吸附底部");
            st.composer.sync_after_change();
            st.submit_composer_tx(tx);
        });
        for _ in 0..35 {
            rt.frame(dt);
        }
        let after_nudge_submit_y = scroll_y(&rt);
        assert!(
            after_nudge_submit_y > before_nudge_bottom + 5.0,
            "submitting from 30px above bottom must pin to the new grown bottom (got {after_nudge_submit_y:.1}, prev bottom={before_nudge_bottom:.1})"
        );
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "submitting from 30px above bottom must re-engage transcript_follow_bottom and exact flag"
        );
        rt.settle_all();
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - after_nudge_submit_y).abs() < 1.5,
            "re-pinned bottom after nudged submit must stay pinned across settle_all (got {:.1})",
            scroll_y(&rt)
        );

        // 10. Switching from scrolled-up `th_showcase` (`y = 0`) to another scrollable thread
        //     (`th_approve`) via sidebar click (`open_thread_tx` + `tx.instant()`) must open the
        //     new thread pinned at bottom rather than stuck at the old thread's `y = 0` offset.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(dt);
        rt.frame(dt);
        assert!(scroll_y(&rt) < 1.0 && !rt.state.transcript_follow_bottom);
        let (sx, sy) = rt
            .find("thread-row-th_approve")
            .expect("sidebar thread-row-th_approve must be clickable");
        rt.pointer_move(sx, sy);
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(dt);
        rt.frame(dt);
        assert_eq!(rt.state.home_view, HomeView::Thread("th_approve".into()));
        let switched_y = scroll_y(&rt);
        assert!(
            switched_y >= after_nudge_submit_y - 1.5,
            "switching via sidebar from a scrolled-up thread must open the new thread pinned at bottom (got {switched_y:.1}, expected >= {:.1})",
            after_nudge_submit_y - 1.5
        );
        assert!(
            rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "sidebar thread switch must keep transcript_follow_bottom and exact flag true"
        );
        rt.settle_all();
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - switched_y).abs() < 1.5,
            "newly opened thread must stay pinned at bottom across settle_all"
        );

        // 11. Async `open_thread` without `&mut Tx` (e.g. startup restore in `poll_host_bridge`)
        //     sets `pending_scroll_transcript_bottom`, and `drain_pending_transcript_scroll`
        //     pins the newly opened thread to bottom cleanly.
        rt.update(|_, tx| tx.scroll_to_y("thread-transcript-scroll", 0.0));
        rt.frame(dt);
        rt.frame(dt);
        assert!(scroll_y(&rt) < 1.0);
        rt.update(|st, _| st.open_thread("th_showcase"));
        assert!(rt.state.pending_scroll_transcript_bottom);
        rt.update(|st, tx| {
            assert!(st.drain_pending_transcript_scroll(tx));
        });
        rt.frame(dt);
        rt.frame(dt);
        assert!(!rt.state.pending_scroll_transcript_bottom);
        assert!(
            scroll_y(&rt) >= after_nudge_submit_y - 1.5
                && rt.state.transcript_follow_bottom
                && rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "drained pending scroll from open_thread must pin transcript at bottom (got {:.1})",
            scroll_y(&rt)
        );
    }

    #[test]
    fn m2_wave13_turn_navigator_visibility_fisheye_bookmark_and_jump() {
        use std::sync::atomic::Ordering;

        let scroll_y = |rt: &Runtime<DesktopState>| -> f32 {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("thread-transcript-column"))
                .expect("transcript column")
                .scrolled[1]
        };

        let mut s = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            terminal_drawer_open: false,
            approval_decision: crate::state::ApprovalDecision::AllowedOnce,
            transcript_stick_bottom: true,
            ..Default::default()
        };
        s.workbench.open = false;
        s.composer.messages.push(crate::composer::SentMessage {
            kb_mentions: Vec::new(),
            id: 2,
            text: "第三个问题：检查导航预览".into(),
            pills: Vec::new(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
        });
        let mut rt = Runtime::new(s, view, (1440.0, 920.0), Env::new(false, 2.0));
        let dt = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(dt);

        // 1. Wide stage (`>= 864px`) shows 48px turn navigator rail.
        let (nav_rect, _) = rt
            .presented("turn-navigator")
            .expect("turn navigator must mount when >= 2 user turns and stage >= 640px");
        assert!(
            (nav_rect[2] - 48.0).abs() < 0.5,
            "turn navigator width must be 48px at stage >= 864px (got {:.1})",
            nav_rect[2]
        );

        // Narrow stage (`< 640px`, e.g. wide workbench open) hides turn navigator.
        rt.update(|st, tx| {
            tx.instant();
            st.workbench.open = true;
            st.workbench.width = 560.0;
        });
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(0.35);
        assert!(
            rt.state.transcript_stage_width < 640.0,
            "expected narrow stage < 640px (got {:.1})",
            rt.state.transcript_stage_width
        );
        assert!(
            rt.presented("turn-navigator").is_none(),
            "turn navigator must hide when transcript stage < 640px"
        );

        // Re-close workbench -> navigator reappears; hover item 0 -> fisheye staircase + preview card.
        rt.update(|st, tx| {
            tx.instant();
            st.workbench.open = false;
        });
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(0.35);
        let (ix, iy) = rt
            .find("turn-nav-item-0")
            .expect("turn-nav-item-0 must be clickable");
        rt.pointer_move(ix, iy);
        for _ in 0..20 {
            rt.frame(dt);
        }
        assert_eq!(rt.state.turn_nav_hovered_rail, Some(0));
        let (bar0, _) = rt.presented("turn-nav-bar-0").expect("bar 0");
        let (bar1, _) = rt.presented("turn-nav-bar-1").expect("bar 1");
        let (bar2, _) = rt.presented("turn-nav-bar-2").expect("bar 2");
        assert!(
            bar0[2] > bar1[2] && bar1[2] > bar2[2],
            "fisheye staircase must widen hovered bar 0 > bar 1 > bar 2 (got {:.1}, {:.1}, {:.1})",
            bar0[2],
            bar1[2],
            bar2[2]
        );
        assert!(
            rt.presented("turn-nav-preview-card").is_some(),
            "hovering tick bar must open scrim-free turn-nav-preview-card"
        );

        // 2. Travel pointer step-by-step from `turn-nav-item-0` across the 6px visual bridge
        //    onto `turn-nav-preview-card` and click `turn-nav-bookmark-0` — preview card must stay
        //    mounted with zero flicker and toggle bookmark cleanly!
        let (item0_rect, _) = rt
            .presented("turn-nav-item-0")
            .expect("turn-nav-item-0 rect");
        let (card_rect, _) = rt
            .presented("turn-nav-preview-card")
            .expect("turn-nav-preview-card rect");
        let bridge_x = (item0_rect[0] + item0_rect[2] + card_rect[0]) * 0.5;
        let bridge_y = item0_rect[1] + item0_rect[3] * 0.5;
        rt.pointer_move(bridge_x, bridge_y);
        rt.frame(dt);
        assert!(
            rt.presented("turn-nav-preview-card").is_some()
                && rt.state.turn_nav_active_preview == Some(0),
            "moving pointer across the 6px bridge must keep turn-nav-preview-card mounted without flicker"
        );
        let (bx, by) = rt
            .find("turn-nav-bookmark-0")
            .expect("bookmark toggle must stay hit-testable after crossing bridge");
        rt.pointer_move(bx, by);
        rt.frame(dt);
        assert!(
            rt.state.turn_nav_hovered_card && rt.state.turn_nav_close_deadline.is_none(),
            "hovering bookmark button on preview card must keep turn_nav_hovered_card active"
        );
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(dt);
        assert!(
            rt.state
                .is_turn_bookmarked("th_showcase", "run:run_sample_1"),
            "clicking bookmark button after crossing bridge must bookmark Turn 1"
        );

        // Moving pointer away from both rail and card arms the 140ms leave grace deadline,
        // and expiring it dismisses the preview card cleanly.
        rt.pointer_move(800.0, 20.0);
        rt.frame(dt);
        assert!(
            rt.state.turn_nav_close_deadline.is_some(),
            "leaving both rail and card must arm leave grace deadline"
        );
        rt.update(|st, _| {
            st.turn_nav_close_deadline =
                Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
            assert!(st.expire_turn_nav_preview_if_needed());
        });
        rt.frame(0.0);
        rt.frame(0.35);
        assert!(
            rt.state.turn_nav_active_preview.is_none()
                && rt.presented("turn-nav-preview-card").is_none(),
            "expired grace deadline must dismiss turn-nav-preview-card cleanly"
        );

        // Verify rail-to-transcript clearance at ~672px stage width (workbench open) so even a
        // hovered 20px tick bar (12..32px) never crowds or overlaps transcript content.
        rt.update(|st, tx| {
            tx.instant();
            st.workbench.open = true;
            st.workbench.width = 460.0;
        });
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(dt);
        let (rail_r, _) = rt
            .presented("turn-navigator")
            .expect("32px turn navigator at ~672px stage");
        let (col_r, _) = rt
            .presented("thread-transcript-column")
            .expect("transcript column at ~672px stage");
        assert!(
            col_r[0] >= rail_r[0] + rail_r[2] + 6.0,
            "transcript column ({:.1}) must clear 32px turn navigator right edge ({:.1}) with breathing room",
            col_r[0],
            rail_r[0] + rail_r[2]
        );
        rt.update(|st, tx| {
            tx.instant();
            st.workbench.open = false;
        });
        rt.frame(0.0);
        rt.frame(0.35);

        // 3. Clicking `turn-nav-item-0` jumps up to Turn 1 without Wave 12 stick_bottom snap-back.
        let bottom_before_jump = scroll_y(&rt);
        assert!(bottom_before_jump > 100.0);
        let (jx, jy) = rt.find("turn-nav-item-0").expect("turn-nav-item-0 jump");
        rt.pointer_move(jx, jy);
        rt.pointer_down(jx, jy);
        rt.pointer_up(jx, jy);
        for _ in 0..40 {
            rt.frame(dt);
        }
        let jumped_y = scroll_y(&rt);
        assert!(
            jumped_y < bottom_before_jump - 80.0,
            "clicking turn-nav-item-0 must jump up toward Turn 1 (jumped={jumped_y:.1}, bottom={bottom_before_jump:.1})"
        );
        assert!(
            !rt.state.transcript_follow_bottom
                && !rt.state.transcript_at_bottom_exact.load(Ordering::Relaxed),
            "turn navigator click jump must clear bottom-following flags"
        );
        rt.window_focus(false);
        rt.frame(dt);
        rt.settle_all();
        rt.window_focus(true);
        rt.frame(dt);
        rt.frame(dt);
        assert!(
            (scroll_y(&rt) - jumped_y).abs() < 2.0,
            "turn navigator jumped offset must survive settle_all + refocus without snapping back to bottom (got {:.1}, expected ~{jumped_y:.1})",
            scroll_y(&rt)
        );
    }

    #[test]
    fn m2_wave13_responsive_docked_thread_details_and_narrow_popover() {
        let mut s = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            terminal_drawer_open: false,
            ..Default::default()
        };
        s.workbench.open = false;
        let mut rt = Runtime::new(s, view, (1440.0, 920.0), Env::new(false, 2.0));
        let dt = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(dt);

        // 1. Wide mode (`main_col_width >= 920px`): clicking toggle docks persistently with NO scrim.
        assert!(
            rt.state.can_dock_thread_details(),
            "wide 1440px window with workbench closed must allow docking (main_col_width={:.1})",
            rt.state.main_col_width
        );
        let (tx, ty) = rt
            .find("thread-details-toggle")
            .expect("thread-details-toggle");
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(dt);
        assert!(rt.state.thread_details_open);
        assert!(!rt.state.thread_details_popover_open);
        assert!(rt.presented("thread-details-docked").is_some());
        assert!(rt.presented("thread-details-scrim").is_none());

        // Switching threads preserves docked `thread_details_open == true`!
        rt.update(|st, tx| st.open_thread_tx("th_approve", tx));
        rt.frame(dt);
        assert!(
            rt.state.thread_details_open && rt.presented("thread-details-docked").is_some(),
            "docked ThreadDetails must persist across thread switches"
        );

        // 2. Narrow mode (`main_col_width < 920px`, workbench open): docked preference stays true,
        //    popover starts closed, toggling opens transient popover + scrim without clobbering
        //    `thread_details_open`.
        rt.update(|st, tx| {
            tx.instant();
            st.workbench.open = true;
            st.workbench.width = 480.0;
        });
        rt.frame(0.0);
        rt.frame(dt);
        rt.frame(0.35);
        assert!(
            !rt.state.can_dock_thread_details(),
            "narrow main column < 920px must switch to popover mode (got {:.1})",
            rt.state.main_col_width
        );
        assert!(rt.state.thread_details_open);
        assert!(!rt.state.thread_details_popover_open);
        assert!(rt.presented("thread-details-docked").is_none());

        let (nx, ny) = rt
            .find("thread-details-toggle")
            .expect("narrow thread-details-toggle");
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(dt);
        assert!(rt.state.thread_details_popover_open);
        assert!(rt.presented("thread-details-card").is_some());
        assert!(rt.presented("thread-details-scrim").is_some());

        // Clicking scrim dismisses ONLY the narrow popover and never clobbers `thread_details_open`.
        rt.pointer_down(400.0, 400.0);
        rt.pointer_up(400.0, 400.0);
        rt.frame(dt);
        assert!(!rt.state.thread_details_popover_open);
        assert!(
            rt.state.thread_details_open,
            "dismissing narrow popover scrim must NOT clobber persisted docked thread_details_open"
        );
    }

    #[test]
    fn m2_wave13_accurate_per_turn_file_summary_and_checkpoint_diff_scope() {
        let mut s = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            approval_decision: crate::state::ApprovalDecision::AllowedOnce,
            transcript_stick_bottom: false,
            ..Default::default()
        };
        s.workbench.open = true;
        s.workbench.select_tab("tab:diff");
        let mut rt = Runtime::new(s, view, (1440.0, 920.0), Env::new(false, 2.0));
        let dt = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(dt);

        // 1. Even with dirty workspace diff (`diff_file_count > 0`), read-only Turn 2 hides
        //    FileSummary while Turn 1 shows its exact edited file card (`+3 -1`).
        assert!(rt.state.workbench.diff_file_count > 0);
        assert!(rt.presented("turn-files-run:run_sample_1-head").is_some());
        assert!(rt.presented("turn-files-run:run_sample_2-head").is_none());
        let elems = rt.elements();
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("改了 1 个文件"))
                && elems.iter().any(|e| e.text.as_deref() == Some("+3"))
                && elems.iter().any(|e| e.text.as_deref() == Some("-1")),
            "Turn 1 FileSummary must display accurate per-turn TurnFileChange stats (`改了 1 个文件 +3 -1`)"
        );

        // 2. Cached `TurnCheckpointDiff` overrides Turn 1 with exact Git diff stats.
        let patch = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,4 @@\n line1\n-old\n+new1\n+new2\n+new3\n";
        rt.update(|st, _| {
            st.turn_checkpoint_diffs.insert(
                ("cp_sample_1_base".into(), "cp_sample_1_final".into()),
                crate::state::TurnCheckpointDiff::from_patch(patch),
            );
        });
        rt.frame(dt);
        let elems = rt.elements();
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("改了 1 个文件"))
                && elems.iter().any(|e| e.text.as_deref() == Some("+3"))
                && elems.iter().any(|e| e.text.as_deref() == Some("-1")),
            "cached TurnCheckpointDiff must drive Turn 1 FileSummary stats"
        );

        // A 0-file cached TurnCheckpointDiff hides the FileSummary card completely.
        rt.update(|st, tx| {
            tx.instant();
            st.turn_checkpoint_diffs.insert(
                ("cp_sample_1_base".into(), "cp_sample_1_final".into()),
                crate::state::TurnCheckpointDiff::from_patch(""),
            );
        });
        rt.frame(0.0);
        rt.frame(0.35);
        assert!(
            rt.presented("turn-files-run:run_sample_1-head").is_none(),
            "0-file cached TurnCheckpointDiff must hide FileSummary card"
        );

        // 3. Diff tab toolbar scope segmented toggle (`当前会话` / `工作区`).
        assert_eq!(
            rt.state.workbench.diff_scope,
            crate::state::WorkbenchDiffScope::Session
        );
        let (wx, wy) = rt
            .find("wb-diff-scope-workspace")
            .expect("wb-diff-scope-workspace button");
        rt.pointer_down(wx, wy);
        rt.pointer_up(wx, wy);
        rt.frame(dt);
        assert_eq!(
            rt.state.workbench.diff_scope,
            crate::state::WorkbenchDiffScope::Workspace
        );
        let (sx, sy) = rt
            .find("wb-diff-scope-session")
            .expect("wb-diff-scope-session button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(dt);
        assert_eq!(
            rt.state.workbench.diff_scope,
            crate::state::WorkbenchDiffScope::Session
        );
    }

    #[test]
    fn m2_wave13_workbench_last_tab_close_and_monochrome_new_tab_home() {
        // 1. Clean live workbench starts closed with zero pre-seeded tabs.
        let live_wb = crate::state::WorkbenchState::empty_live();
        assert!(!live_wb.open && live_wb.tabs.is_empty() && live_wb.active_tab_id.is_none());

        let mut s = DesktopState::default();
        s.workbench.tabs.clear();
        s.workbench.active_tab_id = None;
        s.workbench.open = false;
        let mut rt = Runtime::new(s, view, (1440.0, 920.0), Env::new(false, 2.0));
        let dt = 1.0 / 60.0;
        rt.frame(0.0);
        rt.frame(dt);

        // 2. Toggling open when tabs are empty spawns `"新标签页"` home launcher.
        rt.update(|st, _| st.toggle_workbench());
        rt.frame(dt);
        assert!(rt.state.workbench.open);
        assert_eq!(rt.state.workbench.tabs.len(), 1);
        assert!(matches!(
            rt.state.workbench.tabs[0].kind,
            WorkbenchTabKind::NewTab
        ));
        assert!(rt.presented("wb-new-tab-home").is_some());

        // Closing `"新标签页"` directly closes panel and does NOT record NewTab in recently_closed.
        let new_tab_id = rt.state.workbench.tabs[0].id.clone();
        rt.update(|st, _| st.workbench.close_tab(&new_tab_id));
        rt.frame(dt);
        assert!(!rt.state.workbench.open && rt.state.workbench.tabs.is_empty());
        assert!(rt.state.workbench.recently_closed.is_empty());

        // 3. Re-opening spawns `"新标签页"`; clicking `wb-launch-files` replaces it IN-PLACE.
        rt.update(|st, tx| {
            tx.instant();
            st.toggle_workbench();
        });
        rt.frame(0.0);
        rt.frame(0.35);
        let (fx, fy) = rt.find("wb-launch-files").expect("wb-launch-files card");
        rt.pointer_move(fx, fy);
        rt.pointer_down(fx, fy);
        rt.pointer_up(fx, fy);
        rt.frame(dt);
        assert_eq!(rt.state.workbench.tabs.len(), 1);
        assert!(matches!(
            rt.state.workbench.tabs[0].kind,
            WorkbenchTabKind::Files
        ));

        // 4. Clicking `+` opens a fresh `"新标签页"`, and launching `"文件"` while `"文件"` is
        //    already open removes the `"新标签页"` and focuses the existing `"文件"` tab.
        let (ax, ay) = rt
            .find("workbench-add-tab-btn")
            .expect("workbench-add-tab-btn");
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(0.0);
        rt.frame(0.35);
        assert_eq!(rt.state.workbench.tabs.len(), 2);
        assert!(matches!(
            rt.state.workbench.active_tab().map(|t| &t.kind),
            Some(WorkbenchTabKind::NewTab)
        ));
        let (fx2, fy2) = rt.find("wb-launch-files").expect("wb-launch-files card 2");
        rt.pointer_move(fx2, fy2);
        rt.pointer_down(fx2, fy2);
        rt.pointer_up(fx2, fy2);
        rt.frame(dt);
        assert_eq!(
            rt.state.workbench.tabs.len(),
            1,
            "launching an already-open singleton from NewTab must close the NewTab and focus existing"
        );
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:files")
        );

        // 5. Closing that single `"文件"` tab closes the right panel immediately and records it
        //    in `recently_closed`.
        rt.update(|st, _| st.workbench.close_tab("tab:files"));
        rt.frame(dt);
        assert!(!rt.state.workbench.open && rt.state.workbench.tabs.is_empty());
        assert_eq!(rt.state.workbench.recently_closed.len(), 1);
    }

    #[test]
    fn m2_wave14_workbench_full_span_drag_maximize_restore_and_explorer_resize() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1440.0, 920.0), env);
        rt.frame(0.0);
        rt.frame(0.35);

        // 1. Drag workbench splitter left past old 680px cap cleanly inside split mode.
        let (wx, wy) = rt
            .find("workbench-splitter-handle")
            .expect("workbench-splitter-handle");
        rt.pointer_down(wx, wy);
        rt.frame(0.0);
        // WORKBENCH_DEFAULT_W = 420 -> dragging left by 320pt requests 740pt (> 680px!).
        rt.pointer_move(wx - 320.0, wy);
        rt.frame(0.0);
        assert!(
            !rt.state.workbench.maximized,
            "740pt on 1440px window should still be in split view"
        );
        assert!(
            rt.state.workbench.width > 720.0,
            "workbench must stretch past old 680px cap, got {}",
            rt.state.workbench.width
        );

        // 2. Continue the SAME drag gesture all the way left into the snap zone -> maximized!
        let pre_max_w = rt.state.workbench.width;
        let full_avail = rt.state.workbench_full_avail();
        rt.pointer_move(wx - (full_avail - 420.0 + 40.0), wy);
        rt.frame(0.0);
        assert!(
            rt.state.workbench.maximized,
            "dragging into full-span snap zone must snap workbench.maximized = true"
        );
        assert!(
            (rt.state.workbench.width - pre_max_w).abs() < 1.0,
            "snapping to maximized should preserve pre-maximized split width"
        );

        // 3. Still in the SAME drag gesture, pull back RIGHT -> exits maximized cleanly!
        rt.pointer_move(wx - 200.0, wy);
        rt.frame(0.0);
        assert!(
            !rt.state.workbench.maximized,
            "pulling back right mid-gesture must smoothly exit maximized"
        );
        assert!(
            (rt.state.workbench.width - 620.0).abs() < 4.0,
            "expected ~620pt after pulling back right, got {}",
            rt.state.workbench.width
        );
        rt.pointer_up(wx - 200.0, wy);
        rt.frame(0.0);

        // 4. Enter maximized via button -> BOTH sidebar-splitter-handle AND workbench-splitter-handle
        //    stay mounted and non-overlapping; dragging workbench handle RIGHT restores split view!
        rt.update(|s, tx| {
            tx.instant();
            s.toggle_workbench_maximize();
        });
        rt.frame(0.0);
        rt.frame(0.35);
        assert!(rt.state.workbench.maximized);

        let (sb_r, _) = rt
            .presented("sidebar-splitter-handle")
            .expect("sidebar-splitter-handle when maximized");
        let (wb_r, _) = rt
            .presented("workbench-splitter-handle")
            .expect("workbench-splitter-handle when maximized");
        assert!(
            wb_r[0] >= sb_r[0] + sb_r[2] - 0.5,
            "maximized workbench handle ({wb_r:?}) must not overlap sidebar splitter ({sb_r:?})"
        );

        let drag_x = wb_r[0] + wb_r[2] * 0.5;
        let drag_y = wb_r[1] + wb_r[3] * 0.5;
        rt.pointer_down(drag_x, drag_y);
        rt.frame(0.0);
        rt.pointer_move(drag_x + 360.0, drag_y);
        rt.frame(0.0);
        rt.pointer_up(drag_x + 360.0, drag_y);
        rt.frame(0.0);
        assert!(
            !rt.state.workbench.maximized,
            "dragging right from maximized workbench left edge must restore split view"
        );
        assert!(
            rt.state.workbench.width < full_avail - 200.0,
            "workbench width should shrink cleanly on drag-back, got {}",
            rt.state.workbench.width
        );

        // 5. Inner file-explorer splitter resizes `explorer_width` smoothly.
        rt.update(|s, tx| {
            tx.instant();
            s.workbench.active_tab_id = Some("tab:files".into());
            s.workbench.files.explorer_open = true;
            s.set_workbench_width(760.0);
        });
        rt.frame(0.0);
        rt.frame(0.35);
        let before_exp = rt.state.workbench.files.explorer_width;
        let (ex, ey) = rt
            .find("wb-files-explorer-splitter")
            .expect("wb-files-explorer-splitter");
        rt.pointer_down(ex, ey);
        rt.frame(0.0);
        rt.pointer_move(ex + 70.0, ey);
        rt.frame(0.0);
        rt.pointer_up(ex + 70.0, ey);
        rt.frame(0.0);
        assert!(
            (rt.state.workbench.files.explorer_width - (before_exp + 70.0)).abs() < 4.0,
            "expected explorer_width ~{}, got {}",
            before_exp + 70.0,
            rt.state.workbench.files.explorer_width
        );

        // 6. Window shrink / sidebar reopen clamps workbench width cleanly so center >= MAIN_MIN_W.
        rt.update(|s, _| {
            s.sidebar_open = false;
            s.set_workbench_width(960.0);
            assert!(s.workbench.width > 900.0);
            s.toggle_sidebar();
        });
        rt.frame(0.0);
        assert!(
            rt.state.workbench.width <= rt.state.workbench_split_max() + 0.5,
            "reopening sidebar must re-clamp workbench width to split max"
        );
        rt.set_viewport((1020.0, 800.0), 2.0);
        rt.frame(0.0);
        rt.frame(0.0);
        assert!(
            rt.state.workbench.width <= rt.state.workbench_split_max() + 0.5,
            "shrinking window must re-clamp workbench width"
        );
    }

    #[test]
    fn m2_wave14_files_syntax_markdown_image_csv_selection_wrap_and_find() {
        use crate::workspace_fs::{FileKind, WorkspaceFilesState};
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        // Create an isolated fixture workspace covering Rust, JSON, TOML, Markdown (+ frontmatter),
        // CSV (RFC-4180 quotes), SVG, and PNG.
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pigcode_wave14_files_{nonce}"));
        fs::create_dir_all(root.join("src")).expect("create fixture dir");

        fs::write(
            root.join("tsconfig.base.json"),
            "{\n  \"compilerOptions\": {\n    \"strict\": true,\n    \"target\": \"ES2022\"\n  }\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(
            root.join("src/main.rs"),
            "//! Demo module\n\npub fn greet(name: &str) -> String {\n\tlet greeting = format!(\"hello {name}\");\n\tgreeting\n}\n\npub fn main() {\n\tprintln!(\"{}\", greet(\"pigcode\"));\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("README.md"),
            "---\ntitle: Pigcode Guide\nowner: desktop\n---\n\n# Architecture\n\n```rust\npub fn run() -> usize { 42 }\n```\n",
        )
        .unwrap();
        fs::write(
            root.join("metrics.csv"),
            "name,value,note\n\"fps, p99\",60,\"stable \"\"60Hz\"\"\"\nmemory,48,MB\n",
        )
        .unwrap();
        fs::write(
            root.join("logo.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"><rect width="64" height="32" fill="#171717"/></svg>"##,
        )
        .unwrap();
        // Minimal valid 1×1 RGBA PNG.
        const PNG_1X1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x50, 0x70, 0x48, 0xF8, 0x0F, 0x00, 0x03, 0x04, 0x01, 0xC0, 0x80, 0x28,
            0x70, 0xDA, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        fs::write(root.join("pixel.png"), PNG_1X1).unwrap();

        let mut state = DesktopState::default();
        state.workbench.open = true;
        state.workbench.width = 760.0;
        state.workbench.rendered_width = 760.0;
        state.workbench.active_tab_id = Some("tab:files".into());
        state.workbench.files = WorkspaceFilesState::from_root(root.clone());
        state.workbench.files.reveal_dir("src");
        let diff_patch = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1 +1 @@
-old
+new
diff --git a/logo.svg b/logo.svg
new file mode 100644
--- /dev/null
+++ b/logo.svg
@@ -0,0 +1 @@
+<svg/>
";
        state.workbench.apply_patch_text(diff_patch, false);

        // 1. Syntax highlights generated for JSON, TOML, and Rust.
        for (path, expected_label) in [
            ("tsconfig.base.json", "JSON"),
            ("Cargo.toml", "TOML"),
            ("src/main.rs", "Rust"),
        ] {
            state.workbench.files.ensure_loaded(path);
            let f = state.workbench.files.loaded_file(path).expect(path);
            assert_eq!(
                f.language_label, expected_label,
                "language label for {path}"
            );
            let total_spans: usize = f.line_highlights.iter().map(Vec::len).sum();
            assert!(
                total_spans > 0,
                "expected syntax highlights for {path}, got 0"
            );
        }

        // 2. CSV RFC-4180 parsing (quoted commas + escaped quotes).
        state.workbench.files.ensure_loaded("metrics.csv");
        let csv = state.workbench.files.loaded_file("metrics.csv").unwrap();
        assert_eq!(csv.kind, FileKind::Csv);
        assert_eq!(csv.csv_rows.len(), 3);
        assert_eq!(csv.csv_rows[1][0], "fps, p99");
        assert_eq!(csv.csv_rows[1][2], "stable \"60Hz\"");

        // 3. Image & SVG detection + synchronous decode.
        state.workbench.files.ensure_loaded("logo.svg");
        state.workbench.files.ensure_loaded("pixel.png");
        assert_eq!(
            state.workbench.files.loaded_file("logo.svg").unwrap().kind,
            FileKind::Svg
        );
        assert_eq!(
            state.workbench.files.loaded_file("pixel.png").unwrap().kind,
            FileKind::Image
        );
        assert!(
            state
                .workbench
                .files
                .wait_image_loaded("logo.svg")
                .is_some(),
            "SVG should rasterize cleanly via ImageCache"
        );
        assert_eq!(
            state.workbench.files.wait_image_loaded("pixel.png"),
            Some([1, 1]),
            "PNG should decode to 1x1 via ImageCache"
        );

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), env);
        rt.frame(0.0);
        rt.frame(0.35);

        // Explorer tree shows Git status badges (`M` for src/main.rs, `A` for logo.svg).
        assert!(rt.find("tree-git-src/main.rs").is_some());
        assert!(rt.find("tree-git-logo.svg").is_some());

        // 4. Select `src/main.rs`: code viewer mounts, line selection (L1-L4) + copy + wrap + find work!
        rt.update(|s, _| s.workbench.files.select_file("src/main.rs"));
        rt.frame(0.0);
        rt.frame(0.1);
        assert!(rt.find("wb-file-viewer-code-src/main.rs").is_some());
        assert!(rt.find("wb-code-gutter-1").is_some());

        // Select L1, Shift-select L4 -> `L1–L4` badge + exact line slice copy.
        rt.update(|s, _| {
            s.workbench.files.click_line_number(1, false);
            s.workbench.files.click_line_number(4, true);
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.files.selected_line_badge().as_deref(),
            Some("L1–L4")
        );
        assert!(rt.find("wb-files-line-badge").is_some());
        let copied = rt
            .state
            .workbench
            .files
            .copy_text_for_file("src/main.rs")
            .unwrap();
        assert_eq!(copied.lines().count(), 4);
        assert!(copied.contains("pub fn greet"));

        // Clicking line badge clears selection.
        let (bx, by) = rt.find("wb-files-line-badge").unwrap();
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert!(rt.state.workbench.files.selected_lines.is_none());

        // Word wrap button toggles cleanly.
        let loaded_rs = rt
            .state
            .workbench
            .files
            .loaded_file("src/main.rs")
            .unwrap()
            .clone();
        assert!(!rt.state.workbench.files.effective_wrap(&loaded_rs));
        let (wx, wy) = rt.find("wb-files-wrap-btn").unwrap();
        rt.pointer_down(wx, wy);
        rt.pointer_up(wx, wy);
        rt.frame(0.0);
        assert!(rt.state.workbench.files.effective_wrap(&loaded_rs));

        // ⌘F opens in-file find bar, computes matches, navigates prev/next, Esc closes it.
        rt.update(|s, tx| {
            let handled = ui::handle_global_shortcut(
                s,
                &KeyEvent {
                    key: Key::Command('f'),
                    mods: Mods {
                        cmd: true,
                        ..Mods::default()
                    },
                },
                tx,
            );
            assert!(handled, "⌘F should be handled while Files tab is active");
        });
        rt.frame(0.0);
        assert!(rt.state.workbench.files.find_open);
        assert!(rt.find("wb-files-find-bar").is_some());
        rt.update(|s, _| s.workbench.files.find_query.replace_text("greet"));
        rt.frame(0.0);
        let matches = rt.state.workbench.files.find_matches("src/main.rs");
        assert_eq!(
            matches.len(),
            4,
            "expected 4 case-insensitive matches for 'greet'"
        );
        let (nx, ny) = rt.find("wb-files-find-next").unwrap();
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(0.0);
        assert_eq!(rt.state.workbench.files.find_active_idx, 1);
        let (px, py) = rt.find("wb-files-find-prev").unwrap();
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert_eq!(rt.state.workbench.files.find_active_idx, 0);
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.0);
        assert!(!rt.state.workbench.files.find_open);
        // Toolbar find button also toggles find bar directly.
        let (fbx, fby) = rt.find("wb-files-find-btn").unwrap();
        rt.pointer_down(fbx, fby);
        rt.pointer_up(fbx, fby);
        rt.frame(0.0);
        assert!(rt.state.workbench.files.find_open);
        let (fcx, fcy) = rt.find("wb-files-find-close").unwrap();
        rt.pointer_down(fcx, fcy);
        rt.pointer_up(fcx, fcy);
        rt.frame(0.0);
        assert!(!rt.state.workbench.files.find_open);

        // 5. Markdown preview: frontmatter strip + custom `code_frame` + source toggle.
        rt.update(|s, _| {
            s.workbench.files.markdown_preview = true;
            s.workbench.files.select_file("README.md");
        });
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-md-README.md").is_some());
        assert!(rt.find("wb-file-md-frontmatter").is_some());
        assert!(rt.find("code-copy-wb-md-body-README.md:0").is_some());
        assert!(rt.find("code-wrap-wb-md-body-README.md:0").is_some());
        let (mx, my) = rt.find("wb-files-md-mode").unwrap();
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-code-README.md").is_some());

        // 6. CSV table preview + source toggle.
        rt.update(|s, _| {
            s.workbench.files.markdown_preview = true;
            s.workbench.files.select_file("metrics.csv");
        });
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-csv-metrics.csv").is_some());
        assert!(rt.find("wb-csv-table").is_some());

        // 7. Image & SVG preview (`Stage` + `preview-controls`) + SVG source toggle.
        rt.update(|s, _| {
            s.workbench.files.markdown_preview = true;
            s.workbench.files.select_file("logo.svg");
        });
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-image-logo.svg").is_some());
        assert!(rt.find("preview-controls").is_some());
        let (sx, sy) = rt.find("wb-files-md-mode").unwrap();
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-code-logo.svg").is_some());

        rt.update(|s, _| s.workbench.files.select_file("pixel.png"));
        rt.frame(0.0);
        assert!(rt.find("wb-file-viewer-image-pixel.png").is_some());
        assert!(rt.find("preview-controls").is_some());

        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn m2_wave15_file_editing_save_dirty_dot_and_discard_guard() {
        use crate::workspace_fs::{FileDraft, WorkspaceFilesState};
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("pigcode_wave15_edit_{nonce}"));
        fs::create_dir_all(root.join("src")).expect("create fixture dir");
        let file_path = root.join("src/lib.rs");
        fs::write(&file_path, "pub fn answer() -> usize {\n    41\n}\n").unwrap();

        let mut state = DesktopState::default();
        state.workbench.open = true;
        state.workbench.width = 760.0;
        state.workbench.rendered_width = 760.0;
        state.workbench.files = WorkspaceFilesState::from_root(root.clone());
        state.workbench.files.reveal_dir("src");
        state.workbench.open_file_preview("src/lib.rs", true);
        let tab_id = "tab:file:src/lib.rs".to_owned();
        state.workbench.select_tab(&tab_id);

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), env);
        rt.frame(0.0);
        rt.frame(0.2);

        // 1. Click Edit -> inline syntax-highlighted monospace TextArea mounts.
        let (ex, ey) = rt.find("wb-files-edit-btn").expect("edit button");
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        rt.frame(0.0);
        assert!(rt.state.workbench.files.is_editing("src/lib.rs"));
        assert!(rt.find("wb-file-editor-src/lib.rs").is_some());
        assert!(rt.find("wb-tab-dirty-tab:file:src/lib.rs").is_none());

        // 2. Edit content -> dirty dot + Save/Discard buttons appear.
        let edited_v1 = "pub fn answer() -> usize {\n    42\n}\n";
        rt.update(|s, _| {
            let draft = s.workbench.files.drafts.get_mut("src/lib.rs").unwrap();
            draft.edit.replace_text(edited_v1);
            s.workbench.files.sync_draft_dirty("src/lib.rs");
        });
        rt.frame(0.0);
        assert!(rt.state.workbench.files.is_dirty("src/lib.rs"));
        assert!(rt.find("wb-tab-dirty-tab:file:src/lib.rs").is_some());
        assert!(rt.find("wb-files-save-btn").is_some());
        assert!(rt.find("wb-files-discard-btn").is_some());

        // 3. Attempting to close dirty tab raises inline discard guard instead of losing edits.
        rt.update(|s, _| s.request_close_workbench_tab(&tab_id));
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.files.pending_close_dirty_tab.as_deref(),
            Some("tab:file:src/lib.rs")
        );
        assert!(rt.find("wb-dirty-close-guard").is_some());
        assert!(rt.find("wb-dirty-save-close").is_some());
        assert!(rt.find("wb-dirty-discard-close").is_some());
        assert!(rt.state.workbench.tabs.iter().any(|t| t.id == tab_id));

        // Esc dismisses discard guard cleanly without closing or reverting draft.
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.0);
        assert!(rt.state.workbench.files.pending_close_dirty_tab.is_none());
        assert!(rt.state.workbench.files.is_dirty("src/lib.rs"));

        // 4. ⌘S saves draft to disk, clears dirty dot, and reloads syntax highlights.
        rt.update(|s, tx| {
            let handled = ui::handle_global_shortcut(
                s,
                &KeyEvent {
                    key: Key::Command('s'),
                    mods: Mods {
                        cmd: true,
                        ..Mods::default()
                    },
                },
                tx,
            );
            assert!(handled, "⌘S must save active dirty file draft");
        });
        rt.frame(0.0);
        assert!(!rt.state.workbench.files.is_dirty("src/lib.rs"));
        assert!(rt.find("wb-tab-dirty-tab:file:src/lib.rs").is_none());
        assert_eq!(fs::read_to_string(&file_path).unwrap(), edited_v1);
        let reloaded = rt.state.workbench.files.loaded_file("src/lib.rs").unwrap();
        assert_eq!(reloaded.content, edited_v1);
        assert!(
            reloaded.line_highlights.iter().map(Vec::len).sum::<usize>() > 0,
            "reloaded Rust file should preserve syntax highlight spans"
        );

        // 5. Saving or discarding while dirty guard is open clears `pending_close_dirty_tab` immediately,
        // and closing `tab:files` while its selected file is dirty is also guarded!
        rt.update(|s, _| {
            let draft = s.workbench.files.drafts.get_mut("src/lib.rs").unwrap();
            draft.edit.replace_text("discard me");
            s.workbench.files.sync_draft_dirty("src/lib.rs");
            s.request_close_workbench_tab(&tab_id);
        });
        rt.frame(0.0);
        rt.frame(0.35);
        assert!(rt.find("wb-dirty-close-guard").is_some());
        // Discarding via toolbar button clears `pending_close_dirty_tab` so guard disappears (no stale banner).
        let (tb_dx, tb_dy) = rt
            .find("wb-files-discard-btn")
            .expect("toolbar discard btn");
        rt.pointer_down(tb_dx, tb_dy);
        rt.pointer_up(tb_dx, tb_dy);
        rt.frame(0.0);
        assert!(rt.state.workbench.files.pending_close_dirty_tab.is_none());
        assert!(rt.find("wb-dirty-close-guard").is_none());

        // Re-edit and verify `wb-dirty-discard-close` removes tab without touching saved disk content.
        rt.update(|s, _| {
            assert!(s.workbench.files.start_editing("src/lib.rs"));
            let draft = s.workbench.files.drafts.get_mut("src/lib.rs").unwrap();
            draft.edit.replace_text("discard me 2");
            s.workbench.files.sync_draft_dirty("src/lib.rs");
            s.request_close_workbench_tab(&tab_id);
        });
        rt.frame(0.0);
        rt.frame(0.35);
        let (dx, dy) = rt.find("wb-dirty-discard-close").expect("discard close");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.0);
        rt.frame(0.2);
        assert!(!rt.state.workbench.tabs.iter().any(|t| t.id == tab_id));
        assert!(!rt.state.workbench.files.is_dirty("src/lib.rs"));
        assert_eq!(fs::read_to_string(&file_path).unwrap(), edited_v1);

        // Guarding `tab:files` close when its selected file is dirty.
        rt.update(|s, _| {
            s.workbench.select_tab("tab:files");
            s.workbench.files.select_file("src/lib.rs");
            assert!(s.workbench.files.start_editing("src/lib.rs"));
            let draft = s.workbench.files.drafts.get_mut("src/lib.rs").unwrap();
            draft.edit.replace_text("files tab dirty edit");
            s.workbench.files.sync_draft_dirty("src/lib.rs");
            s.request_close_workbench_tab("tab:files");
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.files.pending_close_dirty_tab.as_deref(),
            Some("tab:files")
        );
        assert!(rt.find("wb-dirty-close-guard").is_some());
        rt.update(|s, _| s.confirm_discard_and_close_dirty_tab());
        assert!(!rt.state.workbench.tabs.iter().any(|t| t.id == "tab:files"));
        assert!(!rt.state.workbench.files.is_dirty("src/lib.rs"));

        // 6. Path traversal and dangling/external symlink save attempts must all be rejected cleanly.
        let outside_dir = std::env::temp_dir().join(format!("pigcode_wave15_outside_{nonce}"));
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        let outside_dangling = outside_dir.join("never_create.rs");
        let outside_existing = outside_dir.join("existing_outside.rs");
        fs::write(&outside_existing, "untouched").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dangling, root.join("src/dangling_link.rs"))
                .expect("create dangling symlink");
            std::os::unix::fs::symlink(&outside_existing, root.join("src/external_link.rs"))
                .expect("create external symlink");
        }
        rt.update(|s, _| {
            s.workbench.files.drafts.insert(
                "../escape_wave15.txt".into(),
                FileDraft {
                    edit: rune::TextEdit::new("nope"),
                    original: String::new(),
                    dirty: true,
                    source: None,
                    save_error: None,
                },
            );
            let res = s.workbench.files.save_draft("../escape_wave15.txt");
            assert!(
                res.is_err(),
                "path traversal outside workspace root must fail"
            );

            #[cfg(unix)]
            {
                s.workbench.files.drafts.insert(
                    "src/dangling_link.rs".into(),
                    FileDraft {
                        edit: rune::TextEdit::new("pwned"),
                        original: String::new(),
                        dirty: true,
                        source: None,
                        save_error: None,
                    },
                );
                assert!(
                    s.workbench
                        .files
                        .save_draft("src/dangling_link.rs")
                        .is_err(),
                    "dangling symlink escaping workspace root must fail closed"
                );
                s.workbench.files.drafts.insert(
                    "src/external_link.rs".into(),
                    FileDraft {
                        edit: rune::TextEdit::new("pwned"),
                        original: String::new(),
                        dirty: true,
                        source: None,
                        save_error: None,
                    },
                );
                assert!(
                    s.workbench
                        .files
                        .save_draft("src/external_link.rs")
                        .is_err(),
                    "live external symlink escaping workspace root must fail closed"
                );
            }
        });
        assert!(!outside_dangling.exists());
        assert_eq!(fs::read_to_string(&outside_existing).unwrap(), "untouched");

        drop(fs::remove_dir_all(&outside_dir));
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn m2_wave15_diff_checkpoint_baseline_picker_and_file_summary_jump() {
        let mut state = DesktopState {
            terminal_drawer_open: false,
            transcript_stick_bottom: false,
            transcript_follow_bottom: false,
            ..DesktopState::default()
        };
        state.workbench.open = true;
        state.workbench.width = 620.0;
        state.workbench.rendered_width = 620.0;
        state.workbench.select_tab("tab:diff");
        state
            .transcript_block_expanded
            .insert("files:th_showcase:run:run_sample_1".into(), true);

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), env);
        rt.frame(0.0);
        rt.frame(0.2);

        // 1. Diff toolbar controls: baseline picker, prev/next hunk, wrap toggle.
        assert!(rt.find("wb-diff-base-picker").is_some());
        assert!(rt.find("wb-diff-prev-hunk").is_some());
        assert!(rt.find("wb-diff-next-hunk").is_some());
        assert!(rt.find("wb-diff-wrap-toggle").is_some());

        let initial_wrap = rt.state.workbench.diff_state.wrap();
        let (wx, wy) = rt.find("wb-diff-wrap-toggle").unwrap();
        rt.pointer_down(wx, wy);
        rt.pointer_up(wx, wy);
        rt.frame(0.0);
        assert_ne!(rt.state.workbench.diff_state.wrap(), initial_wrap);

        // Prev / Next hunk buttons run cleanly without panics.
        let (nx, ny) = rt.find("wb-diff-next-hunk").unwrap();
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(0.0);
        let (px, py) = rt.find("wb-diff-prev-hunk").unwrap();
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);

        // 2. Checkpoint baseline dropdown popover opens and selects `cp_manual_1`.
        let (bx, by) = rt.find("wb-diff-base-picker").unwrap();
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert!(rt.state.workbench.diff_base_picker_open);
        assert!(rt.find("wb-diff-base-popover").is_some());
        assert!(rt.find("wb-diff-base-opt-session").is_some());
        assert!(rt.find("wb-diff-base-opt-workspace").is_some());
        let (ox, oy) = rt.find("wb-diff-base-opt-cp_manual_1").unwrap();
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.0);
        assert!(!rt.state.workbench.diff_base_picker_open);
        assert_eq!(
            rt.state.workbench.diff_base_checkpoint_id.as_deref(),
            Some("cp_manual_1")
        );

        // 3. Checkpoints tab "查看改动" button opens Diff with that checkpoint as baseline.
        rt.update(|s, _| {
            s.workbench
                .open_or_replace_new_tab(crate::state::WorkbenchTab {
                    id: "tab:checkpoints".into(),
                    kind: crate::state::WorkbenchTabKind::Checkpoints,
                    title: "检查点".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
        });
        rt.frame(0.0);
        let (cx, cy) = rt
            .find("cp-diff-cp_base_1")
            .expect("checkpoint diff button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:diff")
        );
        assert_eq!(
            rt.state.workbench.diff_base_checkpoint_id.as_deref(),
            Some("cp_base_1")
        );

        // 4. Clicking Turn 1 FileSummary "审查" opens Diff and drains pending target file jump.
        rt.update(|s, _| {
            s.workbench.select_tab("tab:files");
            s.workbench.open = false;
            s.workbench.rendered_width = 0.0;
        });
        rt.frame(0.0);
        rt.frame(0.4);
        let (rx, ry) = rt
            .find("turn-files-run:run_sample_1-review-0")
            .expect("Turn 1 FileSummary review button");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.0);
        rt.frame(0.1);
        rt.update(|s, tx| {
            let _ = s.try_drain_pending_diff_scroll(tx);
        });
        rt.frame(0.0);
        assert!(rt.state.workbench.open);
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:diff")
        );
        assert!(
            rt.state.workbench.pending_diff_scroll_path.is_none(),
            "pending diff scroll path must drain once DiffView matches protocol.rs"
        );

        // 5. Regression: `open_diff_for_turn_or_session(None)` clears prior checkpoint baseline,
        // `open_thread` clears baseline & pending jump state, and async `pending_diff_scroll_awaiting_load`
        // defers draining until ready (while missing paths are consumed instead of staying armed).
        rt.update(|s, _| {
            s.workbench.diff_base_checkpoint_id = Some("cp_manual_1".into());
            s.workbench.diff_to_checkpoint_id = Some("cp_final_1".into());
            s.open_diff_for_turn_or_session(None);
        });
        assert!(rt.state.workbench.diff_base_checkpoint_id.is_none());
        assert!(rt.state.workbench.diff_to_checkpoint_id.is_none());

        rt.update(|s, tx| {
            s.workbench.pending_diff_scroll_path = Some("nonexistent/file.rs".into());
            s.workbench.pending_diff_scroll_awaiting_load = true;
            assert!(
                !s.try_drain_pending_diff_scroll(tx),
                "must wait while async CheckpointDiff is in flight"
            );
            assert_eq!(
                s.workbench.pending_diff_scroll_path.as_deref(),
                Some("nonexistent/file.rs")
            );
            s.workbench.pending_diff_scroll_awaiting_load = false;
            assert!(!s.try_drain_pending_diff_scroll(tx));
            assert!(
                s.workbench.pending_diff_scroll_path.is_none(),
                "missing file target must be consumed once diff is loaded"
            );
        });

        rt.update(|s, _| {
            s.workbench.diff_base_checkpoint_id = Some("cp_base_1".into());
            s.workbench.diff_to_checkpoint_id = Some("cp_final_1".into());
            s.workbench.diff_base_picker_open = true;
            s.workbench.pending_diff_scroll_path = Some("Cargo.toml".into());
            s.workbench.pending_diff_scroll_awaiting_load = true;
            s.open_thread("th_approval");
        });
        assert!(rt.state.workbench.diff_base_checkpoint_id.is_none());
        assert!(rt.state.workbench.diff_to_checkpoint_id.is_none());
        assert!(!rt.state.workbench.diff_base_picker_open);
        assert!(rt.state.workbench.pending_diff_scroll_path.is_none());
        assert!(!rt.state.workbench.pending_diff_scroll_awaiting_load);
    }

    #[test]
    fn m2_wave15_composer_real_slash_commands_and_thread_mentions() {
        let mut state = DesktopState::default();
        state.workbench.open = false;
        state.terminal_drawer_open = false;

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), env);
        rt.frame(0.0);

        // 1. `@` mentions list BOTH workspace files (`文件`) and sibling project threads (`会话`),
        // and popup displays keyboard hint footer.
        rt.update(|s, _| {
            s.composer.edit.replace_text("@");
            s.composer.edit.set_caret(1);
            s.composer.edit.focused = true;
            s.composer.sync_after_change();
        });
        rt.frame(0.0);
        let mention_items = rt.state.composer.filtered_candidates();
        assert!(
            mention_items
                .iter()
                .any(|c| c.badge.as_deref() == Some("文件")),
            "expected workspace file candidates in `@` popup"
        );
        assert!(
            mention_items
                .iter()
                .any(|c| c.id.starts_with("thread:") && c.badge.as_deref() == Some("会话")),
            "expected sibling thread candidates in `@` popup"
        );
        assert!(rt.find("composer_popup").is_some());
        assert!(rt.find("composer-popup-hint").is_some());

        // 2. `/` popup exposes all 7 real slash commands.
        rt.update(|s, _| {
            s.composer.edit.replace_text("/");
            s.composer.edit.set_caret(1);
            s.composer.sync_after_change();
        });
        rt.frame(0.0);
        let cmd_labels: Vec<String> = rt
            .state
            .composer
            .filtered_candidates()
            .into_iter()
            .map(|c| c.label)
            .collect();
        for expected in [
            "/plan",
            "/checkpoint",
            "/diff",
            "/files",
            "/terminal",
            "/review",
            "/clear",
        ] {
            assert!(
                cmd_labels.iter().any(|lbl| lbl == expected),
                "missing slash command `{expected}` in {cmd_labels:?}"
            );
        }

        // 3. Real slash command executions via `submit_composer_tx`:
        // `/plan` toggles plan mode without pushing a message.
        let before_msgs = rt.state.composer.messages.len();
        assert!(!rt.state.selected_plan_mode);
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/plan");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.selected_plan_mode);
        assert_eq!(rt.state.composer.messages.len(), before_msgs);

        // `/plan <prompt>` ensures plan mode is ON and submits `<prompt>`.
        rt.update(|s, tx| {
            s.selected_plan_mode = false;
            s.composer.edit.replace_text("/plan 拆解桌面端发布清单");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.selected_plan_mode);
        assert_eq!(
            rt.state.composer.messages.last().map(|m| m.text.as_str()),
            Some("拆解桌面端发布清单")
        );

        // `/diff` opens workbench on Diff tab.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/diff");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.workbench.open);
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:diff")
        );

        // `/files` switches workbench to Files tab.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/files");
            s.submit_composer_tx(tx);
        });
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:files")
        );

        // `/terminal` opens a workbench terminal tab.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/terminal");
            s.submit_composer_tx(tx);
        });
        assert!(
            rt.state
                .workbench
                .tabs
                .iter()
                .any(|t| matches!(t.kind, crate::state::WorkbenchTabKind::Terminal(_)))
        );

        // `/checkpoint <label>` creates a manual checkpoint with custom label.
        let before_cps = rt.state.workbench.checkpoints.len();
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/checkpoint 里程碑快照");
            s.submit_composer_tx(tx);
        });
        assert_eq!(rt.state.workbench.checkpoints.len(), before_cps + 1);
        assert_eq!(
            rt.state.workbench.checkpoints[0].label.as_deref(),
            Some("里程碑快照")
        );

        // `/clear` clears showcase composer messages.
        assert!(!rt.state.composer.messages.is_empty());
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/clear");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.composer.messages.is_empty());

        // 4. Regression: real `Key::Enter` via `handle_composer_key_tx` must never loop in the
        // popup for zero-arg commands (both exact `/diff` + Enter and partial `/d` + Enter selection,
        // plus popup click via `choose_composer_candidate_tx`).
        rt.update(|s, tx| {
            s.workbench.open = false;
            s.workbench.select_tab("tab:files");
            s.workbench.open = false;
            s.composer.edit.replace_text("/diff");
            s.composer.edit.set_caret(5);
            s.composer.sync_after_change();
            assert!(
                s.composer.active_trigger().is_some(),
                "popup trigger is open before Enter on `/diff`"
            );
            assert!(s.handle_composer_key_tx(&key(Key::Enter), tx));
        });
        assert!(rt.state.workbench.open);
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:diff")
        );
        assert!(rt.state.composer.edit.text.is_empty());

        // Partial `/d` + Enter selects `/diff` from popup and executes immediately without looping.
        rt.update(|s, tx| {
            s.workbench.select_tab("tab:files");
            s.workbench.open = false;
            s.composer.edit.replace_text("/d");
            s.composer.edit.set_caret(2);
            s.composer.sync_after_change();
            let cands = s.composer.filtered_candidates();
            assert_eq!(cands.first().map(|c| c.id.as_str()), Some("cmd:diff"));
            assert!(s.handle_composer_key_tx(&key(Key::Enter), tx));
        });
        assert!(rt.state.workbench.open);
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:diff")
        );
        assert!(rt.state.composer.edit.text.is_empty());
        assert!(rt.state.composer.active_trigger().is_none());

        // Clicking a zero-arg command in the popup executes immediately and dismisses popup.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/f");
            s.composer.edit.set_caret(2);
            s.composer.sync_after_change();
            assert!(s.choose_composer_candidate_tx("cmd:files", tx));
        });
        assert_eq!(
            rt.state.workbench.active_tab_id.as_deref(),
            Some("tab:files")
        );
        assert!(rt.state.composer.edit.text.is_empty());
        assert!(rt.state.composer.active_trigger().is_none());

        // Typing bare `/plan` + Enter toggles plan mode immediately even while popup is open.
        let before_plan = rt.state.selected_plan_mode;
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/plan");
            s.composer.edit.set_caret(5);
            s.composer.sync_after_change();
            assert!(s.handle_composer_key_tx(&key(Key::Enter), tx));
        });
        assert_ne!(rt.state.selected_plan_mode, before_plan);
        assert!(rt.state.composer.edit.text.is_empty());
    }

    #[test]
    fn legacy_schedules_entry_pauses_the_imported_host_routine() {
        use pigcode_host::{HostConfig, HostStartOptions};

        let profile = tempfile::tempdir().expect("isolated desktop profile");
        std::fs::write(profile.path().join("ESTOP"), "desktop schedule regression")
            .expect("protect the isolated profile from autonomous runs");
        let legacy = serde_json::json!([{
            "id": "existing-weekly-schedule",
            "name": "Existing weekly schedule",
            "projectId": "",
            "prompt": "Synthetic schedule fixture",
            "intervalMins": 60,
            "scheduleLabel": "每小时",
            "enabled": true,
            "nextRunEpochSecs": chrono::Utc::now().timestamp() + 3600
        }]);
        let file = profile.path().join("schedules.json");
        let original = serde_json::to_vec(&legacy).expect("serialize legacy schedules");
        std::fs::write(&file, &original).expect("write legacy schedules");

        let mut config = HostConfig::local_default();
        config.profile_dir = profile.path().to_owned();
        config.lan_port = None;
        let mut options = HostStartOptions::new(config);
        options.lan_config_override = Some(None);
        options.disable_ambient_cli_discovery = true;
        options.extra_adapters = vec![Arc::new(MockDesktopAgent)];
        let bridge = HostBridge::start_with_options(options, Arc::new(|| {}));
        let mut state = DesktopState {
            sidebar_open: true,
            ..DesktopState::default()
        };
        state.attach_host_bridge(bridge);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(20), |state| {
                state.store.bots().all_bots().iter().any(|bot| {
                    bot.slug == "scheduled-assistant"
                        && Some(&bot.host_id) == state.local_host_id.as_ref()
                })
            }),
            "Host must hydrate the Bot created by legacy schedule migration",
        );

        let (x, y) = rt.find("sidebar-schedules").expect("legacy sidebar entry");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Home);
        assert_eq!(rt.state.home_view, HomeView::Schedules);
        assert!(
            rt.find("home-schedules-view").is_some(),
            "clicking sidebar 定时任务 must stay in Home and render HomeView::Schedules"
        );
        assert!(
            rt.find("schedules-estop-banner").is_some(),
            "engaged local ESTOP must surface an inline banner on HomeView::Schedules"
        );

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(5), |state| {
                state.home_schedule_entries().iter().any(|(_, routine)| {
                    routine.name == "Existing weekly schedule" && routine.enabled
                })
            }),
            "opening the Home Schedules page must load the enabled migrated routine from Host",
        );
        let (host, bot, routine_id) = rt
            .state
            .home_schedule_entries()
            .into_iter()
            .find(|(_, routine)| routine.name == "Existing weekly schedule")
            .map(|(b, r)| (b.host_id.clone(), b.id.clone(), r.id.clone()))
            .expect("migrated Host routine");
        let (x, y) = rt
            .find(&format!("schedule-card-menu-{}", routine_id.0))
            .expect("Home schedule card overflow menu");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find(&format!("schedule-menu-toggle-{}", routine_id.0))
            .expect("Home schedule pause menu item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(5), |state| {
                state
                    .store
                    .bots()
                    .routines_for_bot(&host, &bot)
                    .iter()
                    .any(|routine| {
                        routine.id == routine_id
                            && !routine.enabled
                            && routine.next_run_at.is_none()
                    })
            }),
            "pausing from the Home schedule card menu must pause the routine and clear its next occurrence on Host",
        );
        assert_eq!(std::fs::read(file).expect("legacy schedule file"), original);
    }

    #[test]
    fn home_schedules_zero_bot_creates_edits_and_deletes_host_routine() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::BotRoutineTriggerKind;

        let profile = tempfile::tempdir().expect("isolated desktop profile");
        let project_dir = tempfile::tempdir().expect("isolated project directory");
        std::fs::write(
            profile.path().join("ESTOP"),
            "desktop schedule zero-bot test",
        )
        .expect("protect the isolated profile from autonomous runs");

        let mut config = HostConfig::local_default();
        config.profile_dir = profile.path().to_owned();
        config.lan_port = None;
        let mut options = HostStartOptions::new(config);
        options.lan_config_override = Some(None);
        options.disable_ambient_cli_discovery = true;
        options.extra_adapters = vec![Arc::new(MockDesktopAgent)];
        let bridge = HostBridge::start_with_options(options, Arc::new(|| {}));
        let mut state = DesktopState::new_live();
        state.sidebar_open = true;
        state.settings.onboarding_completed = true;
        state.attach_host_bridge(bridge);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(20), |state| {
                state
                    .local_host_id
                    .as_ref()
                    .is_some_and(|hid| state.store.host_slot(hid).is_some())
            }),
            "local Host must hydrate on fresh profile"
        );
        assert!(
            rt.state.store.bots().all_bots().is_empty(),
            "fresh profile must start with zero Bots"
        );

        let proj_path = project_dir.path().to_string_lossy().into_owned();
        rt.state
            .add_project_path(proj_path, Some("demo-workspace".into()));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |state| {
                state.projects.iter().any(|p| p.name == "demo-workspace")
            }),
            "Host must hydrate added project before creating a project-bound schedule"
        );
        let added_proj_id = rt
            .state
            .projects
            .iter()
            .find(|p| p.name == "demo-workspace")
            .expect("added project")
            .id
            .clone();

        // Open Home -> Schedules directly from sidebar without leaving Home.
        let (x, y) = rt.find("sidebar-schedules").expect("sidebar schedules");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Home);
        assert_eq!(rt.state.home_view, HomeView::Schedules);
        assert!(rt.find("schedules-empty-state").is_some());
        assert!(rt.find("schedule-template-standup").is_some());

        // Start from the built-in「每日总结」template with zero pre-existing Bots.
        let (x, y) = rt
            .find("schedule-template-standup")
            .expect("standup template card");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(
            rt.state.home_schedules.mode,
            crate::state::HomeSchedulesViewMode::Create
        );
        assert_eq!(rt.state.home_schedules.form.name.text, "每日总结");
        assert_eq!(
            rt.state.home_schedules.form.project_id.as_deref(),
            Some(added_proj_id.as_str())
        );

        // Open the two-pane Agent & Model selector inside the composer tray and pick `mock-e2e` / `mock-v1`.
        let (x, y) = rt
            .find("schedule-form-agent-btn")
            .expect("schedule agent & model selector trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(
            rt.state.home_schedules.open_popover,
            Some(crate::state::HomeSchedulePopover::FormAgentModel)
        );
        assert!(rt.find("schedule-model-picker-popover").is_some());
        let (x, y) = rt
            .find("schedule-model-rail-agent-mock-e2e")
            .expect("mock-e2e rail tab");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find("schedule-model-row-mock-e2e-mock-v1")
            .expect("mock-v1 model row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(
            rt.state.home_schedules.form.agent_id.as_deref(),
            Some("mock-e2e")
        );
        assert_eq!(
            rt.state.home_schedules.form.instance_id.as_deref(),
            Some("mock-e2e")
        );
        assert_eq!(
            rt.state.home_schedules.form.model_id.as_deref(),
            Some("mock-v1")
        );
        let (x, y) = rt
            .find("schedule-model-effort-high")
            .expect("mock-v1 high effort pill");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert_eq!(rt.state.home_schedules.form.effort.as_deref(), Some("high"));
        assert!(rt.find("schedule-model-reset-default").is_some());

        // Dismiss picker via clicking outside on the scrim then submit the schedule.
        assert!(rt.find("schedule-model-picker-scrim").is_some());
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        rt.frame(1.0);
        assert!(rt.state.home_schedules.open_popover.is_none());

        let (x, y) = rt.find("schedule-form-save").expect("create task btn");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |state| {
                state.home_schedule_entries().iter().any(|(bot, routine)| {
                    bot.slug == "scheduled-assistant"
                        && routine.name == "每日总结"
                        && routine.enabled
                        && routine.trigger_kind == BotRoutineTriggerKind::Cron
                        && routine.schedule_spec.as_deref() == Some("0 9 * * 1-5")
                        && routine.agent_id.as_deref() == Some("mock-e2e")
                        && routine.instance_id.as_deref() == Some("mock-e2e")
                        && routine.model_id.as_deref() == Some("mock-v1")
                        && routine.effort.as_deref() == Some("high")
                        && routine
                            .target_project_id
                            .as_ref()
                            .is_some_and(|pid| pid.0 == added_proj_id)
                })
            }),
            "saving from zero-Bot Home Schedules must auto-create scheduled-assistant, link project, and persist Host routine with chosen model & effort"
        );
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Home);
        assert_eq!(rt.state.home_view, HomeView::Schedules);
        assert_eq!(
            rt.state.home_schedules.mode,
            crate::state::HomeSchedulesViewMode::List
        );

        let routine_id = rt
            .state
            .home_schedule_entries()
            .into_iter()
            .find(|(_, r)| r.name == "每日总结")
            .expect("created routine")
            .1
            .id
            .clone();
        assert!(
            rt.find(&format!("schedule-row-{}", routine_id.0)).is_some(),
            "created Host routine must render as a ScheduleCard in Home Schedules list"
        );

        // Click card title to open Edit sub-page, switch rule to Daily 10:00, and save.
        let (x, y) = rt
            .find(&format!("schedule-card-open-{}", routine_id.0))
            .expect("card title click target");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert!(matches!(
            rt.state.home_schedules.mode,
            crate::state::HomeSchedulesViewMode::Edit { .. }
        ));
        assert_eq!(
            rt.state.home_schedules.form.agent_id.as_deref(),
            Some("mock-e2e")
        );
        assert_eq!(
            rt.state.home_schedules.form.instance_id.as_deref(),
            Some("mock-e2e")
        );
        assert_eq!(
            rt.state.home_schedules.form.model_id.as_deref(),
            Some("mock-v1")
        );
        assert_eq!(rt.state.home_schedules.form.effort.as_deref(), Some("high"));
        assert!(!rt.state.home_schedules.form.is_dirty());
        // Clicking the disabled Save button while untouched in Edit mode must be a strict no-op.
        let (x, y) = rt
            .find("schedule-form-save")
            .expect("disabled edit save btn");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert!(!rt.state.home_schedules.form.submitting);
        assert!(matches!(
            rt.state.home_schedules.mode,
            crate::state::HomeSchedulesViewMode::Edit { .. }
        ));
        // Reset explicit model override back to default Agent via the picker's reset pill.
        let (x, y) = rt
            .find("schedule-form-agent-btn")
            .expect("edit agent selector trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find("schedule-model-reset-default")
            .expect("reset default agent pill");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert!(!rt.state.home_schedules.form.has_explicit_model_override());
        assert!(rt.state.home_schedules.form.effort.is_none());
        rt.pointer_down(10.0, 10.0);
        rt.pointer_up(10.0, 10.0);
        rt.frame(1.0);
        let (x, y) = rt
            .find("schedule-rule-freq-btn")
            .expect("frequency dropdown");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt.find("schedule-freq-opt-Daily").expect("Daily option");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt.find("schedule-rule-hour-btn").expect("hour dropdown");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt.find("schedule-hour-opt-10").expect("10 hour option");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt.find("schedule-form-save").expect("save edit btn");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |state| {
                state.home_schedule_entries().iter().any(|(_, routine)| {
                    routine.id == routine_id
                        && routine.trigger_kind == BotRoutineTriggerKind::Cron
                        && routine.schedule_spec.as_deref() == Some("0 10 * * *")
                        && routine.agent_id.is_none()
                        && routine.instance_id.is_none()
                        && routine.model_id.is_none()
                        && routine.effort.is_none()
                        && routine
                            .target_project_id
                            .as_ref()
                            .is_some_and(|pid| pid.0 == added_proj_id)
                })
            }),
            "editing a Home schedule must update Cron expression and cleared model/effort override on Host while preserving project binding"
        );
        assert_eq!(
            rt.state.home_schedules.mode,
            crate::state::HomeSchedulesViewMode::List
        );

        // Card overflow menu -> Delete modal -> Escape cancels -> confirm deletes on Host.
        let (x, y) = rt
            .find(&format!("schedule-card-menu-{}", routine_id.0))
            .expect("card menu btn");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find(&format!("schedule-menu-delete-{}", routine_id.0))
            .expect("delete menu item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        assert!(rt.state.home_schedules.confirm.is_some());
        assert!(rt.find("schedule-confirm-dialog").is_some());
        rt.update(|s, tx| {
            assert!(crate::ui::handle_global_shortcut(
                s,
                &KeyEvent {
                    key: Key::Escape,
                    mods: Mods::default(),
                },
                tx
            ));
        });
        assert!(rt.state.home_schedules.confirm.is_none());
        rt.frame(1.0);

        let (x, y) = rt
            .find(&format!("schedule-card-menu-{}", routine_id.0))
            .expect("card menu btn again");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find(&format!("schedule-menu-delete-{}", routine_id.0))
            .expect("delete menu item again");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0);
        let (x, y) = rt
            .find("schedule-confirm-delete-btn")
            .expect("confirm delete dialog btn");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |state| {
                state.home_schedule_entries().is_empty()
            }),
            "confirmed delete must remove the routine from Host"
        );
        rt.frame(1.0);
        assert!(rt.find("schedules-empty-state").is_some());
    }

    #[test]
    fn m2_wave15_browser_preview_controls() {
        use crate::state::LocalPreviewProbeStatus;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let mut state = DesktopState {
            terminal_drawer_open: false,
            ..DesktopState::default()
        };
        state.workbench.open = false;
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), Env::new(false, 2.0));

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback test server");
        let port = listener.local_addr().unwrap().port();
        let server_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                drop(stream.read(&mut req_buf));
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><head><title>Pigcode Preview</title></head><body>ok</body></html>";
                drop(stream.write_all(resp.as_bytes()));
            }
        });
        // Browser preview hygiene: reject CRLF/whitespace/non-http schemes before probing or opening.
        assert!(crate::state_sync::is_safe_preview_url(
            "http://localhost:5173/"
        ));
        assert!(!crate::state_sync::is_safe_preview_url(
            "http://127.0.0.1:3000/\r\nX-Injected: 1"
        ));
        assert!(!crate::state_sync::is_safe_preview_url(
            "http://localhost:3000/bad path"
        ));
        assert!(!crate::state_sync::is_safe_preview_url(
            "file:///etc/passwd"
        ));
        assert!(matches!(
            crate::state_sync::probe_url_blocking("http://127.0.0.1:3000/\r\nX-Test: 1"),
            LocalPreviewProbeStatus::Offline { .. }
        ));
        assert!(matches!(
            crate::state_sync::probe_url_blocking("file:///etc/passwd"),
            LocalPreviewProbeStatus::Offline { .. }
        ));

        let probe_res = crate::state_sync::probe_url_blocking(&format!("http://127.0.0.1:{port}/"));
        drop(server_handle.join());
        assert!(
            matches!(
                probe_res,
                LocalPreviewProbeStatus::Online {
                    status_code: Some(200),
                    ref title,
                    ..
                } if title.as_deref() == Some("Pigcode Preview")
            ),
            "expected Online HTTP 200 + title, got {probe_res:?}"
        );

        rt.update(|s, _| {
            s.workbench.open = true;
            s.workbench.width = 520.0;
            s.workbench.rendered_width = 520.0;
            s.workbench
                .open_or_replace_new_tab(crate::state::WorkbenchTab {
                    id: "tab:browser".into(),
                    kind: crate::state::WorkbenchTabKind::Browser,
                    title: "浏览器".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            s.workbench.browser_probe_snapshot = probe_res.clone();
        });
        rt.frame(0.0);
        rt.frame(0.2);
        assert!(rt.find("wb-browser-pane").is_some());
        assert!(rt.find("wb-browser-url-input").is_some());
        assert!(rt.find("wb-browser-probe-btn").is_some());
        assert!(rt.find("wb-browser-more-btn").is_some());
        assert!(rt.find("wb-browser-port-3000").is_some());
        assert!(rt.find("wb-browser-port-5173").is_some());
        assert!(rt.find("wb-browser-port-8080").is_some());
        assert!(rt.find("wb-browser-port-4000").is_some());
        assert!(rt.find("wb-browser-status-card").is_some());
        // Overflow popover houses copy URL and open-in-external-browser cleanly.
        let (mx, my) = rt
            .find("wb-browser-more-btn")
            .expect("more overflow button");
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.0);
        assert!(rt.find("wb-browser-copy-url-btn").is_some());
        assert!(rt.find("wb-browser-open-external").is_some());
        rt.update(|s, _| {
            s.workbench.browser_more_menu_open = false;
        });
        rt.frame(0.0);

        // Offline state surfaces `在终端启动开发服务` button which spawns a workbench terminal tab.
        rt.update(|s, _| {
            s.workbench.browser_probe_snapshot = LocalPreviewProbeStatus::Offline {
                reason: "连接被拒绝".into(),
            };
        });
        rt.frame(0.0);
        let (tx_x, tx_y) = rt
            .find("wb-browser-start-terminal")
            .expect("start dev server terminal button");
        rt.pointer_down(tx_x, tx_y);
        rt.pointer_up(tx_x, tx_y);
        rt.frame(0.0);
        assert!(
            rt.state
                .workbench
                .tabs
                .iter()
                .any(|t| matches!(t.kind, crate::state::WorkbenchTabKind::Terminal(_)))
        );
    }

    #[test]
    fn m2_wave16_composer_image_paste_drop_validation_and_pure_image_submit() {
        use pigcode_protocol::{DESKTOP_MAX_IMAGE_BYTES, MAX_MESSAGE_ATTACHMENTS};
        use rune::{ClipboardContent, ClipboardImage};
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!("pigcode_wave16_drop_{nonce}"));
        fs::create_dir_all(&tmp_dir).expect("create drop tmp dir");

        let valid_png = make_demo_ui_png(64, 48, 0);
        let valid_png_path = tmp_dir.join("dropped-screenshot.png");
        fs::write(&valid_png_path, &valid_png).unwrap();
        let invalid_txt_path = tmp_dir.join("notes.txt");
        fs::write(&invalid_txt_path, b"not an image at all").unwrap();
        let oversized_path = tmp_dir.join("too-big.png");
        let mut oversized = valid_png.to_vec();
        oversized.resize(DESKTOP_MAX_IMAGE_BYTES + 128, 0);
        fs::write(&oversized_path, &oversized).unwrap();

        let mut state = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            terminal_drawer_open: false,
            approval_decision: crate::state::ApprovalDecision::AllowedOnce,
            ..DesktopState::default()
        };
        state.workbench.open = false;

        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(state, view, (1440.0, 920.0), env);
        rt.frame(0.0);

        // 1. Focus composer and paste a real `ClipboardImage` via Rune `rt.paste_content` ->
        // triggers `TextArea::on_input_paste`, stages PNG, expands composer, mounts preview strip!
        let (cx, cy) = rt.find("composer_input").expect("composer_input");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);

        let clip_img = ClipboardImage::from_png(Arc::clone(&valid_png)).expect("valid clip png");
        rt.paste_content(ClipboardContent::new("").with_image(clip_img));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 1);
        assert_eq!(
            rt.state.composer.pending_images[0].file_name,
            "pasted-image.png"
        );
        assert_eq!(rt.state.composer.pending_images[0].mime_type, "image/png");
        assert_eq!(rt.state.composer.pending_images[0].width, Some(64));
        assert_eq!(rt.state.composer.pending_images[0].height, Some(48));
        assert!(rt.state.composer.has_content());
        assert!(rt.state.composer.is_expanded(false));
        // Compile-time regression guard: `pigcode-desktop` must keep Rune's `native-file-dialog`
        // feature enabled so `tx.pick_files` opens a real OS file picker instead of erroring.
        let _native_dialogs = rune::FileDialogs::native();

        assert!(rt.find("composer-attachments-strip").is_some());
        assert!(
            rt.find("composer-image-btn").is_none(),
            "image picker must live inside the `+` menu, never as a duplicate toolbar icon"
        );
        assert!(rt.find("composer-attach-btn").is_some());
        assert!(rt.find("composer-send-btn").is_some());

        // 1a. Clicking `+` -> `添加图片` opens a multi-file handle dialog and stages picked images.
        rt.frame(0.35);
        let (plus_x, plus_y) = rt.find("composer-attach-btn").expect("composer + button");
        rt.pointer_down(plus_x, plus_y);
        rt.pointer_up(plus_x, plus_y);
        rt.frame(0.5);
        assert!(rt.state.composer_attach_menu_open);
        let (pick_x, pick_y) = rt
            .find("composer-attach-image")
            .expect("add image menu item");
        rt.pointer_down(pick_x, pick_y);
        rt.pointer_up(pick_x, pick_y);
        rt.frame(0.6);
        assert!(!rt.state.composer_attach_menu_open);
        assert_eq!(
            rt.file_dialog().map(|(k, o)| (k, o.title.as_str())),
            Some((rune::FileDialogKind::Open, "选择图片附件"))
        );
        assert!(rt.file_dialog_multiple());
        assert!(rt.file_dialog_handles());
        rt.resolve_file_dialog_handles(Some(vec![rune::FileHandle::from_bytes(
            "picked-from-plus.png",
            valid_png.to_vec(),
        )]))
        .expect("resolve picked image handle");
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        assert_eq!(
            rt.state.composer.pending_images[1].file_name,
            "picked-from-plus.png"
        );
        rt.update(|s, _| {
            let id = s.composer.pending_images[1].local_id;
            s.remove_composer_image(id);
        });
        rt.frame(0.0);

        // 1a-ii. Finder-style paste (`files` + Finder icon `image`) prefers the real image file.
        let icon_stub = ClipboardImage::from_png(Arc::clone(&valid_png)).expect("icon stub");
        rt.paste_content(
            ClipboardContent::new("")
                .with_files([valid_png_path.clone()])
                .with_image(icon_stub),
        );
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        assert_eq!(
            rt.state.composer.pending_images[1].file_name,
            "dropped-screenshot.png"
        );
        rt.update(|s, _| {
            let id = s.composer.pending_images[1].local_id;
            s.remove_composer_image(id);
        });
        rt.frame(0.0);

        // 1b. Unfocused window-root `on_paste_content` also attaches clipboard images seamlessly!
        let (hdr_x, hdr_y) = rt.find("thread-header").expect("thread header");
        rt.pointer_down(hdr_x, hdr_y);
        rt.pointer_up(hdr_x, hdr_y);
        rt.frame(0.0);
        let clip_img_unfocused =
            ClipboardImage::from_png(Arc::clone(&valid_png)).expect("valid clip png");
        rt.paste_content(ClipboardContent::new("").with_image(clip_img_unfocused));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        rt.update(|s, _| {
            let id = s.composer.pending_images[1].local_id;
            s.remove_composer_image(id);
        });
        rt.frame(0.0);
        rt.frame(0.35);
        // Re-focus composer for plain-text paste check.
        let (cx2, cy2) = rt.find("composer_input").expect("composer_input");
        rt.pointer_down(cx2, cy2);
        rt.pointer_up(cx2, cy2);
        rt.frame(0.0);

        // 2. Plain-text paste must NOT be consumed by image paste hook (M0 text paste untouched).
        rt.paste_content(ClipboardContent::new("普通中文粘贴"));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.edit.text, "普通中文粘贴");
        assert_eq!(rt.state.composer.pending_images.len(), 1);

        // Clear text so we can test drop + pure-image submit cleanly.
        rt.update(|s, _| {
            s.composer.edit.clear();
            s.composer.sync_after_change();
        });
        rt.frame(0.0);

        // 3. Real `rt.drop_files` onto `home-main-column` / `composer_box`:
        let (bx, by) = rt.find("composer_box").expect("composer_box");
        rt.drop_files(vec![valid_png_path.clone()], Some((bx, by)));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        assert_eq!(
            rt.state.composer.pending_images[1].file_name,
            "dropped-screenshot.png"
        );

        // Invalid non-image file is rejected with toast and never added.
        rt.drop_files(vec![invalid_txt_path], Some((bx, by)));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        assert_eq!(
            rt.state.toast_message.as_deref(),
            Some("仅支持 PNG、JPEG、WebP 或 GIF 图片")
        );

        // Oversized (> 10 MiB) file is rejected with toast and never added.
        rt.drop_files(vec![oversized_path], Some((bx, by)));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.pending_images.len(), 2);
        assert_eq!(
            rt.state.toast_message.as_deref(),
            Some("图片超过 10 MB 大小限制")
        );

        // > 6 images limit rejected with exact Chinese toast.
        rt.update(|s, _| {
            for idx in 0..(MAX_MESSAGE_ATTACHMENTS - 2) {
                assert!(s.attach_image_bytes(format!("extra-{idx}.png"), Arc::clone(&valid_png)));
            }
            assert_eq!(s.composer.pending_images.len(), MAX_MESSAGE_ATTACHMENTS);
            assert!(!s.attach_image_bytes("seventh.png".into(), Arc::clone(&valid_png)));
        });
        assert_eq!(
            rt.state.composer.pending_images.len(),
            MAX_MESSAGE_ATTACHMENTS
        );
        assert_eq!(
            rt.state.toast_message.as_deref(),
            Some("单条消息最多附加 6 张图片")
        );

        // 4. Clicking `composer-img-remove-{id}` removes that draft without opening lightbox.
        let remove_id = rt.state.composer.pending_images[0].local_id;
        rt.frame(0.0);
        let (rx, ry) = rt
            .find(&format!("composer-img-remove-{remove_id}"))
            .expect("thumbnail remove button");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.0);
        assert_eq!(
            rt.state.composer.pending_images.len(),
            MAX_MESSAGE_ATTACHMENTS - 1
        );
        assert!(
            rt.state.image_lightbox.is_none(),
            "clicking × remove must not open lightbox"
        );

        // 5. Pure-image submit (empty text + staged image) via Send button renders bubble thumbnail!
        rt.update(|s, _| {
            s.composer.pending_images.truncate(1);
            s.composer.edit.clear();
            for img in s.composer_image_handles.values() {
                let _ = img.wait().ok();
            }
        });
        rt.frame(0.0);
        rt.frame(0.35);
        let only_id = rt.state.composer.pending_images[0].local_id;
        assert!(rt.state.composer.edit.text.is_empty());
        assert!(rt.state.composer.has_content());
        let (sx, sy) = rt.find("composer-send-btn").expect("send button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.0);
        rt.frame(0.2);
        assert!(rt.state.composer.pending_images.is_empty());
        assert_eq!(
            rt.state
                .composer
                .messages
                .last()
                .map(|m| m.attachments.len()),
            Some(1)
        );
        assert!(
            rt.find(&format!("user-bubble-img-local:{only_id}"))
                .is_some()
        );

        // 6. SendFailed rolls back an active-thread optimistic send and restores unsent composer draft + image.
        rt.update(|s, _| {
            s.composer.edit.clear();
            s.composer.pending_images.clear();
            let draft = s
                .composer
                .push_image_bytes("retry.png".into(), Arc::clone(&valid_png))
                .expect("stage retry image");
            s.composer.pending_images.clear();
            let HomeView::Thread(active_id) = &s.home_view else {
                panic!("expected a conversation");
            };
            s.pending_live_sends
                .push(crate::state::OptimisticUserMessage {
                    kb_mentions: Vec::new(),
                    id: 777,
                    thread_id: Some(active_id.clone()),
                    text: "失败自动恢复的文案".into(),
                    attachments: vec![draft],
                    skill_refs: Vec::new(),
                    baseline_seq: 1,
                    matched_seq: None,
                    run_id: None,
                    created_at_ms: 0,
                });
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::SendFailed {
                local_id: 777,
                error: "上传图片失败: simulated error".into(),
            });
        });
        assert!(rt.state.pending_live_sends.is_empty());
        assert_eq!(rt.state.composer.edit.text, "失败自动恢复的文案");
        assert_eq!(rt.state.composer.pending_images.len(), 1);
        assert_eq!(rt.state.composer.pending_images[0].file_name, "retry.png");
        assert_eq!(
            rt.state.toast_message.as_deref(),
            Some("上传图片失败: simulated error")
        );

        drop(fs::remove_dir_all(&tmp_dir));
    }

    #[test]
    fn m2_wave16_live_host_image_upload_read_and_bubble_lightbox() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::PermissionMode;
        use rune::{ClipboardContent, ClipboardImage};

        let profile_dir = tempfile::tempdir().expect("temp profile dir");
        let repo_dir = init_temp_git_repo();

        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile_dir.path().to_path_buf();
        cfg.runtime = "desktop".into();
        cfg.display_name = "Wave16 Mac".into();
        cfg.lan_port = None;

        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::new_live(), view, (1440.0, 920.0), env);
        rt.update(|s, _| {
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.attach_host_bridge(bridge);
        });
        rt.frame(0.0);

        // 1. Hydrate local host + mock adapter + add temp project.
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host and mock adapter must hydrate: {}",
            hydration_diagnostics(&rt.state)
        );
        let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(repo_path_str, Some("img-e2e-repo".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "img-e2e-repo")
            }),
            "project must appear in sidebar"
        );

        // 2. On New Thread, paste a PNG image (pure-image message, empty text!) and submit ->
        // uploads via `attachment.upload`, creates thread via `thread.create` with `attachmentIds`.
        let demo_png = make_demo_ui_png(96, 64, 1);
        rt.update(|s, tx| {
            s.open_new_thread(tx);
            s.selected_instance_id = Some("mock-e2e".into());
            s.selected_model_id = Some("mock-model".into());
            s.selected_permission_mode = PermissionMode::FullAccess;
            let clip_img = ClipboardImage::from_png(Arc::clone(&demo_png)).expect("clip png");
            assert!(s.handle_composer_paste(&ClipboardContent::new("").with_image(clip_img)));
            assert!(s.composer.edit.text.is_empty());
            assert_eq!(s.composer.pending_images.len(), 1);
            s.submit_composer_tx(tx);
        });

        // 3. Wait for `ThreadCreated` + `MessageUser` event carrying `ImageAttachmentRef` metadata!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                let HomeView::Thread(tid) = &s.home_view else {
                    return false;
                };
                s.store
                    .timeline(&pigcode_protocol::ThreadId(tid.clone()))
                    .is_some_and(|tl| {
                        tl.projected_turns()
                            .iter()
                            .any(|t| t.user_text.is_none() && t.user_attachments.len() == 1)
                    })
            }),
            "pure-image MessageUser turn with 1 ImageAttachmentRef must arrive from real HostRuntime"
        );

        let (thread_id, att_id) = {
            let HomeView::Thread(tid) = &rt.state.home_view else {
                panic!("expected active thread");
            };
            let tl = rt
                .state
                .store
                .timeline(&pigcode_protocol::ThreadId(tid.clone()))
                .expect("timeline");
            let turn = tl
                .projected_turns()
                .into_iter()
                .find(|t| !t.user_attachments.is_empty())
                .expect("turn with attachment");
            assert!(turn.has_user_message());
            assert!(turn.user_text.is_none());
            (
                pigcode_protocol::ThreadId(tid.clone()),
                turn.user_attachments[0].id.0.clone(),
            )
        };

        // 4. Clear cached image handle and verify real `attachment.read` RPC hydrates thumbnail!
        rt.update(|s, _| {
            s.attachment_images.remove(&att_id);
            s.attachment_bytes.remove(&att_id);
            s.attachment_read_inflight.remove(&att_id);
            s.ensure_thread_attachments_loaded(&thread_id);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.attachment_images.contains_key(&att_id)
            }),
            "attachment.read RPC must re-hydrate attachment_images cache"
        );
        rt.update(|s, _| {
            if let Some(img) = s.attachment_images.get(&att_id) {
                let _ = img.wait().ok();
            }
            // Add an optimistic 2nd user message so Turn Navigator (`>= 2` turns) mounts
            // and we can verify Turn 0's `"1 张图片"` preview card fallback directly in the UI tree!
            s.pending_live_sends
                .push(crate::state::OptimisticUserMessage {
                    kb_mentions: Vec::new(),
                    id: 999,
                    thread_id: Some(thread_id.0.clone()),
                    text: "顺便帮我确认按钮圆角".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    baseline_seq: 1000,
                    matched_seq: None,
                    run_id: None,
                    created_at_ms: chrono::Utc::now().timestamp_millis(),
                });
            s.transcript_stick_bottom = false;
            s.transcript_follow_bottom = false;
            s.force_turn_nav_preview_idx = Some(0);
        });
        rt.frame(0.0);
        rt.frame(0.15);

        // Verify Turn Navigator fallback displays `"1 张图片"` on pure-image turn!
        assert!(
            rt.elements().iter().any(|e| e
                .text
                .as_deref()
                .is_some_and(|txt| txt.contains("1 张图片"))),
            "Turn Navigator preview must show `1 张图片` fallback for pure-image turn"
        );

        // 5. Click user bubble thumbnail -> opens full-window zoomable `rune_kit::Preview` lightbox!
        let bubble_img_key = format!("user-bubble-img-{att_id}");
        let (ix, iy) = rt.find(&bubble_img_key).expect("bubble thumbnail element");
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(0.0);
        assert!(rt.state.image_lightbox.is_some());
        assert!(rt.find("image-lightbox-scrim").is_some());
        assert!(rt.find("image-preview").is_some());
        assert!(rt.find("image-preview-controls").is_some());
        assert!(rt.find("image-lightbox-header").is_some());

        // 6. When zoomed in, first Esc fits back (`owns_escape`), second Esc closes lightbox!
        rt.update(|s, tx| {
            s.image_lightbox_zoom.zoom_in(tx);
            assert!(s.image_lightbox_zoom.owns_escape());
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
            assert!(
                s.image_lightbox.is_some(),
                "first Esc while zoomed must fit instead of closing"
            );
            assert!(!s.image_lightbox_zoom.owns_escape());
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
            assert!(
                s.image_lightbox.is_none(),
                "second Esc when fitted must close lightbox"
            );
        });
        rt.frame(0.0);
        assert!(rt.find("image-preview").is_none());

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn m2_multi_host_e2e_signoff_cross_host_attachments_approval_checkpoint_and_reconnect() {
        use pigcode_host::transport::LanServerConfig;
        use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
        use pigcode_protocol::methods::{
            PairingConfirmParams, PairingStartParams, PairingStartResult, ProjectAddParams,
            desktop_only,
        };
        use pigcode_protocol::rpc::{RpcMessage, RpcRequest};
        use pigcode_protocol::{
            ApprovalDecision as ProtoApprovalDecision, DeviceRole, PermissionMode, ThreadStatus,
        };
        use std::net::{IpAddr, Ipv4Addr};

        let remote_profile = tempfile::tempdir().expect("remote profile");
        let remote_repo = init_temp_git_repo();
        let local_profile = tempfile::tempdir().expect("local profile");
        let local_repo = init_temp_git_repo();

        let remote_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("remote tokio rt");

        // 1. Boot Remote Headless Host B with real MockDesktopAgent and registered git repo.
        let (mut remote_host, pair_uri, remote_host_id, remote_lan_port) =
            remote_rt.block_on(async {
                let mut cfg = HostConfig::local_default();
                cfg.profile_dir = remote_profile.path().to_path_buf();
                cfg.runtime = "headless".into();
                cfg.display_name = "Remote Linux Build".into();
                cfg.lan_port = Some(0);

                let mut opts = HostStartOptions::new(cfg);
                opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
                opts.relay_connect_options.allow_insecure_loopback = true;
                opts.disable_ambient_cli_discovery = true;
                opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

                let host = HostRuntime::start_with_options(opts)
                    .await
                    .expect("start remote host");
                let lan_local = host
                    .transport()
                    .and_then(|t| t.lan_local_addr())
                    .expect("remote LAN local addr");
                let rpc = host.desktop_rpc().expect("remote desktop rpc").clone();

                let add_reply = rpc
                    .dispatch_local(RpcRequest::new(
                        "remote-add-1",
                        desktop_only::PROJECT_ADD,
                        Some(
                            serde_json::to_value(ProjectAddParams {
                                root_path: remote_repo.path().to_string_lossy().into_owned(),
                                name: Some("remote-svc".into()),
                            })
                            .expect("json"),
                        ),
                    ))
                    .await;
                assert!(matches!(add_reply, RpcMessage::Success(_)));

                let pair_reply = rpc
                    .dispatch_local(RpcRequest::new(
                        "remote-pair-1",
                        desktop_only::PAIRING_START,
                        Some(
                            serde_json::to_value(PairingStartParams {
                                role: DeviceRole::Desktop,
                                ttl_seconds: Some(120),
                            })
                            .expect("json"),
                        ),
                    ))
                    .await;
                let RpcMessage::Success(ok) = pair_reply else {
                    panic!("expected pairing.start success: {pair_reply:?}");
                };
                let started: PairingStartResult =
                    serde_json::from_value(ok.result).expect("decode pairing.start");
                let mut payload =
                    pigcode_protocol::DesktopPairPayload::from_uri_or_json(&started.payload_json)
                        .expect("parse desktop pair payload");
                payload.lan_addresses = vec![format!("ws://{lan_local}/ws")];
                let uri = payload.to_uri().expect("encode pair uri");
                let hid = host.host_id();
                (host, uri, hid, lan_local.port())
            });

        // 2. Boot Local Desktop Host A with production `allow_insecure_loopback = false` default
        //    so SSH-tunnel consent persistence is genuinely verified on reconnect!
        let mut local_cfg = HostConfig::local_default();
        local_cfg.profile_dir = local_profile.path().to_path_buf();
        local_cfg.runtime = "desktop".into();
        local_cfg.display_name = "Local Mac".into();
        local_cfg.lan_port = None;

        let mut local_opts = HostStartOptions::new(local_cfg);
        local_opts.lan_config_override = Some(None);
        local_opts.disable_ambient_cli_discovery = true;
        local_opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(local_opts, Arc::new(|| {}));
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::new_live(), view, (1440.0, 920.0), env);
        rt.update(|s, _| {
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.attach_host_bridge(bridge);
        });
        rt.frame(0.0);

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host and mock adapter must hydrate: {}",
            hydration_diagnostics(&rt.state)
        );
        let local_repo_path = local_repo.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(local_repo_path, Some("local-app".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "local-app")
            }),
            "local project must hydrate"
        );

        // 3. Pair Desktop A <-> Remote Host B over LAN Noise IK (confirm 6-digit code on Host B).
        rt.update(|s, _| {
            s.open_add_remote_host_dialog(None);
            s.settings.remote_pair_input.replace_text(&pair_uri);
            s.settings.remote_pair_allow_loopback = true;
            s.start_remote_host_pairing();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(
                    s.settings.remote_pairing_banner,
                    Some(crate::state::RemotePairingBanner::AwaitingApproval { .. })
                )
            }),
            "desktop must reach AwaitingApproval over LAN Noise IK"
        );
        let verification_code = match &rt.state.settings.remote_pairing_banner {
            Some(crate::state::RemotePairingBanner::AwaitingApproval {
                verification_code, ..
            }) => verification_code.clone(),
            other => panic!("unexpected banner state: {other:?}"),
        };
        remote_rt.block_on(async {
            let rpc = remote_host.desktop_rpc().expect("rpc").clone();
            let confirm_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "remote-confirm-1",
                    desktop_only::PAIRING_CONFIRM,
                    Some(
                        serde_json::to_value(PairingConfirmParams {
                            session_id: None,
                            verification_code,
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            assert!(matches!(confirm_reply, RpcMessage::Success(_)));
        });

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.hosts
                    .iter()
                    .any(|h| h.id == remote_host_id.0 && !h.is_local && h.online)
                    && s.projects
                        .iter()
                        .any(|p| p.name == "remote-svc" && p.host_id == remote_host_id.0)
                    && s.projects.iter().any(|p| p.name == "local-app")
            }),
            "mixed sidebar must show both local-app and online remote-svc"
        );

        // 4. Create a remote thread carrying a >100 KiB PNG (exercising multi-frame Noise IK 64 KiB
        //    chunking on `attachment.upload`) + ApprovalRequired turn on Remote Host B!
        let large_png: Arc<[u8]> = {
            let (w, h) = (200u32, 140u32);
            let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
            let mut seed: u32 = 0x51a7_9f3d;
            for chunk in rgba.as_chunks_mut::<4>().0 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                chunk[0] = (seed >> 24) as u8;
                chunk[1] = (seed >> 16) as u8;
                chunk[2] = (seed >> 8) as u8;
                chunk[3] = 255;
            }
            let img = rune::ClipboardImage::from_rgba(w, h, &rgba).expect("encode large png");
            Arc::from(img.png())
        };
        assert!(
            large_png.len() > 80_000,
            "PNG must exceed 64 KiB Noise chunk threshold, got {} bytes",
            large_png.len()
        );
        let remote_proj_id = rt
            .state
            .projects
            .iter()
            .find(|p| p.name == "remote-svc" && p.host_id == remote_host_id.0)
            .expect("remote-svc project")
            .id
            .clone();
        rt.update(|s, tx| {
            s.open_new_thread(tx);
            s.select_project(&remote_proj_id);
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::ApprovalRequired;
            assert!(s.attach_image_bytes("remote-multi-frame.png".into(), Arc::clone(&large_png)));
            s.composer
                .edit
                .replace_text("跨主机核对这张大图并跑一下单元测试");
            s.submit_composer_tx(tx);
        });

        // 5. Wait for remote thread creation, live streaming, and interactive approval card!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(15), |s| {
                matches!(s.home_view, HomeView::Thread(_))
                    && s.active_thread()
                        .is_some_and(|th| th.host_id == remote_host_id.0)
                    && s.active_timeline()
                        .and_then(|tl| tl.first_pending_request())
                        .is_some()
            }),
            "remote Noise IK run must stream live and pause at interactive approval card"
        );
        rt.frame(0.5);
        assert!(rt.find("thread-approval-card").is_some());

        // Approve once over Noise IK -> remote agent finishes turn!
        rt.update(|s, _| s.respond_pending_approval(ProtoApprovalDecision::AllowOnce));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(15), |s| {
                s.active_thread()
                    .is_some_and(|th| th.status == ThreadStatus::Completed)
                    && s.active_timeline()
                        .and_then(|tl| tl.first_pending_request())
                        .is_none()
            }),
            "remote approved run must complete cleanly over Noise IK"
        );

        let (remote_tid, remote_att_id) = {
            let HomeView::Thread(tid) = &rt.state.home_view else {
                panic!("expected active remote thread");
            };
            let tl = rt
                .state
                .store
                .timeline(&pigcode_protocol::ThreadId(tid.clone()))
                .expect("remote timeline");
            let turn = tl
                .projected_turns()
                .into_iter()
                .find(|t| !t.user_attachments.is_empty())
                .expect("remote turn with attachment");
            assert_eq!(turn.user_attachments.len(), 1);
            assert!(
                tl.projected_items().iter().any(|item| matches!(
                    item,
                    pigcode_client::TimelineItem::AssistantMessage { text, streaming: false, .. }
                        if text.contains("验证完成")
                )),
                "remote assistant markdown answer must arrive"
            );
            (
                pigcode_protocol::ThreadId(tid.clone()),
                turn.user_attachments[0].id.0.clone(),
            )
        };

        // 6. Evict local cache and verify `attachment.read` over multi-frame Noise IK re-hydrates
        //    the exact >100 KiB PNG byte-for-byte from Remote Host B!
        rt.update(|s, _| {
            s.attachment_images.remove(&remote_att_id);
            s.attachment_bytes.remove(&remote_att_id);
            s.attachment_read_inflight.remove(&remote_att_id);
            s.ensure_thread_attachments_loaded(&remote_tid);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(15), |s| {
                s.attachment_bytes
                    .get(&remote_att_id)
                    .is_some_and(|b| b.as_ref() == large_png.as_ref())
            }),
            "multi-frame Noise IK attachment.read must re-hydrate exact remote PNG bytes"
        );

        // 7. Create a manual Git checkpoint on the remote thread over Noise IK.
        rt.update(|s, _| s.create_manual_checkpoint());
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.workbench
                    .checkpoints
                    .iter()
                    .any(|cp| cp.phase == crate::state::CheckpointPhase::Manual)
            }),
            "remote manual checkpoint must round-trip over Noise IK"
        );

        // 8. Simultaneously create a local thread on Local Host A and confirm mixed coexistence.
        let local_proj_id = rt
            .state
            .projects
            .iter()
            .find(|p| p.name == "local-app")
            .expect("local-app project")
            .id
            .clone();
        let local_host_id = rt.state.local_host_id.clone().expect("local host id").0;
        rt.update(|s, tx| {
            s.open_new_thread(tx);
            s.select_project(&local_proj_id);
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::FullAccess;
            s.composer.edit.replace_text("本机主机并发会话测试");
            s.submit_composer_tx(tx);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.threads.iter().any(|t| t.host_id == local_host_id)
                    && s.threads.iter().any(|t| t.host_id == remote_host_id.0)
            }),
            "mixed sidebar must host both local and remote threads simultaneously"
        );

        // 9. Switch back to the remote thread and shut down Remote Host B -> offline readonly UI!
        rt.update(|s, _| s.open_thread(&remote_tid.0));
        rt.frame(0.5);
        remote_rt.block_on(async {
            remote_host.shutdown().await;
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.host_meta(&remote_host_id.0).is_some_and(|h| !h.online)
                    && s.host_meta(&local_host_id).is_some_and(|h| h.online)
            }),
            "desktop must detect remote host disconnect while keeping local host online: {}",
            hydration_diagnostics(&rt.state)
        );
        rt.frame(0.5);
        assert!(
            rt.find("thread-offline-banner").is_some(),
            "disconnected remote thread must show offline readonly banner"
        );
        assert!(
            rt.find("composer_offline_readonly").is_some(),
            "disconnected remote thread must lock composer readonly"
        );

        // 10. Restart Remote Host B on the same profile & LAN port, click Retry Reconnect, and
        //     verify saved credentials reconnect cleanly (including persisted SSH-tunnel loopback
        //     consent) and unlock live composer!
        let mut restarted_remote = remote_rt.block_on(async {
            let mut cfg = HostConfig::local_default();
            cfg.profile_dir = remote_profile.path().to_path_buf();
            cfg.runtime = "headless".into();
            cfg.display_name = "Remote Linux Build".into();
            cfg.lan_port = Some(remote_lan_port);

            let mut opts = HostStartOptions::new(cfg);
            opts.lan_config_override = Some(Some(LanServerConfig {
                bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                port: remote_lan_port,
                fallback_to_ephemeral: false,
                ..LanServerConfig::default()
            }));
            opts.relay_connect_options.allow_insecure_loopback = true;
            opts.disable_ambient_cli_discovery = true;
            opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

            HostRuntime::start_with_options(opts)
                .await
                .expect("restart remote host on same port")
        });

        // A phone or another desktop can advance an already-open thread
        // during the outage. Merely refreshing the sidebar is insufficient.
        let missed = remote_rt.block_on(async {
            restarted_remote
                .storage()
                .unwrap()
                .append_event(pigcode_host::storage::NewThreadEvent::new(
                    remote_tid.clone(),
                    None,
                    pigcode_protocol::ThreadEventPayload::MessageAssistant {
                        text: "断开期间来自另一台设备的回复".into(),
                        parent_tool_use_id: None,
                    },
                ))
                .await
                .unwrap()
        });

        let (rx, ry) = rt
            .find("thread-offline-retry-btn")
            .expect("offline retry button");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(15), |s| {
                s.host_meta(&remote_host_id.0).is_some_and(|h| h.online)
            }),
            "clicking retry must reconnect remote host with persisted SSH-tunnel credentials"
        );
        rt.frame(0.5);
        assert!(rt.find("thread-offline-banner").is_none());
        assert!(rt.find("composer_input").is_some());
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(5), |s| {
                s.active_timeline().is_some_and(|tl| {
                    tl.events
                        .iter()
                        .any(|ev| ev.seq == missed.seq && ev.payload == missed.payload)
                })
            }),
            "reconnect must restore missed events in the open thread without another click"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
        remote_rt.block_on(async {
            restarted_remote.shutdown().await;
        });
    }

    #[test]
    fn narrow_bot_settings_preserves_chat_width_and_draft() {
        let mut state = DesktopState::default();
        scene_bots_drawer_light(&mut state);
        state.bots.chat_composer_edit.replace_text("保留这条草稿");
        let mut rt = Runtime::new(state, view, (960.0, 620.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.frame(0.3);
        assert!(rt.find("bot-settings-drawer").is_some());
        assert!(rt.state.workbench_uses_overlay());
        assert!(rt.find("bot-drawer-header").is_none());
        rt.click("workbench-right-toggle");
        rt.frame(0.3);
        let (chat, _) = rt
            .presented("bots-chat-pane")
            .expect("chat after closing settings");
        assert!(chat[2] >= 340.0, "settings squeezed chat to {chat:?}");
        assert_eq!(rt.state.bots.chat_composer_edit.text, "保留这条草稿");
    }

    #[test]
    fn settings_navigation_uses_one_page_transition() {
        use crate::ui::theme::MotionPref;

        let mut state = DesktopState::default();
        state.open_settings(SettingsSection::General);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);
        for (button, before, after) in [
            ("settings-nav-Agents", "General", "Agents"),
            ("settings-nav-Skills", "Agents", "Skills"),
            ("settings-skills-new-btn", "Skills", "Skills-editor"),
            ("skill-editor-back", "Skills-editor", "Skills"),
        ] {
            let previous = format!("settings-page-{before}");
            let next = format!("settings-page-{after}");
            rt.click(button);
            assert!(rt.presented(&previous).is_none());
            let (_, opacity) = rt.presented(&next).expect("new settings page");
            assert!(opacity < 1.0, "{after} should fade in");
            rt.frame(0.2);
            assert_eq!(rt.presented(&next).unwrap().1, 1.0);
        }

        rt.update(|s, _| s.appearance.reduce_motion = MotionPref::On);
        rt.frame(0.0);
        rt.click("settings-nav-Appearance");
        assert_eq!(rt.presented("settings-page-Appearance").unwrap().1, 1.0);
    }

    #[test]
    fn agent_detail_long_name_keeps_header_actions_visible() {
        let mut state = DesktopState::default();
        state.open_settings(SettingsSection::Agents);
        state.appearance.full_width_page = true;
        let instance_id = "opencode-company";
        let long_name = "用于检查窄窗口自动换行的 OpenCode 独立实例".repeat(6);
        let agent = state
            .settings
            .agents
            .iter_mut()
            .find(|agent| agent.id == instance_id)
            .expect("sample OpenCode instance");
        agent.name = long_name.clone();
        state.select_agent_instance(instance_id);

        let mut rt = Runtime::new(state, view, (960.0, 620.0), Env::new(false, 2.0));
        for width in [1360.0, 960.0] {
            rt.set_viewport((width, 620.0), 2.0);
            rt.frame(0.0);
            rt.frame(0.2);
            let (header, _) = rt
                .presented("settings-agent-header-opencode-company")
                .expect("detail header");
            let (name, _) = rt
                .presented("settings-agent-detail-name")
                .expect("detail name");
            let (actions, _) = rt
                .presented("settings-agent-detail-actions")
                .expect("header actions");
            assert!(name[2] > 0.0);
            assert!(actions[0] + actions[2] <= header[0] + header[2] + 0.5);
            assert!(
                name[1] + name[3] <= actions[1] || name[0] + name[2] <= actions[0],
                "the name and actions overlap at {width}px: {header:?} {name:?} {actions:?}"
            );
        }

        let name = rt
            .elements()
            .into_iter()
            .find(|elem| elem.key.as_deref() == Some("settings-agent-detail-name"))
            .expect("detail name help");
        assert_eq!(name.help.as_deref(), Some(long_name.as_str()));

        rt.click("agent-delete-opencode-company");
        assert_eq!(
            rt.state.settings.pending_confirm_delete_agent_id.as_deref(),
            Some(instance_id)
        );
    }

    #[test]
    fn m3_settings_sidebar_mcp_skills_agents_and_full_width_headless() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| s.open_settings(SettingsSection::Agents));
        rt.frame(0.1);

        // 1. Settings sidebar displays MCP and Skills between Agent and 守护进程与中继.
        assert!(rt.find("settings-nav-Agents").is_some());
        assert!(rt.find("settings-nav-Mcp").is_some());
        assert!(rt.find("settings-nav-Skills").is_some());
        assert!(rt.find("settings-nav-Daemon").is_some());
        let (_, y_agents) = rt.find("settings-nav-Agents").unwrap();
        let (_, y_mcp) = rt.find("settings-nav-Mcp").unwrap();
        let (_, y_skills) = rt.find("settings-nav-Skills").unwrap();
        let (_, y_daemon) = rt.find("settings-nav-Daemon").unwrap();
        assert!(y_agents < y_mcp && y_mcp < y_skills && y_skills < y_daemon);

        // 2. Upgraded Master-Detail Agent page: left pane + detail + Add Agent (Registry & Custom ACP).
        assert!(rt.find("settings-agents-master-detail").is_some());
        assert!(rt.find("settings-agents-card").is_some());
        assert!(rt.find("settings-add-agent-btn").is_some());
        assert!(
            rt.find("agent-delete-claude").is_none(),
            "builtin claude must not have delete"
        );
        rt.update(|s, _| {
            s.select_agent_instance("codex");
        });
        rt.frame(0.1);
        assert!(
            rt.find("agent-delete-codex").is_none(),
            "the default Codex slot is protected"
        );
        rt.update(|s, _| {
            s.open_add_agent_wizard();
        });
        rt.frame(0.1);
        assert!(rt.find("add-agent-wizard-modal").is_some());
        assert!(rt.find("wizard-step-select-type").is_some());
        rt.update(|s, _| {
            s.wizard_toggle_more_sources();
        });
        rt.frame(0.1);
        assert!(rt.find("settings-acp-registry-group").is_some());

        rt.update(|s, _| {
            s.open_custom_acp_create();
            s.settings
                .custom_acp
                .display_name_edit
                .replace_text("My Probe ACP");
            s.settings
                .custom_acp
                .command_edit
                .replace_text("my-acp-bin");
            s.probe_custom_acp_draft();
        });
        rt.frame(0.1);
        assert!(rt.find("settings-custom-acp-modal").is_some());
        assert!(rt.find("agent-probe-result-draft").is_some());
        rt.update(|s, _| s.save_custom_acp_draft());
        rt.frame(0.1);
        assert!(rt.find("settings-custom-acp-modal").is_none());
        assert!(
            rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.name == "My Probe ACP")
        );

        // 3. Navigate to Settings -> MCP via sidebar click.
        let (mx, my) = rt.find("settings-nav-Mcp").unwrap();
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.1);
        assert_eq!(rt.state.settings.section, SettingsSection::Mcp);
        assert!(rt.find("settings-mcp-managed-group").is_some());
        assert!(rt.find("settings-mcp-external-group").is_some());
        assert!(rt.find("settings-mcp-builtin-group").is_some());
        // Reserved name validation + save in MCP editor modal.
        rt.update(|s, _| {
            s.open_mcp_create_modal();
            s.settings.mcp_editor.name_edit.replace_text("pigcode");
            s.settings.mcp_editor.command_edit.replace_text("echo");
            s.save_mcp_editor(false);
        });
        assert!(rt.state.settings.mcp_editor.error.is_some());
        rt.update(|s, _| {
            s.settings.mcp_editor.name_edit.replace_text("custom-tools");
            s.save_mcp_editor(true);
        });
        rt.frame(0.1);
        assert!(rt.state.settings.mcp_modal.is_none());
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .any(|m| m.name == "custom-tools")
        );

        // 4. Navigate to Settings -> Skills, test filter, editor, and Markdown preview.
        let (sx, sy) = rt.find("settings-nav-Skills").unwrap();
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.1);
        assert_eq!(rt.state.settings.section, SettingsSection::Skills);
        assert!(rt.find("settings-skills-list").is_some());
        rt.update(|s, _| s.open_skill_detail("project-agents:tdd-workflow"));
        rt.frame(0.1);
        assert!(rt.find("settings-skills-editor-view").is_some());
        assert!(rt.find("skill-auxiliary-files").is_some());
        rt.update(|s, _| s.settings.skill_editor.preview_mode = true);
        rt.frame(0.1);
        assert!(rt.find("skill-markdown-preview").is_some());
        rt.update(|s, _| s.close_skill_editor());

        // 5. Full-width mode renders cleanly without clipping across MCP/Skills/Agents,
        //    and `Settings → 账号` no longer exists.
        assert!(rt.find("settings-nav-Accounts").is_none());
        rt.update(|s, _| s.appearance.full_width_page = true);
        for sec in [
            SettingsSection::Mcp,
            SettingsSection::Skills,
            SettingsSection::Agents,
        ] {
            rt.update(|s, _| s.open_settings(sec));
            rt.frame(0.1);
            assert!(rt.find("settings-content-column").is_some());
        }

        // 6. Switching host in settings sidebar updates active_host_id & resets modal state.
        let prev_host = rt.state.settings.active_host_id.clone();
        let (hx, hy) = rt.find("settings-host-picker").unwrap();
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(0.1);
        assert_eq!(rt.state.settings.active_host_id, prev_host);
        assert!(rt.find("config-host-options").is_some());
        let next = rt
            .state
            .hosts
            .iter()
            .find(|h| h.id != prev_host)
            .unwrap()
            .id
            .clone();
        rt.click(&format!("config-host-{next}"));
        rt.frame(0.1);
        assert_eq!(rt.state.settings.active_host_id, next);
        assert!(rt.find("config-host-options").is_none());
    }

    #[test]
    fn m3_composer_dollar_skill_trigger_alignment_chips_and_user_bubble() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| {
            s.workbench.open = false;
            s.terminal_drawer_open = false;
            s.home_view = HomeView::Thread("th_showcase".into());
        });
        rt.frame(0.35);

        // False triggers ($100, $HOME, $(ls)) MUST NOT open the popup.
        for bad in ["$100", "$HOME", "$(ls)", "price$50"] {
            rt.update(|s, _| {
                s.composer.edit.replace_text(bad);
                s.composer.edit.set_caret(s.composer.edit.text.len());
                s.composer.sync_after_change();
            });
            rt.frame(0.1);
            assert!(
                rt.find("composer_popup").is_none(),
                "{bad} must never open skill popup"
            );
        }

        // `/` unified popup surfaces built-in slash commands FIRST, followed by clean `$skill` and MCP items (ZERO `/skill:` or `/mcp:` prefix).
        rt.update(|s, _| {
            s.composer.edit.replace_text("/");
            s.composer.edit.set_caret(1);
            s.composer.sync_after_change();
        });
        rt.frame(0.1);
        let slash_cands = rt.state.composer.filtered_candidates();
        assert_eq!(
            slash_cands[0].kind,
            crate::composer::TriggerKind::Command,
            "built-in slash commands must appear first in `/` popup"
        );
        assert!(
            slash_cands
                .iter()
                .any(|c| c.kind == crate::composer::TriggerKind::Skill
                    && c.prefix.is_none()
                    && c.display_body.starts_with('$')),
            "`/` popup must surface clean `$skill` items with zero `/skill:` prefix"
        );
        assert!(
            slash_cands
                .iter()
                .any(|c| c.kind == crate::composer::TriggerKind::Mcp && c.prefix.is_none()),
            "`/` popup must surface clean MCP items with zero `/mcp:` prefix"
        );

        // Typing `$tdd` after whitespace opens popup aligned to `composer_box` width and hides empty-query footer hint.
        rt.update(|s, _| {
            s.composer.edit.replace_text("帮我写单测 $tdd");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.1);
        assert!(rt.find("composer_popup").is_some());
        assert!(
            rt.find("composer-popup-hint").is_none(),
            "bottom info hint must hide once a non-empty query is typed"
        );
        let (box_rect, _) = rt.presented("composer_box").expect("composer_box rect");
        let (pop_rect, _) = rt.presented("composer_popup").expect("composer_popup rect");
        assert!(
            (box_rect[2] - pop_rect[2]).abs() <= 2.0,
            "skill popup width ({}) must pixel-align with composer_box width ({})",
            pop_rect[2],
            box_rect[2]
        );

        // Choosing `$tdd-workflow` inserts an inline Rune pill directly in the text flow (ZERO stacked chip strip!).
        rt.update(|s, tx| {
            assert!(s.choose_composer_candidate_tx("skill:project-agents:tdd-workflow", tx));
        });
        rt.frame(0.35);
        assert_eq!(rt.state.composer.edit.text, "帮我写单测 tdd-workflow ");
        assert_eq!(rt.state.composer.edit.pills().count(), 1);
        assert!(rt.state.composer.pending_skills.is_empty());
        assert!(rt.find("composer-skills-strip").is_none());

        // Submitting serializes `$tdd-workflow` into message text + `skill_refs` and renders strictly inline (no stacked top skill row).
        rt.update(|s, tx| s.submit_composer_tx(tx));
        rt.frame(0.35);
        assert!(rt.state.composer.pending_skills.is_empty());
        let last_msg = rt.state.composer.messages.last().unwrap();
        assert_eq!(last_msg.text, "帮我写单测 $tdd-workflow");
        assert_eq!(last_msg.skill_refs.len(), 1);
        assert!(
            rt.find(&format!("user-bubble-skills-u-local-{}", last_msg.id))
                .is_none(),
            "inline `$skill` message must render inline in bubble text without a separate stacked skill row"
        );
    }

    #[test]
    fn m3_live_host_mcp_skills_and_skill_refs_roundtrip() {
        use std::sync::Arc;

        use pigcode_host::{HostConfig, HostStartOptions};
        use tempfile::TempDir;

        let profile = TempDir::new().expect("profile tempdir");
        let project_dir = TempDir::new().expect("project tempdir");
        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile.path().to_path_buf();
        cfg.runtime = "desktop-m3-test".into();
        cfg.display_name = "M3 Test Host".into();
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        let bridge = crate::host_bridge::HostBridge::start_with_options(opts, Arc::new(|| {}));
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some() && !s.hosts.is_empty()
            }),
            "local host must hydrate: {}",
            hydration_diagnostics(&rt.state)
        );

        let local_hid = rt.state.local_host_id.clone().unwrap();
        rt.update(|s, _| {
            s.send_bridge(crate::host_bridge::BridgeCommand::ProjectAdd {
                host_id: local_hid.clone(),
                root_path: project_dir.path().to_string_lossy().into_owned(),
                name: Some("m3-proj".into()),
            });
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "m3-proj")
            }),
            "project must be added"
        );

        // 1. Live MCP upsert -> list -> toggle -> delete through HostRuntime.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Mcp);
            s.open_mcp_create_modal();
            s.settings.mcp_editor.name_edit.replace_text("demo-mcp");
            s.settings.mcp_editor.command_edit.replace_text("echo");
            s.settings.mcp_editor.args_edit.replace_text("hello");
            s.save_mcp_editor(false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.mcp_servers.iter().any(|m| m.name == "demo-mcp")
            }),
            "mcp.upsert + mcp.list must round-trip via HostRuntime"
        );
        let mcp_id = rt
            .state
            .settings
            .mcp_servers
            .iter()
            .find(|m| m.name == "demo-mcp")
            .unwrap()
            .id
            .clone();
        rt.update(|s, _| s.delete_mcp_server(&mcp_id));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                !s.settings.mcp_servers.iter().any(|m| m.id == mcp_id)
            }),
            "mcp.delete must remove managed server"
        );

        // 2. Live Skill upsert -> list -> composer `$` -> thread.create with skill_refs -> MessageUser bubble!
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Skills);
            s.open_skill_create_editor();
            s.settings.skill_editor.name_edit.replace_text("tdd-live");
            s.settings.skill_editor.slug_edit.replace_text("tdd-live");
            s.settings
                .skill_editor
                .desc_edit
                .replace_text("Live host TDD skill");
            s.settings
                .skill_editor
                .body_edit
                .replace_text("Write failing test first, then make it pass.");
            s.save_skill_editor();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.skills.iter().any(|sk| sk.slug == "tdd-live")
                    && s.composer
                        .available_skills
                        .iter()
                        .any(|sk| sk.slug == "tdd-live")
            }),
            "skill.upsert must hydrate both Settings -> Skills and composer `$` candidates"
        );

        let skill_id = rt
            .state
            .composer
            .available_skills
            .iter()
            .find(|sk| sk.slug == "tdd-live")
            .unwrap()
            .id
            .clone();
        let proj_id = rt.state.projects[0].id.clone();

        rt.update(|s, tx| {
            s.open_new_thread(tx);
            s.select_project(&proj_id);
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.composer.edit.replace_text("请帮我补单测 $tdd");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            assert!(s.choose_composer_candidate_tx(&format!("skill:{skill_id}"), tx));
            s.submit_composer_tx(tx);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.active_timeline().is_some_and(|tl| {
                    tl.projected_turns().iter().any(|t| {
                        t.user_skill_refs.iter().any(|sr| sr.name == "tdd-live")
                            && t.user_text
                                .as_deref()
                                .is_some_and(|body| body.contains("$tdd-live"))
                    })
                })
            }),
            "thread.create with inline skill pill must persist both `$tdd-live` in text and `tdd-live` in MessageUser.skill_refs"
        );
        rt.frame(0.35);
        assert!(
            rt.find("user-bubble-skills-u-local-1").is_none(),
            "inline `$tdd-live` message must render inline in bubble text without a redundant top skill chip strip"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn m3_live_host_edit_preserves_secrets_frontmatter_and_custom_acp_config() {
        use std::collections::BTreeMap;
        use std::sync::Arc;

        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::methods::SkillUpsertParams;
        use pigcode_protocol::{McpTransport, SkillScope};
        use tempfile::TempDir;

        let profile = TempDir::new().expect("profile tempdir");
        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile.path().to_path_buf();
        cfg.runtime = "desktop-m3-edit-test".into();
        cfg.display_name = "M3 Edit Host".into();
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        let bridge = crate::host_bridge::HostBridge::start_with_options(opts, Arc::new(|| {}));
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some() && !s.hosts.is_empty()
            }),
            "local host must hydrate: {}",
            hydration_diagnostics(&rt.state)
        );
        let local_hid = rt.state.local_host_id.clone().unwrap();

        // 1. MCP Editor: `×`-removal of an existing sealed secret deletes it on Host, while
        //    typing a non-empty value overrides a previous `clear_existing_secret` toggle.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Mcp);
            s.open_mcp_create_modal();
            s.settings.mcp_editor.name_edit.replace_text("secret-mcp");
            s.settings.mcp_editor.command_edit.replace_text("echo");
            s.settings.mcp_editor.kv_rows = vec![
                crate::state::SecretKvRow::new(1, "LOG_LEVEL", "info", false, false),
                crate::state::SecretKvRow::new(2, "API_KEY", "sk-initial", true, false),
                crate::state::SecretKvRow::new(3, "DROP_SECRET", "sk-drop", true, false),
            ];
            s.settings.mcp_editor.next_kv_id = 4;
            s.save_mcp_editor(false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.mcp_servers.iter().any(|m| {
                    m.name == "secret-mcp"
                        && matches!(
                            &m.transport,
                            McpTransport::Stdio { secret_env_keys, .. }
                                if secret_env_keys.iter().any(|k| k == "API_KEY")
                                    && secret_env_keys.iter().any(|k| k == "DROP_SECRET")
                        )
                })
            }),
            "initial MCP server with two sealed keys must hydrate"
        );
        let mcp_id = rt
            .state
            .settings
            .mcp_servers
            .iter()
            .find(|m| m.name == "secret-mcp")
            .unwrap()
            .id
            .clone();

        rt.update(|s, _| {
            s.open_mcp_edit_modal(&mcp_id);
            let drop_row_id = s
                .settings
                .mcp_editor
                .kv_rows
                .iter()
                .find(|r| r.key_edit.text == "DROP_SECRET")
                .expect("DROP_SECRET row")
                .id;
            let api_row_id = s
                .settings
                .mcp_editor
                .kv_rows
                .iter()
                .find(|r| r.key_edit.text == "API_KEY")
                .expect("API_KEY row")
                .id;
            // Remove DROP_SECRET via `×`.
            s.remove_mcp_kv_row(drop_row_id);
            // Toggle clear on API_KEY, then type a new non-empty value (must override clear).
            s.toggle_mcp_kv_clear_secret(api_row_id);
            s.settings
                .mcp_editor
                .kv_rows
                .iter_mut()
                .find(|r| r.id == api_row_id)
                .unwrap()
                .value_edit
                .replace_text("sk-rotated");
            s.save_mcp_editor(false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.mcp_servers.iter().any(|m| {
                    m.id == mcp_id
                        && matches!(
                            &m.transport,
                            McpTransport::Stdio {
                                env,
                                secret_env_keys,
                                ..
                            } if env.get("LOG_LEVEL").map(String::as_str) == Some("info")
                                && secret_env_keys == &vec!["API_KEY".to_owned()]
                        )
                })
            }),
            "removed sealed MCP secret must be deleted on Host while newly typed value overrides clear"
        );

        // 2. Skill Editor: preserves license, compatibility, and metadata frontmatter across edit.
        let mut meta = BTreeMap::new();
        meta.insert("owner".into(), "platform".into());
        meta.insert("tier".into(), "core".into());
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Skills);
            s.send_bridge(crate::host_bridge::BridgeCommand::SkillUpsert {
                host_id: local_hid.clone(),
                params: SkillUpsertParams {
                    id: None,
                    slug: "meta-skill".into(),
                    scope: SkillScope::Global {},
                    name: "meta-skill".into(),
                    description: "Original description".into(),
                    body: "Initial body".into(),
                    compatibility: Some("claude-code, codex".into()),
                    license: Some("MIT".into()),
                    metadata: meta.clone(),
                },
                list_project_id: None,
            });
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.skills.iter().any(|sk| sk.slug == "meta-skill")
            }),
            "skill with frontmatter must appear in list"
        );
        let skill_id = rt
            .state
            .settings
            .skills
            .iter()
            .find(|sk| sk.slug == "meta-skill")
            .unwrap()
            .id
            .clone();

        rt.update(|s, _| s.open_skill_detail(&skill_id));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.skill_editor.open
                    && s.settings.skill_editor.editing_id.as_deref() == Some(skill_id.as_str())
            }),
            "skill.read must populate skill editor"
        );
        assert_eq!(
            rt.state.settings.skill_editor.license.as_deref(),
            Some("MIT")
        );
        assert_eq!(
            rt.state.settings.skill_editor.compatibility.as_deref(),
            Some("claude-code, codex")
        );
        assert_eq!(rt.state.settings.skill_editor.metadata, meta);

        rt.update(|s, _| {
            s.settings
                .skill_editor
                .desc_edit
                .replace_text("Updated description");
            s.settings
                .skill_editor
                .body_edit
                .replace_text("Updated body");
            s.save_skill_editor();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                !s.settings.skill_editor.open
                    && s.settings
                        .skills
                        .iter()
                        .any(|sk| sk.id == skill_id && sk.description == "Updated description")
            }),
            "skill.upsert must persist updated description"
        );
        rt.update(|s, _| s.open_skill_detail(&skill_id));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.skill_editor.open
                    && s.settings.skill_editor.body_edit.text.trim() == "Updated body"
            }),
            "re-reading edited skill must succeed"
        );
        assert_eq!(
            rt.state.settings.skill_editor.license.as_deref(),
            Some("MIT"),
            "license frontmatter must survive edit"
        );
        assert_eq!(
            rt.state.settings.skill_editor.compatibility.as_deref(),
            Some("claude-code, codex"),
            "compatibility frontmatter must survive edit"
        );
        assert_eq!(
            rt.state.settings.skill_editor.metadata, meta,
            "metadata frontmatter must survive edit"
        );

        // 3. Custom ACP Edit: populates from `config_summary`, preserves command/args/env/authMethodId/
        //    liveOnly/defaultModelId/untouched secretEnv, and deletes `×`-removed sealed secretEnv.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.open_custom_acp_create();
            s.settings.custom_acp.default_model_id = Some("custom-v2".into());
            s.settings
                .custom_acp
                .display_name_edit
                .replace_text("Custom Echo ACP");
            s.settings.custom_acp.command_edit.replace_text("/bin/echo");
            s.settings
                .custom_acp
                .args_edit
                .replace_text("--flag \"hello world\"");
            s.settings
                .custom_acp
                .auth_method_edit
                .replace_text("api-key");
            s.settings.custom_acp.live_only = true;
            s.settings.custom_acp.env_rows = vec![
                crate::state::SecretKvRow::new(1, "RUST_LOG", "debug", false, false),
                crate::state::SecretKvRow::new(2, "TOKEN_KEEP", "secret-a", true, false),
                crate::state::SecretKvRow::new(3, "TOKEN_REMOVE", "secret-b", true, false),
            ];
            s.settings.custom_acp.next_env_id = 4;
            s.save_custom_acp_draft();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings
                    .agents
                    .iter()
                    .any(|a| a.name == "Custom Echo ACP" && a.config_summary.is_some())
            }),
            "custom ACP agent must hydrate with config_summary from Host"
        );
        let acp_inst_id = rt
            .state
            .settings
            .agents
            .iter()
            .find(|a| a.name == "Custom Echo ACP")
            .unwrap()
            .id
            .clone();

        // Open edit modal and verify every field hydrated faithfully (never blank or opt.id).
        rt.update(|s, _| s.open_custom_acp_edit(&acp_inst_id));
        assert_eq!(rt.state.settings.custom_acp.command_edit.text, "/bin/echo");
        assert_eq!(
            rt.state.settings.custom_acp.args_edit.text,
            "--flag \"hello world\""
        );
        assert_eq!(
            rt.state.settings.custom_acp.auth_method_edit.text,
            "api-key"
        );
        assert!(rt.state.settings.custom_acp.live_only);
        assert_eq!(
            rt.state.settings.custom_acp.default_model_id.as_deref(),
            Some("custom-v2")
        );
        assert!(rt.state.settings.custom_acp.env_rows.iter().any(|r| {
            r.key_edit.text == "RUST_LOG" && r.value_edit.text == "debug" && !r.is_secret
        }));
        assert!(rt.state.settings.custom_acp.env_rows.iter().any(|r| {
            r.key_edit.text == "TOKEN_KEEP"
                && r.value_edit.text.is_empty()
                && r.is_secret
                && r.has_existing_secret
        }));

        // Delete TOKEN_REMOVE via `×`, keep TOKEN_KEEP blank (preserve), rename display name, save.
        rt.update(|s, _| {
            let remove_row_id = s
                .settings
                .custom_acp
                .env_rows
                .iter()
                .find(|r| r.key_edit.text == "TOKEN_REMOVE")
                .expect("TOKEN_REMOVE row")
                .id;
            s.remove_custom_acp_env_row(remove_row_id);
            s.settings
                .custom_acp
                .display_name_edit
                .replace_text("Custom Echo ACP v2");
            s.save_custom_acp_draft();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.agents.iter().any(|a| {
                    a.id == acp_inst_id
                        && a.name == "Custom Echo ACP v2"
                        && a.config_summary.as_ref().is_some_and(|cfg| {
                            cfg.command.as_deref() == Some("/bin/echo")
                                && cfg.args == vec!["--flag".to_owned(), "hello world".to_owned()]
                                && cfg.env.get("RUST_LOG").map(String::as_str) == Some("debug")
                                && cfg.secret_env_keys == vec!["TOKEN_KEEP".to_owned()]
                                && cfg.auth_method_id.as_deref() == Some("api-key")
                                && cfg.live_only
                        })
                        && a.default_model_id.as_deref() == Some("custom-v2")
                })
            }),
            "custom ACP edit must preserve command/args/env/authMethodId/liveOnly/defaultModelId/TOKEN_KEEP and delete TOKEN_REMOVE"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn m3_dogfooding_live_empty_state_settings_sidebar_skill_popup_and_palette() {
        // 1. DesktopState::new_live() starts with zero sample M3 data (no fake MCP/Skills/Registry/probes).
        let live = DesktopState::new_live();
        assert!(live.settings.mcp_servers.is_empty());
        assert!(live.settings.mcp_discovered_files.is_empty());
        assert!(live.settings.skills.is_empty());
        assert!(live.settings.acp_registry_entries.is_empty());
        assert!(live.settings.agent_probes.is_empty());
        assert!(live.composer.available_skills.is_empty());
        assert!(live.composer.available_mcps.is_empty());

        // 2. open_settings() and bottom-left Settings gear button always expand a collapsed sidebar.
        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| {
            s.sidebar_open = false;
            s.nav = crate::state::PrimaryNav::Home;
        });
        rt.frame(0.0);
        let (gx, gy) = rt
            .find("rail-nav-settings")
            .expect("bottom-left Settings gear");
        rt.pointer_down(gx, gy);
        rt.pointer_up(gx, gy);
        rt.frame(0.1);
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Settings);
        assert!(
            rt.state.sidebar_open,
            "clicking Settings gear must expand collapsed sidebar"
        );
        assert!(
            rt.find("settings-nav-Mcp").is_some() && rt.find("settings-nav-Skills").is_some(),
            "Settings navigation sidebar must show MCP and Skills"
        );

        // Also verify direct open_settings() re-expands collapsed sidebar.
        rt.update(|s, _| {
            s.sidebar_open = false;
            s.open_settings(SettingsSection::Mcp);
        });
        assert!(rt.state.sidebar_open);
        assert_eq!(rt.state.settings.section, SettingsSection::Mcp);

        // 3. `+` attach menu places `调用 Skill` (`$`) directly under `快捷命令` (`/`),
        //    and clicking it inserts `$` and mounts the empty-state Skill popup when no skills exist.
        rt.update(|s, tx| {
            s.nav = crate::state::PrimaryNav::Home;
            s.open_new_thread(tx);
            s.composer.edit.clear();
            s.composer.available_skills.clear();
            s.composer_attach_menu_open = true;
        });
        rt.frame(0.2);
        let (_, cmd_y) = rt
            .find("composer-attach-command")
            .expect("composer-attach-command");
        let (sk_x, sk_y) = rt
            .find("composer-attach-skill")
            .expect("composer-attach-skill");
        assert!(
            sk_y > cmd_y,
            "调用 Skill item (y={sk_y}) must appear right under 快捷命令 (y={cmd_y})"
        );
        rt.pointer_down(sk_x, sk_y);
        rt.pointer_up(sk_x, sk_y);
        rt.frame(0.25);
        assert_eq!(rt.state.composer.edit.text, "$");
        assert!(
            rt.find("composer_popup").is_some(),
            "empty-state `$` trigger must still mount composer_popup"
        );
        assert!(rt.find("composer-popup-empty").is_some());
        assert!(rt.find("composer-popup-open-skills").is_some());

        // Pressing Esc dismisses the empty-state `$` popup cleanly.
        rt.update(|s, tx| {
            assert!(s.handle_composer_key_tx(&key(Key::Escape), tx));
        });
        rt.frame(0.3);
        assert!(
            rt.find("composer_popup").is_none(),
            "Esc must dismiss empty-state `$` Skill popup"
        );

        // Typing fullwidth `￥` reopens empty-state popup, and clicking `前往设置 → Skills` navigates there.
        rt.update(|s, _| {
            s.composer.popup_dismissed_at = None;
            s.composer.edit.replace_text("￥");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
            s.sidebar_open = false;
        });
        rt.frame(0.35);
        let (ox, oy) = rt
            .find("composer-popup-open-skills")
            .expect("前往设置 → Skills row");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.4);
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Settings);
        assert_eq!(rt.state.settings.section, SettingsSection::Skills);
        assert!(rt.state.sidebar_open);

        // 4. Command Palette ⌘K exposes MCP & Skills actions.
        rt.update(|s, tx| {
            s.nav = crate::state::PrimaryNav::Home;
            s.open_command_palette(tx);
            s.palette.query.replace_text("mcp");
        });
        let mcp_entries = crate::ui::command_palette::filtered_entries(&rt.state);
        assert!(
            mcp_entries.iter().any(|e| e.title == "管理 MCP 服务器"),
            "⌘K search 'mcp' must return 管理 MCP 服务器"
        );
        let mcp_action = mcp_entries
            .into_iter()
            .find(|e| e.title == "管理 MCP 服务器")
            .unwrap()
            .action;
        rt.update(|s, tx| crate::ui::command_palette::execute_action(s, mcp_action, tx));
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Settings);
        assert_eq!(rt.state.settings.section, SettingsSection::Mcp);

        rt.update(|s, tx| {
            s.open_command_palette(tx);
            s.palette.query.replace_text("skill");
        });
        let skill_entries = crate::ui::command_palette::filtered_entries(&rt.state);
        assert!(
            skill_entries.iter().any(|e| e.title == "管理 Skills 技能"),
            "⌘K search 'skill' must return 管理 Skills 技能"
        );
        let skill_action = skill_entries
            .into_iter()
            .find(|e| e.title == "管理 Skills 技能")
            .unwrap()
            .action;
        rt.update(|s, tx| crate::ui::command_palette::execute_action(s, skill_action, tx));
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Settings);
        assert_eq!(rt.state.settings.section, SettingsSection::Skills);
    }

    #[test]
    fn m3_round2_dedup_group_toggle_t3_series_popup_and_instant_settings_filters() {
        use pigcode_protocol::{
            McpServerEntry, McpServerScope, McpServerSource, McpTransport, SkillScope, SkillSource,
            SkillSummary,
        };
        use std::collections::BTreeMap;

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 920.0),
            Env::new(false, 2.0),
        );

        // 1. Settings -> MCP deduplicates same-name servers (`github` in Claude + OpenCode)
        //    to 1 row, shows folded sources when expanded, and group-toggle OFF disables ALL copies.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Mcp);
            s.settings.mcp_expanded_ids.insert("mcp_ext_github".into());
        });
        rt.frame(0.0);
        assert!(
            rt.find("mcp-row-mcp_ext_github").is_some(),
            "winning Claude github MCP row must render"
        );
        assert!(
            rt.find("mcp-row-mcp_ext_opencode_github").is_none(),
            "duplicate OpenCode github MCP row must be folded into the winner"
        );
        assert!(
            rt.find("mcp-duplicates-mcp_ext_github").is_some(),
            "expanded winner row must show folded duplicate sources"
        );

        let (tx_x, tx_y) = rt
            .find("mcp-toggle-mcp_ext_github")
            .expect("mcp-toggle-mcp_ext_github switch");
        rt.pointer_down(tx_x, tx_y);
        rt.pointer_up(tx_x, tx_y);
        rt.frame(0.05);
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .filter(|m| m.name.eq_ignore_ascii_case("github"))
                .all(|m| !m.enabled),
            "turning OFF deduplicated MCP row must disable BOTH Claude and OpenCode copies"
        );

        // Turning back ON enables the primary copy.
        let (tx_x, tx_y) = rt
            .find("mcp-toggle-mcp_ext_github")
            .expect("mcp-toggle-mcp_ext_github switch");
        rt.pointer_down(tx_x, tx_y);
        rt.pointer_up(tx_x, tx_y);
        rt.frame(0.1);
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .find(|m| m.id == "mcp_ext_github")
                .unwrap()
                .enabled
        );

        // 2. Settings -> Skills deduplicates same-name skills, groups by `pack` series,
        //    group-toggles OFF all copies, and switches filter pills instantaneously.
        rt.update(|s, _| {
            s.settings.skills.push(SkillSummary {
                id: "external-codex:rust-review".into(),
                name: "rust-review".into(),
                slug: "rust-review".into(),
                description: "Duplicate codex rust review".into(),
                scope: SkillScope::Global {},
                source: SkillSource::ExternalUser {
                    cli: "codex".into(),
                    path: Some("~/.codex/skills/rust-review/SKILL.md".into()),
                },
                pack: Some("codex".into()),
                enabled: true,
                shadowed_by: Some("managed-global:rust-review".into()),
                diagnostic: None,
                file_count: 1,
                editable: false,
            });
            s.open_settings(SettingsSection::Skills);
        });
        rt.frame(0.15);
        assert!(rt.find("settings-skills-pack-mattpocock-skills").is_some());
        assert!(rt.find("settings-skills-pack-oh-my-claudecode").is_some());
        assert!(rt.find("settings-skills-pack-standalone").is_some());
        assert!(rt.find("skill-row-managed-global:rust-review").is_some());
        assert!(
            rt.find("skill-row-external-codex:rust-review").is_none(),
            "duplicate rust-review skill must be folded into primary row"
        );

        let (sx, sy) = rt
            .find("skill-toggle-managed-global:rust-review")
            .expect("skill toggle switch");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.2);
        assert!(
            rt.state
                .settings
                .skills
                .iter()
                .filter(|sk| sk.name.eq_ignore_ascii_case("rust-review"))
                .all(|sk| !sk.enabled),
            "turning OFF deduplicated skill must disable all copies in the group"
        );

        // Instant filter pill switch (`全部` -> `外部发现`).
        let (fx, fy) = rt
            .find("settings-skills-filter-3")
            .expect("外部发现 filter pill");
        rt.pointer_down(fx, fy);
        rt.pointer_up(fx, fy);
        rt.frame(0.21);
        assert_eq!(
            rt.state.settings.skills_filter,
            crate::state::SkillsFilter::ExternalDiscovered
        );

        // 3. T3 single-line composer popup renders `¥` & `/` series items + MCP chip attachment & submit.
        rt.update(|s, tx| {
            s.nav = crate::state::PrimaryNav::Home;
            s.workbench.open = false;
            s.open_new_thread(tx);
            s.composer.available_mcps.push(McpServerEntry {
                id: "ext:claude:pencil".into(),
                name: "pencil".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: None,
                },
                pack: Some("claude".into()),
                transport: McpTransport::Stdio {
                    command: "pencil-mcp".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            });
            s.composer.edit.replace_text("画个页面 ¥pencil");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.25);
        assert!(rt.find("composer_popup_list").is_some());
        let (rx, ry) = rt
            .find("composer-popup-row-0")
            .expect("T3 single-line popup row 0");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.3);
        assert_eq!(rt.state.composer.edit.text, "画个页面 claude:pencil ");
        assert!(rt.state.composer.pending_mcps.is_empty());
        assert_eq!(rt.state.composer.edit.pills().count(), 1);
        assert!(
            rt.find("composer-mcp-chip-ext:claude:pencil").is_none(),
            "selecting MCP candidate must insert an inline pill without a stacked chip bar"
        );
        rt.update(|s, tx| s.submit_composer_tx(tx));
        rt.frame(0.35);
        assert!(rt.state.composer.pending_mcps.is_empty());
        let last_msg = &rt.state.composer.messages.last().unwrap().text;
        assert!(
            last_msg.starts_with("[MCP: claude:pencil] 请优先使用上述 MCP 服务器提供的工具。\n"),
            "submitting with inline MCP pill must prepend instruction line, got: {last_msg:?}"
        );
    }

    #[test]
    fn rfc06_settings_master_detail_per_instance_auth_models_and_picker_sync_headless() {
        use crate::host_bridge::open_external_https_url;
        use crate::state::{
            AddAgentMoreSourceTab, AddAgentWizardStep, AntigravityAuthMode, ClaudeAuthMode,
            CodexCreateAuthMode, MultiInstanceProvider,
        };
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState};

        // 1. Live boot starts completely clean (zero fake agents/registry/probes/auth flows) and
        //    neither sample nor live states contain any ghost "ACP Agent" entry.
        let live = DesktopState::new_live();
        assert!(live.settings.agents.is_empty());
        assert!(live.settings.agent_auth_flow.is_none());
        assert!(live.settings.acp_registry_entries.is_empty());
        assert!(live.settings.agent_probes.is_empty());

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 920.0),
            Env::new(false, 2.0),
        );
        assert!(
            !rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "acp" || a.name == "ACP Agent"),
            "sample agents must never contain a ghost ACP Agent"
        );
        assert!(
            !rt.state
                .composer_agent_options()
                .iter()
                .any(|a| a.id == "acp" || a.display_name == "ACP Agent"),
            "composer agent options must never contain a ghost ACP Agent"
        );

        // 2. Strict https:// validation on external OAuth browser opener.
        assert!(open_external_https_url("http://insecure.example.com").is_err());
        assert!(open_external_https_url("file:///etc/passwd").is_err());
        assert!(open_external_https_url("https://claude.ai/oauth\nfoo").is_err());
        assert!(open_external_https_url("https://").is_err());

        // 3. Settings sidebar has NO `账号` section, and Command Palette has NO `管理 AI 账号`.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
        });
        rt.frame(0.1);
        assert!(
            rt.find("settings-nav-Accounts").is_none(),
            "Settings → 账号 must be completely removed"
        );
        assert!(rt.find("settings-nav-Agents").is_some());
        assert!(rt.find("settings-agents-master-detail").is_some());
        assert!(
            rt.find("agent-master-pools").is_none(),
            "Account pools must not exist in Settings → Agent"
        );
        assert!(
            !crate::ui::command_palette::filtered_entries(&rt.state)
                .iter()
                .any(|e| e.title.contains("管理 AI 账号") || e.title.contains("账号池")),
            "command palette must not expose removed Account Pool entry"
        );

        // 4. Antigravity Per-Instance Auth via 4-step Modal Wizard:
        //    Step 1 (`选择类型`) -> Step 2 (`命名与标识`) -> Step 3 (`认证与配置`) -> Step 4 (`登录认证`).
        rt.update(|s, _| {
            s.open_add_agent_wizard();
            s.select_new_instance_provider(MultiInstanceProvider::Antigravity);
            s.wizard_advance_from_select_type();
            s.settings
                .new_instance_draft
                .display_name_edit
                .replace_text("Antigravity · 工作");
            s.settings
                .new_instance_draft
                .instance_id_edit
                .replace_text("antigravity-work");
            s.wizard_advance_from_identity();
        });
        rt.frame(0.15);
        assert!(rt.find("add-agent-wizard-modal").is_some());
        assert!(rt.find("wizard-step-auth-config").is_some());
        assert!(rt.find("new-instance-auth-mode-bar").is_some());
        assert!(
            rt.find("new-instance-save-only").is_some(),
            "OAuth mode must render `稍后登录`"
        );
        assert!(
            rt.find("new-instance-save").is_some(),
            "OAuth mode must render `添加并登录 Google`"
        );

        // Switching to Gemini API Key hides `稍后登录` and shows GEMINI_API_KEY field.
        rt.update(|s, _| {
            s.settings.new_instance_draft.antigravity_auth_mode = AntigravityAuthMode::GeminiApiKey;
        });
        rt.frame(0.18);
        assert!(rt.find("new-instance-save-only").is_none());
        assert!(rt.find("new-instance-api-key-input").is_some());

        // Switch back to Google OAuth and click `添加并登录 Google` -> Step 4 inside modal!
        rt.update(|s, _| {
            s.settings.new_instance_draft.antigravity_auth_mode =
                AntigravityAuthMode::OAuthPersonal;
            s.save_new_agent_instance_with_auth(true);
        });
        rt.frame(0.22);
        assert_eq!(
            rt.state.settings.selected_agent_id.as_deref(),
            Some("antigravity-work")
        );
        assert!(rt.state.settings.add_agent_wizard.open);
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::Authenticate
        );
        assert_eq!(
            rt.state.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::AwaitingCode)
        );
        assert!(rt.find("wizard-step-authenticate").is_some());
        assert!(rt.find("agent-auth-open-url-btn").is_some());
        assert!(rt.find("agent-auth-copy-url-btn").is_some());
        assert!(rt.find("agent-auth-code-input").is_some());
        assert!(rt.find("agent-auth-submit-code-btn").is_some());
        assert!(rt.find("wizard-defer-auth-btn").is_some());

        // Submit pasted code -> completes login inside Step 4 with `[完成]` button,
        // updates instance auth_state to Authenticated, and closing wizard cleans up flow.
        rt.update(|s, _| {
            if let Some(flow) = &mut s.settings.agent_auth_flow {
                flow.code_input.replace_text("4/0A-mock-google-oauth-code");
            }
            s.submit_agent_auth_code();
        });
        rt.frame(0.26);
        assert_eq!(
            rt.state.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Succeeded)
        );
        assert!(rt.find("wizard-finish-btn").is_some());
        rt.update(|s, _| s.close_add_agent_wizard());
        rt.frame(0.28);
        assert!(!rt.state.settings.add_agent_wizard.open);
        assert!(rt.state.settings.agent_auth_flow.is_none());
        assert!(rt.find("add-agent-wizard-modal").is_none());
        let agy_work = rt
            .state
            .settings
            .agents
            .iter()
            .find(|a| a.id == "antigravity-work")
            .unwrap();
        assert_eq!(agy_work.auth_state, Some(AgentAuthState::Authenticated));

        // 5. Claude Per-Instance Auth: 7 gateway presets, custom models, accent color,
        //    and Model Picker sync.
        rt.update(|s, _| {
            s.select_agent_instance("claude-glm");
            s.toggle_favorite_model("claude-glm", "glm-5");
            s.add_agent_custom_model("claude-glm", "glm-5-turbo".into());
            s.set_agent_accent_color("claude-glm", Some("#EA580C".into()));
        });
        rt.frame(0.32);
        assert!(rt.find("settings-agent-auth-section").is_some());
        assert!(rt.find("agent-detail-claude-preset-anthropic").is_some());
        assert!(rt.find("agent-detail-claude-preset-openrouter").is_some());
        assert!(rt.find("agent-detail-claude-preset-deepseek").is_some());
        assert!(rt.find("agent-detail-claude-preset-glm").is_some());
        assert!(rt.find("agent-detail-claude-preset-minimax").is_some());
        assert!(rt.find("agent-detail-claude-preset-kimi").is_some());
        assert!(rt.find("agent-detail-claude-preset-custom").is_some());
        assert!(rt.find("agent-model-row-glm-5-turbo").is_some());
        assert!(rt.find("agent-model-remove-glm-5-turbo").is_some());
        assert!(rt.state.is_favorite_model("claude-glm", "glm-5"));

        // Applying MiniMax preset fills Base URL; saving with blank API key preserves existing key.
        rt.update(|s, _| {
            s.select_detail_claude_auth_mode("claude-glm", ClaudeAuthMode::ApiKeyGateway);
            s.apply_detail_claude_gateway_preset("minimax");
            assert_eq!(
                s.settings.agent_detail.auth_base_url_edit.text,
                "https://api.minimaxi.com/anthropic"
            );
            assert!(s.settings.agent_detail.auth_api_key_edit.text.is_empty());
            s.save_agent_claude_gateway_config("claude-glm");
        });
        rt.frame(0.36);
        let claude_glm = rt
            .state
            .settings
            .agents
            .iter()
            .find(|a| a.id == "claude-glm")
            .unwrap();
        assert!(
            claude_glm.has_api_key,
            "blank API key on save must preserve existing secret"
        );

        // Independent Codex instances expose the device-code flow.
        rt.update(|s, _| {
            let mut work = s
                .settings
                .agents
                .iter()
                .find(|a| a.id == "codex")
                .unwrap()
                .clone();
            work.id = "codex-work".into();
            work.origin = Some(pigcode_protocol::AgentInstanceOrigin::Custom);
            work.models.clear();
            s.settings.agents.push(work);
            s.select_agent_instance("codex-work");
            s.start_agent_auth("codex-work");
        });
        rt.frame(0.4);
        assert!(rt.find("agent-detail-shadow-home-row").is_some());
        assert!(rt.find("agent-models-probe-empty").is_some());
        assert!(rt.find("agent-auth-flow-panel").is_some());
        assert!(rt.find("agent-auth-user-code").is_some());
        assert!(rt.find("agent-auth-copy-code-btn").is_some());
        rt.update(|s, _| s.cancel_agent_auth());
        rt.frame(0.41);
        assert_eq!(
            rt.state.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Cancelled)
        );
        rt.update(|s, _| s.dismiss_agent_auth_flow());
        rt.frame(0.42);
        assert!(rt.find("agent-auth-flow-panel").is_none());

        // Long model list (> 8 models on OpenCode) displays inline search filter.
        rt.update(|s, _| {
            s.select_agent_instance("opencode");
        });
        rt.frame(0.44);
        assert!(rt.find("agent-models-filter-input").is_some());
        assert!(rt.find("agent-model-row-opencode-go/glm-5.3").is_some());
        assert!(
            rt.find("agent-model-row-deepseek/deepseek-v4-pro")
                .is_some()
        );
        rt.update(|s, _| {
            s.settings
                .agent_detail
                .model_filter_edit
                .replace_text("glm");
        });
        rt.frame(0.46);
        assert!(rt.find("agent-model-row-opencode-go/glm-5.3").is_some());
        assert!(
            rt.find("agent-model-row-deepseek/deepseek-v4-pro")
                .is_none()
        );

        // 7. Model Picker sync: accent badge, per-instance auth summary badge, hidden model excluded.
        rt.update(|s, _| {
            s.nav = crate::state::PrimaryNav::Home;
            s.agent_picker_open = true;
            s.model_picker_tab = "claude-glm".into();
        });
        rt.frame(0.48);
        assert!(rt.find("model-rail-accent-claude-glm").is_some());
        assert!(rt.find("model-picker-account-badge-claude-glm").is_some());
        assert!(rt.find("model-row-claude-glm-glm-5-turbo").is_some());
        assert!(
            rt.find("model-row-claude-glm-claude-haiku-3-5").is_none(),
            "hidden model must be excluded from Model Picker"
        );

        // Disabling `claude-glm` removes it immediately from Model Picker left rail.
        rt.update(|s, _| s.toggle_agent_enabled("claude-glm"));
        rt.frame(0.5);
        assert!(
            rt.find("model-rail-agent-claude-glm").is_none(),
            "disabled Agent instance must be excluded from Model Picker"
        );

        // 8. `+ 添加 Agent` Modal Wizard: collapsible Official Registry + Codex isolated creation.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.open_add_agent_wizard();
            s.wizard_toggle_more_sources();
            s.wizard_select_more_sources_tab(AddAgentMoreSourceTab::OfficialRegistry);
        });
        rt.frame(0.55);
        assert!(rt.find("settings-acp-registry-group").is_some());

        rt.update(|s, _| {
            s.select_new_instance_provider(MultiInstanceProvider::Codex);
            s.wizard_advance_from_select_type();
            s.settings
                .new_instance_draft
                .display_name_edit
                .replace_text("Codex · 独立");
            s.settings
                .new_instance_draft
                .instance_id_edit
                .replace_text("codex-iso");
            s.wizard_advance_from_identity();
            s.settings.new_instance_draft.codex_auth_mode = CodexCreateAuthMode::ChatGptIsolated;
            s.save_new_agent_instance_with_auth(false);
        });
        rt.frame(0.6);
        assert!(!rt.state.settings.add_agent_wizard.open);
        assert!(
            rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "codex-iso" && a.name == "Codex · 独立")
        );
    }

    #[test]
    fn rfc06_live_host_per_instance_auth_configure_and_delete_roundtrip() {
        use crate::host_bridge::HostBridge;
        use crate::state::{ClaudeAuthMode, CodexCreateAuthMode, MultiInstanceProvider};
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::AgentAuthState;

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = tmp.path().join("profile");
        cfg.runtime = "desktop-rfc06-test".into();
        cfg.display_name = "RFC06 Live Host".into();
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));

        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some() && !s.settings.agents.is_empty()
            }),
            "live host must hydrate agents cleanly: {}",
            hydration_diagnostics(&rt.state)
        );
        assert!(
            !rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "acp" || a.name == "ACP Agent"),
            "live host must never expose a ghost ACP Agent"
        );

        // 1. Create a new Claude API Key / Gateway multi-instance with isolatedProfile + secretEnv
        //    and verify Host persists has_api_key, auth_state == Configured, configDir, accentColor.
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.open_add_agent_wizard();
        });
        assert!(poll_until(
            &mut rt,
            std::time::Duration::from_secs(5),
            |s| s.settings.agent_setup.catalog.is_some()
        ));
        rt.update(|s, _| {
            s.select_new_instance_provider(MultiInstanceProvider::Claude);
            s.settings
                .new_instance_draft
                .display_name_edit
                .replace_text("Claude Live GLM");
            s.settings
                .new_instance_draft
                .instance_id_edit
                .replace_text("claude-live-glm");
            s.settings.new_instance_draft.claude_auth_mode = ClaudeAuthMode::ApiKeyGateway;
            s.apply_new_instance_claude_preset("glm");
            s.settings
                .new_instance_draft
                .auth_api_key_edit
                .replace_text("sk-test-glm-secret-123");
            s.settings.new_instance_draft.accent_color = Some("#2563EB".into());
            s.save_new_agent_instance_with_auth(false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.agents.iter().any(|a| {
                    a.id == "claude-live-glm"
                        && a.name == "Claude Live GLM"
                        && a.accent_color.as_deref() == Some("#2563EB")
                        && a.has_api_key
                        && a.auth_state == Some(AgentAuthState::Configured)
                        && !a.config_dir.is_empty()
                })
            }),
            "new Claude API Gateway instance must persist isolatedProfile, secretEnv, Configured auth_state, and accentColor"
        );

        // 2. Create a Codex shared-session isolated multi-instance (`useShadowHome: true`) and
        //    verify Host allocates and hydrates `shadow_home`.
        rt.update(|s, _| {
            s.open_add_agent_wizard();
        });
        assert!(poll_until(
            &mut rt,
            std::time::Duration::from_secs(5),
            |s| s.settings.agent_setup.loading.is_none()
        ));
        rt.update(|s, _| {
            s.select_new_instance_provider(MultiInstanceProvider::Codex);
            s.settings
                .new_instance_draft
                .display_name_edit
                .replace_text("Codex Live Shadow");
            s.settings
                .new_instance_draft
                .instance_id_edit
                .replace_text("codex-live-shadow");
            s.settings.new_instance_draft.codex_auth_mode = CodexCreateAuthMode::ChatGptShared;
            s.save_new_agent_instance_with_auth(false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.agents.iter().any(|a| {
                    a.id == "codex-live-shadow"
                        && a.shadow_home.as_deref().is_some_and(|sh| !sh.is_empty())
                        && a.config_summary
                            .as_ref()
                            .and_then(|cs| cs.shadow_home.as_deref())
                            .is_some_and(|sh| !sh.is_empty())
                })
            }),
            "new Codex ChatGptShared instance must allocate and hydrate shadow_home"
        );

        // 3. Add custom model, toggle disabled, verify partial patches preserve accentColor &
        //    config_dir, then delete both custom instances cleanly.
        rt.update(|s, _| {
            s.add_agent_custom_model("claude-live-glm", "glm-5-live".into());
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings.agents.iter().any(|a| {
                    a.id == "claude-live-glm"
                        && a.custom_models.iter().any(|m| m == "glm-5-live")
                        && a.accent_color.as_deref() == Some("#2563EB")
                        && a.has_api_key
                })
            }),
            "customModels partial patch must persist without clobbering accentColor or secretEnv"
        );

        rt.update(|s, _| {
            s.toggle_agent_enabled("claude-live-glm");
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.settings
                    .agents
                    .iter()
                    .any(|a| a.id == "claude-live-glm" && !a.enabled)
                    && !s
                        .enabled_composer_agent_options()
                        .iter()
                        .any(|a| a.id == "claude-live-glm")
            }),
            "disabling an Agent instance must persist and exclude it from enabled_composer_agent_options"
        );

        rt.update(|s, _| {
            s.reset_or_delete_agent("claude-live-glm", false);
            s.reset_or_delete_agent("codex-live-shadow", false);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                !s.settings.agents.iter().any(|a| a.id == "claude-live-glm")
                    && !s
                        .settings
                        .agents
                        .iter()
                        .any(|a| a.id == "codex-live-shadow")
            }),
            "deleting custom agent instances must roundtrip cleanly"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn rfc06_validate_external_https_url_allows_oauth_query_and_rejects_injection() {
        use crate::host_bridge::validate_external_https_url;

        let valid_oauth = "https://claude.ai/oauth/authorize?client_id=pigcode&redirect_uri=http%3A%2F%2F127.0.0.1%3A54321%2Fcb&state=abc_123&scope=openid+profile#frag";
        assert_eq!(
            validate_external_https_url(valid_oauth).expect("OAuth https URL with & must pass"),
            valid_oauth
        );
        assert_eq!(
            validate_external_https_url("  https://auth.openai.com/oauth/authorize?a=1&b=2  ")
                .expect("trimmed OAuth URL must pass"),
            "https://auth.openai.com/oauth/authorize?a=1&b=2"
        );

        for bad in [
            "",
            "http://claude.ai/oauth/authorize?client_id=1",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https:///leading-slash",
            "https://example.com/a\"&calc.exe",
            "https://example.com/a'&calc.exe",
            "https://example.com/a<script>",
            "https://example.com/a>out",
            "https://example.com/`id`",
            "https://example.com/foo\\bar",
            "https://example.com/has space",
            "https://example.com/crlf\r\nfoo",
            "https://example.com/nul\0bar",
        ] {
            assert!(
                validate_external_https_url(bad).is_err(),
                "must reject unsafe/non-https URL: {bad:?}"
            );
        }
    }

    #[test]
    fn rfc06_secret_env_row_renders_masked_secure_input() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1280.0, 820.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.select_agent_instance("claude-glm");
            s.settings.agent_detail.advanced_open = true;
            s.add_agent_detail_env_row();
        });
        let row_id = rt.state.settings.agent_detail.env_rows[0].id;
        assert!(
            !rt.state.settings.agent_detail.env_rows[0].is_secret,
            "newly added env row starts as plaintext"
        );
        rt.frame(0.1);
        assert!(
            rt.find(&format!("agent-detail-env-val-{row_id}-plain"))
                .is_some(),
            "plaintext env row should render normal text input"
        );
        assert!(
            rt.find(&format!("agent-detail-env-val-{row_id}-sec"))
                .is_none(),
            "plaintext env row must not render secure input"
        );

        rt.update(|s, _| {
            s.toggle_agent_detail_env_secret(row_id);
        });
        assert!(rt.state.settings.agent_detail.env_rows[0].is_secret);
        rt.frame(0.1);
        assert!(
            rt.find(&format!("agent-detail-env-val-{row_id}-sec"))
                .is_some(),
            "secret env row must render masked secure input"
        );
        assert!(
            rt.find(&format!("agent-detail-env-val-{row_id}-plain"))
                .is_none(),
            "secret env row must not render plaintext input"
        );
    }

    #[test]
    fn rfc06_multihost_per_instance_auth_summary_isolated_between_composer_and_settings() {
        use crate::host_bridge::{BridgeEvent, HostHydrationPayload};
        use pigcode_client::{HostChannel, HostSlot};
        use pigcode_protocol::{
            AgentAuthState, AgentInstanceOption, AgentInstanceOrigin, AgentModelOption, HostId,
            HostSummary, PermissionMode,
        };
        use std::collections::HashMap;

        let make_claude = |id: &str, auth_summary: &str| AgentInstanceOption {
            driver_kind: None,
            id: id.into(),
            agent_id: "claude".into(),
            display_name: "Claude Code".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            version: None,
            status_message: None,
            auth_state: Some(AgentAuthState::Configured),
            auth_summary: Some(auth_summary.into()),
            can_sign_in: true,
            can_sign_out: true,
            accent_color: None,
            preset_id: None,
            registry_id: None,
            registry_version: None,
            models: vec![AgentModelOption {
                id: "claude-sonnet-4-6".into(),
                display_name: "Claude Sonnet 4.6".into(),
                context_window: Some(200_000),
                efforts: Vec::new(),
                default_effort: None,
            }],
            default_model_id: Some("claude-sonnet-4-6".into()),
            custom_models: vec![],
            hidden_models: vec![],
            supported_permission_modes: vec![PermissionMode::Auto],
            supports_plan_mode: true,
            customized: false,
            config_summary: None,
            version_info: None,
            usage_limits: None,
        };

        let make_hydration = |hid: &str, name: &str, is_local: bool, summary: &str| {
            let inst = make_claude("claude", summary);
            BridgeEvent::HostHydrated(Box::new(HostHydrationPayload {
                slot: HostSlot {
                    summary: HostSummary {
                        id: HostId(hid.into()),
                        name: name.into(),
                        is_local,
                        protocol_version: 1,
                    },
                    online: true,
                    channel: if is_local {
                        HostChannel::LocalKernel
                    } else {
                        HostChannel::LanDirect
                    },
                    runtime: "test".into(),
                    active_runs: 0,
                    pending_requests: 0,
                    agents: vec![inst.clone()],
                    default_instance_id: Some("claude".into()),
                    relay_view: None,
                    pairing_view: None,
                    devices: vec![],
                    last_error: None,
                },
                projects: vec![],
                threads: vec![],
                worktrees: HashMap::new(),
                project_git_info: HashMap::new(),
                agents: vec![inst],
                default_instance_id: Some("claude".into()),
                default_model_id: None,
                fallback_notice: None,
                agent_defaults: Default::default(),
                relay_view: None,
                pairing_view: None,
                devices: vec![],
                host_status: crate::host_bridge::HostM3Status::default(),
                bots: Some(pigcode_protocol::BotListResult {
                    bots: Vec::new(),
                    estop: pigcode_protocol::BotEstopStatus::default(),
                }),
                bot_items: Some(Vec::new()),
                bot_channels: Some(Vec::new()),
                bot_pairings: Some(Vec::new()),
            }))
        };

        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1280.0, 820.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| {
            s.apply_bridge_event(make_hydration("host_a", "Local A", true, "GLM-A"));
            s.apply_bridge_event(make_hydration("host_b", "Remote B", false, "MiniMax-B"));
            // Composer stays on host_a while Settings switches to host_b.
            s.select_draft_host("host_a");
            s.select_settings_host("host_b".into(), "Remote B".into());
        });

        assert_eq!(rt.state.selected_host_id, "host_a");
        assert_eq!(rt.state.settings.active_host_id, "host_b");
        assert_eq!(
            rt.state.settings.agents[0].auth_summary.as_deref(),
            Some("MiniMax-B"),
            "Settings agents must mirror host_b immediately"
        );
        let inst_a = rt.state.composer_agent_options()[0].clone();
        assert_eq!(
            rt.state.resolve_effective_account_label(&inst_a).as_deref(),
            Some("GLM-A"),
            "Composer on host_a must resolve host_a's GLM-A, never bleeding host_b's MiniMax-B"
        );

        // Now switch Composer to host_b and Settings back to host_a; Composer must resolve MiniMax-B.
        rt.update(|s, _| {
            s.select_draft_host("host_b");
            s.select_settings_host("host_a".into(), "Local A".into());
        });
        let inst_b = rt.state.composer_agent_options()[0].clone();
        assert_eq!(
            rt.state.resolve_effective_account_label(&inst_b).as_deref(),
            Some("MiniMax-B"),
            "Composer on host_b must resolve host_b's MiniMax-B even when Settings views host_a"
        );
    }

    #[test]
    fn rfc06_per_instance_auth_flow_events_and_auto_collapse() {
        use crate::host_bridge::BridgeEvent;
        use pigcode_protocol::methods::AgentAuthLogoutResult;
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, HostId};

        let mut s = DesktopState::new_live();
        s.settings.active_host_id = "host_local".into();

        // 1. AwaitingCode keeps inline login panel open with auth_url and instructions message.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("antigravity-work".into()),
            login_session_id: Some("sess_agy_1".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_agy_1".into(),
                instance_id: "antigravity-work".into(),
                phase: AgentAuthPhase::AwaitingCode,
                auth_url: Some("https://accounts.google.com/o/oauth2/v2/auth?state=1".into()),
                user_code: None,
                message: Some("请在浏览器完成登录后粘贴授权码".into()),
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::AwaitingCode),
            "AwaitingCode should keep the inline auth panel open"
        );

        // 2. Succeeded transitions `agent_auth_flow` to Succeeded with success toast; dismiss clears it.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("antigravity-work".into()),
            login_session_id: Some("sess_agy_1".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_agy_1".into(),
                instance_id: "antigravity-work".into(),
                phase: AgentAuthPhase::Succeeded,
                auth_url: None,
                user_code: None,
                message: None,
                auth_state: Some(AgentAuthState::Authenticated),
                auth_summary: Some("已登录 Google 账号".into()),
            })),
        });
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Succeeded),
            "Succeeded should transition agent_auth_flow to Succeeded until dismissed"
        );
        assert!(
            s.toast_message
                .as_deref()
                .is_some_and(|m| m.contains("已完成登录")),
            "Succeeded should emit a success toast"
        );
        s.dismiss_agent_auth_flow();
        assert!(s.settings.agent_auth_flow.is_none());

        // 3. Failed keeps `agent_auth_flow` visible so user can inspect the error & retry.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("codex-work".into()),
            login_session_id: Some("sess_codex_2".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_codex_2".into(),
                instance_id: "codex-work".into(),
                phase: AgentAuthPhase::Failed,
                auth_url: None,
                user_code: None,
                message: Some("网络超时".into()),
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Failed),
            "Failed should keep agent_auth_flow visible so the user can retry"
        );

        // 4. Cancelled transitions `agent_auth_flow` to Cancelled until dismissed.
        s.apply_bridge_event(BridgeEvent::AgentAuthCancelled {
            host_id: HostId("host_local".into()),
            login_session_id: "sess_codex_2".into(),
            cancelled: true,
        });
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Cancelled)
        );
        s.dismiss_agent_auth_flow();
        assert!(s.settings.agent_auth_flow.is_none());

        // 5. Logout emits success toast and clears busy state.
        s.settings.agent_auth_busy_id = Some("antigravity-work".into());
        s.apply_bridge_event(BridgeEvent::AgentAuthLoggedOut {
            host_id: HostId("host_local".into()),
            instance_id: "antigravity-work".into(),
            result: Ok(AgentAuthLogoutResult {
                instance_id: "antigravity-work".into(),
                logged_out: true,
                auth_state: AgentAuthState::Unauthenticated,
                auth_summary: Some("未登录".into()),
            }),
        });
        assert!(s.settings.agent_auth_busy_id.is_none());
        assert!(
            s.toast_message
                .as_deref()
                .is_some_and(|m| m.contains("已退出登录"))
        );
    }

    #[test]
    fn rfc06_auth_respond_validation_error_reverts_to_awaiting_code_and_ignores_stale_poll_errors()
    {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, HostId};

        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut s = DesktopState::new_live();
        s.settings.active_host_id = "host_local".into();
        s.attach_host_bridge(bridge);

        // 1. Start live auth -> Host returns AwaitingCode with auth_url + sess_agy_1.
        s.start_agent_auth("antigravity-work");
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthStart { ref instance_id, .. }) if instance_id == "antigravity-work"
        ));
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("antigravity-work".into()),
            login_session_id: Some("sess_agy_1".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_agy_1".into(),
                instance_id: "antigravity-work".into(),
                phase: AgentAuthPhase::AwaitingCode,
                auth_url: Some("https://accounts.google.com/o/oauth2/v2/auth?state=xyz".into()),
                user_code: None,
                message: Some("请粘贴授权码".into()),
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });

        // 2. Submit a malformed code -> transitions to Verifying and emits AgentAuthRespond.
        s.settings
            .agent_auth_flow
            .as_mut()
            .unwrap()
            .code_input
            .replace_text("bad-code");
        s.submit_agent_auth_code();
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Verifying)
        );
        assert!(s.settings.agent_auth_flow.as_ref().unwrap().submitting);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthRespond { ref login_session_id, ref code, .. })
                if login_session_id == "sess_agy_1" && code == "bad-code"
        ));

        // 3. Host rejects malformed code with InvalidParams -> MUST revert to AwaitingCode so
        //    the user can fix the paste immediately without restarting OAuth.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: None,
            login_session_id: Some("sess_agy_1".into()),
            from_respond: true,
            result: Err("InvalidParams: authorization code format invalid".into()),
        });
        let flow = s.settings.agent_auth_flow.as_ref().unwrap();
        assert_eq!(
            flow.phase,
            AgentAuthPhase::AwaitingCode,
            "recoverable authRespond validation error must revert Verifying -> AwaitingCode"
        );
        assert!(!flow.submitting);
        assert!(flow.auth_url.is_some());
        assert!(
            flow.error
                .as_deref()
                .is_some_and(|e| e.contains("format invalid"))
        );

        // 4. Late poll error from an older session ID MUST be ignored and never clobber active flow.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: None,
            login_session_id: Some("sess_old_999".into()),
            from_respond: false,
            result: Err("stale poll timeout".into()),
        });
        let flow = s.settings.agent_auth_flow.as_ref().unwrap();
        assert_eq!(flow.phase, AgentAuthPhase::AwaitingCode);
        assert_eq!(flow.login_session_id, "sess_agy_1");
        assert!(
            flow.error
                .as_deref()
                .is_some_and(|e| e.contains("format invalid"))
        );

        // 5. Session-gone respond error (`not found`) MUST transition to Failed.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: None,
            login_session_id: Some("sess_agy_1".into()),
            from_respond: true,
            result: Err("login session not found".into()),
        });
        assert_eq!(
            s.settings.agent_auth_flow.as_ref().map(|f| f.phase),
            Some(AgentAuthPhase::Failed)
        );
    }

    #[test]
    fn rfc06_cancel_during_starting_cancels_late_host_session_and_never_resurrects() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, HostId};

        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut s = DesktopState::new_live();
        s.settings.active_host_id = "host_local".into();
        s.attach_host_bridge(bridge);

        // Case A: User clicks Cancel during `Starting` (login_session_id empty) and keeps panel open.
        s.start_agent_auth("antigravity-work");
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthStart { .. })
        ));
        assert!(
            s.settings
                .agent_auth_flow
                .as_ref()
                .unwrap()
                .login_session_id
                .is_empty()
        );
        s.cancel_agent_auth();
        let flow = s.settings.agent_auth_flow.as_ref().unwrap();
        assert_eq!(flow.phase, AgentAuthPhase::Cancelled);
        assert!(flow.cancel_requested);

        // Late `agent.authStart` returns `AwaitingCode` + `sess_late_1`:
        // MUST immediately dispatch `AgentAuthCancel` and NEVER resurrect to `AwaitingCode`.
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("antigravity-work".into()),
            login_session_id: Some("sess_late_1".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_late_1".into(),
                instance_id: "antigravity-work".into(),
                phase: AgentAuthPhase::AwaitingCode,
                auth_url: Some("https://accounts.google.com/o/oauth2/v2/auth?state=late".into()),
                user_code: None,
                message: None,
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });
        let flow = s.settings.agent_auth_flow.as_ref().unwrap();
        assert_eq!(
            flow.phase,
            AgentAuthPhase::Cancelled,
            "late authStart response after cancel must never resurrect AwaitingCode"
        );
        assert!(!flow.cancel_requested);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthCancel { ref login_session_id, .. }) if login_session_id == "sess_late_1"
        ));

        // Case B: User clicks Cancel AND Dismiss during `Starting` before Host responds.
        s.dismiss_agent_auth_flow();
        s.start_agent_auth("antigravity-work");
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthStart { .. })
        ));
        s.cancel_agent_auth();
        s.dismiss_agent_auth_flow();
        assert!(s.settings.agent_auth_flow.is_none());

        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("antigravity-work".into()),
            login_session_id: Some("sess_late_2".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_late_2".into(),
                instance_id: "antigravity-work".into(),
                phase: AgentAuthPhase::AwaitingCode,
                auth_url: Some("https://accounts.google.com/o/oauth2/v2/auth?state=late2".into()),
                user_code: None,
                message: None,
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });
        assert!(
            s.settings.agent_auth_flow.is_none(),
            "dismissed cancelled authStart must stay dismissed when late response arrives"
        );
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthCancel { ref login_session_id, .. }) if login_session_id == "sess_late_2"
        ));
    }

    #[test]
    fn rfc06_pending_auto_auth_cleared_and_unisolated_can_sign_out_stays_false() {
        use crate::host_bridge::{BridgeEvent, HostBridge};
        use crate::state::{AgentConfigItem, MultiInstanceProvider};
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, HostId};

        let (bridge, _cmd_rx) = HostBridge::mock_channel();
        let mut s = DesktopState::new_live();
        s.settings.active_host_id = "host_local".into();
        s.attach_host_bridge(bridge);

        // Legacy agent.configure still uses the pending_auto_auth marker.
        s.settings.agent_setup.legacy = true;
        // 1. Only the matching configuration failure clears the automatic sign-in marker.
        //    a subsequent `仅创建实例` explicitly overwrites it to None.
        s.select_new_instance_provider(MultiInstanceProvider::Antigravity);
        s.settings
            .new_instance_draft
            .display_name_edit
            .replace_text("AGY A");
        s.settings
            .new_instance_draft
            .instance_id_edit
            .replace_text("agy-a");
        s.save_new_agent_instance_with_auth(true);
        assert_eq!(
            s.settings.pending_auto_auth_instance_id.as_deref(),
            Some("agy-a")
        );
        for (host, instance) in [("another-host", "agy-a"), ("host_local", "another-id")] {
            s.apply_bridge_event(BridgeEvent::AgentConfigureFailed {
                host_id: HostId(host.into()),
                instance_id: Some(instance.into()),
                error: "other instance".into(),
            });
            assert_eq!(
                s.settings.pending_auto_auth_instance_id.as_deref(),
                Some("agy-a")
            );
        }
        s.apply_bridge_event(BridgeEvent::AgentConfigureFailed {
            host_id: HostId("host_local".into()),
            instance_id: Some("agy-a".into()),
            error: "configure failed".into(),
        });
        assert_eq!(s.settings.pending_auto_auth_instance_id, None);

        // Even without an intervening Error, saving with `start_auth_immediately = false` clears it.
        s.settings.pending_auto_auth_instance_id = Some("stale-id".into());
        s.select_new_instance_provider(MultiInstanceProvider::Antigravity);
        s.settings
            .new_instance_draft
            .display_name_edit
            .replace_text("AGY B");
        s.settings
            .new_instance_draft
            .instance_id_edit
            .replace_text("agy-b");
        s.save_new_agent_instance_with_auth(false);
        assert_eq!(s.settings.pending_auto_auth_instance_id, None);

        // 2. `AgentAuthPhase::Succeeded` must NOT set `can_sign_out = true` on un-isolated native
        //    instances (`config_dir` empty && `shadow_home` None), while isolated instances DO get it.
        let base_item = |id: &str, config_dir: &str| AgentConfigItem {
            driver_kind: None,
            id: id.into(),
            agent_id: "claude".into(),
            name: id.into(),
            installed: true,
            enabled: true,
            origin: None,
            version: None,
            status_message: None,
            auth_state: Some(AgentAuthState::Unauthenticated),
            auth_summary: None,
            can_sign_in: true,
            can_sign_out: false,
            accent_color: None,
            preset_id: None,
            registry_id: None,
            registry_version: None,
            custom_models: vec![],
            hidden_models: vec![],
            customized: false,
            resolved_binary_path: None,
            has_api_key: false,
            install_hint: None,
            binary_path: String::new(),
            config_dir: config_dir.into(),
            shadow_home: None,
            gcp_project: None,
            gcp_location: None,
            default_model_id: None,
            models: vec![],
            config_summary: None,
            version_info: None,
            usage_limits: None,
            local_usage: None,
        };
        s.settings.agents = vec![
            base_item("claude", ""),
            base_item("claude-work", "/tmp/claude-work"),
        ];

        for (iid, sid) in [("claude", "s1"), ("claude-work", "s2")] {
            s.settings.agent_auth_flow = None;
            s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
                host_id: HostId("host_local".into()),
                instance_id: Some(iid.into()),
                login_session_id: Some(sid.into()),
                from_respond: false,
                result: Ok(Box::new(AgentAuthStatusResult {
                    login_session_id: sid.into(),
                    instance_id: iid.into(),
                    phase: AgentAuthPhase::Succeeded,
                    auth_url: None,
                    user_code: None,
                    message: None,
                    auth_state: Some(AgentAuthState::Authenticated),
                    auth_summary: Some("已登录".into()),
                })),
            });
        }
        assert!(
            !s.settings.agents[0].can_sign_out,
            "un-isolated default claude must keep can_sign_out == false after Succeeded"
        );
        assert!(
            s.settings.agents[1].can_sign_out,
            "isolated claude-work must set can_sign_out == true after Succeeded"
        );
    }

    #[test]
    fn rfc06_dynamic_per_model_thinking_depth_follows_selected_model_and_legacy_normalization() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected key `{key}` in model picker"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Open Model Picker on Antigravity -> select `gemini-4-neon`: 5 stops (`默认`..`超高`).
        rt.update(|s, _| {
            s.agent_picker_open = true;
            s.model_picker_tab = "antigravity".into();
            s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
        });
        rt.frame(0.1);
        assert!(rt.find("model-effort-control").is_some());
        for k in [
            "model-effort-default",
            "model-effort-low",
            "model-effort-medium",
            "model-effort-high",
            "model-effort-xhigh",
        ] {
            assert!(
                rt.find(k).is_some(),
                "gemini-4-neon must render effort stop `{k}`"
            );
        }
        assert!(rt.find("model-effort-max").is_none());

        // Pick `xhigh` on `gemini-4-neon`.
        tap(&mut rt, "model-effort-xhigh");
        rt.frame(0.15);
        assert_eq!(rt.state.selected_effort.as_deref(), Some("xhigh"));
        assert_eq!(
            rt.state.effective_selected_effort().as_deref(),
            Some("xhigh")
        );

        // 2. Switch to `claude-opus-5-5`: stops become `[默认, 低, 中, 高]` (no `xhigh`), effort -> None.
        rt.update(|s, _| {
            s.select_composer_agent_keep_open("antigravity", Some("claude-opus-5-5".into()));
        });
        rt.frame(0.2);
        assert!(rt.find("model-effort-control").is_some());
        assert!(rt.find("model-effort-default").is_some());
        assert!(rt.find("model-effort-low").is_some());
        assert!(rt.find("model-effort-medium").is_some());
        assert!(rt.find("model-effort-high").is_some());
        assert!(
            rt.find("model-effort-xhigh").is_none(),
            "claude-opus-5-5 must not show xhigh"
        );
        assert_eq!(
            rt.state.selected_effort, None,
            "switching from xhigh to a 3-level model must reconcile selected_effort to None"
        );

        // 3. Switch to `gemini-pro-orchestrator`: hides `model-effort-control` completely & clears effort.
        rt.update(|s, _| {
            s.select_composer_agent_keep_open(
                "antigravity",
                Some("gemini-pro-orchestrator".into()),
            );
        });
        rt.frame(0.25);
        assert!(
            rt.find("model-effort-control").is_none(),
            "Orchestrator (Carbon) has no efforts and must omit model-effort-control"
        );
        assert_eq!(rt.state.selected_effort, None);
        assert_eq!(rt.state.effective_selected_effort(), None);

        // 4. Switch back to `gemini-4-neon`: restores saved `xhigh` preference!
        rt.update(|s, _| {
            s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon".into()));
        });
        rt.frame(0.3);
        assert_eq!(
            rt.state.selected_effort.as_deref(),
            Some("xhigh"),
            "returning to gemini-4-neon must restore saved xhigh preference"
        );
        assert!(rt.find("model-effort-xhigh").is_some());

        // 5. OpenCode varied per-model efforts: `deepseek/deepseek-v4-pro` vs `opencode/big-pickle`.
        rt.update(|s, _| {
            s.model_picker_tab = "opencode".into();
            s.select_composer_agent_keep_open("opencode", Some("deepseek/deepseek-v4-pro".into()));
        });
        rt.frame(0.35);
        assert!(rt.find("model-effort-none").is_some());
        assert!(rt.find("model-effort-low").is_some());
        assert!(rt.find("model-effort-high").is_some());
        assert!(rt.find("model-effort-max").is_some());
        assert!(rt.find("model-effort-medium").is_none());

        rt.update(|s, _| {
            s.select_composer_agent_keep_open("opencode", Some("opencode/big-pickle".into()));
        });
        rt.frame(0.4);
        assert!(rt.find("model-effort-control").is_none());
        assert_eq!(rt.state.selected_effort, None);

        // 6. Legacy leveled Antigravity ID (`gemini-4-neon-high`) normalizes to `gemini-4-neon` + `high`.
        rt.update(|s, _| {
            s.model_effort_prefs.clear();
            s.selected_effort = None;
            s.select_composer_agent_keep_open("antigravity", Some("gemini-4-neon-high".into()));
        });
        assert_eq!(
            rt.state.selected_model_id.as_deref(),
            Some("gemini-4-neon"),
            "legacy leveled ID must normalize to base family ID"
        );
        assert_eq!(
            rt.state.selected_effort.as_deref(),
            Some("high"),
            "legacy leveled ID must extract canonical effort level"
        );
    }

    #[test]
    fn t3mi_instance_badge_initials_and_multi_instance_creator_headless() {
        use crate::state::{AddAgentWizardStep, MultiInstanceProvider};
        use crate::ui::icons::{instance_badge_initials, should_show_instance_badge};
        use crate::ui::settings_agents::format_display_version;

        // 0. Clean version formatting (never `vopencode v2.4.4` or `vv1.5.23`).
        assert_eq!(
            format_display_version("opencode v2.4.4").as_deref(),
            Some("v2.4.4")
        );
        assert_eq!(
            format_display_version("2.1.335 (Claude Code)").as_deref(),
            Some("v2.1.335")
        );
        assert_eq!(
            format_display_version("v1.5.23").as_deref(),
            Some("v1.5.23")
        );
        assert_eq!(format_display_version("1.5.23").as_deref(), Some("v1.5.23"));
        assert_eq!(format_display_version("vv0.9.1").as_deref(), Some("v0.9.1"));
        assert_eq!(format_display_version("   "), None);

        // 1. Corner badge initials & show/hide predicate.
        assert_eq!(instance_badge_initials("Claude · GLM", "Claude Code"), "G");
        assert_eq!(instance_badge_initials("Claude Work", "Claude Code"), "W");
        assert_eq!(instance_badge_initials("OpenCode · 公司", "OpenCode"), "公");
        assert_eq!(
            instance_badge_initials("Antigravity · 个人", "Antigravity"),
            "个"
        );
        assert_eq!(instance_badge_initials("Codex 2", "Codex"), "2");

        assert!(!should_show_instance_badge(1, None));
        assert!(should_show_instance_badge(2, None));
        assert!(should_show_instance_badge(1, Some("#2563EB")));

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected key `{key}` in desktop UI"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 2. Zero Gemini CLI and zero `(ACP)` suffix in sample agents and registry.
        assert!(
            !rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id.contains("gemini") || a.name.contains("Gemini CLI")),
            "Gemini CLI must be removed from built-in sample agents"
        );
        assert!(
            !rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.name.contains("(ACP)")),
            "built-in Agent display names must never carry (ACP) suffix"
        );
        assert!(
            !rt.state
                .settings
                .acp_registry_entries
                .iter()
                .any(|e| e.name.contains("(ACP)") || e.id == "gemini-cli"),
            "sample registry entries must not contain Gemini CLI or (ACP) suffix"
        );

        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.select_agent_instance("opencode-company");
        });
        rt.frame(0.10);
        assert!(rt.find("agent-delete-opencode-company").is_some());
        assert!(rt.find("agent-detail-duplicate-opencode-company").is_none());

        // The existing sample contains opencode. Disabled records still reserve their ID.
        rt.update(|s, _| s.toggle_agent_enabled("opencode"));
        rt.frame(0.11);
        tap(&mut rt, "settings-add-agent-btn");
        rt.frame(0.12);
        tap(&mut rt, "new-instance-provider-opencode");
        rt.frame(0.13);
        tap(&mut rt, "wizard-next-btn");
        rt.frame(0.14);
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::Identity
        );
        assert_eq!(
            rt.state.settings.new_instance_draft.provider,
            MultiInstanceProvider::OpenCode
        );
        assert!(
            rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "opencode" && !a.enabled)
        );
        assert!(
            !rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "opencode-acp")
        );
        assert_eq!(
            rt.state.settings.new_instance_draft.display_name_edit.text,
            "OpenCode"
        );
        assert_eq!(
            rt.state.settings.new_instance_draft.instance_id_edit.text,
            "opencode_2"
        );
        assert!(rt.state.settings.new_instance_draft.accent_color.is_none());
        assert!(rt.find("add-agent-wizard-modal").is_some());
        assert!(rt.find("wizard-step-identity").is_some());
        assert!(rt.find("new-instance-identity-preview").is_some());
        assert!(rt.find("wizard-custom-id-input").is_some());

        // Breadcrumb click jumps back to Step 1 showing the host catalog.
        tap(&mut rt, "wizard-crumb-0");
        rt.frame(0.17);
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::SelectType
        );
        assert!(rt.find("new-instance-provider-claude").is_some());
        assert!(rt.find("new-instance-provider-antigravity").is_some());
        assert!(rt.find("new-instance-provider-opencode").is_some());
        assert!(rt.find("new-instance-provider-codex").is_some());
        assert!(
            rt.find("settings-acp-registry-group").is_none(),
            "More sources drawer must be collapsed by default on Step 1"
        );

        // Return to Step 2 and save the independent `opencode_2` instance.
        tap(&mut rt, "wizard-next-btn");
        rt.frame(0.18);
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::Identity
        );
        tap(&mut rt, "wizard-next-btn");
        rt.frame(0.19);
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::AuthConfig
        );
        tap(&mut rt, "new-instance-save");
        rt.frame(0.2);
        assert!(
            !rt.state.settings.add_agent_wizard.open,
            "completing OpenCode wizard must close modal"
        );
        assert!(
            rt.state
                .settings
                .agents
                .iter()
                .any(|a| a.id == "opencode_2" && a.name == "OpenCode"),
            "saving new multi-instance must add `opencode_2` alongside existing OpenCode instances"
        );

        // 5. Model Picker left rail renders corner-badged multi-instances and clean singletons.
        rt.update(|s, _| {
            s.toggle_agent_enabled("opencode");
            s.nav = crate::state::PrimaryNav::Home;
            s.agent_picker_open = true;
            s.model_picker_tab = "opencode".into();
            s.select_composer_agent_keep_open("opencode", Some("deepseek/deepseek-v4-pro".into()));
        });
        rt.frame(0.25);
        for k in [
            "model-rail-accent-claude",
            "model-rail-accent-claude-glm",
            "model-rail-accent-opencode",
            "model-rail-accent-opencode-company",
            "model-rail-accent-opencode_2",
        ] {
            assert!(
                rt.find(k).is_some(),
                "multi-instance rail item must render corner badge key `{k}`"
            );
        }
        assert!(
            rt.find("model-rail-accent-codex").is_none(),
            "single-instance Codex with no accent color must not show corner badge"
        );
        assert!(
            rt.find("model-rail-accent-antigravity").is_none(),
            "single-instance Antigravity with no accent color must not show corner badge"
        );
        for k in [
            "model-effort-default",
            "model-effort-none",
            "model-effort-low",
            "model-effort-high",
            "model-effort-max",
        ] {
            assert!(
                rt.find(k).is_some(),
                "OpenCode deepseek/deepseek-v4-pro must render effort stop `{k}`"
            );
        }

        // Switching to `opencode/big-pickle` hides the effort bar completely.
        rt.update(|s, _| {
            s.select_composer_agent_keep_open("opencode", Some("opencode/big-pickle".into()));
        });
        rt.frame(0.3);
        assert!(rt.find("model-effort-control").is_none());
    }

    #[test]
    fn t3_wizard_step4_close_cancels_live_auth_and_configure_error_reverts_to_step3() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use crate::state::{AddAgentWizardStep, MultiInstanceProvider};
        use pigcode_protocol::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, HostId};

        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut s = DesktopState::new_live();
        s.settings.active_host_id = "host_local".into();
        s.attach_host_bridge(bridge);

        // 1. Live Step 3 -> Step 4 (`添加并登录 Google`): if `agent.configure` returns an error,
        //    reverts cleanly to Step 3 (`AuthConfig`) preserving user draft and surfacing error.
        s.open_add_agent_wizard();
        // An older Host explicitly reports MethodNotFound for agent.catalog.
        let crate::host_bridge::BridgeCommand::AgentCatalog {
            host_id,
            request_id,
        } = cmd_rx.try_recv().unwrap()
        else {
            panic!("expected catalog")
        };
        s.apply_bridge_event(BridgeEvent::AgentCatalogLoaded {
            host_id,
            request_id,
            result: Ok(None),
        });
        s.select_new_instance_provider(MultiInstanceProvider::Antigravity);
        s.wizard_advance_from_select_type();
        s.settings
            .new_instance_draft
            .display_name_edit
            .replace_text("Antigravity · 办公");
        s.settings
            .new_instance_draft
            .instance_id_edit
            .replace_text("agy-office");
        s.wizard_advance_from_identity();
        s.save_new_agent_instance_with_auth(true);
        assert!(s.settings.add_agent_wizard.open);
        assert_eq!(
            s.settings.add_agent_wizard.step,
            AddAgentWizardStep::Authenticate
        );
        assert!(s.settings.add_agent_wizard.awaiting_creation);
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentConfigure { .. })
        ));

        s.apply_bridge_event(BridgeEvent::Error("other operation failed".into()));
        assert!(s.settings.add_agent_wizard.awaiting_creation);
        s.apply_bridge_event(BridgeEvent::AgentConfigureFailed {
            host_id: s.settings_target_host_id(),
            instance_id: Some("agy-office".into()),
            error: "disk full".into(),
        });
        assert!(s.settings.add_agent_wizard.open);
        assert_eq!(
            s.settings.add_agent_wizard.step,
            AddAgentWizardStep::AuthConfig
        );
        assert!(!s.settings.add_agent_wizard.awaiting_creation);
        assert_eq!(
            s.settings.new_instance_draft.display_name_edit.text,
            "Antigravity · 办公"
        );
        assert!(
            s.settings
                .new_instance_draft
                .error
                .as_deref()
                .is_some_and(|e| e.contains("disk full"))
        );

        // 2. Closing wizard during active Step 4 (`AwaitingCode`) cancels the Host session cleanly!
        s.settings.add_agent_wizard.step = AddAgentWizardStep::Authenticate;
        s.settings.add_agent_wizard.created_instance_id = Some("agy-office".into());
        s.start_agent_auth("agy-office");
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthStart { .. })
        ));
        s.apply_bridge_event(BridgeEvent::AgentAuthUpdated {
            host_id: HostId("host_local".into()),
            instance_id: Some("agy-office".into()),
            login_session_id: Some("sess_wiz_4".into()),
            from_respond: false,
            result: Ok(Box::new(AgentAuthStatusResult {
                login_session_id: "sess_wiz_4".into(),
                instance_id: "agy-office".into(),
                phase: AgentAuthPhase::AwaitingCode,
                auth_url: Some("https://accounts.google.com/o/oauth2/v2/auth?state=w4".into()),
                user_code: None,
                message: None,
                auth_state: Some(AgentAuthState::Unauthenticated),
                auth_summary: None,
            })),
        });
        s.close_add_agent_wizard();
        assert!(!s.settings.add_agent_wizard.open);
        assert!(s.settings.agent_auth_flow.is_none());
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentAuthCancel { ref login_session_id, .. }) if login_session_id == "sess_wiz_4"
        ));
    }

    #[test]
    fn t3_wizard_step4_no_duplicate_auth_strip_and_registry_guards_headless() {
        use crate::host_bridge::{BridgeEvent, HostBridge};
        use crate::state::AddAgentWizardStep;
        use pigcode_protocol::methods::AcpRegistryInstallResult;
        use pigcode_protocol::{
            AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult, AcpRegistryEntry,
            AgentInstanceOption, AgentInstanceOrigin, HostId,
        };

        // 1. Step 4 modal owns the auth flow: `"agent-auth-flow-panel"` must NOT mount in the
        //    background Detail pane, while `"agent-auth-code-input"` renders once inside
        //    `"wizard-step-authenticate"` with zero key collisions.
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 920.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| scene_wizard_step4_auth_agy_light(s));
        rt.frame(0.05);

        assert!(
            rt.find("wizard-step-authenticate").is_some(),
            "Step 4 wizard auth container should mount"
        );
        assert!(
            rt.find("agent-auth-flow-panel").is_none(),
            "background Detail pane must not mount duplicate agent-auth-flow-panel during Step 4"
        );
        assert!(
            rt.find("agent-auth-status-row").is_some(),
            "background Detail status row stays visible"
        );
        let elems = rt.elements();
        for key in [
            "agent-auth-code-input",
            "agent-auth-open-url-btn",
            "agent-auth-copy-url-btn",
            "agent-auth-submit-code-btn",
        ] {
            let count = elems
                .iter()
                .filter(|e| e.key.as_deref() == Some(key))
                .count();
            assert_eq!(
                count, 1,
                "Step 4 auth control `{key}` must mount exactly once (zero duplicate keys)"
            );
        }

        // The same Add entry provisions the Goose default and prepares a separate ACP instance.
        rt.update(|s, _| {
            let goose = pigcode_protocol::domain::DefaultAgentSlot::find("goose-acp").unwrap();
            s.close_add_agent_wizard();
            s.open_add_agent_wizard();
            s.wizard_add_optional_agent(goose);
            assert!(s.settings.agents.iter().any(|agent| agent.id == goose.id));
            s.open_add_agent_wizard();
            s.wizard_add_optional_agent(goose);
            assert_eq!(s.settings.custom_acp.command_edit.text, "goose");
            assert_eq!(s.settings.custom_acp.args_edit.text, "acp");
            assert_eq!(
                s.settings.custom_acp.preset_id.as_deref(),
                Some("goose-acp")
            );
            s.save_custom_acp_draft();
        });
        assert!(rt.state.settings.agents.iter().any(|agent| {
            agent.id != "goose-acp"
                && agent.preset_id.as_deref() == Some("goose-acp")
                && agent.origin == Some(AgentInstanceOrigin::Custom)
        }));

        // 3. Step 1 Official ACP Registry guards: unsupported & busy entries are no-ops,
        //    and live `AcpRegistryInstalled` closes the Step 1 wizard cleanly.
        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut live = DesktopState::new_live();
        live.settings.active_host_id = "host_local".into();
        live.attach_host_bridge(bridge);
        live.open_add_agent_wizard();
        // An older Host explicitly reports MethodNotFound for agent.catalog.
        let crate::host_bridge::BridgeCommand::AgentCatalog {
            host_id,
            request_id,
        } = cmd_rx.try_recv().unwrap()
        else {
            panic!("expected catalog")
        };
        live.apply_bridge_event(BridgeEvent::AgentCatalogLoaded {
            host_id,
            request_id,
            result: Ok(None),
        });
        live.settings.acp_registry_entries = vec![
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "unsupported-agent".into(),
                name: "Unsupported Agent".into(),
                version: String::new(),
                description: "No supported binary".into(),
                repository: None,
                homepage: None,
                distribution_kind: AcpDistributionKind::Unsupported,
                installed_instance_id: None,
                installed_version: None,
                update_available: false,
                local_cli_detected: false,
            },
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "goose".into(),
                name: "Goose".into(),
                version: "1.0.0".into(),
                description: "Goose ACP".into(),
                repository: None,
                homepage: None,
                distribution_kind: AcpDistributionKind::Binary,
                installed_instance_id: None,
                installed_version: None,
                update_available: false,
                local_cli_detected: false,
            },
        ];
        live.settings
            .acp_registry_installing_ids
            .insert("goose".into());

        live.wizard_pick_registry_entry("unsupported-agent");
        live.wizard_pick_registry_entry("goose");
        assert!(
            cmd_rx.try_recv().is_err(),
            "unsupported and busy registry entries must not dispatch AcpRegistryInstall"
        );
        assert!(live.settings.add_agent_wizard.open);
        assert_eq!(
            live.settings.add_agent_wizard.step,
            AddAgentWizardStep::SelectType
        );

        let installed_instance: AgentInstanceOption = serde_json::from_value(serde_json::json!({
            "id": "goose",
            "agentId": "goose",
            "displayName": "Goose",
            "available": true,
            "origin": "registry"
        }))
        .expect("deserialize installed registry AgentInstanceOption");
        live.apply_bridge_event(BridgeEvent::AcpRegistryInstalled {
            host_id: HostId("host_local".into()),
            registry_id: "goose".into(),
            result: Ok(Box::new(AcpRegistryInstallResult {
                instance: installed_instance,
                probe: AcpProbeResult {
                    ok: true,
                    latency_ms: 42,
                    protocol_version: Some("1".into()),
                    agent_name: Some("Goose".into()),
                    agent_version: Some("v1.0.0".into()),
                    capabilities: AcpProbeCapabilities::default(),
                    auth_methods: Vec::new(),
                    error: None,
                    stderr_tail: None,
                    probed_at_ms: 1,
                },
            })),
        });
        assert!(
            !live.settings.add_agent_wizard.open,
            "live AcpRegistryInstalled must close Step 1 wizard"
        );
        assert_eq!(
            live.settings.pending_select_agent_id.as_deref(),
            Some("goose")
        );
    }

    #[test]
    fn agent_version_control_dedup_batch_picker_and_bridge_events_headless() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use pigcode_protocol::methods::{AgentVersionCheckResult, AgentVersionUpdateResult};
        use pigcode_protocol::{AgentInstallMethod, AgentVersionInfo, AgentVersionStatus};
        use std::collections::BTreeMap;

        // 1. Sample/demo mode: `claude` and `claude-glm` share `/usr/local/bin/claude` +
        //    `@anthropic-ai/claude-code`, so deduplicated batch update MUST count them as `1`!
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 920.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| scene_version_control_update_light(s));
        rt.frame(0.05);

        assert_eq!(
            rt.state.dedup_updatable_agent_ids(),
            vec!["claude".to_owned()],
            "two Claude instances sharing one binary must deduplicate to 1 updateable runtime"
        );
        assert!(rt.find("settings-agents-update-all").is_some());
        assert!(rt.find("settings-agents-check-updates").is_some());
        assert!(rt.find("settings-agent-version-claude").is_some());
        assert!(rt.find("agent-version-update-btn").is_some());
        assert!(rt.find("agent-version-picker-trigger").is_some());
        assert!(rt.find("agent-version-target-input").is_some());
        assert!(rt.find("agent-version-switch-btn").is_some());

        // 2. Opening the `选择版本` dropdown popover lists recent releases; picking `2.1.328`
        //    populates `agent_version_target_input` and closes the popover cleanly.
        let (px, py) = rt
            .find("agent-version-picker-trigger")
            .expect("version picker trigger");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.1);
        assert!(rt.state.settings.agent_version_picker_open);
        assert!(rt.find("agent-version-picker-popover").is_some());
        assert!(rt.find("agent-version-opt-2.1.335").is_some());
        assert!(rt.find("agent-version-opt-2.1.328").is_some());

        let (ox, oy) = rt
            .find("agent-version-opt-2.1.328")
            .expect("version option 2.1.328");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.1);
        assert!(!rt.state.settings.agent_version_picker_open);
        assert_eq!(rt.state.settings.agent_version_target_input.text, "2.1.328");

        // 3. Clicking `切换` updates BOTH `claude` and sibling `claude-glm` to `2.1.328` and
        //    mounts the inline feedback notice strip.
        let (sx, sy) = rt.find("agent-version-switch-btn").expect("switch button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.1);
        for id in ["claude", "claude-glm"] {
            let item = rt
                .state
                .settings
                .agents
                .iter()
                .find(|a| a.id == id)
                .expect("claude sibling");
            assert_eq!(item.version.as_deref(), Some("2.1.328"));
            assert_eq!(
                item.version_info.as_ref().map(|v| v.status),
                Some(AgentVersionStatus::UpdateAvailable)
            );
        }
        assert!(rt.find("agent-version-notice-strip").is_some());

        // 4. Clicking `全部更新（1）` updates both siblings to `2.1.335` (`Current`), removing the
        //    `全部更新` button once 0 runtimes remain outdated.
        let (ux, uy) = rt
            .find("settings-agents-update-all")
            .expect("batch update button");
        rt.pointer_down(ux, uy);
        rt.pointer_up(ux, uy);
        rt.frame(0.1);
        assert!(rt.state.dedup_updatable_agent_ids().is_empty());
        assert!(rt.find("settings-agents-update-all").is_none());
        assert_eq!(
            rt.state
                .settings
                .agents
                .iter()
                .find(|a| a.id == "claude-glm")
                .and_then(|a| a.version.as_deref()),
            Some("2.1.335")
        );

        // 5. Live mode bridge integration: store persistence across sync_from_store(), passive
        //    first-open check & error retry, AgentVersionsChecked, deduplicated batch update,
        //    busy submit guard, AgentVersionUpdated (Ok & Err), popover resets, and host-switch.
        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut live = DesktopState::new_live();
        live.attach_host_bridge(bridge);
        live.store = DesktopState::default().store;
        let local_host_id = live
            .store
            .host_slots()
            .find(|slot| slot.summary.is_local)
            .expect("sample store local host")
            .summary
            .id
            .clone();
        live.local_host_id = Some(local_host_id.clone());
        live.settings.active_host_id = local_host_id.0.clone();
        live.sync_from_store();

        // Single-instance check MUST NOT mark host as passively checked.
        live.check_agent_versions(Some("claude"), true);
        let mut saw_single_check = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentVersionCheck {
                    instance_id: Some(ref iid),
                    force_refresh: true,
                    ..
                } if iid == "claude"
            ) {
                saw_single_check = true;
            }
        }
        assert!(saw_single_check);
        assert!(
            !live
                .settings
                .agent_version_checked_hosts
                .contains(&local_host_id.0),
            "single-instance check must not suppress passive full-host check"
        );
        live.settings.agent_version_checking_ids.clear();

        // Opening Settings -> Agents triggers passive check (force_refresh: false).
        live.open_settings(SettingsSection::Agents);
        let mut saw_passive_check = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentVersionCheck {
                    instance_id: None,
                    force_refresh: false,
                    ..
                }
            ) {
                saw_passive_check = true;
            }
        }
        assert!(
            saw_passive_check,
            "first open of Agents settings must trigger passive non-forced version check"
        );
        assert!(live.settings.agent_version_checking);

        // If the passive full-host check fails (e.g. transient offline), host is unmarked so
        // re-opening Settings -> Agents retries cleanly.
        live.apply_bridge_event(BridgeEvent::AgentVersionsChecked {
            force_refresh: false,
            host_id: local_host_id.clone(),
            instance_id: None,
            result: Err("host offline".into()),
        });
        assert!(!live.settings.agent_version_checking);
        assert!(
            !live
                .settings
                .agent_version_checked_hosts
                .contains(&local_host_id.0),
            "failed passive check must unmark host so re-opening retries"
        );
        live.open_settings(SettingsSection::Agents);
        let mut saw_retry_check = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentVersionCheck {
                    instance_id: None,
                    force_refresh: false,
                    ..
                }
            ) {
                saw_retry_check = true;
            }
        }
        assert!(saw_retry_check, "re-opening Agents after error must retry");

        // Hydrate AgentVersionsChecked for both Claude siblings and verify sync_from_store()
        // preserves version_info & available_versions (persisted into self.store).
        let outdated_info = AgentVersionInfo {
            current_version: Some("2.1.330".into()),
            latest_version: Some("2.1.335".into()),
            status: AgentVersionStatus::UpdateAvailable,
            install_method: AgentInstallMethod::BunGlobal,
            install_method_label: Some("Bun 全局".into()),
            package_name: Some("@anthropic-ai/claude-code".into()),
            can_update: true,
            supports_version_pinning: true,
            available_versions: vec!["2.1.335".into(), "2.1.330".into()],
            update_command: Some("bun add -g @anthropic-ai/claude-code@latest".into()),
            checked_at_ms: Some(1000),
            message: None,
        };
        let mut versions = BTreeMap::new();
        versions.insert("claude".into(), outdated_info.clone());
        versions.insert("claude-glm".into(), outdated_info);
        live.apply_bridge_event(BridgeEvent::AgentVersionsChecked {
            force_refresh: false,
            host_id: local_host_id.clone(),
            instance_id: None,
            result: Ok(AgentVersionCheckResult {
                versions,
                checked_at_ms: 1000,
            }),
        });
        assert!(!live.settings.agent_version_checking);
        live.sync_from_store();
        assert_eq!(
            live.dedup_updatable_agent_ids(),
            vec!["claude".to_owned()],
            "sync_from_store() must preserve checked version_info"
        );
        assert_eq!(
            live.settings
                .agents
                .iter()
                .find(|a| a.id == "claude")
                .and_then(|a| a.version_info.as_ref())
                .map(|v| v.available_versions.len()),
            Some(2)
        );

        // Re-opening Settings -> Agents on the same host does NOT re-trigger passive check.
        live.open_settings(SettingsSection::Agents);
        while let Ok(cmd) = cmd_rx.try_recv() {
            assert!(
                !matches!(cmd, BridgeCommand::AgentVersionCheck { .. }),
                "passive check must run only once per host after success"
            );
        }

        // Batch update dispatches ONE AgentVersionUpdate command for both shared Claude instances.
        live.update_all_outdated_agents();
        assert!(live.settings.agent_version_batch_updating);
        let mut update_cmds = 0usize;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentVersionUpdate {
                    ref instance_id,
                    target_version: None,
                    ..
                } if instance_id == "claude"
            ) {
                update_cmds += 1;
            }
        }
        assert_eq!(update_cmds, 1);
        let glm = live
            .settings
            .agents
            .iter()
            .find(|a| a.id == "claude-glm")
            .expect("claude-glm");
        assert!(
            live.is_agent_version_updating(glm),
            "sibling sharing runtime must report updating state"
        );

        // Clicking `切换中…` with empty target input while updating must NOT flash an error notice.
        live.settings.agent_version_target_input.replace_text("");
        live.submit_agent_version_target("claude");
        assert!(
            !live.settings.agent_version_notices.contains_key("claude"),
            "busy submit_agent_version_target must be a silent no-op"
        );

        // AgentVersionUpdated(Ok) updates both siblings in settings & store (survives sync_from_store()).
        let updated_info = AgentVersionInfo {
            current_version: Some("2.1.335".into()),
            latest_version: Some("2.1.335".into()),
            status: AgentVersionStatus::Current,
            install_method: AgentInstallMethod::BunGlobal,
            install_method_label: Some("Bun 全局".into()),
            package_name: Some("@anthropic-ai/claude-code".into()),
            can_update: true,
            supports_version_pinning: true,
            available_versions: vec!["2.1.335".into(), "2.1.330".into()],
            update_command: Some("bun add -g @anthropic-ai/claude-code@latest".into()),
            checked_at_ms: Some(2000),
            message: None,
        };
        live.apply_bridge_event(BridgeEvent::AgentVersionUpdated {
            host_id: local_host_id.clone(),
            instance_id: "claude".into(),
            target_version: None,
            result: Ok(Box::new(AgentVersionUpdateResult {
                instance_id: "claude".into(),
                previous_version: Some("2.1.330".into()),
                current_version: Some("2.1.335".into()),
                updated: true,
                message: "已从 v2.1.330 更新至 v2.1.335".into(),
                version_info: updated_info,
            })),
        });
        assert!(!live.settings.agent_version_batch_updating);
        assert!(live.settings.agent_version_updating_ids.is_empty());
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentRefresh { .. })
        ));
        live.sync_from_store();
        assert_eq!(
            live.settings
                .agents
                .iter()
                .find(|a| a.id == "claude-glm")
                .and_then(|a| a.version.as_deref()),
            Some("2.1.335"),
            "updated sibling version must persist across sync_from_store()"
        );
        assert!(live.dedup_updatable_agent_ids().is_empty());

        // Switching sections or opening the Add wizard resets agent_version_picker_open.
        live.settings.agent_version_picker_open = true;
        live.open_settings(SettingsSection::General);
        assert!(!live.settings.agent_version_picker_open);
        live.open_settings(SettingsSection::Agents);
        live.settings.agent_version_picker_open = true;
        live.open_add_agent_wizard();
        assert!(!live.settings.agent_version_picker_open);
        live.close_add_agent_wizard();

        // Drain any background section-refresh commands emitted by switching to General/Agents above.
        while cmd_rx.try_recv().is_ok() {}

        // AgentVersionUpdated(Err) records error notice cleanly and clears updating flag.
        live.update_agent_version("claude", Some("9.9.9".into()));
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(BridgeCommand::AgentVersionUpdate {
                ref instance_id,
                target_version: Some(ref ver),
                ..
            }) if instance_id == "claude" && ver == "9.9.9"
        ));
        live.apply_bridge_event(BridgeEvent::AgentVersionUpdated {
            host_id: local_host_id,
            instance_id: "claude".into(),
            target_version: Some("9.9.9".into()),
            result: Err("version 9.9.9 not found".into()),
        });
        assert!(live.settings.agent_version_updating_ids.is_empty());
        assert_eq!(
            live.settings.agent_version_notices.get("claude"),
            Some(&(true, "version 9.9.9 not found".to_owned()))
        );

        // Host switch resets transient version UI state cleanly.
        live.settings.agent_version_picker_open = true;
        live.settings
            .agent_version_target_input
            .replace_text("2.1.330");
        live.select_settings_host("host_remote".into(), "Remote".into());
        assert!(!live.settings.agent_version_picker_open);
        assert!(live.settings.agent_version_target_input.text.is_empty());
        assert!(live.settings.agent_version_notices.is_empty());
        assert!(live.settings.agent_version_updating_ids.is_empty());
    }

    #[test]
    fn quota_notice_keeps_its_actions_below_the_message_in_a_narrow_chat() {
        let mut state = DesktopState::default();
        scene_wave13_workbench_newtab_light(&mut state);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
        rt.frame(0.0);
        rt.settle_all();
        let (message, _) = rt.presented("composer-quota-banner-message").unwrap();
        let (action, _) = rt.presented("composer-quota-switch-btn").unwrap();
        assert!(
            message[1] + message[3] <= action[1] + 1.0,
            "message {message:?}, action {action:?}"
        );
    }

    #[test]
    fn agent_usage_limits_persistence_and_composer_quota_banner_headless() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use crate::ui::settings_agents::{
            format_compact_tokens, format_cost_usd, format_remaining_percent,
            format_reset_countdown,
        };
        use pigcode_protocol::methods::AgentUsageCheckResult;
        use pigcode_protocol::{
            AgentInstanceUsageSnapshot, AgentLocalUsageSummary, AgentModelUsageSummary,
            AgentUsageLimits, AgentUsageWindow, AgentUsageWindowKind,
        };
        use std::collections::BTreeMap;

        // 1. Formatting helpers produce clean Chinese/compact output.
        assert_eq!(format_remaining_percent(96.0), "4%");
        assert_eq!(format_remaining_percent(95.5), "4.5%");
        assert_eq!(format_compact_tokens(950), "950");
        assert_eq!(format_compact_tokens(12_400), "12.4K");
        assert_eq!(format_compact_tokens(1_852_400), "1.85M");
        assert_eq!(format_cost_usd(1.42), "$1.42");
        assert_eq!(format_cost_usd(0.004), "<$0.01");
        assert_eq!(format_reset_countdown(1000, 1000), None);
        assert_eq!(
            format_reset_countdown(1_000_000 + 18 * 60_000, 1_000_000).as_deref(),
            Some("18 分钟后重置")
        );
        assert_eq!(
            format_reset_countdown(1_000_000 + (4 * 60 + 22) * 60_000, 1_000_000).as_deref(),
            Some("4 小时 22 分钟后重置")
        );
        assert_eq!(
            format_reset_countdown(1_000_000 + (4 * 24 + 5) * 3_600_000, 1_000_000).as_deref(),
            Some("4 天 5 小时后重置")
        );

        // 2. Dedicated Usage page renders multi-window remaining-quota overview, Hero KPIs,
        //    trend chart & detail tabs, while old `settings-agent-usage-*` is gone from Settings -> Agent.
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 920.0),
            Env::new(false, 2.0),
        );
        rt.update(|s, _| {
            s.open_settings(SettingsSection::Agents);
            s.select_agent_instance("antigravity");
        });
        rt.frame(0.05);
        assert!(
            rt.find("settings-agent-usage-antigravity").is_none(),
            "old usage section must be completely removed from Settings -> Agent"
        );
        assert!(
            rt.find("rail-nav-usage").is_some(),
            "bottom-rail remaining-quota ring must be mounted above Settings"
        );

        let (ux, uy) = rt.find("rail-nav-usage").expect("rail usage ring button");
        rt.pointer_down(ux, uy);
        rt.pointer_up(ux, uy);
        rt.frame(0.05);
        assert_eq!(rt.state.nav, PrimaryNav::Usage);
        assert_eq!(rt.state.usage.top_tab, crate::state::UsageTopTab::Quotas);

        // Verify `账号额度` precedes `用量分析` in the top segmented switcher.
        let (qtx, _) = rt.find("usage-top-tab-quotas").expect("quotas top tab");
        let (atx, _) = rt
            .find("usage-top-tab-analytics")
            .expect("analytics top tab");
        assert!(
            qtx < atx,
            "Quotas tab ({qtx}) must sit before Analytics tab ({atx})"
        );
        assert!(rt.find("usage-remaining-quota-section").is_some());
        assert!(rt.find("usage-quota-account-rail").is_some());
        assert!(rt.find("usage-quota-cockpit").is_some());
        assert!(rt.find("usage-quota-gauge-claude").is_some());

        // Switch to Antigravity in the left account rail -> grouped model pools appear and
        // clicking a window focuses it inside the radial gauge.
        let (agx, agy) = rt
            .find("usage-quota-account-antigravity")
            .expect("antigravity account rail item");
        rt.pointer_down(agx, agy);
        rt.pointer_up(agx, agy);
        rt.frame(0.05);
        assert_eq!(
            rt.state.usage.selected_quota_instance_id.as_deref(),
            Some("antigravity")
        );
        let (gwx, gwy) = rt
            .find("usage-win-antigravity-gemini-5h")
            .expect("antigravity gemini 5h window");
        rt.pointer_down(gwx, gwy);
        rt.pointer_up(gwx, gwy);
        rt.frame(0.05);
        assert_eq!(
            rt.state.usage.selected_quota_window_id.as_deref(),
            Some("gemini-5h")
        );

        // Switch to OpenCode in the left account rail -> pin to bottom-rail ring and verify.
        let (ocx, ocy) = rt
            .find("usage-quota-account-opencode")
            .expect("opencode account rail item");
        rt.pointer_down(ocx, ocy);
        rt.pointer_up(ocx, ocy);
        rt.frame(0.05);
        assert!(rt.find("usage-win-opencode-go_rolling").is_some());

        let (px, py) = rt
            .find("usage-pin-ring-opencode")
            .expect("pin opencode to ring");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.05);
        assert_eq!(rt.state.usage_ring_instance_id.as_deref(), Some("opencode"));
        let ring = rt.state.resolve_usage_ring_state();
        assert!(!ring.is_auto);
        assert_eq!(ring.instance_id.as_deref(), Some("opencode"));
        assert!(ring.remaining_pct.is_some());

        // Drill down into「用量分析」pre-filtered to OpenCode, then switch back to All brands.
        let (dx, dy) = rt
            .find("usage-quota-open-analytics")
            .expect("open instance analytics shortcut");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.05);
        assert_eq!(rt.state.usage.top_tab, crate::state::UsageTopTab::Analytics);
        assert_eq!(rt.state.usage.instance_filter.as_deref(), Some("opencode"));
        let (allx, ally) = rt.find("usage-brand-all").expect("all brands icon filter");
        rt.pointer_down(allx, ally);
        rt.pointer_up(allx, ally);
        rt.frame(0.10);
        assert!(rt.find("usage-filter-bar").is_some());
        assert!(rt.find("usage-brand-filter").is_some());
        assert!(rt.find("usage-brand-all").is_some());
        assert!(rt.find("usage-brand-antigravity").is_some());
        assert!(rt.find("usage-brand-claude").is_some());
        assert!(rt.find("usage-hero-kpi-strip").is_some());
        assert!(rt.find("usage-trend-chart-block").is_some());
        assert!(rt.find("usage-detail-section").is_some());
        assert!(rt.find("usage-refresh-btn").is_some());
        assert!(rt.find("usage-date-range-trigger").is_some());

        // Click first request row -> opens right-hand Master-Detail drawer, ArrowDown steps, Esc closes.
        let (rx, ry) = rt.find("usage-log-row-0").expect("first usage request row");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.15);
        assert!(
            rt.find("usage-detail-drawer").is_some(),
            "clicking a request row must open the right-hand detail drawer"
        );
        let first_id = rt.state.usage.selected_log_id.clone();
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Down), tx));
        });
        rt.frame(0.20);
        assert_ne!(
            rt.state.usage.selected_log_id, first_id,
            "ArrowDown must step to the next request inside the detail drawer"
        );
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.25);
        assert!(
            rt.find("usage-detail-drawer").is_none(),
            "Escape must dismiss the detail drawer"
        );

        // Open custom calendar date-range popover and dismiss with Escape.
        let (dx, dy) = rt
            .find("usage-date-range-trigger")
            .expect("date range trigger");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.30);
        assert!(rt.find("usage-date-picker-popover").is_some());
        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(0.35);
        assert!(rt.find("usage-date-picker-popover").is_none());

        // 2b. ThreadDetails renders compact remaining-quota block and clicking jumps to Usage page.
        rt.update(|s, _| scene_usage_thread_details_light(s));
        rt.frame(0.08);
        assert!(rt.find("details-remaining-quota-section").is_some());
        assert!(rt.find("details-quota-win-five_hour").is_some());
        let (qx, qy) = rt
            .find("details-remaining-quota-section")
            .expect("ThreadDetails remaining quota block");
        rt.pointer_down(qx, qy);
        rt.pointer_up(qx, qy);
        rt.frame(0.05);
        assert_eq!(
            rt.state.nav,
            PrimaryNav::Usage,
            "clicking ThreadDetails remaining quota must jump directly to Usage page"
        );

        // 2c. Settings -> General mounts the flat hairline `默认 Agent 与回退` group.
        rt.update(|s, _| scene_settings_general_defaults_light(s));
        rt.frame(0.05);
        assert!(rt.find("general-agent-defaults-group").is_some());
        assert!(rt.find("general-default-agent-dd").is_some());
        assert!(rt.find("general-fallback-agent-dd").is_some());

        // 3. Composer quota warning banner mounts when `Claude Code` is >= 95% used,
        //    offers 1-click switch to healthy sibling `Claude · GLM`, and hides on switch/dismiss.
        rt.update(|s, _| scene_usage_composer_banner_light(s));
        rt.frame(0.1);
        assert!(rt.find("composer-quota-banner").is_some());
        assert!(rt.find("composer-quota-switch-btn").is_some());
        assert!(rt.find("composer-quota-dismiss-btn").is_some());

        let (sx, sy) = rt
            .find("composer-quota-switch-btn")
            .expect("quota switch button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.1);
        assert_eq!(
            rt.state.selected_instance_id.as_deref(),
            Some("claude-glm"),
            "1-click quota banner button must switch composer to healthy sibling"
        );
        assert!(
            rt.find("composer-quota-banner").is_none(),
            "switching to healthy sibling must clear quota warning banner"
        );

        // Switch back to exhausted `claude`, then click dismiss `×` -> banner stays hidden.
        rt.update(|s, _| s.select_composer_agent("claude", None));
        rt.frame(0.1);
        assert!(rt.find("composer-quota-banner").is_some());
        let (dx, dy) = rt
            .find("composer-quota-dismiss-btn")
            .expect("quota dismiss button");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.1);
        assert!(
            rt.state
                .settings
                .composer_quota_banner_dismissed_key
                .is_some()
        );
        assert!(rt.find("composer-quota-banner").is_none());

        // 4. Live mode bridge integration: store persistence across sync_from_store(),
        //    passive check host tracking & error unmarking, and host-switch cleanup.
        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut live = DesktopState::new_live();
        live.attach_host_bridge(bridge);
        live.store = DesktopState::default().store;
        let local_host_id = live
            .store
            .host_slots()
            .find(|slot| slot.summary.is_local)
            .expect("sample store local host")
            .summary
            .id
            .clone();
        if let Some(slot) = live.store.host_slot_mut(&local_host_id) {
            for a in &mut slot.agents {
                a.usage_limits = None;
            }
        }
        live.local_host_id = Some(local_host_id.clone());
        live.selected_host_id = local_host_id.0.clone();
        live.settings.active_host_id = local_host_id.0.clone();
        live.sync_from_store();

        // Single-instance check MUST NOT mark host in `agent_usage_checked_hosts`.
        live.check_agent_usage(Some("claude"), true);
        let mut saw_single_usage_check = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentUsageCheck {
                    instance_id: Some(ref iid),
                    force_refresh: true,
                    ..
                } if iid == "claude"
            ) {
                saw_single_usage_check = true;
            }
        }
        assert!(saw_single_usage_check);
        assert!(
            !live
                .settings
                .agent_usage_checked_hosts
                .contains(&local_host_id.0),
            "single-instance usage check must not suppress passive full-host check"
        );
        live.settings.agent_usage_checking_ids.clear();

        // First open of Settings -> Agents triggers passive non-forced usage check.
        live.open_settings(SettingsSection::Agents);
        let mut saw_passive_usage = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentUsageCheck {
                    instance_id: None,
                    force_refresh: false,
                    ..
                }
            ) {
                saw_passive_usage = true;
            }
        }
        assert!(saw_passive_usage);
        assert!(live.settings.agent_usage_checking);

        // Error on full-host check unmarks host so re-opening Settings retries cleanly.
        live.apply_bridge_event(BridgeEvent::AgentUsageChecked {
            force_refresh: false,
            host_id: local_host_id.clone(),
            instance_id: None,
            result: Err("temporary network failure".into()),
        });
        assert!(!live.settings.agent_usage_checking);
        assert!(
            !live
                .settings
                .agent_usage_checked_hosts
                .contains(&local_host_id.0),
            "failed passive usage check must unmark host so re-opening retries"
        );
        live.open_settings(SettingsSection::Agents);
        let mut saw_retry_usage = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(
                cmd,
                BridgeCommand::AgentUsageCheck {
                    instance_id: None,
                    force_refresh: false,
                    ..
                }
            ) {
                saw_retry_usage = true;
            }
        }
        assert!(saw_retry_usage, "re-opening Agents after error must retry");

        // Hydrate AgentUsageChecked(Ok) and verify BOTH usage_limits and local_usage survive
        // sync_from_store() AND feed active_composer_quota_warning().
        let now = crate::state::now_unix_ms();
        let mut usage_map = BTreeMap::new();
        usage_map.insert(
            "claude".into(),
            AgentInstanceUsageSnapshot {
                instance_id: "claude".into(),
                limits: AgentUsageLimits {
                    checked_at_ms: now,
                    windows: vec![AgentUsageWindow {
                        id: "five_hour".into(),
                        kind: AgentUsageWindowKind::Session,
                        label: "5 小时会话".into(),
                        used_percent: 97.0,
                        resets_at_ms: Some(now + 45 * 60_000),
                        window_duration_mins: Some(300),
                    }],
                    plan: Some("Max".into()),
                    unavailable_reason: None,
                    message: None,
                },
                local_usage: AgentLocalUsageSummary {
                    today_tokens: 54_000,
                    week_tokens: 210_000,
                    total_tokens: 900_000,
                    today_input_tokens: 40_000,
                    today_output_tokens: 14_000,
                    today_cached_tokens: 6_000,
                    today_cost_usd: Some(0.84),
                    week_cost_usd: Some(3.20),
                    total_cost_usd: Some(11.50),
                    today_turns: 7,
                    week_turns: 29,
                    by_model: vec![AgentModelUsageSummary {
                        model_id: "claude-sonnet-4-5".into(),
                        total_tokens: 900_000,
                        cost_usd: Some(11.50),
                        turns: 29,
                    }],
                },
            },
        );
        live.apply_bridge_event(BridgeEvent::AgentUsageChecked {
            force_refresh: false,
            host_id: local_host_id.clone(),
            instance_id: None,
            result: Ok(AgentUsageCheckResult {
                usage: usage_map,
                checked_at_ms: now,
            }),
        });
        assert!(!live.settings.agent_usage_checking);
        live.sync_from_store();
        let claude_after = live
            .settings
            .agents
            .iter()
            .find(|a| a.id == "claude")
            .expect("claude after sync");
        assert_eq!(
            claude_after
                .usage_limits
                .as_ref()
                .and_then(|l| l.plan.as_deref()),
            Some("Max"),
            "checked usage_limits must survive sync_from_store()"
        );
        assert_eq!(
            claude_after.local_usage.as_ref().map(|u| u.today_tokens),
            Some(54_000),
            "checked local_usage must survive sync_from_store()"
        );
        live.select_composer_agent("claude", None);
        let warn = live
            .active_composer_quota_warning()
            .expect("live exhausted Claude must produce composer quota warning");
        assert_eq!(
            warn.switch_target,
            Some(("claude-glm".into(), "Claude · GLM".into()))
        );

        // Transient `ProbeFailed` (with empty windows) must preserve prior valid quota bars in
        // both store and settings across `sync_from_store()`, record the error message, and toast
        // `查询额度失败：…` on single-instance refresh.
        let mut failed_map = BTreeMap::new();
        failed_map.insert(
            "claude".into(),
            AgentInstanceUsageSnapshot {
                instance_id: "claude".into(),
                limits: AgentUsageLimits {
                    checked_at_ms: now + 60_000,
                    windows: Vec::new(),
                    plan: None,
                    unavailable_reason: Some(
                        pigcode_protocol::AgentUsageUnavailableReason::ProbeFailed,
                    ),
                    message: Some("CLI probe timeout".into()),
                },
                local_usage: AgentLocalUsageSummary {
                    today_tokens: 55_000,
                    ..AgentLocalUsageSummary::default()
                },
            },
        );
        live.apply_bridge_event(BridgeEvent::AgentUsageChecked {
            force_refresh: true,
            host_id: local_host_id.clone(),
            instance_id: Some("claude".into()),
            result: Ok(AgentUsageCheckResult {
                usage: failed_map,
                checked_at_ms: now + 60_000,
            }),
        });
        assert_eq!(
            live.settings
                .agent_usage_errors
                .get("claude")
                .map(String::as_str),
            Some("CLI probe timeout")
        );
        assert!(
            live.toast_message
                .as_deref()
                .is_some_and(|m| m.contains("查询额度失败：CLI probe timeout")),
            "single-instance ProbeFailed must toast failure rather than success"
        );
        live.sync_from_store();
        let claude_after_fail = live
            .settings
            .agents
            .iter()
            .find(|a| a.id == "claude")
            .expect("claude after ProbeFailed sync");
        assert_eq!(
            claude_after_fail
                .usage_limits
                .as_ref()
                .map(|l| l.windows.len()),
            Some(1),
            "transient ProbeFailed must preserve prior non-empty quota windows across sync_from_store()"
        );
        assert_eq!(
            claude_after_fail
                .local_usage
                .as_ref()
                .map(|u| u.today_tokens),
            Some(55_000)
        );

        // Already-reset windows (`resets_at_ms <= now`) must NOT trigger the Composer banner.
        if let Some(slot) = live.store.host_slot_mut(&local_host_id)
            && let Some(opt) = slot.agents.iter_mut().find(|a| a.id == "claude")
            && let Some(lim) = opt.usage_limits.as_mut()
            && let Some(win) = lim.windows.first_mut()
        {
            win.resets_at_ms = Some(now - 60_000);
        }
        assert!(
            live.active_composer_quota_warning().is_none(),
            "expired quota window whose resets_at_ms already passed must suppress composer banner"
        );

        // Host switch resets transient usage checking/error flags cleanly.
        live.settings
            .agent_usage_errors
            .insert("claude".into(), "probe error".into());
        live.settings.agent_usage_checking = true;
        live.select_settings_host("host_remote".into(), "Remote".into());
        assert!(!live.settings.agent_usage_checking);
        assert!(live.settings.agent_usage_checking_ids.is_empty());
        assert!(live.settings.agent_usage_errors.is_empty());
    }

    #[test]
    fn onboarding_three_step_wizard_transitions_and_auto_skip_when_projects_exist() {
        use crate::host_bridge::{BridgeCommand, DesktopUiPrefs};
        use crate::state::{OnboardingStep, ProjectUiItem};

        // 1. Fresh live user with zero projects auto-opens Onboarding on Welcome step.
        let (bridge_empty, mut cmd_rx_empty) = HostBridge::mock_channel();
        let mut fresh = DesktopState::new_live();
        fresh.host_bridge = Some(bridge_empty);
        assert!(!fresh.onboarding.open);
        assert!(!fresh.settings.onboarding_completed);

        fresh.evaluate_startup_onboarding_and_updates();
        assert!(
            fresh.onboarding.open,
            "fresh user with 0 projects must see onboarding"
        );
        assert_eq!(fresh.onboarding.step, OnboardingStep::Welcome);

        // Render all 3 steps headlessly and verify transitions + breadcrumb jump + completion.
        let mut rt = Runtime::new(fresh, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);
        assert!(rt.find("onboarding-modal").is_some());
        assert!(rt.find("onboarding-step-welcome").is_some());

        rt.update(|s, _| s.onboarding_next());
        rt.frame(0.016);
        assert_eq!(rt.state.onboarding.step, OnboardingStep::SetupAgent);
        assert!(rt.find("onboarding-step-agent").is_some());

        rt.update(|s, _| s.onboarding_next());
        rt.frame(0.032);
        assert_eq!(rt.state.onboarding.step, OnboardingStep::AddProject);
        assert!(rt.find("onboarding-step-project").is_some());

        // Step back and jump directly via breadcrumb.
        rt.update(|s, _| s.onboarding_prev());
        assert_eq!(rt.state.onboarding.step, OnboardingStep::SetupAgent);
        rt.update(|s, _| s.onboarding_go_to_step(OnboardingStep::Welcome));
        assert_eq!(rt.state.onboarding.step, OnboardingStep::Welcome);

        // Completing onboarding closes modal and persists `onboarding_completed = true`.
        rt.update(|s, _| s.complete_onboarding());
        rt.frame(0.048);
        assert!(!rt.state.onboarding.open);
        assert!(rt.state.settings.onboarding_completed);
        assert!(rt.find("onboarding-modal").is_none());

        let mut persisted_completed = false;
        while let Ok(cmd) = cmd_rx_empty.try_recv() {
            if let BridgeCommand::SaveUiPrefs(prefs) = cmd
                && prefs.onboarding_completed == Some(true)
            {
                persisted_completed = true;
            }
        }
        assert!(
            persisted_completed,
            "complete_onboarding must persist onboarding_completed=true"
        );

        // Re-opening from General settings works and Escape dismisses cleanly.
        rt.update(|s, _| s.open_onboarding_modal());
        rt.frame(0.064);
        assert!(rt.state.onboarding.open);
        assert!(rt.find("onboarding-modal").is_some());
        rt.key(key(Key::Escape));
        rt.frame(0.080);
        assert!(
            !rt.state.onboarding.open,
            "Escape must dismiss onboarding modal"
        );

        // 2. Existing user who already has projects auto-skips silently and persists completion.
        let (bridge_existing, mut cmd_rx_existing) = HostBridge::mock_channel();
        let mut existing = DesktopState::new_live();
        existing.host_bridge = Some(bridge_existing);
        existing.projects.push(ProjectUiItem {
            id: "proj_existing".into(),
            name: "existing-repo".into(),
            host_id: "local".into(),
            root_path: Some("/tmp/existing-repo".into()),
            is_git: true,
            default_branch: Some("main".into()),
        });
        existing.evaluate_startup_onboarding_and_updates();
        assert!(
            !existing.onboarding.open,
            "existing user with projects must never be interrupted by onboarding"
        );
        assert!(
            existing.settings.onboarding_completed,
            "existing user must silently be marked onboarding_completed=true"
        );
        let mut auto_persisted = false;
        while let Ok(cmd) = cmd_rx_existing.try_recv() {
            if let BridgeCommand::SaveUiPrefs(prefs) = cmd
                && prefs.onboarding_completed == Some(true)
            {
                auto_persisted = true;
            }
        }
        assert!(
            auto_persisted,
            "auto-skip must persist onboarding_completed=true"
        );

        // Prefs round-trip applies saved onboarding_completed + auto_check_app_updates.
        let mut restored = DesktopState::new_live();
        restored.apply_ui_prefs(DesktopUiPrefs {
            onboarding_completed: Some(true),
            auto_check_app_updates: Some(false),
            ..Default::default()
        });
        assert!(restored.settings.onboarding_completed);
        assert!(!restored.settings.auto_check_app_updates);
    }

    #[test]
    fn settings_general_self_update_ui_and_nav_dot_lifecycle() {
        use crate::app_update::{AppUpdateAsset, AppUpdateDownload, AppUpdateRelease};
        use crate::host_bridge::BridgeCommand;
        use crate::state::AppUpdatePhase;

        let (bridge, mut cmd_rx) = HostBridge::mock_channel();
        let mut state = DesktopState::new_live();
        state.host_bridge = Some(bridge);
        state.open_settings(SettingsSection::General);

        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);
        assert!(rt.find("general-about-update-group").is_some());
        assert!(rt.find("general-current-version-row").is_some());
        assert!(rt.find("general-check-update-btn").is_some());
        assert!(rt.find("general-reopen-onboarding-btn").is_some());
        assert!(
            rt.find("settings-nav-general-update-dot").is_none(),
            "idle state must not show update dot on General nav row"
        );

        let sample_release = AppUpdateRelease {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            published_at: Some("2026-12-04T09:00:00Z".into()),
            notes_url: Some("https://github.com/pigcode/pigcode/releases/tag/v0.2.0".into()),
            summary: "桌面端引导与校验更新".into(),
            asset: Some(AppUpdateAsset {
                file_name: "pigcode-desktop-v0.2.0-aarch64-apple-darwin.dmg".into(),
                url: "https://github.com/pigcode/pigcode/releases/download/v0.2.0/pigcode.dmg"
                    .into(),
                sha256: Some("a".repeat(64)),
                size_bytes: Some(20_000_000),
            }),
            allow_loopback_http: false,
        };

        // Available phase shows inline row + download button + release notes + General nav update dot.
        rt.update(|s, _| {
            s.settings.app_update.phase = AppUpdatePhase::Available(sample_release.clone());
        });
        rt.frame(0.016);
        assert!(rt.find("settings-nav-general-update-dot").is_some());
        assert!(rt.find("general-update-available-row").is_some());
        assert!(rt.find("general-download-update-btn").is_some());
        assert!(rt.find("general-release-notes-btn").is_some());

        // Downloading phase shows progress pill.
        rt.update(|s, _| {
            s.settings.app_update.phase = AppUpdatePhase::Downloading {
                release: sample_release.clone(),
                downloaded_bytes: 5_000_000,
                total_bytes: Some(20_000_000),
            };
        });
        rt.frame(0.032);
        assert!(rt.find("general-downloading-pill").is_some());
        assert!(rt.find("settings-nav-general-update-dot").is_some());

        // Downloaded phase shows Open Directory button.
        rt.update(|s, _| {
            s.settings.app_update.phase = AppUpdatePhase::Downloaded {
                release: sample_release.clone(),
                download: AppUpdateDownload {
                    file_path: std::path::PathBuf::from("/tmp/updates/pigcode.dmg"),
                    directory: std::path::PathBuf::from("/tmp/updates"),
                    file_name: "pigcode.dmg".into(),
                    bytes_downloaded: 20_000_000,
                    sha256_hex: "a".repeat(64),
                    verified_checksum: true,
                },
            };
        });
        rt.frame(0.048);
        assert!(rt.find("general-open-update-dir-btn").is_some());

        // Toggling auto_check_app_updates persists into DesktopUiPrefs.
        rt.update(|s, _| s.set_auto_check_app_updates(false));
        assert!(!rt.state.settings.auto_check_app_updates);
        let mut saw_auto_check_false = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let BridgeCommand::SaveUiPrefs(prefs) = cmd
                && prefs.auto_check_app_updates == Some(false)
            {
                saw_auto_check_false = true;
            }
        }
        assert!(
            saw_auto_check_false,
            "auto_check_app_updates=false must persist"
        );
    }

    #[test]
    fn settings_mobile_m3_apns_and_remote_terminal_badges() {
        use crate::host_bridge::HostM3Status;
        use pigcode_protocol::relay::RelayApnsEnvironment;
        use pigcode_protocol::{DeviceId, DevicePlatform, DeviceRole, DeviceSummary};

        let mut state = DesktopState::new_live();
        state.settings.active_host_id = "host_local".into();
        state.settings.host_m3_status.insert(
            "host_local".into(),
            HostM3Status {
                apns_enabled: true,
                apns_environments: vec![
                    RelayApnsEnvironment::Production,
                    RelayApnsEnvironment::Sandbox,
                ],
                remote_terminal_enabled: true,
            },
        );
        state.settings.devices = vec![
            DeviceSummary {
                device_id: DeviceId("dev-ios-push".into()),
                name: "iPhone 16 Pro".into(),
                role: DeviceRole::Mobile,
                platform: DevicePlatform::Ios,
                public_key: "pk1".into(),
                paired_at: "2026-12-04T00:00:00Z".into(),
                last_seen_at: None,
                relay_revision: None,
                online: true,
                extensions: Some(serde_json::json!({
                    "apns": { "tokenConfigured": true }
                })),
            },
            DeviceSummary {
                device_id: DeviceId("dev-ios-nopush".into()),
                name: "iPad mini".into(),
                role: DeviceRole::Mobile,
                platform: DevicePlatform::Ios,
                public_key: "pk2".into(),
                paired_at: "2026-12-04T00:00:00Z".into(),
                last_seen_at: None,
                relay_revision: None,
                online: false,
                extensions: None,
            },
            DeviceSummary {
                device_id: DeviceId("dev-mac".into()),
                name: "Mac Studio".into(),
                role: DeviceRole::Desktop,
                platform: DevicePlatform::Macos,
                public_key: "pk3".into(),
                paired_at: "2026-12-04T00:00:00Z".into(),
                last_seen_at: None,
                relay_revision: None,
                online: true,
                extensions: Some(serde_json::json!({
                    "apns": { "tokenConfigured": true }
                })),
            },
        ];
        state.open_settings(SettingsSection::Mobile);

        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);

        assert!(rt.find("mobile-apns-row").is_some());
        assert!(rt.find("mobile-remote-terminal-row").is_some());
        assert!(
            rt.find("paired-dev-apns-pill-dev-ios-push").is_some(),
            "mobile device with tokenConfigured=true must render APNs pill"
        );
        assert!(
            rt.find("paired-dev-apns-pill-dev-ios-nopush").is_none(),
            "mobile device without APNs token must not render APNs pill"
        );
        assert!(
            rt.find("paired-dev-apns-pill-dev-mac").is_none(),
            "desktop device must not render mobile APNs pill"
        );
    }

    #[test]
    fn desktop_single_instance_id_scopes_by_profile_dir_and_normalizes_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let default_dir = tmp.path().join("default");
        let profile_a = tmp.path().join("desktop-rust");
        let profile_b = tmp.path().join("desktop-dev");
        std::fs::create_dir_all(&default_dir).expect("mkdir default");
        std::fs::create_dir_all(&profile_a).expect("mkdir a");
        std::fs::create_dir_all(&profile_b).expect("mkdir b");

        assert_eq!(
            desktop_single_instance_id_for_paths(&default_dir, Some(&default_dir)),
            BASE_SINGLE_INSTANCE_ID
        );
        assert_eq!(
            desktop_single_instance_id_for_paths(&default_dir.join("."), Some(&default_dir)),
            BASE_SINGLE_INSTANCE_ID
        );

        let id_a = desktop_single_instance_id_for_paths(&profile_a, Some(&default_dir));
        let id_a_dot =
            desktop_single_instance_id_for_paths(&profile_a.join("."), Some(&default_dir));
        let id_b = desktop_single_instance_id_for_paths(&profile_b, Some(&default_dir));

        assert_eq!(id_a, id_a_dot);
        assert_ne!(id_a, BASE_SINGLE_INSTANCE_ID);
        assert_ne!(id_a, id_b);
        assert!(id_a.starts_with("dev.pigcode.desktop.p"));
        assert!(
            id_a.len() <= 40,
            "single-instance id must stay short for macOS/Linux unix socket limits: {id_a}"
        );
    }

    #[test]
    fn reopen_focuses_visible_window_and_delegates_hidden_window_to_rune() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let mut state = DesktopState::new_live();
        state.focus_window_cb = Some(Arc::new(move || {
            calls_ref.fetch_add(1, Ordering::SeqCst);
        }));

        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.update(|s, tx| {
            assert!(
                !handle_app_reopen(s, false, tx),
                "when no window is visible, reopen must fall through to Rune restore"
            );
            assert!(
                handle_app_reopen(s, true, tx),
                "when a window is already visible (e.g. behind another app), reopen must focus it"
            );
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rail_usage_hover_card_and_composer_context_popover_work() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );

        // 1. Collapsed left-rail usage hover shows the structured 256px hover card.
        rt.update(|s, _| scene_usage_hover_card_collapsed_light(s));
        rt.frame(0.05);
        assert!(
            rt.find("rail-usage-hover-card").is_some(),
            "hovering collapsed rail usage button must mount structured hover card"
        );
        assert!(
            rt.find("rail-usage-hover-win-gemini-5h").is_some(),
            "hover card must render active quota window rows"
        );

        // 2. Expanded left-rail usage hover ALSO shows the structured hover card.
        rt.update(|s, _| scene_usage_hover_card_expanded_light(s));
        rt.frame(0.05);
        assert!(
            rt.find("rail-usage-hover-card").is_some(),
            "hovering expanded rail usage row must also mount structured hover card"
        );

        // Opening the right-click account menu hides the hover card cleanly.
        rt.update(|s, _| s.usage.ring_menu_open = true);
        rt.frame(0.05);
        assert!(rt.find("rail-usage-ring-menu").is_some());
        assert!(rt.find("rail-usage-hover-card").is_none());

        // 3. Active thread composer mounts context ring strictly to the RIGHT of model picker
        //    and LEFT of send button, and clicking toggles the context details popover.
        rt.update(|s, _| {
            scene_composer_context_popover_light(s);
            s.composer_context_popover_open = false;
        });
        rt.frame(1.0);
        let (agent_x, _) = rt
            .find("composer-agent-chip")
            .expect("composer model selector chip");
        let (ctx_x, ctx_y) = rt
            .find("composer-context-chip")
            .expect("composer context ring chip");
        let (send_x, _) = rt.find("composer-send-btn").expect("composer send button");
        assert!(
            agent_x < ctx_x && ctx_x < send_x,
            "context chip ({ctx_x}) must sit right of model selector ({agent_x}) and left of send button ({send_x})"
        );
        assert!(rt.find("composer-context-popover").is_none());

        // Click context chip -> popover opens; Escape -> popover closes.
        rt.pointer_move(ctx_x, ctx_y);
        rt.pointer_down(ctx_x, ctx_y);
        rt.pointer_up(ctx_x, ctx_y);
        rt.frame(1.05);
        assert!(
            rt.state.composer_context_popover_open,
            "clicking composer-context-chip at ({ctx_x}, {ctx_y}) must open popover (agent_x={agent_x}, send_x={send_x})"
        );
        assert!(rt.find("composer-context-popover").is_some());

        rt.update(|s, tx| {
            assert!(ui::handle_global_shortcut(s, &key(Key::Escape), tx));
        });
        rt.frame(1.10);
        assert!(!rt.state.composer_context_popover_open);
        assert!(rt.find("composer-context-popover").is_none());

        // 4. New-thread empty composer must not show the context chip.
        rt.update(|s, tx| s.open_new_thread(tx));
        rt.frame(1.15);
        assert!(
            rt.find("composer-context-chip").is_none(),
            "new empty thread must not show stale context chip"
        );
    }

    #[test]
    fn p0_1_queue_steer_settings_diff_approval_plan_and_question_headless() {
        use pigcode_protocol::{
            HostEvent, HostId, QuestionItem, QuestionOption, RequestId, RunId, ThreadEvent,
            ThreadEventPayload, ThreadId, ThreadStatus,
        };

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );

        // 1. Settings -> General renders "运行中发送方式" inline choice pill (`默认排队` / `立即插话`)
        //    and persists / hydrates through `DesktopUiPrefs`.
        rt.update(|s, _| s.open_settings(SettingsSection::General));
        rt.frame(0.1);
        assert_eq!(
            rt.state.settings.running_send_mode,
            crate::state::RunningSendMode::Queue
        );
        assert!(rt.find("general-running-send-mode").is_some());
        let (sx, sy) = rt
            .find("general-running-send-mode-1")
            .expect("立即插话 choice pill");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.15);
        assert_eq!(
            rt.state.settings.running_send_mode,
            crate::state::RunningSendMode::Steer
        );
        rt.update(|s, _| {
            s.apply_ui_prefs(crate::host_bridge::DesktopUiPrefs {
                running_send_mode: Some(crate::state::RunningSendMode::Queue),
                ..Default::default()
            });
        });
        assert_eq!(
            rt.state.settings.running_send_mode,
            crate::state::RunningSendMode::Queue
        );

        // 2. Running thread: Queue mode queues follow-ups, renders sticky plan bar + queue strip +
        //    both `composer-running-send-btn` and `composer-stop-btn`.
        rt.update(|s, _| scene_p0_1_queue_plan_running_light(s));
        rt.frame(0.2);
        assert!(rt.find("sticky-plan-progress-bar").is_some());
        assert!(rt.find("composer-follow-up-queue").is_some());
        assert!(rt.find("composer-running-send-btn").is_some());
        assert!(rt.find("composer-stop-btn").is_some());
        assert_eq!(rt.state.queued_follow_ups("th_p0_1_queue").len(), 2);

        // Clicking `composer-running-send-btn` in Queue mode enqueues the 3rd item instead of sending!
        let (rx, ry) = rt.find("composer-running-send-btn").unwrap();
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.25);
        assert_eq!(rt.state.queued_follow_ups("th_p0_1_queue").len(), 3);
        assert!(rt.state.composer.edit.text.is_empty());

        // Edit 2nd queued item -> loads back into composer; remove 1st item -> 1 item left.
        let second_id = rt.state.queued_follow_ups("th_p0_1_queue")[1].id;
        rt.update(|s, _| s.edit_queued_follow_up(second_id));
        assert!(rt.state.composer.edit.text.contains("clippy"));
        assert_eq!(rt.state.queued_follow_ups("th_p0_1_queue").len(), 2);
        let first_id = rt.state.queued_follow_ups("th_p0_1_queue")[0].id;
        rt.update(|s, _| s.remove_queued_follow_up(first_id));
        assert_eq!(rt.state.queued_follow_ups("th_p0_1_queue").len(), 1);

        // Toggle sticky plan bar collapsed/expanded via click.
        let (px, py) = rt.find("sticky-plan-toggle-btn").unwrap();
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.3);
        assert!(!rt.state.plan_bar_expanded);

        // 3. Pressing `⌘↩` while running in Queue mode inverts to Steer -> registers inflight steer!
        let cmd_enter = KeyEvent {
            key: Key::Enter,
            mods: Mods {
                cmd: true,
                ..Default::default()
            },
        };
        rt.update(|s, tx| {
            s.composer.edit.replace_text("立即转向方案 B");
            s.composer.sync_after_change();
            assert!(s.handle_composer_key_tx(&cmd_enter, tx));
        });
        assert_eq!(rt.state.pending_steer_inflight.len(), 1);
        let steer_id = *rt.state.pending_steer_inflight.keys().next().unwrap();

        // Simulate fallback (`steered: false` while still running) -> parks into
        // `pending_steer_after_interrupt`, and dispatches as optimistic live send upon `RunInterrupted`!
        let host_id = HostId(rt.state.selected_host_id.clone());
        rt.update(|s, _| {
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::RunSteerOutcome {
                local_steer_id: steer_id,
                thread_id: ThreadId("th_p0_1_queue".into()),
                steered: false,
                error: None,
            });
        });
        assert!(rt.state.pending_steer_inflight.is_empty());
        assert!(
            rt.state
                .pending_steer_after_interrupt
                .contains_key("th_p0_1_queue")
        );

        let before_sends = rt.state.pending_live_sends.len();
        rt.update(|s, _| {
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
                host_id: host_id.clone(),
                event: HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 20,
                        thread_id: ThreadId("th_p0_1_queue".into()),
                        run_id: Some(RunId("run_p0_1".into())),
                        created_at: "2026-12-05T06:01:00Z".into(),
                        payload: ThreadEventPayload::RunInterrupted { reason: None },
                    },
                },
            });
        });
        assert!(
            !rt.state
                .pending_steer_after_interrupt
                .contains_key("th_p0_1_queue")
        );
        assert_eq!(
            rt.state.pending_live_sends.len(),
            before_sends + 1,
            "steer fallback must dispatch immediately after RunInterrupted"
        );
        assert_eq!(
            rt.state.pending_live_sends.last().unwrap().text,
            "立即转向方案 B"
        );

        // 4. Manual Stop protects queued items from auto-draining; normal `RunCompleted` auto-drains!
        rt.update(|s, _| {
            s.interrupt_active_run();
            assert!(s.user_interrupted_threads.contains("th_p0_1_queue"));
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
                host_id: host_id.clone(),
                event: HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 21,
                        thread_id: ThreadId("th_p0_1_queue".into()),
                        run_id: Some(RunId("run_p0_1".into())),
                        created_at: "2026-12-05T06:01:05Z".into(),
                        payload: ThreadEventPayload::RunInterrupted {
                            reason: Some("user".into()),
                        },
                    },
                },
            });
        });
        assert_eq!(
            rt.state.queued_follow_ups("th_p0_1_queue").len(),
            1,
            "manual stop must preserve queued follow-up items"
        );

        let sends_before_complete = rt.state.pending_live_sends.len();
        rt.update(|s, _| {
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
                host_id: host_id.clone(),
                event: HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq: 22,
                        thread_id: ThreadId("th_p0_1_queue".into()),
                        run_id: Some(RunId("run_p0_1".into())),
                        created_at: "2026-12-05T06:01:10Z".into(),
                        payload: ThreadEventPayload::RunCompleted {
                            checkpoint_id: None,
                        },
                    },
                },
            });
        });
        assert!(
            rt.state.queued_follow_ups("th_p0_1_queue").is_empty(),
            "clean RunCompleted must auto-drain front queued follow-up"
        );
        assert_eq!(rt.state.pending_live_sends.len(), sends_before_complete + 1);

        // 5. `ExitPlanMode` mounts dedicated Plan Approval Card with Markdown preview & feedback.
        rt.update(|s, _| scene_p0_1_plan_approval_light(s));
        rt.frame(0.35);
        assert!(rt.find("thread-plan-approval-card").is_some());
        assert!(rt.find("plan-approval-feedback-row").is_some());
        assert!(rt.find("approval-once-btn").is_some());
        assert!(rt.find("approval-session-btn").is_some());
        assert!(rt.find("approval-deny-btn").is_some());

        // 6. Standard `Edit` approval mounts colored Diff Preview and Deny-with-Feedback input.
        rt.update(|s, _| scene_p0_1_diff_approval_light(s));
        rt.frame(0.4);
        assert!(rt.find("thread-approval-card").is_some());
        assert!(rt.find("approval-diff-preview").is_some());
        assert!(rt.find("approval-deny-feedback-row").is_some());

        // 7. Idle Codex/ACP Plan Mode mounts `plan-execute-bar`, clicking turns off `selected_plan_mode`.
        rt.update(|s, _| {
            seed_p0_1_live_thread(
                s,
                "th_p0_1_idle_plan",
                ThreadStatus::Completed,
                true,
                vec![
                    ThreadEventPayload::MessageUser {
                        text: "给出重构计划".into(),
                        attachments: Vec::new(),
                        skill_refs: Vec::new(),
                    },
                    ThreadEventPayload::MessageAssistant {
                        text: "1. 抽离接口\n2. 补齐测试".into(),
                        parent_tool_use_id: None,
                    },
                ],
            );
        });
        rt.frame(0.45);
        assert!(rt.find("plan-execute-bar").is_some());
        let (ex, ey) = rt.find("plan-execute-now-btn").unwrap();
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        rt.frame(0.5);
        assert!(
            !rt.state.selected_plan_mode,
            "clicking 按此计划执行 must exit plan mode"
        );

        // 8. Question card renders option descriptions cleanly and accepts selection.
        rt.update(|s, _| {
            seed_p0_1_live_thread(
                s,
                "th_p0_1_question",
                ThreadStatus::WaitingApproval,
                false,
                vec![ThreadEventPayload::QuestionRequested {
                    request_id: RequestId("req_q_1".into()),
                    questions: vec![QuestionItem {
                        id: "q1".into(),
                        question: "默认运行中发送策略？".into(),
                        header: Some("交互".into()),
                        multi_select: false,
                        options: vec![
                            QuestionOption {
                                label: "默认排队".into(),
                                description: Some("本轮完成后自动续发".into()),
                            },
                            QuestionOption {
                                label: "立即插话".into(),
                                description: Some("实时纠偏或中断重发".into()),
                            },
                        ],
                    }],
                }],
            );
        });
        rt.frame(0.55);
        assert!(rt.find("thread-question-card").is_some());
        assert!(rt.find("q-opt-q1-默认排队").is_some());
        assert!(rt.find("question-submit-btn").is_some());
    }

    #[test]
    fn p0_2_rewind_fork_and_compact_ui_and_live_host_roundtrip() {
        use std::sync::Arc;

        use pigcode_host::{HostConfig, HostStartOptions};
        use tempfile::TempDir;

        // 1. UI menu splits into `撤销对话和代码` + `仅撤销对话` when checkpoint exists,
        //    and collapses to single `撤销` when no checkpoint exists.
        let mut ui_rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        ui_rt.update(|s, _| configure_wave7_user_menu_tooltip_scene(s));
        ui_rt.frame(0.1);
        assert!(ui_rt.find("user-menu-undo").is_some());
        assert!(
            ui_rt.find("user-menu-undo-chat-only").is_some(),
            "menu must offer 仅撤销对话 alongside 撤销对话和代码 when a baseline checkpoint exists"
        );

        ui_rt.update(|s, _| {
            if let Some(m) = s.user_message_menu.as_mut() {
                m.checkpoint_id = None;
            }
        });
        ui_rt.frame(0.15);
        assert!(ui_rt.find("user-menu-undo").is_some());
        assert!(
            ui_rt.find("user-menu-undo-chat-only").is_none(),
            "menu must show single 撤销 when no code checkpoint exists"
        );

        // 2. `/` autocomplete includes `/compact`, and context popover mounts `压缩上下文` button.
        ui_rt.update(|s, _| {
            s.user_message_menu = None;
            s.composer.edit.replace_text("/com");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        assert!(
            ui_rt
                .state
                .composer
                .filtered_candidates()
                .iter()
                .any(|c| c.id == "cmd:compact"),
            "/ slash popup must list /compact"
        );
        ui_rt.update(|s, _| scene_composer_context_popover_light(s));
        ui_rt.frame(0.2);
        assert!(
            ui_rt.find("composer-context-compact-btn").is_some(),
            "context popover must mount one-click 压缩上下文 button"
        );

        // 3. Full live HostBridge roundtrip: 2 turns -> rewind Turn 2 -> fork Turn 1 -> /compact.
        let profile = TempDir::new().expect("profile tempdir");
        let project_dir = init_temp_git_repo();
        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile.path().to_path_buf();
        cfg.runtime = "desktop-p0-2-test".into();
        cfg.display_name = "P0-2 Test Host".into();
        cfg.lan_port = None;
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.disable_ambient_cli_discovery = true;
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let mut rt = Runtime::new(
            DesktopState::new_live(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );
        let bridge = crate::host_bridge::HostBridge::start_with_options(opts, Arc::new(|| {}));
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && !s.hosts.is_empty()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host must hydrate with mock-e2e agent: {}",
            hydration_diagnostics(&rt.state)
        );
        let local_hid = rt.state.local_host_id.clone().unwrap();
        rt.update(|s, _| {
            s.send_bridge(crate::host_bridge::BridgeCommand::ProjectAdd {
                host_id: local_hid.clone(),
                root_path: project_dir.path().to_string_lossy().into_owned(),
                name: Some("p0-2-proj".into()),
            });
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "p0-2-proj")
            }),
            "project must be added"
        );
        let proj_id = rt.state.projects[0].id.clone();

        let wait_turn_complete = |rt: &mut Runtime<DesktopState>,
                                  expected_turns: usize,
                                  decision: pigcode_protocol::ApprovalDecision,
                                  label: &str| {
            let mut responded_ids = std::collections::HashSet::<String>::new();
            let start = std::time::Instant::now();
            let mut t = 0.0_f64;
            let timeout = std::time::Duration::from_secs(15);
            while start.elapsed() < timeout {
                rt.update(|s, _| {
                    let _ = s.poll_runtime();
                });
                rt.frame(t);
                t += 1.0 / 60.0;

                if let Some(req) = rt
                    .state
                    .active_timeline()
                    .and_then(|tl| tl.first_pending_request())
                    .cloned()
                    && responded_ids.insert(req.id.0.clone())
                {
                    rt.update(|s, _| {
                        s.respond_pending_approval(decision);
                    });
                }

                let finished = !rt.state.is_active_thread_running()
                    && rt.state.active_timeline().is_some_and(|tl| {
                        let turns = tl.projected_turns();
                        turns.len() == expected_turns
                            && turns[expected_turns - 1].status.is_ended()
                            && turns[expected_turns - 1].ended_at.is_some()
                            && tl.first_pending_request().is_none()
                    });
                if finished {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let diag = rt.state.active_timeline().map(|tl| {
                let turns = tl.projected_turns();
                let last = turns.last().map(|t| (t.status, t.ended_at.clone()));
                (
                    rt.state.is_active_thread_running(),
                    turns.len(),
                    last,
                    tl.first_pending_request().map(|r| r.id.0.clone()),
                )
            });
            panic!("{label} (diag={diag:?})");
        };

        // Turn 1
        rt.update(|s, tx| {
            s.open_new_thread(tx);
            s.select_project(&proj_id);
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = pigcode_protocol::PermissionMode::FullAccess;
            s.composer.edit.replace_text("第一轮：分析核心架构");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.submit_composer_tx(tx);
        });
        wait_turn_complete(
            &mut rt,
            1,
            pigcode_protocol::ApprovalDecision::AllowForSession,
            "Turn 1 must complete",
        );
        let orig_thread_id = match &rt.state.home_view {
            HomeView::Thread(id) => id.clone(),
            other => panic!("expected active thread after Turn 1, got {other:?}"),
        };

        // Turn 2
        rt.update(|s, tx| {
            s.composer.edit.replace_text("第二轮：待撤销的试探改动");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.submit_composer_tx(tx);
        });
        wait_turn_complete(
            &mut rt,
            2,
            pigcode_protocol::ApprovalDecision::AllowOnce,
            "Turn 2 must complete",
        );

        let turn2_seq = rt.state.active_timeline().unwrap().projected_turns()[1]
            .user_seq
            .expect("turn 2 user_seq");

        // Rewind Turn 2 -> UI timeline immediately drops Turn 2 & restores prompt into composer!
        rt.update(|s, tx| {
            s.undo_user_message(
                "第二轮：待撤销的试探改动",
                Some(turn2_seq),
                None,
                &[],
                false,
                tx,
            );
        });
        assert_eq!(rt.state.composer.edit.text, "第二轮：待撤销的试探改动");
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.active_timeline()
                    .is_some_and(|tl| tl.projected_turns().len() == 1)
            }),
            "thread.rewind must immediately truncate Turn 2 from live timeline"
        );
        assert!(
            rt.state.active_timeline().unwrap().projected_turns()[0]
                .user_text
                .as_deref()
                == Some("第一轮：分析核心架构"),
            "Turn 1 must remain intact after rewinding Turn 2"
        );

        // Fork from Turn 1 -> switches into new child thread with Turn 1 preserved!
        rt.update(|s, tx| {
            s.fork_new_thread_from_message("第一轮：分析核心架构", None, tx);
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(&s.home_view, HomeView::Thread(id) if id != &orig_thread_id)
                    && s.active_timeline().is_some_and(|tl| {
                        tl.projected_turns()
                            .first()
                            .and_then(|t| t.user_text.as_deref())
                            == Some("第一轮：分析核心架构")
                    })
            }),
            "thread.fork must create and open child thread with Turn 1 history"
        );
        let forked_id = match &rt.state.home_view {
            HomeView::Thread(id) => id.clone(),
            other => panic!("expected forked thread, got {other:?}"),
        };
        let forked_summary = rt
            .state
            .store
            .thread(&pigcode_protocol::ThreadId(forked_id))
            .expect("forked thread in store");
        assert!(
            forked_summary.title.contains("(分支)"),
            "forked thread title must include (分支) suffix, got {:?}",
            forked_summary.title
        );

        // Run one turn on the forked thread so it has an active native session, then execute
        // `/compact 仅保留架构结论` -> runs native async compaction turn & updates context ring!
        rt.update(|s, tx| {
            s.composer.edit.replace_text("分支首轮：继续验证");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.submit_composer_tx(tx);
        });
        wait_turn_complete(
            &mut rt,
            2,
            pigcode_protocol::ApprovalDecision::AllowOnce,
            "forked thread turn must complete",
        );

        rt.update(|s, tx| {
            let res = s.try_execute_slash_command("/compact 仅保留架构结论", tx);
            assert_eq!(res, Some(None));
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                !s.is_active_thread_running()
                    && s.active_timeline().is_some_and(|tl| {
                        tl.projected_turns().iter().any(|t| {
                            t.is_compaction()
                                && t.notices.iter().any(|n| {
                                    n.message.contains("已压缩上下文")
                                        && n.message.contains("36.0K → 8.4K tokens")
                                })
                        })
                    })
            }),
            "/compact must run async native compaction and append context-compacted notice"
        );
        assert_eq!(
            rt.state
                .active_thread_context_usage()
                .map(|u| u.context_used_tokens),
            Some(8_400),
            "/compact must publish post-compaction token usage to composer ring"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn browser_address_applies_pending_navigation_when_edit_loses_focus() {
        let mut state = DesktopState::default();
        let address = &mut state.workbench.browser_url_edit;
        address.replace_text("http://localhost:3000/second");
        address.focused = true;
        state.workbench.browser_pane.url_sync_pending = Some("http://localhost:3000/".into());

        state.poll_runtime();
        assert_eq!(
            state.workbench.browser_url_edit.text,
            "http://localhost:3000/second"
        );
        state.workbench.browser_url_edit.focused = false;
        assert!(state.poll_runtime());
        assert_eq!(
            state.workbench.browser_url_edit.text,
            "http://localhost:3000/"
        );
        assert!(state.workbench.browser_pane.url_sync_pending.is_none());
    }

    #[test]
    fn computer_use_and_browser_settings_slash_commands_mcp_toggles_and_palette() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1320.0, 860.0),
            Env::new(true, 2.0),
        );

        // 1. Settings -> MCP renders real toggle switches for builtin:computer-use & builtin:browser-use.
        rt.update(|s, _| s.open_settings(SettingsSection::Mcp));
        rt.frame(0.0);
        assert!(rt.find("settings-mcp-builtin-group").is_some());
        assert!(rt.find("mcp-toggle-builtin:computer-use").is_some());
        assert!(rt.find("mcp-toggle-builtin:browser-use").is_some());
        assert!(rt.find("mcp-toggle-builtin:pigcode").is_none());

        // 2a. Dedicated Settings -> 浏览器控制 page matches ZCode's ultra-clean 4-group layout
        //     (core switches + default browser dropdown, open behavior, security, browser data).
        rt.update(|s, _| s.open_settings(SettingsSection::BrowserUse));
        rt.frame(0.0);
        assert!(rt.find("settings-browser-use-page").is_some());
        assert!(rt.find("settings-bu-open-pane-btn").is_none());
        assert!(rt.find("settings-bu-master-toggle").is_some());
        assert!(rt.find("settings-bu-default-browser").is_some());
        assert!(rt.find("settings-bu-html-click-toggle").is_some());
        assert!(rt.find("settings-bu-ignore-cert-toggle").is_some());
        #[cfg(not(target_os = "windows"))]
        assert!(rt.find("settings-bu-import-chrome-btn").is_some());
        assert!(rt.find("settings-bu-clear-cache-btn").is_some());
        assert!(rt.find("settings-bu-clear-all-data-btn").is_some());
        assert!(rt.find("settings-bu-advanced-toggle").is_none());
        assert!(rt.find("settings-bu-profile-mode").is_none());
        // Clicking "清除全部" opens the confirmation modal instead of wiping immediately.
        rt.click("settings-bu-clear-all-data-btn");
        rt.frame(0.0);
        assert!(rt.find("settings-bu-clear-all-modal").is_some());
        rt.click("settings-bu-clear-all-cancel-btn");
        rt.frame(0.0);
        assert!(rt.find("settings-bu-clear-all-modal").is_none());

        // 2b. Dedicated Settings -> 电脑控制 page matches ZCode's ultra-clean layout:
        //     master toggle + composer entry toggle; permissions group appears when enabled.
        rt.update(|s, _| {
            s.toggle_mcp_server("builtin:computer-use", true);
            s.open_settings(SettingsSection::ComputerUse);
        });
        rt.frame(0.0);
        assert!(rt.find("settings-computer-use-page").is_some());
        assert!(rt.find("settings-cu-open-pane-btn").is_none());
        assert!(rt.find("settings-cu-exclude-self-toggle").is_none());
        assert!(rt.find("settings-cu-advanced-toggle").is_none());
        assert!(rt.find("settings-cu-master-toggle").is_some());
        assert!(rt.find("settings-cu-composer-entry-toggle").is_some());
        assert!(rt.find("settings-cu-perms-group").is_some());
        assert!(rt.find("settings-cu-perm-guide").is_some());
        assert!(rt.find("settings-cu-reveal-target-app").is_some());
        assert!(rt.find("settings-cu-copy-target-path").is_some());
        // Disabling builtin:computer-use hides the OS permissions section cleanly (ZCode parity).
        rt.update(|s, _| s.toggle_mcp_server("builtin:computer-use", false));
        rt.frame(0.0);
        assert!(rt.find("settings-cu-perms-group").is_none());

        // 3. Toggling builtin:computer-use ON exposes `$computer` in Composer capability candidates.
        rt.update(|s, _| s.toggle_mcp_server("builtin:computer-use", true));
        rt.update(|s, _| {
            s.composer.edit.replace_text("$computer");
            s.composer.sync_after_change();
        });
        let dollar_cands = rt.state.composer.filtered_candidates();
        assert!(
            dollar_cands
                .iter()
                .any(|c| c.id == "mcp:builtin:computer-use"),
            "enabled builtin:computer-use must appear in `$` popup, got {dollar_cands:?}"
        );

        // 4. `/computer` and `/browser` slash commands appear in `/` popup and execute cleanly.
        rt.update(|s, _| {
            s.composer.edit.replace_text("/comp");
            s.composer.sync_after_change();
        });
        assert!(
            rt.state
                .composer
                .filtered_candidates()
                .iter()
                .any(|c| c.label == "/computer")
        );
        // `/computer <prompt>` enables MCP + skill without force-opening right workbench;
        // bare `/computer` opens Settings -> ComputerUse without opening any workbench tab.
        rt.update(|s, _| {
            s.nav = PrimaryNav::Home;
            s.workbench.open = false;
            s.workbench.tabs.clear();
        });
        rt.update(|s, tx| {
            let res = s.try_execute_slash_command("/computer 帮我打开计算器", tx);
            assert!(
                matches!(res, Some(Some(ref p)) if p.contains("`computer-use`")),
                "expected rewritten computer-use prompt, got {res:?}"
            );
        });
        assert!(
            !rt.state.workbench.open,
            "/computer <prompt> must yield to in-app floating preview instead of force-splitting right workbench"
        );
        rt.update(|s, tx| {
            let res = s.try_execute_slash_command("/computer", tx);
            assert!(matches!(res, Some(None)));
        });
        assert_eq!(rt.state.nav, PrimaryNav::Settings);
        assert_eq!(rt.state.settings.section, SettingsSection::ComputerUse);
        assert!(
            !rt.state.workbench.open,
            "bare `/computer` must navigate to Settings -> ComputerUse without opening Workbench"
        );
        assert!(rt.state.workbench.tabs.is_empty());

        rt.update(|s, _| {
            s.composer.edit.replace_text("/chr");
            s.composer.sync_after_change();
        });
        assert!(
            rt.state
                .composer
                .filtered_candidates()
                .iter()
                .any(|c| c.label == "/chrome")
        );
        rt.update(|s, tx| {
            let res = s.try_execute_slash_command("/chrome 总结当前打开的 Chrome 页面", tx);
            assert!(
                matches!(res, Some(Some(ref p)) if p.contains("browser_attach_chrome") && p.contains("`browser-use`")),
                "expected rewritten /chrome prompt, got {res:?}"
            );
        });

        // 5. Command Palette (`⌘K`) has ZERO legacy Desktop Takeover entries and preserves Settings entries.
        rt.update(|s, tx| {
            s.open_command_palette(tx);
            s.palette.query.replace_text("");
        });
        let all_pal = crate::ui::command_palette::filtered_entries(&rt.state);
        assert!(
            all_pal.iter().all(|e| {
                !e.title.contains("桌面接管")
                    && !e.subtitle.as_deref().unwrap_or("").contains("桌面接管")
            }),
            "command palette must not expose any legacy Desktop Takeover entry"
        );
        rt.update(|s, _| s.palette.query.replace_text("computer"));
        let pal = crate::ui::command_palette::filtered_entries(&rt.state);
        assert!(pal.iter().all(|e| !e.title.contains("桌面接管")));
        assert!(pal.iter().any(|e| {
            e.title.contains("电脑控制设置")
                && matches!(
                    e.action,
                    crate::ui::command_palette::PaletteAction::OpenComputerUseSettings
                )
        }));
        rt.update(|s, _| s.palette.query.replace_text("browser"));
        let pal_bu = crate::ui::command_palette::filtered_entries(&rt.state);
        assert!(pal_bu.iter().any(|e| e.title.contains("浏览器控制设置")));
    }

    #[test]
    fn preview_alignment_stages_1_to_4_browser_fullview_cua_pip_and_transcript() {
        use crate::state::{FloatingChatAnchor, FloatingChatMode, FullViewSurface};
        use pigcode_client::{
            SummaryIconKind, ToolStatus, TurnToolCall, TurnWorkItem,
            extract_tool_screenshot_attachments, summary_counts, summary_icon_kind,
        };
        use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload, ThreadId};

        let mut state = DesktopState::default();
        let active_tid = match &state.home_view {
            crate::state::HomeView::Thread(tid) => tid.clone(),
            _ => panic!("expected default DesktopState on active thread"),
        };
        state.workbench.open = false;

        let mut rt = Runtime::new(state, view, (1440.0, 960.0), Env::new(true, 2.0));
        rt.frame(0.0);

        // Stage 1: Agent `browser_open` defaults to the unified **in-app floating preview window**
        // (without force-splitting the right Workbench); clicking `[◧]` expands into the 45% wide
        // right Workbench with a single-level `tab:browser:<id>` tab (zero nested web-tab strip)
        // and the `1280×720` Free-Size Fit viewport, automatically yielding the floating card!
        let agent_tab = format!("workbench-browser-{active_tid}");
        let start_ev = ThreadEvent {
            seq: 101,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_bu_1".into())),
            created_at: "2026-12-08T00:00:00Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "tool_bu_1".into(),
                tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                summary: Some("打开 https://example.com".into()),
                input: Some(serde_json::json!({
                    "tabId": agent_tab,
                    "url": "https://example.com"
                })),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&start_ev));
        rt.frame(0.0);

        assert!(
            !rt.state.workbench.open,
            "Browser agent operations must default to in-app floating preview instead of force-splitting right Workbench"
        );
        assert_eq!(rt.state.workbench.browser_pane.tab_id, agent_tab);
        assert!(rt.state.workbench.browser_pane.responsive_mode);
        assert_eq!(
            [
                rt.state.workbench.browser_pane.responsive_w,
                rt.state.workbench.browser_pane.responsive_h
            ],
            [1280, 720]
        );
        let browser_win_id = format!("browser:{agent_tab}");
        assert_eq!(
            rt.state
                .cua_pip
                .top_visible_window_for_thread(&active_tid)
                .map(|w| w.kind),
            Some(crate::state::AutomationPreviewKind::Browser)
        );
        assert!(rt.state.cua_pip.has_visible_window_for_thread(
            &active_tid,
            Some(crate::state::AutomationPreviewKind::Browser)
        ));
        assert!(
            !rt.state.cua_pip.should_show_indicator(false),
            "OS top-center indicator must only show for Computer Use, not Browser Use"
        );
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "card"
            ))
            .is_some()
        );
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "stage"
            ))
            .is_some()
        );

        // Clicking `[◧]` opens the 45% wide Right Workbench Browser tab and automatically yields the matching floating card!
        rt.click(&ui::cua_pip_overlay::floating_preview_key(
            &browser_win_id,
            "workbench-btn",
        ));
        rt.frame(0.0);

        assert!(rt.state.workbench.open);
        assert!(
            rt.state.workbench.width >= 500.0,
            "Browser workbench must expand to ~45% wide, got {}",
            rt.state.workbench.width
        );
        assert!(
            rt.find(&format!("wb-tab-tab:browser:{agent_tab}"))
                .is_some()
        );
        assert!(
            rt.find("wb-browser-web-tabs").is_none(),
            "nested second browser tab strip must be removed"
        );
        assert!(rt.find("wb-browser-responsive-bar").is_some());
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "card"
            ))
            .is_none(),
            "in-app floating preview yields while Right Workbench displays the matching Browser tab"
        );

        // Stage 2: Side Pane Full View (`⇧⌘F`) shows 100% full-width preview, pinned unclosable
        // `[💬 对话]` tab, hides `workbench-right-toggle`, and overlays the 7-anchor Floating Chat Host!
        rt.update(|s, _| s.toggle_workbench_maximize());
        rt.frame(0.0);
        assert!(rt.state.workbench.maximized);
        assert!(rt.find("wb-tab-fullview-conversation").is_some());
        assert!(rt.find("workbench-right-toggle").is_none());
        assert!(rt.find("wb-floating-chat-collapsed").is_some());

        // Expand floating chat -> narrow transcript + composer panel; then minimize -> 48px orb!
        rt.click("wb-floating-chat-expand");
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.full_view_chat.floating_mode,
            FloatingChatMode::Expanded
        );
        assert!(rt.find("wb-floating-chat-expanded").is_some());

        rt.click("wb-floating-chat-minimize");
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.full_view_chat.floating_mode,
            FloatingChatMode::Minimized
        );
        assert!(rt.find("wb-floating-chat-minimized").is_some());

        // Pure 7-anchor snap geometry verification.
        rt.update(|s, _| {
            s.workbench.full_view_chat.slot_size = [1200.0, 800.0];
            assert_eq!(
                s.workbench
                    .full_view_chat
                    .nearest_anchor([20.0, 20.0], 48.0, 48.0),
                FloatingChatAnchor::TopLeft
            );
            assert_eq!(
                s.workbench
                    .full_view_chat
                    .nearest_anchor([580.0, 740.0], 48.0, 48.0),
                FloatingChatAnchor::BottomCenter
            );
            assert_eq!(
                s.workbench
                    .full_view_chat
                    .nearest_anchor([1140.0, 380.0], 48.0, 48.0),
                FloatingChatAnchor::RightCenter
            );
        });

        // Switch to full-width `[💬 对话]` tab, then click preview tab to return to SidePane, then exit Full View.
        rt.click("wb-tab-fullview-conversation");
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.full_view_chat.surface,
            FullViewSurface::Conversation
        );
        assert!(rt.find("wb-floating-chat-minimized").is_none());

        rt.click(&format!("wb-tab-tab:browser:{agent_tab}"));
        rt.frame(0.0);
        assert_eq!(
            rt.state.workbench.full_view_chat.surface,
            FullViewSurface::SidePane
        );

        rt.click("workbench-maximize-btn");
        rt.frame(0.0);
        assert!(!rt.state.workbench.maximized);
        assert!(rt.find("wb-tab-fullview-conversation").is_none());

        // Stage 3: Computer Use mounts an independent **in-app floating CUA preview window**
        // cascaded on top of the session's Browser window, supports drag, minimize/expand, never
        // renders a `[◧]` workbench expand button, double-click focuses target app, and shows
        // `✓ 已完成` on completion.
        rt.update(|s, _| s.workbench.open = false);
        let cu_start = ThreadEvent {
            seq: 201,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_cu_1".into())),
            created_at: "2026-12-08T00:01:00Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "tool_cu_1".into(),
                tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                summary: Some("打开计算器".into()),
                input: Some(serde_json::json!({ "app": "Calculator" })),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&cu_start));
        rt.frame(0.0);
        let calc_win_id = "cua:calculator";
        assert!(!rt.state.workbench.open);
        assert!(rt.state.cua_pip.should_show_indicator(false));
        assert_eq!(
            rt.state
                .cua_pip
                .window(&active_tid, calc_win_id)
                .map(|w| w.target_app.as_str()),
            Some("Calculator")
        );
        assert!(
            !rt.state
                .cua_pip
                .window(&active_tid, calc_win_id)
                .is_some_and(|w| w.completed)
        );
        // Both the session's Browser window (in-app) and Calculator window (standalone OS overlay)
        // are tracked together, while Computer Use NEVER renders an in-app card inside main window!
        assert_eq!(
            rt.state
                .cua_pip
                .visible_windows_for_thread(&active_tid)
                .len(),
            2
        );
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "card"
            ))
            .is_some(),
            "Browser preview must remain in-app"
        );
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                calc_win_id,
                "card"
            ))
            .is_none(),
            "Computer Use preview must render in a standalone OS overlay, never inside the main window"
        );
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_some_and(|s| s.shown && !s.minimized && !s.completed),
            "Calculator must be shown in a standalone OS overlay slot"
        );

        // Standalone overlay commands: minimize collapses the OS overlay, toggling restores it.
        rt.update(|s, _| {
            s.handle_cua_pip_overlay_command(
                ui::cua_pip_window_overlay::CuaPipOverlayCommand::Action {
                    thread_id: active_tid.clone(),
                    window_id: calc_win_id.into(),
                    action: ui::cua_pip_overlay::CuaPipAction::ToggleMinimized,
                },
            );
        });
        rt.frame(0.0);
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_some_and(|s| s.shown && s.minimized)
        );
        rt.update(|s, _| {
            s.handle_cua_pip_overlay_command(
                ui::cua_pip_window_overlay::CuaPipOverlayCommand::Action {
                    thread_id: active_tid.clone(),
                    window_id: calc_win_id.into(),
                    action: ui::cua_pip_overlay::CuaPipAction::ToggleMinimized,
                },
            );
        });
        rt.frame(0.0);
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_some_and(|s| s.shown && !s.minimized)
        );

        // Browser floating preview keeps `[◧]` workbench expand button; double-clicking the CUA
        // standalone overlay triggers `FocusTargetApp` without opening Workbench.
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "workbench-btn",
            ))
            .is_some(),
            "Browser floating preview must preserve [◧] workbench expand button"
        );
        rt.update(|s, _| {
            s.handle_cua_pip_overlay_command(
                ui::cua_pip_window_overlay::CuaPipOverlayCommand::Action {
                    thread_id: active_tid.clone(),
                    window_id: calc_win_id.into(),
                    action: ui::cua_pip_overlay::CuaPipAction::FocusTargetApp,
                },
            );
        });
        rt.frame(0.0);
        assert!(
            !rt.state.workbench.open,
            "double-clicking CUA standalone preview must not open Workbench"
        );
        assert_eq!(
            rt.state
                .workbench
                .computer_use_pane
                .last_focused_app()
                .as_deref(),
            Some("Calculator"),
            "double-clicking CUA standalone preview must trigger FocusTargetApp"
        );
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_some_and(|s| s.shown)
        );

        // Turn completion keeps standalone OS CUA preview visible with green `✓ 已完成` state and hides indicator.
        let cu_done = ThreadEvent {
            seq: 202,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_cu_1".into())),
            created_at: "2026-12-08T00:01:05Z".into(),
            payload: ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&cu_done));
        rt.frame(0.0);
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, calc_win_id)
                .is_some_and(|w| w.should_show() && w.completed)
        );
        assert!(!rt.state.cua_pip.should_show_indicator(false));
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_some_and(|s| s.shown && s.completed)
        );

        // Dismissing hides only the Calculator standalone preview cleanly for current run.
        rt.update(|s, _| {
            s.handle_cua_pip_overlay_command(
                ui::cua_pip_window_overlay::CuaPipOverlayCommand::Action {
                    thread_id: active_tid.clone(),
                    window_id: calc_win_id.into(),
                    action: ui::cua_pip_overlay::CuaPipAction::Dismiss,
                },
            );
        });
        rt.frame(0.0);
        assert!(
            !rt.state
                .cua_pip
                .window(&active_tid, calc_win_id)
                .is_some_and(|w| w.should_show())
        );
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, calc_win_id)
                .is_none()
        );
        assert!(
            rt.find(&ui::cua_pip_overlay::floating_preview_key(
                &browser_win_id,
                "card"
            ))
            .is_some()
        );

        // Stage 4: Semantic transcript work-group counts & inline screenshot attachment extraction.
        let cu_tool = TurnToolCall {
            id: "tc_cu".into(),
            name: "mcp__pigcode-computer-use__computer_appshot".into(),
            summary: Some("抓取计算器画面".into()),
            command: None,
            file_path: None,
            output: Some(
                serde_json::json!({
                    "postState": { "frontmostApp": "计算器" },
                    "steps": [{
                        "index": 0,
                        "action": "appshot",
                        "ok": true,
                        "attachmentId": "att_calc_01",
                        "imageSize": [480, 620]
                    }]
                })
                .to_string(),
            ),
            status: ToolStatus::Completed,
            pending_approval: false,
        };
        let bu_tool = TurnToolCall {
            id: "tc_bu".into(),
            name: "mcp__pigcode-browser-use__browser_screenshot".into(),
            summary: Some("截取网页画面".into()),
            command: None,
            file_path: None,
            output: Some(
                serde_json::json!({
                    "steps": [{
                        "index": 0,
                        "actionKind": "screenshot",
                        "ok": true,
                        "attachmentId": "att_web_01",
                        "imageSize": [1280, 720]
                    }]
                })
                .to_string(),
            ),
            status: ToolStatus::Completed,
            pending_approval: false,
        };
        let cu_items = vec![TurnWorkItem::Tool {
            key: "k1".into(),
            tool: cu_tool.clone(),
        }];
        let cu_counts = summary_counts(&cu_items);
        assert_eq!(cu_counts.computer_use, 1);
        assert_eq!(cu_counts.run, 0);
        assert_eq!(cu_counts.computer_use_app.as_deref(), Some("计算器"));
        assert_eq!(summary_icon_kind(&cu_items), SummaryIconKind::ComputerUse);
        let cu_shots = extract_tool_screenshot_attachments(&cu_tool);
        assert_eq!(cu_shots.len(), 1);
        assert_eq!(cu_shots[0].attachment_id, "att_calc_01");
        assert_eq!(cu_shots[0].image_size, Some([480, 620]));

        let bu_items = vec![TurnWorkItem::Tool {
            key: "k2".into(),
            tool: bu_tool.clone(),
        }];
        let bu_counts = summary_counts(&bu_items);
        assert_eq!(bu_counts.browser, 1);
        assert_eq!(bu_counts.run, 0);
        assert_eq!(summary_icon_kind(&bu_items), SummaryIconKind::Browser);
        let bu_shots = extract_tool_screenshot_attachments(&bu_tool);
        assert_eq!(bu_shots.len(), 1);
        assert_eq!(bu_shots[0].attachment_id, "att_web_01");
        assert_eq!(bu_shots[0].image_size, Some([1280, 720]));
    }

    #[test]
    fn cascading_multi_tab_and_multi_app_floating_previews_per_session() {
        use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload, ThreadId};
        use ui::cua_pip_overlay::floating_preview_key;

        let mut state = DesktopState::default();
        let active_tid = match &state.home_view {
            crate::state::HomeView::Thread(tid) => tid.clone(),
            _ => panic!("expected default DesktopState on active thread"),
        };
        state.workbench.open = false;

        let mut rt = Runtime::new(state, view, (1440.0, 960.0), Env::new(true, 2.0));
        rt.frame(0.0);

        let mk_ev = |seq: u64, run_id: &str, payload: ThreadEventPayload| ThreadEvent {
            seq,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId(run_id.into())),
            created_at: "2026-12-08T01:00:00Z".into(),
            payload,
        };

        // 1. Open Browser Tab 1 (`tab-alpha`)
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                1,
                "run_multi",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tc_b1".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                    summary: None,
                    input: Some(serde_json::json!({
                        "tabId": "tab-alpha",
                        "url": "https://alpha.example.test"
                    })),
                    parent_tool_use_id: None,
                },
            ));
            s.observe_automation_thread_event(&mk_ev(
                2,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_b1".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                    is_error: false,
                    output: Some(
                        serde_json::json!({
                            "tabId": "tab-alpha",
                            "url": "https://alpha.example.test"
                        })
                        .to_string(),
                    ),
                    parent_tool_use_id: None,
                },
            ));
        });

        // 2. Open Browser Tab 2 via `reuseTab: false` (no explicit tabId -> pending -> merged on completion)
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                3,
                "run_multi",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tc_b2".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                    summary: None,
                    input: Some(serde_json::json!({
                        "url": "https://beta.example.test",
                        "reuseTab": false
                    })),
                    parent_tool_use_id: None,
                },
            ));
            s.observe_automation_thread_event(&mk_ev(
                4,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_b2".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                    is_error: false,
                    output: Some(
                        serde_json::json!({
                            "tabId": "tab-beta",
                            "url": "https://beta.example.test"
                        })
                        .to_string(),
                    ),
                    parent_tool_use_id: None,
                },
            ));
        });

        // 3. Open Desktop App 1 (`Calculator` -> localized `计算器` deduplicates cleanly!)
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                5,
                "run_multi",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tc_c1".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    summary: None,
                    input: Some(serde_json::json!({ "app": "Calculator" })),
                    parent_tool_use_id: None,
                },
            ));
            s.observe_automation_thread_event(&mk_ev(
                6,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_c1".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    is_error: false,
                    output: Some(
                        serde_json::json!({
                            "window": {
                                "windowId": "win-calc-1",
                                "appName": "计算器",
                                "identity": { "bundleId": "com.apple.calculator" }
                            }
                        })
                        .to_string(),
                    ),
                    parent_tool_use_id: None,
                },
            ));
        });

        // 4. Open Desktop App 2 (`Notes`)
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                7,
                "run_multi",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tc_c2".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    summary: None,
                    input: Some(serde_json::json!({ "app": "Notes" })),
                    parent_tool_use_id: None,
                },
            ));
            s.observe_automation_thread_event(&mk_ev(
                8,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_c2".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    is_error: false,
                    output: Some(
                        serde_json::json!({
                            "window": {
                                "windowId": "win-notes-2",
                                "appName": "备忘录",
                                "identity": { "bundleId": "com.apple.Notes" }
                            }
                        })
                        .to_string(),
                    ),
                    parent_tool_use_id: None,
                },
            ));
        });

        // 5. Hard-blocked `com.apple.Terminal` fails -> temporary window must roll back completely!
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                9,
                "run_multi",
                ThreadEventPayload::ToolStarted {
                    tool_id: "tc_blocked".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    summary: None,
                    input: Some(serde_json::json!({ "app": "com.apple.Terminal" })),
                    parent_tool_use_id: None,
                },
            ));
            s.observe_automation_thread_event(&mk_ev(
                10,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_blocked".into(),
                    tool_name: "mcp__pigcode-computer-use__computer_open_app".into(),
                    is_error: true,
                    output: Some("hard-blocked terminal".into()),
                    parent_tool_use_id: None,
                },
            ));
        });
        rt.frame(0.0);

        // Exactly 4 independent stacked windows exist in this session (2 Browser + 2 CUA)!
        let visible_ids: Vec<String> = rt
            .state
            .cua_pip
            .visible_windows_for_thread(&active_tid)
            .into_iter()
            .map(|w| w.id.clone())
            .collect();
        assert_eq!(
            visible_ids,
            vec![
                "browser:tab-alpha",
                "browser:tab-beta",
                "cua:calculator",
                "cua:notes"
            ]
        );

        // Verify independent cascading geometry:
        // - Browser tabs cascade in-app (`tab-alpha` above `tab-beta`).
        // - CUA target apps render ONLY in standalone OS overlays (absent from main window) and
        //   cascade independently on screen (`calculator` slot 1 higher-left than `notes` slot 0).
        let alpha_pos = rt
            .find(&floating_preview_key("browser:tab-alpha", "header"))
            .expect("alpha header");
        let beta_pos = rt
            .find(&floating_preview_key("browser:tab-beta", "header"))
            .expect("beta header");
        assert!(
            alpha_pos.1 < beta_pos.1,
            "alpha header must peek above beta"
        );
        assert!(
            rt.find(&floating_preview_key("cua:calculator", "card"))
                .is_none(),
            "CUA previews must not render inside main window"
        );
        assert!(
            rt.find(&floating_preview_key("cua:notes", "card"))
                .is_none(),
            "CUA previews must not render inside main window"
        );
        assert_eq!(rt.state.cua_pip_overlays.shown_slot_count(), 2);
        assert_eq!(
            rt.state
                .cua_pip
                .window(&active_tid, "cua:notes")
                .map(|w| w.cascade_slot),
            Some(0),
            "newest CUA standalone window anchors at slot 0 independently of Browser tabs"
        );
        assert_eq!(
            rt.state
                .cua_pip
                .window(&active_tid, "cua:calculator")
                .map(|w| w.cascade_slot),
            Some(1),
            "older CUA standalone window cascades at slot 1"
        );

        // Click-to-front promotes `browser:tab-alpha` to top of z-order without pinning `pos`,
        // without hijacking the Agent's active browser tab (`tab-beta`), and without switching
        // Workbench's active CEF tab!
        let prev_agent_tab = rt
            .state
            .cua_pip
            .active_agent_browser_tab
            .get(&active_tid)
            .cloned();
        assert_eq!(prev_agent_tab.as_deref(), Some("tab-beta"));
        assert_eq!(
            rt.state
                .cua_pip
                .active_agent_cua_window
                .get(&active_tid)
                .map(String::as_str),
            Some("cua:notes")
        );
        rt.click(&floating_preview_key("browser:tab-alpha", "header"));
        rt.frame(0.0);
        assert_eq!(
            rt.state
                .cua_pip
                .top_visible_window_for_thread(&active_tid)
                .map(|w| w.id.as_str()),
            Some("browser:tab-alpha")
        );
        assert_eq!(
            rt.state
                .cua_pip
                .active_agent_browser_tab
                .get(&active_tid)
                .map(String::as_str),
            Some("tab-beta"),
            "user click-to-front must not hijack Agent's active browser tab"
        );
        assert_eq!(
            rt.state.workbench.browser_pane.tab_id, "tab-beta",
            "click-to-front on floating preview must not mutate Workbench's active CEF tab"
        );
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, "browser:tab-alpha")
                .and_then(|w| w.pos)
                .is_none(),
            "click-to-front without drag must not pin manual pos"
        );

        // Dismissing the active CUA standalone preview must NOT suppress the OS safety indicator
        // while desktop automation is still actively running!
        assert!(rt.state.cua_pip.should_show_indicator(false));
        rt.update(|s, _| {
            s.handle_cua_pip_overlay_command(
                ui::cua_pip_window_overlay::CuaPipOverlayCommand::Action {
                    thread_id: active_tid.clone(),
                    window_id: "cua:notes".into(),
                    action: ui::cua_pip_overlay::CuaPipAction::Dismiss,
                },
            );
        });
        rt.frame(0.0);
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, "cua:notes")
                .is_none(),
            "dismissed CUA standalone preview must hide"
        );
        assert_eq!(rt.state.cua_pip_overlays.shown_slot_count(), 1);
        assert!(
            rt.state.cua_pip.should_show_indicator(false),
            "OS safety indicator must remain visible while CUA is active even if standalone preview was dismissed"
        );
        // Re-restore notes visibility cleanly as a new run so cascade slots compact & notes sits on top.
        rt.update(|s, _| {
            let _ = s.cua_pip.upsert_cua_window(
                &active_tid,
                Some("run_multi_2".into()),
                None,
                Some("Notes"),
                Some("win-notes-2"),
                "备忘录",
                "桌面画面已更新".into(),
                true,
            );
            s.sync_cua_pip_overlays();
        });
        rt.frame(0.0);
        assert_eq!(rt.state.cua_pip_overlays.shown_slot_count(), 2);

        // Browser cards render `[◧]` workbench expand button in-app; CUA stays in standalone OS overlays.
        assert!(
            rt.find(&floating_preview_key("browser:tab-alpha", "workbench-btn"))
                .is_some()
        );

        // Opening `tab-alpha` in the right Workbench yields ONLY `browser:tab-alpha`, keeping
        // sibling browser tab in-app and both CUA standalone OS overlays visible!
        rt.click(&floating_preview_key("browser:tab-alpha", "workbench-btn"));
        rt.frame(0.0);
        assert!(
            rt.find(&floating_preview_key("browser:tab-alpha", "card"))
                .is_none()
        );
        assert!(
            rt.find(&floating_preview_key("browser:tab-beta", "card"))
                .is_some()
        );
        assert_eq!(rt.state.cua_pip_overlays.shown_slot_count(), 2);
        rt.update(|s, _| s.workbench.open = false);
        rt.frame(0.0);

        // `browser_finalize_tabs` cleanly removes closed tabs listed in `closed`.
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                11,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_fin".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_finalize_tabs".into(),
                    is_error: false,
                    output: Some(
                        serde_json::json!({
                            "kept": [{ "tabId": "tab-alpha", "status": "deliverable" }],
                            "closed": ["tab-beta"]
                        })
                        .to_string(),
                    ),
                    parent_tool_use_id: None,
                },
            ));
        });
        rt.frame(0.0);
        assert!(
            rt.find(&floating_preview_key("browser:tab-beta", "card"))
                .is_none()
        );
        assert!(
            rt.find(&floating_preview_key("browser:tab-alpha", "card"))
                .is_some()
        );

        // Switching to another thread isolates this session's preview stack completely, while
        // background thread events still close/clean up the background session's windows!
        rt.update(|s, _| s.open_thread("thread_other"));
        rt.frame(0.0);
        assert!(
            rt.find(&floating_preview_key("browser:tab-alpha", "card"))
                .is_none()
        );
        assert_eq!(
            rt.state.cua_pip_overlays.shown_slot_count(),
            0,
            "switching away must immediately hide standalone OS CUA preview overlays"
        );
        rt.update(|s, _| {
            s.observe_automation_thread_event(&mk_ev(
                12,
                "run_multi",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tc_bg_close".into(),
                    tool_name: "mcp__pigcode-browser-use__browser_close_tab".into(),
                    is_error: false,
                    output: Some(serde_json::json!({ "closed": "tab-alpha" }).to_string()),
                    parent_tool_use_id: None,
                },
            ));
        });
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, "browser:tab-alpha")
                .is_none(),
            "background thread browser_close_tab must still clean up its floating window"
        );
        // Switching back restores the remaining 2 CUA standalone OS overlays!
        rt.update(|s, _| s.open_thread(&active_tid));
        rt.frame(0.0);
        assert!(
            rt.find(&floating_preview_key("browser:tab-alpha", "card"))
                .is_none()
        );
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, "cua:calculator")
                .is_some_and(|s| s.shown)
        );
        assert!(
            rt.state
                .cua_pip_overlays
                .slot_for(&active_tid, "cua:notes")
                .is_some_and(|s| s.shown)
        );
        // Verify 6+ cascading unpinned Browser windows never collide at identical resolved positions!
        rt.update(|s, _| {
            for i in 1..=6 {
                let _ = s.cua_pip.upsert_browser_window(
                    &active_tid,
                    &format!("tab-cascade-{i}"),
                    Some("run_multi".into()),
                    None,
                    format!("Tab {i}"),
                    None,
                    "页面已更新".into(),
                    true,
                );
            }
        });
        let positions: Vec<[i32; 2]> = rt
            .state
            .cua_pip
            .visible_browser_windows_for_thread(&active_tid)
            .into_iter()
            .map(|w| {
                let [x, y] = w.resolved_position([1440.0, 960.0], 0.0);
                [x.round() as i32, y.round() as i32]
            })
            .collect();
        let unique: std::collections::HashSet<[i32; 2]> = positions.iter().copied().collect();
        assert_eq!(
            unique.len(),
            positions.len(),
            "all visible unpinned cascading windows must have unique coordinates: {positions:?}"
        );
    }

    #[test]
    fn composer_context_popover_renders_openbot_segmented_bar() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1320.0, 860.0),
            Env::new(true, 2.0),
        );
        rt.update(|s, _| scene_composer_context_popover_light(s));
        rt.frame(0.0);
        assert!(rt.find("composer-context-popover").is_some());
        assert!(rt.find("composer-context-segmented-bar").is_some());
    }

    #[test]
    fn audit_p0_10_pip_background_completion_dismissed_multihost_hotkey_and_perm_dropdown() {
        use pigcode_protocol::{HostId, RunId, ThreadEvent, ThreadEventPayload, ThreadId};

        let mut state = DesktopState::default();
        let active_tid = match &state.home_view {
            crate::state::HomeView::Thread(tid) => tid.clone(),
            _ => panic!("expected default DesktopState on active thread"),
        };
        state.local_host_id = Some(HostId("host_local".into()));
        state.workbench.open = false;

        let mut rt = Runtime::new(state, view, (1320.0, 1200.0), Env::new(true, 2.0));
        rt.frame(0.0);

        // 1. Remote host automation events are ignored and never mount local PiP.
        let remote_ev = ThreadEvent {
            seq: 1,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_remote".into())),
            created_at: "2026-12-07T00:00:00Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "t_remote".into(),
                tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                summary: None,
                input: Some(serde_json::json!({ "url": "https://remote.example" })),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| {
            s.observe_automation_thread_event_for_host(&HostId("host_remote".into()), &remote_ev);
        });
        assert!(
            rt.state
                .cua_pip
                .visible_windows_for_thread(&active_tid)
                .is_empty()
        );

        // 2. Local host ToolStarted mounts PiP; dismissing persists across same run_id and resets on new run_id.
        let run1_ev1 = ThreadEvent {
            seq: 2,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_1".into())),
            created_at: "2026-12-07T00:00:01Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "t_1".into(),
                tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                summary: None,
                input: Some(serde_json::json!({ "url": "https://example.com" })),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| {
            s.observe_automation_thread_event_for_host(&HostId("host_local".into()), &run1_ev1);
        });
        let win_id = format!("browser:workbench-browser-{active_tid}");
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, &win_id)
                .is_some_and(|w| w.active && w.should_show())
        );

        rt.update(|s, _| s.cua_pip.dismiss_window(&active_tid, &win_id));
        let run1_ev2 = ThreadEvent {
            seq: 3,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_1".into())),
            created_at: "2026-12-07T00:00:02Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "t_2".into(),
                tool_name: "mcp__pigcode-browser-use__browser_snapshot".into(),
                summary: None,
                input: None,
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&run1_ev2));
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, &win_id)
                .is_some_and(|w| !w.should_show()),
            "dismissing PiP must remain dismissed for subsequent tools in the same run"
        );

        let run2_ev = ThreadEvent {
            seq: 4,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_2".into())),
            created_at: "2026-12-07T00:00:03Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "t_3".into(),
                tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                summary: None,
                input: Some(serde_json::json!({ "url": "https://example.org" })),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&run2_ev));
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, &win_id)
                .is_some_and(|w| w.active && w.should_show()),
            "new run_id must re-enable PiP visibility"
        );

        // 3. Switching away from active_tid mid-run still flips preview.active = false on RunCompleted.
        rt.update(|s, _| s.home_view = crate::state::HomeView::NewThread);
        let done_ev = ThreadEvent {
            seq: 5,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_2".into())),
            created_at: "2026-12-07T00:00:04Z".into(),
            payload: ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&done_ev));
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, &win_id)
                .is_some_and(|w| !w.active),
            "background thread RunCompleted must clear active state"
        );

        // 4. Kill-switch hotkey validation rejects bare/malformed/duplicate/unsupported keys.
        assert!(crate::state_sync::validate_kill_switch_hotkey("").is_err());
        assert!(crate::state_sync::validate_kill_switch_hotkey("a").is_err());
        assert!(crate::state_sync::validate_kill_switch_hotkey("Ctrl+").is_err());
        assert!(crate::state_sync::validate_kill_switch_hotkey("Ctrl+Ctrl+Esc").is_err());
        assert!(crate::state_sync::validate_kill_switch_hotkey("Ctrl+Shift+FooBarKey").is_err());
        assert!(crate::state_sync::validate_kill_switch_hotkey("Ctrl+Shift+Esc").is_ok());

        // 5. Settings -> BrowserUse uses Capsule Dropdown for 默认浏览器 (内置浏览器 / Google Chrome).
        rt.update(|s, _| {
            s.open_settings(SettingsSection::BrowserUse);
        });
        rt.frame(0.0);
        assert!(rt.find("settings-bu-default-browser").is_some());
        rt.click("settings-bu-default-browser");
        rt.frame(0.0);
        assert!(rt.find("settings-bu-default-browser-popover").is_some());
        assert!(rt.find("settings-bu-default-browser-opt-0").is_some());
        assert!(rt.find("settings-bu-default-browser-opt-1").is_some());
    }

    #[test]
    fn zcode_settings_composer_cua_entry_and_html_click_wiring() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 900.0),
            Env::new(true, 2.0),
        );

        // 1. Composer CUA entry button is shown on local macOS/Windows when both builtin:computer-use
        //    and settings.show_cua_composer_entry are enabled, and navigates to Settings -> 电脑控制.
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            rt.update(|s, _| {
                s.toggle_mcp_server("builtin:computer-use", true);
                s.settings.show_cua_composer_entry = true;
            });
            rt.frame(0.0);
            assert!(rt.find("composer-cua-entry-btn").is_some());

            // Toggling setting off hides the composer entry button.
            rt.update(|s, _| s.settings.show_cua_composer_entry = false);
            rt.frame(0.0);
            assert!(rt.find("composer-cua-entry-btn").is_none());

            // Re-enabling and clicking jumps straight to Settings -> 电脑控制.
            rt.update(|s, _| s.settings.show_cua_composer_entry = true);
            rt.frame(0.0);
            rt.click("composer-cua-entry-btn");
            rt.frame(0.0);
            assert_eq!(rt.state.nav, PrimaryNav::Settings);
            assert_eq!(rt.state.settings.section, SettingsSection::ComputerUse);

            // Live cold-start regression guard: even when `settings.mcp_servers` is empty
            // (Settings has not been opened yet), `composer.available_mcps` must surface the
            // composer CUA entry button immediately.
            rt.update(|s, _| {
                s.nav = PrimaryNav::Home;
                let cu_entry = s
                    .settings
                    .mcp_servers
                    .iter()
                    .find(|m| m.id == "builtin:computer-use")
                    .cloned()
                    .expect("sample builtin:computer-use entry");
                s.settings.mcp_servers.clear();
                s.composer.available_mcps = vec![cu_entry];
            });
            rt.frame(0.0);
            assert!(
                rt.find("composer-cua-entry-btn").is_some(),
                "composer CUA button must render on live cold start via composer.available_mcps"
            );
        }

        // 2. HTML file click opens built-in browser via loopback preview server when enabled.
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("demo.html"), "<!doctype html><h1>Hi</h1>").unwrap();
        rt.update(|s, _| {
            s.nav = PrimaryNav::Home;
            s.workbench.files =
                crate::workspace_fs::WorkspaceFilesState::from_root(tmp.path().to_path_buf());
            s.workbench.open = true;
            s.workbench.active_tab_id = Some("tab:files".into());
            s.settings.browser_html_click_opens_browser = true;
        });
        rt.frame(0.0);
        rt.click("tree-file-demo.html");
        rt.frame(0.0);
        assert!(
            matches!(
                rt.state.workbench.active_tab().map(|t| &t.kind),
                Some(WorkbenchTabKind::Browser)
            ),
            "clicking .html with html-click-opens-browser enabled must open built-in browser tab"
        );
        assert!(
            rt.state
                .workbench
                .browser_pane
                .url
                .starts_with("http://127.0.0.1:")
                && rt.state.workbench.browser_pane.url.ends_with("/demo.html"),
            "built-in browser URL should target the loopback workspace HTML preview server, got {}",
            rt.state.workbench.browser_pane.url
        );
    }

    #[test]
    fn round2_merge_gate_browser_tab_isolation_and_dismiss_invariants() {
        use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload, ThreadId};

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 900.0),
            Env::new(true, 2.0),
        );
        let active_tid = match &rt.state.home_view {
            crate::state::HomeView::Thread(id) => id.clone(),
            other => panic!("expected Thread view, got {other:?}"),
        };

        // 1. User opens Workbench on Agent tab `tab-alpha`. When Agent subsequently opens `tab-beta`
        //    in the same session, Workbench must NOT be hijacked to `tab-beta`, and `tab-beta` must
        //    still register for its in-app floating preview.
        rt.update(|s, _| {
            s.open_workbench_browser_tab(
                "tab-alpha",
                Some(&active_tid),
                Some("https://alpha.example"),
            );
            let _ = s.cua_pip.upsert_browser_window(
                &active_tid,
                "tab-alpha",
                Some("run_r2".into()),
                None,
                "Alpha".into(),
                Some("https://alpha.example".into()),
                "页面已更新".into(),
                true,
            );
        });
        assert_eq!(rt.state.workbench.browser_pane.tab_id, "tab-alpha");

        let ev_beta = ThreadEvent {
            seq: 1,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_r2".into())),
            created_at: "2026-12-08T00:00:00Z".into(),
            payload: ThreadEventPayload::ToolCompleted {
                tool_id: "tc_beta".into(),
                tool_name: "mcp__pigcode-browser-use__browser_open".into(),
                is_error: false,
                output: Some(
                    serde_json::json!({
                        "tabId": "tab-beta",
                        "url": "https://beta.example"
                    })
                    .to_string(),
                ),
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&ev_beta));
        assert_eq!(
            rt.state.workbench.browser_pane.tab_id, "tab-alpha",
            "background Agent tab activity must NOT hijack user's open Workbench browser tab"
        );
        assert!(
            rt.state
                .workbench
                .browser_pane
                .tab_entry("tab-beta")
                .is_some(),
            "background Agent tab must still be tracked in open_tabs for floating preview"
        );

        // 2. Closing the Workbench tab `tab:browser:tab-alpha` detaches the Agent tab back to its
        //    in-app floating preview without deleting `tab-alpha` from `open_tabs`.
        rt.update(|s, _| s.workbench.close_tab("tab:browser:tab-alpha"));
        assert!(
            rt.state
                .workbench
                .browser_pane
                .tab_entry("tab-alpha")
                .is_some(),
            "closing an Agent tab in Workbench must detach, not kill the live Agent CEF tab"
        );

        // 3. Opening command palette must NOT reset `seen_answer_turn_key` (prevents re-popping
        //    dismissed Full View answer bubbles).
        rt.update(|s, tx| {
            s.workbench.full_view_chat.seen_answer_turn_key = Some("turn-42".into());
            s.open_command_palette(tx);
        });
        assert_eq!(
            rt.state
                .workbench
                .full_view_chat
                .seen_answer_turn_key
                .as_deref(),
            Some("turn-42")
        );

        // 4. Dismissing a floating preview whose `run_id` is `None` must stay dismissed.
        rt.update(|s, _| {
            let _ = s.cua_pip.upsert_cua_window(
                &active_tid,
                None,
                None,
                Some("Calculator"),
                None,
                "计算器",
                "桌面画面已更新".into(),
                true,
            );
            s.cua_pip.dismiss_window(&active_tid, "cua:calculator");
        });
        assert!(
            rt.state
                .cua_pip
                .window(&active_tid, "cua:calculator")
                .is_some_and(|w| w.is_dismissed_for_current_run() && !w.should_show()),
            "manual/None run_id preview must stay dismissed after dismiss_window"
        );
    }

    #[test]
    fn browser_responsive_handles_and_takeover_pill_pin_to_correct_edges() {
        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1440.0, 900.0),
            Env::new(true, 2.0),
        );
        let active_tid = match &rt.state.home_view {
            crate::state::HomeView::Thread(id) => id.clone(),
            other => panic!("expected Thread view, got {other:?}"),
        };

        rt.update(|s, _| {
            s.open_workbench_browser(Some("http://127.0.0.1:18765/qa_page.html"));
            s.workbench.browser_pane.connected = true;
            s.workbench.browser_pane.frame_count = 1;
            s.workbench.browser_pane.responsive_mode = true;
            s.workbench.browser_pane.set_responsive_viewport(393, 852);
            s.workbench.browser_pane.control_state =
                pigcode_browser_engine::TabControlState::AgentControlled {
                    thread_id: active_tid.clone(),
                    run_id: "run_pin_qa".to_owned(),
                };
        });
        rt.frame(0.0);
        // Second frame picks up `handle_layout` stage bounds into responsive display sizing.
        rt.frame(0.0);

        let (fx, fy) = rt
            .find("wb-browser-responsive-frame")
            .expect("responsive frame");
        let (rx, ry) = rt
            .find("wb-browser-resize-right")
            .expect("right resize handle");
        let (bx, by) = rt
            .find("wb-browser-resize-bottom")
            .expect("bottom resize handle");
        let (cx, cy) = rt
            .find("wb-browser-resize-corner")
            .expect("corner resize handle");

        assert!(
            rx > fx + 50.0 && (ry - fy).abs() <= 2.0,
            "right resize handle ({rx}, {ry}) must sit vertically centered along right edge of frame ({fx}, {fy})"
        );
        assert!(
            (bx - fx).abs() <= 2.0 && by > fy + 50.0,
            "bottom resize handle ({bx}, {by}) must sit horizontally centered along bottom edge of frame ({fx}, {fy})"
        );
        assert!(
            cx > fx + 50.0 && cy > fy + 50.0,
            "corner resize handle ({cx}, {cy}) must sit at bottom-right corner of frame ({fx}, {fy})"
        );

        let (vx, vy) = rt.find("wb-browser-viewport-box").expect("viewport box");
        let (tx, ty) = rt.find("wb-browser-takeover-bar").expect("takeover pill");
        assert!(
            (tx - vx).abs() <= 4.0 && ty > vy + 100.0,
            "takeover pill ({tx}, {ty}) must sit horizontally centered near bottom of viewport ({vx}, {vy})"
        );
    }

    #[test]
    fn legacy_persisted_workbench_layout_drops_computer_use_and_preserves_other_tabs() {
        use crate::host_bridge::DesktopUiPrefs;
        use crate::state::{PersistedWorkbenchLayout, WorkbenchTabKind};

        let legacy_json = serde_json::json!({
            "tabs": [
                {
                    "id": "tab:computer-use",
                    "kind": "ComputerUse",
                    "title": "桌面控制",
                    "closable": true,
                    "preview": false
                },
                {
                    "id": "tab:computer-use-snake",
                    "kind": "computer_use",
                    "title": "桌面控制",
                    "closable": true,
                    "preview": false
                },
                {
                    "id": "tab:browser:tab-1",
                    "kind": "Browser",
                    "title": "内置浏览器",
                    "closable": true,
                    "preview": false
                },
                {
                    "id": "tab:files",
                    "kind": "Files",
                    "title": "文件",
                    "closable": true,
                    "preview": false
                },
                {
                    "id": "tab:diff",
                    "kind": "Diff",
                    "title": "改动",
                    "closable": true,
                    "preview": false
                },
                {
                    "id": "tab:terminal:1",
                    "kind": { "Terminal": 1 },
                    "title": "终端 1",
                    "closable": true,
                    "preview": false
                }
            ],
            "activeTabId": "tab:computer-use"
        });

        let layout: PersistedWorkbenchLayout = serde_json::from_value(legacy_json)
            .expect("legacy layout with ComputerUse must deserialize without failing");
        let kinds: Vec<WorkbenchTabKind> = layout.tabs.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                WorkbenchTabKind::Browser,
                WorkbenchTabKind::Files,
                WorkbenchTabKind::Diff,
                WorkbenchTabKind::Terminal(1),
            ]
        );
        // Dangling active_tab_id referencing the dropped ComputerUse tab falls back cleanly.
        assert_eq!(layout.active_tab_id.as_deref(), Some("tab:browser:tab-1"));

        // Also verify fault-tolerant deserialization: malformed elements, empty/duplicate IDs,
        // `tab:new:N` sequence advancement, Dark theme applied to restored terminals,
        // ComputerUse-only layouts, and corrupted `workbenchLayout` preserving unrelated prefs.
        let noisy_json = serde_json::json!({
            "tabs": [
                { "corrupted": 42 },
                "not-an-object",
                { "id": "", "kind": "Files", "title": "empty-id" },
                { "id": "   ", "kind": "Files", "title": "ws-id" },
                { "id": "tab:cu", "kind": "ComputerUse", "title": "legacy" },
                { "id": "tab:files", "kind": "Files", "title": "文件（首项）" },
                { "id": "tab:files", "kind": "Diff", "title": "重复 ID 应被忽略" },
                { "id": "tab:new:7", "kind": "NewTab", "title": "新标签页" },
                { "id": "tab:terminal:2", "kind": { "Terminal": 2 }, "title": "终端 2" }
            ],
            "activeTabId": "tab:cu"
        });
        let noisy: PersistedWorkbenchLayout = serde_json::from_value(noisy_json)
            .expect("malformed elements and duplicate IDs must be skipped cleanly");
        let noisy_ids: Vec<&str> = noisy.tabs.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(noisy_ids, vec!["tab:files", "tab:new:7", "tab:terminal:2"]);
        assert_eq!(noisy.tabs[0].kind, WorkbenchTabKind::Files);
        assert_eq!(noisy.active_tab_id.as_deref(), Some("tab:files"));

        let prefs_json = serde_json::json!({
            "themeMode": "Dark",
            "workbenchLayout": {
                "tabs": [
                    { "id": "tab:cu", "kind": "ComputerUse", "title": "legacy" },
                    { "id": "tab:new:7", "kind": "NewTab", "title": "新标签页" },
                    { "id": "tab:terminal:2", "kind": { "Terminal": 2 }, "title": "终端 2" }
                ],
                "activeTabId": "tab:cu"
            }
        });
        let prefs: DesktopUiPrefs =
            serde_json::from_value(prefs_json).expect("DesktopUiPrefs with legacy workbenchLayout");
        let mut state = DesktopState::new_live();
        state.apply_ui_prefs(prefs);
        assert_eq!(state.workbench.tabs.len(), 2);
        assert_eq!(state.workbench.active_tab_id.as_deref(), Some("tab:new:7"));
        assert_eq!(state.workbench.next_new_tab_seq, 8);
        assert_eq!(state.workbench.next_terminal_seq, 3);
        assert!(
            !state
                .workbench
                .terminals
                .get(&2)
                .expect("restored terminal 2")
                .light_theme,
            "restored terminal must inherit Dark theme from DesktopUiPrefs"
        );
        state.workbench.open_new_tab();
        assert_eq!(
            state.workbench.active_tab_id.as_deref(),
            Some("tab:new:8"),
            "subsequent open_new_tab must not collide with restored tab:new:7"
        );

        // ComputerUse-only layout drops all tabs cleanly without crashing.
        let cu_only_json = serde_json::json!({
            "tabs": [
                { "id": "tab:cu", "kind": "ComputerUse", "title": "legacy" }
            ],
            "activeTabId": "tab:cu"
        });
        let cu_only: PersistedWorkbenchLayout =
            serde_json::from_value(cu_only_json).expect("ComputerUse-only layout must deserialize");
        assert!(cu_only.tabs.is_empty());
        assert!(cu_only.active_tab_id.is_none());
        let mut empty_state = DesktopState::new_live();
        empty_state.workbench.restore_persisted_layout(cu_only);
        assert!(empty_state.workbench.tabs.is_empty());
        assert!(empty_state.workbench.active_tab_id.is_none());

        // Corrupted `workbenchLayout` inside `DesktopUiPrefs` must degrade to `None` while
        // preserving unrelated user settings (theme, onboarding, favorite models).
        let corrupted_prefs_json = serde_json::json!({
            "themeMode": "Dark",
            "onboardingCompleted": true,
            "favoriteModels": ["claude-sonnet-4"],
            "workbenchLayout": { "tabs": "not-an-array" }
        });
        let corrupted_prefs: DesktopUiPrefs = serde_json::from_value(corrupted_prefs_json)
            .expect("corrupted workbenchLayout must not fail DesktopUiPrefs deserialization");
        assert_eq!(corrupted_prefs.theme_mode.as_deref(), Some("Dark"));
        assert_eq!(corrupted_prefs.onboarding_completed, Some(true));
        assert_eq!(corrupted_prefs.favorite_models, vec!["claude-sonnet-4"]);
        assert!(corrupted_prefs.workbench_layout.is_none());
    }

    #[test]
    fn slash_computer_live_mode_attaches_skill_from_composer_and_skips_shadowed() {
        use crate::ui::cua_pip_overlay::CuaPipAction;
        use pigcode_protocol::{
            RunId, SkillScope, SkillSource, SkillSummary, ThreadEvent, ThreadEventPayload, ThreadId,
        };

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1320.0, 860.0),
            Env::new(true, 2.0),
        );
        let active_tid = match &rt.state.home_view {
            crate::state::HomeView::Thread(tid) => tid.clone(),
            _ => panic!("expected active thread"),
        };

        let mk_skill =
            |id: &str, name: &str, slug: &str, enabled: bool, shadowed_by: Option<&str>| {
                SkillSummary {
                    id: id.into(),
                    name: name.into(),
                    slug: slug.into(),
                    description: "test skill".into(),
                    scope: SkillScope::Global {},
                    source: SkillSource::ManagedGlobal {},
                    pack: None,
                    enabled,
                    shadowed_by: shadowed_by.map(ToOwned::to_owned),
                    diagnostic: None,
                    file_count: 1,
                    editable: false,
                }
            };

        // Simulate live mode before Settings -> Skills is opened: `settings.skills` is empty,
        // while `composer.available_skills` holds both shadowed and active skills.
        rt.update(|s, _| {
            s.settings.skills.clear();
            s.composer.available_skills = vec![
                mk_skill(
                    "shadowed-cu",
                    "computer-use",
                    "computer-use",
                    true,
                    Some("active-cu"),
                ),
                mk_skill("active-cu", "Computer-Use", "computer-use", true, None),
                mk_skill("disabled-bu", "browser-use", "browser-use", false, None),
                mk_skill(
                    "legacy-bu",
                    "pigcode-browser-use",
                    "pigcode-browser-use",
                    true,
                    None,
                ),
            ];
        });

        rt.update(|s, tx| {
            let res = s.try_execute_slash_command("/computer 打开计算器", tx);
            assert!(matches!(res, Some(Some(ref p)) if p.contains("`computer-use`")));
        });
        assert_eq!(rt.state.composer.pending_skills.len(), 1);
        assert_eq!(rt.state.composer.pending_skills[0].id, "active-cu");
        assert_eq!(rt.state.composer.pending_skills[0].name, "Computer-Use");

        // `/browser` falls back to active legacy `pigcode-browser-use` when new name is disabled.
        rt.update(|s, tx| {
            s.composer.pending_skills.clear();
            let res = s.try_execute_slash_command("/browser 查看文档", tx);
            assert!(matches!(res, Some(Some(ref p)) if p.contains("`browser-use`")));
        });
        assert_eq!(rt.state.composer.pending_skills.len(), 1);
        assert_eq!(rt.state.composer.pending_skills[0].id, "legacy-bu");

        // Uppercase read-only CUA tools (`MCP__COMPUTER-USE__COMPUTER_WINDOWS`) must hit the
        // read-only filter and NOT mount a floating preview window.
        let readonly_upper = ThreadEvent {
            seq: 1,
            thread_id: ThreadId(active_tid.clone()),
            run_id: Some(RunId("run_ro".into())),
            created_at: "2026-12-08T00:00:00Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "tc_ro".into(),
                tool_name: "MCP__COMPUTER-USE__COMPUTER_WINDOWS".into(),
                summary: None,
                input: None,
                parent_tool_use_id: None,
            },
        };
        rt.update(|s, _| s.observe_automation_thread_event(&readonly_upper));
        assert!(
            rt.state
                .cua_pip
                .visible_windows_for_thread(&active_tid)
                .is_empty(),
            "uppercase read-only computer_windows tool must not open a floating CUA card"
        );

        // CUA FocusTargetApp falls back to `window_preview.label` when `target_app` is placeholder.
        rt.update(|s, _| {
            let res = s.cua_pip.upsert_cua_window(
                &active_tid,
                Some("run_fb".into()),
                None,
                None,
                Some("win-42"),
                "桌面控制",
                "桌面画面已更新".into(),
                true,
            );
            let cache_key = s
                .cua_pip
                .window(&active_tid, &res.window_id)
                .expect("cua window")
                .preview_cache_key();
            s.workbench
                .computer_use_pane
                .window_previews
                .entry(cache_key)
                .or_default()
                .label = "备忘录".into();
            s.handle_cua_pip_action(&active_tid, &res.window_id, CuaPipAction::FocusTargetApp);
        });
        assert_eq!(
            rt.state
                .workbench
                .computer_use_pane
                .last_focused_app()
                .as_deref(),
            Some("备忘录")
        );
    }

    #[test]
    fn classify_automation_tool_matches_new_and_legacy_computer_and_browser_names() {
        use crate::state::AutomationPreviewKind;
        use crate::state_sync::classify_automation_tool;

        for (tool, expected_bare) in [
            ("mcp__desktop-control__computer_click", "computer_click"),
            ("mcp__desktop-control__computer_appshot", "computer_appshot"),
            ("mcp__desktop-control__click", "click"),
            ("MCP__DESKTOP-CONTROL__SCREENSHOT", "SCREENSHOT"),
            ("desktop-control/computer_click", "computer_click"),
            ("mcp__computer-use__computer_open_app", "computer_open_app"),
            ("mcp__computer-use__click", "click"),
            ("MCP__COMPUTER-USE__SCREENSHOT", "SCREENSHOT"),
            (
                "mcp__pigcode-computer-use__computer_appshot",
                "computer_appshot",
            ),
            ("mcp__pigcode-computer-use__click", "click"),
            ("computer-use/computer_click", "computer_click"),
        ] {
            assert_eq!(
                classify_automation_tool(tool),
                Some((AutomationPreviewKind::ComputerUse, expected_bare)),
                "expected ComputerUse for `{tool}`"
            );
        }

        for (tool, expected_bare) in [
            ("mcp__browser-use__browser_open", "browser_open"),
            ("mcp__browser-use__navigate", "navigate"),
            ("MCP__BROWSER-USE__SNAPSHOT", "SNAPSHOT"),
            ("mcp__pigcode-browser-use__browser_open", "browser_open"),
            ("mcp__pigcode-browser-use__navigate", "navigate"),
            ("browser-use:browser_screenshot", "browser_screenshot"),
        ] {
            assert_eq!(
                classify_automation_tool(tool),
                Some((AutomationPreviewKind::Browser, expected_bare)),
                "expected Browser for `{tool}`"
            );
        }

        // External `cua-driver` and unrelated tools must NOT be misclassified as built-in CUA/Browser.
        assert_eq!(classify_automation_tool("mcp__cua-driver__click"), None);
        assert_eq!(classify_automation_tool("read_file"), None);
        assert_eq!(classify_automation_tool(""), None);
    }

    #[test]
    fn external_cua_driver_conflict_detection_and_settings_disable_control() {
        use crate::ui::settings_computer_use::conflicting_external_cua_driver_servers;
        use pigcode_protocol::{McpServerEntry, McpServerScope, McpServerSource, McpTransport};
        use std::collections::BTreeMap;

        let mk_stdio = |id: &str,
                        name: &str,
                        source: McpServerSource,
                        enabled: bool,
                        cmd: &str,
                        args: Vec<&str>| McpServerEntry {
            id: id.into(),
            name: name.into(),
            scope: McpServerScope::Global {},
            source,
            pack: None,
            transport: McpTransport::Stdio {
                command: cmd.into(),
                args: args.into_iter().map(Into::into).collect(),
                cwd: None,
                env: BTreeMap::new(),
                secret_env_keys: Vec::new(),
            },
            enabled,
            agent_allowlist: Vec::new(),
            shadowed_by: None,
            last_probe: None,
        };

        let servers = vec![
            mk_stdio(
                "builtin:cua-driver",
                "cua-driver",
                McpServerSource::Builtin {},
                true,
                "cua-driver",
                vec![],
            ),
            mk_stdio(
                "ext:claude:cua-driver-by-name",
                "CUA-Driver",
                McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: Some("~/.claude.json".into()),
                },
                true,
                "npx",
                vec!["-y", "other-pkg"],
            ),
            mk_stdio(
                "ext:claude:cua-driver-disabled",
                "cua-driver",
                McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: Some("~/.claude.json".into()),
                },
                false,
                "cua-driver",
                vec![],
            ),
            mk_stdio(
                "ext:claude:by-command",
                "desktop-helper",
                McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: None,
                },
                true,
                "/usr/local/bin/CUA-DRIVER",
                vec![],
            ),
            mk_stdio(
                "ext:claude:by-args",
                "mcp-runner",
                McpServerSource::Managed {},
                true,
                "npx",
                vec!["-y", "@vendor/cua-driver-mcp"],
            ),
            mk_stdio(
                "ext:claude:cua-driver-id-only",
                "generic-tool",
                McpServerSource::Managed {},
                true,
                "node",
                vec!["index.js"],
            ),
            mk_stdio(
                "ext:codex:underscore-name",
                "my_cua_driver",
                McpServerSource::ExternalCli {
                    cli: "codex".into(),
                    path: Some("~/.codex/config.toml".into()),
                },
                true,
                "python3",
                vec!["server.py"],
            ),
            McpServerEntry {
                id: "ext:http:cua".into(),
                name: "remote-desktop-mcp".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Managed {},
                pack: None,
                transport: McpTransport::Http {
                    url: "http://127.0.0.1:9999/cua-driver/mcp".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            McpServerEntry {
                id: "ext:sse:cua-underscore".into(),
                name: "sse-desktop-mcp".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Managed {},
                pack: None,
                transport: McpTransport::Sse {
                    url: "https://internal.example/cua_driver/sse".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            mk_stdio(
                "ext:claude:unrelated",
                "context7",
                McpServerSource::Managed {},
                true,
                "npx",
                vec!["-y", "@upstash/context7-mcp"],
            ),
        ];

        // When builtin:computer-use is OFF, report zero conflicts.
        assert!(conflicting_external_cua_driver_servers(&servers, false).is_empty());

        // When builtin:computer-use is ON, match enabled external servers by name/id/command/args/url
        // (supporting both `cua-driver` and `cua_driver`), ignoring disabled and `builtin:` servers.
        let found_ids: Vec<&str> = conflicting_external_cua_driver_servers(&servers, true)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(
            found_ids,
            vec![
                "ext:claude:cua-driver-by-name",
                "ext:claude:by-command",
                "ext:claude:by-args",
                "ext:claude:cua-driver-id-only",
                "ext:codex:underscore-name",
                "ext:http:cua",
                "ext:sse:cua-underscore",
            ]
        );

        // End-to-end Settings UI: 2+ simultaneous conflicting servers sharing the same name render
        // independent flat-hairline conflict rows and disable buttons that act independently.
        let mut state = DesktopState::default();
        state.toggle_mcp_server("builtin:computer-use", true);
        state.settings.mcp_servers.push(mk_stdio(
            "ext:claude:cua-driver",
            "cua-driver",
            McpServerSource::ExternalCli {
                cli: "claude".into(),
                path: Some("~/.claude.json".into()),
            },
            true,
            "npx",
            vec!["-y", "cua-driver"],
        ));
        state.settings.mcp_servers.push(mk_stdio(
            "ext:codex:cua-driver",
            "cua-driver",
            McpServerSource::ExternalCli {
                cli: "codex".into(),
                path: Some("~/.codex/config.toml".into()),
            },
            true,
            "npx",
            vec!["-y", "cua_driver"],
        ));
        state.open_settings(SettingsSection::ComputerUse);

        let mut rt = Runtime::new(state, view, (1320.0, 960.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.find("settings-cu-open-pane-btn").is_none());
        assert!(rt.find("settings-cu-external-cua-conflict").is_some());
        assert!(rt.find("settings-cu-disable-external-cua").is_some());
        assert!(rt.find("settings-cu-external-cua-conflict-1").is_some());
        assert!(rt.find("settings-cu-disable-external-cua-1").is_some());

        // Disabling the second conflict leaves the first enabled and still shown.
        rt.click("settings-cu-disable-external-cua-1");
        rt.frame(0.0);
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.id == "ext:codex:cua-driver")
                .is_some_and(|s| !s.enabled),
            "second disable button must disable only the second external cua-driver MCP"
        );
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.id == "ext:claude:cua-driver")
                .is_some_and(|s| s.enabled),
            "first external cua-driver MCP must remain enabled"
        );
        assert!(rt.find("settings-cu-external-cua-conflict").is_some());
        assert!(rt.find("settings-cu-external-cua-conflict-1").is_none());

        // Disabling the remaining conflict clears all conflict rows.
        rt.click("settings-cu-disable-external-cua");
        rt.frame(0.0);
        assert!(
            rt.state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.id == "ext:claude:cua-driver")
                .is_some_and(|s| !s.enabled),
            "clicking disable button must disable external cua-driver MCP in Pigcode"
        );
        assert!(rt.find("settings-cu-external-cua-conflict").is_none());
        assert!(rt.find("settings-cu-disable-external-cua").is_none());

        // Remote-host Settings -> ComputerUse view also renders conflict control and disables cleanly.
        let mut remote_state = DesktopState {
            live_mode: true,
            local_host_id: Some(pigcode_protocol::HostId("host_local".into())),
            ..DesktopState::default()
        };
        remote_state.settings.active_host_id = "host_remote".into();
        remote_state.settings.mcp_servers.push(mk_stdio(
            "ext:remote:cua-driver",
            "cua-driver",
            McpServerSource::ExternalCli {
                cli: "claude".into(),
                path: Some("~/.claude.json".into()),
            },
            true,
            "cua-driver",
            vec![],
        ));
        remote_state.open_settings(SettingsSection::ComputerUse);
        assert!(remote_state.is_configuring_remote_host());

        let mut remote_rt = Runtime::new(remote_state, view, (1320.0, 900.0), Env::new(true, 2.0));
        remote_rt.frame(0.0);
        assert!(remote_rt.find("settings-cu-remote-group").is_some());
        assert!(
            remote_rt
                .find("settings-cu-external-cua-conflict")
                .is_some()
        );
        assert!(remote_rt.find("settings-cu-disable-external-cua").is_some());
        remote_rt.click("settings-cu-disable-external-cua");
        remote_rt.frame(0.0);
        assert!(
            remote_rt
                .state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.id == "ext:remote:cua-driver")
                .is_some_and(|s| !s.enabled)
        );
        assert!(
            remote_rt
                .find("settings-cu-external-cua-conflict")
                .is_none()
        );
    }

    #[test]
    fn workbench_new_tab_launcher_omits_desktop_takeover_and_keeps_browser() {
        let mut state = DesktopState::default();
        state.workbench.open = true;
        state.workbench.tabs.clear();
        state.workbench.open_new_tab();

        let mut rt = Runtime::new(state, view, (1320.0, 860.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(rt.find("wb-launch-browser").is_some());
        assert!(rt.find("wb-launch-files").is_some());
        assert!(rt.find("wb-launch-computer-use").is_none());
        rt.click("wb-launch-browser");
        rt.frame(0.35);
        assert!(rt.state.workbench.browser_url_edit.text.is_empty());
        assert!(matches!(
            rt.state.workbench.browser_probe_snapshot,
            crate::state::LocalPreviewProbeStatus::Idle
        ));
        let (first, _) = rt.presented("wb-browser-port-3000").unwrap();
        let (next, _) = rt.presented("wb-browser-port-5173").unwrap();
        let (below, _) = rt.presented("wb-browser-port-8080").unwrap();
        assert!(first[0] + first[2] <= next[0]);
        assert!(first[1] + first[3] <= below[1]);
    }

    struct MockLiveStreamHandle {
        stopped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl pigcode_computer_use::WindowStreamHandle for MockLiveStreamHandle {
        fn stop(&self) {
            self.stopped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct MockLiveStreamRecord {
        window_id: String,
        stopped: Arc<std::sync::atomic::AtomicBool>,
        on_frame: Arc<dyn Fn(pigcode_computer_use::LiveFrame) + Send + Sync>,
    }

    #[derive(Clone, Copy)]
    enum MockStreamStartMode {
        Ok,
        Unsupported,
        PermissionDenied,
        TransientNotFound,
    }

    struct MockDesktopCuaBackend {
        streams: std::sync::Mutex<Vec<MockLiveStreamRecord>>,
        occlusion: std::sync::Mutex<pigcode_computer_use::OcclusionProbe>,
        start_mode: std::sync::Mutex<MockStreamStartMode>,
        start_attempts: std::sync::atomic::AtomicUsize,
    }

    impl MockDesktopCuaBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                streams: std::sync::Mutex::new(Vec::new()),
                occlusion: std::sync::Mutex::new(pigcode_computer_use::OcclusionProbe::Visible),
                start_mode: std::sync::Mutex::new(MockStreamStartMode::Ok),
                start_attempts: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn set_start_mode(&self, mode: MockStreamStartMode) {
            *self.start_mode.lock().unwrap_or_else(|p| p.into_inner()) = mode;
        }

        fn start_attempts(&self) -> usize {
            self.start_attempts
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn set_occlusion(&self, probe: pigcode_computer_use::OcclusionProbe) {
            *self.occlusion.lock().unwrap_or_else(|p| p.into_inner()) = probe;
        }

        fn push_frame(&self, idx: usize, width: u32, height: u32, rgba: Vec<u8>) {
            let cb = {
                let guard = self.streams.lock().unwrap_or_else(|p| p.into_inner());
                Arc::clone(&guard[idx].on_frame)
            };
            cb(pigcode_computer_use::LiveFrame {
                width,
                height,
                rgba,
            });
        }

        fn stream_count(&self) -> usize {
            self.streams.lock().unwrap_or_else(|p| p.into_inner()).len()
        }

        fn is_stream_stopped(&self, idx: usize) -> bool {
            let guard = self.streams.lock().unwrap_or_else(|p| p.into_inner());
            guard[idx].stopped.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn stream_window_id(&self, idx: usize) -> String {
            self.streams.lock().unwrap_or_else(|p| p.into_inner())[idx]
                .window_id
                .clone()
        }
    }

    impl pigcode_computer_use::PlatformBackend for MockDesktopCuaBackend {
        fn execution_tier(&self) -> pigcode_computer_use::ExecutionTier {
            pigcode_computer_use::ExecutionTier::DirectHost
        }

        fn check_permissions(
            &self,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<pigcode_computer_use::PermissionStatus, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async {
                Ok(pigcode_computer_use::PermissionStatus {
                    os: "macos".into(),
                    screen_capture: pigcode_computer_use::PermissionState::Granted,
                    accessibility: pigcode_computer_use::PermissionState::Granted,
                    input_injection: pigcode_computer_use::PermissionState::Granted,
                    input_monitoring: pigcode_computer_use::PermissionState::Granted,
                    recommended_tier: pigcode_computer_use::ExecutionTier::DirectHost,
                    guidance: Vec::new(),
                })
            })
        }

        fn list_displays(
            &self,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<Vec<pigcode_computer_use::DisplayInfo>, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_windows(
            &self,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<Vec<pigcode_computer_use::WindowInfo>, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn inspect_target<'a>(
            &'a self,
            _action: &'a pigcode_computer_use::ComputerAction,
            _window_id: Option<&'a str>,
        ) -> pigcode_computer_use::backend::BoxFuture<
            'a,
            Result<pigcode_computer_use::TargetContext, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async { Ok(pigcode_computer_use::TargetContext::default()) })
        }

        fn capture_rgba(
            &self,
            _window_id: Option<&str>,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<
                pigcode_computer_use::backend::RawCaptureFrame,
                pigcode_computer_use::BackendError,
            >,
        > {
            Box::pin(async {
                Err(pigcode_computer_use::BackendError::Unsupported(
                    "mock".into(),
                ))
            })
        }

        fn ax_snapshot(
            &self,
            _window_id: Option<&str>,
            _max_depth: u8,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<Vec<pigcode_computer_use::AxNode>, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn cursor_position(
            &self,
        ) -> pigcode_computer_use::backend::BoxFuture<
            '_,
            Result<[i32; 2], pigcode_computer_use::BackendError>,
        > {
            Box::pin(async { Ok([0, 0]) })
        }

        fn execute_action<'a>(
            &'a self,
            _action: &'a pigcode_computer_use::ComputerAction,
            _target: &'a pigcode_computer_use::TargetContext,
            _synthetic_event_magic: u64,
        ) -> pigcode_computer_use::backend::BoxFuture<
            'a,
            Result<pigcode_computer_use::ActionExecution, pigcode_computer_use::BackendError>,
        > {
            Box::pin(async {
                Err(pigcode_computer_use::BackendError::Unsupported(
                    "mock".into(),
                ))
            })
        }

        fn start_window_stream(
            &self,
            window_id: &str,
            _max_dim: u32,
            _fps: u32,
            on_frame: Arc<dyn Fn(pigcode_computer_use::LiveFrame) + Send + Sync>,
        ) -> Result<
            Box<dyn pigcode_computer_use::WindowStreamHandle>,
            pigcode_computer_use::BackendError,
        > {
            self.start_attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mode = *self.start_mode.lock().unwrap_or_else(|p| p.into_inner());
            match mode {
                MockStreamStartMode::Unsupported => {
                    return Err(pigcode_computer_use::BackendError::Unsupported(
                        "mock unsupported".into(),
                    ));
                }
                MockStreamStartMode::PermissionDenied => {
                    return Err(pigcode_computer_use::BackendError::PermissionDenied(
                        "mock denied".into(),
                    ));
                }
                MockStreamStartMode::TransientNotFound => {
                    return Err(pigcode_computer_use::BackendError::NotFound(
                        "mock transient not found".into(),
                    ));
                }
                MockStreamStartMode::Ok => {}
            }
            let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.streams
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(MockLiveStreamRecord {
                    window_id: window_id.to_owned(),
                    stopped: Arc::clone(&stopped),
                    on_frame,
                });
            Ok(Box::new(MockLiveStreamHandle { stopped }))
        }

        fn probe_point_occlusion(
            &self,
            _x: f32,
            _y: f32,
            _target_pid: u32,
        ) -> pigcode_computer_use::OcclusionProbe {
            *self.occlusion.lock().unwrap_or_else(|p| p.into_inner())
        }
    }

    #[test]
    fn ghost_cursor_telemetry_and_live_stream_lifecycle_end_to_end() {
        use crate::ui::cua_ghost_cursor_overlay::{
            GHOST_OVERLAY_H, GHOST_OVERLAY_W, GHOST_TIP_LOCAL_X, GHOST_TIP_LOCAL_Y, GhostTickStatus,
        };
        use crate::ui::cua_pip_overlay::CuaPipAction;
        use pigcode_computer_use::{CuaVisualEvent, OcclusionProbe, derive_session_colors};

        let mock_backend = MockDesktopCuaBackend::new();
        let mut state = DesktopState::default();
        state.appearance.reduce_motion = crate::ui::theme::MotionPref::On;
        state
            .workbench
            .computer_use_pane
            .set_backend_for_test(mock_backend.clone());
        state.home_view = HomeView::Thread("th_a".into());
        state.nav = PrimaryNav::Home;

        let t0 = std::time::Instant::now();

        // 1. TargetBound + PointerClick on active thread starts live stream and shows ghost cursor
        //    at exact negative multi-monitor OverlayPlacement::Rect.
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_a".into(),
            pid: Some(501),
            window_id: Some("win-calc".into()),
            app_name: "Calculator".into(),
        });
        state.cua_visual_bus.emit(CuaVisualEvent::PointerClick {
            thread_id: "th_a".into(),
            x: -200.0,
            y: 90.0,
            double_click: false,
            action_title: Some("点击「7」".into()),
        });

        let (status, ui_changed) = state.poll_cua_visual_telemetry_at(t0);
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(status, GhostTickStatus::Animating);
        assert!(ui_changed);
        assert_eq!(mock_backend.stream_count(), 1);
        assert_eq!(mock_backend.stream_window_id(0), "win-calc");
        assert!(!mock_backend.is_stream_stopped(0));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            1
        );

        let snap_a = state
            .ghost_cursors
            .session_snapshot("th_a")
            .expect("th_a ghost cursor");
        assert!(snap_a.visible && snap_a.overlay_shown && snap_a.has_ripple);
        assert_eq!(
            snap_a.placement_rect,
            Some(rune::OverlayPlacement::Rect {
                x: -200.0 - GHOST_TIP_LOCAL_X,
                y: 90.0 - GHOST_TIP_LOCAL_Y,
                width: GHOST_OVERLAY_W,
                height: GHOST_OVERLAY_H,
            })
        );

        // 2. Push multiple rapid LiveFrames -> Drop-Oldest keeps only latest frame in window_previews (zero disk I/O).
        mock_backend.push_frame(0, 2, 2, vec![10u8; 16]);
        mock_backend.push_frame(0, 2, 2, vec![20u8; 16]);
        mock_backend.push_frame(0, 4, 2, vec![99u8; 32]);
        assert!(state.workbench.computer_use_pane.poll_updates());
        let win_a = state
            .cua_pip
            .windows
            .iter()
            .find(|w| w.thread_id == "th_a")
            .cloned()
            .expect("cua preview for th_a");
        let cache_key_a = win_a.preview_cache_key();
        let preview_a = state
            .workbench
            .computer_use_pane
            .window_preview(&cache_key_a)
            .expect("window preview populated by live stream");
        assert_eq!(
            preview_a.live_frame_count, 1,
            "Drop-Oldest inbox must coalesce 3 rapid frames into 1 upload of the latest frame"
        );
        assert_eq!(preview_a.last_frame_size, Some((4, 2)));

        // Same-dimension subsequent frame updates in-place via `Pixels::update_rects`.
        mock_backend.push_frame(0, 4, 2, vec![123u8; 32]);
        assert!(state.workbench.computer_use_pane.poll_updates());
        let preview_a = state
            .workbench
            .computer_use_pane
            .window_preview(&cache_key_a)
            .expect("preview exists");
        assert_eq!(preview_a.live_frame_count, 2);

        // 3. Second concurrent session upgrades both cursors to 11-color palette (and doesn't steal
        //    live stream while th_a is the viewed thread).
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_b".into(),
            pid: Some(502),
            window_id: Some("win-notes".into()),
            app_name: "Notes".into(),
        });
        state.cua_visual_bus.emit(CuaVisualEvent::PointerClick {
            thread_id: "th_b".into(),
            x: 340.0,
            y: 180.0,
            double_click: false,
            action_title: Some("输入备忘".into()),
        });
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(16));
        assert_eq!(state.ghost_cursors.visible_session_count(), 2);
        assert_eq!(
            state.ghost_cursors.session_snapshot("th_a").unwrap().colors,
            derive_session_colors("th_a", true)
        );
        assert_eq!(
            state.ghost_cursors.session_snapshot("th_b").unwrap().colors,
            derive_session_colors("th_b", true)
        );
        assert_eq!(
            mock_backend.stream_count(),
            1,
            "background thread th_b must not start a live preview stream while th_a is active"
        );

        // 4. TurnEnded on th_a hides ONLY th_a's ghost cursor and stops ONLY th_a's stream while
        //    keeping the crisp last frame in window_previews AND keeping th_b's cursor visible.
        state.cua_visual_bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "th_a".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(32));
        assert!(
            !state
                .ghost_cursors
                .session_snapshot("th_a")
                .unwrap()
                .visible
        );
        assert!(
            !state
                .ghost_cursors
                .session_snapshot("th_a")
                .unwrap()
                .overlay_shown
        );
        assert!(
            state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .visible
        );
        assert!(
            state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .overlay_shown
        );
        assert!(mock_backend.is_stream_stopped(0));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );
        assert_eq!(
            state
                .workbench
                .computer_use_pane
                .window_preview(&cache_key_a)
                .map(|p| p.live_frame_count),
            Some(2),
            "TurnEnded must retain the crisp last frame in window_previews"
        );

        // 5. Switching to th_b starts th_b's live stream; minimizing stops it; restoring restarts it;
        //    dismissing stops it; switching away stops it; kill-switch hides cursors & stops streams.
        state.open_thread("th_b");
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 2);
        assert_eq!(mock_backend.stream_window_id(1), "win-notes");
        assert!(!mock_backend.is_stream_stopped(1));

        let win_b = state
            .cua_pip
            .windows
            .iter()
            .find(|w| w.thread_id == "th_b")
            .cloned()
            .expect("cua preview for th_b");
        // Collapse card -> stops stream.
        state.handle_cua_pip_action("th_b", &win_b.id, CuaPipAction::ToggleMinimized);
        assert!(mock_backend.is_stream_stopped(1));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );

        // Restore card -> restarts stream.
        state.handle_cua_pip_action("th_b", &win_b.id, CuaPipAction::ToggleMinimized);
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 3);
        assert!(!mock_backend.is_stream_stopped(2));

        // Switch thread away -> stops stream.
        state.open_thread("th_other");
        assert!(mock_backend.is_stream_stopped(2));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );

        // Switch back to th_b -> resumes stream.
        state.open_thread("th_b");
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 4);
        assert!(!mock_backend.is_stream_stopped(3));

        // Switching to Usage page stops stream immediately; returning to Home resumes it.
        state.open_usage_page();
        assert!(mock_backend.is_stream_stopped(3));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );
        state.nav = PrimaryNav::Home;
        state.sync_cua_live_streams_for_active_view();
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 5);
        assert!(!mock_backend.is_stream_stopped(4));

        // Occlusion probe on th_b: 3 Uncertain ticks hide, Occluded hides immediately.
        mock_backend.set_occlusion(OcclusionProbe::Uncertain);
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(200));
        assert!(
            state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .overlay_shown
        );
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(300));
        assert!(
            state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .overlay_shown
        );
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(400));
        assert!(
            !state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .overlay_shown
        );
        mock_backend.set_occlusion(OcclusionProbe::Visible);
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(500));
        assert!(
            state
                .ghost_cursors
                .session_snapshot("th_b")
                .unwrap()
                .overlay_shown
        );

        // Tripping kill-switch hides ghost cursors AND stops active live stream immediately.
        state.toggle_cua_kill_switch();
        assert!(state.workbench.computer_use_pane.kill_switch_tripped());
        assert!(mock_backend.is_stream_stopped(4));
        assert_eq!(state.ghost_cursors.visible_session_count(), 0);
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );

        // Reset kill-switch -> resumes stream; Dismiss card -> stops stream and blocks restart on TargetBound.
        state.toggle_cua_kill_switch();
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 6);
        assert!(!mock_backend.is_stream_stopped(5));
        state.handle_cua_pip_action("th_b", &win_b.id, CuaPipAction::Dismiss);
        assert!(mock_backend.is_stream_stopped(5));
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_b".into(),
            pid: Some(502),
            window_id: Some("win-notes".into()),
            app_name: "Notes".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(600));
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(
            mock_backend.stream_count(),
            6,
            "dismissed preview card must not restart live stream on TargetBound in same run"
        );

        // SessionClosed frees slot and tombstones late events.
        state.cua_visual_bus.emit(CuaVisualEvent::SessionClosed {
            thread_id: "th_b".into(),
        });
        state.cua_visual_bus.emit(CuaVisualEvent::PointerClick {
            thread_id: "th_b".into(),
            x: 100.0,
            y: 100.0,
            double_click: false,
            action_title: Some("迟到点击".into()),
        });
        let _ = state.poll_cua_visual_telemetry_at(t0 + std::time::Duration::from_millis(700));
        assert!(state.ghost_cursors.is_session_closed("th_b"));
        assert!(state.ghost_cursors.session_snapshot("th_b").is_none());

        // Dropping ComputerUsePaneState stops any active WindowStreamHandle cleanly.
        {
            let mut pane = crate::computer_use_pane::ComputerUsePaneState::default();
            pane.set_backend_for_test(mock_backend.clone());
            assert!(pane.ensure_live_stream_for_window(
                "th_drop",
                "th_drop::cua:finder",
                "win-finder",
                "Finder"
            ));
            pane.flush_live_stream_starts_for_test();
            assert_eq!(mock_backend.stream_count(), 7);
            assert!(!mock_backend.is_stream_stopped(6));
        }
        assert!(
            mock_backend.is_stream_stopped(6),
            "Drop for ComputerUsePaneState must stop all active WindowStreamHandles"
        );
    }

    #[test]
    fn ghost_cursor_same_tick_target_bound_and_turn_ended_after_run_completed_keeps_indicator_hidden()
     {
        use pigcode_computer_use::CuaVisualEvent;
        use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload, ThreadId};

        let mock_backend = MockDesktopCuaBackend::new();
        let mut state = DesktopState::default();
        state
            .workbench
            .computer_use_pane
            .set_backend_for_test(mock_backend.clone());
        state.home_view = HomeView::Thread("th_fin".into());
        state.nav = PrimaryNav::Home;

        // Establish an active CUA preview, then finish the run via HostBridge `RunCompleted`.
        let _ = state.cua_pip.upsert_cua_window(
            "th_fin",
            Some("run_1".into()),
            Some("call_1"),
            Some("Calculator"),
            Some("win-calc"),
            "桌面控制",
            "点击按钮".into(),
            true,
        );
        state.observe_automation_thread_event(&ThreadEvent {
            seq: 2,
            thread_id: ThreadId("th_fin".into()),
            run_id: Some(RunId("run_1".into())),
            created_at: "2026-12-09T00:00:00Z".into(),
            payload: ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        });
        assert!(!state.cua_pip.should_show_indicator(false));
        let win_before = state
            .cua_pip
            .windows
            .iter()
            .find(|w| w.thread_id == "th_fin")
            .unwrap();
        assert!(!win_before.active && win_before.completed);

        // Now drain a same-tick `[TargetBound, TurnEnded]` pair that lagged on `cua_visual_bus`:
        // it must NOT flip `cua_pip` back to active, must NOT show the OS indicator, and must NOT
        // spawn a dead live stream!
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_fin".into(),
            pid: Some(42),
            window_id: Some("win-calc".into()),
            app_name: "Calculator".into(),
        });
        state.cua_visual_bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "th_fin".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();

        let win_after = state
            .cua_pip
            .windows
            .iter()
            .find(|w| w.thread_id == "th_fin")
            .unwrap();
        assert!(
            !win_after.active,
            "same-tick [TargetBound, TurnEnded] after RunCompleted must keep preview inactive"
        );
        assert!(
            win_after.completed,
            "completed badge must be preserved after lagging visual events"
        );
        assert!(!state.cua_pip.should_show_indicator(false));
        assert_eq!(mock_backend.start_attempts(), 0);

        // Also verify standalone `TurnEnded` on an active card clears `active = false` & hides indicator.
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_turn_only".into(),
            pid: Some(99),
            window_id: Some("win-99".into()),
            app_name: "Notes".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        assert!(state.cua_pip.should_show_indicator(false));
        state.cua_visual_bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "th_turn_only".into(),
        });
        let (_, changed) = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        assert!(changed);
        assert!(!state.cua_pip.should_show_indicator(false));

        // Late TargetBound after SessionClosed must never resurrect cua_pip or indicator.
        state.cua_visual_bus.emit(CuaVisualEvent::SessionClosed {
            thread_id: "th_turn_only".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_turn_only".into(),
            pid: Some(99),
            window_id: Some("win-99".into()),
            app_name: "Notes".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        assert!(!state.cua_pip.should_show_indicator(false));
    }

    #[test]
    fn standalone_cua_pip_session_focus_blur_and_turn_lifecycle() {
        use pigcode_computer_use::CuaVisualEvent;
        use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload, ThreadId};

        let mock_backend = MockDesktopCuaBackend::new();
        let mut state = DesktopState::default();
        state
            .workbench
            .computer_use_pane
            .set_backend_for_test(mock_backend.clone());
        state.nav = PrimaryNav::Home;
        state.window_focused = true;
        state.open_thread("th_a");

        let mk_ev = |tid: &str, seq: u64, run_id: &str, payload: ThreadEventPayload| ThreadEvent {
            seq,
            thread_id: ThreadId(tid.into()),
            run_id: Some(RunId(run_id.into())),
            created_at: "2026-12-09T00:00:00Z".into(),
            payload,
        };

        // 1. Active focused `th_a` binds Calculator -> standalone OS overlay shown + live stream starts.
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            1,
            "run_a1",
            ThreadEventPayload::ToolStarted {
                tool_id: "t1".into(),
                tool_name: "mcp__desktop-control__computer_open_app".into(),
                summary: None,
                input: Some(serde_json::json!({ "app": "Calculator", "windowId": "win-calc" })),
                parent_tool_use_id: None,
            },
        ));
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 1);
        assert!(
            state
                .cua_pip_overlays
                .slot_for("th_a", "cua:calculator")
                .is_some_and(|s| s.shown && !s.completed)
        );
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            1
        );

        // Save user-dragged custom screen position on `th_a`'s Calculator preview.
        state
            .cua_pip
            .window_mut("th_a", "cua:calculator")
            .unwrap()
            .screen_pos = Some([280.0, 160.0]);
        state.sync_cua_pip_overlays();

        // 2. Switch to `th_b` -> hides `th_a` standalone overlay & stops stream immediately.
        state.open_thread("th_b");
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );

        // 3. Background `th_a` opens Notes while `th_b` is selected -> MUST stay hidden!
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            2,
            "run_a1",
            ThreadEventPayload::ToolStarted {
                tool_id: "t2".into(),
                tool_name: "mcp__desktop-control__computer_open_app".into(),
                summary: None,
                input: Some(serde_json::json!({ "app": "Notes", "windowId": "win-notes" })),
                parent_tool_use_id: None,
            },
        ));
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(
            state.cua_pip_overlays.shown_slot_count(),
            0,
            "background session must never pop up standalone preview over selected thread"
        );
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );

        // 4. Switch back to `th_a` -> BOTH Calculator (at custom [280, 160]) and Notes appear!
        state.open_thread("th_a");
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 2);
        assert_eq!(
            state
                .cua_pip_overlays
                .slot_for("th_a", "cua:calculator")
                .unwrap()
                .placement,
            Some(rune::OverlayPlacement::Rect {
                x: 280.0,
                y: 160.0,
                width: ui::cua_pip_window_overlay::cua_pip_surface_size(false).0,
                height: ui::cua_pip_window_overlay::cua_pip_surface_size(false).1,
            })
        );
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            1
        );

        // 5. Navigating to Settings / Schedules / Usage hides overlays & stops streams; returning restores.
        state.open_settings(SettingsSection::ComputerUse);
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );
        state.open_schedules();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        state.open_usage_page();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        state.open_thread("th_a");
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 2);

        // 6. Main window blur (`window_focused = false`) hides all standalone overlays & stops stream;
        //    refocusing (`window_focused = true`) immediately restores them!
        state.window_focused = false;
        state.sync_cua_pip_overlays();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );
        state.window_focused = true;
        state.sync_cua_pip_overlays();
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 2);

        // 7. RunCompleted stops live stream & shows green `✓ 已完成` completion state.
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            3,
            "run_a1",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            0
        );
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 2);
        assert!(
            state
                .cua_pip_overlays
                .slot_for("th_a", "cua:calculator")
                .is_some_and(|s| s.shown && s.completed)
        );

        // 8. RunStarted (ZCode `pipBeginTurn` barrier) clears previous green badge & hides stale
        //    panels until the new turn binds a desktop target, while preserving `screen_pos` memory.
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            4,
            "run_a2",
            ThreadEventPayload::RunStarted {
                agent_id: None,
                instance_id: None,
                model_id: None,
            },
        ));
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        assert_eq!(
            state
                .cua_pip
                .window("th_a", "cua:calculator")
                .and_then(|w| w.screen_pos),
            Some([280.0, 160.0]),
            "new turn must preserve remembered dragged desktop position"
        );

        // New turn re-binds Calculator -> pops back at remembered [280, 160] with active (no green badge).
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            5,
            "run_a2",
            ThreadEventPayload::ToolStarted {
                tool_id: "t3".into(),
                tool_name: "mcp__desktop-control__computer_click".into(),
                summary: None,
                input: Some(serde_json::json!({ "app": "Calculator", "windowId": "win-calc" })),
                parent_tool_use_id: None,
            },
        ));
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 1);
        assert!(
            state
                .cua_pip_overlays
                .slot_for("th_a", "cua:calculator")
                .is_some_and(|s| s.shown && !s.completed)
        );

        // 9. RunFailed hides standalone overlay cleanly without green badge.
        state.observe_automation_thread_event(&mk_ev(
            "th_a",
            6,
            "run_a2",
            ThreadEventPayload::RunFailed {
                error_code: None,
                message: "permission denied".into(),
            },
        ));
        assert_eq!(state.cua_pip_overlays.shown_slot_count(), 0);
        assert!(
            !state
                .cua_pip
                .window("th_a", "cua:calculator")
                .is_some_and(|w| w.completed)
        );

        // 10. SessionClosed permanently removes `th_a`'s CUA preview records.
        state.cua_visual_bus.emit(CuaVisualEvent::SessionClosed {
            thread_id: "th_a".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        assert!(
            state
                .cua_pip
                .visible_cua_windows_for_thread("th_a")
                .is_empty()
        );
        assert!(state.cua_pip.window("th_a", "cua:calculator").is_none());
    }

    #[test]
    fn live_stream_rename_window_preview_routes_frames_with_updated_label_and_stops_sibling_streams()
     {
        use pigcode_computer_use::CuaVisualEvent;

        let mock_backend = MockDesktopCuaBackend::new();
        let mut state = DesktopState::default();
        state
            .workbench
            .computer_use_pane
            .set_backend_for_test(mock_backend.clone());
        state.home_view = HomeView::Thread("th_ren".into());
        state.nav = PrimaryNav::Home;

        // Start a live stream on placeholder key `th_ren::cua:__desktop__` with initial label.
        assert!(
            state
                .workbench
                .computer_use_pane
                .ensure_live_stream_for_window(
                    "th_ren",
                    "th_ren::cua:__desktop__",
                    "win-calc",
                    "桌面控制"
                )
        );
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 1);

        // Rename preview to resolved app key and refresh its stream label.
        state
            .workbench
            .computer_use_pane
            .rename_window_preview("th_ren::cua:__desktop__", "th_ren::cua:calculator");
        assert!(
            state
                .workbench
                .computer_use_pane
                .ensure_live_stream_for_window(
                    "th_ren",
                    "th_ren::cua:calculator",
                    "win-calc",
                    "计算器"
                )
        );
        assert_eq!(
            mock_backend.stream_count(),
            1,
            "refreshing same window_id after rename must reuse the active stream"
        );

        // Post-rename frame from original stream must land on `th_ren::cua:calculator` with updated label.
        mock_backend.push_frame(0, 2, 2, vec![77u8; 16]);
        assert!(state.workbench.computer_use_pane.poll_updates());
        assert!(
            state
                .workbench
                .computer_use_pane
                .window_preview("th_ren::cua:__desktop__")
                .is_none()
        );
        let renamed_preview = state
            .workbench
            .computer_use_pane
            .window_preview("th_ren::cua:calculator")
            .expect("post-rename preview must receive frame");
        assert_eq!(renamed_preview.live_frame_count, 1);
        assert_eq!(renamed_preview.label, "计算器");

        // Switching target apps mid-turn on the same thread stops the sibling stream (`win-calc`).
        state.cua_visual_bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "th_ren".into(),
            pid: Some(702),
            window_id: Some("win-notes".into()),
            app_name: "Notes".into(),
        });
        let _ = state.poll_cua_visual_telemetry_at(std::time::Instant::now());
        state
            .workbench
            .computer_use_pane
            .flush_live_stream_starts_for_test();
        assert!(
            mock_backend.is_stream_stopped(0),
            "switching target app mid-turn must stop sibling thread stream"
        );
        assert_eq!(mock_backend.stream_count(), 2);
        assert_eq!(mock_backend.stream_window_id(1), "win-notes");
        assert_eq!(
            state.workbench.computer_use_pane.active_live_stream_count(),
            1
        );
    }

    #[test]
    fn live_stream_discards_late_frames_after_stop_and_window_id_switch() {
        let mock_backend = MockDesktopCuaBackend::new();
        let mut pane = crate::computer_use_pane::ComputerUsePaneState::default();
        pane.set_backend_for_test(mock_backend.clone());

        assert!(pane.ensure_live_stream_for_window(
            "th_late",
            "th_late::cua:app",
            "win-1",
            "App One"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 1);

        // Deliver one valid frame while stream 0 is active.
        mock_backend.push_frame(0, 2, 2, vec![11u8; 16]);
        assert!(pane.poll_updates());
        assert_eq!(
            pane.window_preview("th_late::cua:app")
                .unwrap()
                .live_frame_count,
            1
        );

        // Push a frame right BEFORE stopping stream 0 -> stop must purge buffered pending frames,
        // and another frame pushed AFTER stop must be dropped by the AtomicBool active gate.
        mock_backend.push_frame(0, 2, 2, vec![22u8; 16]);
        pane.stop_live_stream_for_window("th_late::cua:app");
        assert!(mock_backend.is_stream_stopped(0));
        mock_backend.push_frame(0, 2, 2, vec![33u8; 16]);
        assert!(!pane.poll_updates());
        assert_eq!(
            pane.window_preview("th_late::cua:app")
                .unwrap()
                .live_frame_count,
            1,
            "frames racing before/after stop must be discarded"
        );

        // Start stream 1 for win-1, then switch to win-2 (stream 2); late frame on stream 1 is discarded.
        assert!(pane.ensure_live_stream_for_window(
            "th_late",
            "th_late::cua:app",
            "win-1",
            "App One"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.stream_count(), 2);

        assert!(pane.ensure_live_stream_for_window(
            "th_late",
            "th_late::cua:app",
            "win-2",
            "App Two"
        ));
        pane.flush_live_stream_starts_for_test();
        assert!(mock_backend.is_stream_stopped(1));
        assert_eq!(mock_backend.stream_count(), 3);

        mock_backend.push_frame(1, 2, 2, vec![44u8; 16]);
        assert!(!pane.poll_updates());
        assert_eq!(
            pane.window_preview("th_late::cua:app")
                .unwrap()
                .live_frame_count,
            1,
            "late frame from superseded window_id stream must be discarded"
        );

        // Frame from new active stream 2 IS accepted and carries updated label.
        mock_backend.push_frame(2, 4, 2, vec![55u8; 32]);
        assert!(pane.poll_updates());
        let preview = pane.window_preview("th_late::cua:app").unwrap();
        assert_eq!(preview.live_frame_count, 2);
        assert_eq!(preview.last_frame_size, Some((4, 2)));
        assert_eq!(preview.label, "App Two");
    }

    #[test]
    fn live_stream_failure_backoff_suppresses_retries_for_unsupported_permission_and_transient() {
        use pigcode_computer_use::{ExecutionTier, PermissionState, PermissionStatus};

        let mock_backend = MockDesktopCuaBackend::new();
        let mut pane = crate::computer_use_pane::ComputerUsePaneState::default();
        pane.set_backend_for_test(mock_backend.clone());

        // 1. Unsupported latches permanently for (preview_key, window_id).
        mock_backend.set_start_mode(MockStreamStartMode::Unsupported);
        assert!(pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:unsup",
            "win-u",
            "UnsupportedApp"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 1);
        assert!(!pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:unsup",
            "win-u",
            "UnsupportedApp"
        ));
        assert_eq!(
            mock_backend.start_attempts(),
            1,
            "Unsupported must suppress repeated retries"
        );

        // 2. PermissionDenied suppresses retries until ScreenCapture permission becomes Granted.
        mock_backend.set_start_mode(MockStreamStartMode::PermissionDenied);
        assert!(pane.ensure_live_stream_for_window("th_bo", "th_bo::cua:perm", "win-p", "PermApp"));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 2);
        assert!(!pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:perm",
            "win-p",
            "PermApp"
        ));
        assert_eq!(mock_backend.start_attempts(), 2);

        // Granting ScreenCapture clears PermissionDenied backoff immediately.
        mock_backend.set_start_mode(MockStreamStartMode::Ok);
        pane.apply_permission_update_for_test(PermissionStatus {
            os: "macos".into(),
            screen_capture: PermissionState::Granted,
            accessibility: PermissionState::Granted,
            input_injection: PermissionState::Granted,
            input_monitoring: PermissionState::Granted,
            recommended_tier: ExecutionTier::DirectHost,
            guidance: Vec::new(),
        });
        assert!(pane.ensure_live_stream_for_window("th_bo", "th_bo::cua:perm", "win-p", "PermApp"));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 3);
        assert!(pane.is_streaming_preview("th_bo::cua:perm"));

        // 3. Transient failure backs off across repeated calls, and clears on explicit restore
        //    (`clear_live_stream_backoff`) or when `window_id` changes.
        mock_backend.set_start_mode(MockStreamStartMode::TransientNotFound);
        assert!(pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t1",
            "TransientApp"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 4);
        assert!(!pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t1",
            "TransientApp"
        ));
        assert_eq!(mock_backend.start_attempts(), 4);

        // Changing window_id clears backoff for the new target.
        mock_backend.set_start_mode(MockStreamStartMode::Ok);
        assert!(pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t2",
            "TransientApp"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 5);
        assert!(pane.is_streaming_preview("th_bo::cua:tr"));

        // Explicit backoff clear (e.g. ToggleMinimized restore) also allows immediate retry.
        pane.stop_live_stream_for_window("th_bo::cua:tr");
        mock_backend.set_start_mode(MockStreamStartMode::TransientNotFound);
        assert!(pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t2",
            "TransientApp"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 6);
        assert!(!pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t2",
            "TransientApp"
        ));
        pane.clear_live_stream_backoff("th_bo::cua:tr");
        mock_backend.set_start_mode(MockStreamStartMode::Ok);
        assert!(pane.ensure_live_stream_for_window(
            "th_bo",
            "th_bo::cua:tr",
            "win-t2",
            "TransientApp"
        ));
        pane.flush_live_stream_starts_for_test();
        assert_eq!(mock_backend.start_attempts(), 7);
        assert!(pane.is_streaming_preview("th_bo::cua:tr"));
    }

    #[test]
    fn zcode_mention_panel_inline_skill_pill_and_disabled_capability_enablement_bar() {
        use pigcode_protocol::{SkillScope, SkillSource, SkillSummary};

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );

        let cu_skill = SkillSummary {
            id: "managed-global:computer-use".into(),
            name: "computer-use".into(),
            slug: "computer-use".into(),
            description: "控制本机桌面应用，支持虚拟鼠标指针与实时预览".into(),
            scope: SkillScope::Global {},
            source: SkillSource::ManagedGlobal {},
            pack: None,
            enabled: true,
            shadowed_by: None,
            diagnostic: None,
            file_count: 1,
            editable: true,
        };

        rt.update(|s, _| {
            s.composer.available_skills.push(cu_skill);
            // Disable `builtin:computer-use` on current host to test both `未启用` tag and enablement bar.
            s.toggle_mcp_server("builtin:computer-use", false);
        });

        // 1. `+` attach menu renders grouped sections (`添加`, `快捷入口`) and bottom symbol hint bar.
        rt.update(|s, _| s.composer_attach_menu_open = true);
        rt.frame(0.05);
        assert!(rt.find("composer-attach-section-add").is_some());
        assert!(rt.find("composer-attach-section-shortcuts").is_some());
        assert!(rt.find("composer-attach-hint").is_some());
        rt.update(|s, _| s.composer_attach_menu_open = false);

        // 2. `/` MentionPanel renders 3 section headers (`命令` / `技能` / `MCP`) and empty-query bottom Info hint.
        rt.update(|s, _| {
            s.composer.edit.replace_text("/");
            s.composer.edit.set_caret(1);
            s.composer.sync_after_change();
        });
        rt.frame(0.1);
        assert!(rt.find("composer-popup-section-commands").is_some());
        assert!(rt.find("composer-popup-section-skills").is_some());
        assert!(rt.find("composer-popup-section-mcps").is_some());
        assert!(rt.find("composer-popup-hint").is_some());

        // Typing a non-empty query (`$com`) hides bottom Info hint and renders `未启用` hint on disabled computer-use.
        rt.update(|s, _| {
            s.composer.edit.replace_text("使用 $com");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.15);
        assert!(
            rt.find("composer-popup-hint").is_none(),
            "non-empty query must hide bottom Info hint"
        );
        assert!(
            rt.find("composer-popup-disabled-hint-0").is_some(),
            "computer-use skill must render `未启用` hint when builtin:computer-use is disabled"
        );

        // 3. Pick `computer-use`, finish typing, and submit while `builtin:computer-use` is disabled:
        //    must stash into `pending_capability_enable` and mount non-modal confirmation bar WITHOUT sending!
        let before_submits = rt.state.composer.submit_count;
        rt.update(|s, tx| {
            assert!(s.choose_composer_candidate_tx("skill:managed-global:computer-use", tx));
            s.composer.edit.insert("给我测试一下");
            s.submit_composer_tx(tx);
        });
        rt.frame(0.2);
        assert_eq!(
            rt.state.composer.submit_count, before_submits,
            "disabled built-in MCP must NOT send silently"
        );
        assert!(rt.state.pending_capability_enable.is_some());
        assert!(rt.find("composer-capability-enable-bar").is_some());
        assert!(rt.find("capability-enable-and-send-btn").is_some());
        assert!(rt.find("capability-send-text-only-btn").is_some());
        assert!(rt.find("capability-enable-cancel-btn").is_some());

        // 4. Clicking `[取消]` dismisses the bar and restores exact text + inline pill losslessly.
        let (cx, cy) = rt
            .find("capability-enable-cancel-btn")
            .expect("cancel button");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.25);
        assert!(rt.state.pending_capability_enable.is_none());
        assert!(rt.find("composer-capability-enable-bar").is_none());
        assert_eq!(
            rt.state.composer.edit.text,
            "使用 computer-use 给我测试一下"
        );
        assert_eq!(rt.state.composer.edit.pills().count(), 1);
        assert!(!rt.state.is_builtin_mcp_enabled("builtin:computer-use"));

        // 5. Re-submit and click `[仅发送文本]`: dispatches without enabling `builtin:computer-use`.
        rt.update(|s, tx| s.submit_composer_tx(tx));
        rt.frame(0.3);
        let (tx_x, tx_y) = rt
            .find("capability-send-text-only-btn")
            .expect("send text only button");
        rt.pointer_down(tx_x, tx_y);
        rt.pointer_up(tx_x, tx_y);
        rt.frame(0.35);
        assert!(rt.state.pending_capability_enable.is_none());
        assert!(
            !rt.state.is_builtin_mcp_enabled("builtin:computer-use"),
            "[仅发送文本] must NOT enable builtin:computer-use"
        );
        assert_eq!(rt.state.composer.submit_count, before_submits + 1);
        let text_only_msg = rt.state.composer.messages.last().unwrap();
        assert_eq!(text_only_msg.text, "使用 $computer-use 给我测试一下");
        assert!(
            text_only_msg.skill_refs.is_empty(),
            "[仅发送文本] must strip disabled capability skill_refs"
        );

        // 6. Submitting `/computer 帮我打开计算器` while `builtin:computer-use` is disabled also
        //    triggers `pending_capability_enable`; clicking `[启用并发送]` enables MCP and dispatches!
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer 帮我打开计算器");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.submit_composer_tx(tx);
        });
        rt.frame(0.4);
        assert_eq!(
            rt.state.composer.submit_count,
            before_submits + 1,
            "/computer <task> must wait for explicit enablement confirmation when MCP is disabled"
        );
        assert!(rt.state.pending_capability_enable.is_some());
        let (ex, ey) = rt
            .find("capability-enable-and-send-btn")
            .expect("enable and send button");
        rt.pointer_down(ex, ey);
        rt.pointer_up(ex, ey);
        rt.frame(0.45);
        assert!(rt.state.pending_capability_enable.is_none());
        assert!(
            rt.state.is_builtin_mcp_enabled("builtin:computer-use"),
            "[启用并发送] must toggle builtin:computer-use ON"
        );
        assert_eq!(rt.state.composer.submit_count, before_submits + 2);
        assert!(
            rt.state
                .composer
                .messages
                .last()
                .unwrap()
                .text
                .contains("`computer-use`")
        );
    }

    #[test]
    fn zcode_review_regressions_multi_capability_text_only_stale_clear_send_failed_and_host_isolation()
     {
        use pigcode_protocol::{
            HostId, McpServerEntry, McpServerScope, McpServerSource, McpTransport, SkillRef,
            SkillScope, SkillSource, SkillSummary,
        };
        use std::collections::BTreeMap;

        let mut rt = Runtime::new(
            DesktopState::default(),
            view,
            (1360.0, 860.0),
            Env::new(false, 2.0),
        );

        let mk_skill = |id: &str, name: &str| SkillSummary {
            id: id.into(),
            name: name.into(),
            slug: name.into(),
            description: format!("{name} skill"),
            scope: SkillScope::Global {},
            source: SkillSource::ManagedGlobal {},
            pack: None,
            enabled: true,
            shadowed_by: None,
            diagnostic: None,
            file_count: 1,
            editable: true,
        };

        rt.update(|s, _| {
            s.composer
                .available_skills
                .push(mk_skill("managed-global:computer-use", "computer-use"));
            s.composer
                .available_skills
                .push(mk_skill("managed-global:browser-use", "browser-use"));
            s.composer
                .available_skills
                .push(mk_skill("managed-global:tdd-helper", "tdd-helper"));
            s.composer.available_mcps.push(McpServerEntry {
                id: "ext:claude:pencil".into(),
                name: "pencil".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: None,
                },
                pack: Some("claude".into()),
                transport: McpTransport::Stdio {
                    command: "pencil-mcp".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            });
            s.settings.mcp_servers = s.composer.available_mcps.clone();
            s.toggle_mcp_server("builtin:computer-use", false);
            s.toggle_mcp_server("builtin:browser-use", false);
        });

        // 1. Both `computer-use` and `browser-use` disabled simultaneously in one prompt:
        //    both appear in `missing_mcps` and BOTH are enabled on `[启用并发送]`.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("先用 $com");
            assert!(s.choose_composer_candidate_tx("skill:managed-global:computer-use", tx));
            assert!(
                s.composer.edit.focused,
                "choosing a MentionPanel candidate must keep composer_input focused"
            );
            s.composer.edit.insert("再用 $bro");
            assert!(s.choose_composer_candidate_tx("skill:managed-global:browser-use", tx));
            s.submit_composer_tx(tx);
        });
        let pending = rt
            .state
            .pending_capability_enable
            .as_ref()
            .expect("both disabled built-in capabilities must be stashed");
        assert_eq!(pending.missing_mcps.len(), 2);
        assert_eq!(pending.missing_mcps[0].0, "builtin:computer-use");
        assert_eq!(pending.missing_mcps[1].0, "builtin:browser-use");
        rt.update(|s, tx| s.confirm_pending_capability_enable(true, tx));
        assert!(rt.state.is_builtin_mcp_enabled("builtin:computer-use"));
        assert!(rt.state.is_builtin_mcp_enabled("builtin:browser-use"));
        assert_eq!(
            rt.state.composer.messages.last().unwrap().skill_refs.len(),
            2
        );

        // 2. `[仅发送文本]` strips disabled capability `skill_refs` & disabled `[MCP: ...]` prefix
        //    while preserving other enabled skills & enabled MCPs; for `/computer <args>`, sends `<args>` raw.
        rt.update(|s, _| s.toggle_mcp_server("builtin:computer-use", false));
        rt.update(|s, tx| {
            s.composer.edit.replace_text("用 $com");
            assert!(s.choose_composer_candidate_tx("skill:managed-global:computer-use", tx));
            s.composer.edit.insert("和 $tdd-h");
            assert!(s.choose_composer_candidate_tx("skill:managed-global:tdd-helper", tx));
            s.composer.edit.insert("配合 $pencil");
            assert!(s.choose_composer_candidate_tx("mcp:ext:claude:pencil", tx));
            s.composer.edit.insert("以及 $computer");
            assert!(s.choose_composer_candidate_tx("mcp:builtin:computer-use", tx));
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        rt.update(|s, tx| s.confirm_pending_capability_enable(false, tx));
        assert!(!rt.state.is_builtin_mcp_enabled("builtin:computer-use"));
        let sent_text_only = rt.state.composer.messages.last().unwrap().clone();
        assert_eq!(
            sent_text_only.skill_refs,
            vec![SkillRef {
                id: "managed-global:tdd-helper".into(),
                name: "tdd-helper".into(),
            }],
            "[仅发送文本] must strip disabled computer-use skill_ref while preserving enabled tdd-helper"
        );
        assert!(
            sent_text_only
                .text
                .starts_with("[MCP: claude:pencil] 请优先使用上述 MCP 服务器提供的工具。\n"),
            "enabled MCP instruction must remain while disabled computer-use MCP instruction is stripped, got: {:?}",
            sent_text_only.text
        );
        assert!(
            !sent_text_only
                .text
                .starts_with("[MCP: claude:pencil, computer-use]")
        );

        // `/computer <args>` with `[仅发送文本]` sends raw `<args>` without the MCP rewrite prompt.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer 打开计算器算 1+1");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        rt.update(|s, tx| s.confirm_pending_capability_enable(false, tx));
        let slash_text_only = rt.state.composer.messages.last().unwrap().clone();
        assert_eq!(slash_text_only.text, "打开计算器算 1+1");
        assert!(slash_text_only.skill_refs.is_empty());
        assert!(!rt.state.is_builtin_mcp_enabled("builtin:computer-use"));

        // 3. Stale bar hygiene: typing new text clears bar; switching project clears bar;
        //    `[取消]` NEVER overwrites newly typed content; Esc cancels when composer is empty.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer 旧草稿任务");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        rt.update(|s, _| {
            s.composer.edit.replace_text("全新的输入");
            s.sync_composer_after_change();
        });
        assert!(
            rt.state.pending_capability_enable.is_none(),
            "typing new content must clear stale capability enablement bar"
        );

        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer 项目切换测试");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        let proj_id = rt.state.projects[0].id.clone();
        rt.update(|s, _| s.select_project(&proj_id));
        assert!(
            rt.state.pending_capability_enable.is_none(),
            "switching project must clear stale capability enablement bar"
        );

        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer 不可覆盖测试");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        rt.update(|s, tx| {
            // Simulate new content written directly before cancel triggers.
            s.composer.edit.replace_text("保留这段新编辑");
            s.cancel_pending_capability_enable(tx);
        });
        assert!(rt.state.pending_capability_enable.is_none());
        assert_eq!(rt.state.composer.edit.text, "保留这段新编辑");

        // Esc when composer is empty cancels bar and restores stashed draft cleanly.
        rt.update(|s, tx| {
            s.composer.edit.replace_text("/computer Esc恢复草稿");
            s.submit_composer_tx(tx);
        });
        assert!(rt.state.pending_capability_enable.is_some());
        rt.update(|s, tx| {
            assert!(s.handle_composer_key_tx(&key(Key::Escape), tx));
        });
        assert!(rt.state.pending_capability_enable.is_none());
        assert_eq!(rt.state.composer.edit.text, "/computer Esc恢复草稿");

        // 4. `BridgeEvent::SendFailed` restores inline skill pills + `skill_refs`,
        //    `undo_user_message` clears stale `pending_mcps`, and cross-host check returns `false`.
        rt.update(|s, _| {
            s.composer.clear_draft();
            s.track_new_conversation(99);
            s.home_view = HomeView::PendingThread(99);
            s.pending_live_sends
                .push(crate::state::OptimisticUserMessage {
                    kb_mentions: Vec::new(),
                    id: 99,
                    thread_id: None,
                    text: "使用 $computer-use 失败重试".into(),
                    attachments: Vec::new(),
                    skill_refs: vec![SkillRef {
                        id: "managed-global:computer-use".into(),
                        name: "computer-use".into(),
                    }],
                    baseline_seq: 0,
                    matched_seq: None,
                    run_id: None,
                    created_at_ms: 0,
                });
            s.apply_bridge_event(crate::host_bridge::BridgeEvent::SendFailed {
                local_id: 99,
                error: "network error".into(),
            });
        });
        assert_eq!(rt.state.composer.edit.text, "使用 computer-use 失败重试");
        assert_eq!(rt.state.composer.edit.pills().count(), 1);
        assert!(rt.state.composer.pending_skills.is_empty());
        let restored = rt.state.composer.build_submission_payload().unwrap();
        assert_eq!(restored.body, "使用 $computer-use 失败重试");
        assert_eq!(restored.skill_refs.len(), 1);

        // `undo_user_message` clears stale `pending_mcps` and `inline_mcp_meta`.
        rt.update(|s, tx| {
            s.composer.push_pending_mcp(crate::composer::McpChipRef {
                id: "ext:claude:pencil".into(),
                name: "pencil".into(),
                display_label: "claude:pencil".into(),
            });
            s.undo_user_message("回退正文", None, None, &[], false, tx);
        });
        assert!(rt.state.composer.pending_mcps.is_empty());
        assert!(rt.state.composer.inline_mcp_meta.is_empty());

        // Cross-host check: remote host that matches neither composer nor settings returns `false`
        // even when local host has `builtin:computer-use` enabled.
        rt.update(|s, _| s.toggle_mcp_server("builtin:computer-use", true));
        assert!(rt.state.is_builtin_mcp_enabled("builtin:computer-use"));
        assert!(
            !rt.state.is_builtin_mcp_enabled_on_host(
                &HostId("host_unrelated_remote".into()),
                "builtin:computer-use"
            ),
            "is_builtin_mcp_enabled_on_host must NOT leak another host's composer.available_mcps"
        );
    }

    mod bots_ui_tests;

    #[test]
    fn thread_header_multi_tab_hosts_subagents_and_isolates_per_parent() {
        let mut s = DesktopState {
            home_view: HomeView::Thread("th_showcase".into()),
            ..DesktopState::default()
        };
        let c1 = "th_sub_claude_1".to_owned();
        let c2 = "th_sub_codex_2".to_owned();
        s.delegated_tasks_by_thread.insert(
            "th_showcase".into(),
            vec![
                pigcode_protocol::DelegatedTaskView {
                    id: "task-sub-1".into(),
                    parent_thread_id: pigcode_protocol::ThreadId("th_showcase".into()),
                    parent_run_id: pigcode_protocol::RunId("run-1".into()),
                    child_thread_id: pigcode_protocol::ThreadId(c1.clone()),
                    child_run_id: None,
                    tool_call_id: "call-sub-1".into(),
                    title: "梳理目录结构".into(),
                    role: Some("Explore".into()),
                    target_agent_id: "claude".into(),
                    target_instance_id: Some("claude".into()),
                    target_model_id: Some("deepseek-v4.1-flash".into()),
                    isolation: "shared".into(),
                    worktree_id: None,
                    worktree_branch: None,
                    parent_task_id: None,
                    depth: 1,
                    status: pigcode_protocol::DelegatedTaskStatus::Running,
                    work_state: pigcode_protocol::DelegatedTaskWorkState::Working,
                    pending_kind: None,
                    current_activity: None,
                    step_count: Some(1),
                    duration_ms: Some(12_000),
                    total_tokens: None,
                    result_summary: None,
                    error_message: None,
                    created_at: "2026-12-10T10:00:00Z".into(),
                    updated_at: "2026-12-10T10:00:12Z".into(),
                    completed_at: None,
                },
                pigcode_protocol::DelegatedTaskView {
                    id: "task-sub-2".into(),
                    parent_thread_id: pigcode_protocol::ThreadId("th_showcase".into()),
                    parent_run_id: pigcode_protocol::RunId("run-1".into()),
                    child_thread_id: pigcode_protocol::ThreadId(c2.clone()),
                    child_run_id: None,
                    tool_call_id: "call-sub-2".into(),
                    title: "审查计费边界".into(),
                    role: Some("Reviewer".into()),
                    target_agent_id: "codex".into(),
                    target_instance_id: Some("codex".into()),
                    target_model_id: Some("deepseek-v4.1-flash".into()),
                    isolation: "shared".into(),
                    worktree_id: None,
                    worktree_branch: None,
                    parent_task_id: None,
                    depth: 1,
                    status: pigcode_protocol::DelegatedTaskStatus::Completed,
                    work_state: pigcode_protocol::DelegatedTaskWorkState::ResultAvailable,
                    pending_kind: None,
                    current_activity: None,
                    step_count: Some(2),
                    duration_ms: Some(18_000),
                    total_tokens: None,
                    result_summary: Some("已发现 2 处溢出".into()),
                    error_message: None,
                    created_at: "2026-12-10T10:00:00Z".into(),
                    updated_at: "2026-12-10T10:00:18Z".into(),
                    completed_at: Some("2026-12-10T10:00:18Z".into()),
                },
            ],
        );

        let mut rt = Runtime::new(s, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let tab1_key = format!("thread-tab-subagent-{c1}");
        let tab2_key = format!("thread-tab-subagent-{c2}");
        let close1_key = format!("thread-tab-close-subagent-{c1}");

        assert!(rt.find("thread-tab-main").is_some());
        assert!(rt.find(&tab1_key).is_some());
        assert!(rt.find(&tab2_key).is_some());
        assert_eq!(rt.state.active_thread_tab, "main");

        // Clicking subagent 1 tab switches the main conversation column to that subagent's view.
        let (x1, y1) = rt.find(&tab1_key).expect("subagent 1 tab");
        rt.pointer_down(x1, y1);
        rt.pointer_up(x1, y1);
        rt.frame(0.0);
        assert_eq!(rt.state.active_thread_tab, format!("subagent:{c1}"));
        assert!(rt.find(&format!("wb-subagent-root-{c1}")).is_some());

        // Closing subagent 1 tab removes it from the header and falls back cleanly to `"main"`.
        let (cx, cy) = rt.find(&close1_key).expect("close subagent 1 tab");
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);
        assert_eq!(rt.state.active_thread_tab, "main");
        assert!(rt.find(&tab1_key).is_none());
        assert!(rt.find(&tab2_key).is_some());

        // Re-opening subagent 1 restores and focuses its tab in the main header.
        rt.update(|st, _| st.open_subagent_tab(&c1, Some("梳理目录结构")));
        rt.frame(0.0);
        assert_eq!(rt.state.active_thread_tab, format!("subagent:{c1}"));
        assert!(rt.find(&tab1_key).is_some());

        // Switching to another parent thread isolates subagent tabs strictly to their parent.
        rt.update(|st, _| st.open_thread("th_approve"));
        rt.frame(0.0);
        assert_eq!(rt.state.active_thread_tab, "main");
        assert!(rt.find(&tab1_key).is_none());
        assert!(rt.find(&tab2_key).is_none());
    }

    #[test]
    fn sidebar_limits_bucket_to_5_threads_with_show_more_show_less_and_auto_reveal() {
        let mut s = DesktopState::default();
        let host_id = s.selected_host_id.clone();
        s.threads.clear();
        for i in 0..11usize {
            s.threads.push(crate::state::ThreadDisplay {
                id: format!("th_p_{i:02}"),
                title: format!("分页测试会话 #{i:02}"),
                subtitle: String::new(),
                project_id: "proj_pigcode".into(),
                host_id: host_id.clone(),
                worktree_id: None,
                worktree_branch: None,
                agent_name: "Claude Code".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                time_label: format!("13:{:02}", 59 - i),
                updated_rank: (1000 - i) as u32,
                status: pigcode_protocol::ThreadStatus::Idle,
                unread: false,
                pinned: false,
                archived: false,
            });
        }
        s.home_view = HomeView::Thread("th_p_00".into());

        let mut rt = Runtime::new(s, view, (1360.0, 860.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let more_key = "sidebar-show-more-wt::proj_pigcode::main";
        let less_key = "sidebar-show-less-wt::proj_pigcode::main";

        // Initially capped at 5 threads + 「显示更多」 visible.
        for i in 0..5 {
            assert!(
                rt.find(&format!("thread-row-th_p_{i:02}")).is_some(),
                "top-5 thread th_p_{i:02} must be visible"
            );
        }
        assert!(
            rt.find("thread-row-th_p_05").is_none(),
            "6th thread must be hidden behind 「显示更多」"
        );
        let (x1, y1) = rt.find(more_key).expect("显示更多 button should appear");
        assert!(rt.find(less_key).is_none());

        // Click 「显示更多」 once: expands 5 -> 10 (+5 step like ZCode), still has 1 remaining.
        rt.pointer_down(x1, y1);
        rt.pointer_up(x1, y1);
        rt.frame(0.0);
        for i in 0..10 {
            assert!(rt.find(&format!("thread-row-th_p_{i:02}")).is_some());
        }
        assert!(rt.find("thread-row-th_p_10").is_none());
        let (x2, y2) = rt
            .find(more_key)
            .expect("显示更多 button should remain while 11th thread is hidden");

        // Click 「显示更多」 second time: reveals all 11 threads and switches trigger to 「显示更少」.
        rt.pointer_down(x2, y2);
        rt.pointer_up(x2, y2);
        rt.frame(0.0);
        assert!(rt.find("thread-row-th_p_10").is_some());
        assert!(rt.find(more_key).is_none());
        let (lx, ly) = rt.find(less_key).expect("显示更少 button should appear");

        // Click 「显示更少」: folds cleanly back to 5 threads.
        rt.pointer_down(lx, ly);
        rt.pointer_up(lx, ly);
        rt.frame(0.0);
        assert!(rt.find("thread-row-th_p_04").is_some());
        assert!(rt.find("thread-row-th_p_05").is_none());
        assert!(rt.find(more_key).is_some());

        // Opening thread #8 (index 7) automatically reveals up to 10 (ceil(8/5)*5) like ZCode.
        rt.update(|st, _| st.open_thread("th_p_07"));
        rt.frame(0.0);
        assert!(
            rt.find("thread-row-th_p_07").is_some(),
            "active thread beyond top-5 must auto-reveal"
        );
        assert!(rt.find("thread-row-th_p_09").is_some());
        assert!(rt.find("thread-row-th_p_10").is_none());
    }
}

#[cfg(test)]
#[path = "tests/agent_setup.rs"]
mod agent_setup_tests;
