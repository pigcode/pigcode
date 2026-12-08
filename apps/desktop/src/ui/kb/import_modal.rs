//! Minimalist single-screen 「导入外部知识库」 wizard modal (`kb.importExternal`),
//! strictly adhering to `agents/desktop-settings-style.md` (ChatGPT 2026 flat hairline language):
//! - Zero nested bordered cards, zero verbose multi-step chrome.
//! - One-way read-only migration: source directory is never modified.
//! - Seamless transition from Form state -> Completion Report state inside the same modal.

use pigcode_protocol::kb::{KbAgentPolicy, KbImportReport, KbImportSourceKind};
use rune::{El, ScrollSpec, TextEdit, Tx, col, el, hairline, icon, row, text};
use rune_kit::TextInput;

use crate::host_bridge::KbFolderPickPurpose;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
};
use crate::ui::theme::PigcodeTheme;

/// Renders the body of the 「导入外部知识库」 modal (either Form state or Completion Report state).
pub fn build_import_kb_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    if let Some(report) = state.kb.import_modal.report.as_ref() {
        build_import_report_body(report, t)
    } else {
        build_import_form_body(state, t)
    }
}

fn build_import_form_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let m = &state.kb.import_modal;
    let cursor = t.interactive_cursor();
    let importing = m.importing;

    let source_kind_pill = build_inline_choice_pill(
        "kb-import-source-kind",
        &[
            ("Obsidian 笔记库", KbImportSourceKind::ObsidianVault),
            ("Markdown 文件夹", KbImportSourceKind::MarkdownFolder),
        ],
        m.source_kind,
        t,
        |s, kind| {
            if !s.kb.import_modal.importing {
                s.kb.import_modal.source_kind = kind;
                s.kb.import_modal.error = None;
            }
        },
    );

    let policy_pill = build_inline_choice_pill(
        "kb-import-policy",
        &[
            ("仅只读", KbAgentPolicy::ReadOnly),
            ("写入需审批", KbAgentPolicy::ApprovalWrite),
            ("自动写入", KbAgentPolicy::AutoWrite),
        ],
        m.default_agent_policy,
        t,
        |s, pol| {
            if !s.kb.import_modal.importing {
                s.kb.import_modal.default_agent_policy = pol;
            }
        },
    );

    let source_placeholder = match m.source_kind {
        KbImportSourceKind::ObsidianVault => "/path/to/obsidian-vault",
        KbImportSourceKind::MarkdownFolder => "/path/to/markdown-notes",
    };

    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text("导入外部知识库")
                        .font(t.ty_page_title)
                        .color(t.text_primary),
                )
                .child(
                    text("单向只读复制，源目录不会被修改")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        )
        .child(instant_interactive(
            el().key("kb-import-close-x")
                .role("button")
                .label("关闭导入外部知识库对话框")
                .cursor(cursor)
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    if !s.kb.import_modal.importing {
                        s.kb_close_import_modal();
                    }
                })
                .child(
                    icon(&icons::CLOSE, 14.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                ),
        ));

    let source_path_field = import_field_group(
        "源目录",
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(import_text_input(
                "kb-import-source-path",
                &m.source_path,
                "外部源目录路径",
                source_placeholder,
                t,
                |s| &mut s.kb.import_modal.source_path,
                |s| s.kb_import_on_source_path_changed(),
            ))
            .child(pill_secondary_btn(
                "kb-import-pick-source",
                "浏览…",
                Some(&icons::FOLDER),
                false,
                t,
                |s| {
                    if !s.kb.import_modal.importing {
                        s.kb_pick_folder(KbFolderPickPurpose::ImportSource);
                    }
                },
            )),
        t,
    );

    let target_name_field = import_field_group(
        "知识库名称",
        import_text_input(
            "kb-import-target-name",
            &m.target_name,
            "导入后的知识库名称",
            "选择或输入源目录后自动填入目录名",
            t,
            |s| &mut s.kb.import_modal.target_name,
            |s| {
                s.kb.import_modal.target_name_dirty =
                    !s.kb.import_modal.target_name.text.trim().is_empty();
                s.kb.import_modal.error = None;
            },
        ),
        t,
    );

    let target_root_field = import_field_group(
        "目标位置（可选）",
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(import_text_input(
                "kb-import-target-root",
                &m.target_root_path,
                "导入目标托管目录路径",
                "留空使用默认托管目录",
                t,
                |s| &mut s.kb.import_modal.target_root_path,
                |s| {
                    s.kb.import_modal.error = None;
                },
            ))
            .child(pill_secondary_btn(
                "kb-import-pick-target",
                "浏览…",
                Some(&icons::FOLDER),
                false,
                t,
                |s| {
                    if !s.kb.import_modal.importing {
                        s.kb_pick_folder(KbFolderPickPurpose::ImportTarget);
                    }
                },
            )),
        t,
    );

    let mut body = col()
        .key("kb-import-form-body")
        .w_full()
        .gap(12.0)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    text("来源类型")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(source_kind_pill),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(source_path_field)
        .child(target_name_field)
        .child(target_root_field)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    text("默认 Agent 权限")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(policy_pill),
        );

    if let Some(err) = m.error.as_deref() {
        body = body.child(
            el().key("kb-import-error").w_full().pt(2.0).child(
                text(err)
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
            ),
        );
    }

    let submit_label = if importing { "正在导入…" } else { "开始导入" };
    let mut submit_btn = pill_primary_btn("kb-import-submit", submit_label, t, |s| {
        if !s.kb.import_modal.importing {
            s.kb_submit_import_external();
        }
    });
    if importing {
        submit_btn = submit_btn.opacity(0.6);
    }

    let mut cancel_btn = pill_secondary_btn("kb-import-cancel", "取消", None, false, t, |s| {
        if !s.kb.import_modal.importing {
            s.kb_close_import_modal();
        }
    });
    if importing {
        cancel_btn = cancel_btn.opacity(0.5);
    }

    let footer = row()
        .w_full()
        .pt(6.0)
        .gap(8.0)
        .center_y()
        .child(
            el().key("kb-import-progress")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .children(importing.then(|| {
                    text("正在只读复制文件并建立全文与图谱索引…")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate()
                })),
        )
        .child(cancel_btn)
        .child(submit_btn);

    body.child(footer)
}

