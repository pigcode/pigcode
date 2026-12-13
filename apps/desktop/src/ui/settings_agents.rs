//! Focused `Settings → Agent` Master-Detail view (T3 Code Multi-Instance + Per-Instance Auth),
//! strictly following `agents/desktop-settings-style.md`:
//! - Flat hairline layout on unified `content_bg`, zero outer card boxes or nested bordered cards.
//! - Left Master pane (`w(236.0)` + `0.5px` vertical hairline): scrollable `我的 Agent` concrete
//!   instances with T3-style corner-badged icons + pinned `+ 添加 Agent` footer.
//! - Right Detail pane ALWAYS renders the selected Agent cleanly (header with `探测` + `+ 多开` +
//!   Switch + `重置默认`/`卸载`/`删除`, `认证与登录`, `外观与标识`, T3 `模型管理`, `启动与环境`).
//! - `+ 添加 Agent` / `+ 多开` open the centered T3 Code step-by-step Modal Wizard (`w(560.0)`):
//!   `1 选择类型` › `2 命名与标识` › `3 认证与配置` (› `4 登录认证` for seamless in-modal OAuth).

use pigcode_protocol::domain::DefaultAgentSlot;
use pigcode_protocol::{
    AcpDistributionKind, AcpProbeResult, AcpRegistryEntry, AgentAuthPhase, AgentAuthState,
    AgentInstanceOrigin, AgentVersionStatus,
};
use rune::{Color, El, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextInput, popover, scrim};

use crate::host_bridge::open_external_https_url;
use crate::state::{
    AGENT_ACCENT_PALETTE, AddAgentMoreSourceTab, AddAgentWizardStep, AgentAuthFlowUiState,
    AgentConfigItem, AntigravityAuthMode, CLAUDE_GATEWAY_PRESETS, ClaudeAuthMode, CodexAuthMode,
    CodexCreateAuthMode, DesktopState, MultiInstanceProvider, SecretKvRow,
};
use crate::state_sync::effort_short_label;
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, mount_settings_modal, pill_primary_btn,
    pill_secondary_btn, quiet_badge, quiet_text_btn, settings_field_input, settings_flat_row,
    settings_group_card, settings_group_section, settings_secure_field_input, status_dot_label,
    wizard_progress,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

/// Formats raw CLI version strings cleanly as `v2.4.4` / `v2.1.335` / `v1.5.23`
/// (never `vopencode v2.4.4` or `vv1.5.23`).
pub(crate) fn format_display_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for token in trimmed.split_whitespace() {
        let cleaned = token
            .trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | ':' | '[' | ']'))
            .trim_start_matches(['v', 'V']);
        let mut parts = cleaned.split('.');
        let major_ok = parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        let minor_ok = parts
            .next()
            .is_some_and(|p| p.chars().next().is_some_and(|c| c.is_ascii_digit()));
        if major_ok && minor_ok {
            return Some(format!("v{cleaned}"));
        }
    }
    let fallback = trimmed.trim_start_matches(['v', 'V']).trim();
    (!fallback.is_empty()).then(|| format!("v{fallback}"))
}

pub fn build_agents_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let compact = state.workbench_full_avail() < 690.0;
    let selected_id = state
        .settings
        .selected_agent_id
        .as_deref()
        .filter(|id| state.settings.agents.iter().any(|a| a.id == *id))
        .or_else(|| state.settings.agents.first().map(|a| a.id.as_str()));

    let show_list = compact && (state.settings.agent_compact_list || selected_id.is_none());
    let right_content = match selected_id.filter(|_| !show_list) {
        Some(id) => build_agent_detail_pane(state, id, t, layer),
        None => col()
            .key("settings-agent-detail-empty")
            .w_full()
            .py(36.0)
            .gap(12.0)
            .child(
                text("暂无已配置的 Agent 实例")
                    .font(t.ty_page_title)
                    .color(t.text_primary),
            )
            .child(
                text("点击「添加 Agent」快速创建 Claude Code、Antigravity、Codex、OpenCode 实例，或从官方目录一键安装。")
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .wrap(),
            )
            .child(
                row().pt(4.0).child(pill_primary_btn(
                    "settings-empty-add-agent-btn",
                    "+ 添加 Agent",
                    t,
                    |s| s.open_add_agent_wizard(),
                )),
            ),
    };

    if state.settings.add_agent_wizard.open {
        mount_add_agent_wizard_modal(state, t, layer);
    }

    let right_pane = col()
        .key("settings-agents-detail-scroll")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .pl(if compact { 0.0 } else { 24.0 })
        .pr(6.0)
        .pt(14.0)
        .pb(32.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(right_content);

    let back = (compact && !show_list).then(|| {
        super::settings::settings_back_btn(
            "settings-agent-back-to-list",
            "返回 Agent 列表",
            t,
            |s| {
                s.settings.agent_compact_list = true;
                s.settings.agent_version_picker_open = false;
            },
        )
    });

    let mut body = row()
        .key("settings-agents-master-detail")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0);
    if compact {
        body = if show_list {
            body.child(build_master_pane(state, t).w_full().pr(0.0))
        } else {
            body.child(right_pane)
        };
    } else {
        body = body
            .child(build_master_pane(state, t))
            .child(el().w(0.5).h_full().fill(t.hairline).a11y_hidden())
            .child(right_pane);
    }

    let updatable_count = state.dedup_updatable_agent_ids().len();
    let mut header_btns = row().gap(8.0).center_y();
    if state.settings.agent_version_batch_updating {
        header_btns = header_btns.child(pill_primary_btn(
            "settings-agents-update-all",
            "正在更新…",
            t,
            |s| s.update_all_outdated_agents(),
        ));
    } else if updatable_count > 0 {
        header_btns = header_btns.child(pill_primary_btn(
            "settings-agents-update-all",
            format!("全部更新（{updatable_count}）"),
            t,
            |s| s.update_all_outdated_agents(),
        ));
    }
    header_btns = header_btns
        .child(pill_secondary_btn(
            "settings-agents-check-updates",
            if state.settings.agent_version_checking {
                "检查中…"
            } else {
                "检查更新"
            },
            None,
            false,
            t,
            |s| {
                s.check_agent_versions(None, true);
            },
        ))
        .child(pill_secondary_btn(
            "settings-agents-rescan",
            "重新扫描",
            Some(&icons::REFRESH),
            false,
            t,
            |s| {
                s.refresh_settings_agents();
            },
        ));

    let top_header = row()
        .w_full()
        .pb(14.0)
        .center_y()
        .gap(12.0)
        .children(back)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(text("Agent").font(t.ty_page_title).color(t.text_primary))
                .child(
                    text("管理主机上的 Agent 实例和模型")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
        .child(header_btns);

    col()
        .key("settings-agents-page")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(top_header)
        .child(hairline(t.hairline).w_full())
        .child(body)
}

// ---------------------------------------------------------------------------
// Left Master Pane (`w = 236`, flat hairline, zero outer card box)
// ---------------------------------------------------------------------------

fn build_master_pane(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let sel_id = state
        .settings
        .selected_agent_id
        .as_deref()
        .filter(|id| state.settings.agents.iter().any(|a| a.id == *id))
        .or_else(|| state.settings.agents.first().map(|a| a.id.as_str()));

    let mut agents_scroll = col()
        .key("settings-agents-card")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .py(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if state.settings.agents.is_empty() {
        agents_scroll = agents_scroll.child(
            col()
                .key("settings-agent-empty")
                .w_full()
                .px(8.0)
                .py(14.0)
                .gap(4.0)
                .child(
                    text("暂无可用 Agent")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    text("点击下方「+ 添加 Agent」创建或安装")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .wrap(),
                ),
        );
    } else {
        for agent in &state.settings.agents {
            let selected = sel_id == Some(agent.id.as_str());
            agents_scroll = agents_scroll.child(build_master_agent_row(state, agent, selected, t));
        }
    }

    let add_btn = row()
        .key("settings-add-agent-btn")
        .role("button")
        .label("添加 Agent")
        .cursor(cursor)
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            s.open_add_agent_wizard();
        })
        .child(icon(&icons::PLUS, 14.0).color(t.text_secondary))
        .child(
            text("添加 Agent")
                .font(t.ty_caption)
                .color(t.text_secondary),
        );

    col()
        .key("settings-agents-master-pane")
        .w(236.0)
        .h_full()
        .min_h(0.0)
        .pr(12.0)
        .child(
            row().w_full().pt(12.0).px(8.0).pb(2.0).center_y().child(
                text(format!("我的 Agent（{}）", state.settings.agents.len()))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .grow(1.0),
            ),
        )
        .child(agents_scroll)
        .child(hairline(t.hairline).w_full())
        .child(el().w_full().py(10.0).child(instant_interactive(add_btn)))
}

fn build_master_agent_row(
    state: &DesktopState,
    agent: &AgentConfigItem,
    selected: bool,
    t: &PigcodeTheme,
) -> El {
    let probing = state.settings.agent_probing_ids.contains(&agent.id);
    let updating_ver = state.is_agent_version_updating(agent);
    let update_available = agent
        .version_info
        .as_ref()
        .is_some_and(|vi| vi.status == AgentVersionStatus::UpdateAvailable);
    let probe = state.settings.agent_probes.get(&agent.id);
    let formatted_ver = agent
        .version_info
        .as_ref()
        .and_then(|vi| vi.current_version.as_deref())
        .or(agent.version.as_deref())
        .and_then(format_display_version);

    let (status_dot, status_text) = if state.settings.agent_setup.missing_driver(&agent.id) {
        (t.warning, "缺少驱动".into())
    } else if !agent.enabled {
        (t.text_muted.alpha(0.45), "已停用".to_owned())
    } else if updating_ver {
        (t.warning, "正在更新版本…".to_owned())
    } else if probing {
        (t.warning, "正在探测…".to_owned())
    } else if !agent.installed {
        (t.text_muted, agent.unavailable_label().into())
    } else if matches!(
        agent.auth_state,
        Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
    ) {
        (t.warning, "待认证".to_owned())
    } else if let Some(p) = probe {
        if p.ok {
            if update_available {
                let label = formatted_ver
                    .map(|v| format!("已就绪 · {v} · 可更新"))
                    .unwrap_or_else(|| "已就绪 · 可更新".to_owned());
                (t.success, label)
            } else {
                (t.success, format!("已就绪 · {}ms", p.latency_ms))
            }
        } else {
            (t.danger, "探测失败".to_owned())
        }
    } else if agent.installed {
        let is_verified_ready = matches!(
            agent.auth_state,
            Some(AgentAuthState::Authenticated | AgentAuthState::Configured)
        );
        let state_word = if is_verified_ready {
            "已就绪"
        } else if !agent.models.is_empty() {
            "已获取模型"
        } else {
            "已安装"
        };
        let dot = if is_verified_ready {
            t.success
        } else {
            t.text_muted
        };
        let suffix = match (formatted_ver, update_available) {
            (Some(v), true) => format!("{state_word} · {v} · 可更新"),
            (None, true) => format!("{state_word} · 可更新"),
            (Some(v), false) => format!("{state_word} · {v}"),
            (None, false) => state_word.to_owned(),
        };
        (dot, suffix)
    } else {
        (t.text_muted.alpha(0.55), "未安装".to_owned())
    };

    let same_brand_count = icons::count_same_brand(
        agent.brand_key(),
        Some(&agent.id),
        &agent.name,
        state
            .settings
            .agents
            .iter()
            .map(|a| (a.brand_key(), Some(a.id.as_str()), a.name.as_str())),
    );
    let show_badge =
        icons::should_show_instance_badge(same_brand_count, agent.accent_color.as_deref());
    let cutout_bg = if selected { t.selected } else { t.content_bg };

    let mut brand = icons::agent_instance_icon(
        agent.brand_key(),
        Some(&agent.id),
        &agent.name,
        agent.accent_color.as_deref(),
        show_badge,
        18.0,
        cutout_bg,
        t,
    );
    if !agent.enabled {
        brand = brand.opacity(0.48);
    }

    let name = if state
        .settings
        .agents
        .iter()
        .any(|a| a.id != agent.id && a.name == agent.name)
    {
        format!("{} · {}", agent.name, agent.id)
    } else {
        agent.name.clone()
    };
    let name_row = row().w_full().min_w(0.0).gap(5.0).center_y().child(
        text(name.clone())
            .font(t.ty_ui)
            .color(if agent.enabled {
                t.text_primary
            } else {
                t.text_muted
            })
            .truncate()
            .help_when_truncated(name)
            .shrink()
            .min_w(0.0),
    );

    let select_id = agent.id.clone();
    let mut r = row()
        .key(format!("settings-agent-row-{}", agent.id))
        .role("button")
        .label(agent.name.clone())
        .cursor(t.interactive_cursor())
        .w_full()
        .min_h(44.0)
        .px(8.0)
        .py(6.0)
        .gap(9.0)
        .center_y()
        .radius(8.0)
        .fill(if selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_agent_instance(&select_id);
        })
        .child(brand)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(name_row)
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(
                            el().size(5.5, 5.5)
                                .radius(3.0)
                                .fill(status_dot)
                                .a11y_hidden(),
                        )
                        .child(
                            text(status_text)
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                ),
        );
    if !selected {
        r = r.hover(t.hover).press(t.selected);
    }
    instant_interactive(r)
}

// ---------------------------------------------------------------------------
// Right Pane Mode 2: Selected Agent Instance Detail
// ---------------------------------------------------------------------------

