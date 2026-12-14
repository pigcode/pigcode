//! Pure Rune UI chrome helpers for the Desktop Live Preview PoC:
//! - YAML frontmatter collapsible summary strip
//! - Embed preview cards (Image asset vector diagram & Note transclusion card)
//! - Math (`$$...$$`) and Mermaid (` ```mermaid `) rich preview cards
//! - Floating `[[` / `/` completion popup card
//! - Floating `on_link_hover` wikilink preview card
//!
//! Strictly adheres to Pigcode RFC 04 monochrome graphite aesthetics (0.5px hairlines,
//! neutral active pills, soft ambient shadow only on floating overlays, zero nameless a11y controls).

use rune::{Anim, Color, El, Transition, Tx, col, el, hairline, icon, row, text};

use crate::kb_poc::catalog::{KbNoteSummary, KbPopupItem, lookup_note};
use crate::kb_poc::style::KbTheme;
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;

/// Renders a quiet collapsible YAML frontmatter property strip above the note body.
#[must_use]
pub fn build_frontmatter_strip<S: 'static>(
    yaml: &str,
    expanded: bool,
    t: &KbTheme,
    on_toggle: impl Fn(&mut S) + 'static,
) -> El {
    let pairs = parse_simple_yaml_pairs(yaml);
    let summary_text = if pairs.is_empty() {
        "笔记属性（YAML Frontmatter）".to_owned()
    } else {
        format!("笔记属性 · {} 项", pairs.len())
    };

    let header = row()
        .key("kb-frontmatter-toggle")
        .role("button")
        .label(if expanded {
            "折叠笔记属性"
        } else {
            "展开笔记属性"
        })
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .cursor(t.interactive_cursor)
        .hover(t.surface_subtle)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .transition(Transition::none())
        .on_press(on_toggle)
        .child(
            icon(
                if expanded {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                12.0,
            )
            .color(t.text_muted)
            .a11y_hidden(),
        )
        .child(
            text(summary_text)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .single_line(),
        )
        .child(el().grow(1.0))
        .child(
            text("YAML 隔离区")
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line(),
        );

    let mut card = col()
        .key("kb-frontmatter-strip")
        .role("region")
        .label("笔记前置属性")
        .w_full()
        .mb(12.0)
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.surface_subtle.alpha(0.55))
        .child(header);

    if expanded && !pairs.is_empty() {
        card = card.child(hairline(t.hairline).w_full().a11y_hidden());
        let mut body = col().w_full().px(12.0).py(8.0).gap(5.0);
        for (k, v) in pairs {
            body = body.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .items_start()
                    .child(
                        text(k)
                            .w(88.0)
                            .min_w(88.0)
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .single_line(),
                    )
                    .child(
                        text(v)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            );
        }
        card = card.child(body);
    }

    card
}

fn parse_simple_yaml_pairs(yaml: &str) -> Vec<(String, String)> {
    yaml.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let (k, v) = trimmed.split_once(':')?;
            let k = k.trim();
            let v = v.trim();
            if k.is_empty() {
                None
            } else {
                Some((k.to_owned(), v.to_owned()))
            }
        })
        .collect()
}

/// Renders a clean native diagram preview card for an `![[assets/...]]` image embed.
#[must_use]
pub fn build_image_embed_preview(target: &str, alias: Option<&str>, t: &KbTheme) -> El {
    let caption = alias.filter(|a| !a.is_empty()).unwrap_or(target);
    let node_box = |label: &'static str| {
        el().px(14.0)
            .py(8.0)
            .radius(6.0)
            .fill(t.surface_active)
            .border(0.5, t.control_border)
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .single_line(),
            )
    };
    let arrow = || {
        text("→")
            .font(t.ty_caption)
            .color(t.text_muted)
            .a11y_hidden()
    };

    let graphic = row()
        .w_full()
        .h(84.0)
        .px(16.0)
        .gap(10.0)
        .center()
        .child(node_box("DocumentBuffer"))
        .child(arrow())
        .child(node_box("project_block"))
        .child(arrow())
        .child(node_box("El::virtual_rows"));

    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.surface_subtle)
        .child(graphic)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .child(
                    icon(&icons::FILE_IMAGE, 12.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(caption.to_owned())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text("嵌入图片预览")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                ),
        )
}

