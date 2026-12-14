//! Library navigation and a windowed file tree. Tool sections share the
//! tree scroll viewport, with primary navigation kept in reach above it.

use std::borrow::Cow;
use std::collections::BTreeMap;

use pigcode_protocol::kb::{KbAgentPolicy, KbId, KbTreeNode, KbTreeNodeKind};
use rune::{
    Color, El, Key, ScrollSpec, Tx, col, edit_access, el, hairline, icon, row, text, text_input,
};
use rune_kit::{Menu, MenuItem, Placement, popover, scrim};

use super::chrome::{BAR_HEIGHT, control, toolbar_button};
use crate::host_bridge::format_relative_timestamp;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::state::{
    KbDataCache, KbTabKind, KbTreeContextMenu, agent_policy_label, filename_stem_from_rel_path,
};
use crate::ui::kb::{ICON_GRAPH, ICON_MORE_HORIZONTAL, ICON_TABLE, ICON_TAG, ICON_TRASH};
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{HostDotColor, PigcodeTheme};

pub fn build_kb_left_pane(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let header = build_left_header_row(state, t, layer);
    let body = build_unified_sidebar_list(state, t);
    mount_kb_tree_context_menu(state, t, layer);

    col()
        .key("kb-left-pane")
        .role("navigation")
        .label("知识库导航栏")
        .min_w(0.0)
        .h_full()
        .fill(t.content_bg)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .children(state.kb.active_kb().map(|kb| shortcuts(state, &kb.id, t)))
        .children(
            (state.kb.active_kb().is_none() && !state.kb.local.drafts().is_empty())
                .then(|| super::capture::draft_button(state, t)),
        )
        .child(body)
}

fn shortcuts(state: &DesktopState, kb_id: &KbId, t: &PigcodeTheme) -> El {
    let active = state.kb.focused_tab();
    let count = state
        .kb
        .caches
        .get(kb_id)
        .and_then(|c| c.task_overview.as_ref())
        .map(|p| p.remaining);
    let mut links = col().key("kb-library-tools").w_full().px(6.).pt(6.).gap(1.);
    for (task, key, label, glyph, selected) in [
        (
            false,
            "kb-nav-overview",
            "知识库首页",
            &icons::HOME,
            active.is_none(),
        ),
        (
            true,
            "kb-nav-tasks",
            "待办事项",
            &super::tasks::ICON_TASK,
            active.is_some_and(|tab| &tab.kb_id == kb_id && tab.kind == KbTabKind::Tasks),
        ),
    ] {
        let selected = selected && !state.kb.settings_open;
        links = links.child(super::chrome::control(
            row()
                .key(key)
                .role("button")
                .label(label)
                .checked(selected)
                .w_full()
                .h(31.)
                .px(9.)
                .gap(8.)
                .center_y()
                .child(icon(glyph, 14.).color(t.text_secondary).a11y_hidden())
                .child(
                    text(label)
                        .font(t.ty_ui)
                        .color(if selected {
                            t.text_primary
                        } else {
                            t.text_body
                        })
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
                .children(count.filter(|n| task && *n > 0).map(|n| {
                    text(n.to_string())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                }))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    let pane = s.kb_click_pane(s.kb.active_pane, tx);
                    if task {
                        s.kb_open_tasks(pane);
                    } else {
                        s.kb.settings_open = false;
                        s.kb_focus_pane(pane);
                        if s.kb.panes[pane].active_tab_id.is_some() {
                            s.kb.remember_position(pane);
                            s.kb.panes[pane].active_tab_id = None;
                            s.kb_refresh_inspector_for_focused();
                        }
                        s.kb.tab_picker = None;
                    }
                    tx.focus("kb-workspace-root", false);
                    tx.instant();
                }),
            selected,
            t,
        ));
    }
    links = links
        .children(super::deadline::reminder(state, t))
        .child(super::chrome::control(
            row()
                .key("kb-nav-capture")
                .role("button")
                .label("快速记录")
                .help(if state.kb_active_capture_draft().is_some() {
                    "继续当前知识库的草稿"
                } else {
                    "快速记录笔记或待办"
                })
                .w_full()
                .h(31.)
                .px(9.)
                .gap(8.)
                .center_y()
                .child(
                    icon(&icons::PENCIL, 14.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("快速记录")
                        .font(t.ty_ui)
                        .color(t.text_body)
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    text(if state.kb_active_capture_draft().is_some() {
                        "继续"
                    } else if cfg!(target_os = "macos") {
                        "⇧⌘N"
                    } else {
                        "Ctrl ⇧ N"
                    })
                    .key(if state.kb_active_capture_draft().is_some() {
                        "kb-nav-draft"
                    } else {
                        "kb-nav-capture-shortcut"
                    })
                    .font(t.ty_small)
                    .color(t.text_muted),
                )
                .on_press_tx(|s: &mut DesktopState, tx| s.kb_open_capture(false, tx)),
            false,
            t,
        ));
    if !state.kb.local.drafts().is_empty() {
        links = links.child(super::capture::draft_button(state, t));
    }
    links.child(
        el().px(6.)
            .pt(7.)
            .pb(2.)
            .child(hairline(t.hairline).w_full().a11y_hidden()),
    )
}