fn build_agent_detail_pane(
    state: &DesktopState,
    instance_id: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let Some(agent) = state.settings.agents.iter().find(|a| a.id == instance_id) else {
        return col()
            .key("settings-agent-detail-empty")
            .w_full()
            .py(32.0)
            .gap(8.0)
            .child(
                text("正在加载本机 Agent 列表…")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            )
            .child(
                text("若本机尚未安装任何 Agent，可点击左下角「+ 添加 Agent」从官方目录一键安装。")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    };

    let cursor = t.interactive_cursor();
    let is_builtin = agent.is_default();
    let remove_registry_files =
        agent.registry_id.as_ref().is_some_and(|registry_id| {
            !state.settings.agents.iter().any(|other| {
                other.id != agent.id && other.registry_id.as_ref() == Some(registry_id)
            })
        });
    let probing = state.settings.agent_probing_ids.contains(&agent.id);
    let probe = state.settings.agent_probes.get(&agent.id);

    let same_brand_count = icons::count_same_brand(
        agent.brand_key(),
        Some(&agent.id),
        &agent.name,
        state
            .settings
            .agents
            .iter()
            .map(|a| (a.brand_key(), Some(a.id.as_str()), a.name.as_str())),
    );
    let show_badge =
        icons::should_show_instance_badge(same_brand_count, agent.accent_color.as_deref());

    let origin_label = match agent.origin {
        Some(AgentInstanceOrigin::BuiltinDefault) => "内置默认",
        Some(AgentInstanceOrigin::AutoDiscovered) => "自动发现",
        Some(AgentInstanceOrigin::Registry) => "官方目录",
        Some(AgentInstanceOrigin::Custom) => "自定义",
        None if is_builtin => "内置默认",
        None => "ACP",
    };

    let (status_dot, status_text) = if state.settings.agent_setup.missing_driver(&agent.id) {
        (t.warning, "缺少驱动".into())
    } else if !agent.enabled {
        (
            t.text_muted.alpha(0.5),
            "主机已停用，可单独为项目启用".to_owned(),
        )
    } else if probing {
        (t.warning, "正在探测握手…".to_owned())
    } else if !agent.installed {
        (t.text_muted, agent.unavailable_label().into())
    } else if let Some(p) = probe {
        if p.ok {
            (t.success, format!("探测就绪 · {}ms", p.latency_ms))
        } else {
            (t.danger, "探测失败".to_owned())
        }
    } else if agent.installed {
        if matches!(
            agent.auth_state,
            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
        ) {
            (t.warning, "未登录".to_owned())
        } else {
            (
                t.success,
                agent
                    .status_message
                    .clone()
                    .unwrap_or_else(|| "已检测到可执行文件".to_owned()),
            )
        }
    } else {
        (t.text_muted.alpha(0.55), "未安装".to_owned())
    };

    let mut metadata = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(quiet_badge(origin_label, t.text_secondary, t));
    if let Some(ver) = agent.version.as_deref().and_then(format_display_version) {
        metadata = metadata.child(quiet_badge(ver, t.text_muted, t));
    }
    metadata = metadata
        .child(status_dot_label(Some(status_dot), status_text, t.text_secondary, t).shrink());

    let id_probe = agent.id.clone();
    let id_toggle = agent.id.clone();
    let id_delete = agent.id.clone();
    let id_delete_confirm = agent.id.clone();
    let confirming_delete =
        state.settings.pending_confirm_delete_agent_id.as_deref() == Some(agent.id.as_str());

    let setup = &state.settings.agent_setup;
    let missing = setup.missing_driver(&agent.id);
    let blocked = agent.disappears_on_reset()
        && setup
            .references(&agent.id)
            .is_some_and(|r| r.has_active_bindings());
    let mut header_actions = row()
        .key("settings-agent-detail-actions")
        .gap(8.0)
        .center_y()
        .justify_end()
        .flex_wrap()
        .shrink();
    if !missing && !confirming_delete {
        header_actions = header_actions.child(pill_secondary_btn(
            "agent-detail-probe",
            if probing { "探测中…" } else { "探测" },
            Some(&icons::REFRESH),
            false,
            t,
            move |s| s.probe_agent_instance(&id_probe),
        ));
        header_actions = header_actions.child(
            Switch::new(agent.enabled)
                .flat()
                .label(format!("启用 {}", agent.name))
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| s.toggle_agent_enabled(&id_toggle))
                .build(&t.kit)
                .key(format!("agent-enable-switch-{}", agent.id)),
        );
    }
    if is_builtin && !confirming_delete {
        if agent.customized && !missing {
            header_actions = header_actions.child(quiet_text_btn(
                format!("agent-reset-{}", agent.id),
                "重置默认",
                t.text_secondary,
                t,
                move |s| s.confirm_agent_removal(&id_delete),
            ));
        }
    } else if confirming_delete {
        if !blocked && setup.loading.is_none() {
            if remove_registry_files {
                let keep = agent.id.clone();
                header_actions = header_actions.child(pill_secondary_btn(
                    format!("agent-keep-runtime-{}", agent.id),
                    "仅删除实例",
                    None,
                    false,
                    t,
                    move |s| s.reset_or_delete_agent(&keep, false),
                ));
            }
            header_actions = header_actions.child(pill_primary_btn(
                format!("agent-delete-confirm-{}", agent.id),
                if is_builtin {
                    "确认重置"
                } else if remove_registry_files {
                    "确认卸载"
                } else {
                    "确认删除"
                },
                t,
                move |s| s.reset_or_delete_agent(&id_delete_confirm, remove_registry_files),
            ));
        }
        header_actions = header_actions.child(quiet_text_btn(
            format!("agent-delete-cancel-{}", agent.id),
            "取消",
            t.text_secondary,
            t,
            |s| s.settings.pending_confirm_delete_agent_id = None,
        ));
    } else {
        header_actions = header_actions.child(quiet_text_btn(
            format!("agent-delete-{}", agent.id),
            if remove_registry_files {
                "卸载"
            } else {
                "删除"
            },
            t.danger,
            t,
            move |s| {
                s.confirm_agent_removal(&id_delete);
            },
        ));
    }

    // Reserve room for the name before wrapping the actions onto a separate line.
    let identity = row()
        .grow(1.0)
        .min_w(180.0)
        .items_start()
        .gap(12.0)
        .child(icons::agent_instance_icon(
            agent.brand_key(),
            Some(&agent.id),
            &agent.name,
            agent.accent_color.as_deref(),
            show_badge,
            26.0,
            t.content_bg,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(agent.name.clone())
                        .key("settings-agent-detail-name")
                        .font(t.ty_page_title)
                        .color(t.text_primary)
                        .w_full()
                        .wrap_anywhere()
                        .max_lines(2)
                        .help_when_truncated(agent.name.clone()),
                )
                .child(metadata),
        );
    let detail_header = row()
        .key(format!("settings-agent-header-{}", agent.id))
        .w_full()
        .items_start()
        .justify_end()
        .flex_wrap()
        .gap(12.0)
        .child(identity)
        .child(header_actions);

    let mut page = col()
        .key("settings-agent-detail")
        .w_full()
        .gap(20.0)
        .child(detail_header);

    if confirming_delete {
        page = page.child(add::removal_summary(state, agent, blocked, t));
    }
    if missing {
        return page.child(settings_group_section("驱动不可用",None,settings_flat_row(&agent.name,
            "此主机暂不支持该实例的驱动。原配置与历史会话已保留，可在支持该驱动的主机版本中继续使用。",
            text(agent.id.clone()).max_w(180.).truncate().font(t.ty_caption).color(t.text_muted),t),t));
    }
    if let Some(p) = probe.filter(|_| agent.enabled) {
        page = page.child(build_probe_result_strip(&agent.id, p, false, t));
    }
    if let Some(hint) = &agent.install_hint {
        page = page.child(
            el().w_full()
                .px(12.0)
                .py(9.0)
                .radius(8.0)
                .fill(t.field_bg)
                .child(
                    text(hint.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        );
    }

    // Section 1: Per-Instance Auth & Sign-In (`认证与登录` for Antigravity, Claude, Codex)
    if let Some(auth_section) = build_agent_auth_section(state, agent, t, cursor) {
        page = page.child(auth_section);
    } else if let Some(login) = add::cli_account(agent, t) {
        page = page.child(login);
    }

    // Section 2: Appearance & Identity (display name + 6-color accent dots)
    page = page.child(build_agent_identity_section(state, agent, t, cursor));

    // Section 3: Version Control, Updates & Targeted Pinning/Rollback (`版本与更新`)
    if agent.enabled
        && !agent.managed_codex()
        && agent
            .config_summary
            .as_ref()
            .is_none_or(|v| v.server_url.is_none())
    {
        page = page.child(build_agent_version_section(state, agent, t, cursor, layer));
    }

    // Section 4: T3-style Model Management (default, ★ favorite, 👁 hide, custom ×, inline add)
    if agent.enabled || !agent.models.is_empty() {
        page = page.child(build_agent_models_section(state, agent, t, cursor));
    }

    // Section 5: Unified Launch & Environment + collapsible Advanced Options
    page = page.child(build_agent_launch_section(state, agent, probe, t, cursor));

    page
}

fn build_agent_auth_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> Option<El> {
    if let Some(slot) = DefaultAgentSlot::find(&agent.id).filter(|_| {
        agent.uses_legacy_slot(
            state.settings.agent_setup.legacy
                || (state.live_mode && state.settings.agent_setup.catalog.is_none()),
        )
    }) {
        let description = if !agent.installed {
            format!("请在所选主机安装 {} 后重新扫描。", slot.cli)
        } else if matches!(
            agent.auth_state,
            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
        ) {
            format!("请在所选主机的 {} 中完成登录后重新扫描。", slot.cli)
        } else {
            "账号和运行配置由所选主机的 CLI 管理。".to_owned()
        };
        let status = agent.auth_summary.as_deref().unwrap_or("跟随主机 CLI");
        let section = settings_flat_row(
            "跟随主机 CLI",
            description,
            text(status)
                .max_w(180.0)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
            t,
        );
        return Some(
            settings_group_section("认证与登录", None, section, t)
                .key("settings-agent-auth-section"),
        );
    }

    let provider = MultiInstanceProvider::from_agent(agent)?;
    if !matches!(
        provider,
        MultiInstanceProvider::Antigravity
            | MultiInstanceProvider::Claude
            | MultiInstanceProvider::GrokBuild
            | MultiInstanceProvider::Codex
    ) {
        return None;
    }

    let draft = &state.settings.agent_detail;
    let iid = agent.id.clone();
    let busy = state.settings.agent_auth_busy_id.as_deref() == Some(agent.id.as_str());
    let active_flow = state
        .settings
        .agent_auth_flow
        .as_ref()
        .filter(|f| f.instance_id == agent.id);
    let wizard = &state.settings.add_agent_wizard;
    let wizard_auth_target = wizard
        .created_instance_id
        .as_deref()
        .or_else(|| active_flow.map(|f| f.instance_id.as_str()));
    let wizard_owns_auth = wizard.open
        && wizard.step == AddAgentWizardStep::Authenticate
        && wizard_auth_target == Some(agent.id.as_str());
    let flow_in_progress = active_flow.is_some_and(|f| {
        matches!(
            f.phase,
            AgentAuthPhase::Starting
                | AgentAuthPhase::AwaitingBrowser
                | AgentAuthPhase::AwaitingCode
                | AgentAuthPhase::Verifying
        )
    });
    let existing_secrets: &[String] = agent
        .config_summary
        .as_ref()
        .map(|s| s.secret_env_keys.as_slice())
        .unwrap_or(&[]);

    let (auth_dot, auth_desc) = match agent.auth_state {
        Some(AgentAuthState::Authenticated) => (
            t.success,
            agent
                .auth_summary
                .clone()
                .unwrap_or_else(|| "已完成登录".into()),
        ),
        Some(AgentAuthState::Configured) => (
            t.success,
            agent
                .auth_summary
                .clone()
                .unwrap_or_else(|| "凭证已配置".into()),
        ),
        Some(AgentAuthState::NeedsReauth) => (
            t.warning,
            agent
                .auth_summary
                .clone()
                .unwrap_or_else(|| "登录已过期，请重新登录".into()),
        ),
        Some(AgentAuthState::Unauthenticated) => (
            t.warning,
            agent
                .auth_summary
                .clone()
                .unwrap_or_else(|| "未登录".into()),
        ),
        _ => (
            t.text_muted.alpha(0.6),
            agent
                .auth_summary
                .clone()
                .unwrap_or_else(|| "尚未检测到登录状态".into()),
        ),
    };

    let mut section = col().w_full();

    let follows_cli = agent.is_default()
        && agent.config_dir.trim().is_empty()
        && agent.shadow_home.as_deref().is_none_or(str::is_empty);
    let sign_in_label = if follows_cli {
        "登录独立账号"
    } else {
        "登录"
    };
    let sign_in_again = if follows_cli {
        "登录独立账号"
    } else {
        "重新登录"
    };
    match provider {
        MultiInstanceProvider::Antigravity => {
            let iid_mode = iid.clone();
            let mode_bar = build_inline_choice_pill(
                "agent-auth-mode-antigravity",
                &[
                    ("Google 账号", AntigravityAuthMode::OAuthPersonal),
                    ("Gemini Enterprise", AntigravityAuthMode::OAuthBusiness),
                    ("Gemini API Key", AntigravityAuthMode::GeminiApiKey),
                    ("Agent Platform", AntigravityAuthMode::AgentPlatform),
                ],
                draft.antigravity_auth_mode,
                t,
                move |s, mode| s.set_agent_antigravity_auth_mode(&iid_mode, mode),
            );
            section = section
                .child(settings_flat_row(
                    "认证方式",
                    "选择此 Antigravity 实例的独立认证模式",
                    mode_bar,
                    t,
                ))
                .child(hairline(t.hairline).w_full());

            match draft.antigravity_auth_mode {
                AntigravityAuthMode::OAuthPersonal | AntigravityAuthMode::OAuthBusiness => {
                    if draft.antigravity_auth_mode == AntigravityAuthMode::OAuthBusiness {
                        let enterprise_id = iid.clone();
                        section = section
                            .child(add::enterprise_fields(state, t, true))
                            .child(hairline(t.hairline).w_full())
                            .child(row().w_full().px(16.).py(10.).justify_end().child(
                                pill_secondary_btn(
                                    "agent-auth-save-enterprise",
                                    "保存企业配置",
                                    None,
                                    false,
                                    t,
                                    move |s| s.save_agent_antigravity_auth_config(&enterprise_id),
                                ),
                            ))
                            .child(hairline(t.hairline).w_full());
                    }
                    let is_isolated = !agent.config_dir.trim().is_empty();
                    let is_authed = matches!(agent.auth_state, Some(AgentAuthState::Authenticated));
                    let mut actions = row().gap(8.0).center_y();
                    if busy {
                        actions =
                            actions.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
                    } else if flow_in_progress {
                        actions = actions
                            .child(text("登录进行中").font(t.ty_caption).color(t.text_muted));
                    } else if !is_isolated {
                        let iid_start = iid.clone();
                        if is_authed {
                            actions = actions.child(pill_secondary_btn(
                                "agent-auth-start-btn",
                                "切换为独立目录登录",
                                None,
                                false,
                                t,
                                move |s| s.start_agent_auth(&iid_start),
                            ));
                        } else {
                            actions = actions.child(pill_primary_btn(
                                "agent-auth-start-btn",
                                "使用 Google 登录",
                                t,
                                move |s| s.start_agent_auth(&iid_start),
                            ));
                        }
                    } else if is_authed {
                        let iid_relogin = iid.clone();
                        let iid_logout = iid.clone();
                        actions = actions
                            .child(pill_secondary_btn(
                                "agent-auth-start-btn",
                                "重新登录",
                                None,
                                false,
                                t,
                                move |s| s.start_agent_auth(&iid_relogin),
                            ))
                            .child(quiet_text_btn(
                                "agent-auth-logout-btn",
                                "退出登录",
                                t.danger,
                                t,
                                move |s| s.logout_agent_auth(&iid_logout),
                            ));
                    } else {
                        let iid_start = iid.clone();
                        actions = actions.child(pill_primary_btn(
                            "agent-auth-start-btn",
                            "使用 Google 登录",
                            t,
                            move |s| s.start_agent_auth(&iid_start),
                        ));
                    }

                    section = section.child(
                        row()
                            .key("agent-auth-status-row")
                            .w_full()
                            .min_h(54.0)
                            .px(16.0)
                            .py(11.0)
                            .gap(16.0)
                            .center_y()
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                                    .gap(3.0)
                                    .child(
                                        text("登录状态").font(t.ty_ui_medium).color(t.text_primary),
                                    )
                                    .child(status_dot_label(
                                        Some(auth_dot),
                                        auth_desc,
                                        t.text_secondary,
                                        t,
                                    )),
                            )
                            .child(actions),
                    );
                    if !wizard_owns_auth && let Some(flow) = active_flow {
                        section = section
                            .child(hairline(t.hairline).w_full())
                            .child(build_active_auth_flow_strip(provider, flow, t));
                    }
                }
                AntigravityAuthMode::GeminiApiKey => {
                    let has_key = existing_secrets
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case("GEMINI_API_KEY"));
                    let iid_save = iid.clone();
                    let right = row()
                        .gap(8.0)
                        .center_y()
                        .child(settings_secure_field_input(
                            Some(240.0),
                            8.0,
                            &draft.auth_api_key_edit,
                            "GEMINI_API_KEY",
                            if has_key {
                                "已加密保存，留空保持不变"
                            } else {
                                "粘贴 GEMINI_API_KEY…"
                            },
                            t,
                            |s| &mut s.settings.agent_detail.auth_api_key_edit,
                        ))
                        .child(pill_primary_btn(
                            "agent-auth-save-btn",
                            "保存",
                            t,
                            move |s| s.save_agent_antigravity_auth_config(&iid_save),
                        ));
                    section = section.child(settings_flat_row(
                        "GEMINI_API_KEY",
                        "使用 local:v1 加密保存在本机，自动隔离到此实例目录",
                        right,
                        t,
                    ));
                }
                AntigravityAuthMode::AgentPlatform => {
                    let has_key = existing_secrets
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case("GOOGLE_API_KEY"));
                    let iid_save = iid.clone();
                    section = section
                        .child(settings_flat_row(
                            "GOOGLE_API_KEY（可选）",
                            "加密保存为该实例的 GOOGLE_API_KEY",
                            settings_secure_field_input(
                                Some(260.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "GOOGLE_API_KEY",
                                if has_key {
                                    "已加密保存，留空保持不变"
                                } else {
                                    "可选：粘贴 GOOGLE_API_KEY…"
                                },
                                t,
                                |s| &mut s.settings.agent_detail.auth_api_key_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GCP Project",
                            "Enterprise / Vertex AI 项目 ID",
                            settings_field_input(
                                Some(260.0),
                                8.0,
                                &draft.gcp_project_edit,
                                "GCP Project",
                                "例如 my-gcp-project",
                                t,
                                |s| &mut s.settings.agent_detail.gcp_project_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GCP Location",
                            "Vertex AI 区域（如 us-central1、global）",
                            settings_field_input(
                                Some(260.0),
                                8.0,
                                &draft.gcp_location_edit,
                                "GCP Location",
                                "例如 us-central1",
                                t,
                                |s| &mut s.settings.agent_detail.gcp_location_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(row().w_full().px(16.0).py(12.0).justify_end().child(
                            pill_primary_btn("agent-auth-save-btn", "保存", t, move |s| {
                                s.save_agent_antigravity_auth_config(&iid_save)
                            }),
                        ));
                }
            }
        }
        MultiInstanceProvider::Claude => {
            let iid_mode = iid.clone();
            let mode_bar = build_inline_choice_pill(
                "agent-auth-mode-claude",
                &[
                    ("OAuth 登录", ClaudeAuthMode::OAuth),
                    ("API Key / 网关", ClaudeAuthMode::ApiKeyGateway),
                ],
                draft.claude_auth_mode,
                t,
                move |s, mode| s.select_detail_claude_auth_mode(&iid_mode, mode),
            );
            section = section
                .child(settings_flat_row(
                    "认证方式",
                    "独立管理此 Claude 实例的 OAuth 会话或 API 网关凭证",
                    mode_bar,
                    t,
                ))
                .child(hairline(t.hairline).w_full());

            match draft.claude_auth_mode {
                ClaudeAuthMode::OAuth => {
                    let is_authed = matches!(agent.auth_state, Some(AgentAuthState::Authenticated));
                    let mut actions = row().gap(8.0).center_y();
                    if busy {
                        actions =
                            actions.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
                    } else if flow_in_progress {
                        actions = actions
                            .child(text("登录进行中").font(t.ty_caption).color(t.text_muted));
                    } else if is_authed {
                        let iid_start = iid.clone();
                        actions = actions.child(pill_secondary_btn(
                            "agent-auth-start-btn",
                            sign_in_again,
                            None,
                            false,
                            t,
                            move |s| s.start_agent_auth(&iid_start),
                        ));
                        if agent.can_sign_out || !agent.config_dir.trim().is_empty() {
                            let iid_logout = iid.clone();
                            actions = actions.child(quiet_text_btn(
                                "agent-auth-logout-btn",
                                "退出登录",
                                t.danger,
                                t,
                                move |s| s.logout_agent_auth(&iid_logout),
                            ));
                        }
                    } else {
                        let iid_start = iid.clone();
                        actions = actions.child(pill_primary_btn(
                            "agent-auth-start-btn",
                            sign_in_label,
                            t,
                            move |s| s.start_agent_auth(&iid_start),
                        ));
                    }
                    section = section.child(
                        row()
                            .key("agent-auth-status-row")
                            .w_full()
                            .min_h(54.0)
                            .px(16.0)
                            .py(11.0)
                            .gap(16.0)
                            .center_y()
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                                    .gap(3.0)
                                    .child(
                                        text("登录状态").font(t.ty_ui_medium).color(t.text_primary),
                                    )
                                    .child(status_dot_label(
                                        Some(auth_dot),
                                        auth_desc,
                                        t.text_secondary,
                                        t,
                                    )),
                            )
                            .child(actions),
                    );
                    if !wizard_owns_auth && let Some(flow) = active_flow {
                        section = section
                            .child(hairline(t.hairline).w_full())
                            .child(build_active_auth_flow_strip(provider, flow, t));
                    }
                }
                ClaudeAuthMode::ApiKeyGateway => {
                    let has_key = existing_secrets.iter().any(|k| {
                        k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                            || k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                    });
                    let iid_save = iid.clone();
                    section = section
                        .child(
                            col()
                                .w_full()
                                .px(16.0)
                                .py(11.0)
                                .gap(8.0)
                                .child(text("快捷预设").font(t.ty_ui_medium).color(t.text_primary))
                                .child(build_claude_preset_pills(
                                    "agent-detail-claude-preset",
                                    &draft.claude_gateway_preset,
                                    t,
                                    cursor,
                                    |s, id| s.apply_detail_claude_gateway_preset(id),
                                )),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "Base URL（ANTHROPIC_BASE_URL）",
                            "第三方兼容端点地址，留空使用 Anthropic 官方接口",
                            settings_field_input(
                                Some(260.0),
                                8.0,
                                &draft.auth_base_url_edit,
                                "Base URL",
                                "留空使用官方地址",
                                t,
                                |s| &mut s.settings.agent_detail.auth_base_url_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "API Key",
                            "加密存储为 ANTHROPIC_AUTH_TOKEN / ANTHROPIC_API_KEY",
                            settings_secure_field_input(
                                Some(260.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "API Key",
                                if has_key {
                                    "已加密保存，留空保持不变"
                                } else {
                                    "粘贴 API Key…"
                                },
                                t,
                                |s| &mut s.settings.agent_detail.auth_api_key_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(row().w_full().px(16.0).py(12.0).justify_end().child(
                            pill_primary_btn("agent-auth-save-btn", "保存", t, move |s| {
                                s.save_agent_claude_gateway_config(&iid_save)
                            }),
                        ));
                }
            }
        }
        MultiInstanceProvider::Codex => {
            if !agent.managed_codex() {
                let iid_mode = iid.clone();
                let mode_bar = build_inline_choice_pill(
                    "agent-auth-mode-codex",
                    &[
                        ("ChatGPT 登录", CodexAuthMode::ChatGpt),
                        ("API Key / 网关", CodexAuthMode::ApiKeyGateway),
                    ],
                    draft.codex_auth_mode,
                    t,
                    move |s, mode| s.select_detail_codex_auth_mode(&iid_mode, mode),
                );
                section = section
                    .child(settings_flat_row(
                        "认证方式",
                        "选择此 Codex 实例使用 ChatGPT 登录或独立 API Key",
                        mode_bar,
                        t,
                    ))
                    .child(hairline(t.hairline).w_full());
            }
            match draft.codex_auth_mode {
                CodexAuthMode::ChatGpt => {
                    let is_authed = matches!(agent.auth_state, Some(AgentAuthState::Authenticated));
                    let mut actions = row().gap(8.0).center_y();
                    if busy {
                        actions =
                            actions.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
                    } else if flow_in_progress {
                        actions = actions
                            .child(text("登录进行中").font(t.ty_caption).color(t.text_muted));
                    } else if is_authed {
                        let iid_start = iid.clone();
                        actions = actions.child(pill_secondary_btn(
                            "agent-auth-start-btn",
                            sign_in_again,
                            None,
                            false,
                            t,
                            move |s| s.start_agent_auth(&iid_start),
                        ));
                        if agent.can_sign_out
                            || !agent.config_dir.trim().is_empty()
                            || agent.shadow_home.is_some()
                        {
                            let iid_logout = iid.clone();
                            actions = actions.child(quiet_text_btn(
                                "agent-auth-logout-btn",
                                "退出登录",
                                t.danger,
                                t,
                                move |s| s.logout_agent_auth(&iid_logout),
                            ));
                        }
                    } else {
                        let iid_start = iid.clone();
                        actions = actions.child(pill_primary_btn(
                            "agent-auth-start-btn",
                            sign_in_label,
                            t,
                            move |s| s.start_agent_auth(&iid_start),
                        ));
                    }
                    section = section.child(
                        row()
                            .key("agent-auth-status-row")
                            .w_full()
                            .min_h(54.0)
                            .px(16.0)
                            .py(11.0)
                            .gap(16.0)
                            .center_y()
                            .child(
                                col()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                                    .gap(3.0)
                                    .child(
                                        text("登录状态").font(t.ty_ui_medium).color(t.text_primary),
                                    )
                                    .child(status_dot_label(
                                        Some(auth_dot),
                                        auth_desc,
                                        t.text_secondary,
                                        t,
                                    )),
                            )
                            .child(actions),
                    );
                    if !wizard_owns_auth && let Some(flow) = active_flow {
                        section = section
                            .child(hairline(t.hairline).w_full())
                            .child(build_active_auth_flow_strip(provider, flow, t));
                    }
                }
                CodexAuthMode::ApiKeyGateway => {
                    let has_key = existing_secrets
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case("OPENAI_API_KEY"));
                    let iid_save = iid.clone();
                    section = section
                        .child(settings_flat_row(
                            "Base URL（OPENAI_BASE_URL）",
                            "可选：兼容 OpenAI 协议的网关地址",
                            settings_field_input(
                                Some(260.0),
                                8.0,
                                &draft.auth_base_url_edit,
                                "Base URL",
                                "留空使用 OpenAI 官方地址",
                                t,
                                |s| &mut s.settings.agent_detail.auth_base_url_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "API Key（OPENAI_API_KEY）",
                            "加密存储为此实例的 OPENAI_API_KEY",
                            settings_secure_field_input(
                                Some(260.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "OPENAI_API_KEY",
                                if has_key {
                                    "已加密保存，留空保持不变"
                                } else {
                                    "粘贴 OPENAI_API_KEY…"
                                },
                                t,
                                |s| &mut s.settings.agent_detail.auth_api_key_edit,
                            ),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(row().w_full().px(16.0).py(12.0).justify_end().child(
                            pill_primary_btn("agent-auth-save-btn", "保存", t, move |s| {
                                s.save_agent_codex_gateway_config(&iid_save)
                            }),
                        ));
                }
            }
        }
        MultiInstanceProvider::GrokBuild => {
            let target = iid.clone();
            let actions = if busy || flow_in_progress {
                text("登录进行中…")
                    .font(t.ty_caption)
                    .color(t.text_secondary)
            } else if agent.can_sign_out {
                quiet_text_btn(
                    "agent-auth-logout-btn",
                    "退出登录",
                    t.danger,
                    t,
                    move |s| s.logout_agent_auth(&target),
                )
            } else if agent.can_sign_in && agent.installed {
                pill_primary_btn("agent-auth-start-btn", "登录 Grok Build", t, move |s| {
                    s.start_agent_auth(&target)
                })
            } else {
                el()
            };
            section = section.child(settings_flat_row("账号", auth_desc, actions, t));
            if !wizard_owns_auth && let Some(flow) = active_flow {
                section = section
                    .child(hairline(t.hairline).w_full())
                    .child(build_active_auth_flow_strip(provider, flow, t));
            }
        }
        _ => return None,
    }

    if let Some(err) = &draft.auth_error {
        section = section.child(hairline(t.hairline).w_full()).child(
            row()
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    Some(settings_group_section("认证与登录", None, section, t).key("settings-agent-auth-section"))
}

fn build_active_auth_flow_strip(
    provider: MultiInstanceProvider,
    flow: &AgentAuthFlowUiState,
    t: &PigcodeTheme,
) -> El {
    let mut strip = col()
        .key("agent-auth-flow-panel")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(10.0);

    match flow.phase {
        AgentAuthPhase::Starting => {
            let label = match provider {
                MultiInstanceProvider::Antigravity => "正在启动 Antigravity 隔离登录…",
                MultiInstanceProvider::Codex => "正在启动 Codex 登录会话…",
                _ => "正在启动隔离登录会话…",
            };
            strip = strip.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(12.0)
                    .child(el().grow(1.0).child(status_dot_label(
                        Some(t.warning),
                        flow.message.as_deref().unwrap_or(label),
                        t.text_secondary,
                        t,
                    )))
                    .child(quiet_text_btn(
                        "agent-auth-cancel-btn",
                        "取消",
                        t.text_secondary,
                        t,
                        |s| s.cancel_agent_auth(),
                    )),
            );
        }
        AgentAuthPhase::AwaitingCode => {
            let mut action_row = row().w_full().gap(8.0).center_y().flex_wrap();
            if let Some(url) = flow.auth_url.clone() {
                let open_url = url.clone();
                let copy_url = url;
                action_row = action_row
                    .child(pill_primary_btn(
                        "agent-auth-open-url-btn",
                        "打开 Google 登录页",
                        t,
                        move |s| {
                            if let Err(err) = open_external_https_url(&open_url) {
                                s.show_toast(err);
                            }
                        },
                    ))
                    .child(instant_interactive(
                        row()
                            .key("agent-auth-copy-url-btn")
                            .role("button")
                            .cursor(t.interactive_cursor())
                            .h(30.0)
                            .px(12.0)
                            .gap(6.0)
                            .center_y()
                            .radius(15.0)
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.copy(&copy_url);
                                s.show_toast("已复制登录链接");
                            })
                            .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                            .child(text("复制链接").font(t.ty_caption).color(t.text_primary)),
                    ));
            }
            action_row = action_row.child(el().grow(1.0)).child(quiet_text_btn(
                "agent-auth-cancel-btn",
                "取消",
                t.text_secondary,
                t,
                |s| s.cancel_agent_auth(),
            ));

            let code_input = el()
                .h(34.0)
                .px(10.0)
                .radius(8.0)
                .center_y()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&flow.code_input)
                        .plain()
                        .label("粘贴授权码或回调链接")
                        .placeholder("粘贴浏览器页面显示的授权码或完整回调链接…")
                        .text_style(t.ty_caption)
                        .height(28.0)
                        .width(None)
                        .on_edit(
                            |s: &mut DesktopState| match s.settings.agent_auth_flow.as_mut() {
                                Some(f) => &mut f.code_input,
                                None => &mut s.settings.agent_auth_scratch_edit,
                            },
                        )
                        .on_key(|s: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx| {
                            if ev.key == Key::Enter && !ev.mods.shift {
                                s.submit_agent_auth_code();
                                return true;
                            }
                            false
                        })
                        .build(&t.kit)
                        .key("agent-auth-code-input"),
                );

            strip = strip.child(action_row).child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(code_input)
                    .child(pill_primary_btn(
                        "agent-auth-submit-code-btn",
                        if flow.submitting {
                            "提交中…"
                        } else {
                            "提交完成登录"
                        },
                        t,
                        |s| s.submit_agent_auth_code(),
                    )),
            );
            if let Some(err) = &flow.error {
                strip = strip.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                        .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
                );
            }
        }
        AgentAuthPhase::AwaitingBrowser => {
            let msg = flow
                .message
                .clone()
                .unwrap_or_else(|| "请在浏览器完成授权，完成后会自动同步状态".into());
            let mut action_row = row().w_full().gap(8.0).center_y().flex_wrap();
            if let Some(url) = flow.auth_url.clone() {
                let open_url = url.clone();
                let copy_url = url;
                action_row = action_row
                    .child(pill_primary_btn(
                        "agent-auth-open-url-btn",
                        "打开登录页",
                        t,
                        move |s| {
                            if let Err(err) = open_external_https_url(&open_url) {
                                s.show_toast(err);
                            }
                        },
                    ))
                    .child(instant_interactive(
                        row()
                            .key("agent-auth-copy-url-btn")
                            .role("button")
                            .cursor(t.interactive_cursor())
                            .h(30.0)
                            .px(12.0)
                            .gap(6.0)
                            .center_y()
                            .radius(15.0)
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.copy(&copy_url);
                                s.show_toast("已复制登录链接");
                            })
                            .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                            .child(text("复制链接").font(t.ty_caption).color(t.text_primary)),
                    ));
            }
            if let Some(code) = flow.user_code.clone() {
                let copy_code = code.clone();
                action_row = action_row
                    .child(
                        el().key("agent-auth-user-code")
                            .px(10.0)
                            .py(5.0)
                            .radius(6.0)
                            .fill(t.field_bg)
                            .child(text(code).font(t.ty_mono).color(t.text_primary)),
                    )
                    .child(instant_interactive(
                        row()
                            .key("agent-auth-copy-code-btn")
                            .role("button")
                            .cursor(t.interactive_cursor())
                            .h(30.0)
                            .px(12.0)
                            .gap(6.0)
                            .center_y()
                            .radius(15.0)
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.copy(&copy_code);
                                s.show_toast("已复制设备码");
                            })
                            .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                            .child(text("复制设备码").font(t.ty_caption).color(t.text_primary)),
                    ));
            }
            action_row = action_row.child(el().grow(1.0)).child(quiet_text_btn(
                "agent-auth-cancel-btn",
                "取消",
                t.text_secondary,
                t,
                |s| s.cancel_agent_auth(),
            ));

            strip = strip
                .child(status_dot_label(Some(t.warning), msg, t.text_secondary, t))
                .child(action_row);
        }
        AgentAuthPhase::Verifying => {
            strip = strip.child(status_dot_label(
                Some(t.warning),
                "正在验证授权并刷新模型列表…",
                t.text_secondary,
                t,
            ));
        }
        AgentAuthPhase::Succeeded => {
            let msg = match provider {
                MultiInstanceProvider::Antigravity => "已完成 Google 登录，模型列表已刷新",
                _ => "已完成登录，模型列表已刷新",
            };
            strip = strip.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(12.0)
                    .child(el().grow(1.0).child(status_dot_label(
                        Some(t.success),
                        msg,
                        t.success,
                        t,
                    )))
                    .child(quiet_text_btn(
                        "agent-auth-dismiss-btn",
                        "关闭",
                        t.text_secondary,
                        t,
                        |s| s.dismiss_agent_auth_flow(),
                    )),
            );
        }
        AgentAuthPhase::Failed | AgentAuthPhase::Cancelled => {
            let is_failed = flow.phase == AgentAuthPhase::Failed;
            let dot = if is_failed { t.danger } else { t.text_muted };
            let msg = flow
                .error
                .clone()
                .or_else(|| flow.message.clone())
                .unwrap_or_else(|| {
                    if is_failed {
                        "登录失败，请重试".into()
                    } else {
                        "已取消登录".into()
                    }
                });
            let retry_id = flow.instance_id.clone();
            strip = strip.child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.0)
                    .child(el().grow(1.0).shrink().min_w(0.0).child(status_dot_label(
                        Some(dot),
                        msg,
                        if is_failed {
                            t.danger
                        } else {
                            t.text_secondary
                        },
                        t,
                    )))
                    .child(pill_secondary_btn(
                        "agent-auth-retry-btn",
                        "重试",
                        None,
                        false,
                        t,
                        move |s| s.start_agent_auth(&retry_id),
                    ))
                    .child(quiet_text_btn(
                        "agent-auth-dismiss-btn",
                        "关闭",
                        t.text_secondary,
                        t,
                        |s| s.dismiss_agent_auth_flow(),
                    )),
            );
        }
    }

    strip
}

