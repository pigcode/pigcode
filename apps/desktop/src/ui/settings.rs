//! Settings main pane on unified `content_bg` (720px centered single column, zero shadows,
//! zero "返回应用" button, tile-free monochrome Agent icons, live Light/Dark/System & Accent switcher,
//! and real Host RPC wiring for Agents, Mobile, Remote Hosts, Pairing QR, Relay, and Daemon).

use pigcode_protocol::{DevicePlatform, DeviceRole, PermissionMode};
use qrcode::QrCode;
use rune::{Color, El, Icon, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Placement, SegmentedControl, Slider, Switch, TextInput, popover, scrim};

use crate::host_bridge::format_relative_timestamp;
use crate::state::{
    AppearanceFontSizeField, AppearanceHexField, AppearanceMenuKind, DesktopState,
    RemotePairingBanner, SettingsSection,
};
use crate::ui::icons;
use crate::ui::theme::{
    AccentPreset, CodeFontChoice, ContentFontChoice, DiffMarkerStyle, FontWeightChoice,
    HostDotColor, MotionPref, PigcodeTheme, THEME_PRESETS, ThemeMode, UiFontChoice,
    find_theme_preset, hex_rgb, parse_hex_rgb,
};

const ACP_PRESETS: &[(&str, &str)] = &[
    ("codex-acp", "Codex (ACP)"),
    ("gemini-acp", "Gemini CLI (ACP)"),
    ("opencode-acp", "OpenCode (ACP)"),
    ("claude-acp", "Claude Code (ACP)"),
    ("goose-acp", "Goose (ACP)"),
    ("kiro-acp", "Kiro (ACP)"),
];

pub fn build_settings_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let page = match state.settings.section {
        SettingsSection::General => build_general_section(state, t),
        SettingsSection::Appearance => build_appearance_section(state, t, layer),
        SettingsSection::Mobile => build_mobile_section(state, t),
        SettingsSection::RemoteHosts => build_remote_hosts_section(state, t),
        SettingsSection::Agents => build_agents_section(state, t),
        SettingsSection::Daemon => build_daemon_section(state, t),
    };

    let mut content_col = col()
        .key("settings-content-column")
        .w_full()
        .gap(18.0)
        .child(page);
    if !state.appearance.full_width_page {
        content_col = content_col.max_w(720.0);
    }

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
        .child(content_col)
}

fn section_header(
    title: &'static str,
    subtitle: &'static str,
    trailing: Option<El>,
    t: &PigcodeTheme,
) -> El {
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
        .on_press(|s: &mut DesktopState| s.refresh_settings_agents())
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
        let glyph = agent_glyph(&agent.id);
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
                if let Some(a) = s.settings.agents.get(idx) {
                    s.settings.agent_binary_edit.replace_text(&a.binary_path);
                }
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
                        text(agent.name.clone())
                            .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                            .color(t.text_primary)
                            .truncate(),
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
        .on_press(|s: &mut DesktopState| {
            s.settings.add_agent_menu_open = !s.settings.add_agent_menu_open;
        })
        .child(icon(&icons::PLUS, 13.0).color(t.text_secondary))
        .child(text("添加 ACP Agent").font(t.ty_caption).color(t.text_secondary));

    let mut add_box = col().w_full().padding(6.0).gap(4.0).child(add_agent_row);
    if state.settings.add_agent_menu_open {
        for &(preset_id, display_name) in ACP_PRESETS {
            add_box = add_box.child(
                row()
                    .key(format!("add-acp-preset-{preset_id}"))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(10.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.add_acp_preset_agent(preset_id, display_name);
                    })
                    .child(icon(&icons::BOT, 12.0).color(t.text_muted))
                    .child(
                        text(display_name)
                            .font(t.ty_caption)
                            .color(t.text_primary),
                    ),
            );
        }
    }

    let left_col = col()
        .w(232.0)
        .h_full()
        .child(left_list)
        .child(el().grow(1.0))
        .child(hairline(t.hairline).w_full())
        .child(add_box);

    // Right column: selected agent details + model switches + startup paths.
    let right_col = if state.settings.agents.is_empty() {
        col()
            .key("settings-agent-empty")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .center()
            .padding(24.0)
            .gap(8.0)
            .child(icon(&icons::BOT, 22.0).color(t.text_muted))
            .child(text("正在检测本机 Agent…").font(t.ty_ui).color(t.text_secondary))
            .child(
                text("点击右上角「重新扫描」或左侧「添加 ACP Agent」配置实例")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            )
    } else {
        let agent_idx = state
            .settings
            .selected_agent_idx
            .min(state.settings.agents.len().saturating_sub(1));
        let agent = &state.settings.agents[agent_idx];

        let mut detail = col()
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
                    .child(icon(agent_glyph(&agent.id), 18.0).color(t.text_primary))
                    .child(
                        text(agent.name.clone())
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

        if let Some(hint) = &agent.install_hint {
            detail = detail.child(
                el().w_full()
                    .px(12.0)
                    .py(9.0)
                    .radius(8.0)
                    .fill(t.field_bg)
                    .border(0.5, t.hairline)
                    .child(text(hint.clone()).font(t.ty_caption).color(t.text_secondary).wrap()),
            );
        }

        let mut models_box = col()
            .key(format!("settings-agent-models-{}", agent.id))
            .w_full()
            .max_h(280.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .radius(10.0)
            .border(0.5, t.hairline)
            .fill(t.content_bg);

        if agent.models.is_empty() {
            models_box = models_box.child(
                el().w_full().px(12.0).py(10.0).child(
                    text("尚未发现内置模型，可在下方添加自定义模型 ID")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for (m_idx, m) in agent.models.iter().enumerate() {
                if m_idx > 0 {
                    models_box = models_box.child(hairline(t.hairline).w_full());
                }
                let mid_for_default = m.id.clone();
                let m_row = row()
                    .key(format!("agent-{agent_idx}-model-{m_idx}"))
                    .role("button")
                    .w_full()
                    .h(38.0)
                    .px(12.0)
                    .gap(8.0)
                    .center_y()
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.set_selected_agent_default_model(&mid_for_default);
                    })
                    .child(
                        text(m.display_name.clone())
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
                        s.settings.new_model_edit.replace_text("");
                        s.save_selected_agent_config(Some(id));
                    })
                    .child(text("添加").font(t.ty_caption).color(t.primary_fg)),
            );

        let startup_card = col()
            .w_full()
            .padding(12.0)
            .gap(10.0)
            .radius(10.0)
            .fill(t.code_inset_bg)
            .border(0.5, t.hairline)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("可执行路径")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .w(80.0),
                    )
                    .child(
                        el().grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .radius(6.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.settings.agent_binary_edit)
                                    .plain()
                                    .label("可执行路径")
                                    .placeholder(agent.binary_path.clone())
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| {
                                        &mut s.settings.agent_binary_edit
                                    })
                                    .build(&t.kit),
                            ),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("API Key")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .w(80.0),
                    )
                    .child(
                        el().grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .radius(6.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.settings.agent_api_key_edit)
                                    .plain()
                                    .label("API Key")
                                    .placeholder("可选：使用 local:v1: 本机密钥加密保存")
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| {
                                        &mut s.settings.agent_api_key_edit
                                    })
                                    .build(&t.kit),
                            ),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text(format!("配置目录：{}", agent.config_dir))
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .grow(1.0),
                    )
                    .child(
                        el().key("settings-save-agent-btn")
                            .role("button")
                            .h(26.0)
                            .px(12.0)
                            .radius(6.0)
                            .center()
                            .fill(t.primary_bg)
                            .on_press(|s: &mut DesktopState| s.save_selected_agent_config(None))
                            .child(text("保存配置").font(t.ty_caption).color(t.primary_fg)),
                    ),
            );

        detail
            .child(text("可用模型（点击设为默认）").font(t.ty_caption).color(t.text_muted))
            .child(models_box)
            .child(add_model_row)
            .child(text("启动与凭据配置").font(t.ty_caption).color(t.text_muted))
            .child(startup_card)
    };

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
            "管理当前主机上已安装的代码 Agent、可用模型与加密启动凭据",
            Some(rescan_btn),
            t,
        ))
        .child(card)
}