fn build_import_report_body(report: &KbImportReport, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text("导入完成")
                        .font(t.ty_page_title)
                        .color(t.text_primary),
                )
                .child(
                    text(format!(
                        "已单向复制至「{}」，源目录未做任何修改",
                        report.kb.name
                    ))
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
                ),
        )
        .child(instant_interactive(
            el().key("kb-import-report-close-x")
                .role("button")
                .label("关闭导入报告")
                .cursor(cursor)
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.kb_close_import_modal())
                .child(
                    icon(&icons::CLOSE, 14.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                ),
        ));

    let stats = col()
        .key("kb-import-report-stats")
        .w_full()
        .child(report_stat_row(
            "kb-import-stat-notes",
            "已导入笔记",
            format!("{} 篇", report.notes_imported),
            t,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(report_stat_row(
            "kb-import-stat-assets",
            "已导入资源",
            format!("{} 个", report.assets_imported),
            t,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(report_stat_row(
            "kb-import-stat-links",
            "已规范化链接",
            format!("{} 处", report.links_rewritten),
            t,
        ));

    let mut body = col()
        .key("kb-import-report-body")
        .w_full()
        .gap(12.0)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(stats);

    if !report.warnings.is_empty() {
        let mut warn_list = col()
            .key("kb-import-warnings-list")
            .w_full()
            .max_h(152.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for (idx, w) in report.warnings.iter().enumerate() {
            if idx > 0 {
                warn_list = warn_list.child(hairline(t.hairline).w_full().a11y_hidden());
            }
            warn_list = warn_list.child(
                el().key(format!("kb-import-warn-{idx}"))
                    .w_full()
                    .py(7.0)
                    .child(
                        text(w.clone())
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );
        }

        body = body
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text(format!("迁移提醒（{} 条）", report.warnings.len()))
                            .font(t.ty_small)
                            .color(t.text_muted),
                    )
                    .child(warn_list),
            );
    }

    let footer = row()
        .w_full()
        .pt(6.0)
        .gap(8.0)
        .justify_end()
        .child(pill_secondary_btn(
            "kb-import-report-close",
            "关闭",
            None,
            false,
            t,
            |s| s.kb_close_import_modal(),
        ))
        .child(pill_primary_btn(
            "kb-import-report-open",
            "打开知识库",
            t,
            |s| s.kb_open_imported_kb(),
        ));

    body.child(footer)
}

fn report_stat_row(
    key: &'static str,
    label: &'static str,
    value: String,
    t: &PigcodeTheme,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(38.0)
        .center_y()
        .child(
            text(label)
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(
            text(value)
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
}

fn import_field_group(label: &'static str, control: El, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .gap(5.0)
        .child(text(label).font(t.ty_caption).color(t.text_secondary))
        .child(control)
}

fn import_text_input(
    key: &'static str,
    edit: &TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut TextEdit + 'static,
    on_change: fn(&mut DesktopState),
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None)
        .on_edit(on_edit)
        .on_change(move |s: &mut DesktopState, _tx: &mut Tx| {
            on_change(s);
        })
        .on_submit(|s: &mut DesktopState, _tx: &mut Tx| {
            if !s.kb.import_modal.importing && s.kb.import_modal.report.is_none() {
                s.kb_submit_import_external();
            }
        })
        .build(&t.kit)
        .key(key);

    el().grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(32.0)
        .px(10.0)
        .radius(10.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(input)
}
