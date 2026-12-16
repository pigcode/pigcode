//! Review a source-bound excerpt before creating a note. The footer stays
//! accessible while long text and template options scroll independently.
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, TextArea, popover, scrim};

use super::state::{DistillPicker as Picker, KbDistillModalState};
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_primary_btn, pill_secondary_btn, settings_field_input,
};
use crate::ui::theme::PigcodeTheme;

impl Picker {
    fn key(self) -> &'static str {
        match self {
            Self::Library => "kb-distill-kb-picker",
            Self::NoteType => "kb-distill-type-picker",
            Self::Template => "kb-distill-template-picker",
            Self::Answer => "kb-distill-answer-picker",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Library => "目标知识库",
            Self::NoteType => "笔记类型",
            Self::Template => "模板",
            Self::Answer => "所选回答",
        }
    }

    fn trigger(self, value: String, t: &PigcodeTheme) -> El {
        instant_interactive(
            row()
                .key(self.key())
                .role("button")
                .label(format!("{}　{value}", self.label()))
                .help(value.clone())
                .cursor(t.interactive_cursor())
                .h(28.)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .px(10.)
                .gap(6.)
                .center_y()
                .radius(14.)
                .fill(t.field_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    let d = &mut s.kb.distill;
                    if !d.committing {
                        d.picker = (d.picker != Some(self)).then_some(self);
                    }
                })
                .child(
                    text(value)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .min_w(0.)
                        .grow(1.)
                        .shrink(),
                )
                .child(
                    icon(&icons::CHEVRON_DOWN, 11.)
                        .color(t.text_muted)
                        .a11y_hidden(),
                ),
        )
    }
}

fn option(
    key: String,
    label: String,
    selected: bool,
    t: &PigcodeTheme,
    choose: impl Fn(&mut KbDistillModalState) + 'static,
) -> El {
    super::chrome::control(
        row()
            .key(key)
            .role("menuitem")
            .label(label.clone())
            .help(label.clone())
            .checked(selected)
            .h(30.)
            .w_full()
            .px(8.)
            .gap(6.)
            .center_y()
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.)
                    .min_w(0.)
                    .shrink(),
            )
            .children(
                selected.then(|| icon(&icons::CHECK, 12.).color(t.text_primary).a11y_hidden()),
            )
            .on_press(move |s: &mut DesktopState| {
                let d = &mut s.kb.distill;
                d.picker = None;
                if selected || d.committing {
                    return;
                }
                let previous = d.kb_id.clone();
                choose(d);
                if previous != d.kb_id
                    && let (Some(host), Some(kb)) = (d.host_id.clone(), d.kb_id.clone())
                {
                    s.kb_ensure_types_loaded_for(&host, &kb);
                }
                s.kb_refresh_distill_preview();
            }),
        selected,
        t,
    )
}

