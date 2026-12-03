//! Upgraded `Settings → Agent` view strictly following `agents/desktop-settings-style.md` (RFC 04 U10):
//! - Group 1: `已配置的 Agent` (live availability dot, negotiated capability badges, `探测` / `配置` / `删除` for non-builtin).
//! - Flat modal `+ 自定义 ACP` editor (command, args, plain + secret env rows, `authMethodId`, `liveOnly`, live pre-save `探测连接`).
//! - Selected Agent's `可用模型` & `启动与凭据` flat hairline rows.
//! - Group 3: `ACP 官方目录（Registry）` (search + refresh + platform distribution badges + `安装`/`更新`/`卸载`).

use pigcode_protocol::{AcpDistributionKind, AcpProbeResult, AcpRegistryEntry};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextInput, popover, scrim};

use crate::state::{DesktopState, SecretKvRow};
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, mount_settings_modal, pill_primary_btn, pill_secondary_btn, quiet_badge,
    quiet_text_btn, section_header, settings_field_input, settings_flat_row, settings_group_header,
    status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

const ACP_PRESETS: &[(&str, &str)] = &[
    ("codex-acp", "Codex (ACP)"),
    ("gemini-acp", "Gemini CLI (ACP)"),
    ("opencode-acp", "OpenCode (ACP)"),
    ("claude-acp", "Claude Code (ACP)"),
    ("goose-acp", "Goose (ACP)"),
    ("kiro-acp", "Kiro (ACP)"),
];

