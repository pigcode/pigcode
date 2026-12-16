use super::super::{chrome, diff};
use super::*;
use crate::ui::{
    icons,
    settings::{pill_primary_btn as primary, pill_secondary_btn as secondary},
    theme::PigcodeTheme,
};
use rune::{Color, El, Key, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{TextArea, TextInput};

fn sub(line: impl Into<String>, t: &PigcodeTheme) -> El {
    text(line.into())
        .font(t.ty_caption)
        .color(t.text_secondary)
        .wrap_anywhere()
}
fn title(line: impl Into<String>, t: &PigcodeTheme) -> El {
    text(line.into())
        .font(t.ty_ui_semibold)
        .color(t.text_primary)
        .wrap_anywhere()
}
fn location(headings: &[String], line: u32) -> String {
    if headings.is_empty() {
        "文末".into()
    } else {
        format!("{} · 第 {line} 行", headings.join(" › "))
    }
}
fn operation(action: KbManualAction) -> &'static str {
    match action {
        KbManualAction::Append => "章节追加",
        KbManualAction::Replace => "替换正文",
        KbManualAction::End => "文末追加",
        KbManualAction::Revert => "撤销更新",
    }
}
fn option(
    key: String,
    name: &str,
    detail: &str,
    t: &PigcodeTheme,
    action: impl Fn(&mut DesktopState) + 'static,
) -> El {
    chrome::control(
        row()
            .key(key)
            .role("button")
            .label(format!("{name}　{detail}"))
            .w_full()
            .center_y()
            .gap(10.)
            .padding(9.)
            .child(
                col()
                    .min_w(0.)
                    .grow(1.)
                    .shrink()
                    .gap(4.)
                    .child(title(name, t))
                    .child(sub(detail, t).max_lines(3).help(detail)),
            )
            .child(
                icon(&icons::CHEVRON_RIGHT, 12.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .on_press(action),
        false,
        t,
    )
}

fn field(
    m: &Panel,
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    t: &PigcodeTheme,
    access: fn(&mut Panel) -> &mut TextEdit,
) -> El {
    let edit = match key {
        "kb-manual-query" => &m.query,
        "kb-manual-filter" => &m.filter,
        "kb-manual-version" => &m.version,
        "kb-manual-evidence" => &m.evidence,
        _ => &m.steps,
    };
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(hint)
        .text_style(t.ty_ui)
        .height(27.)
        .width(None)
        .on_edit(move |s: &mut DesktopState| access(&mut s.kb.distill.manual))
        .on_key(move |s: &mut DesktopState, e, _| {
            if key == "kb-manual-query" && e.key == Key::Enter && !s.kb.distill.manual.composing() {
                s.manual_search(None);
                return true;
            }
            false
        })
        .build(&t.kit)
        .key(key);
    el().min_w(0.)
        .grow(1.)
        .shrink()
        .h(34.)
        .px(10.)
        .center_y()
        .radius(8.)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(input)
}

fn notes(m: &Panel, t: &PigcodeTheme) -> El {
    let mut body = col().w_full().gap(8.).child(
        row()
            .w_full()
            .center_y()
            .gap(8.)
            .child(field(
                m,
                "kb-manual-query",
                "查找已有手册",
                "搜索标题、路径或正文…",
                t,
                |m| &mut m.query,
            ))
            .child(secondary(
                "kb-manual-search",
                "查找手册",
                Some(&icons::SEARCH),
                false,
                t,
                |s| s.manual_search(None),
            )),
    );
    let Some(p) = &m.page else {
        return body;
    };
    if !p.recent.is_empty() && m.query.text.trim().is_empty() {
        body = body.child(title("本设备最近更新", t));
        for (i, item) in p.recent.iter().enumerate() {
            let detail = format!(
                "{} · 修订 {} · {}",
                location(&item.headings, item.line),
                item.target.revision,
                if item.current {
                    "可核对旧版"
                } else {
                    "已有后续修改"
                }
            );
            body = body.child(option(
                format!("kb-manual-recent-{i}"),
                &item.target.rel_path,
                &detail,
                t,
                move |s| {
                    let m = &mut s.kb.distill.manual;
                    if let Some(r) = m.page.as_ref().and_then(|p| p.recent.get(i)) {
                        m.saved = Some(r.clone());
                        m.step = Step::Saved;
                        m.recent = true;
                        m.error = None;
                    }
                },
            ));
        }
    }
    body = body.child(title(format!("选择手册 · {}", p.page.total_count), t));
    if p.page.hits.is_empty() {
        body = body.child(sub("未找到手册，请换个关键词或返回沉淀页切换知识库。", t));
    }
    for (i, hit) in p.page.hits.iter().enumerate() {
        let key = hit.note.note_key.clone();
        let detail = hit.snippet.as_ref().map_or_else(
            || hit.note.rel_path.clone(),
            |snip| format!("{}   ·   {snip}", hit.note.rel_path),
        );
        body = body.child(option(
            format!("kb-manual-note-{i}"),
            &hit.note.title,
            &detail,
            t,
            move |s| s.manual_outline(key.clone()),
        ));
    }
    if let Some(cursor) = p.page.next_cursor.clone() {
        body = body.child(secondary(
            "kb-manual-next",
            "下一页",
            None,
            false,
            t,
            move |s| s.manual_search(Some(cursor.clone())),
        ));
    }
    body
}

fn sections(m: &Panel, t: &PigcodeTheme) -> El {
    let Some(o) = &m.outline else { return el() };
    let q = m.filter.text.trim().to_lowercase();
    let mut body = col()
        .w_full()
        .gap(6.)
        .child(title(
            format!("{} · 修订 {}", o.target.rel_path, o.target.revision),
            t,
        ))
        .child(sub("核对标题层级、行号和上下文，再选择位置。", t));
    if !o.sections.is_empty() {
        body = body.child(row().w_full().child(field(
            m,
            "kb-manual-filter",
            "筛选章节",
            "筛选章节或上下文…",
            t,
            |m| &mut m.filter,
        )));
    }
    let mut count = 0;
    for (i, s) in o.sections.iter().enumerate() {
        let name = location(&s.headings, s.line);
        if !q.is_empty()
            && !name.to_lowercase().contains(&q)
            && !s.context.to_lowercase().contains(&q)
        {
            continue;
        }
        count += 1;
        body = body.child(option(
            format!("kb-manual-section-{i}"),
            &name,
            if s.context.is_empty() {
                "该标题下暂无正文"
            } else {
                &s.context
            },
            t,
            move |s| s.manual_select(Some(i)),
        ));
    }
    if count == 0 {
        body = body.child(sub("没有匹配的章节。", t));
    }
    if q.is_empty() {
        body = body.child(option(
            "kb-manual-end".into(),
            "追加到文末",
            "保留全部内容，不新增章节标题。",
            t,
            |s| s.manual_select(None),
        ));
    }
    body
}

fn editor(m: &Panel, source: &KbNoteSource, t: &PigcodeTheme) -> El {
    let Some(outline) = &m.outline else {
        return el();
    };
    let mut controls = row().w_full().gap(8.).center_y();
    let mut body = col().gap(10.).w_full();
    if let Some(section) = &m.section {
        body = body.child(title(location(&section.headings, section.line), t));
        if !section.context.is_empty() {
            body = body.child(sub(&section.context, t).max_lines(3).help(&section.context));
        }
        for (key, label, replace) in [("append", "追加", false), ("replace", "替换正文", true)]
        {
            controls = controls.child(secondary(
                format!("kb-manual-{key}"),
                label,
                None,
                replace == m.replace,
                t,
                move |s| s.kb.distill.manual.replace = replace,
            ));
        }
    } else {
        body = body.child(title("追加到文末", t));
    }
    let key = outline.target.note_key.clone();
    controls = controls.child(el().grow(1.)).child(secondary(
        "kb-manual-reload",
        "重新选择章节",
        None,
        false,
        t,
        move |s| s.manual_outline(key.clone()),
    ));
    body = body.child(controls);
    if m.section.is_some() {
        body = body.child(sub(
            if m.replace {
                "仅替换该标题下的正文，标题和下级章节会保留。"
            } else {
                "追加到该标题下已有正文之后、下级章节之前。"
            },
            t,
        ));
    }
    let mut actions = row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(title("更新正文", t))
        .child(el().grow(1.));
    if let Some(p) = &m.page {
        for (i, excerpt) in p.excerpts.iter().enumerate() {
            actions = actions.child(secondary(
                format!("kb-manual-excerpt-{i}"),
                format!(
                    "{} #{}{}",
                    if Some(excerpt.seq) == source.final_seq {
                        "最后回复"
                    } else {
                        "所选回复"
                    },
                    excerpt.seq,
                    if excerpt.truncated { " · 节选" } else { "" }
                ),
                None,
                false,
                t,
                move |s| {
                    let m = &mut s.kb.distill.manual;
                    if let Some(item) = m.page.as_ref().and_then(|p| p.excerpts.get(i)) {
                        m.suggestion = Some(item.text.clone());
                    }
                },
            ));
        }
        if p.model.state == KbAskModelState::Ready {
            actions = actions.child(
                secondary(
                    "kb-manual-refine",
                    "本机提炼",
                    None,
                    false,
                    t,
                    DesktopState::manual_refine,
                )
                .help(format!(
                    "{} · 只从当前正文选取结论原句，采用前不会修改草稿",
                    p.model.name
                )),
            );
        }
    }
    body = body.child(actions.flex_wrap()).child(
        el().w_full()
            .h(126.)
            .padding(8.)
            .radius(9.)
            .fill(t.content_bg)
            .border(0.5, t.control_border)
            .child(
                TextArea::new(&m.body)
                    .plain()
                    .label("更新正文")
                    .placeholder("填写已核实的结论…")
                    .rows(5)
                    .line_home_end(true)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        s.kb.distill.manual.suggestion = None;
                        &mut s.kb.distill.manual.body
                    })
                    .build(&t.kit)
                    .key("kb-manual-body"),
            ),
    );
    if let Some(excerpt) = &m.suggestion {
        body = body.child(
            col()
                .w_full()
                .padding(10.)
                .gap(8.)
                .radius(9.)
                .fill(t.field_bg)
                .child(title("候选原文", t))
                .child(sub(excerpt, t))
                .child(
                    row()
                        .gap(6.)
                        .child(secondary(
                            "kb-manual-keep",
                            "保留原稿",
                            None,
                            false,
                            t,
                            |s| s.kb.distill.manual.suggestion = None,
                        ))
                        .child(secondary(
                            "kb-manual-use",
                            "采用并替换正文",
                            None,
                            false,
                            t,
                            |s| {
                                let m = &mut s.kb.distill.manual;
                                if !m.composing()
                                    && let Some(txt) = m.suggestion.take()
                                {
                                    m.body.replace_text(txt);
                                    m.confirmed = false;
                                }
                            },
                        )),
                ),
        );
    }
    for (key, label, hint, access) in [
        (
            "kb-manual-version",
            "适用版本",
            "可选，例如 v2.4",
            (|m: &mut Panel| &mut m.version) as fn(&mut Panel) -> &mut TextEdit,
        ),
        (
            "kb-manual-evidence",
            "依据",
            "可选，日志编号、提交或原文链接",
            |m: &mut Panel| &mut m.evidence,
        ),
        (
            "kb-manual-steps",
            "复测步骤",
            "可选，填写可重复的检查方法",
            |m: &mut Panel| &mut m.steps,
        ),
    ] {
        body = body.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    text(label)
                        .w(74.)
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(field(m, key, label, hint, t, access)),
        );
    }
    if m.partial(source) {
        body = body.child(chrome::control(
            row()
                .key("kb-manual-partial")
                .role("checkbox")
                .label("确认使用当前摘录")
                .checked(m.confirmed)
                .w_full()
                .h(28.)
                .gap(8.)
                .center_y()
                .child(chrome::task_mark(m.confirmed, t))
                .child(sub("摘录有省略，已核对并仅使用当前内容。", t))
                .on_press(|s: &mut DesktopState| {
                    s.kb.distill.manual.confirmed = !s.kb.distill.manual.confirmed
                }),
            false,
            t,
        ));
    }
    body
}