fn build_claude_preset_pills(
    key_prefix: &'static str,
    selected_id: &str,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
    on_pick: fn(&mut DesktopState, &'static str),
) -> El {
    let mut bar = row().key(format!("{key_prefix}-bar")).gap(6.0).flex_wrap();
    for &(id, label, _, _) in CLAUDE_GATEWAY_PRESETS {
        let active = selected_id.eq_ignore_ascii_case(id);
        let mut pill = el()
            .key(format!("{key_prefix}-{id}"))
            .role("button")
            .label(format!("选择 {label} 预设"))
            .cursor(cursor)
            .h(26.0)
            .px(10.0)
            .center()
            .radius(13.0)
            .fill(if active {
                t.selected
            } else {
                t.settings_control_bg
            })
            .border(0.5, if active { t.control_border } else { t.hairline })
            .on_press(move |s: &mut DesktopState| on_pick(s, id))
            .child(text(label).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_secondary
            }));
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        bar = bar.child(instant_interactive(pill));
    }
    bar
}

fn build_agent_identity_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> El {
    let mut dots = row().gap(8.0).center_y();
    for &(hex, label) in AGENT_ACCENT_PALETTE {
        let selected = agent
            .accent_color
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(hex));
        let fill_color = parse_hex_rgb(hex)
            .map(|(r, g, b)| hex_rgb(r, g, b))
            .unwrap_or(t.primary_bg);
        let iid = agent.id.clone();
        let hex_owned = hex.to_owned();
        let mut ring = el()
            .key(format!("agent-accent-dot-{hex}"))
            .role("button")
            .label(format!("设为{label}色标识"))
            .cursor(cursor)
            .size(22.0, 22.0)
            .radius(11.0)
            .center()
            .border(
                if selected { 1.5 } else { 0.0 },
                if selected {
                    t.text_primary
                } else {
                    Color::TRANSPARENT
                },
            )
            .on_press(move |s: &mut DesktopState| {
                s.set_agent_accent_color(&iid, Some(hex_owned.clone()));
            })
            .child(el().size(14.0, 14.0).radius(7.0).fill(fill_color));
        if !selected {
            ring = ring.hover(t.hover);
        }
        dots = dots.child(instant_interactive(ring));
    }
    if agent.accent_color.is_some() {
        let iid_clear = agent.id.clone();
        dots = dots.child(quiet_text_btn(
            "agent-accent-clear",
            "清除",
            t.text_muted,
            t,
            move |s| s.set_agent_accent_color(&iid_clear, None),
        ));
    }

    let body = col()
        .w_full()
        .child(settings_flat_row(
            "显示名称",
            "显示在侧栏和模型选择器",
            settings_field_input(
                Some(170.0),
                8.0,
                &state.settings.agent_detail.display_name_edit,
                "实例显示名称",
                agent.name.clone(),
                t,
                |s| &mut s.settings.agent_detail.display_name_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "标识色",
            "区分同一 Agent 的多个实例",
            dots,
            t,
        ));

    let copied = agent.id.clone();
    let id_label = instant_interactive(
        row()
            .key("agent-copy-instance-id")
            .role("button")
            .label(format!("复制实例 ID {}", agent.id))
            .cursor(cursor)
            .center_y()
            .gap(7.)
            .h(28.)
            .px(10.)
            .radius(14.)
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.copy(&copied);
                s.show_toast("已复制实例 ID");
            })
            .child(
                text(agent.id.clone())
                    .max_w(228.)
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .truncate()
                    .help_when_truncated(agent.id.clone()),
            )
            .child(icon(&icons::COPY, 12.).color(t.text_muted)),
    );
    let body = body
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "实例 ID",
            "创建后固定，可复制",
            id_label,
            t,
        ));
    let body = add::project_availability(state, agent, body, t);
    settings_group_section("名称与使用范围", None, body, t).key("settings-agent-identity-section")
}