pub fn build_agents_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();

    let header_actions = row()
        .gap(8.0)
        .center_y()
        .child(pill_secondary_btn(
            "settings-agents-rescan",
            "重新扫描",
            Some(&icons::REFRESH),
            false,
            t,
            |s| s.refresh_settings_agents(),
        ))
        .child(pill_primary_btn(
            "settings-add-custom-acp",
            "+ 自定义 ACP",
            t,
            |s| s.open_custom_acp_create(),
        ));

    let add_preset_btn = pill_secondary_btn(
        "settings-add-agent",
        "快速预设",
        Some(&icons::PLUS),
        state.settings.add_agent_menu_open,
        t,
        |s| {
            s.settings.add_agent_menu_open = !s.settings.add_agent_menu_open;
        },
    );

    if state.settings.add_agent_menu_open {
        let mut menu_col = col()
            .key("settings-add-agent-popover")
            .w(196.0)
            .padding(6.0)
            .gap(2.0);
        for &(preset_id, display_name) in ACP_PRESETS {
            menu_col = menu_col.child(instant_interactive(
                row()
                    .key(format!("add-acp-preset-{preset_id}"))
                    .role("button")
                    .cursor(cursor)
                    .w_full()
                    .h(30.0)
                    .px(10.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.add_acp_preset_agent(preset_id, display_name);
                    })
                    .child(icons::agent_brand_icon(
                        "acp",
                        Some(preset_id),
                        display_name,
                        15.0,
                        t,
                    ))
                    .child(
                        text(display_name)
                            .font(t.ty_ui)
                            .color(t.text_primary)
                            .grow(1.0),
                    ),
            ));
        }
        layer.push(scrim("settings-add-agent-scrim", |s: &mut DesktopState| {
            s.settings.add_agent_menu_open = false;
        }));
        let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "settings-add-agent",
            Placement::BottomEnd,
            6.0,
        ));
    }

    if state.settings.custom_acp.open {
        mount_custom_acp_modal(state, t, layer);
    }

    // Group 1: Configured Agents (flat hairline list, zero outer card box).
    let mut agents_group = col()
        .key("settings-agents-card")
        .w_full()
        .child(settings_group_header(
            "已配置的 Agent",
            Some(add_preset_btn),
            t,
        ));

    if state.settings.agents.is_empty() {
        agents_group = agents_group.child(
            row()
                .key("settings-agent-empty")
                .w_full()
                .py(18.0)
                .gap(12.0)
                .center_y()
                .child(icon(&icons::BOT, 18.0).color(t.text_muted))
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("正在检测本机 Agent…")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(
                            text(
                                "点击右上角「重新扫描」、「+ 自定义 ACP」或从下方官方目录一键安装",
                            )
                            .font(t.ty_caption)
                            .color(t.text_muted),
                        ),
                ),
        );
    } else {
        let mut list_col = col().key("settings-agent-list").w_full().py(4.0).gap(2.0);
        for (idx, agent) in state.settings.agents.iter().enumerate() {
            if idx > 0 {
                list_col = list_col.child(hairline(t.hairline).w_full());
            }
            let selected = state.settings.selected_agent_idx == idx;
            let is_builtin = matches!(agent.id.as_str(), "claude" | "claude-default");
            let is_acp = agent.agent_id == "acp";
            let probing = state.settings.agent_probing_ids.contains(&agent.id);
            let probe = state.settings.agent_probes.get(&agent.id);

            let status_dot = if probing {
                t.warning
            } else if let Some(p) = probe {
                if p.ok { t.success } else { t.danger }
            } else if agent.installed {
                t.success
            } else {
                t.text_muted.alpha(0.55)
            };
            let status_label = if probing {
                "正在探测…".to_owned()
            } else if let Some(p) = probe {
                if p.ok {
                    format!("握手就绪 · {}ms", p.latency_ms)
                } else {
                    "探测失败".to_owned()
                }
            } else if agent.installed {
                "已检测到".to_owned()
            } else {
                "未安装".to_owned()
            };

            let mut badges = row()
                .gap(5.0)
                .center_y()
                .flex_wrap()
                .child(
                    text(agent.name.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(quiet_badge(
                    if is_builtin { "内置" } else { "ACP" },
                    t.text_secondary,
                    t,
                ));

            if let Some(p) = probe.filter(|p| p.ok) {
                for cap in probe_capability_badges(p) {
                    badges = badges.child(quiet_badge(cap, t.text_muted, t));
                }
            }

            let mut sub_row = row().gap(8.0).center_y().child(status_dot_label(
                Some(status_dot),
                status_label,
                t.text_muted,
                t,
            ));
            if let Some(mid) = &agent.default_model_id {
                sub_row = sub_row.child(
                    text(format!("默认模型：{mid}"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }

            let probe_id = agent.id.clone();
            let cfg_id = agent.id.clone();
            let del_id = agent.id.clone();

            let mut actions = row().gap(4.0).center_y();
            if is_acp {
                actions = actions
                    .child(quiet_text_btn(
                        format!("agent-probe-{}", agent.id),
                        if probing { "探测中…" } else { "探测" },
                        t.text_secondary,
                        t,
                        move |s| s.probe_agent_instance(&probe_id),
                    ))
                    .child(quiet_text_btn(
                        format!("agent-config-{}", agent.id),
                        "配置",
                        t.text_secondary,
                        t,
                        move |s| s.open_custom_acp_edit(&cfg_id),
                    ));
            }
            if !is_builtin {
                actions = actions.child(quiet_text_btn(
                    format!("agent-delete-{}", agent.id),
                    "删除",
                    t.danger,
                    t,
                    move |s| s.delete_agent_instance(&del_id, false),
                ));
            }
            actions = actions.child(
                Switch::new(agent.enabled)
                    .flat()
                    .label(format!("启用 {}", agent.name))
                    .hide_label()
                    .on_toggle(move |s: &mut DesktopState| {
                        if let Some(a) = s.settings.agents.get_mut(idx) {
                            a.enabled = !a.enabled;
                        }
                    })
                    .build(&t.kit),
            );

            let mut row_el = row()
                .key(format!("settings-agent-row-{}", agent.id))
                .role("button")
                .cursor(cursor)
                .w_full()
                .min_h(56.0)
                .px(8.0)
                .py(10.0)
                .gap(12.0)
                .center_y()
                .radius(8.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.settings.selected_agent_idx = idx;
                    if let Some(a) = s.settings.agents.get(idx) {
                        s.settings.agent_binary_edit.replace_text(&a.binary_path);
                    }
                })
                .child(icons::agent_brand_icon(
                    &agent.agent_id,
                    Some(&agent.id),
                    &agent.name,
                    18.0,
                    t,
                ))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(3.0)
                        .child(badges)
                        .child(sub_row),
                )
                .child(actions);

            if !selected {
                row_el = row_el.hover(t.hover);
            }
            list_col = list_col.child(instant_interactive(row_el));

            if let Some(p) = probe {
                list_col = list_col.child(build_probe_result_strip(&agent.id, p, false, t));
            }
        }
        agents_group = agents_group.child(list_col);
    }

    let mut page = col()
        .key("settings-agents-page")
        .w_full()
        .gap(22.0)
        .child(section_header(
            "Agent",
            "管理当前主机上已安装的代码 Agent、自定义 ACP 与官方 ACP 目录",
            Some(header_actions),
            t,
        ))
        .child(agents_group)
        // Group 2: Official ACP Registry right below configured agents so one-click installs are immediately discoverable.
        .child(build_acp_registry_group(state, t));

    // Group 3: Selected Agent Models + Startup Credentials (flat hairline rows).
    if !state.settings.agents.is_empty() {
        let agent_idx = state
            .settings
            .selected_agent_idx
            .min(state.settings.agents.len().saturating_sub(1));
        let agent = &state.settings.agents[agent_idx];

        let status_badge = status_dot_label(
            Some(if agent.installed {
                t.success
            } else {
                t.text_muted.alpha(0.55)
            }),
            if agent.installed {
                "已检测到"
            } else {
                "未安装"
            },
            t.text_secondary,
            t,
        );

        let mut models_group =
            col()
                .key("settings-agent-detail")
                .w_full()
                .child(settings_group_header(
                    format!("{} · 可用模型", agent.name),
                    Some(status_badge),
                    t,
                ));

        if let Some(hint) = &agent.install_hint {
            models_group = models_group.child(
                el().w_full()
                    .mt(10.0)
                    .mb(4.0)
                    .px(12.0)
                    .py(9.0)
                    .radius(10.0)
                    .fill(t.field_bg)
                    .child(
                        text(hint.clone())
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );
        }

        let mut models_list = col()
            .key(format!("settings-agent-models-{}", agent.id))
            .w_full()
            .max_h(220.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        if agent.models.is_empty() {
            models_list = models_list.child(
                el().w_full().py(14.0).child(
                    text("尚未发现内置模型，可在下方添加自定义模型 ID")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for (m_idx, m) in agent.models.iter().enumerate() {
                if m_idx > 0 {
                    models_list = models_list.child(hairline(t.hairline).w_full());
                }
                let mid_for_default = m.id.clone();
                let mut m_row = row()
                    .key(format!("agent-{agent_idx}-model-{m_idx}"))
                    .role("button")
                    .cursor(cursor)
                    .w_full()
                    .min_h(44.0)
                    .py(8.0)
                    .gap(10.0)
                    .center_y()
                    .radius(6.0)
                    .on_press(move |s: &mut DesktopState| {
                        s.set_selected_agent_default_model(&mid_for_default);
                    })
                    .child(
                        text(m.display_name.clone())
                            .font(if m.is_default {
                                t.ty_ui_medium
                            } else {
                                t.ty_ui
                            })
                            .color(t.text_primary)
                            .grow(1.0),
                    )
                    .children(
                        m.is_default
                            .then(|| quiet_badge("默认", t.text_secondary, t)),
                    )
                    .child(
                        Switch::new(m.enabled)
                            .flat()
                            .label(format!("启用模型 {}", m.id))
                            .hide_label()
                            .on_toggle(move |s: &mut DesktopState| {
                                if let Some(a) = s.settings.agents.get_mut(agent_idx)
                                    && let Some(model) = a.models.get_mut(m_idx)
                                {
                                    model.enabled = !model.enabled;
                                }
                            })
                            .build(&t.kit),
                    );
                if !m.is_default {
                    m_row = m_row.hover(t.hover);
                }
                models_list = models_list.child(instant_interactive(m_row));
            }
        }

        let add_model_control = row()
            .gap(8.0)
            .center_y()
            .child(settings_field_input(
                Some(220.0),
                16.0,
                &state.settings.new_model_edit,
                "自定义模型 ID",
                "例如 claude-sonnet-4-6",
                t,
                |s| &mut s.settings.new_model_edit,
            ))
            .child(pill_primary_btn(
                "settings-add-model-btn",
                "添加",
                t,
                |s| {
                    let id = s.settings.new_model_edit.text.trim().to_owned();
                    if id.is_empty() {
                        return;
                    }
                    s.settings.new_model_edit.replace_text("");
                    s.save_selected_agent_config(Some(id));
                },
            ));

        models_group = models_group
            .child(models_list)
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "添加自定义模型",
                "点击上方模型行可设为默认，也可手动添加自定义模型 ID",
                add_model_control,
                t,
            ));

        let startup_group = col()
            .w_full()
            .child(settings_group_header(
                "启动与凭据",
                Some(
                    text(format!("配置目录：{}", agent.config_dir))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
                t,
            ))
            .child(settings_flat_row(
                "可执行路径",
                "指定 CLI 可执行文件名或绝对路径，留空则使用默认路径",
                settings_field_input(
                    Some(260.0),
                    10.0,
                    &state.settings.agent_binary_edit,
                    "可执行路径",
                    agent.binary_path.clone(),
                    t,
                    |s| &mut s.settings.agent_binary_edit,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "API Key",
                "可选：使用 local:v1: 本机密钥加密保存，不以明文落盘",
                settings_field_input(
                    Some(260.0),
                    10.0,
                    &state.settings.agent_api_key_edit,
                    "API Key",
                    "粘贴 API Key（可选）",
                    t,
                    |s| &mut s.settings.agent_api_key_edit,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(
                row()
                    .w_full()
                    .pt(12.0)
                    .justify_end()
                    .child(pill_primary_btn(
                        "settings-save-agent-btn",
                        "保存配置",
                        t,
                        |s| s.save_selected_agent_config(None),
                    )),
            );

        page = page.child(models_group).child(startup_group);
    }

    page
}

fn build_acp_registry_group(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut header_right = row().gap(8.0).center_y();
    if let Some(plat) = &state.settings.acp_registry_host_platform {
        header_right = header_right.child(quiet_badge(plat.clone(), t.text_muted, t));
    }
    if state.settings.acp_registry_from_cache {
        header_right = header_right.child(quiet_badge("离线缓存", t.warning, t));
    }
    header_right = header_right.child(pill_secondary_btn(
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

    let search_bar = el()
        .w_full()
        .mt(10.0)
        .mb(6.0)
        .h(32.0)
        .px(10.0)
        .radius(16.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&state.settings.acp_registry_search_edit)
                .plain()
                .label("搜索 ACP 官方目录")
                .placeholder("按名称、ID 或说明筛选官方 ACP 目录…")
                .leading_icon(&icons::SEARCH)
                .text_style(t.ty_caption)
                .height(26.0)
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.settings.acp_registry_search_edit)
                .build(&t.kit),
        );

    let mut group = col()
        .key("settings-acp-registry-group")
        .w_full()
        .child(settings_group_header(
            "ACP 官方目录（Registry）",
            Some(header_right),
            t,
        ))
        .child(search_bar);

    if let Some(warn_msg) = &state.settings.acp_registry_warning {
        group = group.child(
            row()
                .w_full()
                .py(6.0)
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

    let query = state
        .settings
        .acp_registry_search_edit
        .text
        .trim()
        .to_ascii_lowercase();
    let entries: Vec<&AcpRegistryEntry> = state
        .settings
        .acp_registry_entries
        .iter()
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
            "点击右上角「刷新」加载官方 ACP Registry 目录，支持 binary（SHA-256 校验）/ npx / uvx 一键安装"
        } else {
            "没有匹配搜索条件的官方 ACP 目录条目"
        };
        group = group.child(
            el().w_full()
                .py(16.0)
                .child(text(msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for (idx, entry) in entries.iter().enumerate() {
            if idx > 0 {
                group = group.child(hairline(t.hairline).w_full());
            }
            group = group.child(build_acp_registry_row(entry, state, t));
        }
    }

    group
}

fn build_acp_registry_row(entry: &AcpRegistryEntry, state: &DesktopState, t: &PigcodeTheme) -> El {
    let dist_label = match entry.distribution_kind {
        AcpDistributionKind::Binary => "binary",
        AcpDistributionKind::Npx => "npx",
        AcpDistributionKind::Uvx => "uvx",
        AcpDistributionKind::Unsupported => "不支持当前平台",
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
        .child(
            text(entry.name.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        )
        .child(
            text(format!("v{}", entry.version))
                .font(t.ty_small)
                .color(t.text_muted),
        )
        .child(quiet_badge(dist_label, dist_color, t));

    if let Some(inst_ver) = &entry.installed_version {
        title_line = title_line.child(quiet_badge(format!("已安装 v{inst_ver}"), t.text_muted, t));
    }

    let left = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line)
        .child(
            text(entry.description.clone())
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        );

    let reg_id = entry.id.clone();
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

    row()
        .key(format!("acp-registry-row-{}", entry.id))
        .w_full()
        .min_h(56.0)
        .py(11.0)
        .gap(16.0)
        .center_y()
        .child(left)
        .child(right)
}

fn mount_custom_acp_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let draft = &state.settings.custom_acp;
    let is_edit = draft.editing_instance_id.is_some();
    let title = if is_edit {
        "配置自定义 ACP Agent"
    } else {
        "添加自定义 ACP Agent"
    };

    let mut env_section = col().w_full().pt(8.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("启动环境变量（Env）")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(quiet_text_btn(
                "custom-acp-add-env",
                "+ 添加变量",
                t.text_secondary,
                t,
                |s| s.add_custom_acp_env_row(),
            )),
    );

    for (idx, kv) in draft.env_rows.iter().enumerate() {
        env_section = env_section.child(build_custom_acp_env_row(idx, kv, t));
    }

    let modal_header = col()
        .w_full()
        .px(22.0)
        .pt(18.0)
        .child(
            row()
                .w_full()
                .center_y()
                .pb(12.0)
                .child(
                    text(title)
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(quiet_text_btn(
                    "custom-acp-close",
                    "关闭",
                    t.text_muted,
                    t,
                    |s| s.close_custom_acp_editor(),
                )),
        )
        .child(hairline(t.hairline).w_full());

    let mut form_body = col()
        .key("custom-acp-modal-scroll")
        .w_full()
        .max_h(580.0)
        .px(22.0)
        .py(8.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(settings_flat_row(
            "显示名称",
            "在会话选择器与设置中展示的 Agent 名称",
            settings_field_input(
                Some(290.0),
                10.0,
                &draft.display_name_edit,
                "显示名称",
                "例如 My Custom ACP",
                t,
                |s| &mut s.settings.custom_acp.display_name_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动命令",
            "可执行文件名（PATH）或绝对路径",
            settings_field_input(
                Some(290.0),
                10.0,
                &draft.command_edit,
                "启动命令",
                "例如 npx 或 /usr/local/bin/my-acp",
                t,
                |s| &mut s.settings.custom_acp.command_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数",
            "空格分隔，含空格的参数使用双引号",
            settings_field_input(
                Some(290.0),
                10.0,
                &draft.args_edit,
                "启动参数",
                "-y @agentclientprotocol/claude-agent-acp",
                t,
                |s| &mut s.settings.custom_acp.args_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "认证方式 ID（可选）",
            "ACP initialize 返回的 authMethodId，可在探测后直接点击填入",
            settings_field_input(
                Some(290.0),
                10.0,
                &draft.auth_method_edit,
                "authMethodId",
                "留空使用默认认证",
                t,
                |s| &mut s.settings.custom_acp.auth_method_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "仅实时模式（liveOnly）",
            "跳过历史 session/load，始终以全新会话连接",
            Switch::new(draft.live_only)
                .flat()
                .label("仅实时模式")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.custom_acp.live_only = !s.settings.custom_acp.live_only;
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(env_section);

    if let Some(err) = &draft.error {
        form_body = form_body.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.5).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    if let Some(probe) = &draft.probe_result {
        form_body = form_body
            .child(hairline(t.hairline).w_full().mt(6.0))
            .child(build_probe_result_strip("draft", probe, true, t));
    }

    let footer = col()
        .w_full()
        .px(22.0)
        .pb(18.0)
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .pt(14.0)
                .gap(8.0)
                .center_y()
                .child(pill_secondary_btn(
                    "custom-acp-probe-btn",
                    if draft.probing {
                        "探测中…"
                    } else {
                        "探测连接"
                    },
                    Some(&icons::REFRESH),
                    false,
                    t,
                    |s| s.probe_custom_acp_draft(),
                ))
                .child(el().grow(1.0))
                .child(quiet_text_btn(
                    "custom-acp-cancel",
                    "取消",
                    t.text_secondary,
                    t,
                    |s| s.close_custom_acp_editor(),
                ))
                .child(pill_primary_btn(
                    "custom-acp-save-btn",
                    "保存 Agent",
                    t,
                    |s| s.save_custom_acp_draft(),
                )),
        );

    let modal_shell = col()
        .w_full()
        .child(modal_header)
        .child(form_body)
        .child(footer);

    let is_dirty = !draft.display_name_edit.text.trim().is_empty()
        || !draft.command_edit.text.trim().is_empty();
    mount_settings_modal(
        "settings-custom-acp-modal",
        600.0,
        !is_dirty,
        |s| s.close_custom_acp_editor(),
        modal_shell,
        t,
        layer,
    );
}

fn build_custom_acp_env_row(idx: usize, kv: &SecretKvRow, t: &PigcodeTheme) -> El {
    let row_id = kv.id;
    let clearing = kv.clear_existing_secret && kv.value_edit.text.trim().is_empty();
    let value_placeholder = if kv.has_existing_secret {
        if clearing {
            "保存后将清除此密钥"
        } else {
            "已密封（留空保留，输入新值更新）"
        }
    } else if kv.is_secret {
        "输入敏感值（local:v1: 密封）"
    } else {
        "普通环境变量值"
    };

    let mut secret_pill = el()
        .key(format!("custom-acp-env-secret-{row_id}"))
        .role("button")
        .cursor(t.interactive_cursor())
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .center()
        .fill(if kv.is_secret {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .border(0.5, t.control_border)
        .on_press(move |s: &mut DesktopState| s.toggle_custom_acp_env_secret(row_id))
        .child(
            text(if kv.is_secret { "密钥 ✓" } else { "密钥" })
                .font(t.ty_small)
                .color(if kv.is_secret {
                    t.text_primary
                } else {
                    t.text_muted
                }),
        );
    if !kv.is_secret {
        secret_pill = secret_pill.hover(t.hover);
    }
    secret_pill = instant_interactive(secret_pill);

    let mut r = row()
        .key(format!("custom-acp-env-row-{row_id}"))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(settings_field_input(
            Some(156.0),
            8.0,
            &kv.key_edit,
            "变量名",
            "OPENAI_API_KEY",
            t,
            move |s| &mut s.settings.custom_acp.env_rows[idx].key_edit,
        ))
        .child(settings_field_input(
            None,
            8.0,
            &kv.value_edit,
            "变量值",
            value_placeholder,
            t,
            move |s| &mut s.settings.custom_acp.env_rows[idx].value_edit,
        ))
        .child(secret_pill);

    if kv.has_existing_secret {
        r = r.child(quiet_text_btn(
            format!("custom-acp-env-clear-{row_id}"),
            if clearing { "撤销清空" } else { "清空" },
            t.warning,
            t,
            move |s| s.toggle_custom_acp_env_clear_secret(row_id),
        ));
    }

    r.child(instant_interactive(
        el().key(format!("custom-acp-env-del-{row_id}"))
            .role("button")
            .label("移除环境变量")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| s.remove_custom_acp_env_row(row_id))
            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
    ))
}

fn build_probe_result_strip(
    id: &str,
    probe: &AcpProbeResult,
    interactive_auth: bool,
    t: &PigcodeTheme,
) -> El {
    let mut inner = col()
        .key(format!("agent-probe-result-{id}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(6.0);

    if probe.ok {
        let name = match (&probe.agent_name, &probe.agent_version) {
            (Some(n), Some(v)) => format!("{n} v{v}"),
            (Some(n), None) => n.clone(),
            _ => "ACP 握手通过".into(),
        };
        let proto = probe
            .protocol_version
            .as_deref()
            .map(|v| format!(" · 协议 v{v}"))
            .unwrap_or_default();
        inner = inner.child(status_dot_label(
            Some(t.success),
            format!("{name}{proto} · {}ms", probe.latency_ms),
            t.text_primary,
            t,
        ));

        let caps = probe_capability_badges(probe);
        if !caps.is_empty() {
            let mut cap_row = row().gap(5.0).flex_wrap();
            for cap in caps {
                cap_row = cap_row.child(quiet_badge(cap, t.text_secondary, t));
            }
            inner = inner.child(cap_row);
        }

        if !probe.auth_methods.is_empty() {
            let mut auth_row = row()
                .gap(6.0)
                .center_y()
                .flex_wrap()
                .child(text("认证方式：").font(t.ty_small).color(t.text_muted));
            for method in &probe.auth_methods {
                let mid = method.id.clone();
                if interactive_auth {
                    auth_row = auth_row.child(instant_interactive(
                        el().key(format!("probe-auth-{id}-{}", method.id))
                            .role("button")
                            .cursor(t.interactive_cursor())
                            .px(8.0)
                            .py(2.0)
                            .radius(6.0)
                            .fill(t.field_bg)
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.settings.custom_acp.auth_method_edit.replace_text(&mid);
                            })
                            .child(
                                text(format!("{} ({})", method.name, method.id))
                                    .font(t.ty_small)
                                    .color(t.text_primary),
                            ),
                    ));
                } else {
                    auth_row = auth_row.child(quiet_badge(
                        format!("{} ({})", method.name, method.id),
                        t.text_secondary,
                        t,
                    ));
                }
            }
            inner = inner.child(auth_row);
        }
    } else {
        inner = inner.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(
                    text(
                        probe
                            .error
                            .as_deref()
                            .unwrap_or("ACP initialize 探测失败")
                            .to_owned(),
                    )
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
                ),
        );
    }

    if let Some(stderr) = probe
        .stderr_tail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        inner = inner.child(
            el().w_full()
                .max_h(110.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.field_bg)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(stderr.to_owned())
                        .font(t.ty_mono)
                        .color(t.text_secondary)
                        .wrap_anywhere()
                        .selectable(true),
                ),
        );
    }

    row()
        .w_full()
        .pl(12.0)
        .py(8.0)
        .gap(10.0)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(inner)
}

fn probe_capability_badges(probe: &AcpProbeResult) -> Vec<&'static str> {
    let mut caps = Vec::new();
    if probe.capabilities.mcp_http {
        caps.push("MCP HTTP");
    }
    if probe.capabilities.mcp_sse {
        caps.push("MCP SSE");
    }
    if probe.capabilities.image_prompt {
        caps.push("视觉");
    }
    if probe.capabilities.resume_session {
        caps.push("恢复会话");
    } else if probe.capabilities.load_session {
        caps.push("加载会话");
    }
    caps
}
