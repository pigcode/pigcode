//! 3-Layout Declarative Data Views (`表格` | `卡片` | `看板`), `笔记类型` Schema Editor, and
//! `套用模板` Modal for Desktop 「知识库」 (Slice 5), strictly honoring Obsidian Simplicity and
//! `agents/desktop-settings-style.md` flat hairline aesthetics.

use std::borrow::Cow;
use std::collections::BTreeMap;

use pigcode_protocol::kb::{
    KbDataView, KbFieldDef, KbFieldKind, KbId, KbNoteType, KbSortDirection, KbSortRule,
    KbViewGroup, KbViewLayout, KbViewRow,
};
use rune::{
    Color, El, GrowthSpec, Key, ScrollSpec, TextEdit, Tx, col, edit_access, el, hairline, icon,
    row, text, text_input,
};
use rune_kit::{Placement, popover, scrim};
use serde_json::Value;

use crate::host_bridge::format_relative_timestamp;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::ICON_TRASH;
use crate::ui::kb::state::{
    KbDataViewCellEdit, KbDataViewSelectPopover, KbDataViewTabState, KbTabState,
    filename_stem_from_rel_path,
};
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_text_btn,
};
use crate::ui::theme::PigcodeTheme;

// ============================================================================
// Center Pane: 3-Layout Data View (`表格` | `卡片` | `看板`)
// ============================================================================

pub fn build_data_view_center(
    state: &DesktopState,
    pane_idx: usize,
    pane_width: f32,
    tab: &KbTabState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let Some(dv) = tab.data_view.as_ref() else {
        return col()
            .grow(1.0)
            .w_full()
            .center()
            .child(text("视图未初始化").font(t.ty_caption).color(t.text_muted));
    };

    let tab_id = tab.id.clone();
    let kb_id = tab.kb_id.clone();
    let cursor = t.interactive_cursor();

    let layout_choice = layout_switcher(tab, dv.view.layout, pane_idx, pane_width, t);
    let source = &dv.view.source;
    let filtered = !source.note_types.is_empty()
        || !source.tags.is_empty()
        || source.folder_prefix.is_some()
        || dv.view.filter.is_some()
        || !dv.filter_text.text.trim().is_empty();
    let filter_trigger_key = format!("kb-dv-filter-btn-p{pane_idx}");
    let sort_trigger_key = format!("kb-dv-sort-btn-p{pane_idx}");
    let sort_icon = if dv
        .view
        .sort
        .first()
        .is_some_and(|sort| sort.dir == KbSortDirection::Desc)
    {
        &icons::ARROW_DOWN
    } else {
        &icons::ARROW_UP
    };
    let filter_id = tab_id.clone();
    let compact = pane_width < 470.;
    let filter_btn = view_menu_button(
        &filter_trigger_key,
        "筛选",
        &icons::SLIDERS,
        dv.filter_popover_open,
        filtered,
        compact,
        t,
    )
    .help(if filtered {
        "调整当前筛选条件"
    } else {
        "筛选数据视图"
    })
    .on_press_tx(move |s: &mut DesktopState, tx| {
        tx.instant();
        if let Some(d) =
            s.kb.tab_by_id_mut(&filter_id)
                .and_then(|tab| tab.data_view.as_mut())
        {
            let open = !d.filter_popover_open;
            d.dismiss_menus();
            d.filter_popover_open = open;
        }
    });
    let schema_fields = resolve_schema_fields_for_view(state, &kb_id, &dv.view);
    let sort_id = tab_id.clone();
    let sort_btn = view_menu_button(
        &sort_trigger_key,
        "排序",
        sort_icon,
        dv.sort_popover_open,
        false,
        compact,
        t,
    )
    .help(dv.view.sort.first().map_or_else(
        || "选择排序字段".to_owned(),
        |rule| {
            format!(
                "按{}{}排列",
                column_display_label(&rule.field, &schema_fields),
                if rule.dir == KbSortDirection::Asc {
                    "升序"
                } else {
                    "降序"
                }
            )
        },
    ))
    .on_press_tx(move |s: &mut DesktopState, tx| {
        tx.instant();
        if let Some(d) =
            s.kb.tab_by_id_mut(&sort_id)
                .and_then(|tab| tab.data_view.as_mut())
        {
            let open = !d.sort_popover_open;
            d.dismiss_menus();
            d.sort_popover_open = open;
        }
    });

    if dv.confirming_deletion {
        mount_view_deletion(tab, dv, pane_idx, t, layer);
    }
    if dv.filter_popover_open {
        mount_dv_filter_popover(state, &kb_id, &tab_id, dv, &filter_trigger_key, t, layer);
    }
    if dv.sort_popover_open {
        mount_dv_sort_popover(&tab_id, dv, &schema_fields, &sort_trigger_key, t, layer);
    }
    if let Some(sp) = &dv.select_popover {
        mount_dv_select_cell_popover(&tab_id, &kb_id, sp, t, layer);
    }

    let (body, visible) = if let Some(error) = &dv.query_error {
        let retry = tab_id.clone();
        (
            col()
                .grow(1.)
                .w_full()
                .px(20.)
                .gap(10.)
                .center()
                .child(
                    text("未能加载数据视图")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text(error.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap_anywhere()
                        .max_lines(3),
                )
                .child(pill_secondary_btn(
                    format!("kb-view-retry-{pane_idx}"),
                    "重新加载",
                    None,
                    false,
                    t,
                    move |s| s.kb_data_view_requery(&retry),
                )),
            0,
        )
    } else if dv.loading && dv.result.is_none() {
        (
            col().grow(1.0).w_full().center().child(
                text("正在查询数据视图…")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
            0,
        )
    } else {
        match dv.view.layout {
            KbViewLayout::Table => {
                build_table_layout(pane_width, pane_idx, tab, dv, &schema_fields, t)
            }
            KbViewLayout::Card => {
                build_card_layout(pane_idx, pane_width, tab, dv, &schema_fields, t)
            }
            KbViewLayout::Board => build_board_layout(pane_idx, tab, dv, &schema_fields, t, layer),
        }
    };

    let total_count = dv.result.as_ref().map_or(0, |r| r.total_count);
    let tid_new = tab_id.clone();
    let new_note_btn = instant_interactive(
        row()
            .key(format!("kb-dv-new-note-p{pane_idx}"))
            .role("button")
            .label("新建匹配该视图的笔记")
            .cursor(cursor)
            .h(26.)
            .px(10.)
            .gap(4.)
            .radius(13.)
            .center_y()
            .fill(t.primary_bg)
            .on_press(move |s: &mut DesktopState| {
                s.kb_data_view_create_matching_note(&tid_new, pane_idx);
            })
            .child(icon(&icons::PLUS, 12.).color(t.primary_fg).a11y_hidden())
            .child(text("新建").font(t.ty_caption).color(t.primary_fg)),
    );

    let toolbar = row()
        .key(format!("kb-dv-toolbar-p{pane_idx}"))
        .w_full()
        .min_h(44.)
        .px(14.)
        .py(6.0)
        .gaps(6.0, 8.0)
        .flex_wrap()
        .center_y()
        .child(layout_choice)
        .children(view_setting_actions(tab, dv, pane_idx, t))
        .child(el().grow(1.0))
        .children(keyword_chip(&tab.id, dv, pane_idx, t))
        .child(
            row()
                .gap(6.)
                .center_y()
                .child(
                    text(if dv.loading {
                        format!(
                            "已载入 {} / {total_count}",
                            dv.result.as_ref().map_or(0, |r| r.rows.len())
                        )
                    } else if let Some(source_count) = dv.board.source_count {
                        let loaded = dv.result.as_ref().map_or(0, |r| r.rows.len());
                        if dv.filter_text.text.trim().is_empty() {
                            if (loaded as u64) < total_count {
                                format!("已载入 {loaded} / {total_count}")
                            } else {
                                format!("{total_count} 篇")
                            }
                        } else {
                            format!("{total_count} / {source_count} 篇")
                        }
                    } else if dv.filter_text.text.trim().is_empty() {
                        format!("{total_count} 篇")
                    } else {
                        format!("{visible} / {total_count} 篇")
                    })
                    .font(t.ty_caption)
                    .color(t.text_secondary),
                )
                .child(filter_btn)
                .child(sort_btn)
                .child(new_note_btn),
        );

    col()
        .key(format!("kb-dataview-p{pane_idx}"))
        .grow(1.0)
        .shrink()
        .w_full()
        .min_h(0.0)
        .child(toolbar)
        .children(dv.definition_error.as_ref().map(|error| {
            el().w_full().px(12.).pb(6.).child(
                text(format!("视图未保存 · {error}"))
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap_anywhere()
                    .max_lines(2),
            )
        }))
        .children(view_write_notice(tab, pane_idx, &schema_fields, t))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(body)
}

/// A transient keyword survives layout changes, but is not part of the saved
/// view. Show it outside the filter menu and let one click remove only it.
fn keyword_chip(
    tab_id: &str,
    dv: &KbDataViewTabState,
    pane: usize,
    t: &PigcodeTheme,
) -> Option<El> {
    let word = dv.filter_text.text.trim();
    if word.is_empty() || dv.filter_popover_open {
        return None;
    }
    let id = tab_id.to_owned();
    Some(instant_interactive(
        row()
            .key(format!("kb-dv-keyword-p{pane}"))
            .role("button")
            .label(format!("清除关键词 {word}"))
            .help(format!("清除关键词「{word}」，保留视图条件"))
            .cursor(t.interactive_cursor())
            .h(24.)
            .max_w(156.)
            .px(8.)
            .gap(5.)
            .center_y()
            .radius(12.)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                if let Some(dv) =
                    s.kb.tab_by_id_mut(&id)
                        .and_then(|tab| tab.data_view.as_mut())
                {
                    dv.filter_text.replace_text("");
                    s.kb_board_search_changed(&id);
                    tx.instant();
                }
            })
            .child(
                icon(&icons::SEARCH, 11.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(word.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .min_w(0.)
                    .shrink(),
            )
            .child(
                icon(&icons::CLOSE, 10.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            ),
    ))
}

fn layout_switcher(
    tab: &KbTabState,
    current: KbViewLayout,
    pane: usize,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let key = if pane == 0 {
        "kb-dv-layout".to_owned()
    } else {
        format!("kb-dv-layout-p{pane}")
    };
    let mut strip = row()
        .key(key.clone())
        .role("tablist")
        .label("视图布局")
        .gap(2.)
        .center_y();
    for (i, (name, layout)) in [
        ("表格", KbViewLayout::Table),
        ("卡片", KbViewLayout::Card),
        ("看板", KbViewLayout::Board),
    ]
    .into_iter()
    .enumerate()
    {
        let id = tab.id.clone();
        let selected = current == layout;
        let color = if selected {
            t.text_primary
        } else {
            t.text_secondary
        };
        let item = row()
            .key(format!("{key}-{i}"))
            .role("tab")
            .checked(selected)
            .label(name)
            .h(super::chrome::CONTROL_HEIGHT)
            .px(9.)
            .gap(5.)
            .center_y()
            .children((width >= 750.).then(|| {
                icon(super::chrome::view_icon(layout), 13.)
                    .color(color)
                    .a11y_hidden()
            }))
            .child(text(name).font(t.ty_caption).color(color))
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                if !selected {
                    s.kb_data_view_set_layout(&id, layout);
                }
            });
        strip = strip.child(super::chrome::control(item, selected, t));
    }
    strip
}

fn view_menu_button(
    key: &str,
    label: &str,
    glyph: &'static rune::Icon,
    open: bool,
    marked: bool,
    compact: bool,
    t: &PigcodeTheme,
) -> El {
    let color = if open || marked {
        t.text_primary
    } else {
        t.text_secondary
    };
    let name = format!("{label}数据视图");
    super::chrome::control(
        row()
            .key(key.to_owned())
            .role("button")
            .label(name.clone())
            .help(name)
            .h(super::chrome::CONTROL_HEIGHT)
            .px(7.)
            .gap(5.)
            .center_y()
            .child(icon(glyph, 13.).color(color).a11y_hidden())
            .children((!compact).then(|| text(label.to_owned()).font(t.ty_caption).color(color)))
            .children(marked.then(|| {
                el().size(5., 5.)
                    .radius(2.5)
                    .fill(t.text_primary)
                    .a11y_hidden()
            })),
        open,
        t,
    )
}

fn view_setting_actions(
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    pane: usize,
    t: &PigcodeTheme,
) -> Option<El> {
    if !matches!(
        tab.kind,
        super::state::KbTabKind::DataView { slug: Some(_) }
    ) {
        return None;
    }
    if dv.saving_definition {
        return Some(text("保存视图中…").font(t.ty_small).color(t.text_muted));
    }
    if dv.view == dv.saved_definition && dv.definition_error.is_none() {
        return None;
    }
    let save = tab.id.clone();
    let reset = tab.id.clone();
    Some(
        row()
            .key(format!("kb-dv-view-actions-p{pane}"))
            .gap(2.)
            .center_y()
            .child(
                quiet_text_btn(
                    format!("kb-dv-save-view-p{pane}"),
                    "保存视图",
                    t.text_primary,
                    t,
                    move |s| s.kb_save_view_settings(&save),
                )
                .help("保存布局、类型和排序。关键词仅用于当前筛选。"),
            )
            .child(
                quiet_text_btn(
                    format!("kb-dv-reset-view-p{pane}"),
                    "还原",
                    t.text_secondary,
                    t,
                    move |s| s.kb_reset_view_settings(&reset),
                )
                .help("还原为库中保存的视图，保留当前关键词"),
            ),
    )
}

fn view_write_notice(
    tab: &KbTabState,
    pane: usize,
    fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
) -> Option<El> {
    let error = tab.save_error.as_deref()?;
    let patch = tab.data_view.as_ref()?.patches.front()?;
    let retry = tab.id.clone();
    let discard = retry.clone();
    let value = super::properties::display_value(&patch.value);
    let name = filename_stem_from_rel_path(&patch.path);
    let field = column_display_label(&patch.key, fields);
    let message = format!("「{name}」的{field}未保存 · {value}");
    Some(
        row()
            .key(format!("kb-view-write-error-{pane}"))
            .w_full()
            .px(12.)
            .py(6.)
            .gap(6.)
            .flex_wrap()
            .center_y()
            .child(
                text(message)
                    .help(error.to_owned())
                    .font(t.ty_caption)
                    .color(t.danger)
                    .grow(1.)
                    .shrink()
                    .min_w(130.)
                    .truncate(),
            )
            .child(
                quiet_text_btn(
                    format!("kb-view-copy-write-{pane}"),
                    "复制修改",
                    t.text_secondary,
                    t,
                    |_| {},
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.copy(value.clone());
                    s.show_toast("已复制这项修改");
                }),
            )
            .child(quiet_text_btn(
                format!("kb-view-retry-write-{pane}"),
                "重试",
                t.text_primary,
                t,
                move |s| s.kb_resolve_view_error(&retry, false),
            ))
            .child(quiet_text_btn(
                format!("kb-view-discard-write-{pane}"),
                "放弃这项",
                t.danger,
                t,
                move |s| s.kb_resolve_view_error(&discard, true),
            )),
    )
}

