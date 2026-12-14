//! `⌘K` / `Ctrl+K` global command palette floating overlay.
//!
//! Matches RFC 04 §3.6 & 07-command-palette:
//! - Centered top-biased 600px floating card (`r=14`, `0.5px` hairline, soft ambient + key shadow).
//! - 48px search field + 34px filter strip (`全部` / `会话` / `项目` / `命令`) + grouped flat rows
//!   (neutral translucent gray selection, de-boxed remote host dot) + 32px keyboard hint footer.

use rune::{
    Color, El, GrowthSpec, Icon, Key, KeyEvent, ScrollSpec, Tx, col, el, hairline, icon, row, text,
};
use rune_kit::TextInput;

use crate::state::{DesktopState, HomeView, PaletteFilter, PrimaryNav, SettingsSection};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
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
    CompactThread,
    OpenUsage,
    OpenSettings,
    OpenBrowserUseSettings,
    OpenComputerUseSettings,
    OpenMcp,
    OpenSkills,
    OpenHosts,
    OpenKnowledgeBase,
    KbQuickCapture,
    KbTasks,
    KbDailyNote,
    KbNewNote,
    KbQuickSwitcher,
    KbImportExternal,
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
                Some(h) if !h.is_local => h.channel_label.clone(),
                Some(h) => format!("{} · {}", h.name, h.channel_label),
                None => proj.root_path.clone().unwrap_or_default(),
            };
            if q.is_empty()
                || proj.name.to_lowercase().contains(&q)
                || desc.to_lowercase().contains(&q)
                || host.is_some_and(|h| h.name.to_lowercase().contains(&q))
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
                "选择项目，开始新的对话",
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
                "从本机选择目录",
                "",
                &icons::FOLDER_PLUS,
                PaletteAction::AddProject,
            ),
            (
                "切换浅色 / 深色模式",
                "切换应用外观",
                "",
                &icons::PALETTE,
                PaletteAction::ToggleTheme,
            ),
            (
                "打开改动（Diff）标签页",
                "在右侧工作台查看当前工作区的统一 / 分栏差异",
                "",
                &icons::DIFF_PM,
                PaletteAction::OpenDiff,
            ),
            (
                "切换终端",
                "显示或收起当前工作区的终端",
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
                "在工作台中浏览网页",
                "",
                &icons::GLOBE,
                PaletteAction::OpenBrowser,
            ),
            (
                "压缩当前会话上下文",
                "总结当前对话，保留历史消息（/compact）",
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
                "开关浏览器控制、默认浏览器、HTML 打开方式、安全与浏览器数据",
                "",
                &icons::GLOBE,
                PaletteAction::OpenBrowserUseSettings,
            ),
            (
                "电脑控制设置（Computer Use）",
                "开关电脑控制、输入框快捷按钮与系统权限",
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
            if !action.available(state) {
                continue;
            }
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

        if state.kb_feature_enabled() {
            let kb_commands = [
                (
                    "打开知识库",
                    "切换到一级「知识库」工作区浏览笔记、双链与大纲",
                    "",
                    &crate::ui::kb::ICON_BOOK_OPEN,
                    PaletteAction::OpenKnowledgeBase,
                ),
                (
                    "快速记录",
                    "保存到知识库收件箱，继续当前工作",
                    if cfg!(target_os = "macos") {
                        "⇧⌘N"
                    } else {
                        "Ctrl Shift N"
                    },
                    &icons::PENCIL,
                    PaletteAction::KbQuickCapture,
                ),
                (
                    "查看待办事项",
                    "查看和勾选知识库里的 Markdown 待办",
                    "",
                    &icons::LIST_CHECKS,
                    PaletteAction::KbTasks,
                ),
                (
                    "今日日记（知识库）",
                    "一键打开或创建当前知识库的今日日记笔记",
                    "",
                    &icons::CALENDAR,
                    PaletteAction::KbDailyNote,
                ),
                (
                    "新建知识库笔记",
                    "在当前知识库中创建新的结构化 Markdown 笔记",
                    "",
                    &icons::PLUS,
                    PaletteAction::KbNewNote,
                ),
                (
                    "搜索知识库笔记",
                    "打开 ⌘O 快速切换器按标题、正文或标签全文检索笔记",
                    if cfg!(target_os = "macos") {
                        "⌘O"
                    } else {
                        "Ctrl O"
                    },
                    &icons::SEARCH,
                    PaletteAction::KbQuickSwitcher,
                ),
                (
                    "导入外部知识库（Obsidian / Markdown）",
                    "单向只读复制外部 Obsidian 笔记库或 Markdown 文件夹，源目录不被修改",
                    "",
                    &crate::ui::kb::ICON_IMPORT,
                    PaletteAction::KbImportExternal,
                ),
            ];
            for (title, sub, sc, glyph, action) in kb_commands {
                if q.is_empty()
                    || title.to_lowercase().contains(&q)
                    || sub.to_lowercase().contains(&q)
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
    }

    out
}

impl PaletteAction {
    fn available(&self, state: &DesktopState) -> bool {
        match self {
            Self::CompactThread => match state.nav {
                PrimaryNav::Home => matches!(state.home_view, HomeView::Thread(_)),
                PrimaryNav::Bots => {
                    !state.bots.create_draft.open
                        && state.bots.selected_channel.is_none()
                        && state.active_bot_thread_id().is_some()
                        && !state.is_active_bot_thread_archived()
                }
                PrimaryNav::Usage | PrimaryNav::Settings | PrimaryNav::KnowledgeBase => false,
            },
            Self::ToggleTerminal => state.nav == PrimaryNav::Home,
            Self::OpenDiff if state.nav == PrimaryNav::Bots => {
                !state.bots.create_draft.open
                    && state.bots.selected_channel.is_none()
                    && state.active_bot_worktree_task().is_some()
            }
            Self::OpenBrowser if state.nav == PrimaryNav::Bots => {
                !state.bots.create_draft.open
                    && state.bots.selected_channel.is_none()
                    && state.active_bot_thread_id().is_some()
            }
            _ => true,
        }
    }
}

pub fn execute_action(state: &mut DesktopState, action: PaletteAction, tx: &mut Tx) {
    if !action.available(state) {
        return;
    }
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
        PaletteAction::CompactThread if state.nav == PrimaryNav::Bots => {
            state.compact_active_bot_thread()
        }
        PaletteAction::CompactThread => state.compact_active_thread(None),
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
        PaletteAction::OpenKnowledgeBase => state.open_kb_workspace(),
        PaletteAction::KbQuickCapture => state.kb_open_capture(false, tx),
        PaletteAction::KbTasks => {
            state.open_kb_workspace();
            state.kb_open_tasks(state.kb.active_pane);
        }
        PaletteAction::KbDailyNote => {
            state.open_kb_workspace();
            let pane = state.kb.active_pane;
            state.kb_open_daily_note(pane);
        }
        PaletteAction::KbNewNote => {
            state.open_kb_workspace();
            state.kb_create_blank_note(String::new());
        }
        PaletteAction::KbQuickSwitcher => {
            state.kb_open_quick_switcher(tx);
        }
        PaletteAction::KbImportExternal => {
            state.open_kb_workspace();
            state.kb_open_import_modal();
        }
    }
}

