//! Every line of an expanded diff must be reachable before restoring a
//! backup or approving a change. Only build the visible part of long diffs.
use std::borrow::Cow;

use rune::{El, GrowthSpec, ScrollSpec, col, memo, text};

use crate::state::DesktopState;
use crate::ui::theme::PigcodeTheme;

pub(super) fn preview(key: String, source: &str, t: &PigcodeTheme) -> El {
    let paint = (
        t.cv_code_block_bg,
        t.text_secondary,
        t.text_muted,
        t.success,
        t.danger,
        t.ty_small,
        t.ty_cv_mono_sm,
    );
    memo(format!("{key}-scroll"), (source, paint), || {
        let mut content = col()
            .w_full()
            .min_h(0.)
            .max_h(300.)
            .padding(8.)
            .gap(2.)
            .radius(6.)
            .fill(t.cv_code_block_bg)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });

        if source.trim().is_empty() {
            return content.child(
                text("与当前内容无差异")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        }
        // Unlike the removed line "--- ..." and its added counterpart,
        // only the first two lines can be diff file headers.
        let headers = source.starts_with("--- ")
            && source.lines().nth(1).is_some_and(|s| s.starts_with("+++ "));
        if source.lines().nth(24).is_none() {
            for (i, value) in source.lines().enumerate() {
                content = content.child(build_line(i, value, headers, t));
            }
            return content;
        }
        // Byte offsets are immutable until the diff changes. Do not clone
        // every line (or walk the prefix) when scrolling near the bottom.
        let mut offsets = vec![0];
        for (i, _) in source.match_indices('\n') {
            if i + 1 < source.len() {
                offsets.push(i + 1);
            }
        }
        let len = offsets.len();
        offsets.push(source.len());
        let source = source.to_owned();
        let row_key = key.clone();
        let theme = t.clone();
        let rows = col()
            .key(format!("{key}-rows"))
            .w_full()
            .gap(2.)
            .growth(GrowthSpec::default())
            .virtual_rows(
                len,
                18.,
                move |_: &DesktopState, i| Cow::Owned(format!("{row_key}-line-{i}")),
                move |_: &DesktopState, i| {
                    let raw = &source[offsets[i]..offsets[i + 1]];
                    build_line(i, raw.trim_end_matches(['\r', '\n']), headers, &theme)
                },
            )
            .virtual_rows_version(len)
            .virtual_overscan(0.35, 0.12);
        content.h(300.).child(rows)
    })
}

fn build_line(i: usize, value: &str, headers: bool, t: &PigcodeTheme) -> El {
    let header = headers && i < 2;
    let color = if header {
        t.text_muted
    } else if value.starts_with('+') {
        t.success
    } else if value.starts_with('-') {
        t.danger
    } else if value.starts_with("@@") {
        t.text_secondary
    } else {
        t.text_muted
    };
    let label = text(value.to_owned())
        .font(t.ty_cv_mono_sm)
        .color(color)
        .w_full();
    if header {
        label.help(value).truncate()
    } else {
        label.wrap_anywhere()
    }
}