/// Renders a transclusion preview card for an `![[note#heading]]` note embed.
#[must_use]
pub fn build_note_embed_preview<S: 'static>(
    target: &str,
    alias: Option<&str>,
    t: &KbTheme,
    on_open: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let found = lookup_note(target);
    let title = alias
        .filter(|a| !a.is_empty())
        .or_else(|| found.map(|n| n.title))
        .unwrap_or(target);
    let excerpt = found
        .map(|n| n.excerpt)
        .unwrap_or("（示例知识库中未找到目标笔记，保存后将自动建立反向链接索引）");

    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.surface_subtle.alpha(0.7))
        .px(12.0)
        .py(9.0)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    icon(&icons::FILE_TEXT, 12.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(title.to_owned())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    el().role("button")
                        .label(format!("打开嵌入笔记 {title}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .cursor(t.interactive_cursor)
                        .hover(t.surface_active)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press_tx(on_open)
                        .child(
                            text("打开")
                                .font(t.ty_small)
                                .color(t.text_secondary)
                                .single_line(),
                        ),
                ),
        )
        .child(
            text(excerpt.to_owned())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w_full()
                .wrap(),
        )
}

/// Renders a clean formatted preview box for a `$$...$$` display math block.
#[must_use]
pub fn build_math_preview_card(formula: &str, t: &KbTheme) -> El {
    let display = formula.trim();
    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.code_bg)
        .px(14.0)
        .py(10.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("LaTeX 公式块")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                )
                .child(el().grow(1.0))
                .child(
                    text("点击编辑源码")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                ),
        )
        .child(
            el().w_full().py(4.0).center().child(
                text(if display.is_empty() {
                    "$$ ... $$".to_owned()
                } else {
                    display.to_owned()
                })
                .font(t.ty_code)
                .color(t.text_primary),
            ),
        )
}

/// Renders a structured monochrome preview card for a ` ```mermaid ` diagram block.
#[must_use]
pub fn build_mermaid_preview_card(diagram_src: &str, t: &KbTheme) -> El {
    let first_line = diagram_src
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("flowchart");
    let edge_count = diagram_src
        .lines()
        .filter(|l| l.contains("-->") || l.contains("->>") || l.contains("->"))
        .count();

    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.code_bg)
        .px(14.0)
        .py(10.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    icon(&icons::GIT_BRANCH, 12.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(format!("Mermaid · {first_line}"))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .single_line(),
                )
                .child(el().grow(1.0))
                .child(
                    text(format!("{edge_count} 条连线 · 点击编辑源码"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                ),
        )
        .child(
            text(diagram_src.trim().to_owned())
                .font(t.ty_code)
                .color(t.text_secondary)
                .w_full(),
        )
}

/// Fixed geometry constants for deterministic completion popup placement (zero overlap above/below).
pub const POPUP_HEADER_H: f32 = 28.0;
pub const POPUP_ROW_H: f32 = 44.0;
pub const POPUP_ROW_GAP: f32 = 1.0;
pub const POPUP_CHROME_H: f32 = POPUP_HEADER_H + 1.0 + 8.0 + 2.0; // header + hairline + list py(4)*2 + border

/// Computes the exact rendered pixel height of the completion popup for `visible_rows` items.
#[must_use]
pub fn completion_popup_height(visible_rows: usize) -> f32 {
    if visible_rows == 0 {
        POPUP_CHROME_H + 34.0
    } else {
        POPUP_CHROME_H
            + (visible_rows as f32) * POPUP_ROW_H
            + (visible_rows.saturating_sub(1) as f32) * POPUP_ROW_GAP
    }
}

/// Parameters for rendering the floating `[[` / `/` completion popup card.
pub struct CompletionPopupProps<'a> {
    pub title: &'static str,
    pub query: &'a str,
    pub items: &'a [KbPopupItem],
    pub active_idx: usize,
    pub anchor: [f32; 2],
    pub max_rows: usize,
}

