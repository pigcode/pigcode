//! Settings main pane on unified `content_bg` (720px centered single column, zero shadows,
//! zero "返回应用" button, tile-free monochrome Agent icons, live Light/Dark/System & Accent switcher,
//! and Glossary-aligned Remote Hosts / Mobile pairing screens).

use rune::{Color, El, Icon, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{SegmentedControl, Switch, TextInput};

use crate::state::{DesktopState, SettingsSection};
use crate::ui::icons;
use crate::ui::theme::{AccentPreset, HostDotColor, PigcodeTheme, ThemeMode};

pub fn build_settings_main(state: &DesktopState, t: &PigcodeTheme) -> El {
    let page = match state.settings.section {
        SettingsSection::General => build_general_section(state, t),
        SettingsSection::Appearance => build_appearance_section(state, t),
        SettingsSection::Mobile => build_mobile_section(state, t),
        SettingsSection::RemoteHosts => build_remote_hosts_section(state, t),
        SettingsSection::Agents => build_agents_section(state, t),
        SettingsSection::Daemon => build_daemon_section(state, t),
    };

    col()
        .key("settings-main-scroll")
        .grow(1.0)
        .shrink()
        .min_w(340.0)
        .h_full()
        .fill(t.content_bg)
        .px(32.0)
        .py(24.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            col()
                .key("settings-content-column")
                .w_full()
                .max_w(720.0)
                .gap(18.0)
                .child(page),
        )
}

fn section_header(title: &'static str, subtitle: &'static str, trailing: Option<El>, t: &PigcodeTheme) -> El {
    row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(text(title).font(t.ty_page_title).color(t.text_primary))
                .child(text(subtitle).font(t.ty_caption).color(t.text_secondary)),
        )
        .children(trailing)
}