fn build_left_header_row(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();
    let active_kb = state.kb.active_kb();
    let open = state.kb.kb_switcher_open;
    let more_open = state.kb.left_more_menu_open;
    let title = active_kb.map_or_else(|| "选择知识库".to_owned(), |kb| kb.name.clone());

    let host = active_kb.and_then(|kb| state.host_meta(&kb.host_id.0));
    let host_label = active_kb.map_or_else(
        || "切换或管理知识库".to_owned(),
        |kb| {
            let name = host.map_or_else(|| "本机".to_owned(), |h| h.name.clone());
            format!(
                "{} · {} · Agent {}",
                kb.name,
                name,
                agent_policy_label(kb.default_agent_policy)
            )
        },
    );
    let trigger = control(
        row()
            .key("kb-switcher-trigger")
            .role("button")
            .label(format!("切换知识库：{title}"))
            .help(host_label)
            .cursor(cursor)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(26.0)
            .px(6.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .on_press(|s: &mut DesktopState| {
                s.kb.left_more_menu_open = false;
                s.kb.kb_switcher_open = !s.kb.kb_switcher_open;
            })
            .children(host.map(|h| {
                el().size(7., 7.)
                    .radius(3.5)
                    .fill(h.dot.color(t.dark))
                    .a11y_hidden()
            }))
            .child(
                text(title)
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 12.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
        open,
        t,
    );

    let search_btn = toolbar_button(
        "kb-search-notes",
        "搜索知识库笔记",
        &icons::SEARCH,
        false,
        t,
    )
    .help(if cfg!(target_os = "macos") {
        "搜索笔记 (⌘O)"
    } else {
        "搜索笔记 (Ctrl+O)"
    })
    .on_press_tx(|s: &mut DesktopState, tx| {
        s.kb.left_more_menu_open = false;
        s.kb.kb_switcher_open = false;
        s.kb.tree_context_menu = None;
        s.kb_open_quick_switcher(tx);
    });
    let new_note_btn = toolbar_button("kb-action-new-note", "新建笔记", &icons::PLUS, false, t)
        .help(if cfg!(target_os = "macos") {
            "新建空白笔记 (⌘N)"
        } else {
            "新建空白笔记 (Ctrl+N)"
        })
        .on_press_tx(|s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.left_more_menu_open = false;
            s.kb.tree_context_menu = None;
            s.kb_create_blank_note(String::new());
        });
    let more_btn = toolbar_button(
        "kb-left-more-btn",
        "更多知识库操作",
        &ICON_MORE_HORIZONTAL,
        more_open,
        t,
    )
    .help("新建目录、今日日记、设置与刷新")
    .on_press(|s: &mut DesktopState| {
        s.kb.kb_switcher_open = false;
        s.kb.left_more_menu_open = !s.kb.left_more_menu_open;
    });

    if more_open {
        let daily_enabled =
            active_kb.is_some_and(|kb| kb.manifest.as_ref().is_none_or(|m| m.daily_notes.enabled));
        let has_templates = active_kb
            .and_then(|kb| state.kb.caches.get(&kb.id))
            .is_some_and(|c| !c.templates.is_empty());
        let menu_col = col()
            .key("kb-left-more-popover")
            .w(204.0)
            .padding(6.0)
            .gap(2.0)
            .children(active_kb.map(|_| {
                switcher_action_row(
                    "kb-menu-new-folder",
                    "新建目录和笔记…",
                    &icons::FOLDER_PLUS,
                    t,
                    |s| {
                        s.kb.left_more_menu_open = false;
                        s.kb_open_new_folder_modal();
                    },
                )
            }))
            .children(daily_enabled.then(|| {
                switcher_action_row(
                    "kb-menu-daily-note",
                    "今日日记",
                    &icons::CALENDAR,
                    t,
                    |s| {
                        s.kb.left_more_menu_open = false;
                        let pane = s.kb.active_pane;
                        s.kb_open_daily_note(pane);
                    },
                )
            }))
            .children(has_templates.then(|| {
                switcher_action_row(
                    "kb-menu-apply-template",
                    "套用模板…",
                    &icons::FILE_TEXT,
                    t,
                    |s| {
                        s.kb.left_more_menu_open = false;
                        s.kb_open_apply_template_modal();
                    },
                )
            }))
            .child(switcher_action_row(
                "kb-menu-import",
                "导入外部知识库…",
                &crate::ui::kb::ICON_IMPORT,
                t,
                |s| {
                    s.kb.left_more_menu_open = false;
                    s.kb_open_import_modal();
                },
            ))
            .child(switcher_action_row(
                "kb-menu-refresh",
                if active_kb
                    .and_then(|k| state.kb.caches.get(&k.id))
                    .is_some_and(|c| c.reindexing)
                {
                    "正在刷新索引…"
                } else {
                    "刷新索引"
                },
                &icons::REFRESH,
                t,
                |s| {
                    s.kb.left_more_menu_open = false;
                    if s.kb.active_kb().is_some() {
                        s.kb_reindex_active(false);
                    } else {
                        s.kb_refresh_all_hosts();
                    }
                },
            ))
            .child(
                el().py(3.0)
                    .child(hairline(t.hairline).w_full().a11y_hidden()),
            )
            .child(
                switcher_action_row(
                    "kb-remember-workspace",
                    "记住工作区",
                    &icons::CLOCK,
                    t,
                    |s| s.kb_toggle_remember(),
                )
                .checked(state.kb.session.enabled())
                .help("下次打开时恢复标签页、分屏和阅读位置")
                .children(
                    state
                        .kb
                        .session
                        .enabled()
                        .then(|| icon(&icons::CHECK, 13.).color(t.text_primary).a11y_hidden()),
                ),
            )
            .child(switcher_action_row(
                "kb-left-open-settings",
                "知识库设置与管理",
                &icons::SETTINGS,
                t,
                |s| {
                    s.kb.left_more_menu_open = false;
                    s.kb.settings_open = !s.kb.settings_open;
                    if s.kb.settings_open
                        && let Some(kb) = s.kb.active_kb().cloned()
                    {
                        s.kb_load_settings_draft(&kb);
                    }
                },
            ));

        layer.push(
            scrim::<DesktopState>("kb-left-more-scrim", |s| {
                s.kb.left_more_menu_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = super::chrome::menu(menu_col, t);
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "kb-left-more-btn",
            Placement::BottomEnd,
            4.0,
        ));
    }

    if open {
        let mut menu_col = col()
            .key("kb-switcher-popover")
            .w(284.0)
            .max_h(380.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        if state.kb.kbs.is_empty() {
            menu_col = menu_col.child(
                el().w_full().py(14.0).px(10.0).child(
                    text("当前主机暂无知识库，请在下方新建或挂载本地目录")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
            );
        } else {
            // Group KBs by host for crystal-clear multi-host scanning.
            let mut last_host: Option<String> = None;
            for kb in &state.kb.kbs {
                if last_host.as_deref() != Some(kb.host_id.0.as_str()) {
                    last_host = Some(kb.host_id.0.clone());
                    let host = state.host_meta(&kb.host_id.0);
                    let hname = host.map_or_else(|| kb.host_id.0.clone(), |h| h.name.clone());
                    let hdot = host.map_or(HostDotColor::Slate, |h| h.dot);
                    menu_col = menu_col.child(
                        row()
                            .w_full()
                            .px(8.0)
                            .pt(6.0)
                            .pb(2.0)
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().size(6.0, 6.0)
                                    .radius(3.0)
                                    .fill(hdot.color(t.dark))
                                    .a11y_hidden(),
                            )
                            .child(text(hname).font(t.ty_small).color(t.text_muted).truncate()),
                    );
                }

                let selected = state.kb.active_kb_id.as_ref() == Some(&kb.id);
                let kid = kb.id.clone();
                let policy_lbl = agent_policy_label(kb.default_agent_policy);
                let policy_color = match kb.default_agent_policy {
                    KbAgentPolicy::ReadOnly => t.text_muted,
                    KbAgentPolicy::ApprovalWrite => t.text_secondary,
                    KbAgentPolicy::AutoWrite => t.text_primary,
                };
                let mut item = instant_interactive(
                    row()
                        .key(format!("kb-switch-opt-{}", kb.id.0))
                        .role("menuitem")
                        .label(format!("切换到知识库 {}", kb.name))
                        .cursor(cursor)
                        .w_full()
                        .min_h(34.0)
                        .px(8.0)
                        .py(5.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if selected {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            s.kb_switch_library(kid.clone());
                        })
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .gap(1.0)
                                .child(
                                    text(kb.name.clone())
                                        .font(t.ty_caption)
                                        .color(t.text_primary)
                                        .truncate(),
                                )
                                .child(
                                    text(format!(
                                        "{} 篇笔记 · Agent {}",
                                        kb.note_count, policy_lbl
                                    ))
                                    .font(t.ty_small)
                                    .color(policy_color)
                                    .truncate(),
                                ),
                        )
                        .children(selected.then(|| {
                            icon(&icons::CHECK, 12.0)
                                .color(t.text_primary)
                                .a11y_hidden()
                        })),
                );
                if !selected {
                    item = item.hover(t.hover).press(t.selected);
                }
                menu_col = menu_col.child(item);
            }
        }

        menu_col = menu_col
            .child(
                el().py(3.0)
                    .child(hairline(t.hairline).w_full().a11y_hidden()),
            )
            .child(switcher_action_row(
                "kb-switch-create",
                "新建知识库…",
                &icons::PLUS,
                t,
                |s| s.kb_open_create_modal(),
            ))
            .child(switcher_action_row(
                "kb-switch-register",
                "挂载已有本地目录…",
                &icons::FOLDER_PLUS,
                t,
                |s| s.kb_open_register_modal(),
            ))
            .child(switcher_action_row(
                "kb-switch-import",
                "导入外部知识库…",
                &crate::ui::kb::ICON_IMPORT,
                t,
                |s| s.kb_open_import_modal(),
            ))
            .child(switcher_action_row(
                "kb-switch-settings",
                "管理与配置全部知识库",
                &icons::SETTINGS,
                t,
                |s| {
                    s.kb.kb_switcher_open = false;
                    s.kb.settings_open = true;
                },
            ));

        layer.push(
            scrim::<DesktopState>("kb-switcher-scrim", |s| {
                s.kb.kb_switcher_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = super::chrome::menu(menu_col, t);
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "kb-switcher-trigger",
            Placement::BottomStart,
            4.0,
        ));
    }

    row()
        .key("kb-left-header")
        .w_full()
        .h(BAR_HEIGHT)
        .px(8.)
        .gap(2.0)
        .center_y()
        .child(trigger)
        .children(active_kb.map(|_| search_btn))
        .children(active_kb.map(|_| new_note_btn))
        .child(more_btn)
}

fn switcher_action_row(
    key: &'static str,
    label: &'static str,
    glyph: &'static rune::Icon,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    super::chrome::menu_item(key, label, glyph, false, t).on_press(on_press)
}

// ============================================================================
// Unified Obsidian Scroll List: Pure Flat File Tree + Quiet Collapsible Sections
// ============================================================================

fn build_unified_sidebar_list(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(kb) = state.kb.active_kb() else {
        if state.live_mode && !state.kb.registry_loaded {
            return col().w_full().grow(1.);
        }
        return empty_left_placeholder(
            "尚未创建或挂载知识库",
            "点击顶部知识库下拉菜单新建或挂载已有本地目录。",
            t,
        );
    };
    let kb_id = kb.id.clone();
    let host_id = kb.host_id.clone();
    let cache = state.kb.caches.get(&kb_id);
    let nodes = cache.map(|c| c.tree.as_slice()).unwrap_or(&[]);

    let mut list = col()
        .key("kb-tree-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(6.0)
        .pt(6.0)
        .pb(20.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if nodes.is_empty() && cache.is_some_and(|c| c.tree_error.is_some()) {
        let id = kb_id.clone();
        list = list
            .child(empty_left_placeholder(
                "无法读取目录",
                "请确认主机在线，且笔记目录仍可访问。",
                t,
            ))
            .child(crate::ui::settings::quiet_text_btn(
                "kb-tree-retry",
                "重新加载",
                t.text_primary,
                t,
                move |s| s.kb_refresh_kb_contents(&id),
            ));
    } else if state.live_mode && nodes.is_empty() && !cache.is_some_and(|c| c.tree_loaded) {
        list = list.child(text("正在读取目录…").font(t.ty_caption).color(t.text_muted));
    } else if nodes.is_empty() {
        list = list.child(
            col()
                .key("kb-tree-empty-placeholder")
                .w_full()
                .px(10.0)
                .py(20.0)
                .gap(6.0)
                .child(
                    text("当前知识库还没有笔记")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    text("点击右上角的「＋」开始写作。")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .wrap(),
                ),
        );
    } else if let Some(cache) = cache {
        list = list.child(tree_rows(state, kb, cache, t));
    }

    // Keep the tree as the sole growth stack in its viewport. All library
    // tools stay reachable even when thousands of notes are expanded.
    let limit = ((state.window_size[1] - 185.) * 0.47).clamp(114., 355.);
    let tools = col()
        .key("kb-sections-scroll")
        .w_full()
        .px(6.)
        .pt(5.)
        .pb(8.)
        .gap(1.)
        .min_h(0.)
        .max_h(limit)
        .shrink()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .children(super::saved_search::sidebar(state, t))
        .child(build_bookmarks_section(state, &host_id, &kb_id, t))
        .child(build_views_section(state, &kb_id, t))
        .child(build_analysis_row(state, &kb_id, KbTabKind::GlobalGraph, t))
        .child(build_analysis_row(state, &kb_id, KbTabKind::LinkCheck, t))
        .child(build_tags_section(state, &host_id, &kb_id, t))
        .child(build_trash_section(state, &kb_id, t));

    col()
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .child(list)
        .child(
            el().key("kb-sections-divider")
                .w_full()
                .px(12.)
                .child(hairline(t.hairline).w_full().a11y_hidden()),
        )
        .child(tools)
}

// Store only tree coordinates. Copying nodes would duplicate entire
// subtrees. Rebuild once per expansion or tree replacement, never per frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct TreeRow {
    parent: Option<usize>,
    child: usize,
    depth: usize,
}

impl KbDataCache {
    pub(super) fn invalidate_tree_rows(&mut self) {
        self.tree_rows.take();
        self.tree_version = self.tree_version.wrapping_add(1);
    }
    fn visible_tree(&self) -> &[TreeRow] {
        fn walk(
            cache: &KbDataCache,
            items: &[KbTreeNode],
            parent: Option<usize>,
            depth: usize,
            out: &mut Vec<TreeRow>,
        ) {
            for (child, node) in items.iter().enumerate() {
                let position = out.len();
                out.push(TreeRow {
                    parent,
                    child,
                    depth,
                });
                if node.kind == KbTreeNodeKind::Folder
                    && cache.expanded_folders.contains(&node.rel_path)
                {
                    walk(cache, &node.children, Some(position), depth + 1, out);
                }
            }
        }
        self.tree_rows.get_or_init(|| {
            let mut out = Vec::with_capacity(self.tree.len());
            walk(self, &self.tree, None, 0, &mut out);
            out
        })
    }
    fn node_at(&self, index: usize) -> Option<(&KbTreeNode, usize)> {
        let loc = self.visible_tree().get(index)?;
        let siblings = if let Some(parent) = loc.parent {
            &self.node_at(parent)?.0.children
        } else {
            &self.tree
        };
        Some((siblings.get(loc.child)?, loc.depth))
    }
}

fn tree_rows(
    state: &DesktopState,
    kb: &pigcode_protocol::kb::KbSummary,
    cache: &KbDataCache,
    t: &PigcodeTheme,
) -> El {
    let host = kb.host_id.clone();
    let id = kb.id.clone();
    let keys = id.clone();
    let heights = id.clone();
    let theme = t.clone();
    let active = state
        .kb
        .focused_tab()
        .filter(|tab| tab.kb_id == id && tab.host_id == host && tab.kind == KbTabKind::Note)
        .map(|t| t.rel_path.clone());
    let rename = state
        .kb
        .inline_rename
        .as_ref()
        .filter(|r| r.kb_id == id)
        .map(|r| r.from_rel_path.clone());
    let selected = rename
        .as_ref()
        .map(|p| format!("kb-tree-rename-{p}"))
        .or_else(|| active.as_ref().map(|p| format!("kb-tree-note-{p}")));
    let version = (id.0.clone(), cache.tree_version, rename.clone());
    col()
        .w_full()
        .key(format!("kb-tree-rows-{}", id.0))
        .gap(1.)
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            cache.visible_tree().len(),
            31.,
            move |s: &DesktopState, i| {
                let Some((node, _)) = s.kb.caches.get(&keys).and_then(|c| c.node_at(i)) else {
                    return Cow::Owned(format!("kb-missing-{i}"));
                };
                let kind = match node.kind {
                    KbTreeNodeKind::Folder => "dir",
                    KbTreeNodeKind::Asset => "asset",
                    KbTreeNodeKind::Note if rename.as_ref() == Some(&node.rel_path) => "rename",
                    KbTreeNodeKind::Note => "note",
                };
                Cow::Owned(format!("kb-tree-{kind}-{}", node.rel_path))
            },
            move |s: &DesktopState, i| {
                let Some((node, depth)) = s.kb.caches.get(&id).and_then(|c| c.node_at(i)) else {
                    return el();
                };
                tree_node(s, &host, &id, node, depth, active.as_deref(), &theme)
            },
        )
        .virtual_row_heights(move |s: &DesktopState, i| {
            let (node, _) = s.kb.caches.get(&heights)?.node_at(i)?;
            Some(if node.kind == KbTreeNodeKind::Asset {
                26.
            } else {
                31.
            })
        })
        .virtual_rows_version(version)
        .virtual_overscan(0.65, 0.4)
        .reveal_selected(true)
        .virtual_selected_row(selected.as_deref())
}

fn tree_node(
    state: &DesktopState,
    host_id: &pigcode_protocol::HostId,
    kb_id: &KbId,
    node: &KbTreeNode,
    depth: usize,
    active_rel: Option<&str>,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let indent = 8.0 + (depth as f32) * 14.0;

    match node.kind {
        KbTreeNodeKind::Folder => {
            let expanded = state
                .kb
                .caches
                .get(kb_id)
                .is_some_and(|c| c.expanded_folders.contains(&node.rel_path));
            let kid = kb_id.clone();
            let folder_path = node.rel_path.clone();
            let folder_ctx = node.rel_path.clone();

            instant_interactive(
                row()
                    .role("button")
                    .label(format!(
                        "{}文件夹 {}",
                        if expanded { "折叠" } else { "展开" },
                        node.name
                    ))
                    .cursor(cursor)
                    .w_full()
                    .h(31.0)
                    .pl(indent)
                    .pr(8.0)
                    .gap(5.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.tree_context_menu = None;
                        let cache = s.kb.caches.entry(kid.clone()).or_default();
                        cache.invalidate_tree_rows();
                        let set = &mut cache.expanded_folders;
                        if !set.remove(&folder_path) {
                            set.insert(folder_path.clone());
                        }
                    })
                    .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
                        s.kb.kb_switcher_open = false;
                        s.kb.left_more_menu_open = false;
                        s.kb.pane_more_menu_open = None;
                        s.kb.tree_context_menu = Some(KbTreeContextMenu::Folder {
                            rel_path: folder_ctx.clone(),
                            point,
                        });
                    })
                    .child(
                        icon(
                            if expanded {
                                &icons::CHEVRON_DOWN
                            } else {
                                &icons::CHEVRON_RIGHT
                            },
                            10.5,
                        )
                        .color(t.text_muted)
                        .a11y_hidden(),
                    )
                    .child(
                        icon(
                            if expanded {
                                &icons::FOLDER_OPEN
                            } else {
                                &icons::FOLDER
                            },
                            13.0,
                        )
                        .color(t.text_muted)
                        .a11y_hidden(),
                    )
                    .child(
                        text(node.name.clone())
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            )
        }
        KbTreeNodeKind::Note => {
            // Inline rename input row if currently renaming this note (triggered via right-click menu).
            if let Some(ren) = &state.kb.inline_rename
                && ren.kb_id == *kb_id
                && ren.from_rel_path == node.rel_path
            {
                return row()
                    .w_full()
                    .h(31.0)
                    .pl(indent)
                    .pr(6.0)
                    .gap(4.0)
                    .center_y()
                    .radius(6.0)
                    .fill(t.field_bg)
                    .border(0.5, t.control_border)
                    .child(
                        text_input(&ren.edit, t.ty_caption)
                            .key("kb-inline-rename-input")
                            .label("重命名或移动笔记")
                            .help("输入相对路径可移动笔记，例如 归档/笔记.md。回车确认，Esc 取消。")
                            .single_line()
                            .w_full()
                            .color(t.text_primary)
                            .caret(t.text_primary, t.selection_bg)
                            .on_edit(edit_access(|s: &mut DesktopState| {
                                if let Some(r) = s.kb.inline_rename.as_mut() {
                                    &mut r.edit
                                } else {
                                    &mut s.kb.fallback_edit
                                }
                            }))
                            .on_input_key(|s: &mut DesktopState, ev, _tx: &mut Tx| match ev.key {
                                Key::Enter => {
                                    s.kb_commit_rename();
                                    true
                                }
                                Key::Escape => {
                                    s.kb.inline_rename = None;
                                    true
                                }
                                _ => false,
                            }),
                    )
                    .child(instant_interactive(
                        el().key("kb-inline-rename-ok")
                            .role("button")
                            .label("确认重命名")
                            .size(20.0, 20.0)
                            .radius(4.0)
                            .center()
                            .cursor(cursor)
                            .hover(t.hover)
                            .on_press(|s: &mut DesktopState| s.kb_commit_rename())
                            .child(
                                icon(&icons::CHECK, 12.0)
                                    .color(t.text_primary)
                                    .a11y_hidden(),
                            ),
                    ));
            }

            let selected = active_rel == Some(node.rel_path.as_str());
            let display_title = filename_stem_from_rel_path(&node.rel_path);

            let hid_open = host_id.clone();
            let kid_open = kb_id.clone();
            let path_open = node.rel_path.clone();

            let kid_ctx = kb_id.clone();
            let path_ctx = node.rel_path.clone();
            let title_ctx = display_title.clone();

            // Pure single-line Obsidian tree row — ZERO permanent per-row buttons!
            let item = instant_interactive(
                row()
                    .role("button")
                    .label(format!("打开笔记 {display_title}"))
                    .checked(selected)
                    .description(node.rel_path.clone())
                    .cursor(cursor)
                    .w_full()
                    .h(31.0)
                    .pl(indent + 6.0)
                    .pr(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if selected {
                        t.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        tx.instant();
                        s.kb.tree_context_menu = None;
                        let pane = s.kb_click_pane(s.kb.active_pane, tx);
                        s.kb_open_note(
                            hid_open.clone(),
                            kid_open.clone(),
                            path_open.clone(),
                            pane,
                            false,
                            None,
                        );
                    })
                    .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
                        s.kb.kb_switcher_open = false;
                        s.kb.left_more_menu_open = false;
                        s.kb.pane_more_menu_open = None;
                        s.kb.tree_context_menu = Some(KbTreeContextMenu::Note {
                            kb_id: kid_ctx.clone(),
                            rel_path: path_ctx.clone(),
                            title: title_ctx.clone(),
                            point,
                        });
                    })
                    .child(
                        icon(&icons::FILE_TEXT, 13.0)
                            .color(if selected {
                                t.text_primary
                            } else {
                                t.text_muted
                            })
                            .a11y_hidden(),
                    )
                    .child(
                        text(display_title)
                            .help_when_truncated(node.rel_path.clone())
                            .font(t.ty_ui)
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
                item
            } else {
                item.hover(t.hover).press(t.selected)
            }
        }
        KbTreeNodeKind::Asset => row()
            .w_full()
            .h(26.0)
            .pl(indent + 6.0)
            .pr(6.0)
            .gap(6.0)
            .center_y()
            .child(
                icon(&icons::FILE_IMAGE, 12.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .child(
                text(node.name.clone())
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            ),
    }
}

// ============================================================================
// Right-Click Tree Context Menu (`on_secondary_press`)
// ============================================================================

fn mount_kb_tree_context_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(ctx) = &state.kb.tree_context_menu else {
        return;
    };
    match ctx {
        KbTreeContextMenu::Folder { rel_path, point } => {
            let folder_note = rel_path.clone();
            let folder_sub = rel_path.clone();
            let _ = Menu::new("kb-tree-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(172.0)
                .item(MenuItem::new("在此新建笔记").icon(&icons::PLUS).on_select(
                    move |s: &mut DesktopState| {
                        s.kb.tree_context_menu = None;
                        s.kb_create_blank_note(folder_note.clone());
                    },
                ))
                .item(
                    MenuItem::new("新建子目录和笔记…")
                        .icon(&icons::FOLDER_PLUS)
                        .on_select(move |s: &mut DesktopState| {
                            s.kb.tree_context_menu = None;
                            s.kb_open_new_folder_modal_in(folder_sub.clone());
                        }),
                )
                .on_close(|s: &mut DesktopState| {
                    s.kb.tree_context_menu = None;
                })
                .build(&t.kit, layer);
        }
        KbTreeContextMenu::Note {
            kb_id,
            rel_path,
            title,
            point,
        } => {
            let is_bookmarked = state
                .kb
                .caches
                .get(kb_id)
                .is_some_and(|c| c.bookmarks.iter().any(|b| b.target == *rel_path));
            let kid_side = kb_id.clone();
            let path_side = rel_path.clone();
            let kid_ren = kb_id.clone();
            let path_ren = rel_path.clone();
            let kid_bm = kb_id.clone();
            let path_bm = rel_path.clone();
            let title_bm = title.clone();
            let kid_del = kb_id.clone();
            let path_del = rel_path.clone();

            let _ = Menu::new("kb-tree-context-menu")
                .at(point.x, point.y)
                .open(true)
                .min_width(172.0)
                .item(
                    MenuItem::new("在另一侧打开")
                        .icon(&super::ICON_SPLIT_H)
                        .on_select(move |s: &mut DesktopState| {
                            s.kb.tree_context_menu = None;
                            if let Some(host) =
                                s.kb.kb_by_id(&kid_side).map(|kb| kb.host_id.clone())
                            {
                                let pane = s.kb_other_pane(s.kb.active_pane);
                                s.kb_open_note(
                                    host,
                                    kid_side.clone(),
                                    path_side.clone(),
                                    pane,
                                    false,
                                    None,
                                );
                            }
                        }),
                )
                .item(
                    MenuItem::new("重命名或移动…")
                        .icon(&icons::PENCIL)
                        .on_select(move |s: &mut DesktopState| {
                            s.kb.tree_context_menu = None;
                            let tab_id =
                                s.kb.find_tab_for_note(&kid_ren, &path_ren)
                                    .map(|(_, tid)| tid);
                            s.kb_begin_rename(kid_ren.clone(), path_ren.clone(), tab_id);
                        }),
                )
                .item(
                    MenuItem::new(if is_bookmarked {
                        "取消书签"
                    } else {
                        "添加书签"
                    })
                    .icon(if is_bookmarked {
                        &icons::BOOKMARK_FILLED
                    } else {
                        &icons::BOOKMARK
                    })
                    .on_select(move |s: &mut DesktopState| {
                        s.kb.tree_context_menu = None;
                        s.kb_toggle_bookmark(kid_bm.clone(), path_bm.clone(), title_bm.clone());
                    }),
                )
                .separator()
                .item(MenuItem::new("移入回收站").icon(&ICON_TRASH).on_select(
                    move |s: &mut DesktopState| {
                        s.kb.tree_context_menu = None;
                        s.kb_delete_note(kid_del.clone(), path_del.clone());
                    },
                ))
                .on_close(|s: &mut DesktopState| {
                    s.kb.tree_context_menu = None;
                })
                .build(&t.kit, layer);
        }
    }
}

// ============================================================================
// Ultra-Quiet Collapsible Secondary Sections (Bookmarks / Tags / Trash)
// ============================================================================

pub(super) fn build_collapsible_section_header(
    key: &'static str,
    label: &'static str,
    count: usize,
    expanded: bool,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(format!("{}{label}", if expanded { "收起" } else { "展开" }))
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(7.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                on_press(s);
            })
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    10.0,
                )
                .color(t.text_muted)
                .a11y_hidden(),
            )
            .child(
                icon(
                    match key {
                        "kb-section-searches" => &icons::SEARCH,
                        "kb-section-bookmarks" => &icons::BOOKMARK,
                        "kb-section-views" => &ICON_TABLE,
                        "kb-section-tags" => &ICON_TAG,
                        _ => &ICON_TRASH,
                    },
                    13.,
                )
                .color(t.text_muted)
                .a11y_hidden(),
            )
            .child(
                text(label)
                    .font(t.ty_ui)
                    .color(if expanded {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .grow(1.0),
            )
            .children(
                (count > 0).then(|| text(count.to_string()).font(t.ty_small).color(t.text_muted)),
            ),
    )
}

