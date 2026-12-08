//! Settings main pane on unified `pane_bg` (720px centered single column or full-width mode),
//! styled after macOS System Settings & OpenBot grouped bordered cards:
//! - Quiet section headers above rounded `12px` cards with crisp `1px` borders and hairline row dividers.
//! - Translucent frosted cards in `透明窗口` mode; solid OpenBot-aligned grouped cards otherwise.
//! - Unified controls: `Switch::flat()`, quiet inline choice pills, rounded capsule dropdowns/buttons,
//!   anchored popovers, zero secondary hover on active items, and live `t.interactive_cursor()`.

use pigcode_protocol::relay::RelayApnsEnvironment;
use pigcode_protocol::{
    AgentInstanceOption, AgentModelSelection, DevicePlatform, DeviceRole, DeviceSummary,
    PermissionMode,
};
use rune::{
    Anim, Color, Cursor, Curve, Drag, Easing, El, Icon, Phase, ScrollSpec, Transition, Tx, col, el,
    hairline, icon, row, text,
};
use rune_kit::{Placement, Slider, Switch, TextInput, popover, scrim};

use crate::app_update::{CURRENT_APP_VERSION, current_arch_badge, format_download_bytes};
use crate::host_bridge::format_relative_timestamp;
use crate::state::{
    AppUpdatePhase, AppearanceFontSizeField, AppearanceHexField, AppearanceMenuKind, DesktopState,
    GeneralDefaultsMenu, RemoteHostDialog, RemotePairingBanner, RunningSendMode, SettingsSection,
};
use crate::state_sync::parse_pair_link_preview;
use crate::ui::icons;
use crate::ui::theme::{
    AccentPreset, CodeFontChoice, ContentFontChoice, DiffMarkerStyle, FontWeightChoice,
    HostDotColor, MotionPref, PigcodeTheme, THEME_PRESETS, ThemeMode, UiFontChoice,
    find_theme_preset, hex_rgb, hsv_to_color, parse_hex_rgb,
};

pub fn build_settings_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let section = state.settings.section;
    let page = match section {
        SettingsSection::General => build_general_section(state, t, layer),
        SettingsSection::Appearance => build_appearance_section(state, t, layer),
        SettingsSection::Mobile => build_mobile_section(state, t),
        SettingsSection::RemoteHosts => build_remote_hosts_section(state, t, layer),
        SettingsSection::Agents => super::settings_agents::build_agents_section(state, t, layer),
        SettingsSection::Subagents => {
            super::settings_subagents::build_subagents_section(state, t, layer)
        }
        SettingsSection::Mcp => super::settings_mcp::build_mcp_section(state, t, layer),
        SettingsSection::Skills => super::settings_skills::build_skills_section(state, t, layer),
        SettingsSection::BrowserUse => {
            super::settings_computer_use::build_browser_use_section(state, t, layer)
        }
        SettingsSection::ComputerUse => {
            super::settings_computer_use::build_computer_use_section(state, t)
        }
        SettingsSection::Daemon => build_daemon_section(state, t),
    };

    if let Some(target) = &state.settings.pending_revoke {
        let host_name = state
            .host_meta(&target.host_id.0)
            .map_or(target.host_id.0.as_str(), |h| &h.name);
        mount_revoke_confirmation(&target.name, host_name, t, layer);
    }
    let is_agent_page = section == SettingsSection::Agents;
    let content = col()
        .key("settings-content-column")
        .w_full()
        .instant_entrances()
        .child(page);
    let mut content = if is_agent_page {
        content.grow(1.0).shrink().min_h(0.0)
    } else {
        content.pb(28.0).gap(20.0)
    };
    if !state.appearance.full_width_page {
        content = content.max_w(if is_agent_page { 920.0 } else { 720.0 });
    }

    // Keep the entire page on one presence track. A route change also gets a fresh scroll view.
    let key = match section {
        SettingsSection::Skills if state.settings.skill_editor.open => {
            "settings-page-Skills-editor".into()
        }
        SettingsSection::Subagents if state.subagent_editor.editing_id.is_some() => {
            "settings-page-Subagents-editor".into()
        }
        _ => format!("settings-page-{section:?}"),
    };
    let viewport = col()
        .key(key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .items_center()
        .child(content);
    let viewport = if is_agent_page {
        viewport.px(28.0).pt(20.0)
    } else {
        viewport.px(32.0).py(24.0).scroll(ScrollSpec {
            stick_bottom: false,
        })
    };
    let viewport = if t.reduce_motion {
        viewport.transition(Transition::none())
    } else {
        viewport
            .transition(Transition::opacity())
            .transition_motion(Curve::tween(0.14, Easing::EASE_OUT), Anim::INSTANT)
            .enter_in_instant()
    };

    col()
        .key("settings-main-scroll")
        .grow(1.0)
        .shrink()
        .min_w(340.0)
        .h_full()
        .min_h(0.0)
        .fill(t.pane_bg)
        .child(viewport)
}

pub(crate) fn section_header(
    title: &'static str,
    subtitle: &'static str,
    trailing: Option<El>,
    t: &PigcodeTheme,
) -> El {
    let heading = row()
        .w_full()
        .center_y()
        .gaps(8.0, 12.0)
        .flex_wrap()
        .child(
            text(title)
                .font(t.ty_page_title)
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(trailing);
    let mut header = col()
        .key("settings-section-header")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(heading);
    if !subtitle.is_empty() {
        header = header.child(
            text(subtitle)
                .key("settings-section-subtitle")
                .w_full()
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    header
}

/// Shared macOS System Settings group header positioned quietly above a grouped bordered card.
pub(crate) fn settings_group_header(
    title: impl Into<String>,
    trailing: Option<El>,
    t: &PigcodeTheme,
) -> El {
    row()
        .w_full()
        .px(4.0)
        .center_y()
        .gap(12.0)
        .child(
            text(title.into())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
        .children(trailing)
}

/// Shared macOS System Settings grouped rounded card (`12px` radius, `1px` crisp non-hit top rim
/// border so row hover states and hairlines never clip or paint over the card's outer border).
pub(crate) fn settings_group_card(body: El, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .radius(12.0)
        .fill(t.settings_card_bg)
        .clip_rounded(12.0)
        .child(body)
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(12.0)
                .border(1.0, t.settings_card_border)
                .a11y_hidden(),
        )
}

/// Quiet borderless icon back button for Settings sub-views (`Subagents` editor, `Skills` editor),
/// keeping the sub-page title clean and aligned without a clunky bordered pill next to the heading.
pub(crate) fn settings_back_btn(
    key: impl Into<String>,
    label: &'static str,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    instant_interactive(
        el().key(key.into())
            .role("button")
            .label(label)
            .help(label)
            .cursor(t.interactive_cursor())
            .size(28.0, 28.0)
            .radius(8.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(on_press)
            .child(icon(&icons::CHEVRON_LEFT, 16.0).color(t.text_secondary)),
    )
}

/// Shared macOS System Settings grouped section: quiet header above a rounded `1px` bordered card.
pub(crate) fn settings_group_section(
    title: impl Into<String>,
    trailing: Option<El>,
    body: El,
    t: &PigcodeTheme,
) -> El {
    col()
        .w_full()
        .gap(8.0)
        .child(settings_group_header(title, trailing, t))
        .child(settings_group_card(body, t))
}

/// Shared macOS Settings row inside a grouped card (`min_h=54`, `px=16`, `py=11`).
pub(crate) fn settings_flat_row(
    title: impl Into<String>,
    desc: impl Into<String>,
    control: El,
    t: &PigcodeTheme,
) -> El {
    row()
        .w_full()
        .min_h(54.0)
        .px(16.0)
        .py(11.0)
        .gaps(8.0, 16.0)
        .center_y()
        .flex_wrap()
        .justify_end()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(152.0)
                .gap(2.0)
                .child(
                    text(title.into())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text(desc.into())
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
        )
        .child(control.shrink())
}

/// Disables hover/press/fill transition animations on Settings interactive controls so tab/filter
/// switches feel crisp and never leave a lingering ghost gray pill.
#[inline]
pub(crate) fn instant_interactive(widget: El) -> El {
    widget
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
}

/// Rounded primary capsule button (`h=32`, `r=16`, accent fill).
pub(crate) fn pill_primary_btn(
    key: impl Into<String>,
    label: impl Into<String>,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let label_str = label.into();
    instant_interactive(
        el().key(key)
            .role("button")
            .label(label_str.clone())
            .cursor(t.interactive_cursor())
            .h(32.0)
            .px(14.0)
            .radius(16.0)
            .center()
            .fill(t.primary_bg)
            .on_press(on_press)
            .child(text(label_str).font(t.ty_caption).color(t.primary_fg)),
    )
}

/// Rounded secondary outline capsule button (`h=32`, `r=16`, `0.5px` border, optional leading icon).
pub(crate) fn pill_secondary_btn(
    key: impl Into<String>,
    label: impl Into<String>,
    leading: Option<&'static Icon>,
    active: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let label_str = label.into();
    let mut btn = instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(label_str.clone())
            .cursor(t.interactive_cursor())
            .h(32.0)
            .px(12.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(if active {
                t.selected
            } else {
                t.settings_control_bg
            })
            .border(0.5, t.control_border)
            .on_press(on_press),
    );
    if let Some(glyph) = leading {
        btn = btn.child(icon(glyph, 13.0).color(t.text_secondary));
    }
    btn = btn.child(text(label_str).font(t.ty_caption).color(t.text_primary));
    if !active {
        btn = btn.hover(t.hover).press(t.selected);
    }
    btn
}

/// Quiet ghost text button (`h=28`, `r=6`, transparent rest, subtle hover).
pub(crate) fn quiet_text_btn(
    key: impl Into<String>,
    label: impl Into<String>,
    color: Color,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let label_str = label.into();
    instant_interactive(
        el().key(key)
            .role("button")
            .label(label_str.clone())
            .cursor(t.interactive_cursor())
            .h(28.0)
            .px(8.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(on_press)
            .child(text(label_str).font(t.ty_caption).color(color)),
    )
}

/// Clean single-line borderless `TextInput::plain()` wrapped in a hairline rounded field (`h=32`).
pub(crate) fn settings_field_input(
    width: Option<f32>,
    radius: f32,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    settings_field_input_inner(width, radius, edit, label, placeholder, false, t, on_edit)
}

/// Masked single-line `TextInput::plain().secure()` for API keys & secret tokens (`h=32`).
pub(crate) fn settings_secure_field_input(
    width: Option<f32>,
    radius: f32,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    settings_field_input_inner(width, radius, edit, label, placeholder, true, t, on_edit)
}

#[allow(clippy::too_many_arguments)]
fn settings_field_input_inner(
    width: Option<f32>,
    radius: f32,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    secure: bool,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    let mut builder = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None);
    if secure {
        builder = builder.secure();
    }
    let input = builder.on_edit(on_edit).build(&t.kit);

    let mut wrap = el()
        .h(32.0)
        .px(10.0)
        .radius(radius)
        .center_y()
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(input);
    if let Some(w) = width {
        wrap = wrap.w(w);
    } else {
        wrap = wrap.grow(1.0).shrink().min_w(0.0);
    }
    wrap
}

/// Quiet inline status pill (`● <text>`).
pub(crate) fn status_dot_label(
    dot_color: Option<Color>,
    label: impl Into<String>,
    text_color: Color,
    t: &PigcodeTheme,
) -> El {
    let mut r = row().min_w(0.0).gap(6.0).center_y();
    if let Some(dc) = dot_color {
        r = r.child(el().size(6.0, 6.0).radius(3.0).fill(dc));
    }
    r.child(
        text(label.into())
            .font(t.ty_caption)
            .color(text_color)
            .wrap()
            .shrink()
            .min_w(0.0),
    )
}

/// Quiet metadata pill badge used for transport, scope, source, and capabilities.
pub(crate) fn quiet_badge(label: impl Into<String>, text_color: Color, t: &PigcodeTheme) -> El {
    el().px(7.0)
        .py(2.0)
        .radius(6.0)
        .fill(t.settings_badge_bg)
        .child(text(label.into()).font(t.ty_small).color(text_color))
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

    // Helper: macOS grouped card setting row
    let flat_row = |title: &'static str, desc: &'static str, control: El| {
        row()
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
                t.settings_control_bg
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
                    .color(if subtle {
                        t.text_secondary
                    } else {
                        t.text_primary
                    })
                    .grow(1.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted));
        if !open {
            btn = btn.hover(t.hover).press(t.selected);
        }
        instant_interactive(btn)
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
    let import_btn = instant_interactive(
        el().key("appearance-theme-import")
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
            .child(icon(&icons::DOWNLOAD, 14.0).color(t.text_muted)),
    );

    let export_btn = instant_interactive(
        el().key("appearance-theme-export")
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
            .child(icon(&icons::COPY, 14.0).color(t.text_muted)),
    );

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
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
            if !selected {
                opt = opt.hover(t.hover);
            }
            menu_col = menu_col.child(instant_interactive(opt));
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
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
            if !selected {
                opt = opt.hover(t.hover);
            }
            menu_col = menu_col.child(instant_interactive(opt));
        }
        mount_appearance_popover(
            "appearance-accent-scrim",
            "appearance-accent-trigger",
            menu_col,
            t,
            layer,
        );
    }

    let accent_picker_open = state.settings.appearance_open_menu
        == Some(AppearanceMenuKind::ColorPicker(AppearanceHexField::Accent));
    let accent_hex_capsule = build_hex_color_capsule(
        "appearance-accent-hex",
        "强调色 Hex 值",
        accent_swatch,
        &state.settings.appearance_accent_hex_edit,
        AppearanceHexField::Accent,
        editing_dark,
        accent_picker_open,
        t,
    );
    if accent_picker_open {
        mount_hsv_color_picker_popover(
            state,
            AppearanceHexField::Accent,
            editing_dark,
            "appearance-accent-hex",
            t,
            layer,
        );
    }

    let accent_controls = row()
        .gap(8.0)
        .center_y()
        .child(accent_trigger)
        .child(accent_hex_capsule);

    // ---- Row 4 & 5: 背景 & 前景 editable hex capsules ----
    let bg_picker_open = state.settings.appearance_open_menu
        == Some(AppearanceMenuKind::ColorPicker(
            AppearanceHexField::Background,
        ));
    let bg_hex_capsule = build_hex_color_capsule(
        "appearance-bg-hex",
        "背景色 Hex 值",
        bg_swatch,
        &state.settings.appearance_bg_hex_edit,
        AppearanceHexField::Background,
        editing_dark,
        bg_picker_open,
        t,
    );
    if bg_picker_open {
        mount_hsv_color_picker_popover(
            state,
            AppearanceHexField::Background,
            editing_dark,
            "appearance-bg-hex",
            t,
            layer,
        );
    }

    let fg_picker_open = state.settings.appearance_open_menu
        == Some(AppearanceMenuKind::ColorPicker(
            AppearanceHexField::Foreground,
        ));
    let fg_hex_capsule = build_hex_color_capsule(
        "appearance-fg-hex",
        "前景色 Hex 值",
        fg_swatch,
        &state.settings.appearance_fg_hex_edit,
        AppearanceHexField::Foreground,
        editing_dark,
        fg_picker_open,
        t,
    );
    if fg_picker_open {
        mount_hsv_color_picker_popover(
            state,
            AppearanceHexField::Foreground,
            editing_dark,
            "appearance-fg-hex",
            t,
            layer,
        );
    }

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
    let style_trailing = state.appearance.separate_light_dark.then(|| {
        build_inline_choice_pill(
            "appearance-slot-picker",
            &[("浅色", false), ("深色", true)],
            editing_dark,
            t,
            |s, is_dark| s.set_appearance_editing_dark(is_dark),
        )
    });

    let primary_card_body = col()
        .w_full()
        .child(flat_row(
            "颜色模式",
            "使用浅色或深色模式，或跟随系统设置",
            mode_cards,
        ))
        .child(hairline(t.hairline).w_full())
        .child(flat_row(
            "透明窗口",
            "在窗口后显示模糊的桌面",
            Switch::new(state.frosted_chrome)
                .flat()
                .label("透明窗口")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.frosted_chrome = !s.frosted_chrome;
                    s.persist_ui_prefs();
                })
                .build(&t.kit)
                .key("appearance-window-glass-toggle"),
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

    let primary_rows = settings_group_section("视觉风格", style_trailing, primary_card_body, t)
        .key("settings-appearance-visual-style");

    // ---- Bottom toggle row: `高级 >` / `高级 ⌄`  +  `重置为默认设置` ----
    let adv_open = state.settings.appearance_advanced_open;
    let adv_toggle_row = row()
        .key("appearance-advanced-bar")
        .w_full()
        .px(4.0)
        .pt(6.0)
        .pb(2.0)
        .center_y()
        .child(instant_interactive(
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
        ))
        .child(el().grow(1.0))
        .child(instant_interactive(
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
        ));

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
        .child(adv_toggle_row);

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

        page = page.child(settings_group_card(advanced_col, t));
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
        .fill(t.settings_control_bg)
        .border(border_w, border_color)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            s.set_theme_mode(mode, tx);
        })
        .child(inner_window);
    if !active {
        card = card.hover(t.hover);
    }
    instant_interactive(card)
}