/// ChatGPT-inspired Appearance Studio:
/// - Visual Style (`视觉风格`): 3 mini window cards (System/Light/Dark), 8 curated presets with
///   import/copy JSON actions, Accent preset + live `#RRGGBB` capsules for Accent/Background/Foreground,
///   and UI font selector.
/// - Expandable `高级` section + `重置为默认设置`: typography sizes & weights, motion preference,
///   separate Light/Dark mode customization, translucent chrome, contrast slider (`0..=100`),
///   smart punctuation, full-width page, diff marker style, and pointer cursor toggle.
fn build_appearance_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();
    let editing_dark = if state.appearance.separate_light_dark {
        state.settings.appearance_editing_dark
    } else {
        t.dark
    };
    let slot = state.appearance.slot(editing_dark);
    let active_preset = find_theme_preset(&slot.preset_id);
    let accent_hex = slot.effective_accent_hex(editing_dark, state.accent);
    let bg_hex = slot.effective_bg_hex(editing_dark);
    let fg_hex = slot.effective_fg_hex(editing_dark);

    let swatch_color = |hex: &str, fallback: Color| -> Color {
        parse_hex_rgb(hex)
            .map(|(r, g, b)| hex_rgb(r, g, b))
            .unwrap_or(fallback)
    };
    let accent_swatch = swatch_color(&accent_hex, t.primary_bg);
    let bg_swatch = swatch_color(&bg_hex, t.content_bg);
    let fg_swatch = swatch_color(&fg_hex, t.text_primary);

    // Helper: quiet flat hairline row matching ChatGPT Settings -> 外观
    let flat_row = |title: &'static str, desc: &'static str, control: El| {
        row()
            .w_full()
            .min_h(56.0)
            .py(11.0)
            .gap(16.0)
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
                    .child(text(desc).font(t.ty_caption).color(t.text_muted)),
            )
            .child(control)
    };

    // Helper: rounded capsule dropdown trigger (`[label ⌄]`)
    let capsule_trigger = |key: &'static str,
                           aria: &'static str,
                           menu_kind: AppearanceMenuKind,
                           leading: Option<El>,
                           label_text: String,
                           min_w: f32,
                           subtle: bool| {
        let open = state.settings.appearance_open_menu == Some(menu_kind);
        let mut btn = row()
            .key(key)
            .role("button")
            .label(aria)
            .cursor(cursor)
            .h(32.0)
            .min_w(min_w)
            .px(11.0)
            .gap(7.0)
            .center_y()
            .radius(16.0)
            .fill(if open {
                t.selected
            } else if subtle {
                Color::TRANSPARENT
            } else {
                t.content_bg
            })
            .on_press(move |s: &mut DesktopState| {
                if s.settings.appearance_open_menu == Some(menu_kind) {
                    s.settings.appearance_open_menu = None;
                } else {
                    s.settings.appearance_open_menu = Some(menu_kind);
                }
            });
        if !subtle {
            btn = btn.border(0.5, t.control_border);
        }
        if let Some(lead) = leading {
            btn = btn.child(lead);
        }
        btn = btn
            .child(
                text(label_text)
                    .font(t.ty_caption)
                    .color(if subtle { t.text_secondary } else { t.text_primary })
                    .grow(1.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted));
        if !open {
            btn = btn.hover(t.hover).press(t.selected);
        }
        btn
    };

    // ---- Row 1: 颜色模式 (3 mini window preview cards: System split / Light / Dark) ----
    let mode_cards = row()
        .key("appearance-color-mode-cards")
        .gap(10.0)
        .center_y()
        .child(build_color_mode_card(
            ThemeMode::System,
            state.theme_mode == ThemeMode::System,
            t,
        ))
        .child(build_color_mode_card(
            ThemeMode::Light,
            state.theme_mode == ThemeMode::Light,
            t,
        ))
        .child(build_color_mode_card(
            ThemeMode::Dark,
            state.theme_mode == ThemeMode::Dark,
            t,
        ));

    // ---- Row 2: 主题 (Import ↓ + Copy JSON ⧉ + Aa <Preset> ⌄ capsule) ----
    let import_btn = el()
        .key("appearance-theme-import")
        .role("button")
        .label("从剪贴板导入主题 JSON")
        .cursor(cursor)
        .size(28.0, 28.0)
        .radius(7.0)
        .center()
        .hover(t.hover)
        .press(t.selected)
        .on_press(move |s: &mut DesktopState| {
            s.import_appearance_theme_from_clipboard(editing_dark);
        })
        .child(icon(&icons::DOWNLOAD, 14.0).color(t.text_muted));

    let export_btn = el()
        .key("appearance-theme-export")
        .role("button")
        .label("复制主题配置 JSON")
        .cursor(cursor)
        .size(28.0, 28.0)
        .radius(7.0)
        .center()
        .hover(t.hover)
        .press(t.selected)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            let json = s.export_appearance_theme_json();
            tx.copy(&json);
            s.show_toast("已复制主题配置 JSON");
        })
        .child(icon(&icons::COPY, 14.0).color(t.text_muted));

    let preset_badge = el()
        .h(20.0)
        .px(5.0)
        .radius(5.0)
        .center()
        .fill(accent_swatch.alpha(0.14))
        .child(text("Aa").font(t.ty_small).color(accent_swatch));

    let preset_trigger = capsule_trigger(
        "appearance-preset-trigger",
        "选择主题预设",
        AppearanceMenuKind::ThemePreset,
        Some(preset_badge),
        active_preset.name.to_owned(),
        140.0,
        false,
    );

    if state.settings.appearance_open_menu == Some(AppearanceMenuKind::ThemePreset) {
        let mut menu_col = col()
            .key("appearance-preset-popover")
            .w(196.0)
            .padding(6.0)
            .gap(2.0);
        for preset in THEME_PRESETS {
            let selected = slot.preset_id.eq_ignore_ascii_case(preset.id);
            let p_bg = swatch_color(
                if editing_dark {
                    preset.dark_bg
                } else {
                    preset.light_bg
                },
                t.content_bg,
            );
            let p_accent = swatch_color(
                if editing_dark {
                    preset.dark_accent
                } else {
                    preset.light_accent
                },
                t.primary_bg,
            );
            let pid = preset.id;
            let mut opt = row()
                .key(format!("appearance-preset-opt-{pid}"))
                .role("button")
                .cursor(cursor)
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(9.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.select_theme_preset(pid, editing_dark);
                })
                .child(
                    row()
                        .size(20.0, 14.0)
                        .radius(4.0)
                        .clip_rounded(4.0)
                        .border(0.5, t.control_border)
                        .child(el().w(10.0).h_full().fill(p_bg))
                        .child(el().w(10.0).h_full().fill(p_accent)),
                )
                .child(
                    text(preset.name)
                        .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
            if !selected {
                opt = opt.hover(t.hover);
            }
            menu_col = menu_col.child(opt);
        }
        mount_appearance_popover(
            "appearance-preset-scrim",
            "appearance-preset-trigger",
            menu_col,
            t,
            layer,
        );
    }

    let theme_controls = row()
        .gap(6.0)
        .center_y()
        .child(import_btn)
        .child(export_btn)
        .child(preset_trigger);

    // ---- Row 3: 强调色 (Preset/自定义 dropdown + [● #RRGGBB] editable hex capsule) ----
    let matched_accent_preset = AccentPreset::ALL
        .iter()
        .copied()
        .find(|p| p.hex(editing_dark).eq_ignore_ascii_case(&accent_hex));
    let accent_dropdown_label = matched_accent_preset
        .map_or("自定义", AccentPreset::label)
        .to_owned();

    let accent_trigger = capsule_trigger(
        "appearance-accent-trigger",
        "选择强调色预设",
        AppearanceMenuKind::AccentPreset,
        None,
        accent_dropdown_label,
        82.0,
        false,
    );

    if state.settings.appearance_open_menu == Some(AppearanceMenuKind::AccentPreset) {
        let mut menu_col = col()
            .key("appearance-accent-popover")
            .w(168.0)
            .padding(6.0)
            .gap(2.0);
        for &preset in AccentPreset::ALL {
            let selected = matched_accent_preset == Some(preset);
            let dot_color = preset.primary_bg(editing_dark);
            let mut opt = row()
                .key(format!("appearance-accent-opt-{preset:?}"))
                .role("button")
                .cursor(cursor)
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(9.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.select_accent_preset(preset, editing_dark);
                })
                .child(
                    el().size(10.0, 10.0)
                        .radius(5.0)
                        .fill(dot_color)
                        .border(0.5, t.hairline),
                )
                .child(
                    text(preset.label())
                        .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
            if !selected {
                opt = opt.hover(t.hover);
            }
            menu_col = menu_col.child(opt);
        }
        mount_appearance_popover(
            "appearance-accent-scrim",
            "appearance-accent-trigger",
            menu_col,
            t,
            layer,
        );
    }

    let accent_hex_capsule = build_hex_color_capsule(
        "appearance-accent-hex",
        "强调色 Hex 值",
        accent_swatch,
        &state.settings.appearance_accent_hex_edit,
        AppearanceHexField::Accent,
        editing_dark,
        t,
    );

    let accent_controls = row()
        .gap(8.0)
        .center_y()
        .child(accent_trigger)
        .child(accent_hex_capsule);

    // ---- Row 4 & 5: 背景 & 前景 editable hex capsules ----
    let bg_hex_capsule = build_hex_color_capsule(
        "appearance-bg-hex",
        "背景色 Hex 值",
        bg_swatch,
        &state.settings.appearance_bg_hex_edit,
        AppearanceHexField::Background,
        editing_dark,
        t,
    );

    let fg_hex_capsule = build_hex_color_capsule(
        "appearance-fg-hex",
        "前景色 Hex 值",
        fg_swatch,
        &state.settings.appearance_fg_hex_edit,
        AppearanceHexField::Foreground,
        editing_dark,
        t,
    );

    // ---- Row 6: 字体 (UI Font selector) ----
    let ui_font_trigger = capsule_trigger(
        "appearance-ui-font-trigger",
        "选择界面字体",
        AppearanceMenuKind::UiFont,
        None,
        slot.ui_font.label().to_owned(),
        92.0,
        false,
    );

    if state.settings.appearance_open_menu == Some(AppearanceMenuKind::UiFont) {
        let mut menu_col = col()
            .key("appearance-ui-font-popover")
            .w(156.0)
            .padding(6.0)
            .gap(2.0);
        for &choice in UiFontChoice::ALL {
            let selected = slot.ui_font == choice;
            menu_col = menu_col.child(build_simple_menu_opt(
                format!("appearance-ui-font-opt-{choice:?}"),
                choice.label(),
                selected,
                t,
                move |s| s.set_appearance_ui_font(choice, editing_dark),
            ));
        }
        mount_appearance_popover(
            "appearance-ui-font-scrim",
            "appearance-ui-font-trigger",
            menu_col,
            t,
            layer,
        );
    }

    // ---- 视觉风格 header (with optional [浅色 | 深色] slot selector when separate_light_dark is ON) ----
    let mut style_header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            text("视觉风格")
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        );
    if state.appearance.separate_light_dark {
        style_header = style_header.child(build_inline_choice_pill(
            "appearance-slot-picker",
            &[("浅色", false), ("深色", true)],
            editing_dark,
            t,
            |s, is_dark| s.set_appearance_editing_dark(is_dark),
        ));
    }

    let primary_rows = col()
        .key("settings-appearance-visual-style")
        .w_full()
        .child(style_header)
        .child(el().h(8.0))
        .child(hairline(t.hairline).w_full())
        .child(flat_row(
            "颜色模式",
            "使用浅色或深色模式，或跟随系统设置",
            mode_cards,
        ))
        .child(hairline(t.hairline).w_full())
        .child(flat_row(
            "主题",
            "先选择一个预设，再调整其颜色和字体",
            theme_controls,
        ))
        .child(hairline(t.hairline).w_full())
        .child(flat_row(
            "强调色",
            "设置高亮显示和选中控件的颜色",
            accent_controls,
        ))
        .child(hairline(t.hairline).w_full())
        .child(flat_row("背景", "设置应用内容的背景颜色", bg_hex_capsule))
        .child(hairline(t.hairline).w_full())
        .child(flat_row("前景", "选择主要文本颜色", fg_hex_capsule))
        .child(hairline(t.hairline).w_full())
        .child(flat_row("字体", "设置菜单和控件的字体", ui_font_trigger));

    // ---- Bottom toggle row: `高级 >` / `高级 ⌄`  +  `重置为默认设置` ----
    let adv_open = state.settings.appearance_advanced_open;
    let adv_toggle_row = row()
        .key("appearance-advanced-bar")
        .w_full()
        .pt(14.0)
        .pb(10.0)
        .center_y()
        .child(
            row()
                .key("appearance-advanced-toggle")
                .role("button")
                .label(if adv_open {
                    "收起高级外观设置"
                } else {
                    "展开高级外观设置"
                })
                .cursor(cursor)
                .h(28.0)
                .px(6.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.settings.appearance_advanced_open = !s.settings.appearance_advanced_open;
                    s.settings.appearance_open_menu = None;
                })
                .child(text("高级").font(t.ty_caption).color(t.text_secondary))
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
                ),
        )
        .child(el().grow(1.0))
        .child(
            el().key("appearance-reset-btn")
                .role("button")
                .label("重置为默认设置")
                .cursor(cursor)
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.reset_appearance_defaults(tx);
                })
                .child(
                    text("重置为默认设置")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        );

    let mut page = col()
        .key("settings-appearance-card")
        .w_full()
        .gap(16.0)
        .child(section_header(
            "外观",
            "选择应用中显示的颜色和字体",
            None,
            t,
        ))
        .child(primary_rows)
        .child(
            col()
                .w_full()
                .child(adv_toggle_row)
                .child(hairline(t.hairline).w_full()),
        );

    // ---- Expanded `高级` Section (14 rows matching ChatGPT Screenshots 2–4) ----
    if adv_open {
        let ui_weight_trigger = capsule_trigger(
            "appearance-ui-weight-trigger",
            "选择界面字体样式",
            AppearanceMenuKind::UiWeight,
            None,
            state.appearance.ui_font_weight.label().to_owned(),
            64.0,
            true,
        );
        if state.settings.appearance_open_menu == Some(AppearanceMenuKind::UiWeight) {
            let mut menu_col = col()
                .key("appearance-ui-weight-popover")
                .w(124.0)
                .padding(6.0)
                .gap(2.0);
            for &w in FontWeightChoice::ALL {
                menu_col = menu_col.child(build_simple_menu_opt(
                    format!("appearance-ui-weight-opt-{w:?}"),
                    w.label(),
                    state.appearance.ui_font_weight == w,
                    t,
                    move |s| s.set_appearance_ui_weight(w),
                ));
            }
            mount_appearance_popover(
                "appearance-ui-weight-scrim",
                "appearance-ui-weight-trigger",
                menu_col,
                t,
                layer,
            );
        }

        let content_font_trigger = capsule_trigger(
            "appearance-content-font-trigger",
            "选择内容字体",
            AppearanceMenuKind::ContentFont,
            None,
            state.appearance.content_font.label().to_owned(),
            124.0,
            false,
        );
        if state.settings.appearance_open_menu == Some(AppearanceMenuKind::ContentFont) {
            let mut menu_col = col()
                .key("appearance-content-font-popover")
                .w(168.0)
                .padding(6.0)
                .gap(2.0);
            for &f in ContentFontChoice::ALL {
                menu_col = menu_col.child(build_simple_menu_opt(
                    format!("appearance-content-font-opt-{f:?}"),
                    f.label(),
                    state.appearance.content_font == f,
                    t,
                    move |s| s.set_appearance_content_font(f),
                ));
            }
            mount_appearance_popover(
                "appearance-content-font-scrim",
                "appearance-content-font-trigger",
                menu_col,
                t,
                layer,
            );
        }

        let content_weight_trigger = capsule_trigger(
            "appearance-content-weight-trigger",
            "选择内容字体粗细",
            AppearanceMenuKind::ContentWeight,
            None,
            state.appearance.content_font_weight.label().to_owned(),
            64.0,
            true,
        );
        if state.settings.appearance_open_menu == Some(AppearanceMenuKind::ContentWeight) {
            let mut menu_col = col()
                .key("appearance-content-weight-popover")
                .w(124.0)
                .padding(6.0)
                .gap(2.0);
            for &w in FontWeightChoice::ALL {
                menu_col = menu_col.child(build_simple_menu_opt(
                    format!("appearance-content-weight-opt-{w:?}"),
                    w.label(),
                    state.appearance.content_font_weight == w,
                    t,
                    move |s| s.set_appearance_content_weight(w),
                ));
            }
            mount_appearance_popover(
                "appearance-content-weight-scrim",
                "appearance-content-weight-trigger",
                menu_col,
                t,
                layer,
            );
        }

        let code_font_trigger = capsule_trigger(
            "appearance-code-font-trigger",
            "选择代码字体",
            AppearanceMenuKind::CodeFont,
            None,
            state.appearance.code_font.label().to_owned(),
            92.0,
            false,
        );
        if state.settings.appearance_open_menu == Some(AppearanceMenuKind::CodeFont) {
            let mut menu_col = col()
                .key("appearance-code-font-popover")
                .w(172.0)
                .padding(6.0)
                .gap(2.0);
            for &f in CodeFontChoice::ALL {
                menu_col = menu_col.child(build_simple_menu_opt(
                    format!("appearance-code-font-opt-{f:?}"),
                    f.label(),
                    state.appearance.code_font == f,
                    t,
                    move |s| s.set_appearance_code_font(f),
                ));
            }
            mount_appearance_popover(
                "appearance-code-font-scrim",
                "appearance-code-font-trigger",
                menu_col,
                t,
                layer,
            );
        }

        let code_weight_trigger = capsule_trigger(
            "appearance-code-weight-trigger",
            "选择代码字体粗细",
            AppearanceMenuKind::CodeWeight,
            None,
            state.appearance.code_font_weight.label().to_owned(),
            64.0,
            true,
        );
        if state.settings.appearance_open_menu == Some(AppearanceMenuKind::CodeWeight) {
            let mut menu_col = col()
                .key("appearance-code-weight-popover")
                .w(124.0)
                .padding(6.0)
                .gap(2.0);
            for &w in FontWeightChoice::ALL {
                menu_col = menu_col.child(build_simple_menu_opt(
                    format!("appearance-code-weight-opt-{w:?}"),
                    w.label(),
                    state.appearance.code_font_weight == w,
                    t,
                    move |s| s.set_appearance_code_weight(w),
                ));
            }
            mount_appearance_popover(
                "appearance-code-weight-scrim",
                "appearance-code-weight-trigger",
                menu_col,
                t,
                layer,
            );
        }

        let separate_now = state.appearance.separate_light_dark;
        let current_dark = t.dark;

        let contrast_control = row()
            .gap(12.0)
            .center_y()
            .child(
                Slider::new(
                    "appearance-contrast-slider",
                    f32::from(state.appearance.contrast),
                )
                .range(0.0..=100.0)
                .step(1.0)
                .label("对比度")
                .hide_label()
                .value_text(format!("{}", state.appearance.contrast))
                .width(172.0)
                .on_change(|s: &mut DesktopState, val: f32, done: bool| {
                    let clamped = val.round().clamp(0.0, 100.0) as u8;
                    s.set_appearance_contrast(clamped, done);
                })
                .build(&t.kit),
            )
            .child(
                el().w(28.0).justify_end().child(
                    text(format!("{}", state.appearance.contrast))
                        .font(t.ty_caption)
                        .color(t.text_primary),
                ),
            );

        let advanced_col = col()
            .key("settings-appearance-advanced")
            .w_full()
            .child(flat_row(
                "界面字号",
                "调整 Pigcode 的基础字号",
                build_px_size_input(
                    "appearance-ui-size",
                    "界面字号",
                    &state.settings.appearance_ui_size_edit,
                    AppearanceFontSizeField::Ui,
                    t,
                ),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "内容字体大小",
                "调整页面使用的基础字号",
                build_px_size_input(
                    "appearance-content-size",
                    "内容字体大小",
                    &state.settings.appearance_content_size_edit,
                    AppearanceFontSizeField::Content,
                    t,
                ),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "代码字体大小",
                "调整聊天和差异视图中代码使用的基础字号",
                build_px_size_input(
                    "appearance-code-size",
                    "代码字体大小",
                    &state.settings.appearance_code_size_edit,
                    AppearanceFontSizeField::Code,
                    t,
                ),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "减少动态效果",
                "减少动画效果或匹配系统设置",
                build_inline_choice_pill(
                    "appearance-motion-pref",
                    &[
                        ("系统", MotionPref::System),
                        ("开启", MotionPref::On),
                        ("关闭", MotionPref::Off),
                    ],
                    state.appearance.reduce_motion,
                    t,
                    |s, pref| s.set_appearance_reduce_motion(pref),
                ),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "分别设置浅色和深色模式",
                "分别选择各自的主题、颜色和字体",
                Switch::new(separate_now)
                    .flat()
                    .label("分别设置浅色和深色模式")
                    .hide_label()
                    .on_toggle(move |s: &mut DesktopState| {
                        s.set_appearance_separate_light_dark(!separate_now, current_dark);
                    })
                    .build(&t.kit),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "界面字体样式",
                "调整界面文字的粗细和样式",
                ui_weight_trigger,
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "内容字体",
                "设置聊天消息和页面的字体",
                row()
                    .gap(6.0)
                    .center_y()
                    .child(content_font_trigger)
                    .child(content_weight_trigger),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "代码字体",
                "设置代码字体",
                row()
                    .gap(6.0)
                    .center_y()
                    .child(code_font_trigger)
                    .child(code_weight_trigger),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "半透明侧边栏",
                "让背景透过侧边栏显示",
                Switch::new(state.frosted_chrome)
                    .flat()
                    .label("半透明侧边栏")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        s.frosted_chrome = !s.frosted_chrome;
                        s.persist_ui_prefs();
                    })
                    .build(&t.kit),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "对比度",
                "调整文字和控件与背景的对比度",
                contrast_control,
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "智能标点",
                "在输入时自动设置引号、破折号、省略号、箭头和数学符号的格式",
                Switch::new(state.appearance.smart_punctuation)
                    .flat()
                    .label("智能标点")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        s.appearance.smart_punctuation = !s.appearance.smart_punctuation;
                        s.persist_ui_prefs();
                    })
                    .build(&t.kit),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "页面全宽显示",
                "以全宽显示页面，仅影响你的视图",
                Switch::new(state.appearance.full_width_page)
                    .flat()
                    .label("页面全宽显示")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        s.appearance.full_width_page = !s.appearance.full_width_page;
                        s.persist_ui_prefs();
                    })
                    .build(&t.kit),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "差异标记",
                "使用颜色或 +/- 标记显示更改",
                build_inline_choice_pill(
                    "appearance-diff-markers",
                    &[
                        ("颜色", DiffMarkerStyle::Color),
                        ("+/-", DiffMarkerStyle::PlusMinus),
                    ],
                    state.appearance.diff_marker_style,
                    t,
                    |s, style| s.set_appearance_diff_marker_style(style),
                ),
            ))
            .child(hairline(t.hairline).w_full())
            .child(flat_row(
                "使用指针光标",
                "悬停交互元素时切换为指针光标",
                Switch::new(state.appearance.pointer_cursor)
                    .flat()
                    .label("使用指针光标")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        s.appearance.pointer_cursor = !s.appearance.pointer_cursor;
                        s.persist_ui_prefs();
                    })
                    .build(&t.kit),
            ));

        page = page.child(advanced_col);
    }

    page
}

