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

pub(super) fn welcome(state: &DesktopState, pane: usize, t: &PigcodeTheme) -> El {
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
    let mut content = col()
        .key(format!("{content_key}-{pane}"))
        .w_full()
        .max_w(592.)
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
            .gap(5.)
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
                .label("搜索笔记、视图或笔记类型")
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
                    text("搜索笔记、视图或笔记类型")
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
        content = content.child(actions);
        if let Some(cache) = cache
            && !cache.views.is_empty()
        {
            let mut shortcuts = row()
                .key(format!("kb-home-views-{pane}"))
                .w_full()
                .pt(8.)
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
            content = content.child(shortcuts);
        }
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
            let mut items: Vec<_> = cache.note_summaries.iter().collect();
            items.sort_by_cached_key(|n| {
                (
                    recent
                        .iter()
                        .position(|p| *p == n.rel_path)
                        .unwrap_or(usize::MAX),
                    !matches!(
                        n.rel_path.to_lowercase().as_str(),
                        "readme.md" | "index.md" | "从这里开始.md" | "首页.md" | "欢迎.md"
                    ),
                    std::cmp::Reverse(n.updated_at.as_str()),
                    n.rel_path.as_str(),
                )
            });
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
                                "笔记"
                            } else {
                                "继续阅读"
                            })
                            .font(t.ty_caption)
                            .color(t.text_secondary),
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
            for note in items.into_iter().take(5) {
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
                        .children((!note.folder.is_empty()).then(|| {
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
            content = content.child(list);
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
                text("笔记保存在本地文件夹中。挂载已有目录时，原有 Markdown 文件会保持不变。")
                    .font(t.ty_ui)
                    .color(t.text_secondary)
                    .wrap(),
            );
        actions = actions
            .child(pill_primary_btn(
                "kb-empty-create-kb",
                "新建知识库",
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
        .px(24.)
        .py(26.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .items_center()
        .child(el().grow(0.68))
        .child(content)
        .child(el().grow(1.))
}