/// Editable `[● #RRGGBB]` color capsule used by `强调色`, `背景`, and `前景`.
/// Clicking the color swatch dot opens the ChatGPT-style floating HSV color picker popover.
#[allow(clippy::too_many_arguments)]
fn build_hex_color_capsule(
    key: &'static str,
    label: &'static str,
    dot_color: Color,
    edit: &rune::TextEdit,
    field: AppearanceHexField,
    editing_dark: bool,
    picker_open: bool,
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

    let mut swatch_btn = el()
        .key(format!("{key}-swatch"))
        .role("button")
        .label(format!("打开{label}取色器"))
        .size(22.0, 22.0)
        .radius(11.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if picker_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.toggle_appearance_color_picker(field, editing_dark);
        })
        .child(
            el().size(14.0, 14.0)
                .radius(7.0)
                .fill(dot_color)
                .border(0.5, t.control_border),
        );
    if !picker_open {
        swatch_btn = swatch_btn.hover(t.hover).press(t.selected);
    }
    swatch_btn = instant_interactive(swatch_btn);

    row()
        .key(key)
        .h(32.0)
        .w(116.0)
        .pl(6.0)
        .pr(6.0)
        .gap(5.0)
        .center_y()
        .radius(16.0)
        .fill(t.settings_input_bg)
        .border(
            0.5,
            if picker_open {
                t.focus_border
            } else {
                t.control_border
            },
        )
        .child(swatch_btn)
        .child(el().grow(1.0).shrink().min_w(0.0).child(input))
}