fn build_agents_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let rescan_btn = row()
        .key("settings-agents-rescan")
        .role("button")
        .h(28.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .border(0.5, t.control_border)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| s.show_toast("已重新扫描本机 Agent 可执行文件"))
        .child(icon(&icons::REFRESH, 13.0).color(t.text_secondary))
        .child(text("重新扫描").font(t.ty_caption).color(t.text_body));

    // Left column: agent list (plain monochrome line icons directly on surface, NO colored tiles).
    let mut left_list = col()
        .key("settings-agent-list")
        .w(232.0)
        .padding(8.0)
        .gap(2.0);

    for (idx, agent) in state.settings.agents.iter().enumerate() {
        let selected = state.settings.selected_agent_idx == idx;
        let glyph = agent_glyph(agent.id);
        let status_dot = if agent.installed {
            t.success
        } else {
            t.text_muted.alpha(0.55)
        };
        let status_label = if agent.installed { "能用" } else { "没安装" };

        let mut row_el = row()
            .key(format!("settings-agent-row-{}", agent.id))
            .role("button")
            .w_full()
            .px(10.0)
            .py(8.0)
            .gap(10.0)
            .center_y()
            .radius(8.0)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.settings.selected_agent_idx = idx;
            })
            .child(icon(glyph, 16.0).color(if selected {
                t.text_primary
            } else {
                t.text_secondary
            }))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(agent.name)
                            .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                            .color(t.text_primary),
                    )
                    .child(
                        row()
                            .gap(5.0)
                            .center_y()
                            .child(el().size(6.0, 6.0).radius(3.0).fill(status_dot))
                            .child(text(status_label).font(t.ty_small).color(t.text_muted)),
                    ),
            )
            .child(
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
        if !selected {
            row_el = row_el.hover(t.hover);
        }

        left_list = left_list.child(row_el);
    }

    let add_agent_row = row()
        .key("settings-add-agent")
        .role("button")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .hover(t.hover)
        .on_press(|s: &mut DesktopState| s.show_toast("自定义 Agent 接入将在后续版本开放"))
        .child(icon(&icons::PLUS, 13.0).color(t.text_secondary))
        .child(text("添加 Agent").font(t.ty_caption).color(t.text_secondary));

    let left_col = col()
        .w(232.0)
        .h_full()
        .child(left_list)
        .child(el().grow(1.0))
        .child(hairline(t.hairline).w_full())
        .child(el().padding(6.0).child(add_agent_row));

    // Right column: selected agent details + model switches + startup paths.
    let agent_idx = state
        .settings
        .selected_agent_idx
        .min(state.settings.agents.len().saturating_sub(1));
    let agent = &state.settings.agents[agent_idx];

    let mut right_col = col()
        .key("settings-agent-detail")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .padding(18.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(agent_glyph(agent.id), 18.0).color(t.text_primary))
                .child(
                    text(agent.name)
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(el().size(6.0, 6.0).radius(3.0).fill(if agent.installed {
                            t.success
                        } else {
                            t.text_muted.alpha(0.55)
                        }))
                        .child(
                            text(if agent.installed { "已检测到" } else { "未安装" })
                                .font(t.ty_caption)
                                .color(t.text_secondary),
                        ),
                ),
        );

    if let Some(hint) = agent.install_hint {
        right_col = right_col.child(
            el().w_full()
                .px(12.0)
                .py(9.0)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(text(hint).font(t.ty_caption).color(t.text_secondary).wrap()),
        );
    }

    let mut models_box = col()
        .w_full()
        .radius(10.0)
        .border(0.5, t.hairline)
        .fill(t.content_bg);

    for (m_idx, m) in agent.models.iter().enumerate() {
        if m_idx > 0 {
            models_box = models_box.child(hairline(t.hairline).w_full());
        }
        let m_row = row()
            .key(format!("agent-{agent_idx}-model-{m_idx}"))
            .w_full()
            .h(38.0)
            .px(12.0)
            .gap(8.0)
            .center_y()
            .child(
                text(m.id.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .children(m.is_default.then(|| {
                text("默认").font(t.ty_small).color(t.text_muted)
            }))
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
        models_box = models_box.child(m_row);
    }

    let add_model_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .radius(8.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&state.settings.new_model_edit)
                        .plain()
                        .label("自定义模型 ID")
                        .placeholder("添加自定义模型 ID，例如 claude-sonnet-4-6")
                        .width(None)
                        .on_edit(|s: &mut DesktopState| &mut s.settings.new_model_edit)
                        .build(&t.kit),
                ),
        )
        .child(
            el().key("settings-add-model-btn")
                .role("button")
                .h(32.0)
                .px(12.0)
                .radius(6.0)
                .center()
                .fill(t.primary_bg)
                .on_press(move |s: &mut DesktopState| {
                    let id = s.settings.new_model_edit.text.trim().to_owned();
                    if id.is_empty() {
                        return;
                    }
                    if let Some(a) = s.settings.agents.get_mut(agent_idx) {
                        a.models.push(crate::state::AgentModelItem {
                            id,
                            is_default: false,
                            enabled: true,
                        });
                    }
                    s.settings.new_model_edit.replace_text("");
                })
                .child(text("添加").font(t.ty_caption).color(t.primary_fg)),
        );

    let startup_card = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.code_inset_bg)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("可执行命令")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .w(88.0),
                )
                .child(
                    text(agent.binary_path.clone())
                        .font(t.ty_mono)
                        .color(t.text_primary),
                ),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("配置目录")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .w(88.0),
                )
                .child(
                    text(agent.config_dir.clone())
                        .font(t.ty_mono)
                        .color(t.text_secondary),
                ),
        );

    right_col = right_col
        .child(text("可用模型").font(t.ty_caption).color(t.text_muted))
        .child(models_box)
        .child(add_model_row)
        .child(text("启动配置").font(t.ty_caption).color(t.text_muted))
        .child(startup_card);

    let card = row()
        .key("settings-agents-card")
        .w_full()
        .min_h(420.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(left_col)
        .child(vertical_hairline(t))
        .child(right_col);

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "Agent",
            "管理当前主机上已安装的代码 Agent、可用模型与默认启动项",
            Some(rescan_btn),
            t,
        ))
        .child(card)
}