/// Miniature window thumbnail card for `颜色模式` (Split System / Light / Dark), matching ChatGPT.
fn build_color_mode_card(mode: ThemeMode, active: bool, t: &PigcodeTheme) -> El {
    let light_bg = hex_rgb(0xFF, 0xFF, 0xFF);
    let light_side = hex_rgb(0xF4, 0xF4, 0xF6);
    let light_line = hex_rgb(0xE2, 0xE2, 0xE7);
    let dark_bg = hex_rgb(0x18, 0x18, 0x1B);
    let dark_side = hex_rgb(0x24, 0x24, 0x28);
    let dark_line = hex_rgb(0x3B, 0x3B, 0x42);
    let accent = t.primary_bg;

    let mini_pane = |bg: Color, side: Color, line: Color| {
        row()
            .w_full()
            .h_full()
            .fill(bg)
            .child(
                col()
                    .w(18.0)
                    .h_full()
                    .fill(side)
                    .px(3.5)
                    .py(5.0)
                    .gap(3.0)
                    .child(el().w(6.0).h(2.5).radius(1.0).fill(line))
                    .child(el().w(10.0).h(2.5).radius(1.0).fill(line))
                    .child(el().w(8.0).h(2.5).radius(1.0).fill(line)),
            )
            .child(
                col()
                    .grow(1.0)
                    .h_full()
                    .px(6.0)
                    .py(7.0)
                    .gap(4.0)
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .child(el().w(20.0).h(4.0).radius(2.0).fill(accent)),
                    )
                    .child(el().w(30.0).h(3.0).radius(1.5).fill(line))
                    .child(el().w(24.0).h(3.0).radius(1.5).fill(line))
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .child(el().w(14.0).h(4.0).radius(2.0).fill(accent.alpha(0.7))),
                    ),
            )
    };

    let preview = match mode {
        ThemeMode::Light => mini_pane(light_bg, light_side, light_line),
        ThemeMode::Dark => mini_pane(dark_bg, dark_side, dark_line),
        ThemeMode::System => row()
            .w_full()
            .h_full()
            .child(
                row()
                    .w(34.0)
                    .h_full()
                    .fill(light_bg)
                    .child(
                        col()
                            .w(12.0)
                            .h_full()
                            .fill(light_side)
                            .px(2.5)
                            .py(5.0)
                            .gap(3.0)
                            .child(el().w(5.0).h(2.5).radius(1.0).fill(light_line))
                            .child(el().w(7.0).h(2.5).radius(1.0).fill(light_line)),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .h_full()
                            .px(4.0)
                            .py(8.0)
                            .gap(4.0)
                            .child(el().w(14.0).h(3.0).radius(1.5).fill(light_line))
                            .child(el().w(11.0).h(3.0).radius(1.5).fill(light_line)),
                    ),
            )
            .child(
                col()
                    .grow(1.0)
                    .h_full()
                    .fill(dark_bg)
                    .px(5.0)
                    .py(7.0)
                    .gap(4.0)
                    .child(
                        row()
                            .w_full()
                            .justify_end()
                            .child(el().w(15.0).h(4.0).radius(2.0).fill(accent)),
                    )
                    .child(el().w(22.0).h(3.0).radius(1.5).fill(dark_line))
                    .child(el().w(16.0).h(3.0).radius(1.5).fill(dark_line)),
            ),
    };

    let inner_window = el()
        .w_full()
        .h_full()
        .radius(6.5)
        .clip_rounded(6.5)
        .border(0.5, t.hairline)
        .child(preview);

    let border_w = if active { 2.0 } else { 1.0 };
    let border_color = if active {
        t.primary_bg
    } else {
        t.control_border
    };

    let mut card = el()
        .key(format!("appearance-mode-card-{mode:?}"))
        .role("button")
        .label(format!("{}颜色模式", mode.label()))
        .cursor(t.interactive_cursor())
        .size(72.0, 50.0)
        .padding(if active { 2.0 } else { 1.0 })
        .radius(9.0)
        .fill(t.content_bg)
        .border(border_w, border_color)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.set_theme_mode(mode, tx);
        })
        .child(inner_window);
    if !active {
        card = card.hover(t.hover);
    }
    card
}