fn reset_selection(state: &mut DesktopState, tx: &mut Tx) {
    state.palette.selected = 0;
    tx.scroll_to_instant("palette-results-list", 0.0, 0.0);
}

pub fn handle_palette_key(state: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape => state.close_command_palette(),
        Key::Tab => {
            state.palette.filter = state.palette.filter.next();
            reset_selection(state, tx);
        }
        Key::Down | Key::Up | Key::Enter => {
            let entries = filtered_entries(state);
            if entries.is_empty() {
                return true;
            }
            // A background update may have removed the last result. Use
            // the same clamped index that was highlighted in the view.
            let index = state.palette.selected.min(entries.len() - 1);
            if ev.key == Key::Enter {
                execute_action(state, entries[index].action.clone(), tx);
                return true;
            }
            let next = if ev.key == Key::Down {
                (index + 1) % entries.len()
            } else {
                index.checked_sub(1).unwrap_or(entries.len() - 1)
            };
            state.palette.selected = next;
            tx.scroll_into_view_in("palette-results-list", format!("palette-row-{next}"));
        }
        _ => return false,
    }
    true
}

fn result_row(entries: &[PaletteEntry], idx: usize, selected: usize, t: &PigcodeTheme) -> El {
    let entry = &entries[idx];
    let active = idx == selected;
    let action = entry.action.clone();
    let mut item = row()
        .key(format!("palette-item-{idx}"))
        .role("option")
        .checked(active)
        .cursor(t.interactive_cursor())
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
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| execute_action(s, action.clone(), tx))
        .child(icon(entry.glyph, 14.0).color(if active {
            t.text_primary
        } else {
            t.text_secondary
        }))
        .child(
            text(entry.title.clone())
                .key(format!("palette-title-{idx}"))
                .font(t.ty_ui)
                .color(t.text_primary)
                .max_w(if entry.host_dot.is_some() {
                    240.0
                } else {
                    315.0
                })
                .truncate()
                .help(entry.title.clone()),
        );
    if !active {
        item = item.hover(t.hover);
    }
    if let Some((dot, host)) = &entry.host_dot {
        item = item
            .child(el().size(6.0, 6.0).radius(3.0).fill(dot.color(t.dark)))
            .child(
                text(host.clone())
                    .key(format!("palette-host-{idx}"))
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .max_w(120.0)
                    .truncate()
                    .help(host.clone()),
            );
    }
    item = item.child(
        text(entry.subtitle.clone().unwrap_or_default())
            .font(t.ty_caption)
            .color(t.text_muted)
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
    );
    if let Some(sc) = entry.shortcut {
        item = item.child(
            text(sc)
                .font(t.ty_small)
                .color(t.text_secondary)
                .single_line(),
        );
    }

    let mut group = col().key(format!("palette-row-{idx}")).w_full().pb(2.0);
    if idx == 0 || entry.category != entries[idx - 1].category {
        group = group.child(
            el().px(10.0)
                .pt(if idx == 0 { 1.0 } else { 8.0 })
                .pb(3.0)
                .child(
                    text(entry.category.label())
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
        );
    }
    group.child(instant_interactive(item))
}

