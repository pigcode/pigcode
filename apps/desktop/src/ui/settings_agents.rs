//! Focused `Settings → Agent` Master-Detail view (RFC 06 §4.2 + v3.1), strictly following
//! `agents/desktop-settings-style.md`:
//! - Flat hairline layout on unified `content_bg`, zero outer card boxes or nested bordered cards.
//! - Left Master pane (`w(236.0)` + `0.5px` vertical hairline): scrollable `我的 Agent` concrete
//!   instances (zero ghost `ACP Agent`) + pinned `+ 添加 Agent` footer.
//! - Right Detail pane with 2 modes:
//!   1. `Agent(id)` -> header + `使用账号` dropdown (cross-links to `Settings → 账号`) + `外观与标识`
//!      (6-color accents) + T3 `模型管理` (`★` favorite / `👁` hide / inline filter / custom models)
//!      + unified `启动与环境` + collapsible `高级选项`.
//!   2. `AddAgent` -> fixed-`ty_caption` tabs (`推荐与官方目录` | `新建实例 / 自定义 ACP`).

use pigcode_protocol::{
    AccountFamily, AcpDistributionKind, AcpProbeResult, AcpRegistryEntry, AgentAccountBinding,
    AgentAccountKind, AgentInstanceOrigin,
};
use rune::{Color, El, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextInput, popover, scrim};

use crate::state::{
    AGENT_ACCENT_PALETTE, AddAgentTab, AgentConfigItem, AgentPaneSelection, DesktopState,
    NewInstanceKind, SecretKvRow,
};
use crate::state_sync::effort_short_label;
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_badge, quiet_text_btn, settings_field_input, settings_flat_row, settings_group_header,
    settings_secure_field_input, status_dot_label,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