/// Editable `[● #RRGGBB]` color capsule used by `强调色`, `背景`, and `前景`.
fn build_hex_color_capsule(
    key: &'static str,
    label: &'static str,
    dot_color: Color,
    edit: &rune::TextEdit,
    field: AppearanceHexField,
    editing_dark: bool,
    t: &PigcodeTheme,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder("#FFFFFF")
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None)
        .on_edit(move |s: &mut DesktopState| match field {
            AppearanceHexField::Accent => &mut s.settings.appearance_accent_hex_edit,
            AppearanceHexField::Background => &mut s.settings.appearance_bg_hex_edit,
            AppearanceHexField::Foreground => &mut s.settings.appearance_fg_hex_edit,
        })
        .on_change(move |s: &mut DesktopState, _tx: &mut Tx| {
            s.apply_appearance_hex_input(field, editing_dark);
        })
        .build(&t.kit);

    row()
        .key(key)
        .h(32.0)
        .w(112.0)
        .pl(10.0)
        .pr(6.0)
        .gap(7.0)
        .center_y()
        .radius(16.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            el().size(12.0, 12.0)
                .radius(6.0)
                .fill(dot_color)
                .border(0.5, t.control_border),
        )
        .child(el().grow(1.0).shrink().min_w(0.0).child(input))
}