fn result_list(entries: Vec<PaletteEntry>, selected: usize, t: &PigcodeTheme) -> El {
    let mut list = col()
        .key("palette-results-list")
        .role("listbox")
        .label("搜索结果")
        .w_full()
        .max_h(360.0)
        .padding(8.0)
        .clip_soft(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(8.0);
    if entries.is_empty() {
        return list.child(
            col()
                .key("palette-empty")
                .w_full()
                .py(36.0)
                .gap(8.0)
                .items_center()
                .child(
                    text("没有匹配的结果")
                        .font(t.ty_ui_medium)
                        .color(t.text_secondary),
                )
                .child(
                    text("试试其他关键词，或切换搜索分类")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    }
    // Keep the full search surface navigable while constructing only visible
    // Rune rows for long histories. Callbacks capture stable actions, not indices.
    if entries.len() > 32 {
        let theme = t.clone();
        return list.h(360.0).child(
            col()
                .key("palette-virtual-rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    entries.len(),
                    38.0,
                    |_: &DesktopState, idx| format!("palette-row-{idx}").into(),
                    move |_: &DesktopState, idx| result_row(&entries, idx, selected, &theme),
                ),
        );
    }
    for idx in 0..entries.len() {
        list = list.child(result_row(&entries, idx, selected, t));
    }
    list
}

fn key_hint(key: &'static str, label: &'static str, t: &PigcodeTheme) -> El {
    row()
        .center_y()
        .gap(5.0)
        .child(
            el().min_w(18.0)
                .h(18.0)
                .px(4.0)
                .radius(4.0)
                .center()
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(text(key).font(t.ty_small).color(t.text_secondary)),
        )
        .child(text(label).font(t.ty_small).color(t.text_secondary))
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
        .on_change(reset_selection)
        .text_style(t.ty_ui)
        .active_descendant((!entries.is_empty()).then(|| format!("palette-item-{selected_idx}")))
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
        .child(instant_interactive(
            el().key("palette-esc-btn")
                .label("关闭搜索")
                .cursor(t.interactive_cursor())
                .role("button")
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .border(0.5, t.hairline)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.close_command_palette())
                .child(text("Esc").font(t.ty_small).color(t.text_secondary)),
        ));

    let mut filter_strip = row()
        .key("palette-filter-strip")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(4.0)
        .center_y();

    for f in PaletteFilter::ALL {
        let active = state.palette.filter == *f;
        let mut pill = el()
            .key(format!("palette-filter-{f:?}"))
            .role("tab")
            .label(f.label())
            .checked(active)
            .cursor(t.interactive_cursor())
            .h(26.0)
            .px(9.0)
            .radius(6.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                s.palette.filter = *f;
                reset_selection(s, tx);
                tx.focus_when_shown("palette_search_input", false);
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

    let list = result_list(entries, selected_idx, t);
    let footer = row()
        .key("palette-footer")
        .w_full()
        .h(38.0)
        .px(16.0)
        .gap(16.0)
        .center_y()
        .child(key_hint("↑↓", "选择", t))
        .child(key_hint("↵", "打开", t))
        .child(key_hint("Tab", "切换分类", t))
        .child(el().grow(1.0))
        .child(key_hint("Esc", "关闭", t));

    let card = col()
        .key("command-palette-card")
        .role("dialog")
        .w(600.0)
        .max_w(600.0)
        .shrink()
        .radius(14.0)
        .fill(t.elevated_bg.alpha(1.0))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::{BridgeCommand, HostBridge};
    use rune::{Env, Mods, Runtime};

    fn press(rt: &mut Runtime<DesktopState>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        for _ in 0..4 {
            rt.frame(0.1);
        }
        rt.settle_all();
        rt.frame(0.);
    }

    fn visible(rt: &Runtime<DesktopState>, key: &str) {
        let (list, _) = rt.presented("palette-results-list").unwrap();
        let (item, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} was not realized"));
        assert!(
            item[1] + 0.5 >= list[1] && item[1] + item[3] <= list[1] + list[3] + 0.5,
            "{key} {item:?} outside list {list:?}"
        );
        assert!(item[0] >= list[0] && item[0] + item[2] <= list[0] + list[2]);
    }

    #[test]
    fn arrow_navigation_reveals_wraparound_and_filter_reset_in_long_histories() {
        let mut s = DesktopState::default();
        let thread = s.threads[0].clone();
        s.threads = (0..500)
            .map(|i| {
                let mut entry = thread.clone();
                entry.id = format!("history-{i}");
                entry.title = format!("thread-{i:03}");
                entry
            })
            .collect();
        s.sidebar_open = false;
        let mut rt = Runtime::new(s, crate::view, (960., 620.), Env::default());
        rt.update(|s, tx| s.open_command_palette(tx));
        rt.frame(0.);
        let last = filtered_entries(&rt.state).len() - 1;
        assert!(rt.find("palette-virtual-rows").is_some());
        assert!(rt.find("palette-row-200").is_none());
        press(&mut rt, Key::Up);
        assert_eq!(rt.state.palette.selected, last);
        visible(&rt, &format!("palette-item-{last}"));
        press(&mut rt, Key::Down);
        assert_eq!(rt.state.palette.selected, 0);
        visible(&rt, "palette-item-0");
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Text("thread-003".into()));
        assert_eq!(filtered_entries(&rt.state).len(), 1);
        assert_eq!(rt.state.palette.selected, 0);
        visible(&rt, "palette-item-0");
        press(&mut rt, Key::Text("missing".into()));
        press(&mut rt, Key::Enter);
        assert!(rt.state.palette.open);
        assert!(rt.find("palette-empty").is_some());
    }

    #[test]
    fn long_host_and_title_stay_inside_the_card_and_tab_resets_selection() {
        let mut state = DesktopState::default();
        state.appearance.ui_font_size = 18;
        let host = state.hosts.iter_mut().find(|h| !h.is_local).unwrap();
        host.name = "远程主机名".repeat(40);
        state.threads[0].host_id = host.id.clone();
        state.threads[0].title = "会话标题".repeat(80);
        let mut rt = Runtime::new(state, crate::view, (960., 620.), Env::new(true, 2.));
        rt.update(|s, tx| s.open_command_palette(tx));
        rt.frame(0.);
        visible(&rt, "palette-host-0");
        visible(&rt, "palette-title-0");
        press(&mut rt, Key::Up);
        let last = filtered_entries(&rt.state).len() - 1;
        visible(&rt, &format!("palette-item-{last}"));
        press(&mut rt, Key::Tab);
        assert_eq!(rt.state.palette.filter, PaletteFilter::Threads);
        visible(&rt, "palette-item-0");
    }

    #[test]
    fn compact_is_scoped_to_the_visible_thread() {
        let mut state = DesktopState::default();
        crate::scene_bots_collapsed_light(&mut state);
        let (host, thread) = state.active_bot_thread_id().unwrap();
        let (bridge, mut rx) = HostBridge::mock_channel();
        state.host_bridge = Some(bridge);
        let mut rt = Runtime::new(state, crate::view, (960., 620.), Env::default());
        rt.update(|s, tx| {
            s.home_view = HomeView::Thread("hidden".into());
            assert!(PaletteAction::CompactThread.available(s));
            execute_action(s, PaletteAction::CompactThread, tx);
            s.bots.create_draft.open = true;
            assert!(!PaletteAction::CompactThread.available(s));
            s.nav = PrimaryNav::Settings;
            assert!(!PaletteAction::CompactThread.available(s));
            execute_action(s, PaletteAction::CompactThread, tx);
        });
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::ThreadCompact{host_id,thread_id,..}) if host_id == host && thread_id == thread)
        );
        assert!(rx.try_recv().is_err());
    }
}
