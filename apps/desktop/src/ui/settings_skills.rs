//! `Settings → Skills` view strictly following `agents/desktop-settings-style.md` (RFC 04 U10):
//! - Zero outer bordered cards; flat hairline layout directly on `content_bg`.
//! - Header (`Skills` + subtitle + `导入目录` / `+ 新建 Skill` capsule buttons).
//! - Quiet inline filter pills (`全部` / `全局托管` / `项目技能` / `外部发现`), project picker, and search input.
//! - Flat hairline rows with source badges, shadow/diagnostic indicators, view/edit, import, delete, and `Switch::flat()`.
//! - Flat `SKILL.md` viewer/editor (metadata hairline rows + Edit/Markdown Preview + auxiliary files list).

use std::collections::BTreeMap;

use pigcode_protocol::{SkillScope, SkillSource, SkillSummary};
use rune::{El, col, el, hairline, icon, row, text};
use rune_kit::markdown::{Markdown, MarkdownStyle};
use rune_kit::syntax::Highlighter;
use rune_kit::{Switch, TextArea, TextInput};

use crate::composer::{
    deduplicate_skill_entries, effective_capability_pack, format_skill_display_body,
    skill_source_badge,
};
use crate::state::{DesktopState, ProjectUiItem, SkillsFilter};
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, mount_settings_modal, pill_primary_btn,
    pill_secondary_btn, quiet_badge, quiet_text_btn, section_header, settings_field_input,
    settings_flat_row, settings_group_section,
};
use crate::ui::settings_mcp::mount_project_picker_popover;
use crate::ui::theme::PigcodeTheme;

