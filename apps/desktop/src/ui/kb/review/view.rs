use super::super::chrome;
use super::*;
use crate::ui::{
    icons,
    settings::{pill_primary_btn as primary, pill_secondary_btn as secondary},
    theme::PigcodeTheme,
};
use rune::{Color, El, Key, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, TextArea, TextInput, popover, scrim};

pub(crate) fn title(k: &KbSummary) -> String {
    let pending = k.review_counts.iter().map(|c| c.pending).sum::<u64>();
    let cases = k.review_counts.iter().map(|c| c.open_cases).sum::<u64>();
    if pending > 0 {
        format!("知识复核 · {pending} 待复核")
    } else if cases > 0 {
        format!("知识复核 · {cases} 个案例")
    } else {
        "知识复核".into()
    }
}

pub(crate) fn entry(k: &KbSummary, t: &PigcodeTheme) -> El {
    let label = title(k);
    chrome::control(
        row()
            .key("kb-section-review")
            .role("button")
            .label(label.clone())
            .w_full()
            .h(30.)
            .pl(25.)
            .pr(6.)
            .gap(7.)
            .center_y()
            .child(
                icon(&icons::CLOCK, 13.)
                    .color(if k.review_counts.iter().any(|c| c.pending > 0) {
                        warning(t)
                    } else {
                        t.text_muted
                    })
                    .a11y_hidden(),
            )
            .child(
                text(label)
                    .font(t.ty_ui)
                    .color(t.text_secondary)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            )
            .on_press(DesktopState::kb_open_review),
        false,
        t,
    )
}

