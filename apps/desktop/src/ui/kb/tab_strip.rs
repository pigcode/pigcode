//! A single note shows its path. Multiple open items use the same compact
//! tabs, keyboard focus behavior and close affordance as the workbench.
use rune::{Anim, Color, El, Icon, Tx, el, icon, row, text};

use super::chrome::{CONTROL_HEIGHT, control};
use super::state::{KbTabKind, KbTabState, filename_stem_from_rel_path};
use super::{ICON_GRAPH, ICON_TABLE};
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;

/// Measure the whole slot before reserving the picker. Measuring just
/// the scroll area instead would leave the button stuck after a resize.
#[derive(Default, Debug, Clone)]
pub(super) struct TabWidths {
    available: f32,
    content: f32,
}
impl TabWidths {
    fn overflow(&self) -> bool {
        self.available > 0. && self.content > self.available + 0.5
    }

    fn measured(&mut self, available: bool, width: f32, tx: &mut Tx) {
        let previous = self.overflow();
        if available {
            self.available = width;
        } else {
            self.content = width;
        }
        if self.overflow() == previous {
            tx.live_only();
        } else {
            tx.instant();
        }
    }
}

fn display_title(tab: &KbTabState) -> String {
    tab.tasks
        .as_ref()
        .map_or_else(|| tab.title.clone(), |list| list.tab_title())
}

pub(super) fn build(
    state: &DesktopState,
    pane: usize,
    width: f32,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let tabs = &state.kb.panes[pane];
    let style = super::chrome::navigation_style(t);
    let item = |tab: &KbTabState, active| tab_item(state, tab, pane, active, width, t, style);
    let multi =
        tabs.tab_ids.len() > 1 || (!tabs.tab_ids.is_empty() && tabs.active_tab_id.is_none());
    let strip = row()
        .key(format!("kb-tab-strip-{pane}"))
        .role("tablist")
        .label(format!("分屏 {} 笔记路径与标签栏", pane + 1))
        .grow(1.)
        .shrink()
        .min_w(0.)
        .h_full()
        .center_y();
    if !multi {
        return strip.children(state.kb.pane_active_tab(pane).map(|tab| item(tab, true)));
    }
    if width < 480. {
        return strip.gap(2.).child(picker(state, pane, t, layer)).children(
            state
                .kb
                .pane_active_tab(pane)
                .map(|tab| item(tab, true).shrink().min_w(0.)),
        );
    }
    let mut items = row()
        .key(format!("kb-tab-list-{pane}"))
        .h_full()
        .center_y()
        .gap(2.);
    for tab_id in &tabs.tab_ids {
        let Some(tab) = state.kb.tab_by_id(tab_id) else {
            continue;
        };
        let active = tabs.active_tab_id.as_ref() == Some(tab_id);
        items = items.child(item(tab, active));
    }
    let items = items.on_layout_tx(move |s: &mut DesktopState, rect, tx| {
        s.kb.panes[pane].tab_widths.measured(false, rect[2], tx);
    });
    let strip = strip
        .scroll_x()
        .scroll_edge_fade(10.)
        .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
            if rect[2] > 0. {
                reveal(s, pane, tx);
            }
        })
        .child(items);
    row()
        .key(format!("kb-tab-slot-{pane}"))
        .grow(1.)
        .shrink()
        .min_w(0.)
        .h_full()
        .gap(2.)
        .center_y()
        .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
            s.kb.panes[pane].tab_widths.measured(true, rect[2], tx);
        })
        .children(
            (tabs.tab_widths.overflow() || state.kb.tab_picker == Some(pane))
                .then(|| picker(state, pane, t, layer)),
        )
        .child(strip)
}