pub fn build_agents_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let left_pane = build_master_pane(state, t);
    let right_content = match &state.settings.agent_pane_selection {
        AgentPaneSelection::Agent(id) => build_agent_detail_pane(state, id, t, layer),
        AgentPaneSelection::AddAgent => build_add_agent_pane(state, t, layer),
    };

    let right_pane = col()
        .key("settings-agents-detail-scroll")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .pl(24.0)
        .pr(6.0)
        .pt(14.0)
        .pb(32.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(right_content);

    let body = row()
        .key("settings-agents-master-detail")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(left_pane)
        .child(el().w(0.5).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    let top_header = row()
        .w_full()
        .pb(14.0)
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(text("Agent").font(t.ty_page_title).color(t.text_primary))
                .child(
                    text("管理已安装的 Agent 实例、模型偏好、默认账号绑定与官方 ACP 目录")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        )
        .child(pill_secondary_btn(
            "settings-agents-rescan",
            "重新扫描",
            Some(&icons::REFRESH),
            false,
            t,
            |s| {
                s.refresh_settings_agents();
                s.refresh_account_pool();
            },
        ));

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
    let sel = &state.settings.agent_pane_selection;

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
                    text("点击下方「+ 添加 Agent」安装或配置")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .wrap(),
                ),
        );
    } else {
        for agent in &state.settings.agents {
            let selected = matches!(sel, AgentPaneSelection::Agent(id) if id == &agent.id);
            agents_scroll = agents_scroll.child(build_master_agent_row(state, agent, selected, t));
        }
    }

    let add_selected = *sel == AgentPaneSelection::AddAgent;
    let mut add_btn = row()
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
        .fill(if add_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.select_agent_pane(AgentPaneSelection::AddAgent);
        })
        .child(icon(&icons::PLUS, 14.0).color(if add_selected {
            t.text_primary
        } else {
            t.text_secondary
        }))
        .child(
            text("添加 Agent")
                .font(t.ty_caption)
                .color(if add_selected {
                    t.text_primary
                } else {
                    t.text_secondary
                }),
        );
    if !add_selected {
        add_btn = add_btn.hover(t.hover).press(t.selected);
    }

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
    let probe = state.settings.agent_probes.get(&agent.id);

    let (status_dot, status_text) = if !agent.enabled {
        (t.text_muted.alpha(0.45), "已停用".to_owned())
    } else if probing {
        (t.warning, "正在探测…".to_owned())
    } else if let Some(p) = probe {
        if p.ok {
            (t.success, format!("就绪 · {}ms", p.latency_ms))
        } else {
            (t.danger, "探测失败".to_owned())
        }
    } else if agent.installed {
        let suffix = agent
            .version
            .as_deref()
            .map(|v| format!("就绪 · v{v}"))
            .unwrap_or_else(|| "就绪".to_owned());
        (t.success, suffix)
    } else {
        (t.text_muted.alpha(0.55), "未安装".to_owned())
    };

    let accent_dot = agent
        .accent_color
        .as_deref()
        .and_then(parse_hex_rgb)
        .map(|(r, g, b)| hex_rgb(r, g, b));

    let mut brand = icons::agent_brand_icon(&agent.agent_id, Some(&agent.id), &agent.name, 16.0, t);
    if !agent.enabled {
        brand = brand.opacity(0.48);
    }

    let mut name_row = row().w_full().min_w(0.0).gap(5.0).center_y().child(
        text(agent.name.clone())
            .font(if selected { t.ty_ui_medium } else { t.ty_ui })
            .color(if agent.enabled {
                t.text_primary
            } else {
                t.text_muted
            })
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if let Some(ac) = accent_dot {
        name_row = name_row.child(el().size(6.0, 6.0).radius(3.0).fill(ac).a11y_hidden());
    }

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
            s.select_agent_pane(AgentPaneSelection::Agent(select_id.clone()));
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
    let is_builtin = matches!(agent.origin, Some(AgentInstanceOrigin::BuiltinDefault))
        || matches!(agent.id.as_str(), "claude" | "claude-default");
    let is_registry =
        matches!(agent.origin, Some(AgentInstanceOrigin::Registry)) || agent.registry_id.is_some();
    let probing = state.settings.agent_probing_ids.contains(&agent.id);
    let probe = state.settings.agent_probes.get(&agent.id);

    let origin_label = match agent.origin {
        Some(AgentInstanceOrigin::BuiltinDefault) => "内置默认",
        Some(AgentInstanceOrigin::AutoDiscovered) => "自动发现",
        Some(AgentInstanceOrigin::Registry) => "官方目录",
        Some(AgentInstanceOrigin::Custom) => "自定义",
        None if is_builtin => "内置默认",
        None => "ACP",
    };

    let (status_dot, status_text) = if !agent.enabled {
        (
            t.text_muted.alpha(0.5),
            "已停用（不在模型选择器中显示）".to_owned(),
        )
    } else if probing {
        (t.warning, "正在探测握手…".to_owned())
    } else if let Some(p) = probe {
        if p.ok {
            (t.success, format!("探测就绪 · {}ms", p.latency_ms))
        } else {
            (t.danger, "探测失败".to_owned())
        }
    } else if agent.installed {
        (
            t.success,
            agent
                .status_message
                .clone()
                .unwrap_or_else(|| "已检测到可执行文件".to_owned()),
        )
    } else {
        (t.text_muted.alpha(0.55), "未安装".to_owned())
    };

    let mut title_badges = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            text(agent.name.clone())
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(quiet_badge(origin_label, t.text_secondary, t));
    if let Some(ver) = &agent.version {
        title_badges = title_badges.child(quiet_badge(format!("v{ver}"), t.text_muted, t));
    }

    let id_probe = agent.id.clone();
    let id_toggle = agent.id.clone();
    let id_delete = agent.id.clone();
    let id_delete_confirm = agent.id.clone();
    let confirming_delete =
        state.settings.pending_confirm_delete_agent_id.as_deref() == Some(agent.id.as_str());

    let mut header_actions = row().gap(8.0).center_y();
    header_actions = header_actions
        .child(pill_secondary_btn(
            "agent-detail-probe",
            if probing { "探测中…" } else { "探测" },
            Some(&icons::REFRESH),
            false,
            t,
            move |s| s.probe_agent_instance(&id_probe),
        ))
        .child(
            Switch::new(agent.enabled)
                .flat()
                .label(format!("启用 {}", agent.name))
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| s.toggle_agent_enabled(&id_toggle))
                .build(&t.kit)
                .key(format!("agent-enable-switch-{}", agent.id)),
        );

    if is_builtin {
        if agent.customized {
            header_actions = header_actions.child(quiet_text_btn(
                format!("agent-reset-{}", agent.id),
                "恢复默认",
                t.text_secondary,
                t,
                move |s| s.reset_or_delete_agent(&id_delete, false),
            ));
        }
    } else if confirming_delete {
        header_actions = header_actions
            .child(pill_primary_btn(
                format!("agent-delete-confirm-{}", agent.id),
                if is_registry {
                    "确认卸载"
                } else {
                    "确认删除"
                },
                t,
                move |s| s.reset_or_delete_agent(&id_delete_confirm, is_registry),
            ))
            .child(quiet_text_btn(
                format!("agent-delete-cancel-{}", agent.id),
                "取消",
                t.text_secondary,
                t,
                |s| s.settings.pending_confirm_delete_agent_id = None,
            ));
    } else {
        header_actions = header_actions.child(quiet_text_btn(
            format!("agent-delete-{}", agent.id),
            if is_registry { "卸载" } else { "删除" },
            t.danger,
            t,
            move |s| {
                s.settings.pending_confirm_delete_agent_id = Some(id_delete.clone());
            },
        ));
    }

    let detail_header = row()
        .key(format!("settings-agent-header-{}", agent.id))
        .w_full()
        .center_y()
        .gap(12.0)
        .child(icons::agent_brand_icon(
            &agent.agent_id,
            Some(&agent.id),
            &agent.name,
            24.0,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(title_badges)
                .child(status_dot_label(
                    Some(status_dot),
                    status_text,
                    t.text_secondary,
                    t,
                )),
        )
        .child(header_actions);

    let mut page = col()
        .key("settings-agent-detail")
        .w_full()
        .gap(20.0)
        .child(detail_header);

    if let Some(p) = probe {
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

    // Section 1: Account Binding (only for Claude & Codex families)
    if let Some(family) = agent.account_family {
        page = page.child(build_agent_account_binding_section(
            state, agent, family, t, layer,
        ));
    }

    // Section 2: Appearance & Identity (display name + 6-color accent dots)
    page = page.child(build_agent_identity_section(state, agent, t, cursor));

    // Section 3: T3-style Model Management (default, ★ favorite, 👁 hide, custom ×, inline add)
    page = page.child(build_agent_models_section(state, agent, t, cursor));

    // Section 4: Unified Launch & Environment + collapsible Advanced Options
    page = page.child(build_agent_launch_section(state, agent, probe, t, cursor));

    page
}

fn build_agent_account_binding_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    family: AccountFamily,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let fam_state = state.settings.account_pool.families.get(&family);
    let active_pool_label = fam_state
        .and_then(|f| {
            f.active_account_id.as_deref().and_then(|aid| {
                f.accounts
                    .iter()
                    .find(|a| a.id == aid)
                    .map(|a| a.label.clone())
            })
        })
        .unwrap_or_else(|| "系统默认".into());

    let current_binding_label = match &agent.account_binding {
        AgentAccountBinding::FollowActive {} => {
            format!("跟随账号池默认（当前：{active_pool_label}）")
        }
        AgentAccountBinding::Pinned { account_id } => fam_state
            .and_then(|f| f.accounts.iter().find(|a| a.id == *account_id))
            .map(|a| a.label.clone())
            .unwrap_or_else(|| format!("固定账号（{account_id}）")),
    };

    let desc = agent
        .auth_summary
        .clone()
        .unwrap_or_else(|| format!("当前生效：{active_pool_label}"));

    let open = state.settings.agent_binding_menu_open;
    let mut trigger = row()
        .key("agent-account-binding-trigger")
        .role("button")
        .label("选择此 Agent 使用的账号")
        .cursor(t.interactive_cursor())
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .fill(if open { t.selected } else { t.content_bg })
        .border(0.5, t.control_border)
        .on_press(|s: &mut DesktopState| {
            s.settings.agent_binding_menu_open = !s.settings.agent_binding_menu_open;
        })
        .child(
            text(current_binding_label)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .max_w(220.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted));
    if !open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }

    if open {
        let inst_id = agent.id.clone();
        let follow_selected = matches!(agent.account_binding, AgentAccountBinding::FollowActive {});
        let mut menu = col()
            .key("agent-account-binding-popover")
            .w(268.0)
            .padding(6.0)
            .gap(2.0);

        let id_follow = inst_id.clone();
        menu = menu.child(build_account_binding_option(
            "agent-bind-follow-active".into(),
            format!("跟随账号池默认（当前：{active_pool_label}）"),
            None,
            follow_selected,
            t,
            move |s| s.set_agent_account_binding(&id_follow, AgentAccountBinding::FollowActive {}),
        ));

        if let Some(f) = fam_state
            && !f.accounts.is_empty()
        {
            menu = menu.child(hairline(t.hairline).w_full().my(3.0));
            for acct in &f.accounts {
                let pinned = matches!(
                    &agent.account_binding,
                    AgentAccountBinding::Pinned { account_id } if account_id == &acct.id
                );
                let id_pin = inst_id.clone();
                let acct_id = acct.id.clone();
                let tag = match acct.kind {
                    AgentAccountKind::IsolatedOauth => "隔离登录",
                    AgentAccountKind::ApiGateway => "API 供应商",
                };
                menu = menu.child(build_account_binding_option(
                    format!("agent-bind-acct-{}", acct.id),
                    acct.label.clone(),
                    Some(tag),
                    pinned,
                    t,
                    move |s| {
                        s.set_agent_account_binding(
                            &id_pin,
                            AgentAccountBinding::Pinned {
                                account_id: acct_id.clone(),
                            },
                        );
                    },
                ));
            }
        }

        layer.push(scrim(
            "agent-account-binding-scrim",
            |s: &mut DesktopState| {
                s.settings.agent_binding_menu_open = false;
            },
        ));
        let surface = popover::raised(&t.kit, menu, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "agent-account-binding-trigger",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let manage_link = quiet_text_btn(
        "agent-manage-account-pool",
        "管理账号池 →",
        t.text_secondary,
        t,
        move |s| s.open_account_pool(family),
    );

    col()
        .key("settings-agent-account-section")
        .w_full()
        .child(settings_group_header("账号与认证", Some(manage_link), t))
        .child(settings_flat_row(
            "使用账号",
            desc,
            instant_interactive(trigger),
            t,
        ))
}

fn build_account_binding_option(
    key: String,
    label: String,
    badge: Option<&'static str>,
    selected: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut opt = row()
        .key(key)
        .role("button")
        .cursor(t.interactive_cursor())
        .w_full()
        .min_h(32.0)
        .px(10.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(on_press)
        .child(
            text(label)
                .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    if let Some(tag) = badge {
        opt = opt.child(quiet_badge(tag, t.text_muted, t));
    }
    if selected {
        opt = opt.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
    } else {
        opt = opt.hover(t.hover);
    }
    instant_interactive(opt)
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

    col()
        .key("settings-agent-identity-section")
        .w_full()
        .child(settings_group_header("外观与标识", None, t))
        .child(settings_flat_row(
            "显示名称",
            "在侧栏、消息栏与模型选择器中展示的实例名称",
            settings_field_input(
                Some(240.0),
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
            "多实例并行时在侧栏与模型选择器左侧栏以 6px 圆点区分",
            dots,
            t,
        ))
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

    let mut group = col()
        .key(format!("settings-agent-models-{}", agent.id))
        .w_full()
        .child(settings_group_header(
            "模型管理",
            Some(
                text(format!("默认：{current_default_label}"))
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
            t,
        ));

    if agent.models.is_empty() {
        let probing = state.settings.agent_probing_ids.contains(&agent.id);
        let iid_probe = agent.id.clone();
        let probe_btn = if probing {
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
                .py(14.0)
                .gap(12.0)
                .center_y()
                .child(
                    text("尚未发现内置模型，默认将跟随 CLI 默认模型；你也可以主动探测或添加自定义模型 ID")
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
                .fill(t.content_bg)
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
                .pt(10.0)
                .pb(6.0)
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
            group = group.child(filter_bar);
        }

        if filtered.is_empty() {
            group = group.child(
                el().key("agent-models-filter-empty")
                    .w_full()
                    .py(14.0)
                    .child(
                        text("没有找到匹配的模型，请调整关键词或点击清除")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            );
        }

        for (idx, m) in filtered.into_iter().enumerate() {
            if idx > 0 {
                group = group.child(hairline(t.hairline).w_full());
            }
            let is_hidden = !m.enabled;
            let is_fav = state.is_favorite_model(&agent.id, &m.id);
            let iid_default = agent.id.clone();
            let mid_default = m.id.clone();
            let iid_fav = agent.id.clone();
            let mid_fav = m.id.clone();
            let iid_hide = agent.id.clone();
            let mid_hide = m.id.clone();

            let mut title_row = row().gap(6.0).center_y().flex_wrap().child(
                text(m.display_name.clone())
                    .font(if m.is_default {
                        t.ty_ui_medium
                    } else {
                        t.ty_ui
                    })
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
            if let Some(ctx_k) = m.context_window {
                meta_parts.push(format!("{ctx_k}K 上下文"));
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
                        s.toggle_favorite_model(&iid_fav, &mid_fav);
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
                .px(6.0)
                .py(7.0)
                .gap(10.0)
                .center_y()
                .radius(6.0)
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
        .fill(t.content_bg)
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

    group.child(hairline(t.hairline).w_full()).child(
        row()
            .w_full()
            .pt(10.0)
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
    )
}

fn build_agent_launch_section(
    state: &DesktopState,
    agent: &AgentConfigItem,
    probe: Option<&AcpProbeResult>,
    t: &PigcodeTheme,
    cursor: rune::Cursor,
) -> El {
    let draft = &state.settings.agent_detail;
    let is_acp = agent.agent_id == "acp";
    let dirty = state.is_agent_detail_dirty();

    let resolved_hint = agent
        .resolved_binary_path
        .as_deref()
        .map(|p| format!("当前解析路径：{p}"));

    let mut env_table = col().w_full().py(10.0).gap(8.0).child(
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

    let adv_open = draft.advanced_open;
    let adv_toggle = instant_interactive(
        row()
            .key("agent-detail-advanced-toggle")
            .role("button")
            .cursor(cursor)
            .w_full()
            .h(40.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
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
                text("高级选项（配置目录覆盖与 ACP 协议参数）")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            ),
    );

    let mut group = col()
        .key("settings-agent-launch-section")
        .w_full()
        .child(settings_group_header(
            "启动与环境",
            resolved_hint.map(|h| text(h).font(t.ty_small).color(t.text_muted).truncate()),
            t,
        ))
        .child(settings_flat_row(
            if is_acp {
                "启动命令"
            } else {
                "可执行路径"
            },
            if is_acp {
                "ACP 可执行文件名或绝对路径（如 codex-acp、npx）"
            } else {
                "留空将自动从系统 PATH 解析 claude 可执行文件"
            },
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.command_edit,
                "可执行路径",
                if is_acp {
                    "例如 codex-acp 或 /usr/local/bin/my-agent"
                } else {
                    "默认：claude"
                },
                t,
                |s| &mut s.settings.agent_detail.command_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数（Args）",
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
        ))
        .child(hairline(t.hairline).w_full())
        .child(env_table)
        .child(hairline(t.hairline).w_full())
        .child(adv_toggle);

    if adv_open {
        group = group.child(settings_flat_row(
            "配置目录覆盖（configDir）",
            "可选：显式覆盖该实例的 CLAUDE_CONFIG_DIR / CODEX_HOME，优先级高于账号池",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.config_dir_edit,
                "配置目录覆盖",
                "留空跟随账号池配置",
                t,
                |s| &mut s.settings.agent_detail.config_dir_edit,
            ),
            t,
        ));
        if is_acp {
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
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    "认证方式 ID（authMethodId）",
                    "支持从上方探测结果中一键点选 ACP 认证方式",
                    auth_control,
                    t,
                ))
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    "仅实时会话模式（liveOnly）",
                    "开启后跳过历史会话加载，每次按轻量实时模式连接",
                    Switch::new(draft.live_only)
                        .flat()
                        .label("仅实时会话模式")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.settings.agent_detail.live_only = !s.settings.agent_detail.live_only;
                        })
                        .build(&t.kit),
                    t,
                ));
        }
    }

    if let Some(err) = &draft.error {
        group = group.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    let iid_reset = agent.id.clone();
    let mut footer = row()
        .w_full()
        .pt(12.0)
        .gap(10.0)
        .center_y()
        .child(if dirty {
            status_dot_label(Some(t.warning), "有未保存的配置更改", t.text_secondary, t)
        } else {
            text("启用、账号绑定、标识色与模型偏好均立即生效")
                .font(t.ty_small)
                .color(t.text_muted)
        })
        .child(el().grow(1.0));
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

    group.child(hairline(t.hairline).w_full()).child(footer)
}

// ---------------------------------------------------------------------------
// Right Pane Mode 3: Unified `+ 添加 Agent` View
// ---------------------------------------------------------------------------

fn build_add_agent_pane(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let tab_bar = build_inline_choice_pill(
        "add-agent-tab-bar",
        &[
            ("推荐与官方目录", AddAgentTab::RecommendedAndRegistry),
            ("新建实例 / 自定义 ACP", AddAgentTab::NewOrCustom),
        ],
        state.settings.add_agent_tab,
        t,
        |s, tab| {
            s.settings.add_agent_tab = tab;
            if tab == AddAgentTab::NewOrCustom
                && s.settings.new_instance_kind == NewInstanceKind::CustomAcp
            {
                s.settings.custom_acp.open = true;
            }
        },
    );

    let header = row()
        .key("add-agent-header")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text("添加 Agent")
                        .font(t.ty_page_title)
                        .color(t.text_primary),
                )
                .child(
                    text("从官方目录一键安装，或创建独立账号与标识色的多实例 Agent")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        )
        .child(tab_bar);

    let content = match state.settings.add_agent_tab {
        AddAgentTab::RecommendedAndRegistry => col()
            .w_full()
            .gap(22.0)
            .child(build_recommended_agents_group(state, t))
            .child(build_acp_registry_group(state, t)),
        AddAgentTab::NewOrCustom => build_new_or_custom_tab(state, t, layer),
    };

    col()
        .key("settings-add-agent-pane")
        .w_full()
        .gap(18.0)
        .child(header)
        .child(content)
}

fn build_recommended_agents_group(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut group = col()
        .key("add-agent-recommended-group")
        .w_full()
        .child(settings_group_header("推荐 Agent", None, t));

    // 1. Claude Code New Instance
    group = group.child(
        row()
            .key("recommended-agent-claude-new")
            .w_full()
            .min_h(56.0)
            .py(11.0)
            .gap(12.0)
            .center_y()
            .child(icons::agent_brand_icon(
                "claude",
                Some("claude"),
                "Claude Code",
                18.0,
                t,
            ))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text("Claude Code 新实例")
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary),
                            )
                            .child(quiet_badge("多实例并行", t.text_secondary, t)),
                    )
                    .child(
                        text("绑定独立 Claude 账号或 GLM / MiniMax 供应商，并分配专属标识色")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            )
            .child(pill_secondary_btn(
                "recommended-create-claude",
                "创建实例",
                Some(&icons::PLUS),
                false,
                t,
                |s| {
                    s.settings.add_agent_tab = AddAgentTab::NewOrCustom;
                    s.settings.new_instance_kind = NewInstanceKind::ClaudeInstance;
                },
            )),
    );

    // 2..6: Curated ACP recommended agents
    struct RecSpec {
        key: &'static str,
        name: &'static str,
        desc: &'static str,
        brand_id: &'static str,
        registry_ids: &'static [&'static str],
        preset_id: &'static str,
    }
    const RECS: &[RecSpec] = &[
        RecSpec {
            key: "codex",
            name: "Codex",
            desc: "OpenAI Codex 官方 ACP 桥接，共享 Codex 账号池",
            brand_id: "codex",
            registry_ids: &["codex-acp", "codex"],
            preset_id: "codex-acp",
        },
        RecSpec {
            key: "opencode",
            name: "OpenCode",
            desc: "开源终端代码 Agent，原生支持 ACP 协议",
            brand_id: "opencode",
            registry_ids: &["opencode", "opencode-acp"],
            preset_id: "opencode-acp",
        },
        RecSpec {
            key: "antigravity",
            name: "Antigravity (ACP)",
            desc: "Google Antigravity CLI 原生 ACP 模式（agy acp）",
            brand_id: "antigravity",
            registry_ids: &["antigravity-acp", "antigravity", "google-antigravity"],
            preset_id: "antigravity-acp",
        },
        RecSpec {
            key: "gemini",
            name: "Gemini CLI",
            desc: "Google Gemini CLI 原生 ACP 模式，支持大上下文分析",
            brand_id: "gemini-cli",
            registry_ids: &["gemini-cli", "gemini", "gemini-acp"],
            preset_id: "gemini-acp",
        },
        RecSpec {
            key: "goose",
            name: "Goose",
            desc: "Block 开源本地编码 Agent，支持多模型扩展",
            brand_id: "goose",
            registry_ids: &["goose-acp", "goose"],
            preset_id: "goose-acp",
        },
        RecSpec {
            key: "kiro",
            name: "Kiro",
            desc: "规范驱动开发 Agent，支持 ACP 协议接入",
            brand_id: "kiro",
            registry_ids: &["kiro-cli", "kiro-acp", "kiro"],
            preset_id: "kiro-acp",
        },
    ];

    for rec in RECS {
        group = group.child(hairline(t.hairline).w_full());
        let reg_entry = state.settings.acp_registry_entries.iter().find(|e| {
            rec.registry_ids
                .iter()
                .any(|rid| e.id.eq_ignore_ascii_case(rid))
        });
        let existing_agent = state.settings.agents.iter().find(|a| {
            a.id.eq_ignore_ascii_case(rec.key)
                || a.id.eq_ignore_ascii_case(rec.preset_id)
                || a.preset_id
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(rec.preset_id))
                || a.registry_id.as_deref().is_some_and(|r| {
                    rec.registry_ids
                        .iter()
                        .any(|rid| r.eq_ignore_ascii_case(rid))
                })
        });

        let local_cli_bridge = rec.key == "codex"
            && reg_entry.is_some_and(|e| e.local_cli_detected && e.installed_instance_id.is_none())
            && existing_agent.is_none();

        let mut title_line = row()
            .gap(6.0)
            .center_y()
            .flex_wrap()
            .child(text(rec.name).font(t.ty_ui_medium).color(t.text_primary));
        if local_cli_bridge {
            title_line = title_line.child(quiet_badge("本机已检测到 Codex CLI", t.success, t));
        } else if existing_agent.is_some() {
            title_line = title_line.child(quiet_badge("已添加到我的 Agent", t.text_muted, t));
        }

        let action = if let Some(inst) = existing_agent {
            let iid = inst.id.clone();
            quiet_text_btn(
                format!("recommended-open-{}", rec.key),
                "查看配置 →",
                t.text_secondary,
                t,
                move |s| s.select_agent_pane(AgentPaneSelection::Agent(iid.clone())),
            )
        } else if let Some(entry) = reg_entry {
            let busy = state
                .settings
                .acp_registry_installing_ids
                .contains(&entry.id);
            let reg_id = entry.id.clone();
            let reg_name = entry.name.clone();
            if busy {
                text("安装中…").font(t.ty_caption).color(t.text_muted)
            } else if local_cli_bridge {
                pill_primary_btn(
                    format!("recommended-install-{}", rec.key),
                    "一键安装 ACP 桥接",
                    t,
                    move |s| s.install_acp_registry_entry(&reg_id, Some(reg_name.clone()), None),
                )
            } else {
                pill_secondary_btn(
                    format!("recommended-install-{}", rec.key),
                    "安装",
                    Some(&icons::DOWNLOAD),
                    false,
                    t,
                    move |s| s.install_acp_registry_entry(&reg_id, Some(reg_name.clone()), None),
                )
            }
        } else {
            let pid = rec.preset_id;
            let name = rec.name;
            pill_secondary_btn(
                format!("recommended-preset-{}", rec.key),
                "添加预设",
                Some(&icons::PLUS),
                false,
                t,
                move |s| s.add_acp_preset_agent(pid, name),
            )
        };

        group = group.child(
            row()
                .key(format!("recommended-agent-{}", rec.key))
                .w_full()
                .min_h(56.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(icons::agent_brand_icon(
                    "acp",
                    Some(rec.brand_id),
                    rec.name,
                    18.0,
                    t,
                ))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(title_line)
                        .child(text(rec.desc).font(t.ty_caption).color(t.text_muted)),
                )
                .child(action),
        );
    }

    group
}

