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

pub(super) fn build(state: &DesktopState, pane: usize, width: f32, t: &PigcodeTheme) -> El {
    let tabs = &state.kb.panes[pane];
    let multi = tabs.tab_ids.len() > 1;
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
        return strip.children(
            state
                .kb
                .pane_active_tab(pane)
                .map(|tab| tab_item(state, tab, pane, true, width, t)),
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
        items = items.child(tab_item(state, tab, pane, active, width, t));
    }
    strip
        .scroll_x()
        .scroll_edge_fade(10.)
        .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
            if rect[2] > 0. {
                reveal(s, pane, tx);
            }
        })
        .child(items)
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
    }
}

fn status_dot(tab: &KbTabState, t: &PigcodeTheme) -> Option<Color> {
    if tab.conflict.is_some() || (tab.save_error.is_some() && tab.dirty_since.is_none()) {
        Some(t.danger)
    } else if tab.save_in_flight_seq.is_some() {
        Some(t.text_muted)
    } else if tab.dirty {
        Some(t.warning)
    } else {
        None
    }
}

fn tab_item(
    state: &DesktopState,
    tab: &KbTabState,
    pane: usize,
    active: bool,
    width: f32,
    t: &PigcodeTheme,
) -> El {
    let id = &tab.id;
    let single = state.kb.panes[pane].tab_ids.len() == 1;
    let note = tab.kind == KbTabKind::Note;
    let title = if note {
        filename_stem_from_rel_path(&tab.rel_path)
    } else {
        tab.title.clone()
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
    let key = if single {
        format!("kb-crumb-p{pane}-{id}")
    } else {
        format!("kb-tab-p{pane}-{id}")
    };
    let label = if single && note {
        format!("当前笔记 {title}")
    } else {
        format!("标签页 {title}")
    };
    let select = id.clone();
    let mut item = row()
        .key(key)
        .role("tab")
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
    let emphasized = active && !single && state.kb.active_pane == pane;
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
                .font(if emphasized { t.ty_ui_medium } else { t.ty_ui })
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