/// Narrow panes show the current title. Wider panes keep their
/// scrollable strip and offer this menu only when some tabs are clipped.
fn picker(state: &DesktopState, pane: usize, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    use rune_kit::{Placement, popover, scrim};
    let group = &state.kb.panes[pane];
    let key = format!("kb-tab-picker-{pane}");
    let open = state.kb.tab_picker == Some(pane);
    if open {
        let mut list = rune::col()
            .key(format!("kb-tab-choices-{pane}"))
            .role("menu")
            .label("当前窗格的标签页")
            .w(256.)
            .max_h(340.)
            .padding(6.)
            .gap(2.)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            });
        for id in &group.tab_ids {
            let Some(tab) = state.kb.tab_by_id(id) else {
                continue;
            };
            let active = group.active_tab_id.as_ref() == Some(id);
            let id = id.clone();
            let name = if tab.kind == KbTabKind::Note {
                tab.rel_path
                    .strip_suffix(".md")
                    .unwrap_or(&tab.rel_path)
                    .to_owned()
            } else {
                display_title(tab)
            };
            let label = if state.kb.active_kb_id.as_ref() != Some(&tab.kb_id)
                && let Some(kb) = state.kb.kb_by_id(&tab.kb_id)
            {
                format!("{} / {name}", kb.name)
            } else {
                name
            };
            let entry = row()
                .key(format!("kb-tab-choice-p{pane}-{id}"))
                .role("menuitem")
                .label(label.clone())
                .checked(active)
                .h(30.)
                .w_full()
                .px(8.)
                .gap(7.)
                .center_y()
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_select_tab(pane, &id);
                })
                .child(
                    icon(
                        if tab.pinned {
                            &icons::PIN
                        } else {
                            item_icon(tab)
                        },
                        13.,
                    )
                    .color(t.text_secondary)
                    .a11y_hidden(),
                )
                .child(
                    text(label.clone())
                        .help_when_truncated(label)
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
                .children(
                    status_dot(tab, t).map(|c| el().size(6., 6.).radius(3.).fill(c).a11y_hidden()),
                )
                .children(
                    active.then(|| icon(&icons::CHECK, 12.).color(t.text_primary).a11y_hidden()),
                );
            list = list.child(control(entry, active, t));
        }
        layer.push(
            scrim::<DesktopState>("kb-tab-picker-scrim", |s| s.kb.tab_picker = None)
                .fill(Color::TRANSPARENT),
        );
        layer.push(popover::anchored(
            &t.kit,
            super::chrome::menu(list, t),
            &key,
            Placement::BottomStart,
            4.,
        ));
    }
    let label = format!("切换此窗格的 {} 个标签页", group.tab_ids.len());
    super::chrome::toolbar_button(key, &label, &icons::CHEVRON_DOWN, open, t).on_press_tx(
        move |s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.tab_picker = (!open).then_some(pane);
        },
    )
}

pub(super) fn reveal(s: &DesktopState, pane: usize, tx: &mut Tx) {
    if let Some(id) = &s.kb.panes[pane].active_tab_id {
        tx.scroll_into_view_in(
            format!("kb-tab-strip-{pane}"),
            format!("kb-tab-p{pane}-{id}"),
        );
    }
}

fn item_icon(tab: &KbTabState) -> &'static Icon {
    match tab.kind {
        KbTabKind::Note => &icons::FILE_TEXT,
        KbTabKind::DataView { .. } => tab
            .data_view
            .as_ref()
            .map_or(&ICON_TABLE, |dv| super::chrome::view_icon(dv.view.layout)),
        KbTabKind::GlobalGraph => &ICON_GRAPH,
        KbTabKind::LinkCheck => &icons::LIST_CHECKS,
        KbTabKind::Tasks => &super::tasks::ICON_TASK,
    }
}

fn status_dot(tab: &KbTabState, t: &PigcodeTheme) -> Option<Color> {
    if tab.conflict.is_some() || (tab.save_error.is_some() && tab.autosave.is_none()) {
        Some(t.danger)
    } else if tab.save_in_flight_seq.is_some() {
        Some(t.text_muted)
    } else if tab.dirty || tab.has_property_draft() {
        Some(t.warning)
    } else {
        None
    }
}