fn build_new_or_custom_tab(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let kind_bar = build_inline_choice_pill(
        "add-agent-kind-bar",
        &[
            ("Claude Code 新实例", NewInstanceKind::ClaudeInstance),
            ("自定义 ACP Agent", NewInstanceKind::CustomAcp),
        ],
        state.settings.new_instance_kind,
        t,
        |s, kind| {
            s.settings.new_instance_kind = kind;
            if kind == NewInstanceKind::CustomAcp {
                s.settings.custom_acp.open = true;
            }
        },
    );

    let form = match state.settings.new_instance_kind {
        NewInstanceKind::ClaudeInstance => build_new_claude_instance_form(state, t, layer),
        NewInstanceKind::CustomAcp => build_inline_custom_acp_form(state, t),
    };

    col()
        .key("add-agent-new-or-custom")
        .w_full()
        .gap(16.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(text("实例类型").font(t.ty_caption).color(t.text_secondary))
                .child(kind_bar),
        )
        .child(form)
}

fn build_new_claude_instance_form(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let cursor = t.interactive_cursor();
    let draft = &state.settings.new_claude_draft;
    let fam_state = state
        .settings
        .account_pool
        .families
        .get(&AccountFamily::Claude);
    let active_pool_label = fam_state
        .and_then(|f| {
            f.active_account_id.as_deref().and_then(|aid| {
                f.accounts
                    .iter()
                    .find(|a| a.id == aid)
                    .map(|a| a.label.clone())
            })
        })
        .unwrap_or_else(|| "系统默认".into());

    let binding_label = match &draft.account_binding {
        AgentAccountBinding::FollowActive {} => {
            format!("跟随账号池默认（当前：{active_pool_label}）")
        }
        AgentAccountBinding::Pinned { account_id } => fam_state
            .and_then(|f| f.accounts.iter().find(|a| a.id == *account_id))
            .map(|a| a.label.clone())
            .unwrap_or_else(|| account_id.clone()),
    };

    let open = draft.account_menu_open;
    let mut acct_trigger = row()
        .key("new-claude-account-trigger")
        .role("button")
        .cursor(cursor)
        .h(32.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .fill(if open { t.selected } else { t.content_bg })
        .border(0.5, t.control_border)
        .on_press(|s: &mut DesktopState| {
            s.settings.new_claude_draft.account_menu_open =
                !s.settings.new_claude_draft.account_menu_open;
        })
        .child(
            text(binding_label)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .max_w(220.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted));
    if !open {
        acct_trigger = acct_trigger.hover(t.hover).press(t.selected);
    }

    if open {
        let mut menu = col()
            .key("new-claude-account-popover")
            .w(268.0)
            .padding(6.0)
            .gap(2.0);
        let follow_sel = matches!(draft.account_binding, AgentAccountBinding::FollowActive {});
        menu = menu.child(build_account_binding_option(
            "new-claude-bind-follow".into(),
            format!("跟随账号池默认（当前：{active_pool_label}）"),
            None,
            follow_sel,
            t,
            |s| {
                s.settings.new_claude_draft.account_binding = AgentAccountBinding::FollowActive {};
                s.settings.new_claude_draft.account_menu_open = false;
            },
        ));
        if let Some(f) = fam_state
            && !f.accounts.is_empty()
        {
            menu = menu.child(hairline(t.hairline).w_full().my(3.0));
            for acct in &f.accounts {
                let pinned = matches!(
                    &draft.account_binding,
                    AgentAccountBinding::Pinned { account_id } if account_id == &acct.id
                );
                let aid = acct.id.clone();
                let tag = match acct.kind {
                    AgentAccountKind::IsolatedOauth => "隔离登录",
                    AgentAccountKind::ApiGateway => "API 供应商",
                };
                menu = menu.child(build_account_binding_option(
                    format!("new-claude-bind-{}", acct.id),
                    acct.label.clone(),
                    Some(tag),
                    pinned,
                    t,
                    move |s| {
                        s.settings.new_claude_draft.account_binding = AgentAccountBinding::Pinned {
                            account_id: aid.clone(),
                        };
                        s.settings.new_claude_draft.account_menu_open = false;
                    },
                ));
            }
        }
        layer.push(scrim("new-claude-account-scrim", |s: &mut DesktopState| {
            s.settings.new_claude_draft.account_menu_open = false;
        }));
        let surface = popover::raised(&t.kit, menu, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "new-claude-account-trigger",
            Placement::BottomEnd,
            6.0,
        ));
    }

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
            .key(format!("new-claude-accent-{hex}"))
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
                s.settings.new_claude_draft.accent_color = Some(hex_owned.clone());
            })
            .child(el().size(14.0, 14.0).radius(7.0).fill(fill_color));
        if !selected {
            ring = ring.hover(t.hover);
        }
        dots = dots.child(instant_interactive(ring));
    }
    if draft.accent_color.is_some() {
        dots = dots.child(quiet_text_btn(
            "new-claude-accent-clear",
            "清除",
            t.text_muted,
            t,
            |s| s.settings.new_claude_draft.accent_color = None,
        ));
    }

    let mut env_section = col().w_full().py(10.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("附加环境变量（可选）")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(quiet_text_btn(
                "new-claude-add-env",
                "+ 添加变量",
                t.text_secondary,
                t,
                |s| s.add_new_claude_env_row(),
            )),
    );
    for (idx, kv) in draft.env_rows.iter().enumerate() {
        env_section = env_section.child(build_env_kv_row(
            "new-claude-env",
            idx,
            kv,
            t,
            |s, i| &mut s.settings.new_claude_draft.env_rows[i].key_edit,
            |s, i| &mut s.settings.new_claude_draft.env_rows[i].value_edit,
            |s, id| s.toggle_new_claude_env_secret(id),
            |_s, _id| {},
            |s, id| s.remove_new_claude_env_row(id),
        ));
    }

    let mut form = col()
        .key("new-claude-instance-form")
        .w_full()
        .child(settings_group_header("新建 Claude Code 实例", None, t))
        .child(settings_flat_row(
            "实例名称",
            "例如 Claude · GLM 或 Claude · 公司账号",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.display_name_edit,
                "实例名称",
                "Claude · GLM",
                t,
                |s| &mut s.settings.new_claude_draft.display_name_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "使用账号",
            "可绑定到 Claude 账号池中的任意隔离登录或第三方 API 供应商",
            instant_interactive(acct_trigger),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "标识色",
            "在侧栏与模型选择器中快速区分多个 Claude 实例",
            dots,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "可执行路径（可选）",
            "留空使用系统 PATH 中的 claude CLI",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.binary_path_edit,
                "可执行路径",
                "留空使用默认 claude",
                t,
                |s| &mut s.settings.new_claude_draft.binary_path_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "配置目录覆盖（可选）",
            "仅在需要覆盖账号池目录时填写",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.config_dir_edit,
                "配置目录覆盖",
                "留空跟随绑定账号",
                t,
                |s| &mut s.settings.new_claude_draft.config_dir_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数（可选）",
            "附加 CLI 参数，空格分隔",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.args_edit,
                "启动参数",
                "可选",
                t,
                |s| &mut s.settings.new_claude_draft.args_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(env_section);

    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    form.child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .pt(12.0)
                .justify_end()
                .child(pill_primary_btn(
                    "new-claude-instance-save",
                    "创建实例",
                    t,
                    |s| s.save_new_claude_instance(),
                )),
        )
}