fn build_agent_version_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
    layer: &mut Vec<El>,
) -> El {
    let vi = agent.version_info.as_ref();
    let self_managed = agent.driver_kind.as_deref() == Some("cursor")
        || (agent.literal_argv() && agent.origin != Some(AgentInstanceOrigin::Registry));
    let checking = state.settings.agent_version_checking
        || state
            .settings
            .agent_version_checking_ids
            .contains(&agent.id);
    let updating = state.is_agent_version_updating(agent);

    let status = vi.map_or(AgentVersionStatus::Unknown, |v| v.status);
    let can_update = vi.is_some_and(|v| v.can_update);
    let supports_pinning = agent.installed && vi.is_some_and(|v| v.supports_version_pinning);
    let update_command = vi
        .and_then(|v| v.update_command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let cur_raw = vi
        .and_then(|v| v.current_version.as_deref())
        .or(agent.version.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let latest_raw = vi
        .and_then(|v| v.latest_version.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cur_ver = cur_raw.and_then(format_display_version);
    let latest_ver = latest_raw.and_then(format_display_version);

    let install_label = vi
        .and_then(|v| v.install_method_label.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pkg_name = vi
        .and_then(|v| v.package_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let source_part = match (install_label, pkg_name) {
        (Some(label), Some(pkg)) => Some(format!("{label}（{pkg}）")),
        (Some(label), None) => Some(label.to_owned()),
        (None, Some(pkg)) => Some(pkg.to_owned()),
        (None, None) => None,
    };

    let version_desc = if self_managed {
        let description = if agent.driver_kind.as_deref() == Some("cursor") {
            "请在主机上更新 Cursor SDK"
        } else {
            "请在主机上更新本地 ACP 程序"
        };
        cur_ver.as_ref().map_or_else(
            || description.to_owned(),
            |v| format!("{v} · {description}"),
        )
    } else if !agent.installed {
        "尚未检测到本机可执行文件，请先完成安装后检查版本".to_owned()
    } else {
        match status {
            AgentVersionStatus::UpdateAvailable => {
                let mut parts: Vec<String> = Vec::new();
                match (&cur_ver, &latest_ver) {
                    (Some(cur), Some(lat)) => parts.push(format!("{cur} → 最新 {lat}")),
                    (None, Some(lat)) => parts.push(format!("最新 {lat}")),
                    (Some(cur), None) => parts.push(format!("{cur}（可更新）")),
                    (None, None) => parts.push("有可用更新".to_owned()),
                }
                if let Some(src) = &source_part {
                    parts.push(src.clone());
                }
                parts.join(" · ")
            }
            AgentVersionStatus::Current => {
                let mut parts: Vec<String> = Vec::new();
                if let Some(cur) = &cur_ver {
                    parts.push(cur.clone());
                }
                if let Some(src) = &source_part {
                    parts.push(src.clone());
                }
                if parts.is_empty() {
                    parts.push("未提供版本号".to_owned());
                }
                parts.join(" · ")
            }
            AgentVersionStatus::Unknown => {
                let mut parts: Vec<String> = Vec::new();
                if let Some(cur) = &cur_ver {
                    parts.push(cur.clone());
                }
                if let Some(src) = &source_part {
                    parts.push(src.clone());
                }
                let tail = vi
                    .and_then(|v| v.message.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("点击右侧检查远程版本");
                parts.push(tail.to_owned());
                parts.join(" · ")
            }
        }
    };

    let iid_hdr_check = agent.id.clone();
    let header_action = if agent.installed && !self_managed {
        Some(quiet_text_btn(
            "agent-version-check-btn",
            if checking {
                "检查中…"
            } else {
                "检查更新"
            },
            t.text_secondary,
            t,
            move |s| s.check_agent_versions(Some(&iid_hdr_check), true),
        ))
    } else {
        None
    };

    let row1_control = if self_managed {
        text("自行管理").font(t.ty_caption).color(t.text_muted)
    } else if !agent.installed {
        text("未安装").font(t.ty_caption).color(t.text_muted)
    } else if updating {
        text("更新中…").font(t.ty_caption).color(t.text_muted)
    } else if status == AgentVersionStatus::UpdateAvailable && can_update {
        let iid_upd = agent.id.clone();
        let label = latest_ver
            .as_deref()
            .map(|v| format!("更新到 {v}"))
            .unwrap_or_else(|| "立即更新".to_owned());
        pill_primary_btn("agent-version-update-btn", label, t, move |s| {
            s.update_agent_version(&iid_upd, None);
        })
    } else if status == AgentVersionStatus::UpdateAvailable
        && !can_update
        && let Some(cmd) = update_command
    {
        let copy_cmd = cmd.to_owned();
        instant_interactive(
            row()
                .key("agent-version-copy-cmd-btn")
                .role("button")
                .cursor(cursor)
                .h(30.0)
                .px(12.0)
                .gap(6.0)
                .center_y()
                .radius(15.0)
                .fill(t.settings_control_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&copy_cmd);
                    s.show_toast("已复制更新命令");
                })
                .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                .child(
                    text("复制更新命令")
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
        )
    } else if status == AgentVersionStatus::Current {
        text("已是最新").font(t.ty_caption).color(t.text_muted)
    } else {
        let iid_chk = agent.id.clone();
        pill_secondary_btn(
            "agent-version-check-row-btn",
            if checking {
                "检查中…"
            } else {
                "检查更新"
            },
            None,
            false,
            t,
            move |s| s.check_agent_versions(Some(&iid_chk), true),
        )
    };

    let mut group =
        col()
            .w_full()
            .child(settings_flat_row("当前版本", version_desc, row1_control, t));

    if supports_pinning {
        let available_versions: &[String] =
            vi.map(|v| v.available_versions.as_slice()).unwrap_or(&[]);
        let typed_raw = state.settings.agent_version_target_input.text.trim();
        let typed_clean = typed_raw.trim_start_matches(['v', 'V']);
        let trigger_label = if !typed_clean.is_empty() {
            format_display_version(typed_clean).unwrap_or_else(|| typed_raw.to_owned())
        } else {
            "选择版本".to_owned()
        };

        let mut controls = row().gap(8.0).center_y().flex_wrap().justify_end();
        if !available_versions.is_empty() {
            let picker_open =
                state.settings.agent_version_picker_open && !state.settings.add_agent_wizard.open;
            let mut trigger = row()
                .key("agent-version-picker-trigger")
                .role("button")
                .label("选择历史版本")
                .cursor(cursor)
                .h(32.0)
                .px(11.0)
                .gap(6.0)
                .center_y()
                .radius(16.0)
                .fill(if picker_open {
                    t.selected
                } else {
                    t.settings_control_bg
                })
                .border(0.5, t.control_border)
                .on_press(|s: &mut DesktopState| {
                    s.settings.agent_version_picker_open = !s.settings.agent_version_picker_open;
                })
                .max_w(152.0)
                .child(
                    text(trigger_label.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .shrink()
                        .help(trigger_label),
                )
                .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
            if picker_open {
                // Reflow between single and dual columns can move the anchor below the fold.
                trigger = trigger.on_layout_tx(|_: &mut DesktopState, _, tx| {
                    tx.scroll_center_unless_visible_in_instant(
                        "settings-agents-detail-scroll",
                        "agent-version-picker-trigger",
                    );
                });
            } else {
                trigger = trigger.hover(t.hover).press(t.selected);
            }
            controls = controls.child(instant_interactive(trigger));

            if picker_open {
                let mut menu_col = col()
                    .key("agent-version-picker-popover")
                    .w(212.0)
                    .max_h(260.0)
                    .px(4.0)
                    .py(4.0)
                    .gap(2.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    });
                let cur_norm = cur_raw.map(|s| s.trim_start_matches(['v', 'V']));
                let latest_norm = latest_raw.map(|s| s.trim_start_matches(['v', 'V']));
                for ver in available_versions {
                    let ver_norm = ver.trim().trim_start_matches(['v', 'V']);
                    let formatted = format_display_version(ver_norm).unwrap_or_else(|| ver.clone());
                    let is_latest = latest_norm == Some(ver_norm);
                    let is_current = cur_norm == Some(ver_norm);
                    let is_picked = !typed_clean.is_empty() && typed_clean == ver_norm;
                    let selected = is_picked || (typed_clean.is_empty() && is_current);
                    let item_label = if is_latest {
                        format!("{formatted}（最新）")
                    } else {
                        formatted
                    };
                    let ver_pick = ver_norm.to_owned();
                    let mut item = row()
                        .key(format!("agent-version-opt-{ver_norm}"))
                        .role("button")
                        .cursor(cursor)
                        .w_full()
                        .h(30.0)
                        .px(9.0)
                        .gap(6.0)
                        .center_y()
                        .radius(7.0)
                        .fill(if selected {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.pick_agent_version_target(&ver_pick)
                        })
                        .child(
                            text(item_label)
                                .font(t.ty_ui)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0),
                        );
                    if is_current {
                        item = item.child(text("当前").font(t.ty_small).color(t.text_muted));
                    }
                    if selected {
                        item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
                    }
                    if !selected {
                        item = item.hover(t.hover).press(t.selected);
                    }
                    menu_col = menu_col.child(instant_interactive(item));
                }
                layer.push(scrim(
                    "agent-version-picker-scrim",
                    |s: &mut DesktopState| {
                        s.settings.agent_version_picker_open = false;
                    },
                ));
                let surface = popover::raised(&t.kit, menu_col, 10.0)
                    .fill(t.elevated_bg.alpha(1.0))
                    .on_press(|_: &mut DesktopState| {});
                layer.push(popover::anchored(
                    &t.kit,
                    surface,
                    "agent-version-picker-trigger",
                    Placement::BottomEnd,
                    6.0,
                ));
            }
        }

        let iid_sub = agent.id.clone();
        let iid_btn = agent.id.clone();
        let target_input = el()
            .w(116.0)
            .h(32.0)
            .px(10.0)
            .radius(8.0)
            .center_y()
            .fill(t.settings_input_bg)
            .border(0.5, t.control_border)
            .child(
                TextInput::new(&state.settings.agent_version_target_input)
                    .plain()
                    .label("目标版本号")
                    .placeholder("输入版本号")
                    .text_style(t.ty_caption)
                    .height(26.0)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.settings.agent_version_target_input)
                    .on_submit(move |s: &mut DesktopState, _tx: &mut Tx| {
                        s.submit_agent_version_target(&iid_sub)
                    })
                    .build(&t.kit)
                    .key("agent-version-target-input"),
            );
        let switch_btn = pill_secondary_btn(
            "agent-version-switch-btn",
            if updating { "切换中…" } else { "切换" },
            None,
            false,
            t,
            move |s| s.submit_agent_version_target(&iid_btn),
        );
        controls = controls.child(target_input).child(switch_btn);

        group = group
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "切换指定版本",
                "使用同一程序的其他实例也会一起切换",
                controls,
                t,
            ));
    }

    if agent.installed
        && !can_update
        && let Some(cmd) = update_command
    {
        let copy_cmd = cmd.to_owned();
        group = group.child(hairline(t.hairline).w_full()).child(
            row()
                .key("agent-version-manual-cmd-row")
                .w_full()
                .min_h(52.0)
                .px(16.0)
                .py(10.0)
                .gap(14.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("手动更新命令")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(
                            text(cmd.to_owned())
                                .font(t.ty_mono)
                                .color(t.text_secondary)
                                .selectable(true)
                                .wrap(),
                        ),
                )
                .child(instant_interactive(
                    row()
                        .key("agent-version-manual-copy-btn")
                        .role("button")
                        .cursor(cursor)
                        .h(28.0)
                        .px(11.0)
                        .gap(5.0)
                        .center_y()
                        .radius(14.0)
                        .fill(t.settings_control_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            tx.copy(&copy_cmd);
                            s.show_toast("已复制更新命令");
                        })
                        .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                        .child(text("复制").font(t.ty_caption).color(t.text_primary)),
                )),
        );
    }

    if let Some((is_err, msg)) = state.settings.agent_version_notices.get(&agent.id) {
        let iid_dismiss = agent.id.clone();
        let dot_color = if *is_err { t.danger } else { t.success };
        let text_color = if *is_err { t.danger } else { t.text_secondary };
        group = group.child(hairline(t.hairline).w_full()).child(
            row()
                .key("agent-version-notice-strip")
                .w_full()
                .px(16.0)
                .py(9.0)
                .gap(12.0)
                .center_y()
                .child(el().grow(1.0).shrink().min_w(0.0).child(status_dot_label(
                    Some(dot_color),
                    msg.clone(),
                    text_color,
                    t,
                )))
                .child(quiet_text_btn(
                    "agent-version-notice-dismiss",
                    "关闭",
                    t.text_muted,
                    t,
                    move |s| s.dismiss_agent_version_notice(&iid_dismiss),
                )),
        );
    }

    settings_group_section("版本与更新", header_action, group, t)
        .key(format!("settings-agent-version-{}", agent.id))
}

/// Formats remaining quota percentage cleanly (`4%` or `4.5%`).
pub(crate) fn format_remaining_percent(used_percent: f64) -> String {
    let rem = (100.0 - used_percent.clamp(0.0, 100.0)).clamp(0.0, 100.0);
    if (rem - rem.round()).abs() < 0.05 {
        format!("{:.0}%", rem.round())
    } else {
        format!("{rem:.1}%")
    }
}

/// Formats a future UTC epoch-ms reset timestamp into concise Chinese countdown text.
pub(crate) fn format_reset_countdown(resets_at_ms: i64, now_ms: i64) -> Option<String> {
    if resets_at_ms <= now_ms {
        return None;
    }
    let total_mins = ((resets_at_ms - now_ms) / 60_000).max(1);
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;
    let label = if days > 0 && hours > 0 {
        format!("{days} 天 {hours} 小时后重置")
    } else if days > 0 {
        format!("{days} 天后重置")
    } else if hours > 0 && mins > 0 {
        format!("{hours} 小时 {mins} 分钟后重置")
    } else if hours > 0 {
        format!("{hours} 小时后重置")
    } else {
        format!("{mins} 分钟后重置")
    };
    Some(label)
}

/// Formats token counts compactly (`12.4K` / `1.85M`).
pub(crate) fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Formats estimated USD cost cleanly (`$1.42`, `<$0.01`).
pub(crate) fn format_cost_usd(cost: f64) -> String {
    if cost > 0.0 && cost < 0.01 {
        "<$0.01".to_owned()
    } else {
        format!("${cost:.2}")
    }
}

fn build_agent_models_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> El {
    let fav_gold = if t.dark {
        hex_rgb(0xE8, 0xB3, 0x39)
    } else {
        hex_rgb(0xC9, 0x8A, 0x18)
    };

    let current_default_label = agent
        .default_model_id
        .as_deref()
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
        .map(|mid| {
            agent
                .models
                .iter()
                .find(|m| m.id == mid)
                .map_or_else(|| mid.to_owned(), |m| m.display_name.clone())
        })
        .unwrap_or_else(|| "跟随 CLI 默认".to_owned());

    let mut group = col().w_full();

    if agent.models.is_empty() {
        let probing = state.settings.agent_probing_ids.contains(&agent.id);
        let iid_probe = agent.id.clone();
        let probe_btn = if matches!(
            agent.auth_state,
            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
        ) {
            el()
        } else if probing {
            text("探测中…").font(t.ty_caption).color(t.text_muted)
        } else {
            pill_secondary_btn(
                "agent-models-probe-empty",
                "探测并获取模型",
                Some(&icons::REFRESH),
                false,
                t,
                move |s| s.probe_agent_instance(&iid_probe),
            )
        };
        group = group.child(
            row()
                .key("agent-models-empty-row")
                .w_full()
                .px(16.0)
                .py(14.0)
                .gap(12.0)
                .center_y()
                .child(
                    text(
                        if matches!(
                            agent.auth_state,
                            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
                        ) {
                            "请先登录，再重新扫描可用模型。"
                        } else {
                            "尚未获取模型。可主动探测或添加自定义模型 ID。"
                        },
                    )
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
                )
                .child(probe_btn),
        );
    } else {
        let show_filter = agent.models.len() > 8;
        let query = if show_filter {
            state
                .settings
                .agent_detail
                .model_filter_edit
                .text
                .trim()
                .to_ascii_lowercase()
        } else {
            String::new()
        };
        let filtered: Vec<&crate::state::AgentModelItem> = agent
            .models
            .iter()
            .filter(|m| {
                query.is_empty()
                    || m.display_name.to_ascii_lowercase().contains(&query)
                    || m.id.to_ascii_lowercase().contains(&query)
            })
            .collect();

        if show_filter {
            let count_hint = if query.is_empty() {
                format!("共 {} 个模型", agent.models.len())
            } else {
                format!("匹配 {} / {} 个", filtered.len(), agent.models.len())
            };
            let filter_input = el()
                .h(32.0)
                .px(10.0)
                .radius(16.0)
                .center_y()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&state.settings.agent_detail.model_filter_edit)
                        .plain()
                        .label("筛选模型")
                        .placeholder("筛选模型名称或 ID…")
                        .leading_icon(&icons::SEARCH)
                        .text_style(t.ty_caption)
                        .height(26.0)
                        .width(None)
                        .on_edit(|s: &mut DesktopState| {
                            &mut s.settings.agent_detail.model_filter_edit
                        })
                        .build(&t.kit)
                        .key("agent-models-filter-input"),
                );
            let mut filter_bar = row()
                .key("agent-models-filter-bar")
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(8.0)
                .center_y()
                .child(filter_input)
                .child(text(count_hint).font(t.ty_small).color(t.text_muted));
            if !query.is_empty() {
                filter_bar = filter_bar.child(quiet_text_btn(
                    "agent-models-filter-clear",
                    "清除",
                    t.text_secondary,
                    t,
                    |s| s.settings.agent_detail.model_filter_edit.replace_text(""),
                ));
            }
            group = group.child(filter_bar).child(hairline(t.hairline).w_full());
        }

        if filtered.is_empty() {
            group = group.child(
                el().key("agent-models-filter-empty")
                    .w_full()
                    .px(16.0)
                    .py(14.0)
                    .child(
                        text("没有找到匹配的模型，请调整关键词或点击清除")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            );
        }

        let mut previous = None;
        for (idx, m) in filtered.into_iter().enumerate() {
            if idx > 0 {
                group = group.child(hairline(t.hairline).w_full());
            }
            if agent.driver_kind.as_deref() == Some("fx")
                && let Some(group_label) = crate::ui::model_picker::fx_backend_label(&m.id)
                && previous != Some(group_label)
            {
                previous = Some(group_label);
                group = group.child(
                    row()
                        .w_full()
                        .px(16.)
                        .pt(11.)
                        .pb(3.)
                        .child(text(group_label).font(t.ty_caption).color(t.text_secondary)),
                );
            }
            let is_hidden = !m.enabled;
            let favorite_host = state.settings_target_host_id();
            let is_fav = state.host_favorite_model(&favorite_host.0, &agent.id, &m.id);
            let iid_default = agent.id.clone();
            let mid_default = m.id.clone();
            let iid_fav = agent.id.clone();
            let mid_fav = m.id.clone();
            let iid_hide = agent.id.clone();
            let mid_hide = m.id.clone();

            let mut title_row = row().gap(6.0).center_y().flex_wrap().child(
                text(m.display_name.clone())
                    .font(t.ty_ui)
                    .color(if is_hidden {
                        t.text_muted
                    } else {
                        t.text_primary
                    }),
            );
            if m.is_default {
                title_row = title_row.child(quiet_badge("默认", t.text_primary, t));
            }
            if m.is_custom {
                title_row = title_row.child(quiet_badge("自定义", t.text_secondary, t));
            }
            if is_hidden {
                title_row = title_row.child(quiet_badge("已隐藏", t.text_muted, t));
            }

            let mut meta_parts = Vec::new();
            if m.id != m.display_name {
                meta_parts.push(m.id.clone());
            }
            if let Some(ctx) = m.context_window {
                meta_parts.push(format!(
                    "{} 上下文",
                    crate::ui::model_picker::format_context_window(ctx)
                ));
            }
            if !m.efforts.is_empty() {
                let levels: Vec<&str> = m
                    .efforts
                    .iter()
                    .map(|opt| effort_short_label(&opt.value, &opt.label))
                    .collect();
                meta_parts.push(format!("思考深度：{}", levels.join(" / ")));
            }

            let star_btn = instant_interactive(
                el().key(format!("agent-model-star-{}", m.id))
                    .role("button")
                    .label(if is_fav {
                        "取消收藏模型"
                    } else {
                        "收藏模型"
                    })
                    .cursor(cursor)
                    .size(26.0, 26.0)
                    .radius(6.0)
                    .center()
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_host_favorite_model(&favorite_host.0, &iid_fav, &mid_fav);
                    })
                    .child(
                        icon(
                            if is_fav {
                                &icons::STAR_FILLED
                            } else {
                                &icons::STAR
                            },
                            13.0,
                        )
                        .color(if is_fav {
                            fav_gold
                        } else {
                            t.text_muted
                        }),
                    ),
            );

            let hide_btn = instant_interactive(
                el().key(format!("agent-model-hide-{}", m.id))
                    .role("button")
                    .label(if is_hidden {
                        "在模型选择器中显示"
                    } else {
                        "在模型选择器中隐藏"
                    })
                    .cursor(cursor)
                    .size(26.0, 26.0)
                    .radius(6.0)
                    .center()
                    .fill(if is_hidden {
                        t.field_bg
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_agent_hidden_model(&iid_hide, &mid_hide);
                    })
                    .child(icon(&icons::EYE, 13.0).color(if is_hidden {
                        t.text_muted.alpha(0.45)
                    } else {
                        t.text_secondary
                    })),
            );

            let mut trailing = row().gap(4.0).center_y().child(star_btn).child(hide_btn);
            if m.is_custom {
                let iid_rm = agent.id.clone();
                let mid_rm = m.id.clone();
                trailing = trailing.child(instant_interactive(
                    el().key(format!("agent-model-remove-{}", m.id))
                        .role("button")
                        .label(format!("移除自定义模型 {}", m.id))
                        .cursor(cursor)
                        .size(26.0, 26.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(move |s: &mut DesktopState| {
                            s.remove_agent_custom_model(&iid_rm, &mid_rm);
                        })
                        .child(icon(&icons::CLOSE, 11.5).color(t.text_muted)),
                ));
            }

            let mut info_col = col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(title_row);
            if !meta_parts.is_empty() {
                info_col = info_col.child(
                    text(meta_parts.join(" · "))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }

            let mut m_row = row()
                .key(format!("agent-model-row-{}", m.id))
                .role("button")
                .label(format!("将 {} 设为默认模型", m.display_name))
                .cursor(cursor)
                .w_full()
                .min_h(46.0)
                .px(16.0)
                .py(7.0)
                .gap(10.0)
                .center_y()
                .on_press(move |s: &mut DesktopState| {
                    s.set_agent_default_model(&iid_default, Some(mid_default.clone()));
                })
                .child(info_col)
                .child(trailing);
            if !m.is_default {
                m_row = m_row.hover(t.hover);
            }
            group = group.child(instant_interactive(m_row));
        }
    }

    let iid_enter = agent.id.clone();
    let iid_add = agent.id.clone();
    let add_input = el()
        .h(32.0)
        .px(10.0)
        .radius(16.0)
        .center_y()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&state.settings.agent_detail.new_model_edit)
                .plain()
                .label("添加自定义模型 ID")
                .placeholder("输入自定义模型 ID（如 glm-5、claude-sonnet-4-6），按回车添加")
                .text_style(t.ty_caption)
                .height(26.0)
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.settings.agent_detail.new_model_edit)
                .on_key(move |s: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx| {
                    if ev.key == Key::Enter && !ev.mods.shift {
                        let id = s
                            .settings
                            .agent_detail
                            .new_model_edit
                            .text
                            .trim()
                            .to_owned();
                        if !id.is_empty() {
                            s.add_agent_custom_model(&iid_enter, id);
                            return true;
                        }
                    }
                    false
                })
                .build(&t.kit)
                .key("agent-add-model-input"),
        );

    let body = group.child(hairline(t.hairline).w_full()).child(
        row()
            .w_full()
            .px(16.0)
            .py(10.0)
            .gap(8.0)
            .center_y()
            .child(add_input)
            .child(pill_secondary_btn(
                "settings-add-model-btn",
                "添加",
                Some(&icons::PLUS),
                false,
                t,
                move |s| {
                    let id = s
                        .settings
                        .agent_detail
                        .new_model_edit
                        .text
                        .trim()
                        .to_owned();
                    if !id.is_empty() {
                        s.add_agent_custom_model(&iid_add, id);
                    }
                },
            )),
    );

    settings_group_section(
        "模型管理",
        Some(
            text(format!("默认：{current_default_label}"))
                .font(t.ty_small)
                .color(t.text_muted),
        ),
        body,
        t,
    )
    .key(format!("settings-agent-models-{}", agent.id))
}