/// ChatGPT-style floating HSV Color Picker popover anchored beneath an Appearance color capsule:
/// rounded elevated card containing a GPU-rendered 2D Saturation-Value gradient square seamlessly
/// paired with a horizontal full-rainbow Hue slider strip and draggable white-ringed swatch handles.
fn mount_hsv_color_picker_popover(
    state: &DesktopState,
    field: AppearanceHexField,
    editing_dark: bool,
    anchor_key: &'static str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    const SPECTRUM_W: f32 = 224.0;
    const SV_H: f32 = 188.0;
    const HUE_H: f32 = 28.0;
    const HANDLE_D: f32 = 20.0;
    const HANDLE_R: f32 = HANDLE_D * 0.5;

    let (hue, sat, val) = state.settings.appearance_picker_hsv;
    let pure_hue = hsv_to_color(hue, 1.0, 1.0);
    let picked = hsv_to_color(hue, sat, val);

    // 13-stop smooth sRGB full-rainbow gradient (0° -> 360° every 30°).
    let rainbow_stops: [(f32, Color); 13] = [
        (0.0 / 12.0, hex_rgb(0xFF, 0x00, 0x00)),
        (1.0 / 12.0, hex_rgb(0xFF, 0x80, 0x00)),
        (2.0 / 12.0, hex_rgb(0xFF, 0xFF, 0x00)),
        (3.0 / 12.0, hex_rgb(0x80, 0xFF, 0x00)),
        (4.0 / 12.0, hex_rgb(0x00, 0xFF, 0x00)),
        (5.0 / 12.0, hex_rgb(0x00, 0xFF, 0x80)),
        (6.0 / 12.0, hex_rgb(0x00, 0xFF, 0xFF)),
        (7.0 / 12.0, hex_rgb(0x00, 0x80, 0xFF)),
        (8.0 / 12.0, hex_rgb(0x00, 0x00, 0xFF)),
        (9.0 / 12.0, hex_rgb(0x80, 0x00, 0xFF)),
        (10.0 / 12.0, hex_rgb(0xFF, 0x00, 0xFF)),
        (11.0 / 12.0, hex_rgb(0xFF, 0x00, 0x80)),
        (1.0, hex_rgb(0xFF, 0x00, 0x00)),
    ];

    let sv_gradient = el()
        .w(SPECTRUM_W)
        .h(SV_H)
        .linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, Color::WHITE), (1.0, pure_hue)],
        )
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .gradient(Color::TRANSPARENT, Color::BLACK)
                .a11y_hidden(),
        );

    let hue_gradient = el()
        .w(SPECTRUM_W)
        .h(HUE_H)
        .linear_gradient(std::f32::consts::FRAC_PI_2, rainbow_stops);

    let clipped_spectrum = col()
        .w(SPECTRUM_W)
        .h(SV_H + HUE_H)
        .radius(10.0)
        .clip_rounded(10.0)
        .border(0.5, t.hairline)
        .child(sv_gradient)
        .child(hue_gradient);

    // Clamp circular swatch handles neatly inside the inner spectrum bounds with a crisp
    // double-ring (subtle dark rim + 2.5px white ring) so handles remain 100% legible over
    // both pure-white spectrum corners and Light mode's white popover bezel.
    let sv_handle_x = (sat * SPECTRUM_W - HANDLE_R).clamp(1.0, SPECTRUM_W - HANDLE_D - 1.0);
    let sv_handle_y = ((1.0 - val) * SV_H - HANDLE_R).clamp(1.0, SV_H - HANDLE_D - 1.0);
    let hue_handle_x =
        ((hue / 360.0) * SPECTRUM_W - HANDLE_R).clamp(1.0, SPECTRUM_W - HANDLE_D - 1.0);
    let hue_handle_y = (HUE_H - HANDLE_D) * 0.5;

    let build_handle = |key: &'static str, swatch: Color, x: f32, y: f32| -> El {
        el().key(key)
            .size(HANDLE_D, HANDLE_D)
            .radius(HANDLE_R)
            .center()
            .border(1.0, t.kit.alpha(Color::BLACK, 0.24))
            .box_shadow(t.overlay_shadow_key)
            .absolute(x, y)
            .transition(Transition::none())
            .a11y_hidden()
            .child(
                el().size(HANDLE_D - 2.0, HANDLE_D - 2.0)
                    .radius(HANDLE_R - 1.0)
                    .fill(swatch)
                    .border(2.5, Color::WHITE),
            )
    };

    let sv_handle = build_handle("hsv-sv-handle", picked, sv_handle_x, sv_handle_y);

    let sv_hit = el()
        .key("hsv-sv-plane")
        .role("slider")
        .label("选择饱和度与明度")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(HUE_H))
        .hit()
        .cursor(Cursor::Crosshair)
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            if matches!(d.phase, Phase::Down | Phase::Move | Phase::Up) {
                let next_s = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
                let next_v = (1.0 - d.y / d.h.max(1.0)).clamp(0.0, 1.0);
                let cur_h = s.settings.appearance_picker_hsv.0;
                s.set_appearance_color_hsv(field, editing_dark, cur_h, next_s, next_v);
                tx.instant();
            }
        })
        .child(sv_handle);

    let hue_handle = build_handle("hsv-hue-handle", pure_hue, hue_handle_x, hue_handle_y);

    let hue_hit = el()
        .key("hsv-hue-strip")
        .role("slider")
        .label("选择色相")
        .pin(Some(0.0), Some(SV_H), Some(0.0), Some(0.0))
        .hit()
        .cursor(t.interactive_cursor())
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            if matches!(d.phase, Phase::Down | Phase::Move | Phase::Up) {
                let next_h = ((d.x / d.w.max(1.0)).clamp(0.0, 1.0)) * 360.0;
                let (_, cur_s, cur_v) = s.settings.appearance_picker_hsv;
                s.set_appearance_color_hsv(field, editing_dark, next_h, cur_s, cur_v);
                tx.instant();
            }
        })
        .child(hue_handle);

    let picker_card = el()
        .key("appearance-hsv-picker-popover")
        .padding(6.0)
        .child(
            el().w(SPECTRUM_W)
                .h(SV_H + HUE_H)
                .child(clipped_spectrum)
                .child(sv_hit)
                .child(hue_hit),
        );

    layer.push(
        scrim::<DesktopState>("appearance-hsv-picker-scrim", |s| {
            s.settings.appearance_open_menu = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, picker_card, 16.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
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
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(input),
        )
        .child(text("px").font(t.ty_caption).color(t.text_muted))
}

/// Quiet ChatGPT-style inline text choice bar (e.g. `[系统] 开启 关闭` or `[颜色] +/-`).
pub(crate) fn build_inline_choice_pill<T, F>(
    key: impl Into<String>,
    options: &[(&'static str, T)],
    current: T,
    t: &PigcodeTheme,
    on_select: F,
) -> El
where
    T: Copy + PartialEq + 'static,
    F: Fn(&mut DesktopState, T) + Clone + 'static,
{
    let key = key.into();
    let cursor = t.interactive_cursor();
    let mut bar = row().key(key.clone()).gap(4.0).center_y();
    for (idx, &(label_str, val)) in options.iter().enumerate() {
        let active = current == val;
        let cb = on_select.clone();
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
            .on_press(move |s: &mut DesktopState| cb(s, val))
            .child(text(label_str).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !active {
            item = item.hover(t.hover).press(t.selected);
        }
        bar = bar.child(instant_interactive(item));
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
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
    if !selected {
        opt = opt.hover(t.hover);
    }
    instant_interactive(opt)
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
    let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
}

/// Orca-inspired Remote Hosts section on unified ChatGPT flat hairline layout:
/// - Clean header with primary `+ 添加主机` action opening the Add Host modal.
/// - Group 1 (`本机共享`): single compact row with `共享` / `管理` opening the Share Computer modal.
/// - Group 2 (`默认运行主机`): capsule dropdown choosing the default host for new threads.
/// - Group 3 (`远程主机`): empty-state CTA or flat hairline rows with `重连` and confirmed `移除`.
/// - Modals mounted on `layer`: `添加远程主机` (live link parser + loopback guard + dirty-form guard),
///   `共享此电脑` (role toggle + QR + access link + 6-digit approval + paired device revoke), and
///   `移除远程主机` confirmation.
fn build_remote_hosts_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();

    // Header primary action (`+ 添加主机`, matching Orca `RuntimeServersHeaderActions`).
    let add_host_btn = row()
        .key("settings-add-host-btn")
        .role("button")
        .label("添加远程主机")
        .cursor(cursor)
        .h(32.0)
        .px(13.0)
        .gap(6.0)
        .center_y()
        .radius(16.0)
        .fill(t.primary_bg)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.open_add_remote_host_dialog(Some(tx));
        })
        .child(icon(&icons::PLUS, 13.0).color(t.primary_fg))
        .child(text("添加主机").font(t.ty_caption).color(t.primary_fg));

    // ---- Group 1: 本机共享 (Orca `RuntimeShareComputerSection`) ----
    let local_host = state.local_sharing_host();
    let active_pairing = state
        .settings
        .active_pairing
        .as_ref()
        .filter(|p| Some(&p.host_id) == local_host.as_ref() && p.remaining_seconds() > 0);
    let incoming_code = active_pairing
        .and_then(|p| p.view.as_ref())
        .and_then(|v| v.verification_code.as_deref());
    let paired_count = if state.live_mode {
        local_host
            .as_ref()
            .map_or(0, |id| state.devices_on(id).len())
    } else {
        2
    };
    let share_summary = if let Some(code) = incoming_code {
        format!("有新设备等待核对验证码：{}", format_six_digit_code(code))
    } else if active_pairing.is_some() {
        "配对会话已开启 · 等待另一台设备通过访问链接或二维码连接".into()
    } else if paired_count > 0 {
        format!("已授权 {paired_count} 台设备访问此电脑，可随时生成新链接或吊销授权")
    } else {
        "允许另一台 Pigcode 桌面端或手机端连接到本机".into()
    };
    let has_active_share = active_pairing.is_some() || paired_count > 0;
    let share_btn = pill_secondary_btn(
        "settings-share-host-btn",
        if has_active_share { "管理" } else { "共享" },
        None,
        false,
        t,
        |s| {
            let mobile = s.settings.active_pairing.as_ref().is_some_and(|p| {
                Some(&p.host_id) == s.local_sharing_host().as_ref()
                    && p.started.role == DeviceRole::Mobile
            });
            s.open_local_share_dialog(mobile);
        },
    );

    let share_group = settings_group_section(
        "本机共享",
        None,
        row()
            .w_full()
            .min_h(54.0)
            .px(16.0)
            .py(11.0)
            .gap(12.0)
            .center_y()
            .child(icon(&icons::LAPTOP, 16.0).color(t.text_secondary))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text("共享此电脑")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                    )
                    .child(
                        text(share_summary)
                            .font(t.ty_caption)
                            .color(if incoming_code.is_some() {
                                t.warning
                            } else {
                                t.text_muted
                            })
                            .wrap(),
                    ),
            )
            .child(share_btn),
        t,
    )
    .key("settings-pairing-card");

    // ---- Group 2: 默认运行主机 (Orca `RuntimeDefaultHostRow`) ----
    let selected_host = state
        .hosts
        .iter()
        .find(|h| h.id == state.selected_host_id)
        .or_else(|| state.hosts.first());
    let default_host_label = selected_host
        .map(|h| h.name.clone())
        .unwrap_or_else(|| "本机".into());
    let default_host_dot = selected_host.map_or(HostDotColor::Blue, |h| h.dot);
    let default_menu_open = state.settings.default_host_menu_open;

    let mut default_host_trigger = row()
        .key("settings-default-host-trigger")
        .role("button")
        .label("选择默认运行主机")
        .cursor(cursor)
        .h(32.0)
        .min_w(136.0)
        .px(11.0)
        .gap(7.0)
        .center_y()
        .radius(16.0)
        .fill(if default_menu_open {
            t.selected
        } else {
            t.settings_control_bg
        })
        .border(0.5, t.control_border)
        .on_press(|s: &mut DesktopState| {
            s.settings.default_host_menu_open = !s.settings.default_host_menu_open;
        })
        .child(
            el().size(7.0, 7.0)
                .radius(3.5)
                .fill(default_host_dot.color(t.dark)),
        )
        .child(
            text(default_host_label)
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.0)
                .truncate(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted));
    if !default_menu_open {
        default_host_trigger = default_host_trigger.hover(t.hover).press(t.selected);
    }
    default_host_trigger = instant_interactive(default_host_trigger);

    if default_menu_open {
        let mut menu_col = col()
            .key("settings-default-host-popover")
            .w(220.0)
            .padding(6.0)
            .gap(2.0);
        for host in &state.hosts {
            let selected = state.selected_host_id == host.id;
            let hid = host.id.clone();
            let mut opt = row()
                .key(format!("settings-default-host-opt-{}", host.id))
                .role("button")
                .cursor(cursor)
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .child(el().size(7.0, 7.0).radius(3.5).fill(host.dot.color(t.dark)))
                .child(
                    text(host.name.clone())
                        .font(t.ty_ui)
                        .color(if host.online {
                            t.text_primary
                        } else {
                            t.text_muted
                        })
                        .grow(1.0)
                        .truncate(),
                )
                .children((!host.online).then(|| text("离线").font(t.ty_small).color(t.text_muted)))
                .children(
                    (selected && host.online)
                        .then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)),
                );
            if host.online {
                opt = opt.on_press(move |s: &mut DesktopState| {
                    s.settings.default_host_menu_open = false;
                    s.select_draft_host(&hid);
                });
                if !selected {
                    opt = opt.hover(t.hover);
                }
            }
            menu_col = menu_col.child(instant_interactive(opt));
        }
        layer.push(scrim(
            "settings-default-host-scrim",
            |s: &mut DesktopState| {
                s.settings.default_host_menu_open = false;
            },
        ));
        let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "settings-default-host-trigger",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let default_host_group = settings_group_section(
        "默认运行主机",
        None,
        settings_flat_row(
            "新建会话默认主机",
            "新建会话或项目时默认选中的执行主机，不影响已打开的会话",
            default_host_trigger,
            t,
        ),
        t,
    );

    // ---- Group 3: 远程主机列表 (Orca `RuntimeServerList`) ----
    let remote_hosts: Vec<_> = state.hosts.iter().filter(|h| !h.is_local).collect();
    let online_remote = remote_hosts.iter().filter(|h| h.online).count();
    let remote_count_badge = (!remote_hosts.is_empty()).then(|| {
        text(format!("在线 {online_remote}/{}", remote_hosts.len()))
            .font(t.ty_caption)
            .color(t.text_muted)
    });

    let mut hosts_body = col().w_full();

    if remote_hosts.is_empty() {
        hosts_body = hosts_body.child(
            col()
                .key("settings-remote-hosts-empty")
                .w_full()
                .px(16.0)
                .py(28.0)
                .gap(10.0)
                .items_center()
                .child(
                    el().size(36.0, 36.0)
                        .radius(10.0)
                        .center()
                        .fill(t.settings_badge_bg)
                        .child(icon(&icons::HOST_NODE, 18.0).color(t.text_muted)),
                )
                .child(
                    text("尚未添加远程主机")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text("粘贴另一台电脑「共享此电脑」或 pigcode pair 生成的访问链接即可连接")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(el().pt(4.0).child(pill_secondary_btn(
                    "remote-hosts-empty-add-btn",
                    "粘贴访问链接",
                    Some(&icons::PLUS),
                    false,
                    t,
                    |s| s.open_add_remote_host_dialog(None),
                ))),
        );
    } else {
        for (idx, host) in remote_hosts.iter().enumerate() {
            if idx > 0 {
                hosts_body = hosts_body.child(hairline(t.hairline).w_full());
            }
            let hid_reconnect = host.id.clone();
            let hid_remove = host.id.clone();
            let hname_remove = host.name.clone();

            let mut actions = row().gap(8.0).center_y();
            if host.online {
                actions = actions.child(status_dot_label(
                    Some(t.success),
                    "在线",
                    t.text_secondary,
                    t,
                ));
            } else {
                actions = actions
                    .child(
                        text("离线 · 只读缓存")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    )
                    .child(pill_secondary_btn(
                        format!("host-reconnect-{}", host.id),
                        "重连",
                        None,
                        false,
                        t,
                        move |s| s.reconnect_remote_host(&hid_reconnect),
                    ));
            }
            actions = actions.child(quiet_text_btn(
                format!("host-remove-{}", host.id),
                "移除",
                t.danger,
                t,
                move |s| s.open_remove_remote_host_dialog(hid_remove.clone(), hname_remove.clone()),
            ));

            let host_row = row()
                .key(format!("settings-host-{}", host.id))
                .w_full()
                .min_h(54.0)
                .px(16.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(el().size(7.0, 7.0).radius(3.5).fill(host.dot.color(t.dark)))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(host.name.clone())
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate(),
                        )
                        .child(
                            text(host.channel_label.clone())
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                )
                .child(actions);

            hosts_body = hosts_body.child(host_row);
        }
    }

    let hosts_group = settings_group_section("已添加的远程主机", remote_count_badge, hosts_body, t)
        .key("settings-hosts-list");

    // ---- Mount active Orca-style modal dialog on `layer` ----
    if let Some(dialog) = &state.settings.remote_host_dialog
        && state.settings.pending_revoke.is_none()
    {
        match dialog {
            RemoteHostDialog::AddServer => mount_add_remote_host_modal(state, t, layer),
            RemoteHostDialog::ShareComputer => mount_share_computer_modal(state, t, layer),
            RemoteHostDialog::ConfirmRemove { host_id, host_name } => {
                mount_remove_host_confirm_modal(host_id, host_name, t, layer);
            }
        }
    }

    col()
        .w_full()
        .gap(22.0)
        .child(section_header(
            "远程主机",
            "将另一台运行 Pigcode 的电脑或无界面服务器接入工作台，所有会话与终端持久运行在远端",
            Some(add_host_btn),
            t,
        ))
        .child(share_group)
        .child(default_host_group)
        .child(hosts_group)
}

/// Progress indicator for setup dialogs. Only completed steps can be revisited.
/// An external sign-in flow can lock the whole strip by omitting the callback.
pub(crate) fn wizard_progress<S: Copy + PartialEq + 'static>(
    prefix: &'static str,
    steps: &[(S, &str)],
    current: S,
    on_back: Option<fn(&mut DesktopState, S)>,
    t: &PigcodeTheme,
) -> El {
    let mut bar = row()
        .key(format!("{prefix}-breadcrumb"))
        .w_full()
        .px(18.0)
        .pb(12.0)
        .gap(5.0)
        .center_y()
        .flex_wrap();

    let mut completed = true;
    for (idx, &(step, label)) in steps.iter().enumerate() {
        if idx > 0 {
            bar = bar.child(el().size(18.0, 1.0).fill(t.hairline).a11y_hidden());
        }
        let active = current == step;
        if active {
            completed = false;
        }
        let ink = if active {
            t.text_primary
        } else {
            t.text_secondary
        };
        let marker = el()
            .size(18.0, 18.0)
            .radius(9.0)
            .center()
            .fill(if active { t.primary_bg } else { t.selected })
            .a11y_hidden();
        let marker = if completed {
            marker.child(icon(&icons::CHECK, 11.0).color(t.success))
        } else {
            marker.child(
                text((idx + 1).to_string())
                    .font(t.ty_small)
                    .color(if active {
                        t.primary_fg
                    } else {
                        t.text_secondary
                    }),
            )
        };
        let mut crumb = row()
            .key(format!("{prefix}-crumb-{idx}"))
            .center_y()
            .gap(6.0)
            .px(4.0)
            .h(28.0)
            .child(marker)
            .child(
                text(label.to_owned())
                    .font(t.ty_caption)
                    .color(ink)
                    .truncate()
                    .max_w(if steps.len() > 3 { 104.0 } else { 165.0 }),
            );
        if completed && let Some(back) = on_back {
            crumb = instant_interactive(
                crumb
                    .role("button")
                    .label(format!("返回第 {} 步，{label}", idx + 1))
                    .cursor(t.interactive_cursor())
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| back(s, step)),
            );
        }
        bar = bar.child(crumb);
    }
    bar
}