fn build_inline_custom_acp_form(state: &DesktopState, t: &PigcodeTheme) -> El {
    let draft = &state.settings.custom_acp;

    let mut env_section = col().w_full().py(10.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text("启动环境变量（Env / secretEnv）")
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
        env_section = env_section.child(build_env_kv_row(
            "custom-acp-env",
            idx,
            kv,
            t,
            |s, i| &mut s.settings.custom_acp.env_rows[i].key_edit,
            |s, i| &mut s.settings.custom_acp.env_rows[i].value_edit,
            |s, id| s.toggle_custom_acp_env_secret(id),
            |s, id| s.toggle_custom_acp_env_clear_secret(id),
            |s, id| s.remove_custom_acp_env_row(id),
        ));
    }

    let mut auth_control = col().w(260.0).gap(6.0).child(settings_field_input(
        Some(260.0),
        8.0,
        &draft.auth_method_edit,
        "认证方式 ID",
        "留空使用默认认证方式",
        t,
        |s| &mut s.settings.custom_acp.auth_method_edit,
    ));
    if let Some(probe) = &draft.probe_result
        && !probe.auth_methods.is_empty()
    {
        let mut chips = row().gap(5.0).flex_wrap();
        for m in &probe.auth_methods {
            let mid = m.id.clone();
            chips = chips.child(instant_interactive(
                el().key(format!("custom-acp-auth-chip-{}", m.id))
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .px(7.0)
                    .py(2.0)
                    .radius(6.0)
                    .fill(t.field_bg)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.settings.custom_acp.auth_method_edit.replace_text(&mid);
                    })
                    .child(text(m.id.clone()).font(t.ty_small).color(t.text_primary)),
            ));
        }
        auth_control = auth_control.child(chips);
    }

    let mut form = col()
        .key("settings-custom-acp-modal")
        .w_full()
        .child(settings_group_header("自定义 ACP Agent", None, t))
        .child(settings_flat_row(
            "显示名称",
            "例如 Codex Internal / My Local Agent",
            settings_field_input(
                Some(260.0),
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
            "启动命令",
            "可执行文件名或绝对路径（如 npx、uvx、codex-acp）",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.command_edit,
                "启动命令",
                "npx",
                t,
                |s| &mut s.settings.custom_acp.command_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数（Args）",
            "空格分隔的参数，含空格的参数请用双引号包裹",
            settings_field_input(
                Some(260.0),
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
        .child(env_section)
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "认证方式 ID（authMethodId）",
            "可选：先点击下方「探测连接」即可自动列出支持的认证方式",
            auth_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "仅实时会话模式（liveOnly）",
            "跳过历史会话加载，每次按轻量实时模式连接",
            Switch::new(draft.live_only)
                .flat()
                .label("仅实时会话模式")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.custom_acp.live_only = !s.settings.custom_acp.live_only;
                })
                .build(&t.kit),
            t,
        ));

    if let Some(probe) = &draft.probe_result {
        form = form.child(build_probe_result_strip("draft", probe, true, t));
    }
    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    form.child(hairline(t.hairline).w_full()).child(
        row()
            .w_full()
            .pt(12.0)
            .gap(8.0)
            .center_y()
            .child(pill_secondary_btn(
                "custom-acp-probe",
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
            .child(pill_primary_btn(
                "custom-acp-save",
                "保存自定义 ACP",
                t,
                |s| s.save_custom_acp_draft(),
            )),
    )
}

// ---------------------------------------------------------------------------
// Official ACP Registry Group (inside `+ 添加 Agent` Tab 1)
// ---------------------------------------------------------------------------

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

    if entry.local_cli_detected && entry.installed_instance_id.is_none() {
        title_line = title_line.child(quiet_badge("本机已检测到 CLI", t.success, t));
    }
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
    let secret = kv.is_secret;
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
        .child(pill_secondary_btn(
            format!("{prefix}-secret-{row_id}"),
            "密钥",
            None,
            secret,
            t,
            move |s| toggle_secret_fn(s, row_id),
        ));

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
            let label = match &probe.agent_version {
                Some(ver) => format!("{name} v{ver}"),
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