fn build_appearance_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let theme_seg = SegmentedControl::new(&["跟随系统", "浅色", "深色"], Some(state.theme_mode.index()))
        .label("主题模式")
        .fit()
        .on_pick(|s: &mut DesktopState, idx, tx: &mut Tx| {
            s.set_theme_mode(ThemeMode::from_index(idx), tx);
        })
        .build(&t.kit);

    let mut accent_row = row().gap(8.0).center_y();
    for preset in AccentPreset::ALL {
        let selected = state.accent == *preset;
        let swatch_color = preset.primary_bg(t.dark);
        let check_color = preset.primary_fg(t.dark);
        accent_row = accent_row.child(
            el().key(format!("accent-swatch-{preset:?}"))
                .role("button")
                .label(preset.label())
                .size(26.0, 26.0)
                .radius(13.0)
                .center()
                .border(
                    if selected { 1.5 } else { 0.5 },
                    if selected {
                        t.focus_border
                    } else {
                        t.hairline
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    s.accent = *preset;
                })
                .child(
                    el().size(18.0, 18.0)
                        .radius(9.0)
                        .fill(swatch_color)
                        .center()
                        .children(selected.then(|| icon(&icons::CHECK, 10.0).color(check_color))),
                ),
        );
    }

    let card = col()
        .key("settings-appearance-card")
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "主题模式",
            "浅色与深色均使用统一内容画布与石墨控件体系",
            theme_seg,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "主强调色",
            "默认石墨单色；侧栏与列表选中始终保持中性透明灰",
            accent_row,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "窗口外环系统磨砂",
            "macOS 使用 NSVisualEffectView，Windows 11 使用系统 Mica",
            Switch::new(state.frosted_chrome)
                .flat()
                .label("窗口外环系统磨砂")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.frosted_chrome = !s.frosted_chrome;
                })
                .build(&t.kit),
            t,
        ));

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "外观",
            "调整浅色 / 深色模式、主强调色与磨砂外环",
            None,
            t,
        ))
        .child(card)
}

fn build_remote_hosts_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut hosts_card = col()
        .key("settings-hosts-list")
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline);

    for (idx, host) in state.hosts.iter().enumerate() {
        if idx > 0 {
            hosts_card = hosts_card.child(hairline(t.hairline).w_full());
        }
        let status_el = if host.online {
            row()
                .gap(6.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(text("在线").font(t.ty_caption).color(t.text_secondary))
        } else {
            row()
                .gap(8.0)
                .center_y()
                .child(text("离线 · 只读缓存").font(t.ty_caption).color(t.text_muted))
                .child(
                    el().key(format!("host-reconnect-{}", host.id))
                        .role("button")
                        .h(24.0)
                        .px(10.0)
                        .radius(6.0)
                        .center()
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(h) = s.hosts.get_mut(idx) {
                                h.online = true;
                                h.channel_label = "经中继 · 已重连".into();
                            }
                        })
                        .child(text("重连").font(t.ty_small).color(t.text_body)),
                )
        };

        let host_row = row()
            .key(format!("settings-host-{}", host.id))
            .w_full()
            .px(16.0)
            .py(12.0)
            .gap(12.0)
            .center_y()
            .child(
                el().size(7.0, 7.0)
                    .radius(3.5)
                    .fill(host.dot.color(t.dark)),
            )
            .child(
                col()
                    .grow(1.0)
                    .gap(2.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(host.name.clone())
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary),
                            )
                            .children(host.is_local.then(|| {
                                text("本机").font(t.ty_small).color(t.text_muted)
                            })),
                    )
                    .child(
                        text(host.channel_label.clone())
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            )
            .child(status_el);

        hosts_card = hosts_card.child(host_row);
    }

    // Pairing card with role selector, deterministic crisp 9x9 monochrome QR matrix, and 6-digit code.
    let role_seg = SegmentedControl::new(
        &["手机端 · 受限权限", "远程主机 · 完整控制"],
        Some(usize::from(!state.settings.pairing_role_mobile)),
    )
    .label("配对角色")
    .fit()
    .on_pick(|s: &mut DesktopState, idx, _tx: &mut Tx| {
        s.settings.pairing_role_mobile = idx == 0;
    })
    .build(&t.kit);

    let qr_card = build_monochrome_qr_preview(t);

    let pairing_card = col()
        .key("settings-pairing-card")
        .w_full()
        .padding(18.0)
        .gap(14.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(text("快速配对").font(t.ty_ui_medium).color(t.text_primary))
                        .child(
                            text("扫码或输入 6 位配对码，自动优先局域网直连，跨网走盲转中继")
                                .font(t.ty_caption)
                                .color(t.text_secondary),
                        ),
                )
                .child(role_seg),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .gap(20.0)
                .center_y()
                .child(qr_card)
                .child(
                    col()
                        .grow(1.0)
                        .gap(10.0)
                        .child(text("一次性配对码").font(t.ty_caption).color(t.text_muted))
                        .child(
                            text("482 916")
                                .font(t.ty_greeting)
                                .color(t.text_primary),
                        )
                        .child(
                            text(if state.settings.pairing_role_mobile {
                                "权限：手机端仅允许查看会话、审批与发送消息"
                            } else {
                                "权限：远程主机允许完整文件、终端与守护进程管理"
                            })
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .child(
                                    el().key("pairing-copy-code")
                                        .role("button")
                                        .h(28.0)
                                        .px(12.0)
                                        .radius(6.0)
                                        .center()
                                        .fill(t.primary_bg)
                                        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                                            tx.copy("482916");
                                            s.show_toast("已复制配对码 482 916");
                                        })
                                        .child(
                                            text("复制配对码")
                                                .font(t.ty_caption)
                                                .color(t.primary_fg),
                                        ),
                                )
                                .child(
                                    el().key("pairing-refresh-code")
                                        .role("button")
                                        .h(28.0)
                                        .px(10.0)
                                        .radius(6.0)
                                        .center()
                                        .border(0.5, t.control_border)
                                        .hover(t.hover)
                                        .on_press(|s: &mut DesktopState| {
                                            s.show_toast("配对码有效期已刷新为 5 分钟");
                                        })
                                        .child(
                                            text("刷新").font(t.ty_caption).color(t.text_body),
                                        ),
                                ),
                        ),
                ),
        );

    let (online_hosts, total_hosts) = state.online_host_counts();
    let status_pill = el()
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(t.field_bg)
        .child(
            text(format!("在线 {online_hosts}/{total_hosts}"))
                .font(t.ty_small)
                .color(t.text_secondary),
        );

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "远程主机",
            "管理本机与已配对的远程主机，离线主机在侧栏中保持只读缓存可用",
            Some(status_pill),
            t,
        ))
        .child(hosts_card)
        .child(pairing_card)
}

