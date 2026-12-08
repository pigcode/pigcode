//! `⌘K` / `Ctrl+K` global command palette floating overlay.
//!
//! Matches RFC 04 §3.6 & 07-command-palette:
//! - Centered top-biased 600px floating card (`r=14`, `0.5px` hairline, soft ambient + key shadow).
//! - 48px search field + 34px filter strip (`全部` / `会话` / `项目` / `命令`) + grouped flat rows
//!   (neutral translucent gray selection, de-boxed remote host dot) + 32px keyboard hint footer.

use rune::{Color, El, Icon, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::TextInput;

use crate::state::{DesktopState, PaletteFilter, SettingsSection};
use crate::ui::icons;
use crate::ui::theme::{HostDotColor, PigcodeTheme, ThemeMode};

#[derive(Debug, Clone)]
pub enum PaletteAction {
    OpenThread(String),
    SelectProject(String),
    AddProject,
    NewThread,
    ToggleTheme,
    OpenDiff,
    ToggleTerminal,
    OpenBrowser,
    OpenComputerUse,
    CompactThread,
    OpenUsage,
    OpenSettings,
    OpenBrowserUseSettings,
    OpenComputerUseSettings,
    OpenMcp,
    OpenSkills,
    OpenHosts,
}

#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub category: PaletteFilter,
    pub title: String,
    pub subtitle: Option<String>,
    pub host_dot: Option<(HostDotColor, String)>,
    pub shortcut: Option<&'static str>,
    pub glyph: &'static Icon,
    pub action: PaletteAction,
}

