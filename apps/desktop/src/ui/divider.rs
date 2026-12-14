//! Panel boundaries reserve one layout point. Pointer input lives in a
//! transparent overlay so a wider target never interrupts header rules.
use super::theme::PigcodeTheme;
use rune::{Color, Cursor, El, Key, KeyEvent, Transition, el};

pub(super) const LINE: f32 = 1.;
pub(super) const PAD: f32 = 4.;
pub(super) const GRIP: f32 = LINE + 2. * PAD;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Axis {
    Columns,
    Rows,
}

pub(super) fn ink(t: &PigcodeTheme, hovered: bool, dragging: bool) -> Color {
    if dragging {
        t.focus_border.alpha(0.55)
    } else if hovered {
        t.focus_border.alpha(0.32)
    } else {
        t.hairline
    }
}

impl Axis {
    pub(super) fn rule(self, t: &PigcodeTheme, visible: bool, hovered: bool, dragging: bool) -> El {
        let size = if visible { LINE } else { 0. };
        let line = el()
            .fill(if visible {
                ink(t, hovered, dragging)
            } else {
                Color::TRANSPARENT
            })
            .transition(Transition::none())
            .a11y_hidden();
        let line = if !hovered && !dragging {
            line.hairline()
        } else {
            line
        };
        match self {
            Self::Columns => line.w(size).min_w(size).h_full(),
            Self::Rows => line.h(size).min_h(size).w_full(),
        }
    }

    pub(super) fn handle(self, key: &'static str, label: &'static str) -> El {
        el().key(key)
            .role("separator")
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
    Axis::Columns.rule(t, true, false, false)
}