// ============================================================================
// Layout 1: Table (`表格`) — virtualized rows (1,000+ smooth) + inline editing
// ============================================================================

const TABLE_PADDING: f32 = 16.;
const TABLE_GAP: f32 = 12.;

// Compute once per view, before virtualization. In a horizontal scroll
// container, intrinsic sizing would let the longest filename push even
// a five-column table off screen. Use the same measurements for every row.
fn table_columns(
    keys: Vec<String>,
    fields: &BTreeMap<String, KbFieldDef>,
    pane_width: f32,
) -> (Vec<(String, f32)>, f32) {
    let chrome = 2. * TABLE_PADDING + TABLE_GAP * keys.len().saturating_sub(1) as f32;
    let mut columns: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let width = if key == "$title" {
                0.
            } else {
                column_width(&key, fields)
            };
            (key, width)
        })
        .collect();
    let titles = columns.iter().filter(|(key, _)| key == "$title").count() as f32;
    let preferred = columns.iter().map(|(_, w)| *w).sum::<f32>();
    let ratio = ((pane_width - chrome - 208. * titles) / preferred.max(1.)).clamp(0.76, 1.);
    let mut total = chrome;
    for (key, width) in &mut columns {
        if key != "$title" {
            let minimum = if matches!(key.as_str(), "$updated_at" | "$created_at") {
                80.
            } else {
                64.
            };
            *width = (*width * ratio).floor().max(minimum);
            total += *width;
        }
    }
    let title_width = ((pane_width - total) / titles.max(1.)).floor().max(172.);
    for (key, width) in &mut columns {
        if key == "$title" {
            *width = title_width;
            total += title_width;
        }
    }
    (columns, total.max(pane_width))
}

fn build_table_layout(
    pane_width: f32,
    pane_idx: usize,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    schema_fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
) -> (El, usize) {
    let Some(res) = dv.result.as_ref() else {
        return (empty_view_placeholder("暂无匹配笔记", t), 0);
    };
    // Filter just once per frame. The key and row builders run for every
    // visible row, so neither of them may scan the whole result set.
    let query = dv.filter_text.text.trim().to_lowercase();
    let filtered_rows = std::rc::Rc::new(
        res.rows
            .iter()
            .enumerate()
            .filter_map(|(index, r)| matches_text(r, &query).then_some(index))
            .collect::<Vec<_>>(),
    );
    let key_indices = filtered_rows.clone();
    if filtered_rows.is_empty() {
        return (empty_view_placeholder("没有符合筛选条件的笔记", t), 0);
    }

    let columns: Vec<String> = if !res.columns.is_empty() {
        res.columns.clone()
    } else if !dv.view.columns.is_empty() {
        dv.view.columns.clone()
    } else {
        vec![
            "$title".into(),
            "status".into(),
            "$folder".into(),
            "$updated_at".into(),
        ]
    };

    let cursor = t.interactive_cursor();
    let tab_id = tab.id.clone();

    let (columns, table_width) = table_columns(columns, schema_fields, pane_width);
    // Header row (clickable column headers toggle asc/desc sort)
    let mut header = row()
        .key(format!("kb-dv-table-head-p{pane_idx}"))
        .w_full()
        .h(32.0)
        .px(TABLE_PADDING)
        .gap(TABLE_GAP)
        .center_y();

    for (col_key, width) in &columns {
        let label = column_display_label(col_key, schema_fields);
        let sort_dir = dv
            .view
            .sort
            .first()
            .filter(|r| r.field == *col_key)
            .map(|r| r.dir);
        let sort_indicator = match sort_dir {
            Some(KbSortDirection::Asc) => " ↑",
            Some(KbSortDirection::Desc) => " ↓",
            None => "",
        };
        let tid_sort = tab_id.clone();
        let ck_sort = col_key.clone();

        let cell = instant_interactive(
            row()
                .w(*width)
                .key(format!("kb-dv-th-p{pane_idx}-{col_key}"))
                .role("button")
                .label(format!("按 {label} 排序"))
                .cursor(cursor)
                .h(26.0)
                .px(4.0)
                .radius(5.0)
                .center_y()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.kb_data_view_toggle_sort(&tid_sort, &ck_sort);
                })
                .child(
                    text(format!("{label}{sort_indicator}"))
                        .font(t.ty_small)
                        .color(if sort_dir.is_some() {
                            t.text_primary
                        } else {
                            t.text_muted
                        })
                        .truncate(),
                ),
        );
        header = header.child(cell);
    }

    // Virtualized hairline rows (handles 1,000+ notes with zero layout lag!)
    let row_count = filtered_rows.len();
    let t_row = t.clone();
    let tid_rows = tab_id.clone();
    let fields_for_rows = schema_fields.clone();
    let query_text = dv.filter_text.text.clone();
    let rows_version = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        row_count.hash(&mut h);
        for (key, width) in &columns {
            key.hash(&mut h);
            width.to_bits().hash(&mut h);
        }
        query_text.hash(&mut h);
        dv.editing_cell
            .as_ref()
            .map(|e| (&e.rel_path, &e.col_key))
            .hash(&mut h);
        dv.query_generation.hash(&mut h);
        for index in filtered_rows.iter() {
            let row = &res.rows[*index];
            row.note.rel_path.hash(&mut h);
            row.note.revision.hash(&mut h);
        }
        h.finish()
    };

    let rows_list = col()
        .key(format!("kb-dv-table-scroll-p{pane_idx}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key(format!("kb-dv-table-body-p{pane_idx}"))
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    row_count,
                    38.0,
                    move |s: &DesktopState, i| {
                        let key =
                            s.kb.tab_by_id(&tid_rows)
                                .and_then(|tb| tb.data_view.as_ref())
                                .and_then(|d| d.result.as_ref())
                                .and_then(|r| r.rows.get(*key_indices.get(i)?))
                                .map(|row| row.note.rel_path.clone())
                                .unwrap_or_else(|| i.to_string());
                        Cow::Owned(format!("kb-dv-row-p{pane_idx}-{key}"))
                    },
                    move |s: &DesktopState, i| {
                        let Some(tb) = s.kb.tab_by_id(&tab_id) else {
                            return el().h(38.0).w_full();
                        };
                        let Some(d) = tb.data_view.as_ref() else {
                            return el().h(38.0).w_full();
                        };
                        let Some(r) = d.result.as_ref() else {
                            return el().h(38.0).w_full();
                        };
                        let Some(row_data) = filtered_rows.get(i).and_then(|pos| r.rows.get(*pos))
                        else {
                            return el().h(38.0).w_full();
                        };
                        build_table_row_el(
                            pane_idx,
                            tb,
                            d,
                            row_data,
                            &columns,
                            &fields_for_rows,
                            &t_row,
                        )
                    },
                )
                .virtual_rows_version(rows_version)
                .virtual_overscan(1.0, 0.5),
        );

    let table = row()
        .key(format!("kb-dv-table-p{pane_idx}"))
        .w_full()
        .grow(1.)
        .shrink()
        .min_w(0.)
        .min_h(0.)
        .scroll_x()
        .scroll_edge_fade(12.)
        .child(
            col()
                .w(table_width)
                .h_full()
                .child(header)
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(rows_list),
        );
    (table, row_count)
}