/// Builds the live filtered list of command palette entries for the current query and filter.
#[must_use]
pub fn filtered_entries(state: &DesktopState) -> Vec<PaletteEntry> {
    let q = state.palette.query.text.trim().to_lowercase();
    let filter = state.palette.filter;
    let mut out = Vec::new();

    if matches!(filter, PaletteFilter::All | PaletteFilter::Threads) {
        for th in &state.threads {
            let host = state.host_meta(&th.host_id);
            let host_name = host.map(|h| h.name.as_str()).unwrap_or("");
            let matches_q = q.is_empty()
                || th.title.to_lowercase().contains(&q)
                || th.subtitle.to_lowercase().contains(&q)
                || host_name.to_lowercase().contains(&q);
            if matches_q {
                let host_dot = host.and_then(|h| {
                    if h.is_local {
                        None
                    } else {
                        Some((h.dot, h.name.clone()))
                    }
                });
                out.push(PaletteEntry {
                    category: PaletteFilter::Threads,
                    title: th.title.clone(),
                    subtitle: Some(th.subtitle.clone()),
                    host_dot,
                    shortcut: None,
                    glyph: &icons::PENCIL,
                    action: PaletteAction::OpenThread(th.id.clone()),
                });
            }
        }
    }

    if matches!(filter, PaletteFilter::All | PaletteFilter::Projects) {
        for proj in &state.projects {
            let host = state.host_meta(&proj.host_id);
            let desc = match host {
                Some(h) => format!("{} · {}", h.name, h.channel_label),
                None => proj.root_path.clone().unwrap_or_default(),
            };
            if q.is_empty()
                || proj.name.to_lowercase().contains(&q)
                || desc.to_lowercase().contains(&q)
            {
                let host_dot = host.and_then(|h| (!h.is_local).then(|| (h.dot, h.name.clone())));
                out.push(PaletteEntry {
                    category: PaletteFilter::Projects,
                    title: proj.name.clone(),
                    subtitle: Some(desc),
                    host_dot,
                    shortcut: None,
                    glyph: &icons::FOLDER,
                    action: PaletteAction::SelectProject(proj.id.clone()),
                });
            }
        }
    }

    if matches!(filter, PaletteFilter::All | PaletteFilter::Commands) {
        let commands = [
            (
                "新建会话",
                "回到空白引导页并开始新会话",
                if cfg!(target_os = "macos") {
                    "⌘N"
                } else {
                    "Ctrl N"
                },
                &icons::PENCIL,
                PaletteAction::NewThread,
            ),
            (
                "添加项目文件夹",
                "从本机选择一个项目目录并注册到 Pigcode",
                "",
                &icons::FOLDER_PLUS,
                PaletteAction::AddProject,
            ),
            (
                "切换浅色 / 深色模式",
                "即时切换统一内容画布与石墨控件明暗主题",
                "",
                &icons::PALETTE,
                PaletteAction::ToggleTheme,
            ),
            (
                "打开改动（Diff）标签页",
                "在右侧工作台查看当前工作区的统一 / 分栏差异",
                if cfg!(target_os = "macos") {
                    "⇧⌘R"
                } else {
                    "Ctrl Shift R"
                },
                &icons::DIFF_PM,
                PaletteAction::OpenDiff,
            ),
            (
                "切换底部终端抽屉",
                "显示或收起嵌入式 GPU PTY 终端",
                if cfg!(target_os = "macos") {
                    "⌘J"
                } else {
                    "Ctrl J"
                },
                &icons::TERMINAL,
                PaletteAction::ToggleTerminal,
            ),
            (
                "打开内置浏览器（Browser Use）",
                "在右侧工作台打开 Chromium (CEF 156) 浏览器与零端口 CDP 面板",
                "",
                &icons::GLOBE,
                PaletteAction::OpenBrowser,
            ),
            (
                "打开桌面接管（Computer Use）",
                "在右侧工作台打开原生桌面预览、Appshots 与硬件急停面板",
                "",
                &icons::LAPTOP,
                PaletteAction::OpenComputerUse,
            ),
            (
                "压缩当前会话上下文",
                "总结当前对话历史并重置底层 Agent 上下文窗口（/compact）",
                "",
                &icons::MINIMIZE_2,
                PaletteAction::CompactThread,
            ),
            (
                "打开用量与剩余额度",
                "查看所有 Agent 账号剩余额度、Token 趋势、估算费用与调用明细",
                "",
                &icons::SLIDERS,
                PaletteAction::OpenUsage,
            ),
            (
                "打开 Agent 设置",
                "管理本机与远程主机上的 Agent 实例、独立登录凭证与模型",
                if cfg!(target_os = "macos") {
                    "⌘,"
                } else {
                    "Ctrl ,"
                },
                &icons::SETTINGS,
                PaletteAction::OpenSettings,
            ),
            (
                "管理 MCP 服务器",
                "配置托管、项目级与外部发现的 MCP 工具服务器",
                "",
                &icons::PLUG,
                PaletteAction::OpenMcp,
            ),
            (
                "浏览器控制设置（Browser Use）",
                "开关浏览器控制、默认浏览器、书签导入与缓存清理",
                "",
                &icons::GLOBE,
                PaletteAction::OpenBrowserUseSettings,
            ),
            (
                "桌面控制设置（Computer Use）",
                "开关桌面控制、查看辅助功能与屏幕录制权限",
                "",
                &icons::LAPTOP,
                PaletteAction::OpenComputerUseSettings,
            ),
            (
                "管理 Skills 技能",
                "查看、编辑或导入项目与全局 Skills（输入 $ 调用）",
                "",
                &icons::SPARK,
                PaletteAction::OpenSkills,
            ),
            (
                "管理远程主机与配对",
                "查看在线 / 离线主机或生成手机端配对码",
                "",
                &icons::HOST_NODE,
                PaletteAction::OpenHosts,
            ),
        ];
        for (title, sub, sc, glyph, action) in commands {
            if q.is_empty() || title.to_lowercase().contains(&q) || sub.to_lowercase().contains(&q)
            {
                out.push(PaletteEntry {
                    category: PaletteFilter::Commands,
                    title: title.into(),
                    subtitle: Some(sub.into()),
                    host_dot: None,
                    shortcut: (!sc.is_empty()).then_some(sc),
                    glyph,
                    action,
                });
            }
        }
    }

    out
}

