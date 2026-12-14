//! Knowledge-base controls use the same surfaces and immediate pointer
//! feedback as the workbench. Hover and pressed colors already carry alpha.
use pigcode_protocol::kb::KbViewLayout;
use rune::{Anim, Color, El, Icon, el, icon, row, text};

use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;

pub(super) const BAR_HEIGHT: f32 = 40.;
pub(super) const CONTROL_HEIGHT: f32 = 26.;
pub(super) const RADIUS: f32 = 6.;

pub(super) fn control(element: El, selected: bool, t: &PigcodeTheme) -> El {
    let element = instant_interactive(element)
        .cursor(t.interactive_cursor())
        .radius(RADIUS)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);
    if selected {
        element.fill(t.surface_active)
    } else {
        element
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.selected)
    }
}

/// Identical marks in notes and the library task list. The caller owns
/// the hit area and accessible checkbox semantics.
pub(super) fn task_mark(done: bool, t: &PigcodeTheme) -> El {
    let ink = if done { t.text_secondary } else { t.text_muted };
    el().size(16., 16.)
        .radius(4.)
        .center()
        .border(1., ink)
        .fill(if done { ink } else { Color::TRANSPARENT })
        .children(done.then(|| {
            icon(&crate::ui::icons::CHECK, 12.)
                .color(t.content_bg)
                .a11y_hidden()
        }))
        .a11y_hidden()
}

pub(super) fn toolbar_button(
    key: impl Into<String>,
    label: &str,
    glyph: &'static Icon,
    active: bool,
    t: &PigcodeTheme,
) -> El {
    control(
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .size(CONTROL_HEIGHT, CONTROL_HEIGHT)
            .center()
            .child(
                icon(glyph, 14.)
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .a11y_hidden(),
            ),
        active,
        t,
    )
}

/// Shared by tabs, the sidebar and the view switcher. The symbol follows the layout.
pub(super) fn view_icon(layout: KbViewLayout) -> &'static Icon {
    match layout {
        KbViewLayout::Table => &super::ICON_TABLE,
        KbViewLayout::Card => &crate::ui::icons::LAYOUT_GRID,
        KbViewLayout::Board => &KANBAN,
    }
}

static KANBAN: Icon = Icon {
    name: "pigcode-kb-board",
    view: 24.,
    body: r#"<rect x="3" y="4" width="18" height="16" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M8 8v5m4-5v8m4-8v3" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub(super) fn menu_item(
    key: impl Into<String>,
    label: &'static str,
    glyph: &'static Icon,
    destructive: bool,
    t: &PigcodeTheme,
) -> El {
    control(
        row()
            .key(key)
            .role("menuitem")
            .label(label)
            .w_full()
            .h(30.)
            .px(8.)
            .gap(8.)
            .center_y()
            .child(
                icon(glyph, 13.)
                    .color(if destructive {
                        t.danger
                    } else {
                        t.text_secondary
                    })
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(if destructive {
                        t.danger
                    } else {
                        t.text_primary
                    })
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            ),
        false,
        t,
    )
}

/// On a text-heavy surface even a faint second line of glyphs impairs legibility.
pub(super) fn menu(content: El, t: &PigcodeTheme) -> El {
    rune_kit::popover::raised(&t.kit, content, 10.)
        .fill(t.elevated_bg.alpha(1.))
        .on_press(|_: &mut crate::state::DesktopState| {})
}

/// Show links as their visible labels in navigation previews. The source and
/// destination paths are kept untouched for editing, navigation and tooltips.
pub(super) fn excerpt(raw: &str) -> String {
    use pigcode_kb::{ByteRange, InlineNode, parse_inline};
    let raw = pigcode_kb::split_trailing_block_id(raw).map_or(raw, |(body, _)| body);
    if !raw.contains('[') {
        return raw.to_owned();
    }
    let (prefix, raw) = if let Some(task) = raw.strip_prefix("- [ ] ") {
        ("☐ ", task)
    } else if let Some(task) = raw
        .strip_prefix("- [x] ")
        .or_else(|| raw.strip_prefix("- [X] "))
    {
        ("☑ ", task)
    } else {
        ("", raw)
    };
    let mut result = String::with_capacity(raw.len() + prefix.len());
    result.push_str(prefix);
    let mut at = 0;
    for node in parse_inline(
        raw,
        ByteRange {
            start: 0,
            end: raw.len(),
        },
    ) {
        let range = node.range();
        let label = match &node {
            InlineNode::Wikilink { target, alias, .. } => alias
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| target.rsplit('/').next().unwrap_or(target)),
            InlineNode::Link { label_range, .. } => &raw[label_range.start..label_range.end],
            _ => continue,
        };
        if label.trim().is_empty() {
            continue;
        }
        result.push_str(&raw[at..range.start]);
        result.push_str(label);
        at = range.end;
    }
    result.push_str(&raw[at..]);
    result
}