/// Long forms scroll independently of their title, validation and actions.
/// Existing single-body dialogs keep the original all-content scroll view.
pub(crate) struct SettingsModalBody {
    header: Option<El>,
    content: El,
    footer: Option<El>,
}

impl From<El> for SettingsModalBody {
    fn from(content: El) -> Self {
        Self {
            header: None,
            content,
            footer: None,
        }
    }
}

impl SettingsModalBody {
    pub(crate) fn form(
        title: &'static str,
        close: El,
        content: El,
        error: Option<&str>,
        actions: El,
        t: &PigcodeTheme,
    ) -> Self {
        let header = col()
            .key("settings-form-header")
            .w_full()
            .child(
                row()
                    .w_full()
                    .center_y()
                    .px(22.0)
                    .py(14.0)
                    .child(
                        text(title)
                            .font(t.ty_heading)
                            .color(t.text_primary)
                            .grow(1.0),
                    )
                    .child(close),
            )
            .child(hairline(t.hairline));
        let mut footer = col()
            .key("settings-form-footer")
            .w_full()
            .child(hairline(t.hairline));
        if let Some(message) = error {
            let notice = row()
                .key("settings-form-error")
                .w_full()
                .px(22.0)
                .pt(10.0)
                .gap(6.0)
                .child(icon(&icons::ALERT_CIRCLE, 13.5).color(t.danger))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .max_h(76.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            text(message.to_owned())
                                .font(t.ty_caption)
                                .color(t.danger)
                                .wrap(),
                        ),
                );
            footer = footer.child(notice);
        }
        footer = footer.child(
            actions
                .key("settings-form-actions")
                .px(22.0)
                .py(12.0)
                .center_y(),
        );
        Self {
            header: Some(header),
            content,
            footer: Some(footer),
        }
    }
}

