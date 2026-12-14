//! Panel boundaries reserve one layout point. Pointer input lives in a
//! transparent overlay so a wider target never interrupts header rules.
use super::theme::PigcodeTheme;
use crate::state::SplitterId;
use rune::{Color, Cursor, El, Key, KeyEvent, Transition, el};

pub(super) const LINE: f32 = 1.;
pub(super) const PAD: f32 = 4.;
pub(super) const GRIP: f32 = LINE + 2. * PAD;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Axis {
    Columns,
    Rows,
}

pub(super) fn ink(t: &PigcodeTheme, dragging: bool) -> Color {
    t.focus_border.alpha(if dragging { 0.55 } else { 0.32 })
}

pub(super) fn handle_key(id: SplitterId) -> &'static str {
    match id {
        SplitterId::Sidebar => "sidebar-splitter-handle",
        SplitterId::Workbench => "workbench-splitter-handle",
        SplitterId::Terminal => "terminal-splitter-handle",
        SplitterId::FileExplorer => "wb-files-explorer-splitter",
    }
}

impl Axis {
    // Let Rune own hover lifetime. Persisting it in a pane would leak the
    // last highlight across a drag, remount or application focus change.
    pub(super) fn rule(
        self,
        t: &PigcodeTheme,
        key: &'static str,
        visible: bool,
        active: bool,
    ) -> El {
        let mut slot = el().transition(Transition::none()).a11y_hidden();
        let size = if visible { LINE } else { 0. };
        slot = match self {
            Self::Columns => slot.w(size).min_w(size).h_full(),
            Self::Rows => slot.h(size).min_h(size).w_full(),
        };
        if !visible {
            return slot;
        }
        let line = |color| {
            el().absolute(0., 0.)
                .w_full()
                .h_full()
                .fill(color)
                .transition(Transition::none())
                .inert()
                .a11y_hidden()
        };
        if active {
            slot.child(line(ink(t, true)))
        } else {
            slot.hover_group_shared(key)
                .hover_group_pointer()
                .hover_motion_within(rune::Anim::INSTANT, rune::Anim::INSTANT)
                .child(line(t.hairline).hairline().group_opacity(1., 0.))
                .child(line(ink(t, false)).group_opacity(0., 1.))
        }
    }

    pub(super) fn handle(self, key: &'static str, label: &'static str) -> El {
        el().key(key)
            .role("separator")
            .hover_group_shared(key)
            .hover_group_pointer()
            .hover_motion_within(rune::Anim::INSTANT, rune::Anim::INSTANT)
            .label(label)
            .hit()
            .focusable(true)
            .keyboard_focus_only()
            .preserve_focus_on_press(true)
            .fill(Color::TRANSPARENT)
            .cursor(match self {
                Self::Columns => Cursor::ResizeEw,
                Self::Rows => Cursor::ResizeNs,
            })
            .transition(Transition::none())
    }

    pub(super) fn at(self, handle: El, offset: f32) -> El {
        match self {
            Self::Columns => handle.absolute(offset - PAD, 0.).w(GRIP).h_full(),
            Self::Rows => handle.absolute(0., offset - PAD).h(GRIP).w_full(),
        }
    }

    pub(super) fn step(self, ev: &KeyEvent) -> Option<f32> {
        match (self, &ev.key) {
            (Self::Columns, Key::Left) | (Self::Rows, Key::Up) => Some(-16.),
            (Self::Columns, Key::Right) | (Self::Rows, Key::Down) => Some(16.),
            _ => None,
        }
    }
}

pub(super) fn static_column(t: &PigcodeTheme) -> El {
    el().w(LINE)
        .min_w(LINE)
        .h_full()
        .fill(t.hairline)
        .hairline()
        .a11y_hidden()
}