fn build_table_row_el(
    pane_idx: usize,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    row_data: &KbViewRow,
    columns: &[(String, f32)],
    schema_fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
) -> El {
    let mut r = row()
        .w_full()
        .h(37.5)
        .px(TABLE_PADDING)
        .gap(TABLE_GAP)
        .center_y();

    for (col_key, width) in columns {
        let cell = build_table_cell_el(
            pane_idx,
            tab,
            dv,
            row_data,
            col_key,
            schema_fields,
            *width,
            t,
        );
        r = r.child(cell);
    }

    col()
        .w_full()
        .child(r)
        .child(hairline(t.hairline).w_full().a11y_hidden())
}

#[allow(clippy::too_many_arguments)]
fn build_table_cell_el(
    pane_idx: usize,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    row_data: &KbViewRow,
    col_key: &str,
    schema_fields: &BTreeMap<String, KbFieldDef>,
    w: f32,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let prefix = if pane_idx == 0 {
        "kb-dv-cell"
    } else {
        "kb-dv-cell-p1"
    };
    let rel_path = row_data.note.rel_path.clone();
    let rev = row_data.note.revision;
    let host_id = tab.host_id.clone();
    let kb_id = tab.kb_id.clone();
    let tab_id = tab.id.clone();

    if col_key == "$title" {
        let title = filename_stem_from_rel_path(&rel_path);
        let rel_open = rel_path.clone();
        return instant_interactive(
            row()
                .key(format!("{prefix}-title-{rel_path}"))
                .role("button")
                .label(format!("打开笔记 {title}"))
                .cursor(cursor)
                .w(w)
                .h(28.0)
                .px(4.0)
                .gap(6.0)
                .radius(5.0)
                .center_y()
                .hover(t.hover)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    let pane_idx = s.kb_click_pane(pane_idx, tx);
                    s.kb_open_note(
                        host_id.clone(),
                        kb_id.clone(),
                        rel_open.clone(),
                        pane_idx,
                        false,
                        None,
                    );
                })
                .child(
                    icon(&icons::FILE_TEXT, 12.5)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(title)
                        .help_when_truncated(rel_path)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    let val = row_data.values.get(col_key);

    // Computed meta columns (`$folder`, `$updated_at`, `$tags`, `$backlinks`, etc.) are read-only.
    if col_key.starts_with('$') {
        let display = match col_key {
            "$updated_at" => format_relative_timestamp(&row_data.note.updated_at),
            "$folder" => {
                if row_data.note.folder.is_empty() {
                    "—".into()
                } else {
                    row_data.note.folder.clone()
                }
            }
            "$tags" => {
                if row_data.note.tags.is_empty() {
                    "—".into()
                } else {
                    row_data
                        .note
                        .tags
                        .iter()
                        .map(|tg| format!("#{}", tg.trim_start_matches('#')))
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            }
            "$backlinks" => row_data.note.backlink_count.to_string(),
            _ => val.map_or_else(|| "—".into(), format_cell_value),
        };
        return el().w(w).px(4.0).center_y().child(
            text(display.clone())
                .help_when_truncated(display)
                .font(t.ty_small)
                .color(t.text_secondary)
                .shrink()
                .min_w(0.)
                .truncate(),
        );
    }

    let field_def = schema_fields.get(col_key);
    let column_name = column_display_label(col_key, schema_fields);
    let field_kind = field_def.map(|f| f.kind).or(match val {
        Some(Value::Bool(_)) => Some(KbFieldKind::Boolean),
        Some(Value::Number(_)) => Some(KbFieldKind::Number),
        _ => Some(KbFieldKind::Text),
    });

    // 1. Boolean -> 1-click inline checkbox
    if field_kind == Some(KbFieldKind::Boolean) {
        let checked = val.and_then(Value::as_bool).unwrap_or(false);
        let col_owned = col_key.to_owned();
        return row().w(w).px(4.0).center_y().child(instant_interactive(
            el().key(format!("{prefix}-bool-{rel_path}-{col_key}"))
                .role("checkbox")
                .label(format!("切换字段 {column_name}"))
                .checked(checked)
                .cursor(cursor)
                .size(18.0, 18.0)
                .radius(4.0)
                .center()
                .fill(if checked {
                    t.primary_bg
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    0.75,
                    if checked {
                        t.primary_bg
                    } else {
                        t.control_border
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    s.kb_data_view_patch_property(
                        &tab_id,
                        &kb_id,
                        rel_path.clone(),
                        rev,
                        col_owned.clone(),
                        Value::Bool(!checked),
                    );
                })
                .children(
                    checked.then(|| icon(&icons::CHECK, 11.0).color(t.primary_fg).a11y_hidden()),
                ),
        ));
    }

    // 2. Select -> click opens anchored option picker popover
    if let Some(fdef) = field_def
        && fdef.kind == KbFieldKind::Select
        && !fdef.options.is_empty()
    {
        let current_val = val.and_then(Value::as_str).unwrap_or("");
        let display = fdef
            .options
            .iter()
            .find(|o| o.value == current_val)
            .map(|o| o.label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if current_val.is_empty() {
                    "—".into()
                } else {
                    current_val.to_owned()
                }
            });
        let cell_key = format!("{prefix}-sel-{rel_path}-{col_key}");
        let anchor = cell_key.clone();
        let opts: Vec<(String, String)> = fdef
            .options
            .iter()
            .map(|o| (o.value.clone(), o.label.clone()))
            .collect();
        let col_owned = col_key.to_owned();

        return instant_interactive(
            row()
                .key(cell_key)
                .role("button")
                .label(format!("编辑字段 {column_name}：{display}"))
                .cursor(cursor)
                .w(w)
                .h(26.0)
                .px(6.0)
                .gap(4.0)
                .radius(6.0)
                .center_y()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    if s.kb_commit_view_cell(&tab_id)
                        && let Some(tb) = s.kb.tab_by_id_mut(&tab_id)
                        && let Some(d) = tb.data_view.as_mut()
                    {
                        d.select_popover = Some(KbDataViewSelectPopover {
                            rel_path: rel_path.clone(),
                            revision: rev,
                            col_key: col_owned.clone(),
                            anchor_key: anchor.clone(),
                            options: opts.clone(),
                        });
                    }
                })
                .child(
                    text(display)
                        .font(t.ty_small)
                        .color(if current_val.is_empty() {
                            t.text_muted
                        } else {
                            t.text_primary
                        })
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    icon(&icons::CHEVRON_DOWN, 9.5)
                        .color(t.text_muted)
                        .a11y_hidden(),
                ),
        );
    }

    // 3. Text / Number / Date -> click opens inline `text_input` (Enter commits via `kb.note.update`)
    let is_editing = dv
        .editing_cell
        .as_ref()
        .is_some_and(|e| e.rel_path == rel_path && e.col_key == col_key);
    if is_editing && let Some(ce) = &dv.editing_cell {
        let tid_edit = tab_id.clone();
        let tid_key = tab_id.clone();
        let tid_blur = tab_id.clone();
        let blur_path = rel_path.clone();
        let blur_column = col_key.to_owned();
        let input_key = format!("{prefix}-input-{rel_path}-{col_key}");
        let edit_path = rel_path.clone();
        let edit_column = col_key.to_owned();
        return el()
            .key(format!("{prefix}-edit-{rel_path}-{col_key}"))
            .w(w)
            .h(26.0)
            .px(6.0)
            .radius(5.0)
            .fill(t.field_bg)
            .border(0.5, t.control_border)
            .center_y()
            .child(
                text_input(&ce.edit, t.ty_small)
                    .key(input_key.clone())
                    .label(format!("编辑{column_name}"))
                    .help("回车或单击其他位置保存，Esc 取消")
                    .on_mount(move |_: &mut DesktopState, tx| tx.focus(input_key.clone(), false))
                    .single_line()
                    .w_full()
                    .color(t.text_primary)
                    .caret(t.text_primary, t.selection_bg)
                    .on_edit(edit_access(move |s: &mut DesktopState| {
                        if let Some(idx) = s.kb.tabs.iter().position(|tb| tb.id == tid_edit)
                            && let Some(d) = s.kb.tabs[idx].data_view.as_mut()
                            && let Some(ed) = d.editing_cell.as_mut()
                            && ed.rel_path == edit_path
                            && ed.col_key == edit_column
                        {
                            &mut ed.edit
                        } else {
                            &mut s.kb.fallback_edit
                        }
                    }))
                    .on_focus_change(move |s: &mut DesktopState, focused: bool, _tx: &mut Tx| {
                        if focused {
                            return;
                        }
                        // A stale blur may arrive after the next cell already has focus.
                        if s.kb
                            .tab_by_id(&tid_blur)
                            .and_then(|tab| tab.data_view.as_ref())
                            .and_then(|dv| dv.editing_cell.as_ref())
                            .is_some_and(|c| c.rel_path == blur_path && c.col_key == blur_column)
                        {
                            s.kb_commit_view_cell(&tid_blur);
                        }
                    })
                    .on_input_key(move |s: &mut DesktopState, ev, _tx: &mut Tx| {
                        if s.kb
                            .tab_by_id(&tid_key)
                            .and_then(|t| t.data_view.as_ref())
                            .and_then(|dv| dv.editing_cell.as_ref())
                            .is_some_and(|c| c.edit.preedit().is_some())
                        {
                            return false;
                        }
                        match ev.key {
                            Key::Enter | Key::Tab => {
                                s.kb_commit_view_cell(&tid_key);
                                true
                            }
                            Key::Escape => {
                                s.kb_cancel_view_cell(&tid_key);
                                true
                            }
                            _ => false,
                        }
                    }),
            );
    }

    let raw_str = val.map_or_else(String::new, super::properties::display_value);
    let display = if raw_str.is_empty() {
        "—".into()
    } else {
        raw_str.clone()
    };
    let col_owned = col_key.to_owned();
    let field = field_def.cloned();
    let original = val.cloned();
    instant_interactive(
        row()
            .key(format!("{prefix}-{rel_path}-{col_key}"))
            .role("button")
            .label(format!("编辑字段 {column_name}：{display}"))
            .cursor(cursor)
            .w(w)
            .h(26.0)
            .px(6.0)
            .radius(5.0)
            .center_y()
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| {
                if s.kb_commit_view_cell(&tab_id)
                    && let Some(tb) = s.kb.tab_by_id_mut(&tab_id)
                    && let Some(d) = tb.data_view.as_mut()
                {
                    let mut edit = TextEdit::default();
                    edit.replace_text(raw_str.clone());
                    edit.set_caret(edit.text.len());
                    edit.focused = true;
                    d.select_popover = None;
                    d.editing_cell = Some(KbDataViewCellEdit {
                        field: field.clone(),
                        original: original.clone(),
                        rel_path: rel_path.clone(),
                        revision: rev,
                        col_key: col_owned.clone(),
                        edit,
                    });
                }
            })
            .child(
                text(display.clone())
                    .help_when_truncated(display)
                    .font(t.ty_small)
                    .shrink()
                    .min_w(0.)
                    .color(if val.is_none() {
                        t.text_muted
                    } else {
                        t.text_secondary
                    })
                    .truncate(),
            ),
    )
}