/// Shared modal backdrop + elevated dialog shell using Rune's native `El::modal(click_outside, dismiss)`
/// so clicks anywhere inside the modal panel (including blank padding/labels) never fall through to
/// the scrim, background controls stay inert, Escape dismisses cleanly, and dirty forms ignore
/// accidental outside clicks.
pub(crate) fn mount_settings_modal(
    dialog_key: &'static str,
    width: f32,
    allow_outside_click: bool,
    on_dismiss: impl Fn(&mut DesktopState) + 'static,
    body: impl Into<SettingsModalBody>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let body = body.into();
    let backdrop = el()
        .key(format!("{dialog_key}-scrim"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(crate::ui::theme::hex_rgba(
            0x00,
            0x00,
            0x00,
            if t.dark { 0.56 } else { 0.30 },
        ))
        .a11y_hidden();

    let dialog_box = col()
        .key(dialog_key)
        .role("dialog")
        .w(width)
        .max_w(width)
        .max_h(760.0)
        .min_h(0.0)
        .shrink()
        .instant_changes()
        .radius(14.0)
        // Window glass must not let the underlying conversation show through form fields.
        .fill(t.elevated_bg.alpha(1.0))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .clip_rounded(14.0)
        .modal(allow_outside_click, on_dismiss)
        .children(body.header)
        .child(
            col()
                .key("settings-modal-scroll")
                .w_full()
                .max_h(760.0)
                .min_h(0.0)
                .shrink()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(body.content),
        )
        .children(body.footer);

    let centered = col()
        .key(format!("{dialog_key}-center"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .padding(24.0)
        .child(dialog_box);

    layer.push(backdrop);
    layer.push(centered);
}

/// Orca-style `添加远程主机` modal: paste access link, live endpoint preview + loopback guard,
/// optional friendly name, Noise IK handshake + 6-digit approval status, and dirty-form guard.
fn mount_add_remote_host_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let cursor = t.interactive_cursor();
    let raw_link = state.settings.remote_pair_input.text.as_str();
    let parsed = parse_pair_link_preview(raw_link);
    let busy = matches!(
        state.settings.remote_pairing_banner,
        Some(RemotePairingBanner::Connecting | RemotePairingBanner::AwaitingApproval { .. })
    );

    let parsed_ok = parsed.as_ref().and_then(|r| r.as_ref().ok());
    let loopback_blocked = parsed_ok
        .is_some_and(|p| p.needs_loopback_opt_in && !state.settings.remote_pair_allow_loopback);
    let tunnel_override = parsed_ok
        .is_some_and(|p| p.needs_loopback_opt_in && state.settings.remote_pair_allow_loopback);
    let can_submit = !busy
        && parsed_ok.is_some_and(|p| {
            !p.expired && (!p.needs_loopback_opt_in || state.settings.remote_pair_allow_loopback)
        });

    let header = row()
        .key("add-host-header")
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(
                    text("添加远程主机")
                        .font(t.ty_heading)
                        .color(t.text_primary),
                )
                .child(
                    text("粘贴另一台电脑「共享此电脑」或 pigcode pair 生成的访问链接")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
        )
        .child(instant_interactive(
            el().key("add-host-modal-close")
                .role("button")
                .label("关闭添加远程主机弹窗")
                .cursor(cursor)
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.close_remote_host_dialog(true))
                .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
        ));

    let link_input = TextInput::new(&state.settings.remote_pair_input)
        .plain()
        .secure()
        .read_only(busy)
        .label("远程主机访问链接")
        .placeholder("pigcode://pair?v=1&d=...")
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.settings.remote_pair_input)
        .on_change(|s: &mut DesktopState, _tx: &mut Tx| {
            s.settings.remote_pair_allow_loopback = false;
            if matches!(
                s.settings.remote_pairing_banner,
                Some(RemotePairingBanner::Failed(_))
            ) {
                s.settings.remote_pairing_banner = None;
            }
        })
        .build(&t.kit);

    let mut link_field = col()
        .key("add-host-link-field")
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("访问链接")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children((!busy).then(|| {
                    quiet_text_btn(
                        "add-host-paste-btn",
                        "从剪贴板粘贴",
                        t.text_secondary,
                        t,
                        |s| s.paste_remote_pair_link_from_clipboard(),
                    )
                })),
        )
        .child(
            el().key("add-host-link-input")
                .w_full()
                .h(34.0)
                .px(11.0)
                .radius(10.0)
                .center_y()
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(link_input),
        );

    // Live parsed link destination preview + validation + loopback guard (Orca `RuntimeHostAccessForm`).
    match &parsed {
        Some(Ok(info)) => {
            let mut badges = row().gap(6.0).center_y();
            if info.needs_loopback_opt_in {
                badges = badges.child(
                    el().px(7.0)
                        .py(1.5)
                        .radius(9.0)
                        .fill(t.warning.alpha(0.16))
                        .child(text("本机回环").font(t.ty_small).color(t.warning)),
                );
            } else {
                if info.has_lan {
                    badges = badges.child(
                        el().px(7.0)
                            .py(1.5)
                            .radius(9.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .child(text("局域网直连").font(t.ty_small).color(t.text_secondary)),
                    );
                }
                if info.has_relay {
                    badges = badges.child(
                        el().px(7.0)
                            .py(1.5)
                            .radius(9.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .child(text("盲转中继").font(t.ty_small).color(t.text_secondary)),
                    );
                }
            }

            link_field = link_field.child(
                col()
                    .key("add-host-link-preview")
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(5.0)
                    .radius(10.0)
                    .fill(t.field_bg)
                    .child(
                        row()
                            .w_full()
                            .gap(8.0)
                            .center_y()
                            .child(
                                text(format!("目标主机：{}", info.host_name))
                                    .font(t.ty_caption)
                                    .color(t.text_primary)
                                    .grow(1.0)
                                    .truncate(),
                            )
                            .child(badges),
                    )
                    .child(
                        text(info.endpoint_summary.clone())
                            .font(t.ty_mono)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );

            if info.expired {
                link_field = link_field.child(
                    el().key("add-host-expired-alert")
                        .w_full()
                        .px(12.0)
                        .py(9.0)
                        .radius(10.0)
                        .fill(t.field_bg)
                        .border(0.5, t.danger.alpha(0.55))
                        .child(
                            text("此访问链接已过期，请在对端主机重新生成一次性链接。")
                                .font(t.ty_caption)
                                .color(t.danger)
                                .wrap(),
                        ),
                );
            }

            if info.needs_loopback_opt_in {
                let allow_now = state.settings.remote_pair_allow_loopback;
                link_field = link_field
                    .child(
                        col()
                            .key("add-host-loopback-warning")
                            .w_full()
                            .px(12.0)
                            .py(10.0)
                            .gap(4.0)
                            .radius(10.0)
                            .fill(t.field_bg)
                            .border(
                                0.5,
                                if loopback_blocked {
                                    t.danger.alpha(0.55)
                                } else {
                                    t.control_border
                                },
                            )
                            .child(
                                text("此链接指向本机回环地址")
                                    .font(t.ty_caption)
                                    .color(if loopback_blocked { t.danger } else { t.warning }),
                            )
                            .child(
                                text(if info.debug_relay {
                                    "这是调试用的本机中继。请确认服务由你启动，跨网络连接请改用 wss:// 中继。"
                                }else{
                                    "此地址仅在本机有效。请使用可达的局域网或中继地址，或确认已建立 SSH 隧道。"
                                })
                                    .font(t.ty_small)
                                    .color(t.text_secondary)
                                    .wrap(),
                            ),
                    )
                    .child(
                        row()
                            .key("add-host-loopback-toggle-row")
                            .w_full()
                            .py(4.0)
                            .gap(12.0)
                            .center_y()
                            .child(
                                col()
                                    .grow(1.0)
                                    .gap(1.0)
                                    .child(
                                        text(if info.debug_relay { "使用本机测试中继" } else { "我通过 SSH 隧道访问此地址" })
                                            .font(t.ty_caption)
                                            .color(t.text_primary),
                                    )
                                    .child(
                                        text(if info.debug_relay { "仅调试版本支持，修改链接后需重新确认" } else { "使用期间请保持端口转发隧道连接" })
                                            .font(t.ty_small)
                                            .color(t.text_muted),
                                    ),
                            )
                            .child(
                                Switch::new(allow_now)
                                    .flat()
                                    .label(if info.debug_relay { "允许使用本机测试中继" } else { "允许通过 SSH 隧道连接本机回环地址" })
                                    .hide_label()
                                    .on_toggle(|s: &mut DesktopState| {
                                        if s.settings.remote_pairing_request.is_none() {
                                            s.settings.remote_pair_allow_loopback = !s.settings.remote_pair_allow_loopback;
                                        }
                                    })
                                    .build(&t.kit),
                            ),
                    );
            }
        }
        Some(Err(err)) => {
            link_field =
                link_field.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
        }
        None => {}
    }

    let name_placeholder = parsed_ok
        .map(|p| p.host_name.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "例如：Linux 开发机".into());

    let name_field = col()
        .key("add-host-name-field")
        .w_full()
        .gap(6.0)
        .child(
            row()
                .gap(5.0)
                .center_y()
                .child(text("显示名称").font(t.ty_ui_medium).color(t.text_primary))
                .child(text("（可选）").font(t.ty_caption).color(t.text_muted)),
        )
        .child(
            el().key("add-host-name-input")
                .w_full()
                .h(34.0)
                .px(11.0)
                .radius(10.0)
                .center_y()
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&state.settings.remote_pair_name_input)
                        .plain()
                        .read_only(busy)
                        .label("远程主机显示名称")
                        .placeholder(name_placeholder)
                        .text_style(t.ty_caption)
                        .height(26.0)
                        .width(None)
                        .on_edit(|s: &mut DesktopState| &mut s.settings.remote_pair_name_input)
                        .build(&t.kit),
                ),
        );

    let mut content = col()
        .key("add-host-fields")
        .w_full()
        .padding(20.0)
        .gap(16.0)
        .child(header)
        .child(hairline(t.hairline).key("add-host-top-divider").w_full())
        .child(link_field)
        .child(name_field);

    if let Some(banner) = &state.settings.remote_pairing_banner {
        let status_box = match banner {
            RemotePairingBanner::Connecting => el()
                .key("add-host-connecting")
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(10.0)
                .fill(t.field_bg)
                .child(
                    text("正在与主机建立加密连接…")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            RemotePairingBanner::AwaitingApproval {
                host_name,
                verification_code,
            } => col()
                .key("add-host-awaiting-code")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(6.0)
                .radius(10.0)
                .fill(t.field_bg)
                .border(0.5, t.control_border)
                .child(
                    text(format!(
                        "已连接「{host_name}」，请在对端主机确认 6 位验证码"
                    ))
                    .font(t.ty_caption)
                    .color(t.warning),
                )
                .child(
                    text(format_six_digit_code(verification_code))
                        .font(t.ty_greeting)
                        .color(t.text_primary),
                )
                .child(
                    text("确认后将自动完成配对并同步远程项目列表")
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            RemotePairingBanner::Failed(err) => el()
                .key("add-host-error-banner")
                .w_full()
                .px(12.0)
                .py(10.0)
                .radius(10.0)
                .fill(t.field_bg)
                .border(0.5, t.danger.alpha(0.55))
                .child(
                    text(format!("连接失败：{err}"))
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap(),
                ),
        };
        content = content.child(status_box);
    }

    let headless_tip = row()
        .key("add-host-cli-tip")
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            text("无桌面环境的 Linux 服务器？在对端运行")
                .font(t.ty_small)
                .color(t.text_muted),
        )
        .child(
            el().px(6.0)
                .py(2.0)
                .radius(5.0)
                .fill(t.code_inset_bg)
                .child(
                    text("pigcode pair --role desktop")
                        .font(t.ty_mono)
                        .color(t.text_primary),
                ),
        );

    let submit_label = if matches!(
        state.settings.remote_pairing_banner,
        Some(RemotePairingBanner::AwaitingApproval { .. })
    ) {
        "等待确认"
    } else if busy {
        "连接中…"
    } else if tunnel_override && parsed_ok.is_some_and(|p| !p.debug_relay) {
        "通过隧道添加"
    } else {
        "添加主机"
    };

    let mut submit_btn = el()
        .key("remote-pair-connect-btn")
        .role("button")
        .label(submit_label)
        .h(32.0)
        .px(14.0)
        .radius(16.0)
        .center()
        .fill(if can_submit { t.primary_bg } else { t.field_bg })
        .child(text(submit_label).font(t.ty_caption).color(if can_submit {
            t.primary_fg
        } else {
            t.text_muted
        }));
    if can_submit {
        submit_btn = submit_btn
            .cursor(cursor)
            .on_press(|s: &mut DesktopState| s.start_remote_host_pairing());
    }

    let footer = row()
        .key("add-host-footer")
        .w_full()
        .pt(4.0)
        .gap(10.0)
        .center_y()
        .child(
            text("此设备将以对端用户身份运行会话与终端")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.0)
                .wrap(),
        )
        .child(pill_secondary_btn(
            "add-host-cancel-btn",
            "取消",
            None,
            false,
            t,
            |s| s.close_remote_host_dialog(true),
        ))
        .child(submit_btn);

    content = content
        .child(headless_tip)
        .child(hairline(t.hairline).key("add-host-bottom-divider").w_full())
        .child(footer);

    mount_settings_modal(
        "add-host-modal-dialog",
        496.0,
        !state.is_add_host_form_dirty(),
        |s| s.close_remote_host_dialog(true),
        content,
        t,
        layer,
    );
}

/// Orca-style `共享此电脑` modal: target role picker (`另一台桌面端` | `手机端`), LAN/Relay channel
/// summary, QR + copyable one-time access link, incoming 6-digit approval, active paired device
/// revocation list, and inline `对外显示名称 · 修改`.
fn mount_share_computer_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let cursor = t.interactive_cursor();
    let active_pairing = state.current_invitation();
    let pending = state.settings.pairing_pending.is_some();
    let mobile = state.settings.pairing_role_mobile;
    let target = state.sharing_host();
    let host = state.host_meta(&target.0);
    let local = host.is_none_or(|h| h.is_local);
    let host_name = host.map_or("本机", |h| h.name.as_str());
    let devices = state.devices_on(&target);
    let relay_configured = state.sharing_relay().is_some_and(|r| r.configured);
    let relay_connected = state.sharing_relay().is_some_and(|r| r.connected);
    let incoming = active_pairing.and_then(|p| p.view.as_ref());
    let incoming_code = incoming.and_then(|v| v.verification_code.as_deref());
    let incoming_device = incoming.and_then(|v| v.device_name.as_deref());
    let qr_card = if let Some(pixels) = active_pairing.and_then(|p| p.qr.as_ref()) {
        el().key("real-pairing-qr")
            .size(184.0, 184.0)
            .radius(10.0)
            .fill(Color::WHITE)
            .clip_rounded(10.0)
            .pixels_fit(pixels, rune::SurfaceFit::Fit)
    } else if state.live_mode {
        el().key("pairing-device-preview")
            .size(104.0, 104.0)
            .radius(18.0)
            .center()
            .fill(t.field_bg)
            .child(
                icon(
                    if mobile {
                        &icons::SMARTPHONE
                    } else {
                        &icons::LAPTOP
                    },
                    38.0,
                )
                .color(t.text_secondary),
            )
    } else {
        build_monochrome_qr_preview(t)
    };
    let title = if local {
        "共享此电脑".to_owned()
    } else {
        format!("共享主机「{host_name}」")
    };

    let header = row()
        .w_full()
        .gap(12.0)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(
                    text(title)
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .truncate(),
                )
                .child(
                    text("请在两台设备上核对确认码，确认一致后再授权。")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
        )
        .child(instant_interactive(
            el().key("share-host-modal-close")
                .role("button")
                .label("关闭共享设置")
                .cursor(cursor)
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.close_remote_host_dialog(true))
                .child(icon(&icons::CLOSE, 12.0).color(t.text_muted)),
        ));

    let role_pill = build_inline_choice_pill(
        "pairing-role-pill",
        &[("另一台桌面端", false), ("手机端", true)],
        state.settings.pairing_role_mobile,
        t,
        DesktopState::select_pairing_role,
    );

    let lan_status = if local {
        state
            .local_lan_addr
            .as_deref()
            .map(lan_listener_label)
            .unwrap_or_else(|| "未开启局域网监听".into())
    } else {
        format!("远程主机 · {host_name}")
    };
    let relay_label = if relay_connected {
        "盲转中继已连接"
    } else if relay_configured {
        "盲转中继已配置"
    } else {
        "未配置盲转中继"
    };

    let mut channel_bar = row()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(t.field_bg)
        .child(
            text(format!("{lan_status} · {relay_label}"))
                .font(t.ty_small)
                .color(t.text_secondary)
                .grow(1.0)
                .truncate(),
        );
    if !relay_configured && !mobile {
        channel_bar = channel_bar.child(quiet_text_btn(
            "share-go-relay-btn",
            "配置中继",
            t.text_primary,
            t,
            DesktopState::open_sharing_relay_settings,
        ));
    }

    let mut right_col = col().grow(1.0).shrink().min_w(0.0).gap(10.0);
    if !state.live_mode {
        right_col = right_col
            .child(text("一次性配对码").font(t.ty_caption).color(t.text_muted))
            .child(text("482 916").font(t.ty_greeting).color(t.text_primary));
    } else if let Some(invite) = active_pairing {
        let seconds = invite.remaining_seconds();
        let session = invite.started.session_id.clone();
        if let Some(code) = incoming_code {
            let submitted = code.to_owned();
            right_col = right_col
                .child(
                    text(format!(
                        "请核对「{}」上的确认码",
                        incoming_device.unwrap_or("新设备")
                    ))
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .wrap(),
                )
                .child(
                    text(format_six_digit_code(code))
                        .font(t.ty_greeting)
                        .color(t.text_primary),
                )
                .child(
                    row()
                        .gap(8.0)
                        .flex_wrap()
                        .child(pill_primary_btn(
                            "pairing-confirm-btn",
                            "确认配对",
                            t,
                            move |s| s.confirm_pairing(&session, &submitted),
                        ))
                        .child(pill_secondary_btn(
                            "pairing-cancel-btn",
                            "拒绝",
                            None,
                            false,
                            t,
                            DesktopState::cancel_pairing,
                        )),
                );
        } else {
            right_col = right_col
                .child(
                    text(if mobile {
                        "等待手机连接"
                    } else {
                        "等待另一台电脑连接"
                    })
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
                )
                .child(
                    text(if mobile && invite.qr.is_some() {
                        "在手机端打开「配对主机」，扫描左侧二维码或粘贴配对 JSON。"
                    } else if mobile {
                        "二维码内容过长，请在手机端粘贴配对 JSON。"
                    } else {
                        "在另一台电脑的「添加主机」中粘贴访问链接。"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
                );
        }
        right_col = right_col.child(
            text(format!(
                "邀请将在 {}:{:02} 后失效",
                seconds / 60,
                seconds % 60
            ))
            .key("pairing-countdown")
            .font(t.ty_caption)
            .color(t.text_secondary),
        );
    } else if pending {
        right_col = right_col.child(
            text("正在生成配对邀请…")
                .font(t.ty_ui_medium)
                .color(t.text_secondary),
        );
    } else if mobile && !relay_configured {
        right_col = right_col
            .child(
                text("先配置中继，再配对手机")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            )
            .child(
                text("填写中继地址和访问令牌，测试通过后即可生成配对二维码。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            );
    } else {
        right_col = right_col
            .child(
                text(if mobile {
                    "用手机扫码配对"
                } else {
                    "连接另一台电脑"
                })
                .font(t.ty_ui_medium)
                .color(t.text_primary),
            )
            .child(
                text("生成一次性邀请后，请在 3 分钟内完成配对。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            );
    }

    if !pending && incoming_code.is_none() {
        let missing_relay = state.live_mode && mobile && !relay_configured;
        let session = active_pairing.map(|p| p.started.session_id.clone());
        let label = match (state.live_mode, missing_relay, session.is_some(), mobile) {
            (false, ..) => "复制配对码",
            (_, true, ..) => "前往配置中继",
            (_, _, true, true) => "复制配对 JSON",
            (_, _, true, false) => "复制访问链接",
            (_, _, false, true) => "生成配对码",
            _ => "生成访问链接",
        };
        let mut action_row =
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .flex_wrap()
                .child(instant_interactive(
                    el().key("pairing-copy-code")
                        .role("button")
                        .label(label)
                        .cursor(cursor)
                        .h(32.0)
                        .px(14.0)
                        .radius(16.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            if !s.live_mode {
                                tx.copy("482916");
                            } else if missing_relay {
                                s.open_sharing_relay_settings();
                            } else if let Some(session_id) = &session {
                                if let Some(invite) = s
                                    .current_invitation()
                                    .filter(|p| &p.started.session_id == session_id)
                                {
                                    tx.copy(invite.payload());
                                    s.show_toast(if mobile {
                                        "已复制配对 JSON"
                                    } else {
                                        "已复制访问链接"
                                    });
                                } else {
                                    s.show_toast("邀请已失效，请重新生成");
                                }
                            } else {
                                s.start_pairing();
                            }
                        })
                        .child(text(label).font(t.ty_caption).color(t.primary_fg)),
                ));
        if !state.live_mode || active_pairing.is_some() {
            action_row = action_row.child(pill_secondary_btn(
                "pairing-refresh-code",
                "重新生成",
                Some(&icons::REFRESH),
                false,
                t,
                DesktopState::start_pairing,
            ));
        }
        if state.live_mode && active_pairing.is_some() {
            action_row = action_row.child(quiet_text_btn(
                "pairing-stop-btn",
                "结束邀请",
                t.text_secondary,
                t,
                DesktopState::cancel_pairing,
            ));
        }
        right_col = right_col.child(action_row);
    }

    // Compact paired devices list inside Share modal (Orca `Active links / RuntimeAccessGrantList`).
    let mut grants_body = col().w_full();
    if state.live_mode {
        if devices.is_empty() {
            grants_body = grants_body.child(
                el().w_full().px(16.0).py(12.0).child(
                    text("暂无已配对的外部设备")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for (idx, dev) in devices.iter().enumerate() {
                if idx > 0 {
                    grants_body = grants_body.child(hairline(t.hairline).w_full());
                }
                let glyph = match dev.platform {
                    DevicePlatform::Ios | DevicePlatform::Android => &icons::SMARTPHONE,
                    _ => &icons::LAPTOP,
                };
                let role_txt = match dev.role {
                    DeviceRole::Mobile => "手机端",
                    DeviceRole::Desktop => "桌面端",
                };
                let apns_configured = dev.role == DeviceRole::Mobile && device_has_apns_token(dev);
                grants_body = grants_body.child(paired_device_row(
                    dev.device_id.0.clone(),
                    glyph,
                    dev.name.clone(),
                    format!("{role_txt} · {}", if dev.online { "在线" } else { "离线" }),
                    dev.online,
                    apns_configured,
                    t,
                ));
            }
        }
    } else {
        grants_body = grants_body.child(paired_device_row(
            "dev-iphone".into(),
            &icons::SMARTPHONE,
            "iPhone 16 Pro".into(),
            "手机端 · 3 分钟前活跃".into(),
            true,
            true,
            t,
        ));
    }
    let grants_col = settings_group_section("已授权设备", None, grants_body, t);

    // Orca-style inline machine identity footer (`Shown to others as <Name> · Edit`).
    let footer_left = if state.settings.share_editing_name {
        row()
            .grow(1.0)
            .gap(6.0)
            .center_y()
            .child(settings_field_input(
                Some(180.0),
                16.0,
                &state.settings.share_name_edit,
                "主机对外显示名称",
                "主机显示名称",
                t,
                |s| &mut s.settings.share_name_edit,
            ))
            .child(pill_primary_btn("share-save-host-name", "保存", t, |s| {
                s.save_sharing_name();
            }))
    } else {
        row()
            .grow(1.0)
            .gap(6.0)
            .center_y()
            .child(
                text(format!("对外显示名称：{host_name}"))
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .truncate(),
            )
            .child(quiet_text_btn(
                "share-edit-host-name",
                "修改",
                t.text_primary,
                t,
                |s| s.settings.share_editing_name = true,
            ))
    };

    let body = col()
        .w_full()
        .padding(20.0)
        .gap(16.0)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(
                            text("配对对象")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .grow(1.0),
                        )
                        .child(role_pill),
                )
                .child(
                    text(if state.settings.pairing_role_mobile {
                        "手机端可查看会话、发送消息和处理审批，配对时需要中继。"
                    } else {
                        "另一台桌面端将获得完整控制权限，包括文件、终端和主机设置。"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
                ),
        )
        .child(channel_bar)
        .child(
            row()
                .w_full()
                .gap(18.0)
                .center_y()
                .child(qr_card)
                .child(right_col),
        )
        .child(grants_col)
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(footer_left)
                .child(pill_secondary_btn(
                    "share-host-done-btn",
                    "完成",
                    None,
                    false,
                    t,
                    |s| s.close_remote_host_dialog(true),
                )),
        );

    mount_settings_modal(
        "share-host-modal-dialog",
        540.0,
        true,
        |s| s.close_remote_host_dialog(true),
        body,
        t,
        layer,
    );
}

/// Safe confirmation modal before disconnecting & removing a paired remote host
/// (matching Orca `RuntimeEnvironmentRemoveDialog`).
fn mount_remove_host_confirm_modal(
    host_id: &str,
    host_name: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let hid = host_id.to_owned();
    let body = col()
        .w_full()
        .padding(20.0)
        .gap(14.0)
        .child(
            text(format!("移除远程主机「{host_name}」？"))
                .font(t.ty_heading)
                .color(t.text_primary),
        )
        .child(
            text("将断开当前加密连接并清除本地保存的配对凭据；远程主机上的项目、会话与文件不会被删除，之后可重新配对。")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .justify_end()
                .gap(8.0)
                .child(pill_secondary_btn(
                    "remove-host-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.close_remote_host_dialog(true),
                ))
                .child(
                    el().key("remove-host-confirm-btn")
                        .role("button")
                        .label("确认移除远程主机")
                        .cursor(t.interactive_cursor())
                        .h(32.0)
                        .px(14.0)
                        .radius(16.0)
                        .center()
                        .fill(t.danger)
                        .on_press(move |s: &mut DesktopState| s.remove_remote_host(&hid))
                        .child(text("移除主机").font(t.ty_caption).color(Color::WHITE)),
                ),
        );

    mount_settings_modal(
        "remove-host-modal-dialog",
        412.0,
        true,
        |s| s.close_remote_host_dialog(true),
        body,
        t,
        layer,
    );
}

fn device_has_apns_token(dev: &DeviceSummary) -> bool {
    dev.extensions
        .as_ref()
        .and_then(|ext| ext.get("apns"))
        .and_then(|apns| apns.get("tokenConfigured"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn format_apns_environments(envs: &[RelayApnsEnvironment]) -> String {
    if envs.is_empty() {
        return "production".into();
    }
    let labels: Vec<&'static str> = envs
        .iter()
        .map(|e| match e {
            RelayApnsEnvironment::Production => "production",
            RelayApnsEnvironment::Sandbox => "sandbox",
        })
        .collect();
    labels.join(" / ")
}

/// The transport reports its *bind* address. Wildcards such as 0.0.0.0
/// are never destinations for a phone or another machine.
fn lan_listener_label(address: &str) -> String {
    let Ok(url) = url::Url::parse(address) else {
        return "局域网监听已开启".into();
    };
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    let status = if local {
        "仅监听本机"
    } else {
        "局域网监听已开启"
    };
    url.port_or_known_default().map_or_else(
        || status.to_owned(),
        |port| format!("{status} · 端口 {port}"),
    )
}

fn build_mobile_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let host = state.host_meta(&state.settings.active_host_id);
    let remote = host.is_some_and(|h| !h.is_local);
    let lan_desc = if remote {
        "请在远程主机上查看局域网监听地址".into()
    } else {
        state
            .local_lan_addr
            .as_deref()
            .map(lan_listener_label)
            .unwrap_or_else(|| "在同一局域网时，手机可直接连接主机".into())
    };
    let relay_desc = match &state.settings.relay_view {
        Some(rv) if rv.configured && rv.connected => {
            format!("已连接中继：{}", rv.relay_url.as_deref().unwrap_or(""))
        }
        Some(rv) if rv.configured => {
            format!(
                "已配置中继（重连中）：{}",
                rv.relay_url.as_deref().unwrap_or("")
            )
        }
        _ => "在「守护进程与中继」中配置中继，即可跨网络连接".into(),
    };

    let lan_active = !remote && (state.local_lan_addr.is_some() || !state.live_mode);
    let relay_connected = state
        .settings
        .relay_view
        .as_ref()
        .is_some_and(|r| r.connected);
    let relay_configured = state
        .settings
        .relay_view
        .as_ref()
        .is_some_and(|r| r.configured);

    let host_m3 = state.active_host_m3_status();
    let apns_desc = if host_m3.apns_enabled {
        format!(
            "中继已启用（{}），手机端离线时自动推送隐私安全的审批与运行提醒",
            format_apns_environments(&host_m3.apns_environments)
        )
    } else {
        "在中继服务端配置 Apple 推送密钥后即可启用".into()
    };
    let remote_term_desc = if host_m3.remote_terminal_enabled {
        "已就绪（按项目目录隔离），手机端可安全打开受限交互式终端"
    } else {
        "当前主机未开启远程终端能力"
    };

    let channel_body = col()
        .w_full()
        .child(settings_flat_row(
            "局域网直连（LAN）",
            lan_desc,
            status_dot_label(
                Some(if lan_active {
                    t.success
                } else {
                    t.text_muted.alpha(0.55)
                }),
                if remote {
                    "远程主机"
                } else if lan_active {
                    "运行中"
                } else {
                    "已关闭"
                },
                if lan_active { t.success } else { t.text_muted },
                t,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "盲转中继（Relay）",
            relay_desc,
            status_dot_label(
                relay_connected.then_some(t.success),
                if relay_connected {
                    "已连接"
                } else if relay_configured {
                    "已配置"
                } else {
                    "未配置"
                },
                if relay_connected {
                    t.success
                } else {
                    t.text_secondary
                },
                t,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(
            el().key("mobile-apns-row")
                .w_full()
                .child(settings_flat_row(
                    "离线推送（APNs）",
                    apns_desc,
                    status_dot_label(
                        host_m3.apns_enabled.then_some(t.success),
                        if host_m3.apns_enabled {
                            "已启用"
                        } else {
                            "未启用"
                        },
                        if host_m3.apns_enabled {
                            t.success
                        } else {
                            t.text_muted
                        },
                        t,
                    ),
                    t,
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            el().key("mobile-remote-terminal-row")
                .w_full()
                .child(settings_flat_row(
                    "远程终端",
                    remote_term_desc,
                    status_dot_label(
                        host_m3.remote_terminal_enabled.then_some(t.success),
                        if host_m3.remote_terminal_enabled {
                            "已就绪"
                        } else {
                            "未启用"
                        },
                        if host_m3.remote_terminal_enabled {
                            t.success
                        } else {
                            t.text_muted
                        },
                        t,
                    ),
                    t,
                )),
        );
    let channel_group = settings_group_section("连接通道", None, channel_body, t);

    let mut devices_body = col().w_full();

    if state.live_mode {
        if state.settings.devices.is_empty() {
            devices_body = devices_body.child(
                el().w_full().px(16.0).py(16.0).child(
                    text("尚未配对任何手机端或远程桌面设备")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for (idx, dev) in state.settings.devices.iter().enumerate() {
                if idx > 0 {
                    devices_body = devices_body.child(hairline(t.hairline).w_full());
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
                let apns_configured = dev.role == DeviceRole::Mobile && device_has_apns_token(dev);
                devices_body = devices_body.child(paired_device_row(
                    dev.device_id.0.clone(),
                    glyph,
                    dev.name.clone(),
                    format!("{role_txt} · {seen_txt}"),
                    dev.online,
                    apns_configured,
                    t,
                ));
            }
        }
    } else {
        devices_body = devices_body
            .child(paired_device_row(
                "dev-iphone".into(),
                &icons::SMARTPHONE,
                "iPhone 16 Pro".into(),
                "手机端 · 受限权限 · 3 分钟前活跃".into(),
                true,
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
                false,
                t,
            ));
    }

    let pair_link = instant_interactive(
        row()
            .key("mobile-go-pair")
            .role("button")
            .cursor(t.interactive_cursor())
            .w_full()
            .min_h(54.0)
            .px(16.0)
            .py(11.0)
            .gap(12.0)
            .center_y()
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.open_share_computer_dialog(true);
            })
            .child(
                col()
                    .grow(1.0)
                    .gap(2.0)
                    .child(
                        text("配对新的手机端设备")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                    )
                    .child(
                        text("生成一次性二维码，在手机端扫码并核对确认码")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    ),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 14.0).color(t.text_muted)),
    );

    devices_body = devices_body
        .child(hairline(t.hairline).w_full())
        .child(pair_link);
    let devices_group = settings_group_section("已配对设备", None, devices_body, t);

    col()
        .w_full()
        .gap(22.0)
        .child(section_header(
            "手机端",
            "查看连接通道，管理已配对的手机和桌面设备",
            host.map(|h| {
                text(h.name.clone())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .max_w(180.0)
                    .truncate()
                    .help(h.name.clone())
            }),
            t,
        ))
        .child(channel_group)
        .child(devices_group)
}

fn build_general_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let current_perm = match state.settings.default_permission_mode {
        PermissionMode::FullAccess => PermissionMode::FullAccess,
        PermissionMode::AutoAcceptEdits => PermissionMode::AutoAcceptEdits,
        PermissionMode::ApprovalRequired | PermissionMode::Auto => PermissionMode::ApprovalRequired,
    };
    let perm_pill = build_inline_choice_pill(
        "general-permission-mode",
        &[
            ("完全访问", PermissionMode::FullAccess),
            ("自动编辑", PermissionMode::AutoAcceptEdits),
            ("执行前确认", PermissionMode::ApprovalRequired),
        ],
        current_perm,
        t,
        |s, mode| {
            s.settings.default_permission_mode = mode;
            s.selected_permission_mode = mode;
            s.persist_ui_prefs();
        },
    );

    let running_send_pill = build_inline_choice_pill(
        "general-running-send-mode",
        &[
            ("默认排队", RunningSendMode::Queue),
            ("立即插话", RunningSendMode::Steer),
        ],
        state.settings.running_send_mode,
        t,
        |s, mode| {
            s.set_running_send_mode(mode);
        },
    );

    let behavior_body = col()
        .w_full()
        .child(settings_flat_row(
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
        .child(settings_flat_row(
            "默认权限策略",
            "新建会话时默认采用的 Agent 工具执行权限级别",
            perm_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "运行中发送方式",
            "Agent 执行时按 Enter 的默认行为，另一方式可随时用 ⌘↩ 触发",
            running_send_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "右侧工作台模式",
            "支持自由增删文件、改动、终端与检查点标签页",
            el().px(10.0)
                .h(26.0)
                .radius(13.0)
                .center()
                .fill(t.settings_badge_bg)
                .child(
                    text("动态多标签")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(
            el().key("general-kb-nav-row").w_full().child(settings_flat_row(
                "左侧栏显示知识库",
                match state.kb_env_override {
                    Some(true) => {
                        "在左侧主导航栏展示一级「知识库」工作区（当前由环境变量 PIGCODE_ENABLE_KB 开启）"
                    }
                    Some(false) => {
                        "当前由环境变量 PIGCODE_ENABLE_KB 关闭，移除环境变量后恢复此开关设置"
                    }
                    None => {
                        "在左侧主导航栏展示一级「知识库」工作区，管理本地/远程结构化 Markdown 笔记与双链"
                    }
                },
                Switch::new(state.kb_feature_enabled())
                    .flat()
                    .label("左侧栏显示知识库")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        let next = !s.settings.kb_enabled;
                        s.set_kb_feature_enabled(next);
                    })
                    .build(&t.kit),
                t,
            )),
        );
    let behavior_group = settings_group_section("会话与工作台", None, behavior_body, t);

    let defaults_group = build_general_agent_defaults_group(state, t, layer);
    let about_group = build_general_about_and_update_group(state, t);

    col()
        .w_full()
        .gap(22.0)
        .child(section_header(
            "通用",
            "桌面端基础行为、默认 Agent 回退策略与版本更新",
            None,
            t,
        ))
        .child(behavior_group)
        .child(defaults_group)
        .child(about_group)
}

fn build_general_agent_defaults_group(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let host_id = state.settings_target_host_id();
    let defaults = state.active_agent_defaults(&host_id.0);
    let available_agents: Vec<AgentInstanceOption> = state
        .store
        .host_slot(&host_id)
        .map(|slot| {
            slot.agents
                .iter()
                .filter(|a| a.enabled && a.available)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let find_agent = |id: &str| available_agents.iter().find(|a| a.id == id);
    let visible_models = |inst: &AgentInstanceOption| -> Vec<(String, String)> {
        inst.models
            .iter()
            .filter(|m| {
                !m.id.eq_ignore_ascii_case("default")
                    && !inst.hidden_models.iter().any(|h| h == &m.id)
            })
            .map(|m| (m.id.clone(), m.display_name.clone()))
            .collect()
    };

    let make_capsule =
        |key: &'static str, aria: &'static str, label: String, menu_kind: GeneralDefaultsMenu| {
            let open = state.general_defaults_menu == Some(menu_kind);
            let mut btn = instant_interactive(
                row()
                    .key(key)
                    .role("button")
                    .label(aria)
                    .cursor(t.interactive_cursor())
                    .h(32.0)
                    .px(11.0)
                    .gap(6.0)
                    .center_y()
                    .radius(16.0)
                    .fill(if open {
                        t.selected
                    } else {
                        t.settings_control_bg
                    })
                    .border(0.5, t.control_border)
                    .on_press(move |s: &mut DesktopState| {
                        s.general_defaults_menu = if s.general_defaults_menu == Some(menu_kind) {
                            None
                        } else {
                            Some(menu_kind)
                        };
                    })
                    .child(
                        text(label)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .max_w(160.0),
                    )
                    .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted)),
            );
            if !open {
                btn = btn.hover(t.hover).press(t.selected);
            }
            btn
        };

    type DefaultsMenuOption = (String, bool, Box<dyn Fn(&mut DesktopState)>);

    let mount_menu = |anchor_key: &'static str,
                      scrim_key: &'static str,
                      items: Vec<DefaultsMenuOption>,
                      layer: &mut Vec<El>| {
        let cursor = t.interactive_cursor();
        let mut body = col()
            .key(format!("{anchor_key}-popover"))
            .w(228.0)
            .max_h(280.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (idx, (label, selected, action)) in items.into_iter().enumerate() {
            let mut item_row = instant_interactive(
                row()
                    .key(format!("{anchor_key}-opt-{idx}"))
                    .role("menuitem")
                    .cursor(cursor)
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
                    .on_press(move |s: &mut DesktopState| action(s))
                    .child(
                        text(label)
                            .font(t.ty_caption)
                            .color(if selected {
                                t.text_primary
                            } else {
                                t.text_secondary
                            })
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            );
            if selected {
                item_row = item_row.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
            } else {
                item_row = item_row.hover(t.hover).press(t.selected);
            }
            body = body.child(item_row);
        }
        layer.push(
            scrim::<DesktopState>(scrim_key, |s| {
                s.general_defaults_menu = None;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            anchor_key,
            Placement::BottomEnd,
            6.0,
        ));
    };

    // Row 1: Global Default Agent + optional Model capsule
    let def_agent_label = defaults
        .default_selection
        .as_ref()
        .map(|sel| {
            find_agent(&sel.instance_id)
                .map_or_else(|| sel.instance_id.clone(), |a| a.display_name.clone())
        })
        .unwrap_or_else(|| "自动选择首个可用".to_owned());
    let def_agent_btn = make_capsule(
        "general-default-agent-dd",
        "选择新建会话默认 Agent",
        def_agent_label,
        GeneralDefaultsMenu::DefaultAgent,
    );
    if state.general_defaults_menu == Some(GeneralDefaultsMenu::DefaultAgent) {
        let cur_id = defaults
            .default_selection
            .as_ref()
            .map(|s| s.instance_id.as_str());
        let mut opts: Vec<DefaultsMenuOption> = vec![(
            "自动选择首个可用".to_owned(),
            cur_id.is_none(),
            Box::new(|s| s.set_global_default_selection(None)),
        )];
        for inst in &available_agents {
            let iid = inst.id.clone();
            let def_m = inst.default_model_id.clone();
            opts.push((
                inst.display_name.clone(),
                cur_id == Some(inst.id.as_str()),
                Box::new(move |s| {
                    s.set_global_default_selection(Some(AgentModelSelection {
                        instance_id: iid.clone(),
                        model_id: def_m.clone(),
                    }));
                }),
            ));
        }
        mount_menu(
            "general-default-agent-dd",
            "general-default-agent-scrim",
            opts,
            layer,
        );
    }

    let mut default_controls = row().gap(8.0).center_y().child(def_agent_btn);
    if let Some(sel) = &defaults.default_selection
        && let Some(inst) = find_agent(&sel.instance_id)
    {
        let models = visible_models(inst);
        if !models.is_empty() {
            let model_label = sel
                .model_id
                .as_deref()
                .map(|mid| {
                    models
                        .iter()
                        .find(|(id, _)| id == mid)
                        .map_or_else(|| mid.to_owned(), |(_, name)| name.clone())
                })
                .unwrap_or_else(|| "跟随实例默认".to_owned());
            default_controls = default_controls.child(make_capsule(
                "general-default-model-dd",
                "选择默认 Agent 模型",
                model_label,
                GeneralDefaultsMenu::DefaultModel,
            ));
            if state.general_defaults_menu == Some(GeneralDefaultsMenu::DefaultModel) {
                let iid = sel.instance_id.clone();
                let iid_none = iid.clone();
                let cur_mid = sel.model_id.as_deref();
                let mut opts: Vec<DefaultsMenuOption> = vec![(
                    "跟随实例默认".to_owned(),
                    cur_mid.is_none(),
                    Box::new(move |s| {
                        s.set_global_default_selection(Some(AgentModelSelection {
                            instance_id: iid_none.clone(),
                            model_id: None,
                        }));
                    }),
                )];
                for (mid, mname) in models {
                    let iid_m = iid.clone();
                    let mid_c = mid.clone();
                    opts.push((
                        mname,
                        cur_mid == Some(mid.as_str()),
                        Box::new(move |s| {
                            s.set_global_default_selection(Some(AgentModelSelection {
                                instance_id: iid_m.clone(),
                                model_id: Some(mid_c.clone()),
                            }));
                        }),
                    ));
                }
                mount_menu(
                    "general-default-model-dd",
                    "general-default-model-scrim",
                    opts,
                    layer,
                );
            }
        }
    }

    // Row 2: Quota-Exhaustion Auto-Fallback Agent + optional Model capsule
    let fb_agent_label = defaults
        .fallback_selection
        .as_ref()
        .map(|sel| {
            find_agent(&sel.instance_id)
                .map_or_else(|| sel.instance_id.clone(), |a| a.display_name.clone())
        })
        .unwrap_or_else(|| "关闭".to_owned());
    let fb_agent_btn = make_capsule(
        "general-fallback-agent-dd",
        "选择限额耗尽自动回退 Agent",
        fb_agent_label,
        GeneralDefaultsMenu::FallbackAgent,
    );
    if state.general_defaults_menu == Some(GeneralDefaultsMenu::FallbackAgent) {
        let cur_id = defaults
            .fallback_selection
            .as_ref()
            .map(|s| s.instance_id.as_str());
        let mut opts: Vec<DefaultsMenuOption> = vec![(
            "关闭".to_owned(),
            cur_id.is_none(),
            Box::new(|s| s.set_fallback_selection(None)),
        )];
        for inst in &available_agents {
            let iid = inst.id.clone();
            let def_m = inst.default_model_id.clone();
            opts.push((
                inst.display_name.clone(),
                cur_id == Some(inst.id.as_str()),
                Box::new(move |s| {
                    s.set_fallback_selection(Some(AgentModelSelection {
                        instance_id: iid.clone(),
                        model_id: def_m.clone(),
                    }));
                }),
            ));
        }
        mount_menu(
            "general-fallback-agent-dd",
            "general-fallback-agent-scrim",
            opts,
            layer,
        );
    }

    let mut fallback_controls = row().gap(8.0).center_y().child(fb_agent_btn);
    if let Some(sel) = &defaults.fallback_selection
        && let Some(inst) = find_agent(&sel.instance_id)
    {
        let models = visible_models(inst);
        if !models.is_empty() {
            let model_label = sel
                .model_id
                .as_deref()
                .map(|mid| {
                    models
                        .iter()
                        .find(|(id, _)| id == mid)
                        .map_or_else(|| mid.to_owned(), |(_, name)| name.clone())
                })
                .unwrap_or_else(|| "跟随实例默认".to_owned());
            fallback_controls = fallback_controls.child(make_capsule(
                "general-fallback-model-dd",
                "选择自动回退模型",
                model_label,
                GeneralDefaultsMenu::FallbackModel,
            ));
            if state.general_defaults_menu == Some(GeneralDefaultsMenu::FallbackModel) {
                let iid = sel.instance_id.clone();
                let iid_none = iid.clone();
                let cur_mid = sel.model_id.as_deref();
                let mut opts: Vec<DefaultsMenuOption> = vec![(
                    "跟随实例默认".to_owned(),
                    cur_mid.is_none(),
                    Box::new(move |s| {
                        s.set_fallback_selection(Some(AgentModelSelection {
                            instance_id: iid_none.clone(),
                            model_id: None,
                        }));
                    }),
                )];
                for (mid, mname) in models {
                    let iid_m = iid.clone();
                    let mid_c = mid.clone();
                    opts.push((
                        mname,
                        cur_mid == Some(mid.as_str()),
                        Box::new(move |s| {
                            s.set_fallback_selection(Some(AgentModelSelection {
                                instance_id: iid_m.clone(),
                                model_id: Some(mid_c.clone()),
                            }));
                        }),
                    ));
                }
                mount_menu(
                    "general-fallback-model-dd",
                    "general-fallback-model-scrim",
                    opts,
                    layer,
                );
            }
        }
    }

    let mut body = col()
        .w_full()
        .child(settings_flat_row(
            "新建会话默认 Agent",
            "未设置项目级覆盖时，新建会话默认选中的 Agent 实例与模型（右键侧栏项目可单独覆盖）",
            default_controls,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "限额耗尽自动回退",
            "当默认 Agent 的配额窗口达到 100% 且未重置时，新建会话自动回退到备选实例",
            fallback_controls,
            t,
        ));

    if !defaults.project_overrides.is_empty() {
        for (pid, sel) in &defaults.project_overrides {
            let proj_name = state
                .project_by_id(pid)
                .map_or_else(|| pid.clone(), |p| p.name.clone());
            let inst_name = find_agent(&sel.instance_id)
                .map_or_else(|| sel.instance_id.clone(), |a| a.display_name.clone());
            let hid_c = host_id.0.clone();
            let pid_c = pid.clone();
            body = body
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    format!("项目覆盖 · {proj_name}"),
                    format!("当前默认：{inst_name}"),
                    quiet_text_btn(
                        format!("general-clear-proj-default-{pid}"),
                        "恢复全局",
                        t.text_secondary,
                        t,
                        move |s| s.set_project_default_override(&hid_c, &pid_c, None),
                    ),
                    t,
                ));
        }
    }

    settings_group_section("默认 Agent 与回退", None, body, t).key("general-agent-defaults-group")
}

fn build_general_about_and_update_group(state: &DesktopState, t: &PigcodeTheme) -> El {
    let phase = &state.settings.app_update.phase;
    let checking = matches!(phase, AppUpdatePhase::Checking);
    let downloading = matches!(phase, AppUpdatePhase::Downloading { .. });

    let status_el = match phase {
        AppUpdatePhase::Idle => status_dot_label(None, "点击右侧按钮检查新版本", t.text_muted, t),
        AppUpdatePhase::Checking => status_dot_label(None, "检查中…", t.text_secondary, t),
        AppUpdatePhase::UpToDate { .. } => {
            status_dot_label(Some(t.success), "已是最新版本", t.success, t)
        }
        AppUpdatePhase::Available(rel) => status_dot_label(
            Some(t.primary_bg),
            format!("发现新版本 v{}", rel.version),
            t.text_primary,
            t,
        ),
        AppUpdatePhase::Downloading {
            release,
            downloaded_bytes,
            total_bytes,
        } => {
            let progress_txt = match total_bytes {
                Some(total) if *total > 0 => {
                    let pct =
                        ((*downloaded_bytes as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                    format!(
                        "正在下载 v{}（{pct:.0}% · {} / {}）",
                        release.version,
                        format_download_bytes(*downloaded_bytes),
                        format_download_bytes(*total)
                    )
                }
                _ => format!(
                    "正在下载 v{}（{}）",
                    release.version,
                    format_download_bytes(*downloaded_bytes)
                ),
            };
            status_dot_label(Some(t.primary_bg), progress_txt, t.text_secondary, t)
        }
        AppUpdatePhase::Downloaded { release, download } => status_dot_label(
            Some(t.success),
            if download.verified_checksum {
                format!("v{} 更新包已下载并完成 SHA-256 校验", release.version)
            } else {
                format!("v{} 更新包已下载", release.version)
            },
            t.success,
            t,
        ),
        AppUpdatePhase::Error(err) => status_dot_label(Some(t.danger), err.clone(), t.danger, t),
    };

    let version_row = row()
        .key("general-current-version-row")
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
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .flex_wrap()
                        .child(
                            text(format!("Pigcode v{CURRENT_APP_VERSION}"))
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(quiet_badge(current_arch_badge(), t.text_muted, t)),
                )
                .child(status_el),
        )
        .child(pill_secondary_btn(
            "general-check-update-btn",
            if checking {
                "检查中…"
            } else {
                "检查更新"
            },
            Some(&icons::REFRESH),
            checking || downloading,
            t,
            |s| s.check_app_updates(false),
        ));

    let mut body = col().w_full().child(version_row);

    if let Some(release) = state.settings.app_update.available_release() {
        let mut action_btns = row().gap(8.0).center_y();
        match phase {
            AppUpdatePhase::Available(rel) => {
                if rel.asset.is_some() {
                    action_btns = action_btns.child(pill_primary_btn(
                        "general-download-update-btn",
                        "下载并校验",
                        t,
                        |s| s.download_app_update(),
                    ));
                }
            }
            AppUpdatePhase::Downloading { .. } => {
                action_btns = action_btns.child(
                    el().key("general-downloading-pill")
                        .h(32.0)
                        .px(12.0)
                        .radius(16.0)
                        .center()
                        .fill(t.settings_badge_bg)
                        .child(text("下载中…").font(t.ty_caption).color(t.text_muted)),
                );
            }
            AppUpdatePhase::Downloaded { .. } => {
                action_btns = action_btns.child(pill_primary_btn(
                    "general-open-update-dir-btn",
                    "打开更新包目录",
                    t,
                    |s| s.open_downloaded_update_dir(),
                ));
            }
            _ => {}
        }
        if release.notes_url.is_some() {
            action_btns = action_btns.child(pill_secondary_btn(
                "general-release-notes-btn",
                "发布说明",
                Some(&icons::EXTERNAL_LINK),
                false,
                t,
                |s| s.open_app_update_notes(),
            ));
        }

        let summary_desc = match phase {
            AppUpdatePhase::Downloaded { download, .. } => {
                format!("已保存至 {}", download.file_path.display())
            }
            _ if !release.summary.is_empty() => release.summary.clone(),
            _ => "包含当前系统架构安装包，下载完成后将自动校验 SHA-256。".into(),
        };

        let mut title_line = row().gap(8.0).center_y().flex_wrap().child(
            text(format!("新版本 v{}", release.version))
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        );
        if let Some(asset) = &release.asset
            && asset.sha256.is_some()
        {
            title_line = title_line.child(quiet_badge("SHA-256 校验", t.text_secondary, t));
        }

        let update_detail_row = row()
            .key("general-update-available-row")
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
                    .child(title_line)
                    .child(
                        text(summary_desc)
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap(),
                    ),
            )
            .child(action_btns);

        body = body
            .child(hairline(t.hairline).w_full())
            .child(update_detail_row);
    }

    body = body
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动时自动检查更新",
            "桌面端启动后在后台静默检查新版本，不阻塞工作台启动",
            Switch::new(state.settings.auto_check_app_updates)
                .flat()
                .label("启动时自动检查更新")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let next = !s.settings.auto_check_app_updates;
                    s.set_auto_check_app_updates(next);
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "首次使用引导",
            "随时重新打开引导向导，核对本地主机、可用 Agent 与首个项目目录",
            pill_secondary_btn(
                "general-reopen-onboarding-btn",
                "重新查看新手引导",
                Some(&icons::SPARK),
                false,
                t,
                |s| s.open_onboarding_modal(),
            ),
            t,
        ));

    settings_group_section("关于与更新", None, body, t).key("general-about-update-group")
}

fn build_daemon_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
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
        let mut ring = el()
            .key(format!("host-dot-pick-{dot:?}"))
            .role("button")
            .cursor(cursor)
            .size(26.0, 26.0)
            .radius(13.0)
            .center()
            .fill(t.settings_control_bg)
            .border(
                if selected { 2.0 } else { 1.0 },
                if selected {
                    t.primary_bg
                } else {
                    t.control_border
                },
            )
            .on_press(move |s: &mut DesktopState| {
                s.set_host_dot_color(&hid, *dot);
            })
            .child(el().size(14.0, 14.0).radius(7.0).fill(dot.color(t.dark)));
        if !selected {
            ring = ring.hover(t.hover);
        }
        dots = dots.child(instant_interactive(ring));
    }

    let host_name_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(196.0),
            16.0,
            &state.settings.host_name_edit,
            "主机名称",
            "主机显示名称",
            t,
            |s| &mut s.settings.host_name_edit,
        ))
        .child(pill_primary_btn(
            "settings-save-host-name",
            "保存",
            t,
            |s| s.save_host_name(),
        ));

    let profile_desc = state
        .local_profile_dir
        .as_ref()
        .map(|p| format!("数据目录：{}", p.display()))
        .unwrap_or_else(|| "通过本地内核或 E2EE 通道保持项目与 PTY 持久运行".into());

    let identity_body = col()
        .w_full()
        .child(settings_flat_row(
            "主机显示名称",
            "在手机端与其他远程桌面端展示的当前主机名称",
            host_name_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "主机识别色",
            "在会话侧栏和主机列表中用小圆点区分主机",
            dots,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "主机守护进程状态",
            profile_desc,
            status_dot_label(
                Some(if active_online {
                    t.success
                } else {
                    t.text_muted.alpha(0.55)
                }),
                if active_online {
                    "运行中 · v1"
                } else {
                    "离线 · 仅本地缓存"
                },
                if active_online {
                    t.success
                } else {
                    t.text_muted
                },
                t,
            ),
            t,
        ));

    let mut identity_group = settings_group_section("主机身份与状态", None, identity_body, t);

    if let Some(err) = &state.local_host_error {
        identity_group = identity_group.child(
            el().w_full()
                .px(12.0)
                .py(10.0)
                .radius(10.0)
                .fill(t.settings_card_bg)
                .border(0.5, t.danger.alpha(0.5))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    let relay_connected = state
        .settings
        .relay_view
        .as_ref()
        .is_some_and(|r| r.connected);
    let relay_status_txt = match &state.settings.relay_view {
        Some(rv) if rv.connected => "已连接",
        Some(rv) if rv.configured => "已保存（重连中）",
        _ => "未配置",
    };

    let relay_body = col()
        .w_full()
        .child(settings_flat_row(
            "中继地址",
            "跨网访问与手机端推送使用的盲转中继服务 URL",
            settings_field_input(
                Some(280.0),
                10.0,
                &state.settings.relay_url_edit,
                "中继地址",
                "https://relay.example.com",
                t,
                |s| &mut s.settings.relay_url_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "访问令牌",
            "中继服务端配置的认证 Token（本地加密存储）",
            settings_secure_field_input(
                Some(280.0),
                10.0,
                &state.settings.relay_token_edit,
                "访问令牌",
                "填写中继服务端配置的 Token",
                t,
                |s| &mut s.settings.relay_token_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(12.0)
                .justify_end()
                .center_y()
                .gap(8.0)
                .child(quiet_text_btn(
                    "settings-relay-clear",
                    "清除配置",
                    t.text_secondary,
                    t,
                    |s| s.clear_relay_config(),
                ))
                .child(pill_primary_btn(
                    "settings-relay-save",
                    "测试并保存",
                    t,
                    |s| s.save_relay_config(),
                )),
        );
    let relay_group = settings_group_section(
        "盲转中继（Relay）",
        Some(status_dot_label(
            relay_connected.then_some(t.success),
            relay_status_txt,
            if relay_connected {
                t.success
            } else {
                t.text_secondary
            },
            t,
        )),
        relay_body,
        t,
    )
    .key("settings-relay-card");

    col()
        .w_full()
        .gap(22.0)
        .child(section_header(
            "守护进程、中继与识别色",
            "配置当前所选主机的名称、识别圆点颜色、盲转中继与后台状态",
            None,
            t,
        ))
        .child(identity_group)
        .child(relay_group)
}

fn paired_device_row(
    device_id: String,
    glyph: &'static Icon,
    name: String,
    meta: String,
    online: bool,
    apns_token_configured: bool,
    t: &PigcodeTheme,
) -> El {
    let revoke_id = device_id.clone();
    let revoke_name = name.clone();
    let mut name_row = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(text(name).font(t.ty_ui_medium).color(t.text_primary))
        .children(online.then(|| el().size(6.0, 6.0).radius(3.0).fill(t.success)));
    if apns_token_configured {
        name_row = name_row.child(
            el().key(format!("paired-dev-apns-pill-{device_id}"))
                .child(quiet_badge("已开启离线推送", t.text_secondary, t)),
        );
    }
    row()
        .key(format!("paired-dev-{device_id}"))
        .w_full()
        .min_h(54.0)
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .child(icon(glyph, 16.0).color(t.text_secondary))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(name_row)
                .child(text(meta).font(t.ty_caption).color(t.text_muted)),
        )
        .child(quiet_text_btn(
            format!("dev-revoke-{device_id}"),
            "吊销",
            t.danger,
            t,
            move |s| s.request_device_revoke(&revoke_id, &revoke_name),
        ))
}

fn mount_revoke_confirmation(name: &str, host_name: &str, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let body = col()
        .w_full()
        .padding(22.0)
        .gap(12.0)
        .child(
            text("吊销设备授权？")
                .font(t.ty_heading)
                .color(t.text_primary),
        )
        .child(
            text(format!(
                "「{name}」将断开与「{host_name}」的连接。再次访问这台主机需要重新配对。"
            ))
            .font(t.ty_ui)
            .color(t.text_secondary)
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .justify_end()
                .gap(8.0)
                .child(pill_secondary_btn(
                    "revoke-device-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.settings.pending_revoke = None,
                ))
                .child(instant_interactive(
                    el().key("revoke-device-confirm")
                        .role("button")
                        .label("确认吊销")
                        .cursor(t.interactive_cursor())
                        .h(32.0)
                        .px(14.0)
                        .radius(16.0)
                        .center()
                        .fill(t.danger)
                        .on_press(DesktopState::confirm_device_revoke)
                        .child(text("吊销授权").font(t.ty_caption).color(Color::WHITE)),
                )),
        );
    mount_settings_modal(
        "revoke-device-dialog",
        412.0,
        true,
        |s| s.settings.pending_revoke = None,
        body,
        t,
        layer,
    );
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
    if digits.len() == 6 && digits.is_ascii() {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        code.to_owned()
    }
}

#[cfg(test)]
mod layout_tests;
