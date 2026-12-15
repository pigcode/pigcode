//! Isolated Desktop 「知识库」 (`PrimaryNav::KnowledgeBase`) workspace module (Slice 3).
//!
//! Assembles the 3-pane Knowledge Base layout inside Pigcode's unified rounded-12 container:
//! - Left pane (resizable/collapsible): Multi-host KB switcher, File Tree / Bookmarks / Tags / Trash,
//!   Quick Daily Note & New Note actions, Settings trigger
//! - Center workspace: Multi-tab + Horizontal/Vertical split panes, inline Conflict Resolution banner,
//!   collapsible YAML Frontmatter property bar, full Strategy D-1 Live Preview editor, OR flat
//!   hairline KB Settings panel (`agents/desktop-settings-style.md`)
//! - Right collapsible inspector: Backlinks, Outlinks, Outline (jump + reorder), Version History
//!   Diff & 1-click single/batch rollback, Local Graph card
//! - Global overlays: `⌘O` Quick Switcher & KB management dialogs.

pub mod approval_card;
mod board_drag;
pub(crate) mod capture;
pub mod center_pane;
mod chrome;
pub mod data_view;
pub mod distill_modal;
#[cfg(target_os = "macos")]
mod edit_frames;
pub mod editor;
mod find;
pub mod graph_view;
mod home;
mod images;
pub mod import_modal;
pub mod inspector;
pub mod left_pane;
mod link_check;
mod links;
pub(crate) mod local;
mod navigation;
mod pages;
mod properties;
pub mod quick_switcher;
mod saved_search;
mod session;
pub mod settings_panel;
pub(crate) use session::WorkspacePrefs;
pub(crate) mod deadline;
mod split;
pub mod state;
pub mod sync;
mod tab_move;
mod tab_strip;
mod tasks;
pub(crate) use tasks::TaskAction;
mod view_edits;
mod writes;
pub(crate) use writes::ExitIntent;

#[cfg(test)]
mod tests;

use super::divider::{self, Axis};
use rune::{Drag, El, Icon, Phase, Tx, row};

use crate::kb_poc::style::KbTheme;
use crate::state::DesktopState;
use crate::ui::kb::state::{
    KB_LEFT_DEFAULT_W, KB_LEFT_MAX_W, KB_LEFT_MIN_W, KB_RIGHT_DEFAULT_W, KB_RIGHT_MAX_W,
    KB_RIGHT_MIN_W, KbSplitterId,
};
use crate::ui::theme::PigcodeTheme;

// ---------------------------------------------------------------------------
// KB-specific thin-stroke monochrome SVG icons (zero edits to `ui/icons.rs`)
// ---------------------------------------------------------------------------

/// Primary rail & header icon: Knowledge Base open book (`BookOpen`)
pub static ICON_BOOK_OPEN: Icon = Icon {
    name: "pigcode-kb-book-open",
    view: 24.0,
    body: r#"<path d="M2.5 5.5C2.5 4.95 2.95 4.5 3.5 4.5H8.5C10.43 4.5 12 6.07 12 8V19.5C12 18.12 10.88 17 9.5 17H3.5C2.95 17 2.5 16.55 2.5 16V5.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/><path d="M21.5 5.5C21.5 4.95 21.05 4.5 20.5 4.5H15.5C13.57 4.5 12 6.07 12 8V19.5C12 18.12 13.12 17 14.5 17H20.5C21.05 17 21.5 16.55 21.5 16V5.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
};