/// Compact numeric `[14] px` box used by `界面字号`, `内容字体大小`, and `代码字体大小`.
fn build_px_size_input(
    key: &'static str,
    label: &'static str,
    edit: &rune::TextEdit,
    field: AppearanceFontSizeField,
    t: &PigcodeTheme,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .text_style(t.ty_ui)
        .height(26.0)
        .width(None)
        .on_edit(move |s: &mut DesktopState| match field {
            AppearanceFontSizeField::Ui => &mut s.settings.appearance_ui_size_edit,
            AppearanceFontSizeField::Content => &mut s.settings.appearance_content_size_edit,
            AppearanceFontSizeField::Code => &mut s.settings.appearance_code_size_edit,
        })
        .on_change(move |s: &mut DesktopState, _tx: &mut Tx| {
            s.apply_appearance_font_size(field);
        })
        .build(&t.kit);

    row()
        .key(key)
        .gap(7.0)
        .center_y()
        .child(
            el().w(58.0)
                .h(30.0)
                .px(8.0)
                .radius(8.0)
                .center_y()
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(input),
        )
        .child(text("px").font(t.ty_caption).color(t.text_muted))
}

/// Quiet ChatGPT-style inline text choice bar (e.g. `[系统] 开启 关闭` or `[颜色] +/-`).
fn build_inline_choice_pill<T: Copy + PartialEq + 'static>(
    key: &'static str,
    options: &[(&'static str, T)],
    current: T,
    t: &PigcodeTheme,
    on_select: fn(&mut DesktopState, T),
) -> El {
    let cursor = t.interactive_cursor();
    let mut bar = row().key(key).gap(4.0).center_y();
    for (idx, &(label_str, val)) in options.iter().enumerate() {
        let active = current == val;
        let mut item = el()
            .key(format!("{key}-{idx}"))
            .role("button")
            .label(label_str)
            .cursor(cursor)
            .h(28.0)
            .px(10.0)
            .radius(8.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| on_select(s, val))
            .child(
                text(label_str)
                    .font(if active { t.ty_ui_medium } else { t.ty_caption })
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_muted
                    }),
            );
        if !active {
            item = item.hover(t.hover).press(t.selected);
        }
        bar = bar.child(item);
    }
    bar
}