fn warning(t: &PigcodeTheme) -> Color {
    if t.dark {
        t.warning
    } else {
        t.warning.mix(t.text_primary, 0.32)
    }
}
fn sub(label: impl Into<String>, t: &PigcodeTheme) -> El {
    text(label.into())
        .font(t.ty_caption)
        .color(t.text_secondary)
        .wrap_anywhere()
}
fn heading(label: impl Into<String>, t: &PigcodeTheme) -> El {
    text(label.into())
        .font(t.ty_ui_semibold)
        .color(t.text_primary)
        .wrap_anywhere()
}
fn flex() -> El {
    el().grow(1.).min_w(0.).shrink()
}
fn line() -> El {
    row().w_full().center_y().gap(8.)
}
fn section() -> El {
    col().w_full().gap(8.)
}
fn date(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s).map_or_else(
        |_| s.split('T').next().unwrap_or(s).to_owned(),
        |v| {
            v.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        },
    )
}
fn field(
    edit: &TextEdit,
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    t: &PigcodeTheme,
    access: fn(&mut Panel) -> &mut TextEdit,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(hint)
        .text_style(t.ty_ui)
        .height(27.)
        .width(None)
        .on_edit(move |s: &mut DesktopState| access(&mut s.kb.review))
        .on_key(move |s: &mut DesktopState, e, _| {
            if e.key != Key::Enter || s.kb.review.composing() {
                return false;
            }
            match key {
                "kb-review-note-query" => s.review_search(None),
                "kb-review-file-query" => s.review_files(),
                _ => return false,
            }
            true
        })
        .build(&t.kit)
        .key(key);
    flex()
        .h(34.)
        .px(10.)
        .center_y()
        .radius(8.)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(input)
}
fn project_picker(s: &DesktopState, kb: &KbSummary, t: &PigcodeTheme) -> El {
    let p = &s.kb.review;
    let label = p.project().map_or_else(
        || {
            if kb.global_enabled && p.mode != Mode::Detail {
                "仅本库 · 未选项目".into()
            } else {
                "选择项目".into()
            }
        },
        |id| {
            s.project_by_id(&id.0)
                .map_or_else(|| id.0.clone(), |v| v.name.clone())
        },
    );
    let can_change =
        !p.busy() && p.mode != Mode::Pick && !(p.mode == Mode::Detail && p.project().is_some());
    let mut button = row()
        .key("kb-review-project")
        .gap(5.)
        .h(30.)
        .px(9.)
        .min_w(0.)
        .max_w(295.)
        .shrink()
        .center_y()
        .label(label.clone())
        .help(label.clone())
        .role("button")
        .child(
            text(label)
                .font(t.ty_caption)
                .color(t.text_primary)
                .min_w(0.)
                .shrink()
                .truncate(),
        );
    if can_change {
        button = chrome::control(
            button
                .child(
                    icon(&icons::CHEVRON_DOWN, 11.)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .on_press(|s: &mut DesktopState| s.kb.review.menu = true),
            p.menu,
            t,
        );
    }
    button
}
fn menu(s: &DesktopState, kb: &KbSummary, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let p = &s.kb.review;
    let mut list = col()
        .key("kb-review-choices")
        .w(282.)
        .max_h(232.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let mut options = Vec::new();
    if kb.global_enabled && p.mode != Mode::Detail {
        options.push((None, "仅本库 · 未选项目".to_owned()));
    }
    options.extend(projects(s, kb).into_iter().map(|(id, n)| (Some(id), n)));
    if options.is_empty() {
        list = list.child(sub("请先为知识库挂载项目。", t))
    }
    for (i, (id, mut name)) in options.into_iter().enumerate() {
        if let Some(count) = kb.review_counts.iter().find(|c| c.project_id == id) {
            if count.pending > 0 {
                name.push_str(&format!(" · {} 待复核", count.pending));
            }
            if count.open_cases > 0 {
                name.push_str(&format!(" · {} 个案例", count.open_cases));
            }
        }
        let selected = p.project() == id.as_ref();
        list = list.child(chrome::control(
            line()
                .px(9.)
                .h(30.)
                .role("menuitem")
                .key(format!("kb-review-project-{i}"))
                .label(name.clone())
                .child(
                    text(name)
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .min_w(0.)
                        .grow(1.)
                        .shrink()
                        .truncate(),
                )
                .children(selected.then(|| icon(&icons::CHECK, 13.).color(t.text_secondary)))
                .on_press(move |s: &mut DesktopState| s.review_project(id.clone())),
            selected,
            t,
        ));
    }
    layer.push(
        scrim::<DesktopState>("kb-review-menu-scrim", |s| s.kb.review.menu = false)
            .fill(Color::TRANSPARENT),
    );
    layer.push(popover::anchored(
        &t.kit,
        chrome::menu(list, t),
        "kb-review-project",
        Placement::BottomStart,
        4.,
    ));
}

fn paging(page: &KbReviewResult, cases: bool, t: &PigcodeTheme) -> Option<El> {
    let (next, count, total) = if cases {
        (page.next_case_offset, page.cases.len(), page.total_cases)
    } else {
        (page.next_offset, page.links.len(), page.total_links)
    };
    let end = next.map_or(total, u64::from);
    let start = end.saturating_sub(count as u64);
    if start == 0 && next.is_none() {
        return None;
    }
    Some(
        line()
            .child(flex())
            .children((start > 0).then(|| {
                secondary("kb-review-first", "首页", None, false, t, |s| {
                    s.review_load(false, None)
                })
            }))
            .child(sub(format!("{}–{end} / {total}", start + 1), t))
            .children(next.map(|offset| {
                secondary("kb-review-more", "下一页", None, false, t, move |s| {
                    s.review_load(false, Some(offset))
                })
            })),
    )
}
fn queue(page: &KbReviewResult, p: &Panel, t: &PigcodeTheme) -> El {
    let mut list = section();
    if p.project().is_none() {
        return list.child(heading("先选择一个项目", t)).child(sub(
            "选择项目后可关联文件。每个项目单独记录验证结果。还没有项目时，请先打开项目文件夹。",
            t,
        ));
    }
    if page.links.is_empty() {
        return list
            .gap(12.)
            .py(34.)
            .center()
            .child(icon(&icons::LIST_CHECKS, 24.).color(t.text_muted))
            .child(heading("暂无关联笔记", t).key("kb-review-empty"))
            .child(sub("选择一篇笔记和相关文件，记录复测通过的版本。", t))
            .child(sub(
                "当 Pigcode 运行修改了这些文件，笔记会出现在待复核列表。",
                t,
            ));
    }
    if page.pending > 0 {
        list = list.child(heading(format!("待复核 · {}", page.pending), t));
    }
    for (i, item) in page.links.iter().enumerate() {
        if item.change_count == 0 && (i == 0 || page.links[i - 1].change_count > 0) {
            list = list.child(heading("已关联", t).pt(5.));
        }
        let key = item.note_key.clone();
        let status = if item.change_count > 0 {
            format!(
                "{} 次运行 · {} 个关联文件有变化",
                item.change_count,
                item.changed_paths.len()
            )
        } else {
            format!("{} 个关联文件", item.paths.len())
        };
        let caption = format!(
            "{}   ·   {} 验证   ·   {status}",
            item.version,
            date(&item.verified_at)
        );
        let mut meta = col()
            .min_w(0.)
            .grow(1.)
            .shrink()
            .gap(5.)
            .child(
                text(item.rel_path.clone())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .wrap_anywhere(),
            )
            .child(sub(caption, t));
        if let Some(name) = item.changed_paths.first() {
            let extra = if item.changed_paths.len() > 1 {
                " 等"
            } else {
                ""
            };
            meta = meta.child(
                text(format!("{name}{extra}"))
                    .font(t.ty_caption)
                    .color(warning(t))
                    .truncate(),
            );
        }
        if item.source_changed {
            meta = meta.child(
                text(if item.target.is_none() {
                    "原文不可用"
                } else {
                    "验证后原文有修改"
                })
                .font(t.ty_caption)
                .color(warning(t)),
            );
        }
        let action = if item.change_count > 0 {
            "去复核"
        } else {
            "查看"
        };
        list = list
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key(format!("review-divider-{}", item.token)),
            )
            .child(
                line()
                    .key(format!("review-note-{}", item.token))
                    .py(6.)
                    .child(meta)
                    .child(secondary(
                        format!("kb-review-link-{i}"),
                        action,
                        None,
                        false,
                        t,
                        move |s| s.review_go(Mode::Detail, Some(key.clone())),
                    )),
            );
    }
    list.children(paging(page, false, t))
}
fn pick(p: &Panel, t: &PigcodeTheme) -> El {
    let mut list = section().child(
        line()
            .child(field(
                &p.query,
                "kb-review-note-query",
                "查找笔记",
                "输入标题、路径或正文关键词…",
                t,
                |p| &mut p.query,
            ))
            .child(secondary(
                "kb-review-notes",
                "查找",
                Some(&icons::SEARCH),
                false,
                t,
                |s| s.review_search(None),
            )),
    );
    if let Some(hits) = &p.hits {
        if hits.hits.is_empty() {
            list = list.child(sub("没有匹配的笔记，请更换关键词。", t));
        }
        for (i, h) in hits.hits.iter().enumerate() {
            let key = h.note.note_key.clone();
            list = list
                .child(
                    hairline(t.hairline)
                        .w_full()
                        .key(format!("pick-divider-{i}")),
                )
                .child(
                    line()
                        .key(format!("pick-note-{i}"))
                        .child(
                            col()
                                .min_w(0.)
                                .grow(1.)
                                .shrink()
                                .gap(4.)
                                .child(heading(&h.note.title, t))
                                .child(sub(&h.note.rel_path, t)),
                        )
                        .child(secondary(
                            format!("kb-review-note-{i}"),
                            "选择",
                            None,
                            false,
                            t,
                            move |s| s.review_go(Mode::Detail, Some(key.clone())),
                        )),
                );
        }
        if let Some(next) = hits.next_cursor.clone() {
            list = list.child(line().child(flex()).child(secondary(
                "kb-review-next-notes",
                "下一页",
                None,
                false,
                t,
                move |s| s.review_search(Some(next.clone())),
            )));
        }
    }
    list
}

fn detail(p: &Panel, t: &PigcodeTheme) -> El {
    let mut body = section().key("kb-review-details");
    if p.project().is_none() {
        return body.child(sub("请先选择要关联的项目。", t));
    }
    let target = p.target();
    let link = p.link();
    let path = target
        .map(|v| &v.rel_path)
        .or_else(|| link.map(|l| &l.rel_path));
    if let Some(path) = path {
        body = body.child(
            line()
                .key("review-note-header")
                .child(heading(path, t).min_w(0.).grow(1.).shrink())
                .children(target.map(|n| {
                    let key = n.note_key.clone();
                    secondary(
                        "kb-review-open",
                        "打开原文",
                        Some(&icons::FILE_TEXT),
                        false,
                        t,
                        move |s| s.review_original(key.clone()),
                    )
                })),
        );
    }
    if let Some(l) = link {
        if l.change_count > 0 {
            let date = date(l.changed_at.as_deref().unwrap_or_default());
            let mut notice = section()
                .key("review-path-changes")
                .gap(5.)
                .padding(11.)
                .radius(8.)
                .fill(t.field_bg)
                .child(
                    text(format!(
                        "待复核   ·   最近变化 {date}   ·   {} 次运行",
                        l.change_count
                    ))
                    .font(t.ty_ui_medium)
                    .color(warning(t)),
                );
            for (i, name) in l.changed_paths.iter().enumerate() {
                notice = notice.child(
                    sub(name, t)
                        .key(format!("review-path-change-{i}"))
                        .color(t.text_primary),
                );
            }
            body = body.child(notice);
        }
        body = body.child(
            sub(
                format!("上次验证   {}   ·   {}", l.version, date(&l.verified_at)),
                t,
            )
            .key("review-last-check"),
        );
        if !l.evidence.is_empty() && l.evidence != p.evidence.text {
            body = body
                .child(sub(format!("上次依据   {}", l.evidence), t).key("review-last-evidence"));
        }
        if l.source_changed && target.is_some() {
            body = body.child(
                sub("验证后原文有修改，请打开核对。", t)
                    .key("review-edited")
                    .color(warning(t)),
            );
        }
    }
    let Some(file) = target else {
        if !p.busy() && p.error.is_none() {
            body = body.child(sub("原文不可用。请检查文件位置，或解除这条关联。", t));
        }
        return body;
    };
    let inputs = row()
        .key("review-version-fields")
        .w_full()
        .center_y()
        .gap(10.)
        .child(
            col()
                .w(196.)
                .gap(6.)
                .child(heading("已验证版本或提交号", t))
                .child(line().child(field(
                    &p.version,
                    "kb-review-version",
                    "已验证版本或提交号",
                    "如 v2.5",
                    t,
                    |p| &mut p.version,
                ))),
        )
        .child(
            col()
                .min_w(0.)
                .grow(1.)
                .shrink()
                .gap(6.)
                .child(heading("验证依据（选填）", t))
                .child(line().child(field(
                    &p.evidence,
                    "kb-review-evidence",
                    "验证依据",
                    "复测步骤或结果",
                    t,
                    |p| &mut p.evidence,
                ))),
        );
    body = body
        .child(hairline(t.hairline).w_full().key("review-source-divider"))
        .child(inputs)
        .child(
            line()
                .key("review-files-heading")
                .child(heading("关联文件", t))
                .child(flex())
                .child(sub(format!("原文修订 {}", file.revision), t)),
        )
        .child(
            line()
                .key("review-files-filter")
                .child(field(
                    &p.file,
                    "kb-review-file-query",
                    "查找项目文件",
                    "按文件名查找 Git 已跟踪的文件…",
                    t,
                    |p| &mut p.file,
                ))
                .child(secondary(
                    "kb-review-files",
                    "查找文件",
                    Some(&icons::SEARCH),
                    false,
                    t,
                    DesktopState::review_files,
                )),
        );
    if let Some(found) = &p.found {
        if found.paths.is_empty() {
            body = body.child(sub("未找到文件，可以在下方直接填写相对路径。", t));
        }
        for (i, name) in found.paths.iter().enumerate() {
            let path = name.clone();
            body = body.child(
                line()
                    .key(format!("review-git-file-{i}"))
                    .child(sub(name, t).min_w(0.).grow(1.).shrink())
                    .child(secondary(
                        format!("kb-review-pick-{i}"),
                        "添加",
                        Some(&icons::PLUS),
                        false,
                        t,
                        move |s| s.review_add_file(&path),
                    )),
            );
        }
        if found.more {
            body = body.child(sub("只显示部分匹配，请缩小查找范围。", t));
        }
    }
    body.child(sub("项目相对路径，每行一个", t).key("review-paths-heading"))
        .child(
            el().key("review-paths-field")
                .w_full()
                .h(83.)
                .padding(8.)
                .radius(8.)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .child(
                    TextArea::new(&p.paths)
                        .plain()
                        .label("项目相对路径")
                        .placeholder("src/sync.rs")
                        .rows(3)
                        .width(None)
                        .line_home_end(true)
                        .on_edit(|s: &mut DesktopState| &mut s.kb.review.paths)
                        .build(&t.kit)
                        .key("kb-review-paths"),
                ),
        )
}
const KINDS: [(KbReviewCategory, &str); 5] = [
    (KbReviewCategory::NoResult, "没找到资料"),
    (KbReviewCategory::WrongCitation, "引用不对"),
    (KbReviewCategory::Incorrect, "结论错误"),
    (KbReviewCategory::Outdated, "版本过期"),
    (KbReviewCategory::WriteFailure, "无法写回"),
];
fn report(p: &Panel, t: &PigcodeTheme) -> El {
    let mut types = line().flex_wrap();
    for (i, (kind, name)) in KINDS.iter().enumerate() {
        let category = *kind;
        types = types.child(secondary(
            format!("kb-review-kind-{i}"),
            *name,
            None,
            Some(category) == p.kind,
            t,
            move |s| s.kb.review.kind = Some(category),
        ));
    }
    let mut form = section()
        .gap(12.)
        .child(heading("遇到了什么问题？", t))
        .child(types)
        .child(heading("简短说明（选填）", t))
        .child(line().child(field(
            &p.label,
            "kb-review-label",
            "简短说明",
            "请勿填写密钥或私密内容",
            t,
            |p| &mut p.label,
        )));
    if let Some(target) = &p.case_target {
        form = form.child(chrome::control(
            line()
                .padding(6.)
                .key("kb-review-attach")
                .role("checkbox")
                .checked(p.attach)
                .label("附上原文位置")
                .child(chrome::task_mark(p.attach, t))
                .child(
                    sub(format!("附上原文位置   {}", target.rel_path), t)
                        .min_w(0.)
                        .shrink(),
                )
                .on_press(|s: &mut DesktopState| s.kb.review.attach = !s.kb.review.attach),
            false,
            t,
        ));
    }
    form.child(sub("仅记录分类、时间和主动填写的内容。不会自动保存搜索词、问句、回答或原文。当前主机和已配对设备可查看，可随时删除。",t))
}
fn cases(page: &KbReviewResult, t: &PigcodeTheme) -> El {
    let mut body = section().child(
        line()
            .child(heading(
                format!(
                    "未处理 {}   ·   共 {} 个案例",
                    page.open_cases, page.total_cases
                ),
                t,
            ))
            .child(flex())
            .children((page.total_cases > 0).then(|| {
                secondary("kb-review-clear", "清空案例", None, false, t, |s| {
                    s.kb.review.confirm = Some(Confirm::Clear)
                })
            })),
    );
    if page.cases.is_empty() {
        return body.child(
            sub(
                "暂无案例。查找资料或使用问答时，可以主动记录没找到或不准确的地方。",
                t,
            )
            .key("kb-review-no-cases"),
        );
    }
    for (i, item) in page.cases.iter().enumerate() {
        let name = KINDS
            .iter()
            .find(|(k, _)| k == &item.kind)
            .map_or("其他", |(_, n)| *n);
        let mut info = col()
            .grow(1.)
            .min_w(0.)
            .shrink()
            .gap(5.)
            .child(heading(
                format!(
                    "{name}   ·   {}",
                    if item.resolved_at.is_some() {
                        "已处理"
                    } else {
                        "待处理"
                    }
                ),
                t,
            ))
            .child(sub(date(&item.created_at), t));
        if !item.label.is_empty() {
            info = info.child(sub(&item.label, t).color(t.text_primary));
        }
        if let Some(path) = &item.rel_path {
            info = info.child(sub(path, t));
        }
        let change = item.clone();
        let delete = item.clone();
        let (id, label, action) = if item.resolved_at.is_some() {
            ("reopen", "重新打开", KbReviewCaseAction::Reopen)
        } else {
            ("resolve", "标为已处理", KbReviewCaseAction::Resolve)
        };
        body = body
            .child(
                hairline(t.hairline)
                    .w_full()
                    .key(format!("case-divider-{}", item.id)),
            )
            .child(
                line()
                    .key(format!("case-row-{}", item.id))
                    .py(6.)
                    .child(info)
                    .children(item.note_key.clone().map(|key| {
                        secondary(
                            format!("kb-review-case-open-{i}"),
                            "原文",
                            None,
                            false,
                            t,
                            move |s| s.review_original(key.clone()),
                        )
                    }))
                    .child(secondary(
                        format!("kb-review-{id}-{i}"),
                        label,
                        None,
                        false,
                        t,
                        move |s| s.review_case(action, Some(&change)),
                    ))
                    .child(secondary(
                        format!("kb-review-delete-{i}"),
                        "删除",
                        None,
                        false,
                        t,
                        move |s| s.kb.review.confirm = Some(Confirm::Delete(delete.clone())),
                    )),
            );
    }
    body.children(paging(page, true, t))
}

fn footer(p: &Panel, allowed: bool, t: &PigcodeTheme) -> El {
    let mut actions = line();
    if !allowed {
        return actions.child(sub("请先选择可用项目，或检查知识库挂载。", t).color(warning(t)));
    }
    if p.busy() {
        return actions.child(sub("正在核对主机记录…", t));
    }
    if let Some(what) = &p.confirm {
        let label = match what {
            Confirm::Remove => "解除关联并清除验证记录？原文不变。",
            Confirm::Delete(_) => "删除所选案例？此操作无法撤销。",
            Confirm::Clear => "清空本范围的全部案例？含已处理项，此操作无法撤销。",
        };
        return actions
            .child(sub(label, t).color(warning(t)).min_w(0.).grow(1.).shrink())
            .child(secondary(
                "kb-review-cancel",
                "取消",
                None,
                false,
                t,
                |s| s.kb.review.confirm = None,
            ))
            .child(primary(
                "kb-review-confirm",
                "确认",
                t,
                DesktopState::review_confirm,
            ));
    }
    let hint = match p.mode {
        Mode::Queue => "仅在能比较 Pigcode 运行前后的 Git 变化时提醒，原文保持不变。",
        Mode::Pick => "仅从当前知识库选择一篇笔记。",
        Mode::Detail => "验证信息保存在主机，不写入原文。",
        Mode::Cases => "记录仅保存在当前主机，已配对设备可查看。",
        Mode::Report => "不自动收集原始问句和私有正文。",
    };
    actions = actions.child(sub(hint, t).font(t.ty_small).grow(1.).min_w(0.).shrink());
    match p.mode {
        Mode::Queue if p.project().is_some() => {
            actions.child(primary("kb-review-add", "关联笔记", t, |s| {
                s.review_go(Mode::Pick, None)
            }))
        }
        Mode::Cases => actions.child(primary("kb-review-new-case", "记录案例", t, |s| {
            s.review_go(Mode::Report, None)
        })),
        Mode::Report => actions.child(primary("kb-review-submit-case", "记录案例", t, |s| {
            s.review_case(KbReviewCaseAction::Create, None)
        })),
        Mode::Detail => {
            if p.link().is_some() && !p.stale {
                actions = actions.child(secondary(
                    "kb-review-remove",
                    "解除关联",
                    None,
                    false,
                    t,
                    |s| s.kb.review.confirm = Some(Confirm::Remove),
                ));
            }
            if p.stale {
                actions = actions.child(primary(
                    "kb-review-refresh-stale",
                    "刷新后重新核对",
                    t,
                    |s| s.review_load(true, None),
                ))
            } else if p.target().is_some() && p.project().is_some() {
                let label = match p.link() {
                    None => "确认关联并记录验证",
                    Some(l) if l.change_count > 0 => "确认仍有效",
                    _ => "保存验证结果",
                };
                actions = actions.child(primary(
                    "kb-review-verify",
                    label,
                    t,
                    DesktopState::review_verify,
                ));
            }
            actions
        }
        _ => actions,
    }
}

pub(crate) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let p = &s.kb.review;
    if p.minimized && s.nav == PrimaryNav::KnowledgeBase && !s.kb.has_open_overlay() {
        layer.push(
            row()
                .key("kb-review-return-bar")
                .absolute(66., s.window_size[1] - 58.)
                .center_y()
                .padding(5.)
                .gap(6.)
                .radius(19.)
                .fill(t.elevated_bg.alpha(1.))
                .border(0.5, t.hairline)
                .child(secondary(
                    "kb-review-return",
                    "返回复核",
                    Some(&icons::LIST_CHECKS),
                    false,
                    t,
                    DesktopState::review_return,
                ))
                .child(
                    chrome::toolbar_button(
                        "kb-review-dismiss",
                        "关闭复核",
                        &icons::CLOSE,
                        false,
                        t,
                    )
                    .on_press(|s: &mut DesktopState| *s.kb.review = Default::default()),
                ),
        );
    }
    if !p.open {
        return;
    }
    let library = p.library(s);
    let allowed = p.allowed(s);
    let width = (s.window_size[0] - 42.).clamp(350., 654.);
    let height =
        (s.window_size[1] - 42.).clamp(375., if p.mode == Mode::Report { 446. } else { 668. });
    let name = match p.mode {
        Mode::Queue | Mode::Cases => "知识复核",
        Mode::Pick => "关联笔记",
        Mode::Detail => "核对笔记",
        Mode::Report => "记录案例",
    };
    let mut header = line();
    if !p.direct && matches!(p.mode, Mode::Pick | Mode::Detail | Mode::Report) {
        header = header.child(
            chrome::toolbar_button("kb-review-back", "返回", &icons::CHEVRON_LEFT, false, t)
                .on_press(DesktopState::kb_review_back),
        );
    }
    header = header
        .child(text(name).font(t.ty_page_title).color(t.text_primary))
        .child(
            text(library.map_or_else(|| "未连接".to_owned(), |kb| kb.name.clone()))
                .font(t.ty_caption)
                .color(t.text_muted)
                .min_w(0.)
                .shrink()
                .grow(1.)
                .truncate(),
        );
    if !matches!(p.mode, Mode::Report | Mode::Pick) && !p.busy() {
        header = header.child(secondary(
            "kb-review-refresh",
            "刷新",
            None,
            false,
            t,
            |s| s.review_load(s.kb.review.target().is_some(), None),
        ));
    }
    header = header.child(
        chrome::toolbar_button("kb-review-close", "关闭复核", &icons::CLOSE, false, t)
            .on_press(|s: &mut DesktopState| *s.kb.review = Default::default()),
    );
    let mut bar = line()
        .child(sub("项目", t))
        .children(library.map(|k| project_picker(s, k, t)))
        .child(flex());
    if matches!(p.mode, Mode::Queue | Mode::Cases) {
        let cases = p.page.as_ref().map_or(0, |page| page.open_cases);
        let label = if cases == 0 {
            "问题案例".into()
        } else {
            format!("问题案例 · {cases}")
        };
        bar = bar
            .child(secondary(
                "kb-review-queue",
                "关联笔记",
                None,
                p.mode == Mode::Queue,
                t,
                |s| s.review_go(Mode::Queue, None),
            ))
            .child(secondary(
                "kb-review-cases",
                label,
                None,
                p.mode == Mode::Cases,
                t,
                |s| s.review_go(Mode::Cases, None),
            ));
    }
    let mut body = col()
        .key(format!("kb-review-body-{}", p.mode as u8))
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .gap(10.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if allowed {
        if let Some(message) = p.error.as_ref().or(p.notice.as_ref()) {
            body = body.child(sub(message, t).key("kb-review-status").color(
                if p.error.is_some() {
                    warning(t)
                } else {
                    t.text_secondary
                },
            ));
        }
        body = body.child(match p.mode {
            Mode::Detail => detail(p, t),
            Mode::Report => report(p, t),
            Mode::Pick => pick(p, t),
            Mode::Queue | Mode::Cases => {
                if let Some(page) = &p.page {
                    if p.mode == Mode::Queue {
                        queue(page, p, t)
                    } else {
                        cases(page, t)
                    }
                } else {
                    el()
                }
            }
        });
    } else {
        body = body.child(sub(
            "当前范围不可用。请选择项目，或在知识库设置中管理挂载。",
            t,
        ));
    }
    let card = col()
        .key("kb-review-panel")
        .role("dialog")
        .label(name)
        .modal(true, DesktopState::kb_review_back)
        .w(width)
        .h(height)
        .padding(if height < 620. { 16. } else { 20. })
        .gap(if height < 620. { 8. } else { 12. })
        .radius(14.)
        .clip_rounded(14.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(header)
        .child(bar)
        .child(hairline(t.hairline).w_full())
        .child(body)
        .child(hairline(t.hairline).w_full())
        .child(footer(p, allowed, t));
    layer.push(
        el().key("kb-review-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.48 } else { 0.22 }))
            .on_press(|_: &mut DesktopState| {})
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-review-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(card),
    );
    if p.menu
        && let Some(kb) = library
    {
        menu(s, kb, t, layer);
    }
}