fn review(m: &Panel, t: &PigcodeTheme) -> El {
    let Some(r) = &m.review else { return el() };
    col()
        .w_full()
        .gap(10.)
        .child(title(
            format!(
                "{} · {}",
                operation(r.action),
                location(&r.headings, r.line)
            ),
            t,
        ))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.)
                .child(
                    sub(
                        format!("{} · 修订 {}", r.target.rel_path, r.target.revision),
                        t,
                    )
                    .shrink()
                    .min_w(0.),
                )
                .child(
                    text(format!("+{}", r.added_lines))
                        .font(t.ty_ui_medium)
                        .color(t.success),
                )
                .child(
                    text(format!("−{}", r.removed_lines))
                        .font(t.ty_ui_medium)
                        .color(t.danger),
                ),
        )
        .child(diff::preview(
            format!("kb-manual-diff-{}", r.key.review_id),
            &r.unified_diff,
            t,
        ))
        .child(sub(
            "本次只改这一篇手册。确认后主机会核对原文，并在写入前保留历史版本。",
            t,
        ))
}
fn result(m: &Panel, t: &PigcodeTheme) -> El {
    let Some(r) = &m.saved else { return el() };
    let mut body = col()
        .w_full()
        .gap(14.)
        .child(title(
            if r.action == KbManualAction::Revert {
                "已撤销本次更新"
            } else {
                "手册已更新"
            },
            t,
        ))
        .child(sub(
            format!("{} · 修订 {}", r.target.rel_path, r.target.revision),
            t,
        ))
        .child(sub(
            format!(
                "{}   ·   {}",
                location(&r.headings, r.line),
                r.created_at.split('T').next().unwrap_or("")
            ),
            t,
        ));
    if let Some(thread) = r.source.thread_id.clone() {
        let host = r.source.host_id.clone();
        let project = r.source.project_id.clone();
        let label = r.source.final_seq.map_or_else(
            || "查看来源会话".to_owned(),
            |n| format!("查看来源会话 · 最后回复 #{n}"),
        );
        body = body.child(
            row().w_full().child(chrome::control(
                row()
                    .key("kb-manual-origin")
                    .role("button")
                    .label(&label)
                    .h(26.)
                    .px(6.)
                    .center_y()
                    .gap(6.)
                    .child(
                        icon(&icons::LINK, 13.)
                            .color(t.text_secondary)
                            .a11y_hidden(),
                    )
                    .child(text(label).font(t.ty_caption).color(t.text_primary))
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        if host != s.kb.distill.host_id
                            || !s.manual_allowed()
                            || !s.store.thread(&thread).is_some_and(|item| {
                                Some(&item.host_id) == host.as_ref()
                                    && Some(&item.project_id) == project.as_ref()
                            })
                        {
                            s.kb.distill.manual.error =
                                Some("来源会话已不可用，请在原主机和项目中核对。".into());
                            return;
                        }
                        s.kb.distill = KbDistillModalState::default();
                        s.open_thread_tx(&thread.0, tx);
                    }),
                false,
                t,
            )),
        );
    }
    body = body.child(hairline(t.hairline).w_full());
    if r.current {
        body = body
            .child(sub("已保留更新前的历史版本。撤销也需要核对差异。", t))
            .child(
                row()
                    .w_full()
                    .gap(10.)
                    .child(secondary(
                        "kb-manual-open",
                        "打开手册",
                        Some(&icons::FILE_TEXT),
                        false,
                        t,
                        DesktopState::manual_open,
                    ))
                    .children((r.action != KbManualAction::Revert).then(|| {
                        let id = r.target.kb_id.clone();
                        let project = r.source.project_id.clone();
                        let key = r.target.note_key.clone();
                        let fields =
                            (!m.recent).then(|| (m.version.text.clone(), m.evidence.text.clone()));
                        secondary(
                            "kb-manual-link-code",
                            "关联代码文件",
                            Some(&icons::LINK),
                            false,
                            t,
                            move |s| {
                                s.kb_review_start(id.clone(), project.clone(), Some(key.clone()));
                                if let Some((version, evidence)) = &fields {
                                    s.kb.review.prefill(version, evidence);
                                }
                            },
                        )
                    }))
                    .children((r.action != KbManualAction::Revert).then(|| {
                        secondary(
                            "kb-manual-revert",
                            "查看撤销差异",
                            None,
                            false,
                            t,
                            DesktopState::manual_revert,
                        )
                    })),
            );
    } else {
        body = body.child(sub("该版本已有后续变化，请在历史中核对。", t));
    }
    body
}