fn build_agent_launch_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    probe: Option<&AcpProbeResult>,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> El {
    if let Some(slot) = DefaultAgentSlot::find(&agent.id).filter(|_| {
        agent.uses_legacy_slot(
            state.settings.agent_setup.legacy
                || (state.live_mode && state.settings.agent_setup.catalog.is_none()),
        )
    }) {
        let mut section = settings_flat_row(
            "CLI 路径",
            agent.resolved_binary_path.as_deref().unwrap_or(slot.cli),
            el(),
            t,
        );
        if let Some(error) = &state.settings.agent_detail.error {
            section = col().w_full().child(section).child(
                text(error.clone())
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap()
                    .px(16.0)
                    .py(8.0),
            );
        }
        return settings_group_section(
            "启动与环境",
            Some(pill_secondary_btn(
                "settings-save-agent-btn",
                "保存名称",
                None,
                false,
                t,
                |s| s.save_agent_launch_config(),
            )),
            section,
            t,
        )
        .key("settings-agent-launch-section");
    }
    if agent.managed_codex() {
        let version = agent.version.as_deref().unwrap_or("登录时准备");
        return settings_group_section(
            "托管 Codex",
            Some(pill_secondary_btn(
                "settings-save-agent-btn",
                "保存名称",
                None,
                false,
                t,
                DesktopState::save_agent_launch_config,
            )),
            settings_flat_row(
                "官方程序",
                "此账号使用独立的登录和会话目录，多个账号共用主机托管的程序。",
                text(version).font(t.ty_caption).color(t.text_secondary),
                t,
            ),
            t,
        )
        .key("settings-agent-launch-section");
    }
    let draft = &state.settings.agent_detail;
    let is_acp = agent.agent_id == "acp";
    let dirty = state.is_agent_detail_dirty();

    let resolved_hint = agent
        .resolved_binary_path
        .as_deref()
        .map(|p| format!("当前解析路径：{p}"));

    let mut env_table = col().w_full().px(16.0).py(11.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("环境变量与密钥（Env / secretEnv）")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(quiet_text_btn(
                "agent-detail-add-env",
                "+ 添加变量",
                t.text_secondary,
                t,
                |s| s.add_agent_detail_env_row(),
            )),
    );

    for (idx, kv) in draft.env_rows.iter().enumerate() {
        env_table = env_table.child(build_env_kv_row(
            "agent-detail-env",
            idx,
            kv,
            t,
            |s, i| &mut s.settings.agent_detail.env_rows[i].key_edit,
            |s, i| &mut s.settings.agent_detail.env_rows[i].value_edit,
            |s, id| s.toggle_agent_detail_env_secret(id),
            |s, id| s.toggle_agent_detail_env_clear_secret(id),
            |s, id| s.remove_agent_detail_env_row(id),
        ));
    }

    let provider = MultiInstanceProvider::from_agent(agent);
    let config_dir_hint = provider.map_or(
        (
            "configDir",
            "可选：独立配置目录，实现多实例配置与登录态隔离",
        ),
        MultiInstanceProvider::config_dir_hint,
    );

    let mut group = col()
        .key(format!("agent-launch-config-{}", agent.id))
        .w_full()
        .child(settings_flat_row(
            if is_acp {
                "启动命令"
            } else {
                "可执行路径"
            },
            if is_acp {
                "ACP 可执行文件名或绝对路径（如 opencode、agy）"
            } else {
                "留空时由主机自动查找可执行文件"
            },
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.command_edit,
                "可执行路径",
                if is_acp {
                    "例如 opencode 或 /usr/local/bin/my-agent"
                } else {
                    provider.map_or("自动查找", MultiInstanceProvider::binary_placeholder)
                },
                t,
                |s| &mut s.settings.agent_detail.command_edit,
            ),
            t,
        ));
    if agent.agent_id == "opencode" {
        group = group
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "服务 URL",
                "留空使用本地服务，密码可在下方密钥变量 OPENCODE_SERVER_PASSWORD 中修改",
                settings_field_input(
                    Some(235.),
                    10.,
                    &draft.server_url_edit,
                    "服务 URL",
                    "使用本地服务",
                    t,
                    |s| &mut s.settings.agent_detail.server_url_edit,
                ),
                t,
            ));
    }
    if agent.literal_argv() {
        group = group
            .child(hairline(t.hairline).w_full())
            .child(add::literal_args(state, t));
    } else if agent.editable_args() {
        group = group
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "启动参数",
                "空格分隔的附加命令行参数，含空格的参数可用双引号包裹",
                settings_field_input(
                    Some(260.0),
                    8.0,
                    &draft.args_edit,
                    "启动参数",
                    "例如 acp 或 --verbose",
                    t,
                    |s| &mut s.settings.agent_detail.args_edit,
                ),
                t,
            ));
    }
    if agent.editable_dir() {
        group = group
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                format!("独立配置目录（{}）", config_dir_hint.0),
                config_dir_hint.1,
                settings_field_input(
                    Some(260.0),
                    8.0,
                    &draft.config_dir_edit,
                    "独立配置目录",
                    "留空则使用本机默认目录",
                    t,
                    |s| &mut s.settings.agent_detail.config_dir_edit,
                ),
                t,
            ));
    }

    if provider == Some(MultiInstanceProvider::Claude) && state.claude_compaction_supported() {
        group = add::compaction_rows(state, group, t, true);
    }
    if provider == Some(MultiInstanceProvider::Codex) {
        group = group
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key("agent-detail-shadow-home-hairline"),
            )
            .child(
                settings_flat_row(
                    "Shadow Home 路径",
                    "共享主目录会话历史与 Skills，仅隔离登录凭证",
                    settings_field_input(
                        Some(260.0),
                        8.0,
                        &draft.shadow_home_edit,
                        "Shadow Home 路径",
                        "留空则不启用 Shadow Home",
                        t,
                        |s| &mut s.settings.agent_detail.shadow_home_edit,
                    ),
                    t,
                )
                .key("agent-detail-shadow-home-row"),
            );
    }

    group = group
        .child(
            hairline(t.hairline)
                .w_full()
                .key("agent-detail-env-hairline"),
        )
        .child(env_table.key("agent-detail-env-table"));

    if agent.custom_acp_settings() {
        let adv_open = draft.advanced_open;
        let adv_toggle = instant_interactive(
            row()
                .key("agent-detail-advanced-toggle")
                .role("button")
                .cursor(cursor)
                .w_full()
                .h(40.0)
                .px(16.0)
                .gap(6.0)
                .center_y()
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.settings.agent_detail.advanced_open = !s.settings.agent_detail.advanced_open;
                })
                .child(
                    icon(
                        if adv_open {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        12.0,
                    )
                    .color(t.text_muted),
                )
                .child(
                    text("高级选项（ACP 协议与认证参数）")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        );
        group = group
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key("agent-detail-advanced-hairline"),
            )
            .child(adv_toggle);

        if adv_open {
            let mut auth_control = col().w(260.0).gap(6.0).child(settings_field_input(
                Some(260.0),
                8.0,
                &draft.auth_method_edit,
                "认证方式 ID",
                "留空使用默认认证方式",
                t,
                |s| &mut s.settings.agent_detail.auth_method_edit,
            ));
            if let Some(p) = probe
                && !p.auth_methods.is_empty()
            {
                let mut chips = row().gap(5.0).flex_wrap();
                for m in &p.auth_methods {
                    let mid = m.id.clone();
                    let active = draft.auth_method_edit.text.trim() == m.id;
                    let mut chip = el()
                        .key(format!("agent-detail-auth-chip-{}", m.id))
                        .role("button")
                        .cursor(cursor)
                        .px(7.0)
                        .py(2.0)
                        .radius(6.0)
                        .fill(if active { t.selected } else { t.field_bg })
                        .on_press(move |s: &mut DesktopState| {
                            s.settings.agent_detail.auth_method_edit.replace_text(&mid);
                        })
                        .child(text(m.id.clone()).font(t.ty_small).color(t.text_primary));
                    if !active {
                        chip = chip.hover(t.hover);
                    }
                    chips = chips.child(instant_interactive(chip));
                }
                auth_control = auth_control.child(chips);
            }

            group = group
                .child(
                    settings_flat_row(
                        "认证方式 ID（authMethodId）",
                        "支持从上方探测结果中一键点选 ACP 认证方式",
                        auth_control,
                        t,
                    )
                    .key("agent-detail-auth-method-row"),
                )
                .child(
                    hairline(t.hairline)
                        .w_full()
                        .key("agent-detail-live-only-hairline"),
                )
                .child(
                    settings_flat_row(
                        "仅实时会话模式（liveOnly）",
                        "开启后跳过历史会话加载，每次按轻量实时模式连接",
                        Switch::new(draft.live_only)
                            .flat()
                            .label("仅实时会话模式")
                            .hide_label()
                            .on_toggle(|s: &mut DesktopState| {
                                s.settings.agent_detail.live_only =
                                    !s.settings.agent_detail.live_only;
                            })
                            .build(&t.kit),
                        t,
                    )
                    .key("agent-detail-live-only-row"),
                );
        }
    }

    if let Some(err) = &draft.error {
        group = group
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key("agent-detail-error-hairline"),
            )
            .child(
                row()
                    .key("agent-detail-error-row")
                    .w_full()
                    .px(16.0)
                    .py(10.0)
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                    .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
            );
    }

    let iid_reset = agent.id.clone();
    let mut footer = row()
        .key("agent-detail-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .center_y()
        .child(if dirty {
            status_dot_label(Some(t.warning), "有未保存的配置更改", t.text_secondary, t)
                .key("agent-detail-footer-status")
        } else {
            text("启用、认证配置、标识色与模型偏好均立即生效")
                .font(t.ty_small)
                .color(t.text_muted)
                .key("agent-detail-footer-status")
        })
        .child(el().key("agent-detail-footer-spacer").grow(1.0));
    if dirty {
        footer = footer.child(quiet_text_btn(
            "settings-reset-agent-draft",
            "撤销修改",
            t.text_secondary,
            t,
            move |s| s.sync_agent_detail_from_item(&iid_reset, true),
        ));
    }
    footer = footer.child(pill_primary_btn(
        "settings-save-agent-btn",
        "保存配置",
        t,
        |s| s.save_agent_launch_config(),
    ));

    let body = group
        .child(
            hairline(t.hairline)
                .w_full()
                .key("agent-detail-footer-hairline"),
        )
        .child(footer);
    settings_group_section(
        "启动与环境",
        resolved_hint.map(|h| text(h).font(t.ty_small).color(t.text_muted).truncate()),
        body,
        t,
    )
    .key("settings-agent-launch-section")
}

// ---------------------------------------------------------------------------
// Centered modal wizard for `添加 Agent`
// ---------------------------------------------------------------------------

fn mount_add_agent_wizard_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let wizard = &state.settings.add_agent_wizard;
    let draft = &state.settings.new_instance_draft;
    let cursor = t.interactive_cursor();

    let compact = state.window_size[1] < 680.0;
    let header = row()
        .key("add-agent-wizard-header")
        .w_full()
        .px(22.0)
        .pt(if compact { 14.0 } else { 18.0 })
        .pb(if compact { 8.0 } else { 10.0 })
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.)
                .gap(3.)
                .child(
                    text("添加 Agent")
                        .font(t.ty_page_title)
                        .color(t.text_primary),
                )
                .child(
                    row()
                        .w_full()
                        .gap(5.)
                        .center_y()
                        .child(icon(&icons::LAPTOP, 13.).color(t.text_muted))
                        .child(
                            text(format!(
                                "添加到 · {}",
                                state
                                    .host_meta(&state.settings.active_host_id)
                                    .map(|host| host.name.as_str())
                                    .or_else(|| state
                                        .store
                                        .host_slot(&state.settings_target_host_id())
                                        .map(|slot| slot.summary.name.as_str()))
                                    .unwrap_or("本地主机")
                            ))
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .shrink()
                            .truncate(),
                        ),
                ),
        )
        .child(instant_interactive(
            el().key("wizard-close-btn")
                .role("button")
                .label("关闭添加 Agent 向导")
                .cursor(cursor)
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.close_add_agent_wizard())
                .child(icon(&icons::CLOSE, 14.0).color(t.text_secondary)),
        ));

    let breadcrumb = Some(build_wizard_breadcrumb(state, t));

    let (step_body, footer) = match wizard.step {
        AddAgentWizardStep::SelectType => build_wizard_step_select_type(state, t, cursor),
        AddAgentWizardStep::Identity if state.settings.agent_setup.managed.is_some() => {
            add::managed_account(state, t)
        }
        AddAgentWizardStep::Identity => build_wizard_step_identity(state, draft, t, cursor),
        AddAgentWizardStep::AuthConfig => build_wizard_step_auth_config(state, draft, t, cursor),
        AddAgentWizardStep::Authenticate => build_wizard_step_authenticate(state, t, cursor),
    };

    let modal_body = col()
        .key("add-agent-wizard-body")
        .w_full()
        // Fit the dialog inside the modal backdrop's 24pt inset, even on a short screen.
        .max_h((state.window_size[1] - 48.0).clamp(240.0, 760.0))
        .child(header)
        .children(breadcrumb)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .key(format!(
                    "add-agent-wizard-content-{:?}-{}-{:?}",
                    wizard.step, wizard.more_sources_open, wizard.more_sources_tab
                ))
                .w_full()
                .min_h(0.0)
                .shrink()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(12.0)
                .child(
                    col()
                        .w_full()
                        .px(22.0)
                        .py(if compact { 12.0 } else { 18.0 })
                        .child(step_body),
                ),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .key("add-agent-wizard-footer")
                .w_full()
                .px(22.0)
                .py(14.0)
                .gap(8.0)
                .center_y()
                .child(footer),
        );

    mount_settings_modal(
        "add-agent-wizard-modal",
        (state.window_size[0] - 48.).clamp(320., 672.),
        true,
        |s| s.close_add_agent_wizard(),
        modal_body,
        t,
        layer,
    );
}

fn build_wizard_breadcrumb(state: &DesktopState, t: &PigcodeTheme) -> El {
    let wizard = &state.settings.add_agent_wizard;
    let draft = &state.settings.new_instance_draft;
    // Login can outlive the draft. Show the actual instance created in step 3.
    let authenticating = wizard.step == AddAgentWizardStep::Authenticate;
    let created_agent = if authenticating {
        let created_id = wizard.created_instance_id.as_deref().or_else(|| {
            state
                .settings
                .agent_auth_flow
                .as_ref()
                .map(|f| f.instance_id.as_str())
        });
        created_id.and_then(|id| state.settings.agents.iter().find(|a| a.id == id))
    } else {
        None
    };
    let provider = created_agent
        .and_then(MultiInstanceProvider::from_agent)
        .unwrap_or(draft.provider);
    let display_name = created_agent
        .map(|a| a.name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| draft.display_name_edit.text.trim());
    let draft_id = wizard
        .created_instance_id
        .as_deref()
        .unwrap_or(draft.instance_id_edit.text.trim());
    let name = if wizard.step == AddAgentWizardStep::Identity || display_name.is_empty() {
        "名称与标识"
    } else if display_name == provider.short_name() && !draft_id.is_empty() {
        draft_id
    } else {
        display_name
    };
    let managed = state.settings.agent_setup.managed.is_some()
        || created_agent.is_some_and(AgentConfigItem::managed_codex)
        || (authenticating && state.settings.agent_setup.managed_login);
    let mut steps = vec![
        (
            AddAgentWizardStep::SelectType,
            if wizard.step == AddAgentWizardStep::SelectType {
                "类型"
            } else {
                provider.short_name()
            },
        ),
        (
            AddAgentWizardStep::Identity,
            if wizard.step == AddAgentWizardStep::SelectType {
                "名称与标识"
            } else if managed && !authenticating {
                "账号名称"
            } else {
                name
            },
        ),
    ];
    let acp_source = wizard.more_sources_open
        && wizard.more_sources_tab != AddAgentMoreSourceTab::OfficialRegistry;
    if !managed && provider != MultiInstanceProvider::Acp && !acp_source {
        steps.push((AddAgentWizardStep::AuthConfig, "配置"));
    }
    let back: Option<fn(&mut DesktopState, AddAgentWizardStep)> = if authenticating {
        steps.push((AddAgentWizardStep::Authenticate, "登录认证"));
        None
    } else {
        Some(DesktopState::wizard_go_to_step)
    };
    wizard_progress("wizard", &steps, wizard.step, back, t)
}

// ---- Step 1: `选择类型` and its `更多来源` subpage ----