fn build_simple_menu_opt(
    key: String,
    label_str: &'static str,
    selected: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut opt = row()
        .key(key)
        .role("button")
        .cursor(t.interactive_cursor())
        .w_full()
        .h(30.0)
        .px(10.0)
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
            text(label_str)
                .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
    if !selected {
        opt = opt.hover(t.hover);
    }
    opt
}

fn mount_appearance_popover(
    scrim_key: &'static str,
    anchor_key: &'static str,
    menu_col: El,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim(scrim_key, |s: &mut DesktopState| {
        s.settings.appearance_open_menu = None;
    }));
    let surface = popover::raised(&t.kit, menu_col, 10.0);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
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
        let hid_reconnect = host.id.clone();
        let hid_remove = host.id.clone();
        let status_el = if host.online {
            let mut st = row()
                .gap(8.0)
                .center_y()
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                        .child(text("在线").font(t.ty_caption).color(t.text_secondary)),
                );
            if !host.is_local && state.live_mode {
                st = st.child(
                    el().key(format!("host-remove-{}", host.id))
                        .role("button")
                        .h(24.0)
                        .px(8.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.remove_remote_host(&hid_remove);
                        })
                        .child(text("移除").font(t.ty_small).color(t.danger)),
                );
            }
            st
        } else {
            let mut st = row()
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
                            s.reconnect_remote_host(&hid_reconnect);
                        })
                        .child(text("重连").font(t.ty_small).color(t.text_body)),
                );
            if !host.is_local && state.live_mode {
                st = st.child(
                    el().key(format!("host-remove-{}", host.id))
                        .role("button")
                        .h(24.0)
                        .px(8.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.remove_remote_host(&hid_remove);
                        })
                        .child(text("移除").font(t.ty_small).color(t.danger)),
                );
            }
            st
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

    // Connect a new remote Host (paste `pigcode://pair?v=1&...` URI or JSON).
    let mut connect_remote_card = col()
        .key("settings-connect-remote-card")
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(text("连接远程主机").font(t.ty_ui_medium).color(t.text_primary))
        .child(
            text("在远程机器运行 `pigcode pair --role desktop`，将生成的 pigcode://pair 链接或 JSON 粘贴到此处")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            row()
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
                            TextInput::new(&state.settings.remote_pair_input)
                                .plain()
                                .label("远程主机配对链接")
                                .placeholder("pigcode://pair?v=1&d=...")
                                .width(None)
                                .on_edit(|s: &mut DesktopState| &mut s.settings.remote_pair_input)
                                .build(&t.kit),
                        ),
                )
                .child(
                    el().key("remote-pair-connect-btn")
                        .role("button")
                        .h(32.0)
                        .px(12.0)
                        .radius(6.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| s.start_remote_host_pairing())
                        .child(text("配对并连接").font(t.ty_caption).color(t.primary_fg)),
                ),
        );

    if let Some(banner) = &state.settings.remote_pairing_banner {
        let banner_el = match banner {
            RemotePairingBanner::Connecting => text("正在通过 LAN / 中继建立 Noise IK 加密握手…")
                .font(t.ty_caption)
                .color(t.text_secondary),
            RemotePairingBanner::AwaitingApproval {
                host_name,
                verification_code,
            } => text(format!(
                "已连接「{host_name}」，请在远程主机确认 6 位验证码：{}",
                format_six_digit_code(verification_code)
            ))
            .font(t.ty_ui_medium)
            .color(t.text_primary),
            RemotePairingBanner::Failed(err) => text(format!("连接失败：{err}"))
                .font(t.ty_caption)
                .color(t.danger)
                .wrap(),
        };
        connect_remote_card = connect_remote_card.child(
            el().w_full()
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.field_bg)
                .child(banner_el),
        );
    }

    // Host-side pairing invitation card (real QR code + live 6-digit confirmation!).
    let role_seg = SegmentedControl::new(
        &["手机端 · 受限权限", "远程主机 · 完整控制"],
        Some(usize::from(!state.settings.pairing_role_mobile)),
    )
    .label("配对角色")
    .fit()
    .on_pick(|s: &mut DesktopState, idx, _tx: &mut Tx| {
        s.settings.pairing_role_mobile = idx == 0;
        if s.live_mode && s.settings.active_pairing.is_some() {
            let role = if s.settings.pairing_role_mobile {
                DeviceRole::Mobile
            } else {
                DeviceRole::Desktop
            };
            s.start_pairing(role);
        }
    })
    .build(&t.kit);

    let active_pairing = state.settings.active_pairing.as_ref();
    let qr_payload = active_pairing.map(|p| {
        p.started
            .pairing_uri
            .as_deref()
            .unwrap_or(p.started.payload_json.as_str())
    });
    let qr_card = match qr_payload {
        Some(data) => build_real_qr_matrix(data, t),
        None => build_monochrome_qr_preview(t),
    };

    let incoming_code = active_pairing
        .and_then(|p| p.view.as_ref())
        .and_then(|v| v.verification_code.as_deref());
    let incoming_device = active_pairing
        .and_then(|p| p.view.as_ref())
        .and_then(|v| v.device_name.as_deref());

    let copy_value = active_pairing
        .map(|p| {
            p.started
                .pairing_uri
                .clone()
                .unwrap_or_else(|| p.started.payload_json.clone())
        })
        .unwrap_or_else(|| "482916".into());

    let mut right_pairing_col = col().grow(1.0).gap(10.0);
    if !state.live_mode {
        right_pairing_col = right_pairing_col
            .child(text("一次性配对码").font(t.ty_caption).color(t.text_muted))
            .child(text("482 916").font(t.ty_greeting).color(t.text_primary));
    } else if let Some(code) = incoming_code {
        let dev_label = incoming_device.unwrap_or("新设备");
        right_pairing_col = right_pairing_col
            .child(
                text(format!("设备「{dev_label}」请求配对 · 请核对 6 位验证码"))
                    .font(t.ty_caption)
                    .color(t.warning),
            )
            .child(
                text(format_six_digit_code(code))
                    .font(t.ty_greeting)
                    .color(t.text_primary),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(
                        el().key("pairing-confirm-btn")
                            .role("button")
                            .h(28.0)
                            .px(12.0)
                            .radius(6.0)
                            .center()
                            .fill(t.primary_bg)
                            .on_press(|s: &mut DesktopState| s.confirm_pairing())
                            .child(text("确认配对").font(t.ty_caption).color(t.primary_fg)),
                    )
                    .child(
                        el().key("pairing-cancel-btn")
                            .role("button")
                            .h(28.0)
                            .px(10.0)
                            .radius(6.0)
                            .center()
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .on_press(|s: &mut DesktopState| s.cancel_pairing())
                            .child(text("取消").font(t.ty_caption).color(t.text_body)),
                    ),
            );
    } else if active_pairing.is_some() {
        right_pairing_col = right_pairing_col
            .child(text("配对二维码已就绪").font(t.ty_ui_medium).color(t.text_primary))
            .child(
                text("请使用 Pigcode 手机端扫码，或复制链接粘贴到另一台桌面端；对端连接后将自动弹出 6 位验证码。")
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .wrap(),
            );
    } else {
        right_pairing_col = right_pairing_col
            .child(text("尚未开启配对会话").font(t.ty_ui_medium).color(t.text_primary))
            .child(
                text("点击「开启配对」生成有效期 3 分钟的一次性配对二维码与链接。")
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .wrap(),
            );
    }

    right_pairing_col = right_pairing_col
        .child(
            text(if state.settings.pairing_role_mobile {
                "权限：手机端仅允许查看会话、审批与发送消息（需先在下方守护进程页配置中继）"
            } else {
                "权限：远程主机允许完整文件、终端与守护进程管理（支持 LAN 直连或中继）"
            })
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap(),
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
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            if s.live_mode && s.settings.active_pairing.is_none() {
                                let role = if s.settings.pairing_role_mobile {
                                    DeviceRole::Mobile
                                } else {
                                    DeviceRole::Desktop
                                };
                                s.start_pairing(role);
                            } else {
                                tx.copy(&copy_value);
                                s.show_toast("已复制配对凭据");
                            }
                        })
                        .child(
                            text(if state.live_mode && active_pairing.is_none() {
                                "开启配对"
                            } else if state.live_mode {
                                "复制配对链接"
                            } else {
                                "复制配对码"
                            })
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
                            let role = if s.settings.pairing_role_mobile {
                                DeviceRole::Mobile
                            } else {
                                DeviceRole::Desktop
                            };
                            s.start_pairing(role);
                        })
                        .child(text("刷新").font(t.ty_caption).color(t.text_body)),
                ),
        );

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
                        .child(text("快速配对（本机）").font(t.ty_ui_medium).color(t.text_primary))
                        .child(
                            text("扫码或复制配对链接，自动优先局域网直连，跨网走盲转中继")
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
                .child(right_pairing_col),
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
        .child(connect_remote_card)
        .child(pairing_card)
}

