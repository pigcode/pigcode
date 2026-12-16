//! The empty editor pane is a local starting point for the selected library.
use super::{ICON_BOOK_OPEN, ICON_IMPORT, state::filename_stem_from_rel_path};
use crate::{
    host_bridge::format_relative_timestamp,
    state::DesktopState,
    ui::{
        icons,
        settings::{instant_interactive, pill_primary_btn, pill_secondary_btn},
        theme::PigcodeTheme,
    },
};
use rune::{El, Family, ScrollSpec, TextStyle, col, el, hairline, icon, row, text};

pub(super) fn welcome(state: &DesktopState, pane: usize, width: f32, t: &PigcodeTheme) -> El {
    let restoring = state.kb.session.restoring();
    if restoring || (state.live_mode && state.kb.active_kb().is_none() && !state.kb.registry_loaded)
    {
        let failed = state.local_host_error.is_some() || state.kb.registry_error.is_some();
        return col()
            .key(format!("kb-home-loading-{pane}"))
            .w_full()
            .grow(1.)
            .center()
            .gap(12.)
            .child(
                icon(&ICON_BOOK_OPEN, 24.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(if failed {
                    "暂时无法打开知识库"
                } else if restoring {
                    "正在恢复工作区…"
                } else {
                    "正在打开知识库…"
                })
                .font(t.ty_ui_medium)
                .color(t.text_secondary),
            )
            .children(restoring.then(|| {
                pill_secondary_btn(
                    format!("kb-home-skip-restore-{pane}"),
                    "从首页开始",
                    None,
                    false,
                    t,
                    |s| s.kb.session.cancel_restore(),
                )
            }))
            .children(
                (state.kb.registry_error.is_some() && state.local_host_error.is_none()).then(
                    || {
                        pill_secondary_btn(
                            format!("kb-home-retry-{pane}"),
                            "重新加载",
                            None,
                            false,
                            t,
                            |s| s.kb_refresh_all_hosts(),
                        )
                    },
                ),
            );
    }
    let content_key = if state.kb.active_kb().is_some() {
        "kb-home-loaded"
    } else {
        "kb-home-start"
    };
    let populated = state.kb.active_kb().is_some();
    let wide = width >= 740.;
    let mut content = col()
        .key(format!("{content_key}-{pane}"))
        .w_full()
        .max_w(if !populated {
            592.
        } else if state.appearance.full_width_page {
            1120.
        } else {
            780.
        })
        .gap(14.);
    let title = TextStyle::new(25., 650.).family(Family::Sans).lh(34.);
    let mut actions = row()
        .key(format!("kb-home-actions-{pane}"))
        .w_full()
        .flex_wrap()
        .gap(8.)
        .center_y();
    if let Some(kb) = state.kb.active_kb() {
        let cache = state.kb.caches.get(&kb.id);
        let count = cache
            .filter(|c| !state.live_mode || c.tree_loaded)
            .map_or(kb.note_count, |c| c.total_notes);
        let host = state.host_meta(&kb.host_id.0);
        let subtitle = if let Some(host) = host {
            format!(
                "{}  ·  {count} 篇笔记",
                if host.is_local { "本机" } else { &host.name }
            )
        } else {
            format!("{count} 篇笔记")
        };
        let mut heading = col()
            .key(format!("kb-home-heading-{pane}"))
            .w_full()
            .gap(7.)
            .child(
                row()
                    .w_full()
                    .gap(6.)
                    .center_y()
                    .child(
                        icon(&ICON_BOOK_OPEN, 15.)
                            .color(t.text_secondary)
                            .a11y_hidden(),
                    )
                    .child(
                        text(subtitle)
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .truncate()
                            .shrink(),
                    ),
            )
            .child(
                text(kb.name.clone())
                    .font(title)
                    .color(t.text_primary)
                    .wrap_anywhere()
                    .max_lines(2),
            );
        let description = if kb.description.trim().is_empty() {
            kb.manifest.as_ref().map_or("", |m| m.description.trim())
        } else {
            kb.description.trim()
        };
        if !description.is_empty() {
            heading = heading.child(
                text(description.to_owned())
                    .font(t.ty_ui)
                    .color(t.text_secondary)
                    .wrap_anywhere()
                    .max_lines(2),
            );
        }
        content = content.child(heading).child(instant_interactive(
            row()
                .key(format!("kb-home-search-{pane}"))
                .role("button")
                .label("搜索笔记、正文、视图或标签")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(44.)
                .px(14.)
                .gap(9.)
                .center_y()
                .radius(11.)
                .fill(t.field_bg)
                .hover(t.hover)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb.active_pane = pane;
                    s.kb_open_quick_switcher(tx);
                })
                .child(
                    icon(&icons::SEARCH, 16.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("搜索标题、正文、视图或 #标签")
                        .font(t.ty_ui)
                        .color(t.text_secondary)
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    text(if cfg!(target_os = "macos") {
                        "⌘O"
                    } else {
                        "Ctrl+O"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted),
                ),
        ));
        actions = actions.child(pill_primary_btn(
            format!("kb-empty-new-note-{pane}"),
            "新建笔记",
            t,
            move |s| {
                s.kb.active_pane = pane;
                s.kb_create_blank_note(String::new());
            },
        ));
        actions = actions.child(pill_secondary_btn(
            format!("kb-home-ask-{pane}"),
            "问当前库",
            Some(&icons::MESSAGE_SQUARE),
            false,
            t,
            move |s| {
                s.kb.active_pane = pane;
                s.kb_open_ask(String::new());
            },
        ));
        actions = actions.child(pill_secondary_btn(
            format!("kb-home-review-{pane}"),
            super::review::title(kb),
            Some(&icons::LIST_CHECKS),
            false,
            t,
            move |s| {
                s.kb.active_pane = pane;
                s.kb_open_review();
            },
        ));
        if kb.manifest.as_ref().is_none_or(|m| m.daily_notes.enabled) {
            actions = actions.child(pill_secondary_btn(
                format!("kb-empty-daily-{pane}"),
                "今日日记",
                Some(&icons::CALENDAR),
                false,
                t,
                move |s| s.kb_open_daily_note(pane),
            ));
        }
        if cache.is_some_and(|c| !c.templates.is_empty()) {
            actions = actions.child(pill_secondary_btn(
                format!("kb-home-template-{pane}"),
                "套用模板",
                Some(&icons::FILE_TEXT),
                false,
                t,
                move |s| {
                    s.kb.active_pane = pane;
                    s.kb_open_apply_template_modal();
                },
            ));
        }
        if state.kb.session.can_reopen() {
            actions = actions.child(pill_secondary_btn(
                format!("kb-home-reopen-{pane}"),
                "重开上一页",
                Some(&icons::CLOCK),
                false,
                t,
                |s| s.kb_reopen_closed(),
            ));
        }
        if let Some(cache) = cache
            && !cache.views.is_empty()
        {
            let mut shortcuts = row()
                .key(format!("kb-home-views-{pane}"))
                .shrink()
                .min_w(0.)
                .gap(5.)
                .flex_wrap()
                .center_y();
            for view in cache.views.iter().take(3) {
                let slug = view.slug.clone();
                let name = view.name.clone();
                shortcuts = shortcuts.child(super::chrome::control(
                    row()
                        .key(format!("kb-home-view-{pane}-{slug}"))
                        .role("button")
                        .label(format!("打开数据视图 {name}"))
                        .h(30.)
                        .max_w(214.)
                        .px(8.)
                        .gap(6.)
                        .center_y()
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            let target = s.kb_click_pane(pane, tx);
                            s.kb_open_data_view(Some(slug.clone()), target);
                        })
                        .child(
                            icon(super::chrome::view_icon(view.layout), 14.)
                                .color(t.text_secondary)
                                .a11y_hidden(),
                        )
                        .child(
                            text(name.clone())
                                .help_when_truncated(name)
                                .font(t.ty_ui)
                                .color(t.text_primary)
                                .shrink()
                                .min_w(0.)
                                .truncate(),
                        )
                        .child(
                            icon(&icons::CHEVRON_RIGHT, 10.)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        ),
                    false,
                    t,
                ));
            }
            actions = actions.child(shortcuts);
        }
        content = content
            .child(actions)
            .children(super::capture::resume_button(state, pane, t));
        if let Some(cache) = cache
            && !cache.note_summaries.is_empty()
        {
            let recent: Vec<_> = state
                .kb
                .quick_switcher
                .recent
                .iter()
                .filter(|(h, k, _, _)| *k == kb.id && *h == kb.host_id)
                .map(|(_, _, p, _)| p.as_str())
                .collect();
            let tasks = cache.task_overview.as_ref().filter(|r| r.total > 0);
            let compact = width < 500. || (wide && tasks.is_some());
            // A short bounded ranking avoids sorting every note or allocating
            // a lowercase copy of every path each time a pointer moves.
            let mut items = Vec::with_capacity(6);
            for n in &cache.note_summaries {
                let guide = matches!(n.rel_path.as_str(), "从这里开始.md" | "首页.md" | "欢迎.md")
                    || n.rel_path.eq_ignore_ascii_case("readme.md")
                    || n.rel_path.eq_ignore_ascii_case("index.md");
                let key = (
                    recent
                        .iter()
                        .position(|p| *p == n.rel_path)
                        .unwrap_or(usize::MAX),
                    !guide,
                    std::cmp::Reverse(n.updated_at.as_str()),
                    n.rel_path.as_str(),
                );
                let at = items.partition_point(|(rank, _)| rank < &key);
                if at < 5 {
                    items.insert(at, (key, n));
                    items.truncate(5);
                }
            }
            let mut list = col()
                .key(format!("kb-home-list-{pane}"))
                .w_full()
                .pt(6.)
                .gap(3.)
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(
                    row()
                        .w_full()
                        .pt(9.)
                        .pb(3.)
                        .pl(8.)
                        .center_y()
                        .child(
                            text(if recent.is_empty() {
                                "最近更新"
                            } else {
                                "继续阅读"
                            })
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                        )
                        .child(el().grow(1.))
                        .child(super::chrome::control(
                            row()
                                .key(format!("kb-home-all-{pane}"))
                                .role("button")
                                .label("查看全部笔记")
                                .px(8.)
                                .h(26.)
                                .center_y()
                                .gap(4.)
                                .on_press_tx(move |s: &mut DesktopState, tx| {
                                    tx.instant();
                                    let target = s.kb_click_pane(pane, tx);
                                    s.kb_open_data_view(None, target);
                                })
                                .child(text("全部笔记").font(t.ty_caption).color(t.text_secondary))
                                .child(
                                    icon(&icons::CHEVRON_RIGHT, 10.)
                                        .color(t.text_muted)
                                        .a11y_hidden(),
                                ),
                            false,
                            t,
                        )),
                );
            for (_, note) in items
                .into_iter()
                .take(if !wide && tasks.is_some() { 3 } else { 5 })
            {
                let path = note.rel_path.clone();
                let (host, id) = (kb.host_id.clone(), kb.id.clone());
                let stem = filename_stem_from_rel_path(&path);
                let title_hint = path.clone();
                list = list.child(instant_interactive(
                    row()
                        .key(format!("kb-home-item-{pane}-{path}"))
                        .role("button")
                        .label(format!("打开 {path}"))
                        .description(path.clone())
                        .cursor(t.interactive_cursor())
                        .w_full()
                        .min_h(39.)
                        .px(8.)
                        .py(6.)
                        .gap(10.)
                        .center_y()
                        .radius(7.)
                        .hover(t.hover)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            let pane = s.kb_click_pane(pane, tx);
                            s.kb_open_note(
                                host.clone(),
                                id.clone(),
                                path.clone(),
                                pane,
                                false,
                                None,
                            )
                        })
                        .child(
                            icon(&icons::FILE_TEXT, 15.)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        )
                        .child(
                            text(stem)
                                .help_when_truncated(title_hint)
                                .font(t.ty_ui)
                                .color(t.text_primary)
                                .grow(1.)
                                .shrink()
                                .min_w(0.)
                                .truncate(),
                        )
                        .children((!compact && !note.folder.is_empty()).then(|| {
                            text(note.folder.clone())
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .max_w(132.)
                                .shrink()
                                .min_w(0.)
                                .truncate()
                        }))
                        .child(
                            text(format_relative_timestamp(&note.updated_at))
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                ));
            }
            if let Some(page) = tasks {
                let preview = task_preview(page, pane, t);
                content = content.child(if wide {
                    row()
                        .w_full()
                        .gap(28.)
                        .items_start()
                        .child(el().w(0.).grow(1.).shrink().min_w(0.).child(list))
                        .child(el().w(0.).grow(1.).shrink().min_w(0.).child(preview))
                } else {
                    col().w_full().gap(12.).child(list).child(preview)
                });
            } else {
                content = content.child(list);
            }
        }
    } else {
        content = content
            .child(
                icon(&ICON_BOOK_OPEN, 28.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(text("打开你的知识库").font(title).color(t.text_primary))
            .child(
                text(
                    "先用独立副本试一遍，或直接打开项目文档。确认前可以查看目录、访问范围和原文。",
                )
                .font(t.ty_ui)
                .color(t.text_secondary)
                .wrap(),
            );
        actions = actions
            .child(pill_primary_btn(
                "kb-try-example",
                "试用发布手册",
                t,
                DesktopState::kb_setup_example,
            ))
            .child(pill_secondary_btn(
                "kb-try-docs",
                "挂载项目 docs",
                Some(&icons::FOLDER_OPEN),
                false,
                t,
                DesktopState::kb_setup_docs,
            ));
        content = content
            .child(actions)
            .child(
                el().w_full()
                    .py(5.)
                    .child(hairline(t.hairline).w_full().a11y_hidden()),
            )
            .child(text("其他方式").font(t.ty_caption).color(t.text_muted));
        let actions = row()
            .w_full()
            .flex_wrap()
            .gap(8.)
            .child(pill_secondary_btn(
                "kb-empty-create-kb",
                "新建知识库",
                Some(&icons::PLUS),
                false,
                t,
                |s| s.kb_open_create_modal(),
            ))
            .child(pill_secondary_btn(
                "kb-empty-register-kb",
                "挂载已有目录",
                Some(&icons::FOLDER_PLUS),
                false,
                t,
                |s| s.kb_open_register_modal(),
            ));
        content = content
            .child(actions)
            .child(
                el().w_full()
                    .py(6.)
                    .child(hairline(t.hairline).w_full().a11y_hidden()),
            )
            .child(instant_interactive(
                row()
                    .key("kb-empty-import-kb")
                    .role("button")
                    .label("导入外部知识库")
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .px(8.)
                    .py(9.)
                    .gap(10.)
                    .center_y()
                    .radius(7.)
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| s.kb_open_import_modal())
                    .child(
                        icon(&ICON_IMPORT, 16.)
                            .color(t.text_secondary)
                            .a11y_hidden(),
                    )
                    .child(
                        col()
                            .grow(1.)
                            .shrink()
                            .min_w(0.)
                            .gap(4.)
                            .child(
                                text("导入 Obsidian 或 Markdown 文件夹")
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .wrap(),
                            )
                            .child(
                                text("将笔记复制到新目录，保留原件。")
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .wrap(),
                            ),
                    )
                    .child(
                        icon(&icons::CHEVRON_RIGHT, 14.)
                            .color(t.text_muted)
                            .a11y_hidden(),
                    ),
            ));
    }
    col()
        .key(format!("kb-empty-pane-{pane}"))
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .px(if width < 500. { 16. } else { 28. })
        .pt(if populated && wide { 52. } else { 24. })
        .pb(32.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .items_center()
        .children((!populated).then(|| el().grow(0.68)))
        .child(content)
        .child(el().grow(1.))
}

fn task_preview(
    page: &pigcode_protocol::kb::KbTaskListResult,
    pane: usize,
    t: &PigcodeTheme,
) -> El {
    use super::chrome;
    let mut list = col()
        .w_full()
        .pt(6.)
        .gap(3.)
        .key(format!("kb-home-task-list-{pane}"))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .pt(9.)
                .pb(3.)
                .pl(8.)
                .center_y()
                .gap(7.)
                .child(text("待办事项").font(t.ty_ui_medium).color(t.text_primary))
                .child(
                    text(page.remaining.to_string())
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(el().grow(1.))
                .child(chrome::control(
                    row()
                        .key(format!("kb-home-tasks-{pane}"))
                        .role("button")
                        .label("查看全部待办")
                        .px(8.)
                        .h(26.)
                        .center_y()
                        .gap(4.)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            let target = s.kb_click_pane(pane, tx);
                            s.kb_open_tasks(target);
                        })
                        .child(text("全部待办").font(t.ty_caption).color(t.text_secondary))
                        .child(
                            icon(&icons::CHEVRON_RIGHT, 10.)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        ),
                    false,
                    t,
                )),
        );
    if page.items.is_empty() {
        return list.child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .padding(8.)
                .child(
                    icon(&icons::CHECK, 15.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(text("已完成全部待办").color(t.text_secondary).font(t.ty_ui)),
        );
    }
    // Show one example per source before filling spare rows from that source.
    let mut seen = std::collections::HashSet::new();
    let (first, rest): (Vec<_>, Vec<_>) = page
        .items
        .iter()
        .partition(|item| seen.insert(item.rel_path.as_str()));
    for (i, entry) in first.into_iter().chain(rest).take(3).enumerate() {
        let label = chrome::excerpt(&entry.label);
        let name = if label.trim().is_empty() {
            "未命名待办".to_owned()
        } else {
            label
        };
        let path = filename_stem_from_rel_path(&entry.rel_path);
        let kb = page.kb_id.clone();
        let item = entry.clone();
        list = list.child(chrome::control(
            row()
                .key(format!("kb-home-task-{pane}-{i}"))
                .role("button")
                .label(format!("在「{path}」中查看 {name}"))
                .help(format!("{} · 第 {} 行", entry.rel_path, entry.line))
                .w_full()
                .min_h(58.)
                .px(8.)
                .py(7.)
                .gap(10.)
                .center_y()
                .child(
                    col()
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .gap(4.)
                        .child(
                            text(name.clone())
                                .font(t.ty_ui)
                                .color(t.text_primary)
                                .truncate()
                                .help_when_truncated(name),
                        )
                        .child(
                            row()
                                .w_full()
                                .gap(5.)
                                .center_y()
                                .child(
                                    icon(&icons::FILE_TEXT, 12.)
                                        .color(t.text_muted)
                                        .a11y_hidden(),
                                )
                                .child(
                                    text(path)
                                        .font(t.ty_caption)
                                        .color(t.text_secondary)
                                        .shrink()
                                        .min_w(0.)
                                        .truncate(),
                                ),
                        ),
                )
                .child(
                    icon(&icons::CHEVRON_RIGHT, 11.)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.focus("kb-workspace-root", false);
                    s.kb_open_task_source(&kb, &item, pane, tx.mods().cmd || tx.mods().ctrl);
                    tx.instant();
                }),
            false,
            t,
        ));
    }
    list
}