pub fn execute_action(state: &mut DesktopState, action: PaletteAction, tx: &mut Tx) {
    state.close_command_palette();
    match action {
        PaletteAction::OpenThread(id) => state.open_thread_tx(&id, tx),
        PaletteAction::SelectProject(id) => {
            state.open_new_thread_for_project(&id, tx);
        }
        PaletteAction::AddProject => state.pick_and_add_project(),
        PaletteAction::NewThread => state.open_new_thread(tx),
        PaletteAction::ToggleTheme => {
            let next = match state.theme_mode {
                ThemeMode::Dark => ThemeMode::Light,
                _ => ThemeMode::Dark,
            };
            state.set_theme_mode(next, tx);
        }
        PaletteAction::OpenDiff => {
            state.open_diff_for_turn_or_session(None);
        }
        PaletteAction::ToggleTerminal => {
            state.toggle_terminal_drawer();
        }
        PaletteAction::OpenBrowser => {
            state.open_workbench_browser(None);
        }
        PaletteAction::OpenComputerUse => {
            state.open_workbench_computer_use();
        }
        PaletteAction::CompactThread => {
            state.compact_active_thread(None);
        }
        PaletteAction::OpenUsage => state.open_usage_page(),
        PaletteAction::OpenSettings => state.open_settings(SettingsSection::Agents),
        PaletteAction::OpenBrowserUseSettings => {
            state.open_settings(SettingsSection::BrowserUse);
        }
        PaletteAction::OpenComputerUseSettings => {
            state.open_settings(SettingsSection::ComputerUse);
        }
        PaletteAction::OpenMcp => state.open_settings(SettingsSection::Mcp),
        PaletteAction::OpenSkills => state.open_settings(SettingsSection::Skills),
        PaletteAction::OpenHosts => state.open_settings(SettingsSection::RemoteHosts),
    }
}

pub fn handle_palette_key(state: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let entries = filtered_entries(state);
    match ev.key {
        Key::Escape => {
            state.close_command_palette();
            true
        }
        Key::Tab => {
            state.palette.filter = state.palette.filter.next();
            state.palette.selected = 0;
            true
        }
        Key::Down => {
            if !entries.is_empty() {
                state.palette.selected = (state.palette.selected + 1) % entries.len();
            }
            true
        }
        Key::Up => {
            if !entries.is_empty() {
                state.palette.selected = if state.palette.selected == 0 {
                    entries.len() - 1
                } else {
                    state.palette.selected - 1
                };
            }
            true
        }
        Key::Enter => {
            if let Some(entry) = entries.get(state.palette.selected) {
                execute_action(state, entry.action.clone(), tx);
            } else {
                state.close_command_palette();
            }
            true
        }
        _ => false,
    }
}