// ============================================================================
// Layout 2: Card (`卡片`) — calm hairline responsive grid
// ============================================================================

fn build_card_layout(
    pane_idx: usize,
    pane_width: f32,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    schema_fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
) -> (El, usize) {
    let Some(res) = dv.result.as_ref() else {
        return (empty_view_placeholder("暂无匹配笔记", t), 0);
    };
    let filtered = filter_rows_by_text(&res.rows, &dv.filter_text.text);
    if filtered.is_empty() {
        return (empty_view_placeholder("没有符合筛选条件的笔记", t), 0);
    }

    let cursor = t.interactive_cursor();
    // Use the editor pane, not the whole window. An open inspector or
    // a split editor should leave enough room to read the title.
    let cols_per_row = (((pane_width - 20.) / 258.).floor() as usize).clamp(1, 4);
    let mut grid = col()
        .key(format!("kb-dv-cards-p{pane_idx}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(16.)
        .py(16.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (chunk_idx, chunk) in filtered.chunks(cols_per_row).enumerate() {
        let mut r = row()
            .key(format!("kb-dv-card-row-p{pane_idx}-{chunk_idx}"))
            .w_full()
            .gap(12.0);
        for row_data in chunk {
            let rel_path = row_data.note.rel_path.clone();
            let title = filename_stem_from_rel_path(&rel_path);
            let hid = tab.host_id.clone();
            let kid = tab.kb_id.clone();
            let rel_open = rel_path.clone();

            let meta_line = if row_data.note.folder.is_empty() {
                format_relative_timestamp(&row_data.note.updated_at)
            } else {
                format!(
                    "{} · {}",
                    row_data.note.folder,
                    format_relative_timestamp(&row_data.note.updated_at)
                )
            };

            let mut chips: Vec<(String, bool)> = Vec::new();
            for (k, v) in &row_data.values {
                if k.starts_with('$')
                    || matches!(
                        k.as_str(),
                        "id" | "title" | "type" | "tags" | "created_at" | "updated_at"
                    )
                {
                    continue;
                }
                let formatted = format_cell_value_with_schema(k, v, schema_fields);
                if !formatted.is_empty() {
                    let label = column_display_label(k, schema_fields);
                    chips.push((
                        if label == *k || k == "status" {
                            formatted
                        } else {
                            format!("{label} {formatted}")
                        },
                        false,
                    ));
                }
            }
            for tg in &row_data.note.tags {
                let clean = tg.trim().trim_start_matches('#');
                if !clean.is_empty() {
                    chips.push((format!("#{clean}"), true));
                }
            }

            let mut props_row = row().w_full().gap(5.0).flex_wrap().center_y();
            let max_visible_chips = 4usize;
            let overflow_count = chips.len().saturating_sub(max_visible_chips);
            for (label_txt, is_tag) in chips.into_iter().take(max_visible_chips) {
                props_row = props_row.child(
                    el().px(6.0)
                        .py(2.0)
                        .max_w(132.0)
                        .radius(5.)
                        .fill(if is_tag {
                            Color::TRANSPARENT
                        } else {
                            t.field_bg
                        })
                        .child(
                            text(label_txt)
                                .font(t.ty_small)
                                .color(t.text_secondary)
                                .truncate(),
                        ),
                );
            }
            if overflow_count > 0 {
                props_row = props_row.child(
                    el().px(6.0).py(2.0).radius(4.0).fill(t.field_bg).child(
                        text(format!("+{overflow_count}"))
                            .font(t.ty_small)
                            .color(t.text_muted),
                    ),
                );
            }

            r = r.child(instant_interactive(
                col()
                    .key(format!("kb-dv-card-p{pane_idx}-{rel_path}"))
                    .role("button")
                    .label(format!("打开笔记卡片 {title}"))
                    .description(rel_path.clone())
                    .cursor(cursor)
                    .w(0.)
                    .grow(1.)
                    .shrink()
                    .min_w(0.0)
                    .min_h(112.)
                    .padding(14.0)
                    .gap(8.0)
                    .radius(8.0)
                    .clip_rounded(8.0)
                    .fill(t.content_bg)
                    .border(0.5, t.hairline)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        tx.instant();
                        let pane_idx = s.kb_click_pane(pane_idx, tx);
                        s.kb_open_note(
                            hid.clone(),
                            kid.clone(),
                            rel_open.clone(),
                            pane_idx,
                            false,
                            None,
                        );
                    })
                    .child(
                        text(title)
                            .key(format!("kb-card-title-{pane_idx}-{rel_path}"))
                            .help_when_truncated(rel_path.clone())
                            .w_full()
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .wrap_anywhere()
                            .max_lines(2),
                    )
                    .child(
                        text(meta_line)
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .truncate(),
                    )
                    .child(el().grow(1.))
                    .child(props_row),
            ));
        }
        // Pad short final row so cards maintain even column widths
        for pad in chunk.len()..cols_per_row {
            r = r.child(
                el().key(format!("kb-dv-card-pad-{chunk_idx}-{pad}"))
                    .w(0.)
                    .grow(1.)
                    .shrink()
                    .min_w(0.0),
            );
        }
        grid = grid.child(r);
    }

    (grid, filtered.len())
}

// ============================================================================
// Layout 3: Board (`看板`) — grouped columns + 1-click live property move!
// ============================================================================

fn build_board_layout(
    pane_idx: usize,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    schema_fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> (El, usize) {
    let Some(res) = dv.result.as_ref() else {
        return (empty_view_placeholder("暂无看板数据", t), 0);
    };
    let group_field = dv.board_group_field().to_owned();

    // Build ordered columns (merge authoritative Host groups with any empty Select schema options so
    // users can move cards to empty stages too!).
    let mut columns: Vec<Cow<'_, KbViewGroup>> = if !res.groups.is_empty() {
        res.groups.iter().map(Cow::Borrowed).collect()
    } else {
        group_rows_locally(&res.rows, &group_field, schema_fields)
            .into_iter()
            .map(Cow::Owned)
            .collect()
    };
    if let Some(fdef) = schema_fields.get(&group_field) {
        for opt in &fdef.options {
            if !columns
                .iter()
                .any(|g| g.key.as_deref() == Some(opt.value.as_str()))
            {
                columns.push(Cow::Owned(KbViewGroup {
                    key: Some(opt.value.clone()),
                    label: opt.label.clone(),
                    total_count: 0,
                    rows: Vec::new(),
                }));
            }
        }
    }
    if group_field == "$folder" && !columns.is_empty() && !columns.iter().any(|c| c.key.is_none()) {
        columns.push(Cow::Owned(KbViewGroup {
            key: None,
            label: "根目录".into(),
            total_count: 0,
            rows: Vec::new(),
        }));
    }
    if columns.is_empty() {
        return (
            empty_view_placeholder("暂无分组列，请先在笔记中设置状态或文件夹", t),
            0,
        );
    }

    let column_choices: Vec<(Option<String>, String)> = columns
        .iter()
        .map(|g| (g.key.clone(), g.label.clone()))
        .collect();

    if let Some((rel, rev, cur_key, anchor)) = &dv.board_move_menu {
        mount_board_move_popover(
            &tab.id,
            &tab.kb_id,
            &group_field,
            rel,
            *rev,
            cur_key.as_deref(),
            &column_choices,
            anchor,
            t,
            layer,
        );
    }

    let remote = dv.board.source_count.is_some();
    if let Some(drag) = &dv.board_drag {
        layer.push(drag.preview(pane_idx, t));
    }
    let mut board_row = row()
        .key(format!("kb-dv-board-p{pane_idx}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(16.0)
        .py(14.0)
        .gap(12.0)
        .scroll_x()
        .scroll_drag_auto_scroll(rune::DragAutoScroll::new(40., 620.).on_pointer_drag(true));

    let mut visible = 0;
    for (col_idx, grp) in columns.iter().enumerate() {
        let count = if remote {
            grp.total_count as usize
        } else {
            filter_rows_by_text(&grp.rows, &dv.filter_text.text).len()
        };
        visible += count;
        let color_key = schema_fields
            .get(&group_field)
            .and_then(|field| {
                field
                    .options
                    .iter()
                    .find(|o| Some(o.value.as_str()) == grp.key.as_deref())
            })
            .and_then(|opt| opt.color.as_deref());
        let color = match color_key {
            Some("green" | "emerald" | "teal") => t.success,
            Some("orange" | "amber" | "yellow") => t.warning,
            Some("rose" | "red") => t.danger,
            _ => t.text_muted,
        };
        let col_header = row()
            .w_full()
            .h(32.0)
            .px(4.0)
            .gap(6.0)
            .center_y()
            .child(el().size(7., 7.).radius(3.5).fill(color).a11y_hidden())
            .child(
                text(grp.label.clone())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0),
            )
            .child(
                text(count.to_string())
                    .key(format!("kb-board-count-{pane_idx}-{col_idx}"))
                    .font(t.ty_small)
                    .color(t.text_muted),
            );

        let mut cards_col = col()
            .key(format!("kb-dv-board-list-p{pane_idx}-{col_idx}"))
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .pt(8.0)
            .gap(8.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        if remote && col_idx < res.groups.len() {
            let count = grp.rows.len();
            let more = dv.board.columns.contains_key(&grp.key);
            let tab_id = tab.id.clone();
            let lookup = tab_id.clone();
            let tid = tab.id.clone();
            let theme = t.clone();
            let fields = schema_fields.clone();
            let key = grp.key.clone();
            let version = dv.query_generation;
            let tail = key.clone();
            let slot = col()
                .key(format!("kb-dv-board-content-p{pane_idx}-{col_idx}"))
                .w_full()
                .growth(GrowthSpec::default())
                .gap(8.)
                .virtual_rows(
                    count + usize::from(more),
                    86.,
                    move |s: &DesktopState, i| {
                        let name =
                            s.kb.tab_by_id(&lookup)
                                .and_then(|t| t.data_view.as_ref())
                                .and_then(|d| d.result.as_ref())
                                .and_then(|data| data.groups.get(col_idx))
                                .and_then(|g| g.rows.get(i))
                                .map_or("more", |row| row.note.note_key.as_str());
                        Cow::Owned(format!("kb-dv-lane-{pane_idx}-{col_idx}-{name}"))
                    },
                    move |s: &DesktopState, i| {
                        let Some(t) = s.kb.tab_by_id(&tab_id) else {
                            return el();
                        };
                        let Some(d) = t
                            .data_view
                            .as_ref()
                            .filter(|d| d.query_generation == version)
                        else {
                            return el();
                        };
                        if i == count {
                            let Some(next) = d.board.columns.get(&tail) else {
                                return el();
                            };
                            let label = if next.loading {
                                "正在加载…"
                            } else if next.stale {
                                "内容有变动，刷新看板"
                            } else if next.error.is_some() {
                                "加载失败，重试本列"
                            } else {
                                "加载更多"
                            };
                            let target = tail.clone();
                            let id = tab_id.clone();
                            return row().w_full().center().py(4.).child(pill_secondary_btn(
                                format!("kb-board-more-{pane_idx}-{col_idx}"),
                                label,
                                None,
                                false,
                                &theme,
                                move |s| {
                                    s.kb_board_more(&id, &target, version, true);
                                },
                            ));
                        }
                        let Some(g) = d.result.as_ref().and_then(|r| r.groups.get(col_idx)) else {
                            return el();
                        };
                        let Some(item) = g.rows.get(i) else {
                            return el();
                        };
                        el().w_full()
                            .child(board_card(pane_idx, t, d, item, &g.key, &fields, &theme))
                    },
                )
                .virtual_rows_version((version, count, more))
                .virtual_overscan(0.4, 0.15)
                .on_visible_rows(move |s: &mut DesktopState, range| {
                    more && range.start > 0
                        && range.end + 2 >= count
                        && s.kb_board_more(&tid, &key, version, false)
                });
            cards_col = cards_col.child(slot);
        } else {
            for row_data in filter_rows_by_text(&grp.rows, &dv.filter_text.text) {
                cards_col = cards_col.child(board_card(
                    pane_idx,
                    tab,
                    dv,
                    row_data,
                    &grp.key,
                    schema_fields,
                    t,
                ));
            }
        }
        let highlighted = dv
            .board_drag
            .as_ref()
            .and_then(|d| d.target.as_ref())
            .is_some_and(|dest| dest.key == grp.key);
        board_row = board_row.child(
            col()
                .key(format!("kb-dv-board-col-p{pane_idx}-{col_idx}"))
                .on_press(move |s: &mut DesktopState| s.kb.active_pane = pane_idx)
                .data(super::board_drag::Column {
                    tab_id: tab.id.clone(),
                    key: grp.key.clone(),
                    label: grp.label.clone(),
                })
                .border(
                    1.,
                    if highlighted {
                        t.focus_border
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .w(264.0)
                .grow(1.0)
                .shrink()
                .max_w(360.)
                .min_w(188.0)
                .h_full()
                .padding(8.0)
                .radius(8.0)
                .fill(if highlighted {
                    t.selected
                } else {
                    t.field_bg.alpha(if t.dark { 0.45 } else { 0.55 })
                })
                .child(col_header)
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(cards_col),
        );
    }

    (board_row, visible)
}

fn board_card(
    pane_idx: usize,
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    row_data: &KbViewRow,
    group: &Option<String>,
    schema_fields: &BTreeMap<String, KbFieldDef>,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let group_field = dv.board_group_field();
    let rel_path = row_data.note.rel_path.clone();
    let rev = row_data.note.revision;
    let title = filename_stem_from_rel_path(&rel_path);
    let hid = tab.host_id.clone();
    let kid = tab.kb_id.clone();
    let rel_open = rel_path.clone();
    let tid_mv = tab.id.clone();
    let move_key = format!("kb-dv-board-move-p{pane_idx}-{rel_path}");
    let move_anchor = move_key.clone();
    let cur_key = group.clone();

    let source = super::board_drag::Card {
        pane: pane_idx,
        tab_id: tab.id.clone(),
        path: rel_path.clone(),
        revision: rev,
        field: group_field.to_owned(),
        origin: cur_key.clone(),
    };
    let moving = dv
        .board_drag
        .as_ref()
        .is_some_and(|drag| drag.path == rel_path);
    let mut card = col()
        .opacity(if moving { 0.50 } else { 1. })
        .key(format!("kb-dv-board-card-p{pane_idx}-{rel_path}"))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(9.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline);

    let top_row = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(instant_interactive(
            el().key(format!("kb-dv-board-open-p{pane_idx}-{rel_path}"))
                .role("button")
                .label(format!("打开看板卡片 {title}"))
                .help(format!("{title} · 单击打开，拖到其他分组可移动"))
                .cursor(cursor)
                .w(0.)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    let pane_idx = s.kb_click_pane(pane_idx, tx);
                    s.kb_open_note(
                        hid.clone(),
                        kid.clone(),
                        rel_open.clone(),
                        pane_idx,
                        false,
                        None,
                    );
                })
                .child(
                    text(title.clone())
                        .w_full()
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .wrap_anywhere()
                        .max_lines(3),
                ),
        ))
        .child(instant_interactive(
            el().key(move_key)
                .role("button")
                .label(format!("移动 {title} 到其他分组列"))
                .help("移动到其他分组")
                .cursor(cursor)
                .size(24.0, 24.0)
                .radius(4.0)
                .center()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid_mv)
                        && let Some(d) = tb.data_view.as_mut()
                    {
                        d.board_move_menu =
                            Some((rel_path.clone(), rev, cur_key.clone(), move_anchor.clone()));
                    }
                })
                .child(
                    icon(&icons::CHEVRON_RIGHT, 11.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                ),
        ));

    card = card.child(top_row);
    let details: Vec<String> = dv
        .view
        .columns
        .iter()
        .filter(|k| {
            !k.starts_with('$')
                && !matches!(k.as_str(), "tags" | "type")
                && k.as_str() != group_field
        })
        .filter_map(|k| {
            row_data.values.get(k).filter(|v| !v.is_null()).map(|v| {
                format!(
                    "{} {}",
                    column_display_label(k, schema_fields),
                    format_cell_value_with_schema(k, v, schema_fields)
                )
            })
        })
        .take(2)
        .collect();
    if !details.is_empty() {
        card = card.child(
            text(details.join("   ·   "))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate(),
        );
    }
    if !row_data.note.tags.is_empty() {
        let mut tags_r = row().w_full().gap(4.0).flex_wrap();
        for tg in row_data.note.tags.iter().take(2) {
            tags_r = tags_r.child(
                el().px(5.0).py(1.0).radius(4.0).fill(t.field_bg).child(
                    text(format!("#{}", tg.trim_start_matches('#')))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
            );
        }
        card = card.child(tags_r);
    }
    source.draggable(card)
}

#[allow(clippy::too_many_arguments)]
fn mount_board_move_popover(
    tab_id: &str,
    kb_id: &KbId,
    group_field: &str,
    rel_path: &str,
    revision: u64,
    current_key: Option<&str>,
    columns: &[(Option<String>, String)],
    anchor_key: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let mut menu = col()
        .key("kb-dv-board-move-popover")
        .w(176.0)
        .padding(6.0)
        .gap(2.0)
        .child(
            el().px(8.0)
                .py(3.0)
                .child(text("移动到列").font(t.ty_small).color(t.text_muted)),
        );

    for (idx, (col_key, col_label)) in columns.iter().enumerate() {
        let is_cur = col_key.as_deref() == current_key;
        let tid = tab_id.to_owned();
        let kid = kb_id.clone();
        let gf = group_field.to_owned();
        let rel = rel_path.to_owned();
        let next_val = col_key.clone();
        let mut item = instant_interactive(
            row()
                .key(format!("kb-dv-board-move-opt-{idx}"))
                .role("menuitem")
                .label(format!("移动到 {col_label}"))
                .cursor(cursor)
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .fill(if is_cur {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(d) = tb.data_view.as_mut()
                    {
                        d.board_move_menu = None;
                    }
                    if !is_cur {
                        s.kb_data_view_move_board_card(
                            &tid,
                            &kid,
                            rel.clone(),
                            revision,
                            gf.clone(),
                            next_val.clone(),
                        );
                    }
                })
                .child(
                    text(col_label.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .children(is_cur.then(|| {
                    icon(&icons::CHECK, 11.5)
                        .color(t.text_primary)
                        .a11y_hidden()
                })),
        );
        if !is_cur {
            item = item.hover(t.hover).press(t.selected);
        }
        menu = menu.child(item);
    }

    let tid_scrim = tab_id.to_owned();
    layer.push(
        scrim::<DesktopState>("kb-dv-board-move-scrim", move |s| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_scrim)
                && let Some(d) = tb.data_view.as_mut()
            {
                d.board_move_menu = None;
            }
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = super::chrome::menu(menu, t);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        4.0,
    ));
}

// ============================================================================
// Filter, Sort & Select-Cell Popovers
// ============================================================================

fn mount_dv_filter_popover(
    state: &DesktopState,
    kb_id: &KbId,
    tab_id: &str,
    dv: &KbDataViewTabState,
    trigger_key: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let tid_inp = tab_id.to_owned();
    let change_id = tab_id.to_owned();
    let tid_key = tab_id.to_owned();
    let tid_clear = tab_id.to_owned();
    let types = state
        .kb
        .caches
        .get(kb_id)
        .map(|c| c.note_types.as_slice())
        .unwrap_or(&[]);

    let mut menu = col()
        .key("kb-dv-filter-popover")
        .w(232.0)
        .padding(8.0)
        .gap(8.0)
        .child(
            row()
                .h(28.0)
                .w_full()
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(icon(&icons::SEARCH, 11.5).color(t.text_muted).a11y_hidden())
                .child(
                    text_input(&dv.filter_text, t.ty_small)
                        .key("kb-dv-filter-text-input")
                        .label("按关键词筛选视图")
                        .placeholder("标题、路径、标签或属性…", t.text_muted)
                        .single_line()
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .on_mount(|_: &mut DesktopState, tx| {
                            tx.focus("kb-dv-filter-text-input", false)
                        })
                        .on_input_key(move |s: &mut DesktopState, ev, tx| {
                            if matches!(ev.key, Key::Enter | Key::Escape)
                                && let Some(dv) =
                                    s.kb.tab_by_id_mut(&tid_key)
                                        .and_then(|tab| tab.data_view.as_mut())
                                && dv.filter_text.preedit().is_none()
                            {
                                dv.dismiss_menus();
                                tx.blur();
                                return true;
                            }
                            false
                        })
                        .color(t.text_primary)
                        .caret(t.text_primary, t.selection_bg)
                        .on_input_change(move |s: &mut DesktopState, tx| {
                            s.kb_board_search_changed(&change_id);
                            s.kb_wake_library_refresh(tx);
                        })
                        .on_edit(edit_access(move |s: &mut DesktopState| {
                            if let Some(idx) = s.kb.tabs.iter().position(|tb| tb.id == tid_inp)
                                && let Some(d) = s.kb.tabs[idx].data_view.as_mut()
                            {
                                &mut d.filter_text
                            } else {
                                &mut s.kb.fallback_edit
                            }
                        })),
                )
                .children((!dv.filter_text.text.is_empty()).then(|| {
                    instant_interactive(
                        el().key("kb-dv-filter-clear")
                            .role("button")
                            .label("清空筛选关键词")
                            .help("清空关键词，保留类型条件")
                            .size(20., 20.)
                            .center()
                            .radius(10.)
                            .cursor(t.interactive_cursor())
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                if let Some(dv) =
                                    s.kb.tab_by_id_mut(&tid_clear)
                                        .and_then(|tab| tab.data_view.as_mut())
                                {
                                    dv.filter_text.replace_text("");
                                    s.kb_board_search_changed(&tid_clear);
                                }
                            })
                            .child(icon(&icons::CLOSE, 10.).color(t.text_muted).a11y_hidden()),
                    )
                })),
        );

    if !types.is_empty() {
        menu = menu.child(text("按笔记类型").font(t.ty_small).color(t.text_muted));
        let mut r = row().w_full().gap(4.0).flex_wrap();
        let tid_all = tab_id.to_owned();
        let all_sel = dv.view.source.note_types.is_empty();
        r = r.child(dv_chip("kb-dv-ft-all", "全部", all_sel, t, move |s| {
            s.kb_data_view_set_type_filter(&tid_all, None);
        }));
        for nt in types {
            let sel = dv.view.source.note_types.iter().any(|x| x == &nt.slug);
            let tid_nt = tab_id.to_owned();
            let slug = nt.slug.clone();
            r = r.child(dv_chip(
                format!("kb-dv-ft-{}", nt.slug),
                &nt.name,
                sel,
                t,
                move |s| {
                    s.kb_data_view_set_type_filter(&tid_nt, Some(slug.clone()));
                },
            ));
        }
        menu = menu.child(r);
    }

    let tid_scrim = tab_id.to_owned();
    layer.push(
        scrim::<DesktopState>("kb-dv-filter-scrim", move |s| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_scrim)
                && let Some(d) = tb.data_view.as_mut()
            {
                d.dismiss_menus();
            }
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = super::chrome::menu(menu, t);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        trigger_key,
        Placement::BottomEnd,
        4.0,
    ));
}