pub fn build_skills_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let host_projects = state.settings_host_projects();

    if state.settings.skill_import.open {
        mount_skill_import_modal(state, &host_projects, t, layer);
    }

    if state.settings.skill_editor.open {
        return build_skill_editor_view(state, &host_projects, t);
    }

    let cursor = t.interactive_cursor();
    let header_actions = row()
        .gap(8.0)
        .center_y()
        .child(pill_secondary_btn(
            "settings-skills-import-btn",
            "导入目录",
            Some(&icons::FOLDER_PLUS),
            state.settings.skill_import.open,
            t,
            |s| s.open_skill_import_modal(),
        ))
        .child(pill_primary_btn(
            "settings-skills-new-btn",
            "+ 新建 Skill",
            t,
            |s| s.open_skill_create_editor(),
        ));

    let filter_pills = build_inline_choice_pill(
        "settings-skills-filter",
        &[
            ("全部", SkillsFilter::All),
            ("全局托管", SkillsFilter::GlobalManaged),
            ("项目技能", SkillsFilter::ProjectSkills),
            ("外部发现", SkillsFilter::ExternalDiscovered),
        ],
        state.settings.skills_filter,
        t,
        |s, f| {
            s.settings.skills_filter = f;
        },
    );

    let mut filter_row = row()
        .key("settings-skills-filter-bar")
        .w_full()
        .gap(10.0)
        .center_y()
        .flex_wrap()
        .child(filter_pills)
        .child(el().grow(1.0));

    if !host_projects.is_empty() {
        let selected_proj_name = state
            .settings
            .skills_project_id
            .as_deref()
            .and_then(|pid| host_projects.iter().find(|p| p.id == pid))
            .map_or("全部项目", |p| p.name.as_str());
        let menu_open = state.settings.skills_project_menu_open;
        let mut proj_trigger = row()
            .key("settings-skills-project-picker")
            .role("button")
            .label("选择 Skills 项目作用域")
            .cursor(cursor)
            .h(32.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(if menu_open {
                t.selected
            } else {
                t.settings_control_bg
            })
            .border(0.5, t.control_border)
            .on_press(|s: &mut DesktopState| {
                s.settings.skills_project_menu_open = !s.settings.skills_project_menu_open;
            })
            .child(icon(&icons::FOLDER, 13.0).color(t.text_secondary))
            .child(
                text(selected_proj_name.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .max_w(140.0)
                    .truncate(),
            )
            .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
        if !menu_open {
            proj_trigger = proj_trigger.hover(t.hover).press(t.selected);
        }
        filter_row = filter_row.child(instant_interactive(proj_trigger));

        if menu_open {
            mount_project_picker_popover(
                "settings-skills-project-picker",
                "settings-skills-project-popover",
                &host_projects,
                state.settings.skills_project_id.as_deref(),
                t,
                layer,
                |s| s.settings.skills_project_menu_open = false,
                |s, pid| s.select_skills_project(pid),
            );
        }
    }

    let search_bar = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(32.0)
                .px(10.0)
                .radius(16.0)
                .center_y()
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(
                    TextInput::new(&state.settings.skills_search_edit)
                        .plain()
                        .label("搜索 Skills")
                        .placeholder("按名称、系列（Pack）、Slug 或描述搜索 Skills…")
                        .leading_icon(&icons::SEARCH)
                        .text_style(t.ty_caption)
                        .height(26.0)
                        .width(None)
                        .on_edit(|s: &mut DesktopState| &mut s.settings.skills_search_edit)
                        .build(&t.kit),
                ),
        )
        .child(quiet_text_btn(
            "settings-skills-refresh-btn",
            if state.settings.skills_loading {
                "刷新中…"
            } else {
                "刷新"
            },
            t.text_secondary,
            t,
            |s| s.refresh_settings_skills(),
        ));

    let query = state
        .settings
        .skills_search_edit
        .text
        .trim()
        .to_ascii_lowercase();
    let filtered: Vec<&SkillSummary> = state
        .settings
        .skills
        .iter()
        .filter(|sk| {
            let bucket_ok = match state.settings.skills_filter {
                SkillsFilter::All => true,
                SkillsFilter::GlobalManaged => matches!(sk.source, SkillSource::ManagedGlobal {}),
                SkillsFilter::ProjectSkills => matches!(sk.scope, SkillScope::Project { .. }),
                SkillsFilter::ExternalDiscovered => matches!(
                    sk.source,
                    SkillSource::ExternalUser { .. }
                        | SkillSource::UniversalUser { .. }
                        | SkillSource::ProjectClaude { .. }
                ),
            };
            if !bucket_ok {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            let display_body = format_skill_display_body(sk).to_ascii_lowercase();
            sk.name.to_ascii_lowercase().contains(&query)
                || sk.slug.to_ascii_lowercase().contains(&query)
                || sk.description.to_ascii_lowercase().contains(&query)
                || display_body.contains(&query)
                || sk
                    .pack
                    .as_deref()
                    .is_some_and(|p| p.to_ascii_lowercase().contains(&query))
        })
        .collect();
    let deduped = deduplicate_skill_entries(filtered);

    let mut list_group = col().key("settings-skills-list").w_full().gap(16.0);

    if deduped.is_empty() {
        let empty_msg = if state.settings.skills.is_empty() {
            "当前主机尚未发现 SKILL.md，点击右上角「+ 新建 Skill」或「导入目录」开始"
        } else {
            "没有匹配当前筛选或搜索条件的 Skill"
        };
        list_group = list_group.child(settings_group_section(
            "已发现与托管的 Skills",
            Some(text("0 项").font(t.ty_small).color(t.text_muted)),
            el().w_full()
                .px(16.0)
                .py(18.0)
                .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
            t,
        ));
    } else {
        let mut pack_groups: BTreeMap<String, Vec<(&SkillSummary, Vec<&SkillSummary>)>> =
            BTreeMap::new();
        let mut standalone: Vec<(&SkillSummary, Vec<&SkillSummary>)> = Vec::new();
        for (skill, dups) in deduped {
            if let Some(pack) = effective_capability_pack(skill.pack.as_deref(), &skill.name) {
                pack_groups
                    .entry(pack.to_owned())
                    .or_default()
                    .push((skill, dups));
            } else {
                standalone.push((skill, dups));
            }
        }

        if pack_groups.is_empty() {
            let mut flat_body = col().w_full();
            for (idx, (skill, dups)) in standalone.iter().enumerate() {
                if idx > 0 {
                    flat_body = flat_body.child(hairline(t.hairline).w_full());
                }
                flat_body = flat_body.child(build_skill_row(skill, dups, t));
            }
            list_group = list_group.child(settings_group_section(
                "已发现与托管的 Skills",
                Some(
                    text(format!("{} 项", standalone.len()))
                        .font(t.ty_small)
                        .color(t.text_muted),
                ),
                flat_body,
                t,
            ));
        } else {
            for (pack_name, mut members) in pack_groups {
                members.sort_by(|a, b| {
                    a.0.name
                        .to_ascii_lowercase()
                        .cmp(&b.0.name.to_ascii_lowercase())
                });
                let mut pack_body = col().w_full();
                for (idx, (skill, dups)) in members.iter().enumerate() {
                    if idx > 0 {
                        pack_body = pack_body.child(hairline(t.hairline).w_full());
                    }
                    pack_body = pack_body.child(build_skill_row(skill, dups, t));
                }
                list_group = list_group.child(
                    settings_group_section(
                        format!("{pack_name} · {} 项", members.len()),
                        None,
                        pack_body,
                        t,
                    )
                    .key(format!("settings-skills-pack-{pack_name}")),
                );
            }
            if !standalone.is_empty() {
                let mut solo_body = col().w_full();
                for (idx, (skill, dups)) in standalone.iter().enumerate() {
                    if idx > 0 {
                        solo_body = solo_body.child(hairline(t.hairline).w_full());
                    }
                    solo_body = solo_body.child(build_skill_row(skill, dups, t));
                }
                list_group = list_group.child(
                    settings_group_section(
                        format!("独立技能 · {} 项", standalone.len()),
                        None,
                        solo_body,
                        t,
                    )
                    .key("settings-skills-pack-standalone"),
                );
            }
        }
    }

    let mut page = col()
        .key("settings-skills-page")
        .w_full()
        .gap(18.0)
        .child(section_header(
            "Skills",
            "开放 SKILL.md 标准，对话中输入 /、$ 或 ¥ 快速调用；支持多目录扫描、自动去重与系列分组",
            Some(header_actions),
            t,
        ))
        .child(filter_row)
        .child(search_bar);

    if let Some(err) = &state.settings.skills_error {
        page = page.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 14.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    page.child(list_group)
}

fn build_skill_row(skill: &SkillSummary, duplicates: &[&SkillSummary], t: &PigcodeTheme) -> El {
    let id = skill.id.clone();
    let source_label = skill_source_full_label(&skill.source);
    let display_body = format_skill_display_body(skill);
    let title_color = if skill.enabled && skill.shadowed_by.is_none() {
        t.text_primary
    } else {
        t.text_muted
    };

    let mut title_line = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            row()
                .gap(0.0)
                .center_y()
                .child(text("skill:").font(t.ty_ui).color(t.text_muted))
                .child(text(display_body).font(t.ty_ui_medium).color(title_color)),
        )
        .child(quiet_badge(source_label, t.text_secondary, t));

    if !duplicates.is_empty() {
        let dup_badge = if duplicates.len() == 1 {
            format!("另见于 {}", skill_source_badge(&duplicates[0].source))
        } else {
            format!("另见于 {} 处", duplicates.len())
        };
        title_line = title_line.child(quiet_badge(dup_badge, t.text_muted, t));
    }
    if skill.file_count > 1 {
        title_line = title_line.child(quiet_badge(
            format!("{} 个文件", skill.file_count),
            t.text_muted,
            t,
        ));
    }
    if let Some(shadow) = &skill.shadowed_by {
        title_line = title_line.child(quiet_badge(format!("已被覆盖 ({shadow})"), t.warning, t));
    }
    if skill.diagnostic.is_some() {
        title_line = title_line.child(quiet_badge("Frontmatter 警告", t.danger, t));
    }

    let mut left_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line)
        .child(
            text(if skill.description.trim().is_empty() {
                "暂无简介".to_owned()
            } else {
                skill.description.clone()
            })
            .font(t.ty_caption)
            .color(t.text_muted)
            .truncate(),
        );

    if let Some(diag) = &skill.diagnostic {
        left_col = left_col.child(
            row()
                .gap(5.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 12.0).color(t.danger))
                .child(
                    text(diag.clone())
                        .font(t.ty_small)
                        .color(t.danger)
                        .truncate(),
                ),
        );
    }

    let open_id = id.clone();
    let mut controls = row().gap(6.0).center_y().child(quiet_text_btn(
        format!("skill-open-{}", skill.id),
        if skill.editable { "编辑" } else { "查看" },
        t.text_secondary,
        t,
        move |s| s.open_skill_detail(&open_id),
    ));

    if skill.editable {
        let del_id = id.clone();
        controls = controls.child(quiet_text_btn(
            format!("skill-del-{}", skill.id),
            "删除",
            t.danger,
            t,
            move |s| s.delete_skill(&del_id),
        ));
    } else {
        let import_id = id.clone();
        controls = controls.child(pill_secondary_btn(
            format!("skill-import-ext-{}", skill.id),
            "导入托管",
            None,
            false,
            t,
            move |s| s.import_external_skill_to_managed(&import_id),
        ));
    }

    let toggle_id = id.clone();
    let mut group_ids = Vec::with_capacity(1 + duplicates.len());
    group_ids.push(skill.id.clone());
    for dup in duplicates {
        group_ids.push(dup.id.clone());
    }
    let next_enabled = !skill.enabled;
    controls = controls.child(
        Switch::new(skill.enabled)
            .flat()
            .label(format!("启用 Skill {}", skill.name))
            .hide_label()
            .on_toggle(move |s: &mut DesktopState| {
                s.toggle_skill_group(&toggle_id, &group_ids, next_enabled);
            })
            .build(&t.kit)
            .key(format!("skill-toggle-{}", skill.id)),
    );

    row()
        .key(format!("skill-row-{}", skill.id))
        .w_full()
        .min_h(54.0)
        .px(16.0)
        .py(11.0)
        .gap(16.0)
        .center_y()
        .child(left_col)
        .child(controls)
}