fn build_mobile_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let lan_desc = state
        .local_lan_addr
        .as_deref()
        .map(|a| format!("局域网监听中：{a}"))
        .unwrap_or_else(|| "与手机端处于同一局域网时跳过中继直接建立加密连接".into());
    let relay_desc = match &state.settings.relay_view {
        Some(rv) if rv.configured && rv.connected => {
            format!("已连接中继：{}", rv.relay_url.as_deref().unwrap_or(""))
        }
        Some(rv) if rv.configured => {
            format!("已配置中继（重连中）：{}", rv.relay_url.as_deref().unwrap_or(""))
        }
        _ => "未配置中继；前往「守护进程、中继与识别色」填写中继地址后可外网访问".into(),
    };

    let channel_card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "局域网直连（LAN）",
            &lan_desc,
            text(if state.local_lan_addr.is_some() || !state.live_mode {
                "运行中"
            } else {
                "已关闭"
            })
            .font(t.ty_caption)
            .color(t.success),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "盲转中继（Relay）",
            &relay_desc,
            text(
                if state
                    .settings
                    .relay_view
                    .as_ref()
                    .is_some_and(|r| r.connected)
                {
                    "已连接"
                } else if state
                    .settings
                    .relay_view
                    .as_ref()
                    .is_some_and(|r| r.configured)
                {
                    "已配置"
                } else {
                    "未配置"
                },
            )
            .font(t.ty_caption)
            .color(t.text_secondary),
            t,
        ));

    let mut devices_card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline);

    if state.live_mode {
        if state.settings.devices.is_empty() {
            devices_card = devices_card.child(
                el().w_full().px(16.0).py(16.0).child(
                    text("尚未配对任何手机端或远程桌面设备")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for (idx, dev) in state.settings.devices.iter().enumerate() {
                if idx > 0 {
                    devices_card = devices_card.child(hairline(t.hairline).w_full());
                }
                let glyph = match dev.platform {
                    DevicePlatform::Ios | DevicePlatform::Android => &icons::SMARTPHONE,
                    DevicePlatform::Macos | DevicePlatform::Linux | DevicePlatform::Windows => {
                        &icons::LAPTOP
                    }
                };
                let role_txt = match dev.role {
                    DeviceRole::Mobile => "手机端 · 受限权限",
                    DeviceRole::Desktop => "远程桌面 · 完整控制",
                };
                let seen_txt = if dev.online {
                    "当前在线".into()
                } else if let Some(seen) = &dev.last_seen_at {
                    format!("最近活跃 {}", format_relative_timestamp(seen))
                } else {
                    "离线".into()
                };
                devices_card = devices_card.child(paired_device_row(
                    dev.device_id.0.clone(),
                    glyph,
                    dev.name.clone(),
                    format!("{role_txt} · {seen_txt}"),
                    dev.online,
                    t,
                ));
            }
        }
    } else {
        devices_card = devices_card
            .child(paired_device_row(
                "dev-iphone".into(),
                &icons::SMARTPHONE,
                "iPhone 16 Pro".into(),
                "手机端 · 受限权限 · 3 分钟前活跃".into(),
                true,
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(paired_device_row(
                "dev-studio".into(),
                &icons::LAPTOP,
                "Studio Mac".into(),
                "远程桌面 · 完整控制 · 昨天活跃".into(),
                false,
                t,
            ));
    }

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
            "查看连接通道与已配对的手机端和远程桌面设备",
            None,
            t,
        ))
        .child(channel_card)
        .child(text("已配对设备").font(t.ty_caption).color(t.text_muted))
        .child(devices_card)
        .child(pair_link)
}

fn build_general_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let perm_idx = match state.settings.default_permission_mode {
        PermissionMode::FullAccess => 0,
        PermissionMode::AutoAcceptEdits => 1,
        PermissionMode::ApprovalRequired | PermissionMode::Auto => 2,
    };
    let perm_seg = SegmentedControl::new(&["完全访问", "自动编辑", "执行前确认"], Some(perm_idx))
        .label("默认权限策略")
        .fit()
        .on_pick(|s: &mut DesktopState, idx, _tx: &mut Tx| {
            let mode = match idx {
                0 => PermissionMode::FullAccess,
                1 => PermissionMode::AutoAcceptEdits,
                _ => PermissionMode::ApprovalRequired,
            };
            s.settings.default_permission_mode = mode;
            s.selected_permission_mode = mode;
            s.persist_ui_prefs();
        })
        .build(&t.kit);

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
                    s.persist_ui_prefs();
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "默认权限策略",
            "新建会话时默认采用的 Agent 工具执行权限级别",
            perm_seg,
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
    let active_host = state
        .hosts
        .iter()
        .find(|h| h.id == state.settings.active_host_id)
        .or_else(|| state.hosts.first());

    let active_host_id = active_host
        .map(|h| h.id.clone())
        .unwrap_or_else(|| state.settings.active_host_id.clone());
    let active_dot = active_host.map_or(HostDotColor::Blue, |h| h.dot);
    let active_online = active_host.is_some_and(|h| h.online);

    let mut dots = row().gap(8.0).center_y();
    for dot in HostDotColor::ALL {
        let selected = active_dot == *dot;
        let hid = active_host_id.clone();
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
                    s.set_host_dot_color(&hid, *dot);
                })
                .child(el().size(14.0, 14.0).radius(7.0).fill(dot.color(t.dark))),
        );
    }

    let host_name_control = row()
        .gap(6.0)
        .center_y()
        .child(
            el().w(180.0)
                .radius(6.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&state.settings.host_name_edit)
                        .plain()
                        .label("主机名称")
                        .placeholder("主机显示名称")
                        .width(None)
                        .on_edit(|s: &mut DesktopState| &mut s.settings.host_name_edit)
                        .build(&t.kit),
                ),
        )
        .child(
            el().key("settings-save-host-name")
                .role("button")
                .h(28.0)
                .px(10.0)
                .radius(6.0)
                .center()
                .fill(t.primary_bg)
                .on_press(|s: &mut DesktopState| s.save_host_name())
                .child(text("保存").font(t.ty_caption).color(t.primary_fg)),
        );

    let profile_desc = state
        .local_profile_dir
        .as_ref()
        .map(|p| format!("数据目录：{}", p.display()))
        .unwrap_or_else(|| "通过本地内核或 E2EE 通道保持项目与 PTY 持久运行".into());

    let mut card = col()
        .w_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(settings_row(
            "主机显示名称",
            "在手机端与其他远程桌面端展示的当前主机名称",
            host_name_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "主机识别色",
            "仅在侧栏远端会话元信息行与主机列表以 6px 小圆点呈现",
            dots,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_row(
            "主机守护进程状态",
            &profile_desc,
            text(if active_online {
                "运行中 · v1"
            } else {
                "离线 · 仅本地缓存"
            })
            .font(t.ty_caption)
            .color(if active_online {
                t.success
            } else {
                t.text_muted
            }),
            t,
        ));

    if let Some(err) = &state.local_host_error {
        card = card
            .child(hairline(t.hairline).w_full())
            .child(
                el().w_full().px(16.0).py(12.0).child(
                    text(err.clone())
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap(),
                ),
            );
    }

    let relay_status_txt = match &state.settings.relay_view {
        Some(rv) if rv.connected => "已连接",
        Some(rv) if rv.configured => "已保存（重连中）",
        _ => "未配置",
    };

    let relay_card = col()
        .key("settings-relay-card")
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("盲转中继（Relay）配置")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    text(relay_status_txt)
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text("中继地址")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .w(68.0),
                )
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .radius(6.0)
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .child(
                            TextInput::new(&state.settings.relay_url_edit)
                                .plain()
                                .label("中继地址")
                                .placeholder("https://relay.example.com")
                                .width(None)
                                .on_edit(|s: &mut DesktopState| &mut s.settings.relay_url_edit)
                                .build(&t.kit),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text("访问令牌")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .w(68.0),
                )
                .child(
                    el().grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .radius(6.0)
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .child(
                            TextInput::new(&state.settings.relay_token_edit)
                                .plain()
                                .label("访问令牌")
                                .placeholder("填写中继服务端配置的 Token")
                                .width(None)
                                .on_edit(|s: &mut DesktopState| &mut s.settings.relay_token_edit)
                                .build(&t.kit),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(
                    el().key("settings-relay-clear")
                        .role("button")
                        .h(28.0)
                        .px(10.0)
                        .radius(6.0)
                        .center()
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| s.clear_relay_config())
                        .child(text("清除").font(t.ty_caption).color(t.text_secondary)),
                )
                .child(
                    el().key("settings-relay-save")
                        .role("button")
                        .h(28.0)
                        .px(12.0)
                        .radius(6.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press(|s: &mut DesktopState| s.save_relay_config())
                        .child(text("测试并保存").font(t.ty_caption).color(t.primary_fg)),
                ),
        );

    col()
        .w_full()
        .gap(16.0)
        .child(section_header(
            "守护进程、中继与识别色",
            "配置当前所选主机的名称、识别圆点颜色、盲转中继与后台状态",
            None,
            t,
        ))
        .child(card)
        .child(relay_card)
}