fn build_wizard_step_select_type(
    state: &DesktopState,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> (El, El) {
    if !state.settings.agent_setup.legacy
        && (state.live_mode || state.settings.agent_setup.catalog.is_some())
    {
        return add::select(state, t);
    }
    let wizard = &state.settings.add_agent_wizard;
    let footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(quiet_text_btn(
            "wizard-cancel-btn",
            "取消",
            t.text_secondary,
            t,
            |s| s.close_add_agent_wizard(),
        ))
        .child(el().grow(1.0));

    if wizard.more_sources_open {
        let tab_bar = build_inline_choice_pill(
            "wizard-more-sources-tabs",
            &[
                ("官方 ACP 目录", AddAgentMoreSourceTab::OfficialRegistry),
                ("自定义本地命令", AddAgentMoreSourceTab::CustomCommand),
            ],
            wizard.more_sources_tab,
            t,
            |s, tab| s.wizard_select_more_sources_tab(tab),
        );
        let nav = row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(super::settings::settings_back_btn(
                "wizard-more-sources-toggle",
                "返回 Agent 类型",
                t,
                DesktopState::wizard_toggle_more_sources,
            ))
            .child(tab_bar);
        let (content, footer) = match wizard.more_sources_tab {
            AddAgentMoreSourceTab::OfficialRegistry | AddAgentMoreSourceTab::ManualId => {
                (build_acp_registry_group(state, t), footer)
            }
            AddAgentMoreSourceTab::CustomCommand => {
                let probe_label = if state.settings.custom_acp.probing {
                    "探测中…"
                } else {
                    "探测连接"
                };
                let draft = &state.settings.custom_acp;
                let feedback = if let Some(err) = &draft.error {
                    Some((err.as_str(), t.danger))
                } else if !draft.probing {
                    draft.probe_result.as_ref().map(|probe| {
                        if probe.ok {
                            ("连接正常", t.success)
                        } else {
                            ("探测失败", t.danger)
                        }
                    })
                } else {
                    None
                };
                let actions = footer
                    .children(feedback.map(|(label, color)| {
                        text(label.to_owned())
                            .key("custom-acp-feedback")
                            .font(t.ty_caption)
                            .color(color)
                            .truncate()
                            .shrink()
                            .help(label.to_owned())
                    }))
                    .child(pill_secondary_btn(
                        "custom-acp-probe",
                        probe_label,
                        Some(&icons::REFRESH),
                        false,
                        t,
                        DesktopState::probe_custom_acp_draft,
                    ))
                    .child(pill_primary_btn(
                        "custom-acp-save",
                        "保存自定义 ACP",
                        t,
                        DesktopState::save_custom_acp_draft,
                    ));
                (build_inline_custom_acp_form(state, t), actions)
            }
        };
        let body = col()
            .key("wizard-more-sources")
            .w_full()
            .gap(8.0)
            .child(nav)
            .child(content);
        return (body, footer);
    }

    let selected = state.settings.new_instance_draft.provider;

    let make_tile = |p: MultiInstanceProvider| -> El {
        let active = p == selected;
        let mut tile = row()
            .key(format!("new-instance-provider-{}", p.slug_prefix()))
            .role("button")
            .label(format!("选择 {}", p.display_name()))
            .cursor(cursor)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(64.0)
            .px(14.0)
            .gap(12.0)
            .center_y()
            .radius(10.0)
            .fill(if active { t.selected } else { t.content_bg })
            .border(
                if active { 1.0 } else { 0.5 },
                if active { t.control_border } else { t.hairline },
            )
            .on_press(move |s: &mut DesktopState| {
                s.select_new_instance_provider(p);
            })
            .child(icons::agent_brand_icon(
                p.agent_id(),
                Some(p.brand_id()),
                p.display_name(),
                22.0,
                t,
            ))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(p.display_name())
                            .font(t.ty_ui)
                            .color(t.text_primary)
                            .truncate(),
                    )
                    .child(
                        text(p.subtitle())
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .truncate(),
                    ),
            )
            .children(active.then(|| {
                el().size(18.0, 18.0)
                    .radius(9.0)
                    .center()
                    .fill(t.primary_bg)
                    .child(icon(&icons::CHECK, 10.5).color(t.primary_fg))
            }));
        if !active {
            tile = tile.hover(t.hover).press(t.selected);
        }
        instant_interactive(tile)
    };

    let grid = col()
        .key("new-instance-provider-bar")
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .child(make_tile(MultiInstanceProvider::GRID_ORDER[0]))
                .child(make_tile(MultiInstanceProvider::GRID_ORDER[1])),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .child(make_tile(MultiInstanceProvider::GRID_ORDER[2]))
                .child(make_tile(MultiInstanceProvider::GRID_ORDER[3])),
        );

    let mut optional_rows = col().w_full();
    let extra_slots = DefaultAgentSlot::ALL.into_iter().filter(|slot| {
        !MultiInstanceProvider::GRID_ORDER
            .into_iter()
            .any(|provider| provider.default_agent_slot() == Some(*slot))
    });
    for (index, slot) in extra_slots.enumerate() {
        if index > 0 {
            optional_rows = optional_rows.child(hairline(t.hairline).w_full());
        }
        let activates_default = state.adds_default_agent_slot(slot);
        optional_rows = optional_rows.child(settings_flat_row(
            slot.display_name,
            if activates_default {
                "跟随主机 CLI"
            } else {
                "配置独立实例"
            },
            pill_secondary_btn(
                format!("wizard-add-{}", slot.id),
                if activates_default {
                    "启用默认实例"
                } else {
                    "添加实例"
                },
                None,
                false,
                t,
                move |s| s.wizard_add_optional_agent(slot),
            ),
            t,
        ));
    }
    let more_toggle = instant_interactive(
        row()
            .key("wizard-more-sources-toggle")
            .role("button")
            .cursor(cursor)
            .w_full()
            .py(8.0)
            .px(4.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| s.wizard_toggle_more_sources())
            .child(icon(&icons::CHEVRON_RIGHT, 12.0).color(t.text_muted))
            .child(
                text("更多来源（官方 ACP 目录 / 自定义命令）")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            ),
    );

    let body = col()
        .key("wizard-step-select-type")
        .w_full()
        .gap(12.0)
        .child(
            text("选择要添加的 Agent 类型")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(grid)
        .child(settings_group_section(
            "其他主机 CLI",
            None,
            optional_rows,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(more_toggle);

    let activates_default = selected
        .default_agent_slot()
        .is_some_and(|slot| state.adds_default_agent_slot(slot));
    let footer = footer.child(pill_primary_btn(
        "wizard-next-btn",
        if activates_default {
            "启用默认实例"
        } else {
            "下一步"
        },
        t,
        |s| s.wizard_confirm_agent_type(),
    ));
    (body, footer)
}

// ---- Step 2: `命名与标识` (Live preview + Display Name + Accent Color + Collapsed Custom ID) ----

fn build_wizard_step_identity(
    state: &DesktopState,
    draft: &crate::state::NewInstanceDraft,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> (El, El) {
    let provider = draft.provider;

    let preview_name = if draft.display_name_edit.text.trim().is_empty() {
        format!("{} · 工作", provider.short_name())
    } else {
        draft.display_name_edit.text.trim().to_owned()
    };

    let preview_strip = row()
        .key("new-instance-identity-preview")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(icons::agent_instance_icon(
            provider.brand_id(),
            Some(provider.brand_id()),
            &preview_name,
            draft.accent_color.as_deref(),
            true,
            28.0,
            t.settings_card_bg,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(preview_name)
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .truncate(),
                )
                .child(
                    text("预览侧栏、消息栏和模型列表中的标识")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                ),
        );

    let name_input = el()
        .w(240.0)
        .h(32.0)
        .px(10.0)
        .radius(8.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&draft.display_name_edit)
                .plain()
                .label("显示名称")
                .placeholder(format!("例如：{} · 工作", provider.short_name()))
                .text_style(t.ty_caption)
                .height(26.0)
                .width(None)
                .on_edit(|s: &mut DesktopState| {
                    &mut s.settings.new_instance_draft.display_name_edit
                })
                .on_change(|s: &mut DesktopState, _tx: &mut Tx| {
                    if !s.settings.agent_setup.legacy {
                        s.sync_agent_identity()
                    }
                })
                .on_key(|s: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx| {
                    if ev.key == Key::Enter
                        && !ev.mods.shift
                        && !s
                            .settings
                            .new_instance_draft
                            .display_name_edit
                            .is_composing()
                    {
                        s.wizard_advance_from_identity();
                        return true;
                    }
                    false
                })
                .build(&t.kit)
                .key("wizard-display-name-input"),
        );

    let mut dots = row().gap(8.0).center_y();
    for &(hex, label) in AGENT_ACCENT_PALETTE {
        let selected = draft
            .accent_color
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(hex));
        let fill_color = parse_hex_rgb(hex)
            .map(|(r, g, b)| hex_rgb(r, g, b))
            .unwrap_or(t.primary_bg);
        let hex_owned = hex.to_owned();
        let mut ring = el()
            .key(format!("new-instance-accent-{hex}"))
            .role("button")
            .label(format!("选择{label}色标识"))
            .cursor(cursor)
            .size(22.0, 22.0)
            .radius(11.0)
            .center()
            .border(
                if selected { 1.5 } else { 0.0 },
                if selected {
                    t.text_primary
                } else {
                    Color::TRANSPARENT
                },
            )
            .on_press(move |s: &mut DesktopState| {
                s.settings.new_instance_draft.accent_color = Some(hex_owned.clone());
            })
            .child(el().size(14.0, 14.0).radius(7.0).fill(fill_color));
        if !selected {
            ring = ring.hover(t.hover);
        }
        dots = dots.child(instant_interactive(ring));
    }
    if draft.accent_color.is_some() {
        dots = dots.child(quiet_text_btn(
            "new-instance-accent-clear",
            "清除",
            t.text_muted,
            t,
            |s| s.settings.new_instance_draft.accent_color = None,
        ));
    }

    let id_row = settings_flat_row(
        "实例 ID",
        "自动生成，保存后不可修改",
        el().w(240.0)
            .h(32.0)
            .px(10.0)
            .radius(8.0)
            .center_y()
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .child(
                TextInput::new(&draft.instance_id_edit)
                    .plain()
                    .label("实例 ID")
                    .placeholder(format!("{}_2", provider.slug_prefix()))
                    .text_style(t.ty_caption)
                    .height(26.0)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        &mut s.settings.new_instance_draft.instance_id_edit
                    })
                    .on_change(|s: &mut DesktopState, _tx: &mut Tx| {
                        s.settings.new_instance_draft.custom_id_edited = true;
                        s.settings.new_instance_draft.error = None;
                    })
                    .on_key(|s: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx| {
                        if ev.key == Key::Enter
                            && !ev.mods.shift
                            && !s
                                .settings
                                .new_instance_draft
                                .instance_id_edit
                                .is_composing()
                        {
                            s.wizard_advance_from_identity();
                            return true;
                        }
                        false
                    })
                    .build(&t.kit)
                    .key("wizard-custom-id-input"),
            ),
        t,
    );
    let identity = col()
        .w_full()
        .child(preview_strip)
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "显示名称",
            "为工作和个人账号设置不同名称",
            name_input,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(id_row)
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row("标识色", "在会话中区分不同实例", dots, t));
    let mut body = col()
        .key("wizard-step-identity")
        .w_full()
        .gap(9.)
        .child(settings_group_card(identity, t));
    if draft.custom_id_edited {
        body = body.child(row().w_full().child(el().grow(1.)).child(quiet_text_btn(
            "wizard-restore-id",
            "恢复建议 ID",
            t.text_secondary,
            t,
            |s| {
                s.settings.new_instance_draft.custom_id_edited = false;
                s.sync_agent_identity();
            },
        )));
    }
    if let Some(item) = &state.settings.agent_setup.prepared {
        body = body.child(
            text(format!(
                "已准备 {} · {}，确认后才添加实例",
                item.name, item.version
            ))
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap(),
        );
    }
    if let Some(err) = &draft.error {
        body = body.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    let mut footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(quiet_text_btn(
            "wizard-back-btn",
            "上一步",
            t.text_secondary,
            t,
            |s| s.wizard_go_to_step(AddAgentWizardStep::SelectType),
        ))
        .child(el().grow(1.0));

    if provider == MultiInstanceProvider::OpenCode && state.settings.agent_setup.legacy {
        footer = footer
            .child(pill_secondary_btn(
                "wizard-next-btn",
                "高级配置",
                None,
                false,
                t,
                |s| s.wizard_advance_from_identity(),
            ))
            .child(pill_primary_btn(
                "new-instance-save",
                "添加实例",
                t,
                |s| s.save_new_agent_instance_with_auth(false),
            ));
    } else {
        footer = footer.child(pill_primary_btn(
            "wizard-next-btn",
            if provider == MultiInstanceProvider::Acp {
                "添加实例"
            } else {
                "下一步"
            },
            t,
            |s| s.wizard_advance_from_identity(),
        ));
    }

    (body, footer)
}

// ---- Step 3: `认证与配置` (Focused strictly on the chosen Agent) ----