/// Leave the reader where the user scrolled. The line number brings the
/// chosen heading back without putting the caret in the reference pane.
fn reference_badge(
    tab: &KbTabState,
    pane: usize,
    active: bool,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let id = &tab.id;
    let key = format!("kb-preview-label-{id}");
    let tag = |caption: String| text(caption).font(t.ty_small).color(t.text_secondary);
    let search = matches!(tab.reference, Some(super::state::Reference::Search));
    let target = if !active {
        None
    } else if search {
        tab.editor
            .find
            .active_line(&tab.editor.doc)
            .map(|line| (line, tab.editor.find.query.text.clone()))
    } else {
        super::inspector::comparison_caption(tab)
    };
    let Some((line, path)) = target else {
        let help = if !search && tab.preview_ordinal().is_none() {
            "章节结构已变化，请从大纲重新选择对照章节"
        } else {
            "关闭分屏回到原稿，钉选或编辑可保留此页"
        };
        return tag("对照".to_owned())
            .key(key)
            .help(help)
            .px(5.)
            .py(2.)
            .radius(4.)
            .fill(t.hover);
    };
    let caption = if width < 300. {
        "对照".to_owned()
    } else {
        format!("对照 · 第 {line} 行")
    };
    let label = if search {
        format!("回到查找结果，第 {line} 行，{path}")
    } else {
        format!("回到对照章节，第 {line} 行，{path}")
    };
    let owner = id.clone();
    instant_interactive(
        el().key(key)
            .role("button")
            .label(label.clone())
            .help(label)
            .cursor(t.interactive_cursor())
            .px(5.)
            .h(20.)
            .center()
            .radius(4.)
            .fill(t.hover)
            .hover(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_return_to_reference(pane, &owner, tx);
            })
            .child(tag(caption).a11y_hidden()),
    )
}

fn tab_item(
    state: &DesktopState,
    tab: &KbTabState,
    pane: usize,
    active: bool,
    width: f32,
    t: &PigcodeTheme,
    style: u64,
) -> El {
    let id = &tab.id;
    let single = active && state.kb.panes[pane].tab_ids.len() == 1;
    let key = if single {
        format!("kb-crumb-p{pane}-{id}")
    } else {
        format!("kb-tab-p{pane}-{id}")
    };
    let build = || render_tab(state, tab, pane, active, width, t);
    // A reader's line changes as we step through its hits. Only ordinary
    // note tabs depend exclusively on their path, status and pane.
    if tab.kind != KbTabKind::Note || tab.reference.is_some() {
        return build().key(key);
    }
    let foreign_name = if state.kb.active_kb_id.as_ref() == Some(&tab.kb_id) {
        None
    } else {
        state.kb.kb_by_id(&tab.kb_id).map(|kb| &kb.name)
    };
    rune::memo(
        key,
        (
            &tab.rel_path,
            foreign_name,
            active,
            state.kb.active_pane == pane,
            state.kb.split_mode != super::state::KbSplitMode::Single,
            state.kb.split.zoomed,
            tab.pinned,
            status_dot(tab, t),
            width.to_bits(),
            style,
        ),
        build,
    )
}