fn settings_row(title: &'static str, desc: &str, control: El, t: &PigcodeTheme) -> El {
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
                .child(text(desc.to_owned()).font(t.ty_caption).color(t.text_secondary).wrap()),
        )
        .child(control)
}

fn paired_device_row(
    device_id: String,
    glyph: &'static Icon,
    name: String,
    meta: String,
    online: bool,
    t: &PigcodeTheme,
) -> El {
    let revoke_id = device_id.clone();
    row()
        .key(format!("paired-dev-{device_id}"))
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
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text(name).font(t.ty_ui_medium).color(t.text_primary))
                        .children(online.then(|| {
                            el().size(6.0, 6.0).radius(3.0).fill(t.success)
                        })),
                )
                .child(text(meta).font(t.ty_caption).color(t.text_muted)),
        )
        .child(
            el().key(format!("dev-revoke-{device_id}"))
                .role("button")
                .h(26.0)
                .px(10.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.revoke_device(&revoke_id);
                })
                .child(text("吊销").font(t.ty_caption).color(t.danger)),
        )
}

/// Renders a real scannable monochrome QR code from `payload` using the `qrcode` crate.
fn build_real_qr_matrix(payload: &str, t: &PigcodeTheme) -> El {
    let Ok(code) = QrCode::new(payload.as_bytes()) else {
        return build_monochrome_qr_preview(t);
    };
    let width = code.width();
    let colors = code.to_colors();
    let target_px = 148.0_f32;
    let cell = (target_px / (width.max(1) as f32)).clamp(2.0, 6.0);
    let dark_fill = crate::ui::theme::hex_rgb(0x14, 0x14, 0x14);

    let mut grid = col()
        .key("real-pairing-qr")
        .padding(8.0)
        .radius(10.0)
        .fill(Color::WHITE)
        .border(0.5, t.hairline);

    for r in 0..width {
        let mut r_el = row();
        for c in 0..width {
            let is_dark = matches!(colors[r * width + c], qrcode::Color::Dark);
            r_el = r_el.child(el().size(cell, cell).fill(if is_dark {
                dark_fill
            } else {
                Color::WHITE
            }));
        }
        grid = grid.child(r_el);
    }
    grid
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

fn format_six_digit_code(code: &str) -> String {
    let digits: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        code.to_owned()
    }
}

fn agent_glyph(id: &str) -> &'static Icon {
    if id.starts_with("claude") {
        &icons::SPARK
    } else if id.starts_with("codex") {
        &icons::LAYERS
    } else if id.starts_with("antigravity") || id.starts_with("gemini") {
        &icons::CUBE_LOGO
    } else {
        &icons::BOT
    }
}

fn vertical_hairline(t: &PigcodeTheme) -> El {
    el().w(1.0).h_full().fill(t.hairline).hairline()
}
