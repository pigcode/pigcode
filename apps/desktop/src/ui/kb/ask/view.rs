use super::super::chrome;
use super::*;
use crate::ui::{
    icons,
    settings::{pill_primary_btn as primary, pill_secondary_btn as secondary},
    theme::PigcodeTheme,
};
use rune::{Color, El, Key, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, TextInput, popover, scrim};

pub(crate) fn entry(t: &PigcodeTheme) -> El {
    secondary(
        "kb-qs-ask",
        "问当前库",
        Some(&icons::MESSAGE_SQUARE),
        false,
        t,
        |s| {
            if s.kb.quick_switcher.query.preedit().is_none() {
                s.kb_open_ask(s.kb.quick_switcher.query.text.trim().to_owned());
            }
        },
    )
}

fn dropdown(key: &'static str, which: Menu, label: String, t: &PigcodeTheme) -> El {
    chrome::control(
        row()
            .key(key)
            .h(28.)
            .px(10.)
            .min_w(0.)
            .grow(1.)
            .shrink()
            .center_y()
            .gap(6.)
            .role("button")
            .label(label.clone())
            .help(label.clone())
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .min_w(0.)
                    .grow(1.)
                    .shrink()
                    .truncate(),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 11.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .on_press(move |s: &mut DesktopState| {
                let p = &mut s.kb.ask;
                if p.question.preedit().is_none() {
                    p.menu = Some(which);
                }
            }),
        true,
        t,
    )
}

fn option(
    key: String,
    label: String,
    selected: bool,
    t: &PigcodeTheme,
    choose: impl Fn(&mut Panel) + 'static,
) -> El {
    chrome::control(
        row()
            .key(key)
            .role("menuitem")
            .h(30.)
            .w_full()
            .px(8.)
            .gap(6.)
            .center_y()
            .checked(selected)
            .label(label.clone())
            .help(label.clone())
            .child(
                text(label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.)
                    .shrink()
                    .min_w(0.)
                    .truncate(),
            )
            .children(
                selected.then(|| icon(&icons::CHECK, 12.).color(t.text_primary).a11y_hidden()),
            )
            .on_press(move |s: &mut DesktopState| {
                s.kb.ask.menu = None;
                if !selected {
                    s.kb_ask_reset();
                    choose(&mut s.kb.ask);
                }
            }),
        selected,
        t,
    )
}