pub fn mount_command_palette(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.palette.open {
        return;
    }

    let entries = filtered_entries(state);
    let selected_idx = state.palette.selected.min(entries.len().saturating_sub(1));

    let backdrop = el()
        .key("command-palette-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(if t.dark {
            Color::BLACK.alpha(0.45)
        } else {
            Color::BLACK.alpha(0.18)
        })
        .a11y_hidden();

    let search_input = TextInput::new(&state.palette.query)
        .plain()
        .label("搜索会话、项目或命令")
        .placeholder("搜索会话、项目或命令…")
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.palette.query)
        .on_key(|s: &mut DesktopState, ev, tx| handle_palette_key(s, ev, tx))
        .on_change(|s: &mut DesktopState, _tx| {
            s.palette.selected = 0;
        })
        .build(&t.kit)
        .key("palette_search_input");

    let search_row = row()
        .key("palette-search-row")
        .w_full()
        .h(48.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .child(icon(&icons::SEARCH, 16.0).color(t.text_muted))
        .child(el().grow(1.0).shrink().min_w(0.0).child(search_input))
        .child(
            el().key("palette-esc-btn")
                .role("button")
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .border(0.5, t.hairline)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.close_command_palette())
                .child(text("Esc").font(t.ty_small).color(t.text_muted)),
        );

    let mut filter_strip = row()
        .key("palette-filter-strip")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(4.0)
        .center_y();

    for f in PaletteFilter::ALL {
        let active = state.palette.filter == *f;
        let mut pill = el()
            .key(format!("palette-filter-{f:?}"))
            .role("tab")
            .h(22.0)
            .px(9.0)
            .radius(6.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.palette.filter = *f;
                s.palette.selected = 0;
            })
            .child(text(f.label()).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_secondary
            }))
            .transition(rune::Transition::none())
            .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
            .press_motion(rune::Anim::INSTANT, rune::Anim::INSTANT);
        if !active {
            pill = pill.hover(t.hover);
        }
        filter_strip = filter_strip.child(pill);
    }

    let mut list = col()
        .key("palette-results-list")
        .w_full()
        .max_h(360.0)
        .padding(8.0)
        .gap(2.0)
        .clip_soft(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if entries.is_empty() {
        list = list.child(
            el().w_full().py(28.0).center().child(
                text("没有匹配的会话、项目或命令")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        let mut last_cat: Option<PaletteFilter> = None;
        for (idx, entry) in entries.into_iter().enumerate() {
            if last_cat != Some(entry.category) {
                last_cat = Some(entry.category);
                list = list.child(
                    el().px(10.0)
                        .pt(if idx == 0 { 2.0 } else { 8.0 })
                        .pb(3.0)
                        .child(
                            text(entry.category.label())
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                );
            }

            let active = idx == selected_idx;
            let action = entry.action.clone();
            let mut item_row = row()
                .key(format!("palette-item-{idx}"))
                .role("option")
                .w_full()
                .h(36.0)
                .px(10.0)
                .gap(9.0)
                .center_y()
                .radius(8.0)
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    execute_action(s, action.clone(), tx);
                })
                .child(icon(entry.glyph, 14.0).color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }))
                .child(text(entry.title).font(t.ty_ui).color(t.text_primary));
            if !active {
                item_row = item_row.hover(t.hover);
            }

            if let Some((dot, host_name)) = entry.host_dot {
                item_row = item_row
                    .child(el().size(6.0, 6.0).radius(3.0).fill(dot.color(t.dark)))
                    .child(text(host_name).font(t.ty_small).color(t.text_muted));
            }

            if let Some(sub) = entry.subtitle {
                item_row = item_row.child(
                    text(sub)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                );
            } else {
                item_row = item_row.child(el().grow(1.0));
            }

            if let Some(sc) = entry.shortcut {
                item_row = item_row.child(text(sc).font(t.ty_small).color(t.text_muted));
            }

            list = list.child(item_row);
        }
    }

    let footer = row()
        .key("palette-footer")
        .w_full()
        .h(32.0)
        .px(14.0)
        .center_y()
        .child(
            text("↑↓ 选择 · ↵ 打开 · Tab 切换分类 · Esc 关闭")
                .font(t.ty_small)
                .color(t.text_muted),
        );

    let card = col()
        .key("command-palette-card")
        .role("dialog")
        .w(600.0)
        .max_w(600.0)
        .shrink()
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .clip_rounded(14.0)
        .modal(true, |s: &mut DesktopState| s.close_command_palette())
        .child(search_row)
        .child(hairline(t.hairline).w_full())
        .child(filter_strip)
        .child(hairline(t.hairline).w_full())
        .child(list)
        .child(hairline(t.hairline).w_full())
        .child(footer);

    let centered = col()
        .key("command-palette-container")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(84.0)
        .px(24.0)
        .items_center()
        .child(card);

    layer.push(backdrop);
    layer.push(centered);
}
