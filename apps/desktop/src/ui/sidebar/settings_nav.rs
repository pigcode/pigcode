//! Filter the sidebar without switching the active form until the user chooses a result.

use rune::{Color, El, Icon, Key, ScrollSpec, col, el, icon, row, text};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{DesktopState, SettingsSection};
use crate::ui::{icons, settings::instant_interactive, theme::PigcodeTheme};

use super::flat_nav_row;

type Section = (SettingsSection, &'static Icon, &'static str);

const APP: &[Section] = &[
    (
        SettingsSection::General,
        &icons::SLIDERS,
        "general 更新 默认 权限 排队 发送 启动",
    ),
    (
        SettingsSection::Appearance,
        &icons::PALETTE,
        "appearance 主题 字体 字号 深色 浅色 全宽 透明 颜色 光标 动画",
    ),
    (
        SettingsSection::Mobile,
        &icons::SMARTPHONE,
        "mobile 手机 配对 设备 推送 二维码",
    ),
    (
        SettingsSection::RemoteHosts,
        &icons::HOST_NODE,
        "host 连接 配对 共享 设备 局域网",
    ),
];
const HOST: &[Section] = &[
    (
        SettingsSection::Agents,
        &icons::BOT,
        "代理 实例 模型 账号 登录 codex claude opencode acp",
    ),
    (
        SettingsSection::Subagents,
        &icons::FORK,
        "subagent 子智能体 委派",
    ),
    (SettingsSection::Mcp, &icons::PLUG, "服务器 工具"),
    (SettingsSection::Skills, &icons::SPARK, "技能"),
    (
        SettingsSection::BrowserUse,
        &icons::GLOBE,
        "browser 网页 html",
    ),
    (
        SettingsSection::ComputerUse,
        &icons::LAPTOP,
        "computer use 电脑操作 屏幕 辅助功能",
    ),
    (
        SettingsSection::Daemon,
        &icons::SHIELD,
        "daemon relay 主机名 识别色 令牌 token 后台",
    ),
];

fn matches(section: &Section, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let label = section.0.label().to_lowercase();
    query
        .split_whitespace()
        .all(|word| label.contains(word) || section.2.contains(word))
}