fn build_wizard_step_auth_config(
    state: &DesktopState,
    draft: &crate::state::NewInstanceDraft,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> (El, El) {
    let wizard = &state.settings.add_agent_wizard;
    let provider = draft.provider;
    let (cfg_env_label, _) = provider.config_dir_hint();

    let mut body = col().key("wizard-step-auth-config").w_full();

    let build_collapsed_custom_dir = |custom_dir_open: bool| -> El {
        let mut block = col().w_full().child(instant_interactive(
            row()
                .key("wizard-custom-dir-toggle")
                .role("button")
                .cursor(cursor)
                .w_full()
                .py(8.0)
                .px(16.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.settings.add_agent_wizard.custom_dir_open =
                        !s.settings.add_agent_wizard.custom_dir_open;
                })
                .child(
                    icon(
                        if custom_dir_open {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        12.0,
                    )
                    .color(t.text_muted),
                )
                .child(
                    text("自定义配置目录（可选）")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        ));
        if custom_dir_open {
            block = block.child(settings_flat_row(
                format!("独立配置目录（{cfg_env_label}）"),
                "留空将自动创建应用内隔离目录",
                settings_field_input(
                    Some(240.0),
                    8.0,
                    &draft.config_dir_edit,
                    "独立配置目录",
                    "留空将自动创建应用内隔离目录",
                    t,
                    |s| &mut s.settings.new_instance_draft.config_dir_edit,
                ),
                t,
            ));
        }
        block
    };

    match provider {
        MultiInstanceProvider::Antigravity => {
            let mode_bar = build_inline_choice_pill(
                "new-instance-auth-mode-bar",
                &[
                    ("Google 账号", AntigravityAuthMode::OAuthPersonal),
                    ("Gemini Enterprise", AntigravityAuthMode::OAuthBusiness),
                    ("Gemini API Key", AntigravityAuthMode::GeminiApiKey),
                    ("Agent Platform", AntigravityAuthMode::AgentPlatform),
                ],
                draft.antigravity_auth_mode,
                t,
                |s, mode| {
                    if s.settings.new_instance_draft.antigravity_auth_mode != mode {
                        s.settings
                            .new_instance_draft
                            .auth_api_key_edit
                            .replace_text("");
                    }
                    s.settings.new_instance_draft.antigravity_auth_mode = mode;
                    s.settings.new_instance_draft.error = None;
                },
            );
            body = body.child(
                row()
                    .w_full()
                    .px(16.)
                    .py(9.)
                    .gaps(8., 12.)
                    .flex_wrap()
                    .center_y()
                    .justify_end()
                    .child(
                        text("认证方式")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .grow(1.)
                            .min_w(62.),
                    )
                    .child(mode_bar.flex_wrap().shrink()),
            );

            match draft.antigravity_auth_mode {
                AntigravityAuthMode::OAuthPersonal => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(
                            el().w_full().px(16.).py(8.).child(
                                text("登录信息保存在独立目录，不影响主机原有的 agy 账号。")
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .wrap(),
                            ),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(build_collapsed_custom_dir(wizard.custom_dir_open));
                }
                AntigravityAuthMode::OAuthBusiness => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(add::enterprise_fields(state, t, false));
                }
                AntigravityAuthMode::GeminiApiKey => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GEMINI_API_KEY",
                            "在所选主机加密保存，仅用于此实例",
                            settings_secure_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "GEMINI_API_KEY",
                                "AIza...",
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_api_key_edit,
                            )
                            .key("new-instance-api-key-input"),
                            t,
                        ));
                }
                AntigravityAuthMode::AgentPlatform => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GOOGLE_API_KEY（可选）",
                            "在所选主机加密保存，仅用于此实例",
                            settings_secure_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "GOOGLE_API_KEY",
                                "AIza...",
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_api_key_edit,
                            )
                            .key("new-instance-api-key-input"),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GCP Project（可选）",
                            "写入 GOOGLE_CLOUD_PROJECT",
                            settings_field_input(
                                Some(240.0),
                                8.0,
                                &draft.gcp_project_edit,
                                "GCP Project",
                                "my-gcp-project",
                                t,
                                |s| &mut s.settings.new_instance_draft.gcp_project_edit,
                            )
                            .key("new-instance-gcp-project-input"),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "GCP Location（可选）",
                            "写入 GOOGLE_CLOUD_LOCATION（如 us-central1）",
                            settings_field_input(
                                Some(240.0),
                                8.0,
                                &draft.gcp_location_edit,
                                "GCP Location",
                                "us-central1",
                                t,
                                |s| &mut s.settings.new_instance_draft.gcp_location_edit,
                            )
                            .key("new-instance-gcp-location-input"),
                            t,
                        ));
                }
            }
        }
        MultiInstanceProvider::Claude => {
            let mode_bar = build_inline_choice_pill(
                "new-instance-auth-mode-bar",
                &[
                    ("OAuth 登录", ClaudeAuthMode::OAuth),
                    ("API Key / 网关", ClaudeAuthMode::ApiKeyGateway),
                ],
                draft.claude_auth_mode,
                t,
                |s, mode| {
                    s.settings.new_instance_draft.claude_auth_mode = mode;
                    s.settings.new_instance_draft.error = None;
                },
            );
            body = body.child(
                row()
                    .w_full()
                    .px(16.)
                    .py(9.)
                    .gaps(8., 12.)
                    .flex_wrap()
                    .center_y()
                    .justify_end()
                    .child(
                        text("认证方式")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .grow(1.)
                            .min_w(62.),
                    )
                    .child(mode_bar.flex_wrap().shrink()),
            );

            match draft.claude_auth_mode {
                ClaudeAuthMode::OAuth => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(
                            el().w_full().px(16.).py(8.).child(
                                text("登录信息单独保存，沿用主机已有的技能与插件。")
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .wrap(),
                            ),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(build_collapsed_custom_dir(wizard.custom_dir_open));
                }
                ClaudeAuthMode::ApiKeyGateway => {
                    let active_preset = CLAUDE_GATEWAY_PRESETS
                        .iter()
                        .find(|&&(id, _, _, _)| {
                            id.eq_ignore_ascii_case(&draft.claude_gateway_preset)
                        })
                        .copied()
                        .unwrap_or(CLAUDE_GATEWAY_PRESETS[0]);
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(
                            col()
                                .w_full()
                                .px(16.)
                                .py(10.0)
                                .gap(8.0)
                                .child(text("快捷预设").font(t.ty_caption).color(t.text_secondary))
                                .child(build_claude_preset_pills(
                                    "new-instance-claude-preset",
                                    &draft.claude_gateway_preset,
                                    t,
                                    cursor,
                                    |s, id| s.apply_new_instance_claude_preset(id),
                                )),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "Base URL（可选）",
                            "留空使用 Anthropic 官方端点",
                            settings_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_base_url_edit,
                                "Base URL",
                                if active_preset.2.is_empty() {
                                    "https://api.anthropic.com"
                                } else {
                                    active_preset.2
                                },
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_base_url_edit,
                            )
                            .key("new-instance-base-url-input"),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "API Key",
                            format!("加密存储到 {}", active_preset.3),
                            settings_secure_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "API Key",
                                "sk-...",
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_api_key_edit,
                            )
                            .key("new-instance-api-key-input"),
                            t,
                        ));
                }
            }
        }
        MultiInstanceProvider::Codex => {
            let mode_bar = build_inline_choice_pill(
                "new-instance-auth-mode-bar",
                &[
                    ("ChatGPT（共享会话）", CodexCreateAuthMode::ChatGptShared),
                    ("ChatGPT（完全独立）", CodexCreateAuthMode::ChatGptIsolated),
                    ("API Key / 网关", CodexCreateAuthMode::ApiKeyGateway),
                ],
                draft.codex_auth_mode,
                t,
                |s, mode| {
                    s.settings.new_instance_draft.codex_auth_mode = mode;
                    s.settings.new_instance_draft.error = None;
                },
            );
            body = body.child(
                row()
                    .w_full()
                    .px(16.)
                    .py(9.)
                    .gaps(8., 12.)
                    .flex_wrap()
                    .center_y()
                    .justify_end()
                    .child(
                        text("认证方式")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .grow(1.)
                            .min_w(62.),
                    )
                    .child(mode_bar.flex_wrap().shrink()),
            );

            match draft.codex_auth_mode {
                CodexCreateAuthMode::ChatGptShared => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(
                            el().w_full().px(16.).py(8.).child(
                                text("登录信息单独保存，沿用主机已有的会话与配置。")
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .wrap(),
                            ),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(build_collapsed_custom_dir(wizard.custom_dir_open));
                }
                CodexCreateAuthMode::ChatGptIsolated => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(
                            el().w_full().px(16.).py(8.).child(
                                text("单独保存登录信息、会话和技能，不与主机上的其他账号共享。")
                                    .font(t.ty_caption)
                                    .color(t.text_secondary)
                                    .wrap(),
                            ),
                        )
                        .child(hairline(t.hairline).w_full())
                        .child(build_collapsed_custom_dir(wizard.custom_dir_open));
                }
                CodexCreateAuthMode::ApiKeyGateway => {
                    body = body
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "Base URL（可选）",
                            "留空使用 OpenAI 官方端点",
                            settings_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_base_url_edit,
                                "Base URL",
                                "https://api.openai.com/v1",
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_base_url_edit,
                            )
                            .key("new-instance-base-url-input"),
                            t,
                        ))
                        .child(hairline(t.hairline).w_full())
                        .child(settings_flat_row(
                            "OPENAI_API_KEY",
                            "在所选主机加密保存，仅用于此实例",
                            settings_secure_field_input(
                                Some(240.0),
                                8.0,
                                &draft.auth_api_key_edit,
                                "OPENAI_API_KEY",
                                "sk-...",
                                t,
                                |s| &mut s.settings.new_instance_draft.auth_api_key_edit,
                            )
                            .key("new-instance-api-key-input"),
                            t,
                        ));
                }
            }
        }
        MultiInstanceProvider::OpenCode if state.settings.agent_setup.legacy => {
            let adv_open = draft.advanced_open;
            let mut env_section = col().w_full().py(8.0).gap(8.0).child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text("附加环境变量（可选）")
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .grow(1.0),
                    )
                    .child(quiet_text_btn(
                        "new-instance-add-env",
                        "+ 添加变量",
                        t.text_secondary,
                        t,
                        |s| s.add_new_instance_env_row(),
                    )),
            );
            for (idx, kv) in draft.env_rows.iter().enumerate() {
                env_section = env_section.child(build_env_kv_row(
                    "new-instance-env",
                    idx,
                    kv,
                    t,
                    |s, i| &mut s.settings.new_instance_draft.env_rows[i].key_edit,
                    |s, i| &mut s.settings.new_instance_draft.env_rows[i].value_edit,
                    |s, id| s.toggle_new_instance_env_secret(id),
                    |_s, _id| {},
                    |s, id| s.remove_new_instance_env_row(id),
                ));
            }

            body = body
                .child(settings_flat_row(
                    "独立配置目录（OPENCODE_CONFIG_DIR）",
                    "留空将自动创建应用内隔离目录",
                    settings_field_input(
                        Some(240.0),
                        8.0,
                        &draft.config_dir_edit,
                        "独立配置目录",
                        "留空将自动创建应用内隔离目录",
                        t,
                        |s| &mut s.settings.new_instance_draft.config_dir_edit,
                    ),
                    t,
                ))
                .child(hairline(t.hairline).w_full())
                .child(instant_interactive(
                    row()
                        .key("new-instance-advanced-toggle")
                        .role("button")
                        .cursor(cursor)
                        .w_full()
                        .py(8.0)
                        .px(4.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| {
                            s.settings.new_instance_draft.advanced_open =
                                !s.settings.new_instance_draft.advanced_open;
                        })
                        .child(
                            icon(
                                if adv_open {
                                    &icons::CHEVRON_DOWN
                                } else {
                                    &icons::CHEVRON_RIGHT
                                },
                                12.0,
                            )
                            .color(t.text_muted),
                        )
                        .child(
                            text("高级启动选项（可执行路径、启动参数、附加环境变量）")
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                ));
            if adv_open {
                body = body
                    .child(settings_flat_row(
                        "可执行路径（可选）",
                        "留空使用默认 opencode",
                        settings_field_input(
                            Some(240.0),
                            8.0,
                            &draft.binary_path_edit,
                            "可执行路径",
                            provider.binary_placeholder(),
                            t,
                            |s| &mut s.settings.new_instance_draft.binary_path_edit,
                        ),
                        t,
                    ))
                    .child(hairline(t.hairline).w_full())
                    .child(settings_flat_row(
                        "启动参数（可选）",
                        "留空沿用预设默认参数",
                        settings_field_input(
                            Some(240.0),
                            8.0,
                            &draft.args_edit,
                            "启动参数",
                            "可选",
                            t,
                            |s| &mut s.settings.new_instance_draft.args_edit,
                        ),
                        t,
                    ))
                    .child(hairline(t.hairline).w_full())
                    .child(env_section);
            }
        }
        _ => {}
    }

    if matches!(
        provider,
        MultiInstanceProvider::Claude
            | MultiInstanceProvider::Codex
            | MultiInstanceProvider::Antigravity
    ) {
        body = col().w_full().gap(12.).child(settings_group_card(body, t));
    }
    if !state.settings.agent_setup.legacy && provider != MultiInstanceProvider::Acp {
        body = body.child(add::config_fields(state, t));
    }
    if let Some(err) = &draft.error {
        body = body.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    let mut footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(quiet_text_btn(
            "wizard-back-btn",
            "上一步",
            t.text_secondary,
            t,
            |s| s.wizard_go_to_step(AddAgentWizardStep::Identity),
        ))
        .child(el().grow(1.0));

    if state.settings.add_agent_wizard.awaiting_creation {
        footer = footer.child(text("正在添加…").font(t.ty_caption).color(t.text_secondary));
    } else if draft.supports_immediate_oauth() {
        let primary_label = if provider == MultiInstanceProvider::Antigravity {
            "添加并登录 Google"
        } else {
            "添加并登录"
        };
        footer = footer
            .child(pill_secondary_btn(
                "new-instance-save-only",
                "稍后登录",
                None,
                false,
                t,
                |s| s.save_new_agent_instance_with_auth(false),
            ))
            .child(pill_primary_btn(
                "new-instance-save",
                primary_label,
                t,
                |s| s.save_new_agent_instance_with_auth(true),
            ));
    } else {
        footer = footer.child(pill_primary_btn(
            "new-instance-save",
            "添加实例",
            t,
            |s| s.save_new_agent_instance_with_auth(false),
        ));
    }

    (body, footer)
}

// ---- Step 4: `登录认证` (Seamless In-Modal Auth — T3 ProviderWizardAuthenticationStep) ----

fn build_wizard_step_authenticate(
    state: &DesktopState,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> (El, El) {
    let wizard = &state.settings.add_agent_wizard;
    let created_id = wizard.created_instance_id.as_deref().or_else(|| {
        state
            .settings
            .agent_auth_flow
            .as_ref()
            .map(|f| f.instance_id.as_str())
    });
    let created_agent = created_id.and_then(|id| state.settings.agents.iter().find(|a| a.id == id));
    let provider = created_agent
        .and_then(MultiInstanceProvider::from_agent)
        .unwrap_or(state.settings.new_instance_draft.provider);

    let flow = state
        .settings
        .agent_auth_flow
        .as_ref()
        .filter(|f| created_id.is_none_or(|cid| f.instance_id == cid));

    let instance_name = created_agent
        .map(|a| a.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            let draft_name = state
                .settings
                .new_instance_draft
                .display_name_edit
                .text
                .trim();
            if draft_name.is_empty() {
                provider.display_name().to_owned()
            } else {
                draft_name.to_owned()
            }
        });
    let accent = created_agent
        .and_then(|a| a.accent_color.as_deref())
        .or(state.settings.new_instance_draft.accent_color.as_deref());

    let identity_strip = row()
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(t.field_bg)
        .child(icons::agent_instance_icon(
            provider.brand_id(),
            Some(provider.brand_id()),
            &instance_name,
            accent,
            true,
            24.0,
            t.field_bg,
            t,
        ))
        .child(
            text(instance_name)
                .font(t.ty_ui)
                .color(t.text_primary)
                .truncate()
                .grow(1.0),
        );

    let mut body = col()
        .key("wizard-step-authenticate")
        .w_full()
        .gap(14.0)
        .child(identity_strip);

    let is_succeeded = flow.is_some_and(|f| f.phase == AgentAuthPhase::Succeeded);

    if wizard.awaiting_creation || flow.is_none() {
        body = body.child(status_dot_label(
            Some(t.warning),
            "正在创建实例并启动登录流程…",
            t.text_secondary,
            t,
        ));
    } else if let Some(flow) = flow {
        match flow.phase {
            AgentAuthPhase::Starting => {
                body = body.child(status_dot_label(
                    Some(t.warning),
                    flow.message.as_deref().unwrap_or("正在启动登录流程…"),
                    t.text_secondary,
                    t,
                ));
            }
            AgentAuthPhase::AwaitingCode => {
                let mut action_row = row().w_full().gap(8.0).center_y().flex_wrap();
                if let Some(url) = flow.auth_url.clone() {
                    let open_url = url.clone();
                    let copy_url = url;
                    action_row = action_row
                        .child(pill_primary_btn(
                            "agent-auth-open-url-btn",
                            "打开 Google 登录页",
                            t,
                            move |s| {
                                if let Err(err) = open_external_https_url(&open_url) {
                                    s.show_toast(err);
                                }
                            },
                        ))
                        .child(instant_interactive(
                            row()
                                .key("agent-auth-copy-url-btn")
                                .role("button")
                                .cursor(cursor)
                                .h(30.0)
                                .px(12.0)
                                .gap(6.0)
                                .center_y()
                                .radius(15.0)
                                .fill(t.content_bg)
                                .border(0.5, t.control_border)
                                .hover(t.hover)
                                .press(t.selected)
                                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                    tx.copy(&copy_url);
                                    s.show_toast("已复制登录链接");
                                })
                                .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                                .child(text("复制链接").font(t.ty_caption).color(t.text_primary)),
                        ));
                }

                let code_input = el()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h(34.0)
                    .px(10.0)
                    .radius(8.0)
                    .center_y()
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .child(
                        TextInput::new(&flow.code_input)
                            .plain()
                            .label("Google OAuth 授权码")
                            .placeholder("粘贴授权码或回调页面完整链接")
                            .text_style(t.ty_caption)
                            .height(28.0)
                            .width(None)
                            .on_edit(|s: &mut DesktopState| {
                                if let Some(flow) = &mut s.settings.agent_auth_flow {
                                    &mut flow.code_input
                                } else {
                                    &mut s.settings.agent_auth_scratch_edit
                                }
                            })
                            .on_key(|s: &mut DesktopState, ev: &KeyEvent, _tx: &mut Tx| {
                                if ev.key == Key::Enter && !ev.mods.shift {
                                    s.submit_agent_auth_code();
                                    return true;
                                }
                                false
                            })
                            .build(&t.kit)
                            .key("agent-auth-code-input"),
                    );

                body = body
                    .child(
                        text("在浏览器完成 Google 授权后，粘贴页面显示的授权码或完整回调链接即可完成绑定：")
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap(),
                    )
                    .child(action_row)
                    .child(
                        row()
                            .w_full()
                            .gap(8.0)
                            .center_y()
                            .child(code_input)
                            .child(pill_primary_btn(
                                "agent-auth-submit-code-btn",
                                if flow.submitting {
                                    "提交中…"
                                } else {
                                    "提交完成登录"
                                },
                                t,
                                |s| s.submit_agent_auth_code(),
                            )),
                    );

                if let Some(err) = &flow.error {
                    body = body.child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                            .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
                    );
                }
            }
            AgentAuthPhase::AwaitingBrowser => {
                let msg = flow
                    .message
                    .clone()
                    .unwrap_or_else(|| "请在浏览器完成授权，完成后会自动同步状态".into());
                let mut action_row = row().w_full().gap(8.0).center_y().flex_wrap();
                if let Some(url) = flow.auth_url.clone() {
                    let open_url = url.clone();
                    let copy_url = url;
                    action_row = action_row
                        .child(pill_primary_btn(
                            "agent-auth-open-url-btn",
                            "打开浏览器登录",
                            t,
                            move |s| {
                                if let Err(err) = open_external_https_url(&open_url) {
                                    s.show_toast(err);
                                }
                            },
                        ))
                        .child(instant_interactive(
                            row()
                                .key("agent-auth-copy-url-btn")
                                .role("button")
                                .cursor(cursor)
                                .h(30.0)
                                .px(12.0)
                                .gap(6.0)
                                .center_y()
                                .radius(15.0)
                                .fill(t.content_bg)
                                .border(0.5, t.control_border)
                                .hover(t.hover)
                                .press(t.selected)
                                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                    tx.copy(&copy_url);
                                    s.show_toast("已复制登录链接");
                                })
                                .child(icon(&icons::COPY, 12.0).color(t.text_secondary))
                                .child(text("复制链接").font(t.ty_caption).color(t.text_primary)),
                        ));
                }

                body = body
                    .child(status_dot_label(Some(t.warning), msg, t.text_secondary, t))
                    .child(action_row);

                if let Some(code) = flow.user_code.clone() {
                    let copy_code = code.clone();
                    body = body.child(
                        row()
                            .w_full()
                            .gap(10.0)
                            .center_y()
                            .child(text("设备码").font(t.ty_caption).color(t.text_secondary))
                            .child(
                                el().key("agent-auth-user-code")
                                    .px(12.0)
                                    .py(6.0)
                                    .radius(8.0)
                                    .fill(t.field_bg)
                                    .border(0.5, t.hairline)
                                    .child(text(code).font(t.ty_mono).color(t.text_primary)),
                            )
                            .child(instant_interactive(
                                row()
                                    .key("agent-auth-copy-code-btn")
                                    .role("button")
                                    .cursor(cursor)
                                    .h(28.0)
                                    .px(10.0)
                                    .gap(5.0)
                                    .center_y()
                                    .radius(14.0)
                                    .fill(t.content_bg)
                                    .border(0.5, t.control_border)
                                    .hover(t.hover)
                                    .press(t.selected)
                                    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                        tx.copy(&copy_code);
                                        s.show_toast("已复制设备码");
                                    })
                                    .child(icon(&icons::COPY, 11.5).color(t.text_secondary))
                                    .child(
                                        text("复制设备码").font(t.ty_caption).color(t.text_primary),
                                    ),
                            )),
                    );
                }
            }
            AgentAuthPhase::Verifying => {
                body = body.child(status_dot_label(
                    Some(t.warning),
                    "正在验证授权并加载可用模型…",
                    t.text_secondary,
                    t,
                ));
            }
            AgentAuthPhase::Succeeded => {
                body = body.child(status_dot_label(
                    Some(t.success),
                    "已完成登录，实例已就绪！",
                    t.text_primary,
                    t,
                ));
            }
            AgentAuthPhase::Failed | AgentAuthPhase::Cancelled => {
                let err_msg = flow
                    .error
                    .clone()
                    .or_else(|| flow.message.clone())
                    .unwrap_or_else(|| {
                        if flow.phase == AgentAuthPhase::Cancelled {
                            "已取消登录".into()
                        } else {
                            "登录失败，请检查网络连接或重试".into()
                        }
                    });
                let iid_retry = flow.instance_id.clone();
                body = body
                    .child(status_dot_label(
                        Some(if flow.phase == AgentAuthPhase::Failed {
                            t.danger
                        } else {
                            t.text_muted
                        }),
                        err_msg,
                        if flow.phase == AgentAuthPhase::Failed {
                            t.danger
                        } else {
                            t.text_secondary
                        },
                        t,
                    ))
                    .child(row().child(pill_secondary_btn(
                        "agent-auth-retry-btn",
                        "重试登录",
                        Some(&icons::REFRESH),
                        false,
                        t,
                        move |s| s.start_agent_auth(&iid_retry),
                    )));
            }
        }
    }

    let footer = if is_succeeded {
        row()
            .w_full()
            .center_y()
            .justify_end()
            .child(pill_primary_btn("wizard-finish-btn", "完成", t, |s| {
                s.close_add_agent_wizard()
            }))
    } else {
        row()
            .w_full()
            .center_y()
            .justify_end()
            .child(pill_secondary_btn(
                "wizard-defer-auth-btn",
                "稍后登录",
                None,
                false,
                t,
                |s| s.close_add_agent_wizard(),
            ))
    };

    (body, footer)
}

// ---------------------------------------------------------------------------
// Step 1 `更多来源`: Compact Custom Local Command + Official ACP Registry
// ---------------------------------------------------------------------------