pub(in crate::ui::kb) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let d = &s.kb.distill;
    let m = &d.manual;
    let Some(draft) = &d.draft else { return };
    let allowed = s.manual_allowed();
    let library =
        s.kb.kbs
            .iter()
            .find(|k| k.id == draft.kb_id && Some(&k.host_id) == d.host_id.as_ref())
            .map_or("原知识库", |k| &k.name);
    let host = d
        .host_id
        .as_ref()
        .and_then(|id| s.host_meta(&id.0))
        .map_or("当前主机", |h| h.name.as_str());
    let label = match m.step {
        Step::Notes => "更新手册",
        Step::Sections => "选择章节",
        Step::Edit => "编辑更新",
        Step::Diff => "核对差异",
        Step::Saved => "更新记录",
    };
    let mut body = col()
        .w_full()
        .min_h(0.)
        .grow(1.)
        .shrink()
        .gap(9.)
        .key(format!("kb-manual-scroll-{:?}", m.step))
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(err) = &m.error {
        body = body.child(
            text(err.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere(),
        );
    }
    if m.error.is_some()
        && allowed
        && let Some(o) = &m.outline
        && let Some(host_id) = d.host_id.clone()
    {
        let scope = KbReviewScope {
            host_id,
            kb_id: o.target.kb_id.clone(),
            project_id: draft.source.project_id.clone(),
        };
        let target = o.target.clone();
        body = body.child(row().child(secondary(
            "kb-manual-report",
            "记录无法写回的案例",
            None,
            false,
            t,
            move |s| {
                s.kb_report_case(
                    scope.clone(),
                    KbReviewCategory::WriteFailure,
                    Some(target.clone()),
                )
            },
        )));
    }
    if m.discard {
        body = body
            .child(title(
                if m.uncertain {
                    "还没有核实保存结果"
                } else {
                    "放弃本次编辑？"
                },
                t,
            ))
            .child(sub(
                if m.uncertain {
                    "如果已保存，重新进入更新手册可从最近更新中核对。留下可重试同一份提交。"
                } else {
                    "进入更新手册前的摘录仍会保留，本页上的手工修改将被丢弃。"
                },
                t,
            ));
    } else if !allowed {
        body = body.child(sub("当前主机或项目权限已变化，请检查连接和项目挂载。", t));
    } else if m.ticket.is_some() {
        body = body.child(sub(m.busy, t));
    } else {
        body = body.child(match m.step {
            Step::Notes => notes(m, t),
            Step::Sections => sections(m, t),
            Step::Edit => editor(m, &draft.source, t),
            Step::Diff => review(m, t),
            Step::Saved => result(m, t),
        });
    }
    let mut actions = row().w_full().gap(9.).center_y().child(
        sub(
            match m.step {
                Step::Notes | Step::Sections => "先选定位置，核对差异后再写入",
                Step::Edit => "会话标识仅保存在主机，上方填写的内容会写入手册",
                Step::Diff => "只写入本次预览的内容",
                Step::Saved => "本次操作已记录在手册历史中",
            },
            t,
        )
        .min_w(0.)
        .grow(1.)
        .shrink()
        .max_lines(2),
    );
    if !m.saving && (m.step != Step::Saved || m.recent || !allowed) {
        actions = actions.child(secondary(
            "kb-manual-back",
            if m.discard {
                "留下"
            } else if m.uncertain {
                "离开"
            } else {
                match m.step {
                    Step::Notes => "返回沉淀",
                    Step::Diff if m.expected_undo.is_none() => "返回编辑",
                    Step::Saved if !m.recent => "关闭",
                    _ => "返回",
                }
            },
            None,
            false,
            t,
            DesktopState::kb_manual_back,
        ));
    }
    if m.discard {
        actions = actions.child(primary("kb-manual-discard", "确认离开", t, |s| {
            *s.kb.distill.manual = Panel::default()
        }));
    } else if m.ticket.is_none() && allowed {
        actions = match m.step {
            Step::Edit => actions.child(primary(
                "kb-manual-review",
                "查看差异",
                t,
                DesktopState::manual_preview,
            )),
            Step::Diff => actions.child(primary(
                "kb-manual-commit",
                if m.uncertain {
                    "重试同一提交"
                } else if m.expected_undo.is_some() {
                    "确认撤销"
                } else {
                    "确认更新"
                },
                t,
                DesktopState::manual_commit,
            )),
            Step::Saved => actions.child(primary("kb-manual-done", "完成", t, |s| {
                s.kb.distill = KbDistillModalState::default()
            })),
            _ => actions,
        };
    }
    let context = if m.step == Step::Edit {
        format!(
            "{library}   ·   {}",
            m.outline.as_ref().map_or("", |o| &o.target.rel_path)
        )
    } else {
        format!("{host}   ·   {library}")
    };
    let panel = col()
        .key("kb-manual-panel")
        .role("dialog")
        .label(label)
        .modal(true, |s: &mut DesktopState| s.kb_manual_back())
        .w((s.window_size[0] - 48.).clamp(340., 680.))
        .h((s.window_size[1] - 44.).clamp(
            372.,
            if m.step == Step::Saved || m.discard {
                384.
            } else if m.step == Step::Diff {
                576.
            } else {
                710.
            },
        ))
        .padding(20.)
        .gap(12.)
        .radius(14.)
        .clip_rounded(14.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.)
                .child(text(label).font(t.ty_page_title).color(t.text_primary))
                .child(
                    text(context.clone())
                        .help(context)
                        .min_w(0.)
                        .shrink()
                        .grow(1.)
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate(),
                )
                .children((!m.saving).then(|| {
                    chrome::toolbar_button("kb-manual-close", "返回上一步", &icons::CLOSE, false, t)
                        .on_press(|s: &mut DesktopState| s.kb_manual_back())
                })),
        )
        .child(hairline(t.hairline).w_full())
        .child(body)
        .child(hairline(t.hairline).w_full())
        .child(actions);
    layer.push(
        el().key("kb-manual-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.48 } else { 0.22 }))
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-manual-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(panel),
    );
}