/// Soft-delete trash icon
pub static ICON_TRASH: Icon = Icon {
    name: "pigcode-kb-trash",
    view: 24.0,
    body: r#"<path d="M4.5 6.5H19.5M9.5 6.5V4.5C9.5 3.95 9.95 3.5 10.5 3.5H13.5C14.05 3.5 14.5 3.95 14.5 4.5V6.5M6.5 6.5L7.3 18.6C7.37 19.67 8.26 20.5 9.33 20.5H14.67C15.74 20.5 16.63 19.67 16.7 18.6L17.5 6.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Tag hash icon
pub static ICON_TAG: Icon = Icon {
    name: "pigcode-kb-tag",
    view: 24.0,
    body: r#"<path d="M9.5 4.5L7.5 19.5M16.5 4.5L14.5 19.5M4.5 9.5H20M4 14.5H19.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

/// Horizontal (side-by-side) split pane icon
pub static ICON_SPLIT_H: Icon = Icon {
    name: "pigcode-kb-split-h",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M12 4.5V19.5" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Vertical (top/bottom) split pane icon
pub static ICON_SPLIT_V: Icon = Icon {
    name: "pigcode-kb-split-v",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M3.5 12H20.5" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Horizontal ellipsis (`⋯`) for quiet overflow menus
pub static ICON_MORE_HORIZONTAL: Icon = Icon {
    name: "pigcode-kb-more-horizontal",
    view: 24.0,
    body: r#"<circle cx="5.5" cy="12" r="1.4" fill="currentColor"/><circle cx="12" cy="12" r="1.4" fill="currentColor"/><circle cx="18.5" cy="12" r="1.4" fill="currentColor"/>"#,
};

/// Incoming backlinks icon (arrow pointing inward into a note)
pub static ICON_BACKLINKS: Icon = Icon {
    name: "pigcode-kb-backlinks",
    view: 24.0,
    body: r#"<path d="M18.5 5.5L8.5 15.5M8.5 9V15.5H15" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="M5 19H19" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

/// Outgoing links icon (arrow pointing outward)
pub static ICON_OUTLINKS: Icon = Icon {
    name: "pigcode-kb-outlinks",
    view: 24.0,
    body: r#"<path d="M5.5 18.5L15.5 8.5M9 8.5H15.5V15" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="M5 5H19" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

/// Document outline / headings tree icon
pub static ICON_OUTLINE: Icon = Icon {
    name: "pigcode-kb-outline",
    view: 24.0,
    body: r#"<path d="M4.5 6.5H19.5M8 12H19.5M11.5 17.5H19.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/><circle cx="5" cy="12" r="1" fill="currentColor"/><circle cx="8" cy="17.5" r="1" fill="currentColor"/>"#,
};

/// Relationship graph icon (3 connected nodes, monochrome thin stroke)
pub static ICON_GRAPH: Icon = Icon {
    name: "pigcode-kb-graph",
    view: 24.0,
    body: r#"<path d="M8.2 10.6L14.8 7.4M8.3 13.4L14.7 16.6M17 9.2V14.8" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round"/><circle cx="6.2" cy="12" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="17" cy="6.5" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="17" cy="17.5" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Declarative Data View table/grid icon
pub static ICON_TABLE: Icon = Icon {
    name: "pigcode-kb-table",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2.2" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M3.5 9.5H20.5M9.5 9.5V19.5" fill="none" stroke="currentColor" stroke-width="1.55"/>"#,
};

/// One-way external import icon (arrow entering tray)
pub static ICON_IMPORT: Icon = Icon {
    name: "pigcode-kb-import",
    view: 24.0,
    body: r#"<path d="M12 3.5V14.5M8.2 10.7L12 14.5L15.8 10.7" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="M4.5 14.5V18.2C4.5 19.2 5.3 20 6.3 20H17.7C18.7 20 19.5 19.2 19.5 18.2V14.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

// ---------------------------------------------------------------------------
// Top-Level KB Workspace Assembly
// ---------------------------------------------------------------------------

const SIDE_BY_SIDE_MIN: f32 = 610.;

/// Layout constraints expressed in logical points. Keep both sidebars
/// usable and stack the panes when two editors cannot fit side by side.
/// The user's splitter positions are restored when the window grows.
struct WorkspaceLayout {
    left: f32,
    right: f32,
    center: f32,
    split: state::KbSplitMode,
}

fn layout(state: &DesktopState, width: f32) -> WorkspaceLayout {
    use self::state::KbSplitMode;
    let available = width.max(760.);
    let show_left = state.kb.left_open;
    let show_right = !state.kb.settings_open && state.kb.inspector.open;
    let handles =
        if show_left { divider::LINE } else { 0. } + if show_right { divider::LINE } else { 0. };
    let space = available - handles;
    let reserve = if show_right { KB_RIGHT_MIN_W } else { 0. };
    let left = if show_left {
        state
            .kb
            .left_width
            .min((space - reserve - 336.).max(KB_LEFT_MIN_W))
    } else {
        0.
    };
    let right = if show_right {
        state
            .kb
            .inspector
            .width
            .min((space - left - 336.).max(KB_RIGHT_MIN_W))
    } else {
        0.
    };
    let center = space - left - right;
    let split = if state.kb.split_mode == KbSplitMode::Horizontal && center < SIDE_BY_SIDE_MIN {
        KbSplitMode::Vertical
    } else {
        state.kb.split_mode
    };
    WorkspaceLayout {
        left,
        right,
        center,
        split,
    }
}

/// Entry point rendered inside `ui/mod.rs` when `state.nav == PrimaryNav::KnowledgeBase`.
pub fn build_kb_workspace(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    width: f32,
) -> El {
    let size = layout(state, width);
    let kb_t = KbTheme::from_pigcode(t);

    let show_left = state.kb.left_open;
    let show_right = !state.kb.settings_open && state.kb.inspector.open;

    let mut panes = row()
        .key("kb-workspace-root")
        .role("main")
        .label("Pigcode 知识库工作区")
        .focusable(true)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.content_bg)
        .on_key_preview(|s: &mut DesktopState, ev, tx| s.kb_handle_document_key(ev, tx))
        .on_key(|s: &mut DesktopState, ev, tx| s.kb_handle_document_key(ev, tx));

    #[cfg(target_os = "macos")]
    {
        // A dedicated knowledge-base window can mount without a rail click.
        panes = panes.on_mount(|s: &mut DesktopState, tx| {
            s.kb.edit_frames.prime();
            tx.live_only();
        });
    }

    if show_left {
        panes = panes
            .child(left_pane::build_kb_left_pane(state, t, layer).w(size.left))
            .child(side_rule(state, KbSplitterId::LeftPane, t));
    }

    if state.kb.settings_open {
        panes = panes.child(settings_panel::build_kb_settings_view(state, t, layer));
    } else {
        panes = panes.child(center_pane::build_kb_center_workspace(
            state, t, &kb_t, layer, &size,
        ));
    }

    if show_right {
        panes = panes
            .child(side_rule(state, KbSplitterId::RightInspector, t))
            .child(inspector::build_kb_right_inspector(state, t).w(size.right));
    }

    // Lay hit targets over the finished panels, never between them.
    if show_left {
        panes = panes.child(Axis::Columns.at(side_grip(KbSplitterId::LeftPane), size.left));
    }
    if show_right {
        panes = panes.child(
            side_grip(KbSplitterId::RightInspector)
                .pin(None, Some(0.), Some(size.right - divider::PAD), Some(0.))
                .w(divider::GRIP),
        );
    }
    if let Some(drag) = &state.kb.split.tab_drag
        && !state.kb.settings_open
    {
        layer.push(drag.preview(state, t));
    }
    if !state.kb.settings_open {
        links::show_menu(state, t, layer);
    }
    settings_panel::mount_kb_manage_modal(state, t, layer);

    panes
}

fn side_rule(state: &DesktopState, id: KbSplitterId, t: &PigcodeTheme) -> El {
    let (key, handle, _) = side_labels(id);
    Axis::Columns
        .rule(t, handle, true, state.kb.active_splitter == Some(id))
        .key(key)
}

fn side_labels(id: KbSplitterId) -> (&'static str, &'static str, &'static str) {
    match id {
        KbSplitterId::LeftPane => ("kb-divider-left", "kb-splitter-left", "调整知识库目录宽度"),
        KbSplitterId::RightInspector => (
            "kb-divider-right",
            "kb-splitter-right",
            "调整右侧检查器宽度",
        ),
    }
}

fn side_grip(id: KbSplitterId) -> El {
    let (_, key, label) = side_labels(id);
    let width = move |s: &DesktopState| {
        let current = layout(s, s.content_width);
        match id {
            KbSplitterId::LeftPane => current.left,
            KbSplitterId::RightInspector => current.right,
        }
    };
    let resize = move |s: &mut DesktopState, origin: f32, delta: f32| match id {
        KbSplitterId::LeftPane => {
            s.kb.left_width = (origin + delta).clamp(KB_LEFT_MIN_W, KB_LEFT_MAX_W)
        }
        KbSplitterId::RightInspector => {
            s.kb.inspector.width = (origin - delta).clamp(KB_RIGHT_MIN_W, KB_RIGHT_MAX_W)
        }
    };
    Axis::Columns
        .handle(key, label)
        .on_key(move |s: &mut DesktopState, ev, tx| {
            let Some(delta) = Axis::Columns.step(ev) else {
                return false;
            };
            resize(s, width(s), delta);
            tx.instant();
            true
        })
        .on_double_press_tx(move |s: &mut DesktopState, tx| {
            match id {
                KbSplitterId::LeftPane => s.kb.left_width = KB_LEFT_DEFAULT_W,
                KbSplitterId::RightInspector => s.kb.inspector.width = KB_RIGHT_DEFAULT_W,
            }
            tx.instant();
        })
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            match d.phase {
                Phase::Down => {
                    s.kb.active_splitter = Some(id);
                    s.kb.splitter_drag_origin = width(s);
                    d.data = match id {
                        KbSplitterId::LeftPane => s.kb.left_width,
                        KbSplitterId::RightInspector => s.kb.inspector.width,
                    };
                }
                Phase::Move => resize(s, s.kb.splitter_drag_origin, d.dx),
                Phase::Up => {
                    if d.cancelled() {
                        resize(s, d.data, 0.);
                    }
                    s.kb.active_splitter = None;
                }
            }
            tx.instant();
        })
}