fn build_skill_editor_view(
    state: &DesktopState,
    host_projects: &[ProjectUiItem],
    t: &PigcodeTheme,
) -> El {
    let draft = &state.settings.skill_editor;
    let is_new = draft.editing_id.is_none();
    let editable = draft.editable;

    let heading = if is_new {
        "新建 Skill"
    } else if editable {
        "编辑 Skill"
    } else {
        "查看外部 Skill（只读）"
    };

    let mut top_actions = row().gap(8.0).center_y();
    if editable {
        if let Some(ref eid) = draft.editing_id {
            let del_id = eid.clone();
            top_actions = top_actions.child(quiet_text_btn(
                "skill-editor-delete",
                "删除",
                t.danger,
                t,
                move |s| s.delete_skill(&del_id),
            ));
        }
        top_actions = top_actions.child(pill_primary_btn(
            "skill-editor-save",
            "保存 Skill",
            t,
            |s| s.save_skill_editor(),
        ));
    } else if let Some(ref eid) = draft.editing_id {
        let imp_id = eid.clone();
        top_actions = top_actions.child(pill_primary_btn(
            "skill-editor-import-copy",
            "导入为托管副本",
            t,
            move |s| s.import_external_skill_to_managed(&imp_id),
        ));
    }

    let top_bar = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(pill_secondary_btn(
            "skill-editor-back",
            "返回列表",
            Some(&icons::UNDO),
            false,
            t,
            |s| s.close_skill_editor(),
        ))
        .child(
            text(heading)
                .font(t.ty_heading)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(top_actions);

    let mut meta_body = col().w_full();

    if editable {
        let scope_pill = build_inline_choice_pill(
            "skill-editor-scope",
            &[("全局托管", false), ("项目 .agents", true)],
            draft.scope_is_project,
            t,
            |s, is_proj| {
                s.settings.skill_editor.scope_is_project = is_proj;
                if is_proj && s.settings.skill_editor.project_id.is_none() {
                    s.settings.skill_editor.project_id = s.settings.skills_project_id.clone();
                }
            },
        );
        meta_body = meta_body
            .child(settings_flat_row(
                "名称",
                "对话中通过 $名称 快速检索并调用",
                settings_field_input(
                    Some(300.0),
                    10.0,
                    &draft.name_edit,
                    "Skill 名称",
                    "例如 rust-review",
                    t,
                    |s| &mut s.settings.skill_editor.name_edit,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "Slug（目录名）",
                "仅限小写字母、数字、连字符 (-) 与下划线 (_)",
                settings_field_input(
                    Some(300.0),
                    10.0,
                    &draft.slug_edit,
                    "Skill Slug",
                    "留空自动从名称生成",
                    t,
                    |s| {
                        s.settings.skill_editor.slug_touched = true;
                        &mut s.settings.skill_editor.slug_edit
                    },
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "作用域",
                "全局托管存于主机配置目录；项目技能存于 .agents/skills/ 便于团队 Git 共享",
                scope_pill,
                t,
            ));

        if draft.scope_is_project && !host_projects.is_empty() {
            let mut pills = row().gap(6.0).flex_wrap();
            for proj in host_projects {
                let pid = proj.id.clone();
                let active = draft.project_id.as_deref() == Some(proj.id.as_str());
                let mut pill = el()
                    .key(format!("skill-editor-proj-{}", proj.id))
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .h(26.0)
                    .px(10.0)
                    .radius(13.0)
                    .center()
                    .fill(if active {
                        t.selected
                    } else {
                        t.settings_control_bg
                    })
                    .border(0.5, t.control_border)
                    .on_press(move |s: &mut DesktopState| {
                        s.settings.skill_editor.project_id = Some(pid.clone());
                    })
                    .child(text(proj.name.clone()).font(t.ty_small).color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }));
                if !active {
                    pill = pill.hover(t.hover);
                }
                pills = pills.child(instant_interactive(pill));
            }
            meta_body =
                meta_body.child(row().w_full().px(16.0).pb(10.0).justify_end().child(pills));
        }

        meta_body = meta_body
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "简介",
                "展示于列表与 $ 选择器摘要",
                settings_field_input(
                    Some(360.0),
                    10.0,
                    &draft.desc_edit,
                    "Skill 简介",
                    "一句话说明适用场景与工作流",
                    t,
                    |s| &mut s.settings.skill_editor.desc_edit,
                ),
                t,
            ));
    } else {
        let src_label = draft
            .source
            .as_ref()
            .map(skill_source_full_label)
            .unwrap_or_else(|| "外部发现".into());
        meta_body = meta_body.child(settings_flat_row(
            draft.name_edit.text.clone(),
            draft.desc_edit.text.clone(),
            quiet_badge(src_label, t.text_secondary, t),
            t,
        ));
    }

    let meta_group = settings_group_section(
        "元信息",
        draft.path.as_ref().map(|p| {
            text(p.clone())
                .font(t.ty_small)
                .color(t.text_muted)
                .max_w(340.0)
                .truncate()
        }),
        meta_body,
        t,
    );

    let mode_toggle = editable.then(|| {
        build_inline_choice_pill(
            "skill-editor-mode",
            &[("编辑", false), ("预览", true)],
            draft.preview_mode,
            t,
            |s, preview| {
                s.settings.skill_editor.preview_mode = preview;
            },
        )
    });

    let body_content = if !editable || draft.preview_mode {
        let md_style = MarkdownStyle::from_kit(&t.kit);
        let md = Markdown::new(draft.body_edit.text.trim())
            .style(md_style)
            .highlighter(Highlighter::builtin())
            .selectable(true)
            .wrap_anywhere(true)
            .build(&t.kit);
        el().key("skill-markdown-preview")
            .w_full()
            .px(16.0)
            .py(14.0)
            .selection_group(true)
            .child(md)
    } else {
        el().w_full().padding(12.0).child(
            el().key("skill-markdown-editor")
                .w_full()
                .h(280.0)
                .px(12.0)
                .py(10.0)
                .radius(10.0)
                .fill(t.settings_input_bg)
                .border(0.5, t.control_border)
                .child(
                    TextArea::new(&draft.body_edit)
                        .plain()
                        .label("SKILL.md 正文")
                        .placeholder("编写 Markdown 技能指令正文…")
                        .width(None)
                        .rows(12)
                        .line_home_end(true)
                        .on_edit(|s: &mut DesktopState| &mut s.settings.skill_editor.body_edit)
                        .build(&t.kit),
                ),
        )
    };

    let body_group = settings_group_section("SKILL.md 正文", mode_toggle, body_content, t);

    let mut page = col()
        .key("settings-skills-editor-view")
        .w_full()
        .gap(20.0)
        .child(top_bar);

    if let Some(err) = &draft.error {
        page = page.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 14.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    page = page.child(meta_group).child(body_group);

    if !draft.files.is_empty() {
        let mut files_body = col().w_full();
        for (idx, rel) in draft.files.iter().enumerate() {
            if idx > 0 {
                files_body = files_body.child(hairline(t.hairline).w_full());
            }
            let glyph = if rel.ends_with(".sh")
                || rel.ends_with(".py")
                || rel.ends_with(".rs")
                || rel.ends_with(".ts")
            {
                &icons::FILE_CODE
            } else {
                &icons::FILE_TEXT
            };
            files_body = files_body.child(
                row()
                    .w_full()
                    .h(40.0)
                    .px(16.0)
                    .gap(8.0)
                    .center_y()
                    .child(icon(glyph, 14.0).color(t.text_muted))
                    .child(text(rel.clone()).font(t.ty_ui).color(t.text_primary)),
            );
        }
        let files_group = settings_group_section(
            "附属文件（只读）",
            Some(
                text(format!("{} 个文件", draft.files.len()))
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
            files_body,
            t,
        )
        .key("skill-auxiliary-files");
        page = page.child(files_group);
    }

    page
}

fn mount_skill_import_modal(
    state: &DesktopState,
    host_projects: &[ProjectUiItem],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let draft = &state.settings.skill_import;
    let scope_pill = build_inline_choice_pill(
        "skill-import-scope",
        &[("全局托管", false), ("项目 .agents", true)],
        draft.scope_is_project,
        t,
        |s, is_proj| {
            s.settings.skill_import.scope_is_project = is_proj;
            if is_proj && s.settings.skill_import.project_id.is_none() {
                s.settings.skill_import.project_id = s.settings.skills_project_id.clone();
            }
        },
    );

    let path_ctrl = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(240.0),
            10.0,
            &draft.source_path_edit,
            "Skill 目录路径",
            "/path/to/my-skill",
            t,
            |s| &mut s.settings.skill_import.source_path_edit,
        ))
        .child(pill_secondary_btn(
            "skill-import-browse",
            "选择目录",
            Some(&icons::FOLDER_OPEN),
            false,
            t,
            |s| s.pick_skill_import_folder(),
        ));

    let mut form = col()
        .w_full()
        .px(22.0)
        .py(20.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .pb(6.0)
                .child(
                    text("导入 Skill 目录")
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(quiet_text_btn(
                    "skill-import-close",
                    "关闭",
                    t.text_muted,
                    t,
                    |s| s.close_skill_import_modal(),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "源目录路径",
            "需包含 SKILL.md，单包上限 8 MiB / 256 个文件（自动拦截软链逃逸）",
            path_ctrl,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "目标作用域",
            "安全复制到全局托管目录或项目 .agents/skills/ 目录",
            scope_pill,
            t,
        ));

    if draft.scope_is_project && !host_projects.is_empty() {
        let mut pills = row().gap(6.0).flex_wrap();
        for proj in host_projects {
            let pid = proj.id.clone();
            let active = draft.project_id.as_deref() == Some(proj.id.as_str());
            let mut pill = el()
                .key(format!("skill-import-proj-{}", proj.id))
                .role("button")
                .cursor(t.interactive_cursor())
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .center()
                .fill(if active { t.selected } else { t.content_bg })
                .border(0.5, t.control_border)
                .on_press(move |s: &mut DesktopState| {
                    s.settings.skill_import.project_id = Some(pid.clone());
                })
                .child(text(proj.name.clone()).font(t.ty_small).color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }));
            if !active {
                pill = pill.hover(t.hover);
            }
            pills = pills.child(instant_interactive(pill));
        }
        form = form.child(row().w_full().pb(6.0).justify_end().child(pills));
    }

    form = form
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "覆盖同名 Skill",
            "开启后将替换目标作用域下已有的同名目录",
            Switch::new(draft.overwrite)
                .flat()
                .label("覆盖同名 Skill")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.skill_import.overwrite = !s.settings.skill_import.overwrite;
                })
                .build(&t.kit),
            t,
        ));

    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.5).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    form = form.child(hairline(t.hairline).w_full().mt(6.0)).child(
        row()
            .w_full()
            .pt(12.0)
            .gap(8.0)
            .justify_end()
            .child(quiet_text_btn(
                "skill-import-cancel",
                "取消",
                t.text_secondary,
                t,
                |s| s.close_skill_import_modal(),
            ))
            .child(pill_primary_btn(
                "skill-import-submit",
                "导入 Skill",
                t,
                |s| s.submit_skill_import_dir(),
            )),
    );

    mount_settings_modal(
        "settings-skills-import-modal",
        560.0,
        draft.source_path_edit.text.trim().is_empty(),
        |s| s.close_skill_import_modal(),
        form,
        t,
        layer,
    );
}

fn skill_source_full_label(source: &SkillSource) -> String {
    match source {
        SkillSource::ManagedGlobal {} => "全局托管".into(),
        SkillSource::ProjectAgents { .. } => "项目 .agents".into(),
        SkillSource::ProjectClaude { .. } => "项目 .claude".into(),
        SkillSource::ExternalUser { cli, .. } => match cli.to_ascii_lowercase().as_str() {
            "claude" => "Claude".into(),
            "claude-plugin" => "Claude 插件".into(),
            "codex" => "Codex".into(),
            "opencode" => "OpenCode".into(),
            "cursor" => "Cursor".into(),
            other if !other.is_empty() => other.to_owned(),
            _ => "外部".into(),
        },
        SkillSource::UniversalUser { .. } => "通用".into(),
    }
}