fn search(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut input = TextInput::new(&state.settings.search_edit)
        .plain()
        .label("搜索设置")
        .placeholder("搜索设置")
        .leading_icon(&icons::SEARCH)
        .width(None)
        .text_style(t.ty_ui)
        .on_edit(|s: &mut DesktopState| &mut s.settings.search_edit)
        .on_change(|s: &mut DesktopState, tx| {
            s.settings.config_host_menu_open = false;
            tx.scroll_to_instant("settings-nav-scroll", 0.0, 0.0);
        })
        .on_key(|s: &mut DesktopState, key, tx| {
            if key.key == Key::Escape && !s.settings.search_edit.text.is_empty() {
                s.settings.search_edit.replace_text("");
                tx.scroll_to_instant("settings-nav-scroll", 0.0, 0.0);
                return true;
            }
            false
        })
        .on_submit(|s: &mut DesktopState, tx| {
            let query = s.settings.search_edit.text.trim().to_lowercase();
            if !query.is_empty()
                && let Some((section, ..)) =
                    APP.iter().chain(HOST).find(|item| matches(item, &query))
            {
                s.open_settings(*section);
                tx.scroll_into_view_in("settings-nav-scroll", format!("settings-nav-{section:?}"));
            }
        });
    if !state.settings.search_edit.text.is_empty() {
        input = input.trailing(instant_interactive(
            el().key("settings-search-clear")
                .role("button")
                .label("清空设置搜索")
                .size(20.0, 20.0)
                .radius(10.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press_tx(|s: &mut DesktopState, tx| {
                    s.settings.search_edit.replace_text("");
                    tx.focus_when_shown("settings-search-input", false);
                    tx.scroll_to_instant("settings-nav-scroll", 0.0, 0.0);
                })
                .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
        ));
    }
    el().w_full()
        .radius(9.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(input.build(&t.kit).key("settings-search-input"))
}

fn host_picker(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let active = state
        .host_meta(&state.settings.active_host_id)
        .or_else(|| state.hosts.first());
    let name = active.map_or("本机", |h| h.name.as_str());
    let can_switch = state.hosts.len() > 1;
    let open = can_switch && state.settings.config_host_menu_open;
    let mut trigger = row()
        .key("settings-host-picker")
        .w_full()
        .h(32.0)
        .px(11.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .fill(if open {
            t.selected
        } else {
            t.settings_control_bg
        })
        .border(0.5, t.control_border)
        .children(active.map(|h| el().size(7.0, 7.0).radius(3.5).fill(h.dot.color(t.dark))))
        .child(
            text(name)
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if !can_switch {
        return trigger.help(name.to_owned());
    }
    trigger = trigger
        .role("button")
        .cursor(t.interactive_cursor())
        .label(format!("切换配置主机，当前为{name}"))
        .help(name.to_owned())
        .on_press(|s: &mut DesktopState| s.settings.config_host_menu_open = true)
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
    if !open {
        return instant_interactive(trigger.hover(t.hover).press(t.selected));
    }

    let mut menu = col()
        .key("config-host-options")
        .w((state.sidebar_width - 24.0).max(212.0))
        .max_h(244.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for host in &state.hosts {
        let selected = state.settings.active_host_id == host.id;
        let id = host.id.clone();
        let mut option = row()
            .key(format!("config-host-{}", host.id))
            .role("button")
            .label(host.name.clone())
            .help(host.name.clone())
            .w_full()
            .h(32.0)
            .px(9.0)
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .on_press(move |s: &mut DesktopState| {
                s.settings.config_host_menu_open = false;
                if let Some(host) = s.host_meta(&id) {
                    s.select_settings_host(id.clone(), host.name.clone());
                }
            })
            .child(el().size(7.0, 7.0).radius(3.5).fill(host.dot.color(t.dark)))
            .child(
                text(host.name.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .children((host.is_local || !host.online).then(|| {
                text(if !host.online { "离线" } else { "本机" })
                    .font(t.ty_small)
                    .color(t.text_muted)
            }))
            .children(selected.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
        if !selected {
            option = option.hover(t.hover);
        }
        menu = menu.child(instant_interactive(option));
    }
    layer.push(scrim("config-host-scrim", |s: &mut DesktopState| {
        s.settings.config_host_menu_open = false;
    }));
    let surface = popover::raised(&t.kit, menu, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "settings-host-picker",
        Placement::BottomStart,
        6.0,
    ));
    instant_interactive(trigger)
}

pub(super) fn build(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let query = state.settings.search_edit.text.trim().to_lowercase();
    let mut list = col()
        .key("settings-nav-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(4.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let mut found = false;
    for (items, label, scoped) in [(APP, "应用与连接", false), (HOST, "当前配置主机", true)]
    {
        let mut filtered = items.iter().filter(|item| matches(item, &query)).peekable();
        if filtered.peek().is_none() {
            continue;
        }
        list = list.child(
            el().px(8.0)
                .pt(if found { 14.0 } else { 12.0 })
                .pb(4.0)
                .child(text(label).font(t.ty_caption).color(t.text_muted)),
        );
        found = true;
        if scoped {
            list = list.child(host_picker(state, t, layer)).child(el().h(4.0));
        }
        for &(section, glyph, _) in filtered {
            let mut item = flat_nav_row(
                format!("settings-nav-{section:?}"),
                glyph,
                section.label(),
                None,
                state.settings.section == section,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.open_settings(section);
                tx.scroll_into_view_in("settings-nav-scroll", format!("settings-nav-{section:?}"));
            });
            if section == SettingsSection::General
                && state.settings.app_update.has_available_update()
            {
                item = item.child(
                    el().key("settings-nav-general-update-dot")
                        .size(6.0, 6.0)
                        .radius(3.0)
                        .fill(t.primary_bg)
                        .a11y_hidden(),
                );
            }
            list = list.child(instant_interactive(item));
        }
    }
    if !found {
        list = list.child(
            col()
                .key("settings-no-results")
                .w_full()
                .px(12.0)
                .pt(26.0)
                .gap(6.0)
                .items_center()
                .child(
                    text("未找到相关设置")
                        .font(t.ty_ui_medium)
                        .color(t.text_secondary),
                )
                .child(
                    text("试试「字体」或「中继」")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    }
    col()
        .key("settings-sidebar")
        .w(state.sidebar_width)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .px(12.0)
        .py(12.0)
        .gap(4.0)
        .fill(t.pane_bg)
        .child(search(state, t))
        .child(list)
}