fn build_inline_custom_acp_form(state: &DesktopState, t: &PigcodeTheme) -> El {
    let draft = &state.settings.custom_acp;

    let add_variable = quiet_text_btn(
        "custom-acp-add-env",
        "+ 添加变量",
        t.text_secondary,
        t,
        DesktopState::add_custom_acp_env_row,
    );
    let env_section = if draft.env_rows.is_empty() {
        super::settings::settings_group_header("环境变量（可选）", Some(add_variable), t)
    } else {
        let mut variables = col().w_full();
        for (idx, kv) in draft.env_rows.iter().enumerate() {
            if idx > 0 {
                variables = variables.child(hairline(t.hairline).w_full());
            }
            let inputs = build_env_kv_row(
                "custom-acp-env",
                idx,
                kv,
                t,
                |s, i| &mut s.settings.custom_acp.env_rows[i].key_edit,
                |s, i| &mut s.settings.custom_acp.env_rows[i].value_edit,
                |s, id| s.toggle_custom_acp_env_secret(id),
                |s, id| s.toggle_custom_acp_env_clear_secret(id),
                |s, id| s.remove_custom_acp_env_row(id),
            );
            variables = variables.child(inputs.min_h(54.0).px(16.0).py(11.0));
        }
        settings_group_section("环境变量（可选）", Some(add_variable), variables, t)
    };

    let fields = col()
        .w_full()
        .child(settings_flat_row(
            "显示名称",
            "用于侧栏和模型列表",
            settings_field_input(
                Some(240.0),
                8.0,
                &draft.display_name_edit,
                "Agent 显示名称",
                "My ACP Agent",
                t,
                |s| &mut s.settings.custom_acp.display_name_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "可执行命令",
            "可执行文件名或绝对路径",
            settings_field_input(
                Some(240.0),
                8.0,
                &draft.command_edit,
                "可执行命令",
                "npx",
                t,
                |s| &mut s.settings.custom_acp.command_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数",
            "含空格的参数请用双引号括起",
            settings_field_input(
                Some(240.0),
                8.0,
                &draft.args_edit,
                "启动参数",
                "-y @zed-industries/codex-acp",
                t,
                |s| &mut s.settings.custom_acp.args_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "工作目录或配置目录（可选）",
            "留空使用默认目录",
            settings_field_input(
                Some(240.0),
                8.0,
                &draft.config_dir_edit,
                "工作目录或配置目录",
                "可选",
                t,
                |s| &mut s.settings.custom_acp.config_dir_edit,
            ),
            t,
        ));
    let mut form = col()
        .key("settings-custom-acp-modal")
        .w_full()
        .gap(20.0)
        .child(super::settings::settings_group_card(fields, t))
        .child(env_section);

    if draft.error.is_none()
        && !draft.probing
        && let Some(probe) = &draft.probe_result
    {
        form = form.child(build_probe_result_strip("draft", probe, true, t));
    }

    form
}

fn build_acp_registry_group(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut top_bar = row().w_full().gap(8.0).center_y().child(
        el().grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(30.0)
            .px(10.0)
            .radius(15.0)
            .center_y()
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .child(
                TextInput::new(&state.settings.acp_registry_search_edit)
                    .plain()
                    .label("搜索 ACP 官方目录")
                    .placeholder("筛选官方 ACP 目录…")
                    .leading_icon(&icons::SEARCH)
                    .text_style(t.ty_caption)
                    .height(24.0)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.settings.acp_registry_search_edit)
                    .on_change(|s: &mut DesktopState, tx: &mut Tx| {
                        if !s.settings.agent_setup.legacy && s.settings.add_agent_wizard.open {
                            tx.wake_after(s.schedule_registry_search(std::time::Instant::now()));
                        }
                    })
                    .build(&t.kit),
            ),
    );
    if state.settings.acp_registry_from_cache {
        top_bar = top_bar.child(quiet_badge("已缓存", t.text_secondary, t));
    }
    top_bar = top_bar.child(pill_secondary_btn(
        "settings-acp-registry-refresh",
        if state.settings.acp_registry_loading {
            "刷新中…"
        } else {
            "刷新"
        },
        Some(&icons::REFRESH),
        false,
        t,
        |s| s.refresh_acp_registry(true),
    ));

    let mut group = col()
        .key("settings-acp-registry-group")
        .w_full()
        .gap(8.0)
        .child(top_bar);

    if let Some(warn_msg) = &state.settings.acp_registry_warning {
        group = group.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.warning))
                .child(
                    text(warn_msg.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        );
    }

    let query = if state.settings.agent_setup.legacy || !state.settings.add_agent_wizard.open {
        state
            .settings
            .acp_registry_search_edit
            .text
            .trim()
            .to_ascii_lowercase()
    } else {
        state.settings.agent_setup.registry_query.clone()
    };
    let entries: Vec<&AcpRegistryEntry> = state
        .settings
        .acp_registry_entries
        .iter()
        .filter(|e| {
            state.settings.agent_setup.legacy
                || (e.distribution_kind != AcpDistributionKind::Unsupported
                    && !state
                        .settings
                        .agent_setup
                        .catalog
                        .as_ref()
                        .is_some_and(|c| {
                            c.drivers
                                .iter()
                                .any(|d| d.registry_aliases.iter().any(|alias| alias == &e.id))
                        }))
        })
        .filter(|e| {
            query.is_empty()
                || e.name.to_ascii_lowercase().contains(&query)
                || e.id.to_ascii_lowercase().contains(&query)
                || e.description.to_ascii_lowercase().contains(&query)
        })
        .collect();

    if entries.is_empty() {
        let msg = if state.settings.acp_registry_loading {
            "正在拉取官方 ACP 目录…"
        } else if state.settings.acp_registry_entries.is_empty() {
            "点击「刷新」加载适用于所选主机的 ACP 目录"
        } else {
            "没有匹配搜索条件的官方目录条目"
        };
        group = group.child(
            el().w_full()
                .py(12.0)
                .child(text(msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        let mut list = col().w_full().max_h(220.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        for (idx, entry) in entries.iter().enumerate() {
            if idx > 0 {
                list = list.child(hairline(t.hairline).w_full());
            }
            list = list.child(build_acp_registry_row(entry, state, t));
        }
        group = group.child(list);
    }

    group
}

fn build_acp_registry_row(entry: &AcpRegistryEntry, state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let dist_label = match entry.distribution_kind {
        AcpDistributionKind::Binary => "binary",
        AcpDistributionKind::Npx => "npx",
        AcpDistributionKind::Uvx => "uvx",
        AcpDistributionKind::Unsupported => "不支持",
    };
    let dist_color = if entry.distribution_kind == AcpDistributionKind::Unsupported {
        t.text_muted
    } else {
        t.text_secondary
    };

    let busy = state
        .settings
        .acp_registry_installing_ids
        .contains(&entry.id)
        || entry
            .installed_instance_id
            .as_ref()
            .is_some_and(|iid| state.settings.acp_registry_installing_ids.contains(iid));

    let mut title_line = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(text(entry.name.clone()).font(t.ty_ui).color(t.text_primary));
    if let Some(ver_label) = format_display_version(&entry.version) {
        title_line = title_line.child(text(ver_label).font(t.ty_small).color(t.text_muted));
    }
    title_line = title_line.child(quiet_badge(dist_label, dist_color, t));

    if entry.local_cli_detected && entry.installed_instance_id.is_none() {
        title_line = title_line.child(quiet_badge("本机已检测到 CLI", t.success, t));
    }

    let left = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(title_line)
        .child(
            text(entry.description.clone())
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        );

    if !state.settings.agent_setup.legacy {
        let id = entry.id.clone();
        let label = if entry.installed_instance_id.is_some() {
            "查看实例"
        } else {
            "准备安装"
        };
        let source = entry
            .repository
            .as_deref()
            .or(entry.homepage.as_deref())
            .unwrap_or(&entry.id);
        let license = entry.license.as_deref().unwrap_or("未标注许可证");
        return row()
            .key(format!("acp-registry-row-{id}"))
            .w_full()
            .px(10.)
            .py(9.)
            .gap(12.)
            .center_y()
            .child(
                left.child(
                    text(format!("{license} · {source}"))
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .help(source.to_owned()),
                ),
            )
            .child(if busy || state.settings.agent_setup.preparing.is_some() {
                text("请稍候").font(t.ty_caption).color(t.text_muted)
            } else {
                pill_secondary_btn(
                    format!("acp-reg-install-{id}"),
                    label,
                    None,
                    false,
                    t,
                    move |s| s.wizard_pick_registry_entry(&id),
                )
            });
    }
    let reg_id = entry.id.clone();
    let reg_id_pick = entry.id.clone();
    let reg_name = entry.name.clone();
    let installed_iid = entry.installed_instance_id.clone();

    let right = if busy {
        text("处理中…").font(t.ty_caption).color(t.text_muted)
    } else if entry.distribution_kind == AcpDistributionKind::Unsupported {
        text("暂不支持").font(t.ty_small).color(t.text_muted)
    } else if let Some(iid) = installed_iid {
        let iid_uninst = iid.clone();
        let mut r = row().gap(6.0).center_y();
        if entry.update_available {
            let iid_upd = iid.clone();
            r = r.child(pill_primary_btn(
                format!("acp-reg-update-{}", entry.id),
                "更新",
                t,
                move |s| {
                    s.install_acp_registry_entry(
                        &reg_id,
                        Some(reg_name.clone()),
                        Some(iid_upd.clone()),
                    )
                },
            ));
        } else {
            r = r.child(status_dot_label(
                Some(t.success),
                "已安装",
                t.text_secondary,
                t,
            ));
        }
        r.child(quiet_text_btn(
            format!("acp-reg-uninstall-{}", entry.id),
            "卸载",
            t.danger,
            t,
            move |s| s.uninstall_acp_registry_entry(&iid_uninst),
        ))
    } else {
        pill_secondary_btn(
            format!("acp-reg-install-{}", entry.id),
            "安装",
            Some(&icons::DOWNLOAD),
            false,
            t,
            move |s| s.install_acp_registry_entry(&reg_id, Some(reg_name.clone()), None),
        )
    };

    let interactive = !busy && entry.distribution_kind != AcpDistributionKind::Unsupported;
    let base_row = row()
        .key(format!("acp-registry-row-{}", entry.id))
        .w_full()
        .min_h(48.0)
        .px(6.0)
        .py(8.0)
        .gap(12.0)
        .radius(8.0)
        .center_y()
        .child(left)
        .child(right);
    if interactive {
        instant_interactive(
            base_row
                .role("button")
                .cursor(cursor)
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| s.wizard_pick_registry_entry(&reg_id_pick)),
        )
    } else {
        base_row
    }
}

// ---------------------------------------------------------------------------
// Shared Helpers (Env KV Row + Probe Result Strip)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_env_kv_row(
    prefix: &'static str,
    idx: usize,
    kv: &SecretKvRow,
    t: &PigcodeTheme,
    key_edit_fn: fn(&mut DesktopState, usize) -> &mut rune::TextEdit,
    val_edit_fn: fn(&mut DesktopState, usize) -> &mut rune::TextEdit,
    toggle_secret_fn: fn(&mut DesktopState, u64),
    toggle_clear_fn: fn(&mut DesktopState, u64),
    remove_fn: fn(&mut DesktopState, u64),
) -> El {
    let row_id = kv.id;
    let secret = kv.agent_secret();
    let clear_flag = kv.clear_existing_secret;
    let val_placeholder = if secret && kv.has_existing_secret {
        if clear_flag {
            "保存时将清除已加密密钥"
        } else {
            "已加密保存（留空保留原值）"
        }
    } else if secret {
        "密钥值（使用 local:v1: 加密）"
    } else {
        "值"
    };

    let val_input = if secret {
        settings_secure_field_input(
            None,
            8.0,
            &kv.value_edit,
            "变量值",
            val_placeholder,
            t,
            move |s| val_edit_fn(s, idx),
        )
        .key(format!("{prefix}-val-{row_id}-sec"))
    } else {
        settings_field_input(
            None,
            8.0,
            &kv.value_edit,
            "变量值",
            val_placeholder,
            t,
            move |s| val_edit_fn(s, idx),
        )
        .key(format!("{prefix}-val-{row_id}-plain"))
    };

    let mut r = row()
        .key(format!("{prefix}-row-{row_id}"))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(settings_field_input(
            Some(150.0),
            8.0,
            &kv.key_edit,
            "变量名",
            "KEY",
            t,
            move |s| key_edit_fn(s, idx),
        ))
        .child(val_input)
        .child(if kv.agent_credential_name() {
            text("自动加密").font(t.ty_caption).color(t.text_secondary)
        } else {
            pill_secondary_btn(
                format!("{prefix}-secret-{row_id}"),
                "密钥",
                None,
                secret,
                t,
                move |s| toggle_secret_fn(s, row_id),
            )
        });

    if secret && kv.has_existing_secret {
        r = r.child(quiet_text_btn(
            format!("{prefix}-clear-{row_id}"),
            if clear_flag { "撤销清除" } else { "清除" },
            if clear_flag { t.warning } else { t.danger },
            t,
            move |s| toggle_clear_fn(s, row_id),
        ));
    }

    r.child(instant_interactive(
        el().key(format!("{prefix}-rm-{row_id}"))
            .role("button")
            .label("移除环境变量")
            .cursor(t.interactive_cursor())
            .size(28.0, 28.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| remove_fn(s, row_id))
            .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
    ))
}

fn build_probe_result_strip(
    key_suffix: &str,
    probe: &AcpProbeResult,
    is_draft: bool,
    t: &PigcodeTheme,
) -> El {
    let mut strip = col()
        .key(format!("agent-probe-result-{key_suffix}"))
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(5.0)
        .radius(8.0)
        .fill(t.field_bg);

    if probe.ok {
        let mut head = row()
            .gap(6.0)
            .center_y()
            .flex_wrap()
            .child(status_dot_label(
                Some(t.success),
                format!("握手通过 · {}ms", probe.latency_ms),
                t.success,
                t,
            ));
        if let Some(name) = &probe.agent_name {
            let label = match probe
                .agent_version
                .as_deref()
                .and_then(format_display_version)
            {
                Some(ver) => format!("{name} {ver}"),
                None => name.clone(),
            };
            head = head.child(quiet_badge(label, t.text_secondary, t));
        }
        if let Some(pv) = &probe.protocol_version {
            head = head.child(quiet_badge(format!("协议 {pv}"), t.text_muted, t));
        }
        for cap in probe_capability_badges(probe) {
            head = head.child(quiet_badge(cap, t.text_muted, t));
        }
        strip = strip.child(head);
        if is_draft && !probe.auth_methods.is_empty() {
            let names: Vec<&str> = probe.auth_methods.iter().map(|m| m.name.as_str()).collect();
            strip = strip.child(
                text(format!("支持的认证方式：{}", names.join(" · ")))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .wrap(),
            );
        }
    } else {
        strip = strip.child(status_dot_label(
            Some(t.danger),
            format!(
                "探测失败：{}",
                probe.error.as_deref().unwrap_or("无法建立连接")
            ),
            t.danger,
            t,
        ));
        if let Some(stderr) = probe
            .stderr_tail
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            strip = strip.child(
                text(stderr.to_owned())
                    .font(t.ty_mono)
                    .color(t.text_muted)
                    .wrap(),
            );
        }
    }

    strip
}

fn probe_capability_badges(probe: &AcpProbeResult) -> Vec<&'static str> {
    let mut caps = Vec::new();
    if probe.capabilities.load_session {
        caps.push("会话加载");
    }
    if probe.capabilities.resume_session {
        caps.push("会话恢复");
    }
    if probe.capabilities.mcp_http {
        caps.push("HTTP MCP");
    }
    if probe.capabilities.mcp_sse {
        caps.push("SSE MCP");
    }
    if probe.capabilities.image_prompt {
        caps.push("图片输入");
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn wizard_progress_keeps_long_names_on_one_line_and_locks_during_login() {
        let mut state = DesktopState::default();
        crate::scene_wizard_step2_identity_dark(&mut state);
        let name = "Antigravity · 设计团队的工作实例，包含很长的名称和标点".repeat(3);
        state
            .settings
            .new_instance_draft
            .display_name_edit
            .replace_text(&name);
        let mut rt = Runtime::new(state, crate::view, (960.0, 620.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.settle_all();
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            rt.settle_all();
            rt.frame(0.0);
        };
        assert!(rt.find("wizard-custom-id-toggle").is_none());
        assert!(rt.find("wizard-custom-id-input").is_some());
        tap(&mut rt, "wizard-next-btn");
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::AuthConfig
        );
        let (bar, _) = rt.presented("wizard-breadcrumb").unwrap();
        assert!(bar[3] <= 41.0, "{bar:?}");
        tap(&mut rt, "wizard-crumb-1");
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::Identity
        );
        assert_eq!(
            rt.state.settings.new_instance_draft.display_name_edit.text,
            name
        );

        rt.update(|s, _| s.settings.add_agent_wizard.step = AddAgentWizardStep::Authenticate);
        rt.frame(0.1);
        rt.settle_all();
        rt.frame(0.0);
        let (bar, _) = rt.presented("wizard-breadcrumb").unwrap();
        assert!(bar[3] <= 41.0, "{bar:?}");
        let (last, _) = rt.presented("wizard-crumb-3").unwrap();
        assert!(last[0] + last[2] <= bar[0] + bar[2] - 16.0, "{last:?}");
        tap(&mut rt, "wizard-crumb-1");
        assert_eq!(
            rt.state.settings.add_agent_wizard.step,
            AddAgentWizardStep::Authenticate
        );
    }

    #[test]
    fn compact_settings_version_menu_stays_with_its_trigger_when_resized() {
        let mut state = DesktopState::default();
        crate::scene_version_control_picker_light(&mut state);
        let mut rt = Runtime::new(state, crate::view, (1360.0, 860.0), Env::new(false, 1.0));
        for width in [1360.0, 1006.0, 960.0] {
            rt.set_viewport((width, 620.0), 1.0);
            for _ in 0..4 {
                rt.frame(0.1);
            }
            rt.settle_all();
            rt.frame(0.0);
            for key in [
                "agent-version-picker-popover",
                "agent-version-picker-trigger",
            ] {
                let (rect, _) = rt.presented(key).unwrap();
                assert!(
                    rect[1] > 0.0 && rect[1] + rect[3] <= 620.0,
                    "{key} {rect:?} at {width}"
                );
            }
        }
    }

    #[test]
    fn compact_settings_dialog_keeps_wizard_actions_visible() {
        for (width, height) in [(960.0, 620.0), (1120.0, 740.0), (1360.0, 860.0)] {
            let mut state = DesktopState::default();
            crate::scene_m3_settings_custom_acp_light(&mut state);
            let mut rt = Runtime::new(state, crate::view, (width, height), Env::new(false, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            let (early_panel, _) = rt.presented("add-agent-wizard-modal").unwrap();
            rt.settle_all();
            rt.frame(0.0);
            let (panel, _) = rt.presented("add-agent-wizard-modal").unwrap();
            assert!(early_panel[1] >= 23.5, "{early_panel:?}");
            let (header, _) = rt.presented("add-agent-wizard-header").unwrap();
            let (footer, _) = rt.presented("add-agent-wizard-footer").unwrap();
            assert!(
                panel[1] >= 23.5 && panel[1] + panel[3] <= height - 23.5,
                "{panel:?}"
            );
            assert!(header[1] >= panel[1] - 0.5);
            assert!(
                footer[1] + footer[3] <= panel[1] + panel[3] + 0.5,
                "{footer:?}"
            );
            assert!(footer[1] - header[1] - header[3] > 200.0);
            for key in ["custom-acp-probe", "custom-acp-save", "custom-acp-feedback"] {
                let (button, _) = rt.presented(key).unwrap();
                assert!(
                    button[1] >= footer[1] && button[1] + button[3] <= footer[1] + footer[3],
                    "{key} {button:?}"
                );
            }
            assert!(rt.find("new-instance-provider-bar").is_none());
            let (x, y) = rt.find("wizard-more-sources-toggle").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            assert!(!rt.state.settings.add_agent_wizard.more_sources_open);
            assert!(rt.find("new-instance-provider-bar").is_some());
            assert_eq!(rt.state.settings.custom_acp.command_edit.text, "npx");
        }
    }
}

mod add;