fn menu(picker: Picker, state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let d = &state.kb.distill;
    let cache = d.kb_id.as_ref().and_then(|k| state.kb.caches.get(k));
    let mut items = col()
        .key(format!("{}-menu", picker.key()))
        .w(if picker == Picker::Answer { 340. } else { 232. })
        .max_h(218.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    match picker {
        Picker::Library => {
            for kb in state
                .kb
                .kbs
                .iter()
                .filter(|kb| Some(&kb.host_id) == d.host_id.as_ref())
            {
                let id = kb.id.clone();
                items = items.child(option(
                    format!("kb-distill-kb-opt-{id}"),
                    kb.name.clone(),
                    d.kb_id.as_ref() == Some(&id),
                    t,
                    move |d| {
                        d.kb_id = Some(id.clone());
                        d.note_type = None;
                        d.template_slug = None;
                        d.plain = false;
                        if d.preview_baseline
                            .as_ref()
                            .is_some_and(|b| b.path != d.rel_path_edit.text)
                        {
                            d.kept_path = true;
                        }
                    },
                ));
            }
        }
        Picker::NoteType => {
            items = items.child(option(
                "kb-distill-type-opt-none".into(),
                "普通笔记".into(),
                d.note_type.is_none(),
                t,
                |d| d.note_type = None,
            ));
            for nt in cache.into_iter().flat_map(|c| &c.note_types) {
                let slug = nt.slug.clone();
                items = items.child(option(
                    format!("kb-distill-type-opt-{slug}"),
                    nt.name.clone(),
                    d.note_type.as_ref() == Some(&slug),
                    t,
                    move |d| d.note_type = Some(slug.clone()),
                ));
            }
        }
        Picker::Template => {
            items = items
                .child(option(
                    "kb-distill-template-default".into(),
                    "使用类型默认模板".into(),
                    !d.plain && d.template_slug.is_none(),
                    t,
                    |d| {
                        d.plain = false;
                        d.template_slug = None;
                    },
                ))
                .child(option(
                    "kb-distill-template-plain".into(),
                    "普通摘录（不套模板）".into(),
                    d.plain,
                    t,
                    |d| {
                        d.plain = true;
                        d.template_slug = None;
                    },
                ));
            for tpl in cache.into_iter().flat_map(|c| &c.templates) {
                let slug = tpl.slug.clone();
                items = items.child(option(
                    format!("kb-distill-template-opt-{slug}"),
                    tpl.name.clone(),
                    d.template_slug.as_ref() == Some(&slug),
                    t,
                    move |d| {
                        d.plain = false;
                        d.template_slug = Some(slug.clone());
                    },
                ));
            }
        }
        Picker::Answer => {
            for (seq, label) in &d.replies {
                let seq = *seq;
                items = items.child(option(
                    format!("kb-distill-answer-{seq}"),
                    format!("#{seq} · {label}"),
                    d.selected_seq == Some(seq),
                    t,
                    move |d| {
                        d.selected_seq = Some(seq);
                        d.full_text = false;
                    },
                ));
            }
        }
    }
    layer.push(
        scrim::<DesktopState>("kb-distill-picker-scrim", |s| s.kb.distill.picker = None)
            .fill(Color::TRANSPARENT),
    );
    layer.push(popover::anchored(
        &t.kit,
        super::chrome::menu(items, t),
        picker.key(),
        Placement::BottomStart,
        4.,
    ));
}

fn review_controls(d: &KbDistillModalState, t: &PigcodeTheme) -> El {
    let mut controls = row()
        .key("kb-distill-review-controls")
        .w_full()
        .gap(6.)
        .center_y()
        .flex_wrap();
    if d.reviewing {
        return controls
            .child(pill_secondary_btn(
                "kb-distill-keep",
                "返回手工编辑",
                None,
                false,
                t,
                |s| s.kb.distill.reviewing = false,
            ))
            .child(pill_secondary_btn(
                "kb-distill-replace",
                "替换正文",
                None,
                false,
                t,
                |s| {
                    let d = &mut s.kb.distill;
                    if !d.has_preedit()
                        && let Some(draft) = &d.draft
                    {
                        d.body_edit.replace_text(draft.body.clone());
                        d.kept_body = false;
                        d.reviewing = false;
                        d.confirmed = false;
                    }
                },
            ));
    }
    if d.draft
        .as_ref()
        .is_some_and(|dr| dr.source.partial == Some(true))
    {
        controls = controls.child(pill_secondary_btn(
            "kb-distill-full",
            "展开完整内容",
            None,
            false,
            t,
            |s| {
                s.kb.distill.full_text = true;
                s.kb_refresh_distill_preview();
            },
        ));
    }
    if d.kept_body {
        controls = controls.child(pill_secondary_btn(
            "kb-distill-review",
            "查看新预览",
            None,
            false,
            t,
            |s| {
                if !s.kb.distill.has_preedit() {
                    s.kb.distill.reviewing = true;
                }
            },
        ));
    }
    if d.needs_review() {
        controls = controls.child(
            pill_secondary_btn(
                "kb-distill-confirm",
                if d.confirmed {
                    "已核对来源与路径"
                } else {
                    "确认仅保存当前内容"
                },
                d.confirmed.then_some(&icons::CHECK),
                d.confirmed,
                t,
                |s| s.kb.distill.confirmed = !s.kb.distill.confirmed,
            )
            .checked(d.confirmed),
        );
    }
    controls
}

fn status(d: &KbDistillModalState) -> String {
    if d.loading {
        return "正在读取原会话…".into();
    }
    if d.committing {
        return "正在保存笔记…".into();
    }
    if let Some(error) = &d.error {
        return error.clone();
    }
    if d.reviewing {
        return "主机返回的预览 · 手动编辑已保留".into();
    }
    let mut parts = Vec::new();
    if d.kept_body {
        parts.push("已保留手动编辑".to_owned());
    }
    if d.kept_path {
        parts.push("请核对保存路径".to_owned());
    }
    if let Some(dr) = &d.draft {
        if let Some(info) = &dr.extraction
            && dr.source.partial == Some(true)
        {
            parts.push(format!(
                "省略 {} 项，截短 {} 项",
                info.omitted_items, info.truncated_items
            ));
        }
        if !dr.diagnostics.is_empty() {
            parts.push(format!(
                "请检查属性 {}",
                dr.diagnostics
                    .iter()
                    .map(|d| d.field_key.as_str())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        if parts.is_empty()
            && let Some(seq) = dr.source.final_seq
        {
            parts.push(format!("最后回复 #{seq}"));
        }
    }
    if parts.is_empty() {
        parts.push("新建笔记，不覆盖已有文件".to_owned());
    }
    parts.join(" · ")
}

pub fn mount_kb_distill_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let d = &state.kb.distill;
    if !d.open {
        return;
    }
    if d.manual.open {
        super::manual::mount(state, t, layer);
        return;
    }
    let cache = d.kb_id.as_ref().and_then(|id| state.kb.caches.get(id));
    let library = d
        .kb_id
        .as_ref()
        .and_then(|id| state.kb.kb_by_id(id))
        .map(|k| k.name.clone())
        .unwrap_or_else(|| "选择知识库".into());
    let note_type = d
        .note_type
        .as_ref()
        .map(|slug| {
            cache
                .and_then(|c| c.note_types.iter().find(|nt| &nt.slug == slug))
                .map_or_else(|| slug.clone(), |nt| nt.name.clone())
        })
        .unwrap_or_else(|| "普通笔记".into());
    let template = if d.plain {
        "普通摘录".to_owned()
    } else if let Some(slug) = &d.template_slug {
        cache
            .and_then(|c| c.templates.iter().find(|tp| &tp.slug == slug))
            .map_or_else(|| slug.clone(), |tp| tp.name.clone())
    } else if let Some(slug) = d
        .draft
        .as_ref()
        .and_then(|draft| draft.extraction.as_ref()?.applied_template.as_ref())
    {
        format!("默认 · {slug}")
    } else {
        "类型默认模板".to_owned()
    };
    let width = state.window_size[0].max(360.);
    let height = state.window_size[1].max(420.);
    let editor_h = (height
        - if d.needs_review() || d.reviewing {
            475.
        } else {
            425.
        })
    .clamp(100., 255.);
    let source = d
        .thread_id
        .as_ref()
        .and_then(|tid| state.threads.iter().find(|th| th.id == tid.0))
        .map(|th| th.title.as_str())
        .unwrap_or("当前会话");
    let mut origin = row()
        .key("kb-distill-source")
        .w_full()
        .gap(8.)
        .center_y()
        .child(icon(&icons::LINK, 13.).color(t.text_muted).a11y_hidden())
        .child(
            text(source.to_owned())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .min_w(0.)
                .grow(1.)
                .shrink(),
        );
    if let Some(seq) = d.selected_seq {
        if d.replies.len() > 1 {
            origin = origin.child(
                Picker::Answer
                    .trigger(format!("所选回答 #{seq}"), t)
                    .max_w(168.),
            );
        } else {
            origin = origin.child(
                text(format!("所选回答 #{seq}"))
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            );
        }
    }
    let mut body = col()
        .key("kb-distill-form")
        .w_full()
        .gap(10.)
        .min_h(0.)
        .shrink()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(origin)
        .child(
            row()
                .key("kb-distill-pickers")
                .w_full()
                .gap(8.)
                .center_y()
                .child(Picker::Library.trigger(library, t))
                .child(Picker::NoteType.trigger(note_type, t))
                .child(Picker::Template.trigger(template, t)),
        );
    if d.committing {
        body = body.child(
            text("正在保存笔记…")
                .key("kb-distill-busy")
                .font(t.ty_caption)
                .color(t.text_secondary),
        );
    } else {
        body = body
            .child(distill_field_row(
                "标题",
                settings_field_input(
                    None,
                    10.,
                    &d.title_edit,
                    "笔记标题",
                    "输入笔记标题",
                    t,
                    |s| &mut s.kb.distill.title_edit,
                ),
                t,
            ))
            .child(distill_field_row(
                "路径",
                settings_field_input(
                    None,
                    10.,
                    &d.rel_path_edit,
                    "保存路径",
                    "收件箱/笔记.md",
                    t,
                    |s| &mut s.kb.distill.rel_path_edit,
                ),
                t,
            ))
            .child(distill_field_row(
                "标签",
                settings_field_input(
                    None,
                    10.,
                    &d.tags_edit,
                    "笔记标签",
                    "用逗号分隔",
                    t,
                    |s| &mut s.kb.distill.tags_edit,
                ),
                t,
            ));
        let preview = if d.reviewing {
            col()
                .key("kb-distill-readonly")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(
                        d.draft
                            .as_ref()
                            .map(|dr| dr.body.clone())
                            .unwrap_or_default(),
                    )
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .wrap(),
                )
        } else {
            TextArea::new(&d.body_edit)
                .plain()
                .label("沉淀正文内容")
                .placeholder("摘录内容，可继续编辑 Markdown…")
                .width(None)
                .rows(((editor_h - 16.) / 21.).floor() as usize)
                .line_home_end(true)
                .on_edit(|s: &mut DesktopState| &mut s.kb.distill.body_edit)
                .build(&t.kit)
                .key("kb-distill-body-input")
        };
        body = body
            .child(
                row()
                    .key("kb-distill-caption")
                    .w_full()
                    .center_y()
                    .child(
                        text(if d.reviewing {
                            "新预览 · 只读"
                        } else {
                            "摘录正文"
                        })
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.),
                    )
                    .children((!d.loading && !d.reviewing).then(|| {
                        instant_interactive(
                            el().key("kb-distill-refresh")
                                .role("button")
                                .label("刷新预览")
                                .help("重新读取原会话，保留手动修改")
                                .h(24.)
                                .px(6.)
                                .radius(6.)
                                .center()
                                .cursor(t.interactive_cursor())
                                .hover(t.hover)
                                .on_press(|s: &mut DesktopState| s.kb_refresh_distill_preview())
                                .child(text("刷新预览").font(t.ty_caption).color(t.text_secondary)),
                        )
                    })),
            )
            .child(
                el().key("kb-distill-body-wrap")
                    .w_full()
                    .h(editor_h)
                    .px(10.)
                    .py(8.)
                    .radius(10.)
                    .clip_rounded(10.)
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .child(preview),
            );
    }

    let mut card = col()
        .key("kb-distill-modal-card")
        .role("dialog")
        .label("沉淀会话到知识库")
        .w((width - 40.).min(586.))
        .max_h(height - 36.)
        .padding(20.)
        .gap(12.)
        .radius(14.)
        .clip_rounded(14.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("沉淀到知识库")
                        .font(t.ty_page_title)
                        .color(t.text_primary)
                        .grow(1.),
                )
                .child(instant_interactive(
                    el().key("kb-distill-close-btn")
                        .role("button")
                        .label("关闭沉淀对话框")
                        .cursor(t.interactive_cursor())
                        .size(26., 26.)
                        .radius(6.)
                        .center()
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| s.kb_close_distill_modal())
                        .child(icon(&icons::CLOSE, 13.).color(t.text_muted).a11y_hidden()),
                )),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(body);
    if !d.loading && !d.committing && (d.needs_review() || d.reviewing) {
        card = card.child(review_controls(d, t));
    }
    let status = status(d);
    let blocked = d.committing || d.loading || d.reviewing || (d.needs_review() && !d.confirmed);
    let label = if d.committing {
        "正在保存…"
    } else if state.live_mode && d.draft.is_none() && !d.loading {
        "重试预览"
    } else {
        "新建并打开"
    };
    let action = if blocked {
        el().key("kb-distill-commit-btn")
            .role("button")
            .label(label)
            .h(32.)
            .px(14.)
            .radius(16.)
            .center()
            .fill(t.field_bg)
            .child(text(label).font(t.ty_caption).color(t.text_muted))
    } else {
        pill_primary_btn("kb-distill-commit-btn", label, t, |s| {
            s.kb_submit_distill_commit()
        })
    };
    card = card.child(
        row()
            .w_full()
            .center_y()
            .gap(8.)
            .child(
                text(status.clone())
                    .font(t.ty_small)
                    .color(if d.error.is_some() {
                        t.danger
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .min_w(0.)
                    .shrink()
                    .grow(1.)
                    .help(status),
            )
            .child(pill_secondary_btn(
                "kb-distill-cancel-btn",
                "取消",
                None,
                false,
                t,
                |s| s.kb_close_distill_modal(),
            ))
            .children(
                (!d.loading
                    && !d.committing
                    && !d.reviewing
                    && d.draft
                        .as_ref()
                        .is_some_and(|dr| dr.extraction.is_some() && dr.source.partial.is_some()))
                .then(|| {
                    pill_secondary_btn(
                        "kb-distill-update",
                        "更新手册",
                        None,
                        false,
                        t,
                        DesktopState::kb_open_manual,
                    )
                }),
            )
            .child(action),
    );
    layer.push(
        el().key("kb-distill-modal-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.48 } else { 0.22 }))
            .on_press(|s: &mut DesktopState| s.kb_close_distill_modal())
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-distill-modal-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(card),
    );
    if let Some(picker) = d.picker {
        menu(picker, state, t, layer);
    }
}

fn distill_field_row(label: &'static str, input: El, t: &PigcodeTheme) -> El {
    row()
        .key(format!("kb-distill-field-{label}"))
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