// Keep deletion out of the filter menu. Confirmation is scoped to the exact
// saved view and closes independently of both the filter and the pane menu.
fn mount_view_deletion(
    tab: &KbTabState,
    dv: &KbDataViewTabState,
    pane: usize,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let super::state::KbTabKind::DataView { slug: Some(slug) } = &tab.kind else {
        return;
    };
    let slug = slug.clone();
    let tab_id = tab.id.clone();
    let dismiss = move |s: &mut DesktopState| {
        if let Some(d) =
            s.kb.tab_by_id_mut(&tab_id)
                .and_then(|tb| tb.data_view.as_mut())
        {
            d.dismiss_menus();
        }
    };
    let confirm = dismiss.clone();
    let id = tab.id.clone();
    let cancel = quiet_text_btn(
        "kb-dv-delete-view-cancel",
        "取消",
        t.text_secondary,
        t,
        dismiss.clone(),
    )
    .focusable(true)
    .on_mount(|_: &mut DesktopState, tx| {
        tx.focus("kb-dv-delete-view-cancel", false);
    });
    let delete = quiet_text_btn(
        "kb-dv-delete-view-confirm",
        "确认删除",
        t.danger,
        t,
        move |s| {
            confirm(s);
            s.kb_delete_data_view(&slug, Some(&id));
        },
    );
    let content = col()
        .key("kb-dv-delete-view-popover")
        .role("dialog")
        .label("确认删除视图")
        .w(248.)
        .padding(12.)
        .gap(6.)
        .child(
            text(format!("删除视图「{}」？", dv.view.name))
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .wrap_anywhere()
                .max_lines(3),
        )
        .child(
            text("所有笔记都会保留。")
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(4.)
                .child(el().grow(1.))
                .child(cancel)
                .child(delete),
        );
    layer.push(scrim::<DesktopState>("kb-dv-delete-view-scrim", dismiss).fill(Color::TRANSPARENT));
    layer.push(popover::anchored(
        &t.kit,
        super::chrome::menu(content, t),
        &format!("kb-btn-more-p{pane}"),
        Placement::BottomEnd,
        4.,
    ));
}

