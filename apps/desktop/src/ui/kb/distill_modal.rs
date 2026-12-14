//! Thread -> Knowledge Base one-click Distill modal (`kb.distill.preview` / `kb.distill.commit`),
//! adhering strictly to `agents/desktop-settings-style.md` (flat hairline form, zero nested cards,
//! monochrome graphite styling, progressive disclosure).

use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, TextArea, popover, scrim};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_primary_btn, pill_secondary_btn, settings_field_input,
};
use crate::ui::theme::PigcodeTheme;

/// Mounts the global 「沉淀到知识库」 overlay modal (accessible directly from `PrimaryNav::Home`
/// assistant turn actions as well as the Knowledge Base workspace).
pub fn mount_kb_distill_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.kb.distill.open {
        return;
    }
    let cursor = t.interactive_cursor();
    let d = &state.kb.distill;

    let backdrop = el()
        .key("kb-distill-modal-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(if t.dark {
            Color::BLACK.alpha(0.48)
        } else {
            Color::BLACK.alpha(0.22)
        })
        .on_press(|s: &mut DesktopState| {
            s.kb_close_distill_modal();
        })
        .a11y_hidden();

    let active_kb_name = d
        .kb_id
        .as_ref()
        .and_then(|id| state.kb.kb_by_id(id))
        .map(|k| k.name.clone())
        .unwrap_or_else(|| "选择知识库".to_owned());

    let active_type_name = d
        .note_type
        .as_deref()
        .and_then(|slug| {
            d.kb_id
                .as_ref()
                .and_then(|id| state.kb.caches.get(id))
                .and_then(|c| c.note_types.iter().find(|nt| nt.slug == slug))
                .map(|nt| nt.name.clone())
        })
        .or_else(|| d.note_type.clone())
        .unwrap_or_else(|| "不指定类型".to_owned());

    // KB picker trigger
    let kb_trigger = instant_interactive(
        row()
            .key("kb-distill-kb-picker")
            .role("button")
            .label(format!("选择目标知识库：{active_kb_name}"))
            .cursor(cursor)
            .h(30.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .radius(8.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| {
                s.kb.distill.type_picker_open = false;
                s.kb.distill.kb_picker_open = !s.kb.distill.kb_picker_open;
            })
            .child(
                text(active_kb_name)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .max_w(200.0),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 11.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
    );

    // Optional Note Type picker trigger
    let type_trigger = instant_interactive(
        row()
            .key("kb-distill-type-picker")
            .role("button")
            .label(format!("选择笔记类型：{active_type_name}"))
            .cursor(cursor)
            .h(30.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .radius(8.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| {
                s.kb.distill.kb_picker_open = false;
                s.kb.distill.type_picker_open = !s.kb.distill.type_picker_open;
            })
            .child(
                text(active_type_name)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .max_w(160.0),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 11.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
    );

    // Header
    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            text("沉淀到知识库")
                .font(t.ty_page_title)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(instant_interactive(
            el().key("kb-distill-close-btn")
                .role("button")
                .label("关闭沉淀对话框")
                .cursor(cursor)
                .size(26.0, 26.0)
                .radius(6.0)
                .center()
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.kb_close_distill_modal())
                .child(icon(&icons::CLOSE, 13.0).color(t.text_muted).a11y_hidden()),
        ));

    // Provenance caption
    let provenance_text = {
        let th_str = d
            .thread_id
            .as_ref()
            .map(|id| id.0.as_str())
            .unwrap_or("当前会话");
        match &d.run_id {
            Some(rid) => format!("来源溯源：会话 {th_str} · Run {}", rid.0),
            None => format!("来源溯源：会话 {th_str}"),
        }
    };

    let body_editor = el()
        .key("kb-distill-body-wrap")
        .w_full()
        .h(184.0)
        .px(10.0)
        .py(8.0)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextArea::new(&d.body_edit)
                .plain()
                .label("沉淀正文内容")
                .placeholder("正在生成沉淀草稿，或直接编辑 Markdown 正文…")
                .width(None)
                .rows(8)
                .line_home_end(true)
                .on_edit(|s: &mut DesktopState| &mut s.kb.distill.body_edit)
                .build(&t.kit)
                .key("kb-distill-body-input"),
        );

    let footer = row()
        .w_full()
        .pt(6.0)
        .gap(8.0)
        .center_y()
        .child(
            text(if d.loading {
                "正在提取会话精华…"
            } else if d.committing {
                "正在写入知识库…"
            } else {
                &provenance_text
            })
            .font(t.ty_small)
            .color(t.text_muted)
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
        )
        .child(pill_secondary_btn(
            "kb-distill-cancel-btn",
            "取消",
            None,
            false,
            t,
            |s| s.kb_close_distill_modal(),
        ))
        .child(pill_primary_btn(
            "kb-distill-commit-btn",
            if d.committing {
                "正在沉淀…"
            } else {
                "沉淀并打开"
            },
            t,
            |s| s.kb_submit_distill_commit(),
        ));

    let card = col()
        .key("kb-distill-modal-card")
        .role("dialog")
        .label("沉淀会话到知识库")
        .w(560.0)
        .max_w(560.0)
        .shrink()
        .padding(22.0)
        .gap(12.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(t.elevated_bg.alpha(1.0))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text("目标知识库").font(t.ty_caption).color(t.text_muted))
                        .child(kb_trigger),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text("笔记类型").font(t.ty_caption).color(t.text_muted))
                        .child(type_trigger),
                ),
        )
        .child(distill_field_row(
            "标题",
            settings_field_input(
                None,
                10.0,
                &d.title_edit,
                "笔记标题",
                "输入沉淀笔记标题",
                t,
                |s| &mut s.kb.distill.title_edit,
            ),
            t,
        ))
        .child(distill_field_row(
            "保存路径",
            settings_field_input(
                None,
                10.0,
                &d.rel_path_edit,
                "笔记保存路径",
                "inbox/distilled-note.md",
                t,
                |s| &mut s.kb.distill.rel_path_edit,
            ),
            t,
        ))
        .child(distill_field_row(
            "标签",
            settings_field_input(
                None,
                10.0,
                &d.tags_edit,
                "笔记标签",
                "逗号分隔，例如：架构, 复盘",
                t,
                |s| &mut s.kb.distill.tags_edit,
            ),
            t,
        ))
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("正文预览").font(t.ty_caption).color(t.text_secondary))
                .child(body_editor),
        )
        .child(footer);

    let wrapper = col()
        .key("kb-distill-modal-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .child(card);

    layer.push(backdrop);
    layer.push(wrapper);

    // Popover: Target KB selector
    if d.kb_picker_open {
        let mut menu = col()
            .key("kb-distill-kb-menu")
            .w(240.0)
            .max_h(260.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for kb in state
            .kb
            .kbs
            .iter()
            .filter(|kb| d.host_id.as_ref() == Some(&kb.host_id))
        {
            let selected = d.kb_id.as_ref() == Some(&kb.id);
            let kid = kb.id.clone();
            let hid = kb.host_id.clone();
            menu = menu.child(instant_interactive(
                row()
                    .key(format!("kb-distill-kb-opt-{}", kb.id.0))
                    .role("menuitem")
                    .label(format!("选择知识库 {}", kb.name))
                    .cursor(cursor)
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if selected {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.distill.kb_picker_open = false;
                        s.kb.distill.kb_id = Some(kid.clone());
                        s.kb.distill.host_id = Some(hid.clone());
                        s.kb.distill.note_type = None;
                        s.kb_ensure_types_loaded_for(&hid, &kid);
                        s.kb_refresh_distill_preview();
                    })
                    .child(
                        text(kb.name.clone())
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0),
                    )
                    .children(selected.then(|| {
                        icon(&icons::CHECK, 12.0)
                            .color(t.text_primary)
                            .a11y_hidden()
                    })),
            ));
        }
        layer.push(
            scrim::<DesktopState>("kb-distill-kb-scrim", |s| {
                s.kb.distill.kb_picker_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, menu, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "kb-distill-kb-picker",
            Placement::BottomStart,
            4.0,
        ));
    }

    // Popover: Note Type selector
    if d.type_picker_open {
        let mut menu = col()
            .key("kb-distill-type-menu")
            .w(200.0)
            .max_h(240.0)
            .padding(6.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        let none_sel = d.note_type.is_none();
        menu = menu.child(instant_interactive(
            row()
                .key("kb-distill-type-opt-none")
                .role("menuitem")
                .label("不指定笔记类型")
                .cursor(cursor)
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .fill(if none_sel {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.kb.distill.type_picker_open = false;
                    s.kb.distill.note_type = None;
                    s.kb_refresh_distill_preview();
                })
                .child(
                    text("不指定类型")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(none_sel.then(|| {
                    icon(&icons::CHECK, 12.0)
                        .color(t.text_primary)
                        .a11y_hidden()
                })),
        ));
        if let Some(kid) = &d.kb_id
            && let Some(cache) = state.kb.caches.get(kid)
        {
            for nt in &cache.note_types {
                let sel = d.note_type.as_deref() == Some(nt.slug.as_str());
                let slug = nt.slug.clone();
                menu = menu.child(instant_interactive(
                    row()
                        .key(format!("kb-distill-type-opt-{}", nt.slug))
                        .role("menuitem")
                        .label(format!("选择类型 {}", nt.name))
                        .cursor(cursor)
                        .w_full()
                        .h(28.0)
                        .px(8.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if sel { t.selected } else { Color::TRANSPARENT })
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.kb.distill.type_picker_open = false;
                            s.kb.distill.note_type = Some(slug.clone());
                            s.kb_refresh_distill_preview();
                        })
                        .child(
                            text(nt.name.clone())
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0),
                        )
                        .children(sel.then(|| {
                            icon(&icons::CHECK, 12.0)
                                .color(t.text_primary)
                                .a11y_hidden()
                        })),
                ));
            }
        }
        layer.push(
            scrim::<DesktopState>("kb-distill-type-scrim", |s| {
                s.kb.distill.type_picker_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, menu, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "kb-distill-type-picker",
            Placement::BottomStart,
            4.0,
        ));
    }
}

fn distill_field_row(label: &'static str, input: El, t: &PigcodeTheme) -> El {
    row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            text(label)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w(56.0),
        )
        .child(el().grow(1.0).shrink().min_w(0.0).child(input))
}