fn menu(s: &DesktopState, which: Menu, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let p = &s.kb.ask;
    let mut list = col()
        .key("kb-ask-choices")
        .w(282.)
        .max_h(228.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let key = match which {
        Menu::Project => {
            list = list.child(option(
                "kb-ask-global".into(),
                "仅全局启用的库".into(),
                p.project.is_none(),
                t,
                |p| {
                    p.project = None;
                    if p.range == Range::Project {
                        p.range = Range::Library;
                    }
                },
            ));
            for project in s
                .projects
                .iter()
                .filter(|pr| p.host.as_ref().is_some_and(|id| id.0 == pr.host_id))
            {
                let id = ProjectId(project.id.clone());
                list = list.child(option(
                    format!("kb-ask-project-{}", id.0),
                    project.name.clone(),
                    p.project.as_ref() == Some(&id),
                    t,
                    move |p| p.project = Some(id.clone()),
                ));
            }
            "kb-ask-project"
        }
        Menu::Range => {
            for (i, (name, range)) in s.kb_ask_ranges().into_iter().enumerate() {
                list = list.child(option(
                    format!("kb-ask-range-{i}"),
                    name,
                    p.range == range,
                    t,
                    move |p| p.range = range.clone(),
                ));
            }
            "kb-ask-range"
        }
    };
    layer.push(
        scrim::<DesktopState>("kb-ask-menu-scrim", |s| s.kb.ask.menu = None)
            .fill(Color::TRANSPARENT),
    );
    layer.push(popover::anchored(
        &t.kit,
        chrome::menu(list, t),
        key,
        Placement::BottomStart,
        4.,
    ));
}

fn open(n: usize, id: String, key: &str, t: &PigcodeTheme) -> El {
    chrome::control(
        row()
            .key(format!("kb-ask-{key}-{n}"))
            .role("button")
            .label(format!("打开引用 {n} 的原文"))
            .help("在另一侧打开原文")
            .h(24.)
            .center_y()
            .px(7.)
            .gap(5.)
            .child(
                text(if key == "cite" {
                    format!("引用 {n}")
                } else {
                    "查看原文".into()
                })
                .font(t.ty_small)
                .color(t.text_primary),
            )
            .child(
                icon(&super::super::ICON_SPLIT_H, 11.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .on_press(move |s: &mut DesktopState| s.kb_ask_open_source(id.clone())),
        false,
        t,
    )
}

fn label(source: &KbAskSource) -> String {
    let summary = &source.hit.note;
    let version = source
        .version
        .as_deref()
        .map(|v| format!(" · {v}"))
        .unwrap_or_default();
    format!(
        "{} · {}{version} · 修订 {}{}",
        source.kb_name,
        summary.rel_path,
        summary.revision,
        if source.truncated {
            " · 长段落节选"
        } else {
            ""
        }
    )
}

fn source_row(p: &Panel, n: usize, source: &KbAskSource, t: &PigcodeTheme) -> El {
    let id = &source.source_id;
    let detail = p.review.as_ref().filter(|r| r.source_id == *id);
    let checked = !source.truncated && !p.excluded.contains(id);
    let clipped = source.truncated;
    let expanded = p.expanded.contains(id);
    let mark = id.clone();
    let show = id.clone();
    let mut heading = source.hit.note.title.clone();
    if let Some(place) = &source.hit.passage {
        for part in &place.headings {
            heading.push_str(" › ");
            heading.push_str(part);
        }
    }
    let select = chrome::control(
        el().key(format!("kb-ask-check-{n}"))
            .size(24., 24.)
            .center()
            .role("checkbox")
            .label(if clipped {
                format!("资料 {n} 为长段落节选，仅供查看")
            } else {
                format!("选择资料 {n}")
            })
            .checked(checked)
            .child(chrome::task_mark(checked, t))
            .on_press(move |s: &mut DesktopState| {
                let p = &mut s.kb.ask;
                if clipped || p.ticket.is_some() {
                    return;
                }
                if !p.excluded.remove(&mark) {
                    p.excluded.insert(mark.clone());
                }
                p.answer = None;
                p.review = None;
            }),
        false,
        t,
    );
    let toggle = chrome::control(
        row()
            .key(format!("kb-ask-expand-{n}"))
            .role("button")
            .label(format!(
                "{}引用 {n} 的原文",
                if expanded { "收起" } else { "展开" }
            ))
            .h(24.)
            .min_w(0.)
            .grow(1.)
            .shrink()
            .gap(6.)
            .px(4.)
            .center_y()
            .child(
                text(format!("{n}  {heading}"))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            )
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    11.,
                )
                .color(t.text_muted)
                .a11y_hidden(),
            )
            .on_press(move |s: &mut DesktopState| {
                let p = &mut s.kb.ask;
                if !p.expanded.remove(&show) {
                    p.expanded.insert(show.clone());
                }
            }),
        false,
        t,
    );
    let info = label(source);
    let mut result = col()
        .key(format!("kb-ask-source-{n}"))
        .w_full()
        .gap(4.)
        .py(8.)
        .child(
            row()
                .w_full()
                .gap(5.)
                .center_y()
                .child(select)
                .child(toggle)
                .child(open(n, id.clone(), "open", t)),
        )
        .child(
            text(info.clone())
                .help(info)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        )
        .child(
            text(if expanded {
                source.excerpt.clone()
            } else {
                source
                    .hit
                    .snippet
                    .clone()
                    .unwrap_or_else(|| source.excerpt.clone())
            })
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap_anywhere()
            .max_lines(if expanded { 512 } else { 2 }),
        );
    if let Some(hint) = &source.review {
        let previous = hint.version.as_ref().map_or_else(
            || "请在关联项目中核对".into(),
            |v| {
                format!(
                    "上次验证 {v}   ·   {}",
                    hint.verified_at
                        .as_deref()
                        .unwrap_or("")
                        .split('T')
                        .next()
                        .unwrap_or_default()
                )
            },
        );
        let state = if hint.pending {
            "待复核   ·   "
        } else if hint.source_changed {
            "原文已修改   ·   "
        } else {
            ""
        };
        result = result.child(
            text(format!("{state}{previous}"))
                .key(format!("kb-ask-review-{n}"))
                .font(t.ty_caption)
                .color(if state.is_empty() {
                    t.text_secondary
                } else {
                    t.warning
                })
                .wrap_anywhere(),
        );
    }
    if let Some(review) = detail {
        result = result.child(
            text(review.notice.clone())
                .font(t.ty_caption)
                .color(t.warning)
                .wrap(),
        );
        if let Some(new) = &review.latest {
            result = result
                .child(
                    text(format!("当前版本 · {}", label(new)))
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap_anywhere(),
                )
                .child(
                    text(new.excerpt.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .wrap_anywhere(),
                );
        }
    }
    result
}

fn model_row(s: &DesktopState, t: &PigcodeTheme) -> El {
    let p = &s.kb.ask;
    let Some(model) = p.model.as_ref() else {
        return text(if p.status_ticket.is_some() {
            "正在检查本机问答模型…"
        } else {
            "请升级主机或使用普通搜索。"
        })
        .font(t.ty_caption)
        .color(t.text_muted);
    };
    let status = match model.state {
        KbAskModelState::Ready => format!("{}  ·  本地推理，片段不发送给外部模型", model.name),
        KbAskModelState::Installing => format!(
            "正在下载并校验模型   {} / {} MB",
            model.downloaded_bytes / 1_000_000,
            model.total_bytes / 1_000_000
        ),
        _ if p.confirm_install => format!(
            "从 GitHub 和 Hugging Face 下载 {}，约 {:.2} GB。安装时不发送问题和原文。",
            model.name,
            model.total_bytes as f64 / 1e9
        ),
        _ => format!("{} · {}", model.name, model.message),
    };
    let local = s.local_host_id == p.host;
    let mut line = row().w_full().gap(6.).center_y().child(
        text(status)
            .font(t.ty_small)
            .color(t.text_secondary)
            .grow(1.)
            .shrink()
            .min_w(0.)
            .wrap(),
    );
    if matches!(
        model.state,
        KbAskModelState::Missing | KbAskModelState::Failed
    ) && p.status_ticket.is_none()
    {
        if !local {
            return line.child(
                text("请在该主机上安装")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        }
        if p.confirm_install {
            line = line.child(secondary(
                "kb-ask-install-cancel",
                "取消",
                None,
                false,
                t,
                |s| s.kb.ask.confirm_install = false,
            ));
        }
        line = line.child(secondary(
            "kb-ask-install",
            if p.confirm_install {
                "确认下载"
            } else {
                "安装本地模型"
            },
            None,
            false,
            t,
            |s| {
                if s.kb.ask.confirm_install {
                    s.kb.ask.confirm_install = false;
                    s.kb_ask_request(Command::Install);
                } else {
                    s.kb.ask.confirm_install = true;
                }
            },
        ));
    }
    line
}

fn answer(p: &Panel, preview: &KbAskPreview, t: &PigcodeTheme) -> Option<El> {
    let result = p.answer.as_ref()?;
    let title = match result.status {
        KbAskStatus::Answered => "原文摘答",
        KbAskStatus::Conflict => "资料冲突",
        KbAskStatus::Insufficient => "资料不足",
        KbAskStatus::SourcesOnly => "请核对资料",
    };
    let mut parts = col()
        .key("kb-ask-answer")
        .w_full()
        .gap(8.)
        .padding(12.)
        .radius(10.)
        .fill(t.field_bg)
        .child(text(title).font(t.ty_ui_medium).color(t.text_primary));
    if let Some(review) = &p.review {
        parts = parts.child(
            text(review.notice.clone())
                .font(t.ty_caption)
                .color(t.warning)
                .wrap(),
        );
    }
    for c in &result.claims {
        if let Some((i, source)) = preview
            .sources
            .iter()
            .enumerate()
            .find(|(_, src)| src.source_id == c.source_id)
        {
            let info = if result.status == KbAskStatus::Conflict {
                label(source)
            } else {
                source.hit.note.title.clone()
            };
            parts = parts
                .child(
                    text(c.text.clone())
                        .font(t.ty_ui)
                        .color(t.text_primary)
                        .wrap_anywhere(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(open(i + 1, source.source_id.clone(), "cite", t))
                        .child(
                            text(info)
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate()
                                .min_w(0.)
                                .grow(1.)
                                .shrink(),
                        ),
                );
        }
    }
    Some(
        parts.child(
            text(result.notice.clone())
                .font(t.ty_small)
                .color(t.text_secondary)
                .wrap(),
        ),
    )
}
pub(crate) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let p = &s.kb.ask;
    if s.nav != PrimaryNav::KnowledgeBase {
        return;
    }
    if p.minimized && !s.kb.has_open_overlay() {
        layer.push(
            row()
                .key("kb-ask-resume-bar")
                .absolute(62., s.window_size[1] - 58.)
                .gap(6.)
                .padding(5.)
                .center_y()
                .radius(19.)
                .fill(t.elevated_bg.alpha(1.))
                .border(0.5, t.hairline)
                .child(secondary(
                    "kb-ask-return",
                    "返回问答",
                    Some(&icons::MESSAGE_SQUARE),
                    false,
                    t,
                    |s| {
                        s.kb.ask.minimized = false;
                        s.kb.ask.open = true;
                    },
                ))
                .child(
                    chrome::toolbar_button("kb-ask-dismiss", "关闭问答", &icons::CLOSE, false, t)
                        .on_press(|s: &mut DesktopState| s.kb_close_ask()),
                ),
        );
    }
    if !p.open {
        return;
    }
    let width = (s.window_size[0] - 42.).clamp(330., 660.);
    let height = (s.window_size[1] - 44.).clamp(386., 708.);
    let library = p
        .active(s)
        .map_or_else(|| "未连接".to_owned(), |k| k.name.clone());
    let host = p
        .host
        .as_ref()
        .and_then(|h| s.host_meta(&h.0))
        .map_or_else(|| "主机".to_owned(), |h| h.name.clone());
    let project = p.project.as_ref().map_or_else(
        || "仅全局启用的库".to_owned(),
        |id| {
            s.project_by_id(&id.0)
                .map_or_else(|| id.0.clone(), |pr| pr.name.clone())
        },
    );
    let range = match &p.range {
        Range::Library => "当前知识库".into(),
        Range::Project => "项目可见的全部知识库".into(),
        Range::Note { title, .. } => format!("当前笔记 · {title}"),
        Range::Folder(folder) => format!("目录 · {folder}"),
    };
    let query = TextInput::new(&p.question)
        .plain()
        .label("向知识库提问")
        .placeholder("输入问题，先查看可用原文…")
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.kb.ask.question)
        .on_change(|s: &mut DesktopState, _| {
            if s.kb.ask.question.preedit().is_none() {
                s.kb_ask_reset();
            }
        })
        .on_key(|s: &mut DesktopState, e, _| {
            if s.kb.ask.question.preedit().is_some() {
                return false;
            }
            if e.key == Key::Enter {
                s.kb_ask_prepare();
                return true;
            }
            if e.key == Key::Escape {
                s.kb_close_ask();
                return true;
            }
            false
        })
        .build(&t.kit)
        .key("kb-ask-input")
        .on_mount(|_: &mut DesktopState, tx| tx.focus("kb-ask-input", false));
    let scope = p.scope(s);
    let mut body = col()
        .key("kb-ask-scroll")
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .gap(9.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Err(message) = &scope {
        body = body.child(text(*message).font(t.ty_caption).color(t.warning).wrap());
    } else if let Ok(scope) = &scope
        && scope.kb_ids.len() > 1
    {
        let names = scope
            .kb_ids
            .iter()
            .filter_map(|id| s.kb.kb_by_id(id))
            .map(|k| k.name.as_str())
            .collect::<Vec<_>>();
        body = body.child(
            text(format!("本次范围　{}", names.join("、")))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap_anywhere(),
        );
    }
    if let Some(err) = &p.error {
        body = body.child(
            text(err.clone())
                .font(t.ty_caption)
                .color(t.warning)
                .wrap_anywhere(),
        );
    }
    if let Some(preview) = &p.preview {
        body = body.children(answer(p, preview, t));
        if let Some(kb) = p
            .library
            .as_ref()
            .filter(|k| preview.scope.kb_ids.contains(k))
        {
            let scope = KbReviewScope {
                host_id: preview.scope.host_id.clone(),
                kb_id: kb.clone(),
                project_id: preview.scope.project_id.clone(),
            };
            let empty = preview.sources.is_empty();
            let selected = preview
                .sources
                .iter()
                .filter(|s| {
                    s.hit.kb_id == *kb && !s.truncated && !p.excluded.contains(&s.source_id)
                })
                .collect::<Vec<_>>();
            let target = if selected.len() == 1 {
                let n = &selected[0].hit.note;
                n.content_sha256.as_ref().map(|sha| KbManualTarget {
                    kb_id: kb.clone(),
                    note_key: n.note_key.clone(),
                    rel_path: n.rel_path.clone(),
                    revision: n.revision,
                    content_sha256: sha.clone(),
                })
            } else {
                None
            };
            let kind = if empty
                || p.answer
                    .as_ref()
                    .is_some_and(|a| a.status == KbAskStatus::Insufficient)
            {
                KbReviewCategory::NoResult
            } else if selected.iter().any(|s| {
                s.review
                    .as_ref()
                    .is_some_and(|h| h.pending || h.source_changed)
            }) {
                KbReviewCategory::Outdated
            } else {
                KbReviewCategory::Incorrect
            };
            body = body.child(row().w_full().child(secondary(
                "kb-ask-report",
                if empty {
                    "记录没找到的资料"
                } else {
                    "记录问题案例"
                },
                None,
                false,
                t,
                move |s| s.kb_report_case(scope.clone(), kind, target.clone()),
            )));
        }
        body = body.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    text(format!(
                        "备选资料 · 已选 {} / {}",
                        p.selected().len(),
                        preview.sources.len()
                    ))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
                )
                .child(
                    text(preview.notice.clone())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .wrap(),
                ),
        );
        for (i, source) in preview.sources.iter().enumerate() {
            body = body
                .child(hairline(t.hairline).w_full())
                .child(source_row(p, i + 1, source, t));
        }
    } else if p.ticket.is_none() {
        body = body.child(
            col()
                .w_full()
                .grow(1.)
                .center()
                .gap(9.)
                .child(
                    icon(&super::super::ICON_BOOK_OPEN, 23.)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text("先核对原文，再生成回答")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text("仅在本次选择的范围里查找，不读取其他会话。")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        );
    }
    let mut actions = row().w_full().center_y().gap(10.);
    if p.ticket.is_some() {
        actions = actions
            .child(
                text(p.busy)
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .grow(1.),
            )
            .child(secondary("kb-ask-cancel", "取消", None, false, t, |s| {
                s.kb_ask_reset()
            }));
    } else {
        let can_answer = p
            .model
            .as_ref()
            .is_some_and(|m| m.state == KbAskModelState::Ready)
            && !p.selected().is_empty()
            && scope.is_ok()
            && p.review.is_none();
        actions = actions.child(
            text("只读 · 本次问答不会写入笔记或会话")
                .font(t.ty_small)
                .color(t.text_muted)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .truncate(),
        );
        if can_answer {
            actions = actions.child(primary(
                "kb-ask-generate",
                if p.answer.is_some() {
                    "重新回答"
                } else {
                    "生成回答"
                },
                t,
                DesktopState::kb_ask_generate,
            ));
        }
    }
    let card = col()
        .key("kb-ask-panel")
        .role("dialog")
        .label("问当前库")
        .modal(true, |s: &mut DesktopState| s.kb_close_ask())
        .w(width)
        .h(height)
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
                .gap(12.)
                .center_y()
                .child(text("问当前库").font(t.ty_page_title).color(t.text_primary))
                .child(
                    text(format!("{host} · {library}"))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    chrome::toolbar_button("kb-ask-close", "关闭问答", &icons::CLOSE, false, t)
                        .on_press(|s: &mut DesktopState| s.kb_close_ask()),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(dropdown("kb-ask-project", Menu::Project, project, t))
                .child(dropdown("kb-ask-range", Menu::Range, range, t)),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .child(
                    el().grow(1.)
                        .shrink()
                        .min_w(0.)
                        .px(10.)
                        .h(34.)
                        .radius(8.)
                        .fill(t.content_bg)
                        .border(0.5, t.hairline)
                        .center_y()
                        .child(query),
                )
                .child(secondary(
                    "kb-ask-find",
                    "查找资料",
                    Some(&icons::SEARCH),
                    false,
                    t,
                    DesktopState::kb_ask_prepare,
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(body)
        .child(hairline(t.hairline).w_full())
        .child(model_row(s, t))
        .child(actions);
    layer.push(
        el().key("kb-ask-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.48 } else { 0.22 }))
            .on_press(|s: &mut DesktopState| s.kb_close_ask())
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-ask-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(card),
    );
    if let Some(which) = p.menu {
        menu(s, which, t, layer);
    }
}