fn mount_dv_sort_popover(
    tab_id: &str,
    dv: &KbDataViewTabState,
    fields: &BTreeMap<String, KbFieldDef>,
    trigger_key: &str,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cur = dv.view.sort.first();
    let mut menu = col()
        .key("kb-dv-sort-popover")
        .w(190.)
        .max_h(360.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let mut seen = std::collections::HashSet::new();
    let keys = ["$updated_at", "$title"]
        .into_iter()
        .chain(dv.view.columns.iter().map(String::as_str))
        .chain(cur.map(|rule| rule.field.as_str()));
    for key in keys.filter(|key| seen.insert(*key)) {
        let active = cur.filter(|r| r.field == key);
        let label = column_display_label(key, fields);
        let dir = match active.map(|r| r.dir) {
            Some(KbSortDirection::Asc) => KbSortDirection::Desc,
            Some(KbSortDirection::Desc) => KbSortDirection::Asc,
            None if matches!(key, "$updated_at" | "$created_at") => KbSortDirection::Desc,
            None => KbSortDirection::Asc,
        };
        let action = format!(
            "按{label}{}排序",
            if dir == KbSortDirection::Asc {
                "升序"
            } else {
                "降序"
            }
        );
        let field = key.to_owned();
        let tid = tab_id.to_owned();
        let entry = row()
            .key(format!("kb-dv-sort-{key}"))
            .role("menuitem")
            .label(action.clone())
            .help(action)
            .checked(active.is_some())
            .w_full()
            .h(28.)
            .px(8.)
            .gap(6.)
            .center_y()
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                if !s.kb_commit_view_cell(&tid) {
                    return;
                }
                if let Some(d) =
                    s.kb.tab_by_id_mut(&tid)
                        .and_then(|tab| tab.data_view.as_mut())
                {
                    d.sort_popover_open = false;
                    d.view.sort = vec![KbSortRule {
                        field: field.clone(),
                        dir,
                    }];
                }
                s.kb_data_view_requery(&tid);
            })
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .children(active.map(|r| {
                icon(
                    if r.dir == KbSortDirection::Asc {
                        &icons::ARROW_UP
                    } else {
                        &icons::ARROW_DOWN
                    },
                    12.,
                )
                .color(t.text_primary)
                .a11y_hidden()
            }));
        menu = menu.child(super::chrome::control(entry, active.is_some(), t));
    }

    let tid_scrim = tab_id.to_owned();
    layer.push(
        scrim::<DesktopState>("kb-dv-sort-scrim", move |s| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_scrim)
                && let Some(d) = tb.data_view.as_mut()
            {
                d.sort_popover_open = false;
            }
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = super::chrome::menu(menu, t);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        trigger_key,
        Placement::BottomEnd,
        4.0,
    ));
}