fn build_bookmarks_section(
    state: &DesktopState,
    host_id: &pigcode_protocol::HostId,
    kb_id: &KbId,
    t: &PigcodeTheme,
) -> El {
    let cache = state.kb.caches.get(kb_id);
    let items = cache.map_or(&[][..], |c| c.bookmarks.as_slice());
    let expanded = state.kb.sidebar_bookmarks_open;

    let mut section = col()
        .key("kb-section-bookmarks-wrap")
        .w_full()
        .gap(1.0)
        .child(build_collapsible_section_header(
            "kb-section-bookmarks",
            "书签",
            items.len(),
            expanded,
            t,
            |s| s.kb.sidebar_bookmarks_open = !s.kb.sidebar_bookmarks_open,
        ));

    if !expanded {
        return section;
    }

    if items.is_empty() {
        return section.child(
            el().w_full()
                .pl(22.0)
                .pr(8.0)
                .py(4.0)
                .child(text("暂无书签").font(t.ty_small).color(t.text_muted)),
        );
    }

    // A path can have several historical deletions and a live replacement.
    // A live target always wins. Only offer to restore the most recent deletion.
    let mut trashed = BTreeMap::new();
    if let Some(cache) = cache {
        for entry in &cache.trash {
            if entry.item_kind != pigcode_protocol::kb::KbTrashItemKind::Note {
                continue;
            }
            let latest = trashed.entry(entry.original_path.as_str()).or_insert(entry);
            if entry.deleted_at > latest.deleted_at {
                *latest = entry;
            }
        }
        if !trashed.is_empty() {
            for note in &cache.note_summaries {
                trashed.remove(note.rel_path.as_str());
                if trashed.is_empty() {
                    break;
                }
            }
        }
    }
    for (idx, item) in items.iter().enumerate() {
        let title = filename_stem_from_rel_path(&item.target);
        let kid = kb_id.clone();
        let target = item.target.clone();
        let deleted = trashed.get(target.as_str());
        let mut entry = row()
            .w_full()
            .h(28.)
            .pl(20.)
            .pr(6.)
            .gap(6.)
            .center_y()
            .child(
                icon(
                    if deleted.is_some() {
                        &ICON_TRASH
                    } else {
                        &icons::BOOKMARK_FILLED
                    },
                    12.,
                )
                .color(t.text_muted)
                .a11y_hidden(),
            )
            .child(
                text(title.clone())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .help_when_truncated(target.clone())
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.),
            );
        if let Some(trash) = deleted {
            let id = trash.id.clone();
            let restore = crate::ui::settings::quiet_text_btn(
                format!("kb-bookmark-restore-{idx}"),
                "恢复",
                t.text_primary,
                t,
                move |s| s.kb_restore_trash_item(kid.clone(), id.clone()),
            )
            .label(format!("从回收站恢复书签 {title}"))
            .help(format!("恢复最近移入回收站的 {target}"));
            entry = entry
                .key(format!("kb-bookmark-trashed-{idx}"))
                .description(format!("{target} 已移入回收站"))
                .child(restore);
        } else {
            let host = host_id.clone();
            entry = control(
                entry
                    .key(format!("kb-bookmark-{idx}"))
                    .role("button")
                    .label(format!("打开书签 {title}"))
                    .description(target.clone())
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        tx.instant();
                        let pane = s.kb_click_pane(s.kb.active_pane, tx);
                        s.kb_open_note(
                            host.clone(),
                            kid.clone(),
                            target.clone(),
                            pane,
                            false,
                            None,
                        );
                    }),
                false,
                t,
            );
        }
        let kid = kb_id.clone();
        let target = item.target.clone();
        let remove = control(
            el().key(format!("kb-bookmark-rm-{idx}"))
                .role("button")
                .label(format!("取消书签 {title}"))
                .size(18., 18.)
                .center()
                .on_press(move |s: &mut DesktopState| {
                    s.kb_toggle_bookmark(kid.clone(), target.clone(), title.clone())
                })
                .child(icon(&icons::CLOSE, 10.).color(t.text_muted).a11y_hidden()),
            false,
            t,
        );
        section = section.child(entry.child(remove));
    }
    section
}