fn build_mobile_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let channel_card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "局域网直连（LAN）",
            "与手机端处于同一局域网时跳过中继直接建立加密连接",
            Switch::new(state.settings.lan_enabled)
                .flat()
                .label("局域网直连")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.lan_enabled = !s.settings.lan_enabled;
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "盲转中继（Relay）",
            "外出时经 E2EE 中继转发审批、通知与会话增量",
            Switch::new(state.settings.relay_enabled)
                .flat()
                .label("盲转中继")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.relay_enabled = !s.settings.relay_enabled;
                })
                .build(&t.kit),
            t,
        ));

    let devices_card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(paired_device_row(
            "dev-iphone",
            &icons::SMARTPHONE,
            "iPhone 16 Pro",
            "手机端 · 受限权限 · 3 分钟前活跃",
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(paired_device_row(
            "dev-studio",
            &icons::LAPTOP,
            "Studio Mac",
            "远程桌面 · 完整控制 · 昨天活跃",
            t,
        ));

    let pair_link = row()
        .key("mobile-go-pair")
        .role("button")
        .w_full()
        .h(40.0)
        .px(16.0)
        .center_y()
        .radius(12.0)
        .border(0.5, t.hairline)
        .hover(t.hover)
        .on_press(|s: &mut DesktopState| {
            s.settings.section = SettingsSection::RemoteHosts;
            s.settings.pairing_role_mobile = true;
        })
        .child(
            text("配对新的手机端设备")
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(icon(&icons::CHEVRON_RIGHT, 14.0).color(t.text_muted));

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "手机端",
            "配置连接通道与已配对的手机端和远程桌面设备",
            None,
            t,
        ))
        .child(channel_card)
        .child(text("已配对设备").font(t.ty_caption).color(t.text_muted))
        .child(devices_card)
        .child(pair_link)
}

fn build_general_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "启动时恢复上次会话",
            "重新打开 Pigcode 时自动回到上次所在的项目与会话",
            Switch::new(state.settings.restore_last_thread)
                .flat()
                .label("启动时恢复上次会话")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.restore_last_thread = !s.settings.restore_last_thread;
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "默认权限策略",
            "新会话默认在执行破坏性命令前弹出审批卡片",
            text("执行前确认").font(t.ty_caption).color(t.text_secondary),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "右侧工作台模式",
            "支持自由增删文件、改动、终端与检查点标签页",
            text("动态多标签").font(t.ty_caption).color(t.text_secondary),
            t,
        ));

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "通用",
            "桌面端基础行为与默认会话偏好",
            None,
            t,
        ))
        .child(card)
}