fn mount_dv_select_cell_popover(
    tab_id: &str,
    kb_id: &KbId,
    sp: &KbDataViewSelectPopover,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let mut menu = col()
        .key("kb-dv-select-cell-popover")
        .w(160.0)
        .padding(6.0)
        .gap(2.0);
    for (idx, (val, label)) in sp.options.iter().enumerate() {
        let tid = tab_id.to_owned();
        let kid = kb_id.clone();
        let rel = sp.rel_path.clone();
        let rev = sp.revision;
        let col_k = sp.col_key.clone();
        let val_c = val.clone();
        menu = menu.child(instant_interactive(
            row()
                .key(format!("kb-dv-sel-opt-{idx}"))
                .role("menuitem")
                .label(format!("设为 {label}"))
                .cursor(cursor)
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid)
                        && let Some(d) = tb.data_view.as_mut()
                    {
                        d.select_popover = None;
                    }
                    s.kb_data_view_patch_property(
                        &tid,
                        &kid,
                        rel.clone(),
                        rev,
                        col_k.clone(),
                        Value::String(val_c.clone()),
                    );
                })
                .child(text(label.clone()).font(t.ty_caption).color(t.text_primary)),
        ));
    }

    let tid_scrim = tab_id.to_owned();
    layer.push(
        scrim::<DesktopState>("kb-dv-sel-scrim", move |s| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_scrim)
                && let Some(d) = tb.data_view.as_mut()
            {
                d.select_popover = None;
            }
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = super::chrome::menu(menu, t);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        &sp.anchor_key,
        Placement::BottomStart,
        4.0,
    ));
}

// ============================================================================
// Modals: Create Data View / Manage Note Types / Apply Template
// ============================================================================

pub fn build_create_view_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let draft = &state.kb.view_create_draft;
    let types = state
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| state.kb.caches.get(id))
        .map(|c| c.note_types.as_slice())
        .unwrap_or(&[]);

    let layout_choice = build_inline_choice_pill(
        "kb-new-view-layout",
        &[
            ("表格", KbViewLayout::Table),
            ("卡片", KbViewLayout::Card),
            ("看板", KbViewLayout::Board),
        ],
        draft.layout,
        t,
        |s, l| s.kb.view_create_draft.layout = l,
    );

    let mut type_row = row().w_full().gap(4.0).flex_wrap().child(dv_chip(
        "kb-new-view-type-all",
        "全部笔记",
        draft.note_type.is_none(),
        t,
        |s| s.kb.view_create_draft.note_type = None,
    ));
    for nt in types {
        let sel = draft.note_type.as_deref() == Some(nt.slug.as_str());
        let slug = nt.slug.clone();
        type_row = type_row.child(dv_chip(
            format!("kb-new-view-type-{}", nt.slug),
            &nt.name,
            sel,
            t,
            move |s| s.kb.view_create_draft.note_type = Some(slug.clone()),
        ));
    }

    col()
        .w_full()
        .gap(14.0)
        .child(
            text("新建数据视图")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("视图名称").font(t.ty_caption).color(t.text_secondary))
                .child(
                    el().w_full()
                        .h(34.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.name, t.ty_ui)
                                .key("kb-new-view-name-input")
                                .label("数据视图名称")
                                .placeholder("例如：架构决策看板", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| &mut s.kb.view_create_draft.name),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("默认布局")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(layout_choice),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("笔记类型范围")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(type_row),
        )
        .children((draft.layout == KbViewLayout::Board).then(|| {
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("看板分组字段")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    el().w_full()
                        .h(32.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.group_by, t.ty_caption)
                                .key("kb-new-view-groupby-input")
                                .label("看板分组字段")
                                .placeholder("status 或 $folder", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.kb.view_create_draft.group_by
                                }),
                        ),
                )
        }))
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(8.0)
                .justify_end()
                .child(pill_secondary_btn(
                    "kb-new-view-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.kb.manage_modal = None,
                ))
                .child(pill_primary_btn(
                    "kb-new-view-submit",
                    "创建视图",
                    t,
                    |s| {
                        s.kb_submit_create_view();
                    },
                )),
        )
}

pub fn build_manage_types_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let draft = &state.kb.type_editor_draft;
    let types = state
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| state.kb.caches.get(id))
        .map(|c| c.note_types.as_slice())
        .unwrap_or(&[]);

    let mut existing_row = row().w_full().gap(4.0).flex_wrap().child(dv_chip(
        "kb-type-ed-new",
        "+ 新建类型",
        draft.editing_slug.is_none(),
        t,
        |s| s.kb_reset_type_editor_draft(),
    ));
    for nt in types {
        let sel = draft.editing_slug.as_deref() == Some(nt.slug.as_str());
        let nt_clone = nt.clone();
        existing_row = existing_row.child(dv_chip(
            format!("kb-type-ed-pick-{}", nt.slug),
            &nt.name,
            sel,
            t,
            move |s| s.kb_load_type_editor_draft(&nt_clone),
        ));
    }

    let kind_choice = build_inline_choice_pill(
        "kb-type-field-kind",
        &[
            ("文本", KbFieldKind::Text),
            ("单选", KbFieldKind::Select),
            ("布尔", KbFieldKind::Boolean),
            ("数字", KbFieldKind::Number),
            ("日期", KbFieldKind::Date),
        ],
        draft.new_field_kind,
        t,
        |s, k| s.kb.type_editor_draft.new_field_kind = k,
    );

    let mut fields_col = col().w_full().gap(4.0);
    for (idx, f) in draft.fields.iter().enumerate() {
        fields_col = fields_col.child(
            row()
                .key(format!("kb-type-field-row-{idx}"))
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(t.field_bg)
                .child(
                    text(f.label.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary),
                )
                .child(
                    text(format!("({})", f.key))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0),
                )
                .child(instant_interactive(
                    el().key(format!("kb-type-field-del-{idx}"))
                        .role("button")
                        .label(format!("移除字段 {}", f.key))
                        .cursor(cursor)
                        .size(20.0, 20.0)
                        .radius(4.0)
                        .center()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if idx < s.kb.type_editor_draft.fields.len() {
                                s.kb.type_editor_draft.fields.remove(idx);
                            }
                        })
                        .child(icon(&ICON_TRASH, 11.0).color(t.text_muted).a11y_hidden()),
                )),
        );
    }

    let mut footer = row().w_full().pt(4.0).gap(8.0).center_y();
    if let Some(slug) = draft.editing_slug.clone() {
        footer = footer.child(quiet_text_btn(
            "kb-type-ed-delete",
            "删除类型",
            t.danger,
            t,
            move |s| s.kb_delete_note_type(&slug),
        ));
    }
    footer = footer
        .child(el().grow(1.0))
        .child(pill_secondary_btn(
            "kb-type-ed-close",
            "关闭",
            None,
            false,
            t,
            |s| s.kb.manage_modal = None,
        ))
        .child(pill_primary_btn(
            "kb-type-ed-save",
            "保存类型",
            t,
            |s| {
                s.kb_submit_note_type();
            },
        ));

    col()
        .w_full()
        .gap(12.0)
        .child(
            text("管理笔记类型")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(existing_row)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    el().grow(1.0)
                        .h(32.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.name, t.ty_caption)
                                .key("kb-type-ed-name")
                                .label("笔记类型名称")
                                .placeholder("名称（如：架构决策）", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| &mut s.kb.type_editor_draft.name),
                        ),
                )
                .child(
                    el().w(140.0)
                        .h(32.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.slug, t.ty_caption)
                                .key("kb-type-ed-slug")
                                .read_only(draft.editing_slug.is_some())
                                .label("类型标识")
                                .placeholder("slug（如：adr）", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| &mut s.kb.type_editor_draft.slug),
                        ),
                ),
        )
        .child(fields_col)
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(kind_choice)
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            el().w(110.0)
                                .h(30.0)
                                .px(8.0)
                                .radius(8.0)
                                .border(0.5, t.control_border)
                                .center_y()
                                .child(
                                    text_input(&draft.new_field_key, t.ty_small)
                                        .key("kb-type-new-field-key")
                                        .label("新字段键名")
                                        .placeholder("字段 key", t.text_muted)
                                        .single_line()
                                        .w_full()
                                        .color(t.text_primary)
                                        .caret(t.text_primary, t.selection_bg)
                                        .on_edit(|s: &mut DesktopState| {
                                            &mut s.kb.type_editor_draft.new_field_key
                                        }),
                                ),
                        )
                        .child(
                            el().grow(1.0)
                                .h(30.0)
                                .px(8.0)
                                .radius(8.0)
                                .border(0.5, t.control_border)
                                .center_y()
                                .child(
                                    text_input(&draft.new_field_label, t.ty_small)
                                        .key("kb-type-new-field-label")
                                        .label("新字段显示名")
                                        .placeholder(
                                            if draft.new_field_kind == KbFieldKind::Select {
                                                "显示名（如：状态）"
                                            } else {
                                                "显示名"
                                            },
                                            t.text_muted,
                                        )
                                        .single_line()
                                        .w_full()
                                        .color(t.text_primary)
                                        .caret(t.text_primary, t.selection_bg)
                                        .on_edit(|s: &mut DesktopState| {
                                            &mut s.kb.type_editor_draft.new_field_label
                                        }),
                                ),
                        )
                        .child(pill_secondary_btn(
                            "kb-type-add-field-btn",
                            "+ 字段",
                            None,
                            false,
                            t,
                            |s| s.kb_type_editor_add_field(),
                        )),
                )
                .children((draft.new_field_kind == KbFieldKind::Select).then(|| {
                    el().w_full()
                        .h(30.0)
                        .px(8.0)
                        .radius(8.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.new_field_options, t.ty_small)
                                .key("kb-type-new-field-opts")
                                .label("单选选项列表")
                                .placeholder(
                                    "选项逗号分隔：proposed, accepted, deprecated",
                                    t.text_muted,
                                )
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.kb.type_editor_draft.new_field_options
                                }),
                        )
                })),
        )
        .child(footer)
}