fn build_views_section(state: &DesktopState, kb_id: &KbId, t: &PigcodeTheme) -> El {
    let views = state
        .kb
        .caches
        .get(kb_id)
        .map(|c| c.views.as_slice())
        .unwrap_or(&[]);
    let expanded = state.kb.sidebar_views_open;

    let mut section = col().key("kb-section-views-wrap").w_full().gap(1.0).child(
        build_collapsible_section_header(
            "kb-section-views",
            "视图",
            views.len(),
            expanded,
            t,
            |s| s.kb.sidebar_views_open = !s.kb.sidebar_views_open,
        ),
    );

    if !expanded {
        return section;
    }

    let focused_view_slug: Option<Option<&str>> = state.kb.focused_tab().and_then(|tb| {
        if tb.kb_id == *kb_id
            && let KbTabKind::DataView { slug } = &tb.kind
        {
            Some(slug.as_deref())
        } else {
            None
        }
    });

    let default = (None, "全部笔记", &super::ICON_TABLE);
    let saved = views.iter().map(|v| {
        (
            Some(v.slug.as_str()),
            v.name.as_str(),
            super::chrome::view_icon(v.layout),
        )
    });
    for (slug, name, glyph) in std::iter::once(default).chain(saved) {
        let selected = focused_view_slug == Some(slug);
        let key = format!("kb-view-item-{}", slug.unwrap_or("all"));
        let label = if slug.is_none() {
            format!("打开视图 {name}")
        } else {
            format!("打开数据视图 {name}")
        };
        let slug = slug.map(str::to_owned);
        let row = row()
            .key(key)
            .role("button")
            .label(label)
            .checked(selected)
            .w_full()
            .h(29.)
            .pl(26.)
            .pr(8.)
            .gap(7.)
            .center_y()
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                let pane = s.kb_click_pane(s.kb.active_pane, tx);
                s.kb_open_data_view(slug.clone(), pane);
            })
            .child(
                icon(glyph, 13.)
                    .color(if selected {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .a11y_hidden(),
            )
            .child(
                text(name.to_owned())
                    .help_when_truncated(name.to_owned())
                    .font(t.ty_ui)
                    .color(if selected {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .grow(1.)
                    .shrink()
                    .min_w(0.),
            );
        section = section.child(control(row, selected, t));
    }
    let action = |key: &'static str,
                  label: &'static str,
                  help: &'static str,
                  icon_ref: &'static rune::Icon,
                  cb: fn(&mut DesktopState)| {
        control(
            row()
                .key(key)
                .role("button")
                .label(help)
                .help(help)
                .h(25.)
                .px(5.)
                .gap(4.)
                .center_y()
                .on_press(cb)
                .child(icon(icon_ref, 12.).color(t.text_secondary).a11y_hidden())
                .child(text(label).font(t.ty_caption).color(t.text_secondary)),
            false,
            t,
        )
    };
    section.child(
        row()
            .key("kb-views-footer-actions")
            .w_full()
            .pl(20.)
            .pr(4.)
            .py(3.)
            .gap(4.)
            .flex_wrap()
            .center_y()
            .child(action(
                "kb-views-create-btn",
                "新建视图",
                "新建数据视图",
                &icons::PLUS,
                DesktopState::kb_open_create_view_modal,
            ))
            .child(action(
                "kb-views-manage-types-btn",
                "笔记类型",
                "管理笔记类型",
                &icons::SLIDERS,
                DesktopState::kb_open_manage_types_modal,
            )),
    )
}

fn build_analysis_row(state: &DesktopState, kb_id: &KbId, kind: KbTabKind, t: &PigcodeTheme) -> El {
    let check = kind == KbTabKind::LinkCheck;
    let (key, label, tooltip, glyph) = if check {
        (
            "kb-section-link-check",
            "链接检查",
            "检查未解析的链接、未关联笔记与同名文件",
            &icons::LIST_CHECKS,
        )
    } else {
        (
            "kb-section-graph",
            "关系图谱",
            "打开全局关系图谱",
            &ICON_GRAPH,
        )
    };
    let active = state
        .kb
        .focused_tab()
        .is_some_and(|tb| tb.kb_id == *kb_id && tb.kind == kind);
    let mut r = instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(if check { "链接检查" } else { tooltip })
            .help(tooltip)
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(7.0)
            .center_y()
            .radius(6.0)
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                let pane = s.kb_click_pane(s.kb.active_pane, tx);
                if check {
                    s.kb_open_link_check(pane);
                } else {
                    s.kb_open_global_graph(pane);
                }
            })
            .child(el().w(10.).a11y_hidden())
            .child(
                icon(glyph, 13.)
                    .color(if active { t.text_primary } else { t.text_muted })
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .font(t.ty_ui)
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .grow(1.0),
            ),
    );
    if !active {
        r = r.hover(t.hover).press(t.selected);
    }
    r
}