fn build_daemon_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let active_idx = state
        .hosts
        .iter()
        .position(|h| h.id == state.settings.active_host_id)
        .unwrap_or(0);
    let active_host = &state.hosts[active_idx];

    let mut dots = row().gap(8.0).center_y();
    for dot in HostDotColor::ALL {
        let selected = active_host.dot == *dot;
        dots = dots.child(
            el().key(format!("host-dot-pick-{dot:?}"))
                .role("button")
                .size(24.0, 24.0)
                .radius(12.0)
                .center()
                .border(
                    if selected { 1.5 } else { 0.5 },
                    if selected {
                        t.focus_border
                    } else {
                        t.hairline
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    if let Some(h) = s.hosts.get_mut(active_idx) {
                        h.dot = *dot;
                    }
                })
                .child(el().size(14.0, 14.0).radius(7.0).fill(dot.color(t.dark))),
        );
    }

    let card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "主机识别色",
            "仅在侧栏远端会话元信息行与主机列表以 6px 小圆点呈现",
            dots,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "主机守护进程状态",
            "通过本地内核或 E2EE 通道保持项目与 PTY 持久运行",
            text(if active_host.online {
                "运行中 · v1"
            } else {
                "离线 · 仅本地缓存"
            })
            .font(t.ty_caption)
            .color(if active_host.online {
                t.success
            } else {
                t.text_muted
            }),
            t,
        ));

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "守护进程、中继与识别色",
            "配置当前所选主机的识别圆点颜色与后台运行状态",
            None,
            t,
        ))
        .child(card)
}

fn settings_row(title: &'static str, desc: &'static str, control: El, t: &PigcodeTheme) -> El {
    row()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
                .child(text(desc).font(t.ty_caption).color(t.text_secondary).wrap()),
        )
        .child(control)
}

fn paired_device_row(
    key: &'static str,
    glyph: &'static Icon,
    name: &'static str,
    meta: &'static str,
    t: &PigcodeTheme,
) -> El {
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(icon(glyph, 16.0).color(t.text_secondary))
        .child(
            col()
                .grow(1.0)
                .gap(2.0)
                .child(text(name).font(t.ty_ui_medium).color(t.text_primary))
                .child(text(meta).font(t.ty_caption).color(t.text_muted)),
        )
        .child(
            el().role("button")
                .h(26.0)
                .px(10.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.show_toast(format!("已准备吊销设备「{name}」"));
                })
                .child(text("吊销").font(t.ty_caption).color(t.danger)),
        )
}

fn build_monochrome_qr_preview(t: &PigcodeTheme) -> El {
    // Crisp deterministic 9x9 QR finder preview matrix (pure vector rects, sharp on any DPI).
    const PATTERN: [[u8; 9]; 9] = [
        [1, 1, 1, 0, 1, 0, 1, 1, 1],
        [1, 0, 1, 0, 0, 1, 1, 0, 1],
        [1, 1, 1, 0, 1, 0, 1, 1, 1],
        [0, 0, 0, 1, 0, 1, 0, 0, 0],
        [1, 0, 1, 1, 1, 0, 1, 1, 0],
        [0, 1, 0, 0, 1, 1, 0, 1, 0],
        [1, 1, 1, 0, 1, 0, 1, 0, 1],
        [1, 0, 1, 0, 0, 1, 0, 1, 1],
        [1, 1, 1, 0, 1, 0, 1, 0, 1],
    ];

    let mut grid = col()
        .padding(10.0)
        .gap(2.0)
        .radius(10.0)
        .fill(Color::WHITE)
        .border(0.5, t.hairline);

    for r in PATTERN {
        let mut r_el = row().gap(2.0);
        for bit in r {
            r_el = r_el.child(el().size(9.0, 9.0).radius(1.5).fill(if bit == 1 {
                crate::ui::theme::hex_rgb(0x1A, 0x1A, 0x1A)
            } else {
                Color::WHITE
            }));
        }
        grid = grid.child(r_el);
    }
    grid
}

fn agent_glyph(id: &str) -> &'static Icon {
    match id {
        "claude" => &icons::SPARK,
        "codex" => &icons::LAYERS,
        "antigravity" => &icons::CUBE_LOGO,
        _ => &icons::BOT,
    }
}

fn vertical_hairline(t: &PigcodeTheme) -> El {
    el().w(1.0).h_full().fill(t.hairline).hairline()
}