pub fn build_apply_template_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let draft = &state.kb.template_apply_draft;
    let templates = state
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| state.kb.caches.get(id))
        .map(|c| c.templates.as_slice())
        .unwrap_or(&[]);

    let mut tpl_row = row().w_full().gap(6.0).flex_wrap();
    if templates.is_empty() {
        tpl_row = tpl_row.child(
            text("当前知识库尚未配置模板文件，可直接新建笔记。")
                .font(t.ty_caption)
                .color(t.text_muted),
        );
    } else {
        for tpl in templates {
            let sel = draft.selected_slug.as_deref() == Some(tpl.slug.as_str());
            let slug = tpl.slug.clone();
            let name = if tpl.name != tpl.slug {
                tpl.name.as_str()
            } else if state
                .kb
                .active_kb()
                .and_then(|kb| kb.manifest.as_ref())
                .and_then(|manifest| manifest.daily_notes.template.as_deref())
                == Some(slug.as_str())
            {
                "日记"
            } else {
                state
                    .kb
                    .active_kb_id
                    .as_ref()
                    .and_then(|key| state.kb.caches.get(key))
                    .and_then(|cache| {
                        cache
                            .note_types
                            .iter()
                            .find(|nt| nt.default_template.as_ref() == Some(&slug))
                    })
                    .map_or(tpl.name.as_str(), |nt| nt.name.as_str())
            };
            tpl_row = tpl_row.child(dv_chip(
                format!("kb-tpl-pick-{}", tpl.slug),
                name,
                sel,
                t,
                move |s| s.kb_select_template_for_apply(&slug),
            ));
        }
    }

    let mut form = col()
        .w_full()
        .gap(14.0)
        .child(
            text("套用模板新建笔记")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(tpl_row)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("笔记标题").font(t.ty_caption).color(t.text_secondary))
                .child(
                    el().w_full()
                        .h(34.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.title, t.ty_ui)
                                .key("kb-tpl-title-input")
                                .autofocus()
                                .label("新笔记标题")
                                .placeholder("例如 本周复盘", t.text_muted)
                                .on_input_change(|s: &mut DesktopState, _| {
                                    s.kb_preview_template_path()
                                })
                                .on_input_key(submit_template_key)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.kb.template_apply_draft.title
                                }),
                        ),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("保存路径（可选）")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    el().w_full()
                        .h(32.0)
                        .px(10.0)
                        .radius(10.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&draft.target_rel_path, t.ty_caption)
                                .key("kb-tpl-path-input")
                                .label("目标相对路径")
                                .placeholder(
                                    if draft.suggested.is_empty() {
                                        "留空按标题自动生成 .md".into()
                                    } else {
                                        draft.suggested.clone()
                                    },
                                    t.text_muted,
                                )
                                .on_input_change(|s: &mut DesktopState, _| {
                                    s.kb.template_apply_draft.error = None
                                })
                                .on_input_key(submit_template_key)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.kb.template_apply_draft.target_rel_path
                                }),
                        ),
                ),
        );

    if !draft.extra_vars.is_empty() {
        let mut vars_col = col()
            .key("kb-tpl-extra-vars")
            .w_full()
            .gap(10.0)
            .child(hairline(t.hairline).w_full().a11y_hidden());
        for (var_key, var_edit) in &draft.extra_vars {
            let vk_edit = var_key.clone();
            vars_col = vars_col.child(
                col()
                    .key(format!("kb-tpl-var-row-{var_key}"))
                    .w_full()
                    .gap(4.0)
                    .child(
                        text(format!("变量 {{{{{var_key}}}}}"))
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                    )
                    .child(
                        el().w_full()
                            .h(32.0)
                            .px(10.0)
                            .radius(10.0)
                            .border(0.5, t.control_border)
                            .center_y()
                            .child(
                                text_input(var_edit, t.ty_caption)
                                    .key(format!("kb-tpl-var-{var_key}"))
                                    .label(format!("模板变量 {var_key}"))
                                    .placeholder(format!("输入 {var_key} 的替换内容"), t.text_muted)
                                    .single_line()
                                    .w_full()
                                    .color(t.text_primary)
                                    .caret(t.text_primary, t.selection_bg)
                                    .on_edit(edit_access(move |s: &mut DesktopState| {
                                        s.kb.template_apply_draft
                                            .extra_vars
                                            .entry(vk_edit.clone())
                                            .or_default()
                                    })),
                            ),
                    ),
            );
        }
        form = form.child(vars_col);
    }

    if let Some(error) = &draft.error {
        form = form.child(
            text(error.clone())
                .key("kb-tpl-error")
                .role("alert")
                .label(error.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere()
                .max_lines(3),
        );
    }
    if draft.pending.is_some() {
        return form
            .child(
                text("正在创建笔记…")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
            .inert();
    }
    form.child(
        row()
            .w_full()
            .pt(4.0)
            .gap(8.0)
            .justify_end()
            .child(pill_secondary_btn(
                "kb-tpl-cancel",
                "取消",
                None,
                false,
                t,
                |s| s.kb.manage_modal = None,
            ))
            .child(pill_primary_btn("kb-tpl-submit", "创建笔记", t, |s| {
                s.kb_submit_apply_template();
            })),
    )
}

// ============================================================================
// Helpers
// ============================================================================

fn submit_template_key(s: &mut DesktopState, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Enter {
        return false;
    }
    let d = &s.kb.template_apply_draft;
    if d.title.preedit().is_some() || d.target_rel_path.preedit().is_some() {
        return false;
    }
    if !ev.mods.cmd
        && !ev.mods.ctrl
        && let Some(key) = d.extra_vars.keys().next()
    {
        tx.focus(format!("kb-tpl-var-{key}"), false);
    } else {
        s.kb_submit_apply_template();
    }
    true
}

fn dv_chip(
    key: impl Into<String>,
    label: &str,
    selected: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let mut chip = instant_interactive(
        el().key(key)
            .role("button")
            .label(label.to_owned())
            .checked(selected)
            .cursor(t.interactive_cursor())
            .h(26.0)
            .px(9.0)
            .radius(6.0)
            .center()
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(on_press)
            .child(text(label.to_owned()).font(t.ty_small).color(if selected {
                t.text_primary
            } else {
                t.text_secondary
            })),
    );
    if !selected {
        chip = chip.hover(t.hover).press(t.selected);
    }
    chip
}

fn empty_view_placeholder(msg: &'static str, t: &PigcodeTheme) -> El {
    col()
        .grow(1.0)
        .w_full()
        .center()
        .child(text(msg).font(t.ty_caption).color(t.text_muted))
}

fn resolve_schema_fields_for_view(
    state: &DesktopState,
    kb_id: &KbId,
    view: &KbDataView,
) -> BTreeMap<String, KbFieldDef> {
    let mut map = BTreeMap::new();
    let Some(cache) = state.kb.caches.get(kb_id) else {
        return map;
    };
    let mut matching_types: Vec<&KbNoteType> = if view.source.note_types.is_empty() {
        cache.note_types.iter().collect()
    } else {
        cache
            .note_types
            .iter()
            .filter(|nt| view.source.note_types.iter().any(|s| s == &nt.slug))
            .collect()
    };
    if matching_types.is_empty() {
        matching_types = cache.note_types.iter().collect();
    }
    for nt in matching_types {
        for f in &nt.fields {
            map.entry(f.key.clone()).or_insert_with(|| f.clone());
        }
    }
    map
}

fn matches_text(row: &KbViewRow, q: &str) -> bool {
    q.is_empty()
        || row.note.title.to_lowercase().contains(q)
        || row.note.rel_path.to_lowercase().contains(q)
        || row
            .note
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(q))
        || row
            .values
            .values()
            .any(|value| format_cell_value(value).to_lowercase().contains(q))
}

fn filter_rows_by_text<'a>(rows: &'a [KbViewRow], raw_query: &str) -> Vec<&'a KbViewRow> {
    let q = raw_query.trim().to_lowercase();
    rows.iter().filter(|r| matches_text(r, &q)).collect()
}

fn group_rows_locally(
    rows: &[KbViewRow],
    group_field: &str,
    schema_fields: &BTreeMap<String, KbFieldDef>,
) -> Vec<KbViewGroup> {
    let mut map: BTreeMap<Option<String>, Vec<KbViewRow>> = BTreeMap::new();
    for r in rows {
        let key = if group_field == "$folder" {
            (!r.note.folder.is_empty()).then(|| r.note.folder.clone())
        } else {
            r.values
                .get(group_field)
                .map(format_cell_value)
                .filter(|s| !s.is_empty())
        };
        map.entry(key).or_default().push(r.clone());
    }
    map.into_iter()
        .map(|(k, bucket)| {
            let label = match &k {
                Some(v) => schema_fields
                    .get(group_field)
                    .and_then(|f| f.options.iter().find(|o| o.value == *v))
                    .map(|o| o.label.clone())
                    .unwrap_or_else(|| v.clone()),
                None if group_field == "$folder" => "根目录".into(),
                None => "未分类".into(),
            };
            let count = bucket.len() as u64;
            KbViewGroup {
                key: k,
                label,
                total_count: count,
                rows: bucket,
            }
        })
        .collect()
}

fn column_display_label(col_key: &str, schema_fields: &BTreeMap<String, KbFieldDef>) -> String {
    match col_key {
        "$title" => "标题".into(),
        "$folder" => "目录".into(),
        "$tags" | "tags" => "标签".into(),
        "type" => "类型".into(),
        "$updated_at" => "更新时间".into(),
        "$created_at" => "创建时间".into(),
        "$backlinks" | "$backlink_count" => "反链".into(),
        "$outlinks" | "$outlink_count" => "出链".into(),
        "$word_count" => "字数".into(),
        other => schema_fields
            .get(other)
            .map(|f| f.label.clone())
            .unwrap_or_else(|| other.to_owned()),
    }
}

fn column_width(col_key: &str, schema_fields: &BTreeMap<String, KbFieldDef>) -> f32 {
    match col_key {
        "$updated_at" | "$created_at" => 96.0,
        "$folder" => 92.0,
        "$backlinks" | "$backlink_count" | "$outlinks" | "$outlink_count" | "$word_count" => 64.0,
        "$tags" => 136.0,
        other => match schema_fields.get(other).map(|f| f.kind) {
            Some(KbFieldKind::Boolean) => 64.0,
            Some(KbFieldKind::Number) => 84.0,
            Some(KbFieldKind::Select) => 116.0,
            _ => 124.0,
        },
    }
}

fn format_cell_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "是" } else { "否" }.into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .map(format_cell_value)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(_) => v.to_string(),
    }
}

fn format_cell_value_with_schema(
    key: &str,
    v: &Value,
    schema_fields: &BTreeMap<String, KbFieldDef>,
) -> String {
    if let Value::String(s) = v
        && let Some(f) = schema_fields.get(key)
        && let Some(opt) = f.options.iter().find(|o| o.value == *s)
    {
        return opt.label.clone();
    }
    format_cell_value(v)
}