pub(super) fn count_tags(
    summaries: &[pigcode_protocol::kb::KbNoteSummary],
) -> BTreeMap<String, usize> {
    // Expand nested `#parent/child` tags so parent prefix counts include all descendant notes.
    let mut tag_counts: BTreeMap<String, usize> = BTreeMap::new();
    for note in summaries {
        let mut seen_for_note = std::collections::HashSet::new();
        for raw_tag in &note.tags {
            let clean = raw_tag.trim().trim_start_matches('#');
            if clean.is_empty() {
                continue;
            }
            let mut acc = String::new();
            for part in clean.split('/') {
                if part.is_empty() {
                    continue;
                }
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                if seen_for_note.insert(acc.clone()) {
                    *tag_counts.entry(acc.clone()).or_insert(0) += 1;
                }
            }
        }
    }

    tag_counts
}

fn build_tags_section(
    state: &DesktopState,
    host_id: &pigcode_protocol::HostId,
    kb_id: &KbId,
    t: &PigcodeTheme,
) -> El {
    let fallback;
    let tag_counts = match state.kb.caches.get(kb_id) {
        Some(cache) if state.live_mode || !cache.tag_counts.is_empty() => &cache.tag_counts,
        other => {
            fallback = count_tags(other.map_or(&[], |c| c.note_summaries.as_slice()));
            &fallback
        }
    };

    let expanded = state.kb.sidebar_tags_open;
    let mut section = col().key("kb-section-tags-wrap").w_full().gap(1.0).child(
        build_collapsible_section_header(
            "kb-section-tags",
            "标签",
            tag_counts.len(),
            expanded,
            t,
            |s| s.kb.sidebar_tags_open = !s.kb.sidebar_tags_open,
        ),
    );

    if !expanded {
        return section;
    }

    if tag_counts.is_empty() {
        return section.child(
            el().w_full()
                .pl(22.0)
                .pr(8.0)
                .py(4.0)
                .child(text("暂无标签").font(t.ty_small).color(t.text_muted)),
        );
    }

    let cursor = t.interactive_cursor();
    for (tag, count) in tag_counts {
        let depth = tag.matches('/').count();
        let active = state.kb.selected_tag.as_deref() == Some(tag.as_str());
        let leaf = tag.rsplit('/').next().unwrap_or(tag);
        let tag_for_click = tag.clone();
        let mut row_el = instant_interactive(
            row()
                .key(format!("kb-tag-item-{tag}"))
                .role("button")
                .label(format!("按标签 #{tag} 筛选"))
                .cursor(cursor)
                .w_full()
                .h(26.0)
                .pl(18.0 + (depth as f32) * 12.0)
                .pr(8.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    let next = if s.kb.selected_tag.as_deref() == Some(tag_for_click.as_str()) {
                        None
                    } else {
                        Some(tag_for_click.clone())
                    };
                    s.kb_select_tag_filter(next);
                })
                .child(icon(&ICON_TAG, 11.5).color(t.text_muted).a11y_hidden())
                .child(
                    text(format!("#{leaf}"))
                        .font(t.ty_caption)
                        .color(if active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(text(count.to_string()).font(t.ty_small).color(t.text_muted)),
        );
        if !active {
            row_el = row_el.hover(t.hover).press(t.selected);
        }
        section = section.child(row_el);
    }

    if let Some(sel_tag) = &state.kb.selected_tag {
        section = section
            .child(
                el().py(4.0)
                    .px(12.0)
                    .child(hairline(t.hairline).w_full().a11y_hidden()),
            )
            .child(
                el().pl(18.0).pb(2.0).child(
                    text(format!("包含 #{sel_tag}"))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            );

        let prefix = format!("{sel_tag}/");
        let local_matches = state
            .kb
            .caches
            .get(kb_id)
            .into_iter()
            .flat_map(|cache| &cache.note_summaries)
            .filter(|note| {
                note.tags.iter().any(|tag| {
                    let clean = tag.trim().trim_start_matches('#');
                    clean == sel_tag || clean.starts_with(&prefix)
                })
            })
            .map(|n| (n.rel_path.clone(), filename_stem_from_rel_path(&n.rel_path)));

        for (rel_path, title) in local_matches {
            let hid = host_id.clone();
            let kid = kb_id.clone();
            let rel_open = rel_path.clone();
            section = section.child(instant_interactive(
                row()
                    .key(format!("kb-tag-hit-{rel_path}"))
                    .role("button")
                    .label(format!("打开标签筛选结果 {title}"))
                    .cursor(cursor)
                    .w_full()
                    .h(26.0)
                    .pl(20.0)
                    .pr(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        tx.instant();
                        let pane = s.kb_click_pane(s.kb.active_pane, tx);
                        s.kb_open_note(
                            hid.clone(),
                            kid.clone(),
                            rel_open.clone(),
                            pane,
                            false,
                            None,
                        );
                    })
                    .child(
                        icon(&icons::FILE_TEXT, 11.5)
                            .color(t.text_muted)
                            .a11y_hidden(),
                    )
                    .child(
                        text(title)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            ));
        }
    }

    section
}

fn build_trash_section(state: &DesktopState, kb_id: &KbId, t: &PigcodeTheme) -> El {
    let items = state
        .kb
        .caches
        .get(kb_id)
        .map(|c| c.trash.as_slice())
        .unwrap_or(&[]);
    let expanded = state.kb.sidebar_trash_open;

    let mut section = col().key("kb-section-trash-wrap").w_full().gap(2.0).child(
        build_collapsible_section_header(
            "kb-section-trash",
            "回收站",
            items.len(),
            expanded,
            t,
            |s| {
                s.kb.sidebar_trash_open = !s.kb.sidebar_trash_open;
                if s.kb.sidebar_trash_open
                    && let Some(kb) = s.kb.active_kb().cloned()
                    && s.live_mode
                {
                    s.send_bridge(crate::host_bridge::BridgeCommand::KbTrashList {
                        host_id: kb.host_id,
                        kb_id: kb.id,
                    });
                }
            },
        ),
    );

    if !expanded {
        return section;
    }

    if items.is_empty() {
        return section.child(
            el().w_full()
                .pl(22.0)
                .pr(8.0)
                .py(4.0)
                .child(text("回收站为空").font(t.ty_small).color(t.text_muted)),
        );
    }

    let cursor = t.interactive_cursor();
    let kid_purge_all = kb_id.clone();
    section = section.child(
        row()
            .key("kb-trash-header")
            .w_full()
            .h(24.0)
            .pl(20.0)
            .pr(6.0)
            .center_y()
            .child(
                text(format!("{} 项待清理", items.len()))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .grow(1.0),
            )
            .child(instant_interactive(
                el().key("kb-trash-purge-all")
                    .role("button")
                    .label("清空全部回收站")
                    .cursor(cursor)
                    .px(6.0)
                    .h(20.0)
                    .radius(4.0)
                    .center()
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb_purge_trash(kid_purge_all.clone(), None);
                    })
                    .child(text("清空").font(t.ty_small).color(t.danger)),
            )),
    );

    for item in items {
        let kid_res = kb_id.clone();
        let tid_res = item.id.clone();
        let kid_del = kb_id.clone();
        let tid_del = item.id.clone();

        section = section.child(
            col()
                .key(format!("kb-trash-item-{}", item.id.0))
                .w_full()
                .pl(20.0)
                .pr(6.0)
                .py(5.0)
                .gap(3.0)
                .child(
                    text(filename_stem_from_rel_path(&item.original_path))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate(),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        item.original_path,
                        format_relative_timestamp(&item.deleted_at)
                    ))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate(),
                )
                .child(
                    row()
                        .gap(6.0)
                        .pt(2.0)
                        .child(instant_interactive(
                            el().key(format!("kb-trash-restore-{}", item.id.0))
                                .role("button")
                                .label(format!("恢复笔记 {}", item.title))
                                .cursor(cursor)
                                .h(22.0)
                                .px(8.0)
                                .radius(11.0)
                                .center()
                                .border(0.5, t.control_border)
                                .hover(t.hover)
                                .on_press(move |s: &mut DesktopState| {
                                    s.kb_restore_trash_item(kid_res.clone(), tid_res.clone());
                                })
                                .child(text("恢复").font(t.ty_small).color(t.text_primary)),
                        ))
                        .child(instant_interactive(
                            el().key(format!("kb-trash-purge-{}", item.id.0))
                                .role("button")
                                .label(format!("彻底删除 {}", item.title))
                                .cursor(cursor)
                                .h(22.0)
                                .px(7.0)
                                .radius(11.0)
                                .center()
                                .hover(t.hover)
                                .on_press(move |s: &mut DesktopState| {
                                    s.kb_purge_trash(kid_del.clone(), Some(tid_del.clone()));
                                })
                                .child(text("彻底删除").font(t.ty_small).color(t.danger)),
                        )),
                ),
        );
    }

    section
}

fn empty_left_placeholder(title: &'static str, desc: &'static str, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .grow(1.0)
        .px(14.0)
        .py(24.0)
        .gap(6.0)
        .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
        .child(text(desc).font(t.ty_caption).color(t.text_muted).wrap())
}