/// Renders the floating `[[` / `/` completion popup card (zero IME conflict; keyboard selectable).
#[must_use]
pub fn build_completion_popup<S: 'static>(
    props: CompletionPopupProps<'_>,
    t: &KbTheme,
    pt: &PigcodeTheme,
    on_pick: impl Fn(&mut S, usize, &mut Tx) + Clone + 'static,
) -> El {
    let CompletionPopupProps {
        title,
        query,
        items,
        active_idx,
        anchor: [anchor_x, anchor_y],
        max_rows,
    } = props;
    let max_visible = max_rows.clamp(1, 6);
    let mut list = col().w_full().py(4.0).gap(POPUP_ROW_GAP);
    if items.is_empty() {
        list = list.child(
            el().w_full().h(34.0).px(10.0).center_y().child(
                text(format!("无匹配项「{query}」"))
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        let win_start = if items.len() <= max_visible {
            0
        } else {
            let clamped_active = active_idx.min(items.len() - 1);
            clamped_active
                .saturating_sub(max_visible - 1)
                .min(items.len() - max_visible)
        };
        let win_end = (win_start + max_visible).min(items.len());
        for (idx, item) in items[win_start..win_end]
            .iter()
            .enumerate()
            .map(|(o, it)| (win_start + o, it))
        {
            let selected = idx == active_idx;
            let pick_cb = on_pick.clone();
            let mut row_el = row()
                .key(format!("kb-popup-item-{idx}"))
                .role("option")
                .label(format!("{} {}", item.title, item.subtitle))
                .w_full()
                .h(POPUP_ROW_H)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(5.0)
                .cursor(t.interactive_cursor)
                .fill(if selected {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut S, tx: &mut Tx| pick_cb(s, idx, tx))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(item.title.clone())
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate(),
                        )
                        .child(
                            text(item.subtitle.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                )
                .child(
                    el().px(5.0)
                        .py(1.5)
                        .radius(4.0)
                        .fill(t.surface_subtle)
                        .child(
                            text(item.badge)
                                .font(t.ty_small)
                                .color(t.text_secondary)
                                .single_line(),
                        ),
                );
            if !selected {
                row_el = row_el.hover(t.surface_subtle);
            }
            list = list.child(row_el);
        }
    }

    col()
        .key("kb-completion-popup")
        .role("listbox")
        .label(title)
        .absolute(anchor_x, anchor_y)
        .w(340.0)
        .radius(8.0)
        .fill(t.surface_elevated)
        .border(0.5, t.control_border)
        .box_shadow(pt.overlay_shadow_ambient)
        .box_shadow(pt.overlay_shadow_key)
        .px(4.0)
        .child(
            row()
                .w_full()
                .h(POPUP_HEADER_H)
                .px(8.0)
                .center_y()
                .child(
                    text(title)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                )
                .child(el().grow(1.0))
                .child(
                    text("↑↓ 选择 · Enter 确认 · Esc 取消")
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                ),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(list)
}

/// Renders the floating wikilink hover preview card anchored cleanly below/above `link_rect`.
#[must_use]
pub fn build_link_hover_card(
    target: &str,
    link_rect: [f32; 4],
    viewport_w: f32,
    viewport_h: f32,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let card_w = 320.0_f32;
    let est_h = 148.0_f32;
    let x = link_rect[0].clamp(16.0, (viewport_w - card_w - 16.0).max(16.0));
    let below_y = link_rect[1] + link_rect[3] + 6.0;
    let y = if below_y + est_h <= viewport_h - 12.0 {
        below_y
    } else {
        (link_rect[1] - est_h - 6.0).max(48.0)
    };

    let note: Option<&KbNoteSummary> = lookup_note(target);
    let heading = note.map_or(target, |n| n.title);
    let path_label = note.map_or(target, |n| n.path);
    let excerpt = note.map_or(
        "外部链接或未建档双链；按 ⌘+点击 可直接打开或创建该目标。",
        |n| n.excerpt,
    );

    col()
        .key("kb-link-hover-card")
        .role("tooltip")
        .label(format!("双链预览 {heading}"))
        .inert()
        .absolute(x, y)
        .w(card_w)
        .radius(8.0)
        .fill(t.surface_elevated)
        .border(0.5, t.control_border)
        .box_shadow(pt.overlay_shadow_ambient)
        .box_shadow(pt.overlay_shadow_key)
        .px(12.0)
        .py(10.0)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::LINK, 12.0).color(t.text_muted).a11y_hidden())
                .child(
                    text(heading.to_owned())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        )
        .child(
            text(path_label.to_owned())
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line()
                .truncate(),
        )
        .child(
            text(excerpt.to_owned())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            text("⌘+点击跳转（阅读态直接点击）")
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line(),
        )
}