fn render_tab(
    state: &DesktopState,
    tab: &KbTabState,
    pane: usize,
    active: bool,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let id = &tab.id;
    let single = active && state.kb.panes[pane].tab_ids.len() == 1;
    let note = tab.kind == KbTabKind::Note;
    let title = if note {
        filename_stem_from_rel_path(&tab.rel_path)
    } else {
        display_title(tab)
    };
    let kb = state.kb.kb_by_id(&tab.kb_id);
    let different = state.kb.active_kb_id.as_ref() != Some(&tab.kb_id);
    let mut path = if note {
        tab.rel_path.clone()
    } else {
        title.clone()
    };
    if let Some(kb) = kb.filter(|_| different) {
        path = format!("{} / {path}", kb.name);
    }
    let label = if matches!(tab.reference, Some(super::state::Reference::Search)) {
        format!("查找对照 {title}")
    } else if tab.reference.is_some() {
        format!("章节对照 {title}")
    } else if single && note {
        format!("当前笔记 {title}")
    } else {
        format!("标签页 {title}")
    };
    let select = id.clone();
    let mut item = row()
        .role("tab")
        .focus_return("kb-workspace-root")
        .checked(active)
        .label(label)
        .description(path.clone())
        .h(CONTROL_HEIGHT)
        .center_y()
        .gap(5.)
        .pl(if single { 4. } else { 8. })
        .pr(4.)
        .hover_group_pointer()
        .on_press_tx(move |s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.pane_more_menu_open = None;
            s.kb_select_tab(pane, &select);
        });
    if state.kb.split_mode != super::state::KbSplitMode::Single && !state.kb.split.zoomed {
        item = super::tab_move::draggable(item, pane, id.clone());
    }
    if single {
        item = instant_interactive(item.shrink().min_w(0.).cursor(t.interactive_cursor()));
    } else {
        // Leave room for the right-hand actions even on a narrow split pane.
        item = control(
            item.min_w(70.)
                .max_w((width - 156.).clamp(110., if width >= 760. { 232. } else { 196. })),
            active,
            t,
        );
    }
    let emphasized = active
        && state.kb.active_pane == pane
        && (!single || state.kb.split_mode != super::state::KbSplitMode::Single);
    let foreground = if emphasized {
        t.text_primary
    } else {
        t.text_secondary
    };
    let leading = if tab.pinned {
        let pin = id.clone();
        instant_interactive(
            el().key(format!("kb-tab-pin-p{pane}-{id}"))
                .role("button")
                .label(format!("取消钉选 {title}"))
                .help("取消钉选")
                .cursor(t.interactive_cursor())
                .size(16., 16.)
                .radius(4.)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_toggle_pin_tab(pane, &pin);
                    reveal(s, pane, tx);
                })
                .child(icon(&icons::PIN, 11.).color(foreground).a11y_hidden()),
        )
    } else {
        icon(item_icon(tab), 13.)
            .color(if emphasized {
                foreground
            } else {
                t.text_secondary
            })
            .a11y_hidden()
    };
    let leading = if active && !single {
        // The marker only remounts on selection, including for pinned tabs.
        el().key(format!("kb-tab-current-p{pane}"))
            .center()
            .on_mount(move |s: &mut DesktopState, tx| reveal(s, pane, tx))
            .child(leading)
    } else {
        leading
    };
    item = item.child(leading);
    if tab.reference.is_some() {
        item = item.child(reference_badge(tab, pane, active, width, t));
    }
    if let Some(kb) = kb.filter(|_| different && (width > 420. || !single)) {
        item = item
            .child(
                text(kb.name.clone())
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .max_w(if single { 98. } else { 55. })
                    .truncate()
                    .shrink()
                    .min_w(0.),
            )
            .child(separator(t));
    }
    if single
        && note
        && width >= 410.
        && let Some((folder, _)) = tab.rel_path.rsplit_once('/')
        && !folder.is_empty()
    {
        item = item
            .child(
                text(folder.replace('/', " / "))
                    .font(t.ty_ui)
                    .color(t.text_secondary)
                    .max_w((width * 0.24).min(208.))
                    .truncate()
                    .shrink()
                    .min_w(0.),
            )
            .child(separator(t));
    }
    item = item
        .child(
            text(title.clone())
                .key(format!("kb-tab-title-p{pane}-{id}"))
                .help_when_truncated(path)
                .font(t.ty_ui)
                .color(foreground)
                .truncate()
                .shrink()
                .min_w(0.),
        )
        .children(
            status_dot(tab, t).map(|color| el().size(6., 6.).radius(3.).fill(color).a11y_hidden()),
        );
    if !tab.pinned {
        let mid = id.clone();
        let close = id.clone();
        let mut close_button = instant_interactive(
            el().key(format!("kb-tab-close-p{pane}-{id}"))
                .role("button")
                .label(format!("关闭标签页 {title}"))
                .cursor(t.interactive_cursor())
                .size(16., 16.)
                .center()
                .radius(4.)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_close_tab(pane, &close);
                })
                .child(
                    icon(&icons::CLOSE, 10.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                ),
        );
        if !active || single {
            close_button = close_button
                .group_opacity(0., 1.)
                .group_motion(Anim::INSTANT, Anim::INSTANT);
        }
        item = item
            .on_middle_press(move |s: &mut DesktopState, tx| {
                tx.instant();
                s.kb_close_tab(pane, &mid);
            })
            .child(close_button);
    }
    item
}

fn separator(t: &PigcodeTheme) -> El {
    icon(&icons::CHEVRON_RIGHT, 10.)
        .color(t.text_muted)
        .a11y_hidden()
}
