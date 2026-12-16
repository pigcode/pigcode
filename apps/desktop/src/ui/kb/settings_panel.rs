//! Knowledge base settings share the application controls. Switches commit
//! immediately. Text fields commit only after the user changes their value.

use pigcode_protocol::ProjectId;
use pigcode_protocol::kb::KbAgentPolicy;
use rune::{Color, El, Key, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Switch, TextInput};

use crate::host_bridge::KbFolderPickPurpose;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::data_view::{
    build_apply_template_modal_body, build_create_view_modal_body, build_manage_types_modal_body,
};
use crate::ui::kb::state::{KbManageModal, KbSettingsTab};
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_text_btn, settings_field_input, settings_flat_row, settings_group_section,
};
use crate::ui::theme::{HostDotColor, PigcodeTheme};

pub fn build_kb_settings_view(state: &DesktopState, t: &PigcodeTheme, _layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();
    let header_actions = row()
        .gap(8.0)
        .center_y()
        .child(pill_secondary_btn(
            "kb-settings-register-btn",
            "挂载目录",
            None,
            false,
            t,
            |s| s.kb_open_register_modal(),
        ))
        .child(pill_primary_btn(
            "kb-settings-create-btn",
            "新建",
            t,
            |s| s.kb_open_create_modal(),
        ))
        .child(instant_interactive(
            el().key("kb-settings-close-btn")
                .role("button")
                .label("关闭知识库设置")
                .help("返回工作区")
                .cursor(cursor)
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.kb.settings_open = false)
                .child(
                    icon(&icons::CLOSE, 14.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                ),
        ));

    let header = row()
        .key("kb-settings-header")
        .w_full()
        .center_y()
        .gaps(8., 16.)
        .flex_wrap()
        .child(
            text("知识库设置")
                .font(t.ty_page_title)
                .color(t.text_primary)
                .grow(1.0),
        )
        .children(
            state
                .kb
                .active_kb_id
                .as_ref()
                .and_then(|id| state.kb.caches.get(id))
                .filter(|c| c.settings_pending != 0)
                .map(|_| {
                    text("正在保存…")
                        .key("kb-settings-saving")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                }),
        )
        .child(header_actions);

    let sub_tabs = col()
        .key("kb-settings-tabs")
        .w_full()
        .gap(10.0)
        .child(build_inline_choice_pill(
            "kb-settings-tab",
            &[
                (KbSettingsTab::General.label(), KbSettingsTab::General),
                (KbSettingsTab::Agent.label(), KbSettingsTab::Agent),
                (KbSettingsTab::Writing.label(), KbSettingsTab::Writing),
            ],
            state.kb.settings_tab,
            t,
            |s, tab| s.kb.settings_tab = tab,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden());

    let body = match state.kb.settings_tab {
        KbSettingsTab::General => build_general_tab(state, t),
        KbSettingsTab::Agent => build_agent_tab(state, t),
        KbSettingsTab::Writing => build_writing_tab(state, t),
    };

    let status = state
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| state.kb.caches.get(id))
        .and_then(|cache| cache.settings_error.as_ref())
        .map(|error| {
            text(error.clone())
                .key("kb-settings-error")
                .role("alert")
                .label(error.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere()
        });
    let mut content_col = col()
        .key("kb-settings-content-col")
        .w_full()
        .pb(36.0)
        .gap(16.0)
        .child(header)
        .child(sub_tabs)
        .children(status)
        .child(body);

    if !state.appearance.full_width_page {
        content_col = content_col.max_w(720.0);
    }

    col()
        .key("kb-settings-scroll")
        .role("region")
        .label("知识库设置页")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .fill(t.content_bg)
        .px(if state.window_size[0] < 950. {
            18.
        } else {
            32.
        })
        .py(24.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content_col)
}

// ============================================================================
// Tab 1: 常规 (KB List + Name + Description + Trash Retention — ~4 crisp rows)
// ============================================================================

fn build_general_tab(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut tab_col = col()
        .key("kb-settings-pane-general")
        .w_full()
        .gap(22.0)
        .child(build_kb_list_group(state, t));

    if let Some(kb) = state.kb.active_kb() {
        let trash_choice = build_inline_choice_pill(
            "kb-settings-trash-days",
            &[("7 天", 7_u32), ("30 天", 30_u32), ("90 天", 90_u32)],
            state.kb.draft.settings_trash_days,
            t,
            |s, days| {
                s.kb.draft.settings_trash_days = days;
                s.kb_save_registry_settings();
            },
        );

        let active_group = col()
            .key("kb-settings-group-general-active")
            .w_full()
            .child(kb_clean_row(
                "名称",
                None,
                kb_autosave_input(
                    Some(280.0),
                    &state.kb.draft.settings_name,
                    "知识库名称",
                    "输入知识库名称",
                    t,
                    |s| &mut s.kb.draft.settings_name,
                    |s| s.kb_commit_registry_text_if_changed(),
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(kb_clean_row(
                "简介",
                None,
                kb_autosave_input(
                    Some(280.0),
                    &state.kb.draft.settings_desc,
                    "知识库简介",
                    "供 Agent 理解知识库主题",
                    t,
                    |s| &mut s.kb.draft.settings_desc,
                    |s| s.kb_commit_registry_text_if_changed(),
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(kb_clean_row("回收站保留", None, trash_choice, t));

        tab_col = tab_col.child(settings_group_section(
            kb.name.clone(),
            None,
            active_group,
            t,
        ));
    }

    let import_group = col()
        .key("kb-settings-group-import")
        .w_full()
        .child(kb_clean_row(
            "导入笔记",
            Some("复制 Obsidian 或 Markdown 文件夹，保留源目录中的原件。"),
            pill_secondary_btn(
                "kb-settings-import-btn",
                "导入外部目录…",
                Some(&crate::ui::kb::ICON_IMPORT),
                false,
                t,
                |s| s.kb_open_import_modal(),
            ),
            t,
        ));

    tab_col.child(settings_group_section("迁移", None, import_group, t))
}

fn build_kb_list_group(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let header_right = state.kb.active_kb().map(|_| {
        quiet_text_btn(
            "kb-settings-reindex",
            "重建索引",
            t.text_muted,
            t,
            |s| s.kb_reindex_active(true),
        )
    });

    let mut group = col().key("kb-settings-group-registry").w_full();

    if state.kb.kbs.is_empty() {
        return settings_group_section(
            "知识库",
            header_right,
            group.child(kb_clean_row(
                "暂无知识库",
                None,
                pill_primary_btn("kb-settings-empty-create", "新建", t, |s| {
                    s.kb_open_create_modal();
                }),
                t,
            )),
            t,
        );
    }

    for (idx, kb) in state.kb.kbs.iter().enumerate() {
        if idx > 0 {
            group = group.child(hairline(t.hairline).w_full().a11y_hidden());
        }
        let selected = state.kb.active_kb_id.as_ref() == Some(&kb.id);
        let host = state.host_meta(&kb.host_id.0);
        let host_name = host.map_or_else(|| kb.host_id.0.clone(), |h| h.name.clone());
        let host_dot = host.map_or(HostDotColor::Slate, |h| h.dot);
        let kid_sel = kb.id.clone();
        let kid_rm = kb.id.clone();

        let mut left_btn = instant_interactive(
            row()
                .key(format!("kb-settings-select-{}", kb.id.0))
                .role("button")
                .label(format!("选择知识库 {}", kb.name))
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(34.0)
                .pr(8.0)
                .gap(10.0)
                .radius(6.0)
                .center_y()
                .cursor(cursor)
                .on_press(move |s: &mut DesktopState| {
                    s.kb_switch_library(kid_sel.clone());
                })
                .child(
                    el().size(8.0, 8.0)
                        .radius(4.0)
                        .fill(host_dot.color(t.dark))
                        .a11y_hidden(),
                )
                .child(
                    text(kb.name.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(host_name)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                ),
        );
        if !selected {
            left_btn = left_btn.hover(t.hover).press(t.selected);
        }

        let controls = row()
            .gap(8.0)
            .center_y()
            .children(selected.then(|| {
                icon(&icons::CHECK, 14.0)
                    .color(t.text_primary)
                    .a11y_hidden()
            }))
            .child(quiet_text_btn(
                format!("kb-settings-remove-{}", kb.id.0),
                "移除",
                t.danger,
                t,
                move |s| s.kb_open_unregister_modal(kid_rm.clone()),
            ));

        group = group.child(
            row()
                .key(format!("kb-settings-row-{}", kb.id.0))
                .w_full()
                .min_h(54.0)
                .px(16.)
                .py(10.0)
                .gap(12.0)
                .center_y()
                .child(left_btn)
                .child(controls),
        );
    }

    settings_group_section("知识库", header_right, group, t)
}

// ============================================================================
// Tab 2: Agent (Write Policy + Global Enable + Same-Host Projects — ~3 rows)
// ============================================================================

fn build_agent_tab(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(kb) = state.kb.active_kb() else {
        return empty_settings_tab_placeholder("暂无知识库", t);
    };

    let policy_pill = build_inline_choice_pill(
        "kb-settings-agent-policy",
        &[
            ("只读", KbAgentPolicy::ReadOnly),
            ("审批写入", KbAgentPolicy::ApprovalWrite),
            ("自动写入", KbAgentPolicy::AutoWrite),
        ],
        state.kb.draft.settings_policy,
        t,
        |s, pol| {
            s.kb.draft.settings_policy = pol;
            s.kb_save_registry_settings();
        },
    );

    let main_rows = col()
        .key("kb-settings-group-agent")
        .w_full()
        .child(kb_clean_row(
            "写入权限",
            Some("删除与改结构始终需审批"),
            policy_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(kb_clean_row(
            "全局启用",
            Some("同主机所有项目可用"),
            Switch::new(state.kb.draft.settings_global_enabled)
                .flat()
                .label("全局启用")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.kb.draft.settings_global_enabled = !s.kb.draft.settings_global_enabled;
                    s.kb_save_registry_settings();
                })
                .build(&t.kit),
            t,
        ));

    let same_host_projects: Vec<&crate::state::ProjectUiItem> = state
        .projects
        .iter()
        .filter(|p| p.host_id == kb.host_id.0)
        .collect();

    let mut mounts_group = col().key("kb-settings-group-mounts").w_full();

    if same_host_projects.is_empty() {
        mounts_group = mounts_group.child(
            el().w_full().px(16.).py(16.0).child(
                text("暂无同主机项目")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, proj) in same_host_projects.into_iter().enumerate() {
            if idx > 0 {
                mounts_group = mounts_group.child(hairline(t.hairline).w_full().a11y_hidden());
            }
            let mount = kb
                .mounted_projects
                .iter()
                .find(|m| m.project_id.0 == proj.id);
            let is_mounted = mount.is_some();
            let pid_toggle = ProjectId(proj.id.clone());
            let pid_override = ProjectId(proj.id.clone());

            let mut controls = row().gap(8.0).center_y();
            if let Some(m) = mount {
                let eff_policy = m.agent_policy_override.unwrap_or(kb.default_agent_policy);
                controls = controls.child(build_inline_choice_pill(
                    format!("kb-mount-policy-{}", proj.id),
                    &[
                        ("只读", KbAgentPolicy::ReadOnly),
                        ("审批", KbAgentPolicy::ApprovalWrite),
                        ("自动", KbAgentPolicy::AutoWrite),
                    ],
                    eff_policy,
                    t,
                    move |s, pol| {
                        s.kb_mount_project(pid_override.clone(), Some(pol));
                    },
                ));
            }
            controls = controls.child(
                Switch::new(is_mounted)
                    .flat()
                    .label(format!("关联项目 {}", proj.name))
                    .hide_label()
                    .on_toggle(move |s: &mut DesktopState| {
                        if is_mounted {
                            s.kb_unmount_project(pid_toggle.clone());
                        } else {
                            s.kb_mount_project(pid_toggle.clone(), None);
                        }
                    })
                    .build(&t.kit),
            );

            mounts_group = mounts_group.child(kb_clean_row(proj.name.clone(), None, controls, t));
        }
    }

    col()
        .key("kb-settings-pane-agent")
        .w_full()
        .gap(22.0)
        .child(settings_group_section("Agent 访问权限", None, main_rows, t))
        .child(settings_group_section("关联项目", None, mounts_group, t))
}

// ============================================================================
// Tab 3: 写作 (Progressive Disclosure: Daily Notes, Inbox, Assets, Auto-Links)
// ============================================================================

fn build_writing_tab(state: &DesktopState, t: &PigcodeTheme) -> El {
    if state.kb.active_kb().is_none() {
        return empty_settings_tab_placeholder("暂无知识库", t);
    }

    if state.live_mode && state.kb.active_kb().is_none_or(|kb| kb.manifest.is_none()) {
        return empty_settings_tab_placeholder(
            "主机未返回写作设置，请刷新知识库并检查主机版本与配置文件。",
            t,
        );
    }
    let daily_on = state.kb.draft.manifest_daily_enabled;
    let inbox_on = state.kb.draft.manifest_inbox_enabled;

    let mut list = col()
        .key("kb-settings-daily-group")
        .w_full()
        .child(kb_clean_row(
            "每日日记",
            None,
            Switch::new(daily_on)
                .flat()
                .label("每日日记")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.kb.draft.manifest_daily_enabled = !s.kb.draft.manifest_daily_enabled;
                    s.kb_save_manifest_settings();
                })
                .build(&t.kit),
            t,
        ));

    if daily_on {
        list = list.child(
            col()
                .key("kb-settings-daily-fields")
                .w_full()
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(kb_clean_row(
                    "日记目录",
                    None,
                    kb_autosave_input(
                        Some(260.),
                        &state.kb.draft.manifest_daily_dir,
                        "日记目录",
                        "daily",
                        t,
                        |s| &mut s.kb.draft.manifest_daily_dir,
                        |s| s.kb_commit_manifest_text_if_changed(),
                    ),
                    t,
                ))
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(kb_clean_row(
                    "命名格式",
                    Some("使用年、月和日生成文件名"),
                    kb_autosave_input(
                        Some(300.),
                        &state.kb.draft.manifest_daily_pattern,
                        "日记命名格式",
                        "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md",
                        t,
                        |s| &mut s.kb.draft.manifest_daily_pattern,
                        |s| s.kb_commit_manifest_text_if_changed(),
                    ),
                    t,
                ))
                .child(hairline(t.hairline).w_full().a11y_hidden())
                .child(kb_clean_row(
                    "日记模板",
                    Some("填写模板名，留空创建空白日记"),
                    kb_autosave_input(
                        Some(260.),
                        &state.kb.draft.manifest_daily_template,
                        "日记模板",
                        "例如 daily",
                        t,
                        |s| &mut s.kb.draft.manifest_daily_template,
                        |s| s.kb_commit_manifest_text_if_changed(),
                    ),
                    t,
                )),
        );
    }

    let daily = list;
    let mut list = col()
        .w_full()
        .key("kb-settings-inbox-group")
        .child(kb_clean_row(
            "使用收件箱",
            Some("快速记录默认保存在这里。关闭后将保存到知识库根目录。"),
            Switch::new(inbox_on)
                .flat()
                .label("收件箱")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.kb.draft.manifest_inbox_enabled = !s.kb.draft.manifest_inbox_enabled;
                    s.kb_save_manifest_settings();
                })
                .build(&t.kit),
            t,
        ));

    if inbox_on {
        list = list
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(
                kb_clean_row(
                    "收件箱目录",
                    None,
                    kb_autosave_input(
                        Some(260.),
                        &state.kb.draft.manifest_inbox_dir,
                        "收件箱目录",
                        "inbox",
                        t,
                        |s| &mut s.kb.draft.manifest_inbox_dir,
                        |s| s.kb_commit_manifest_text_if_changed(),
                    ),
                    t,
                )
                .key("kb-settings-inbox-fields"),
            );
    }

    let local = &state.kb.local;
    let mut draft_switch = Switch::new(local.autosave())
        .flat()
        .label("在本机自动保存草稿")
        .hide_label()
        .on_toggle(|s: &mut DesktopState| {
            let book = &mut s.kb.local;
            if book.autosave() && !book.drafts().is_empty() {
                book.confirm_off = true;
            } else {
                book.set_autosave(!book.autosave());
            }
        })
        .build(&t.kit)
        .key("kb-settings-draft-autosave");
    if !local.can_write() {
        draft_switch = draft_switch.inert().opacity(0.6);
    }
    let caption = if local.autosave() {
        "加密保存在这台设备上，意外退出后可继续编辑。适用于所有知识库。"
    } else {
        "草稿仅保留在当前会话中，意外退出将丢失内容。"
    };
    let mut inbox = list
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(kb_clean_row(
            "在本机自动保存草稿",
            Some(caption),
            draft_switch,
            t,
        ));
    if local.confirm_off && !local.drafts().is_empty() {
        let explanation = format!(
            "将移除本机已保存的 {} 份草稿。当前会话仍可继续编辑。",
            local.drafts().len()
        );
        inbox = inbox
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(kb_clean_row(
                "关闭自动保存？",
                Some(&explanation),
                row()
                    .center_y()
                    .gap(6.)
                    .child(quiet_text_btn(
                        "kb-settings-draft-cancel-off",
                        "取消",
                        t.text_secondary,
                        t,
                        |s| s.kb.local.confirm_off = false,
                    ))
                    .child(quiet_text_btn(
                        "kb-settings-draft-confirm-off",
                        "确认关闭",
                        t.danger,
                        t,
                        |s| s.kb.local.set_autosave(false),
                    )),
                t,
            ));
    }
    if let Some(error) = local.error {
        inbox = inbox
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(kb_clean_row(
                "本机存储异常",
                Some(error),
                if local.can_write() {
                    quiet_text_btn(
                        "kb-settings-draft-retry",
                        "重试",
                        t.text_secondary,
                        t,
                        |s| s.kb.local.retry(),
                    )
                } else {
                    el()
                },
                t,
            ));
    }
    let list = col()
        .w_full()
        .key("kb-settings-files-group")
        .child(kb_clean_row(
            "资源目录",
            None,
            kb_autosave_input(
                Some(260.0),
                &state.kb.draft.manifest_asset_dir,
                "资源目录",
                "assets",
                t,
                |s| &mut s.kb.draft.manifest_asset_dir,
                |s| s.kb_commit_manifest_text_if_changed(),
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(kb_clean_row(
            "重命名时更新双链",
            None,
            Switch::new(state.kb.draft.manifest_auto_update_links)
                .flat()
                .label("重命名时更新双链")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.kb.draft.manifest_auto_update_links = !s.kb.draft.manifest_auto_update_links;
                    s.kb_save_manifest_settings();
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(kb_clean_row(
            "笔记类型",
            Some("管理结构化 YAML 字段与默认目录"),
            pill_secondary_btn(
                "kb-settings-manage-types-btn",
                "管理",
                None,
                false,
                t,
                |s| s.kb_open_manage_types_modal(),
            ),
            t,
        ));

    col()
        .key("kb-settings-pane-writing")
        .w_full()
        .gap(22.)
        .child(settings_group_section("日记", None, daily, t))
        .child(settings_group_section("快速记录", None, inbox, t))
        .child(settings_group_section("文件与链接", None, list, t))
}

// ============================================================================
// One-line variant of the shared settings row
// ============================================================================

fn kb_clean_row(title: impl Into<String>, desc: Option<&str>, control: El, t: &PigcodeTheme) -> El {
    if let Some(caption) = desc {
        return settings_flat_row(title, caption, control, t);
    }
    let left = col().grow(1.0).shrink().min_w(124.).gap(2.0).child(
        text(title.into())
            .font(t.ty_ui_medium)
            .color(t.text_primary),
    );
    row()
        .px(16.)
        .w_full()
        .min_h(54.)
        .py(11.)
        .gaps(8., 16.)
        .flex_wrap()
        .justify_end()
        .center_y()
        .child(left)
        .child(control)
}

fn kb_autosave_input(
    width: Option<f32>,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
    on_commit: fn(&mut DesktopState),
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_ui)
        .height(26.0)
        .width(None)
        .on_edit(on_edit)
        .on_submit(move |s: &mut DesktopState, _tx: &mut Tx| {
            on_commit(s);
        })
        .on_blur(move |s: &mut DesktopState, _tx: &mut Tx| {
            on_commit(s);
        })
        .build(&t.kit);

    let mut wrap = el()
        .h(32.0)
        .px(10.0)
        .radius(10.0)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(input);
    if let Some(w) = width {
        wrap = wrap.w(w).shrink().min_w(136.);
    } else {
        wrap = wrap.grow(1.0).shrink().min_w(0.0);
    }
    wrap
}

fn empty_settings_tab_placeholder(msg: &'static str, t: &PigcodeTheme) -> El {
    el().w_full()
        .py(20.0)
        .child(text(msg).font(t.ty_caption).color(t.text_muted))
}

// ============================================================================
// Floating Management Modals (Create KB / Register Folder / Unregister Confirm / New Note / New Folder)
// ============================================================================

pub fn mount_kb_manage_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(modal) = state.kb.manage_modal.clone() else {
        return;
    };

    let backdrop = el()
        .key("kb-manage-modal-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(if t.dark {
            Color::BLACK.alpha(0.48)
        } else {
            Color::BLACK.alpha(0.22)
        })
        .on_press(|s: &mut DesktopState| {
            if !s.kb.modal_busy() {
                s.kb.manage_modal = None;
            }
        })
        .a11y_hidden();

    let card_w = match &modal {
        KbManageModal::ManageTypes => 560.0,
        KbManageModal::ImportExternal => 520.0,
        _ => 500.0,
    };
    let card_body = match modal {
        KbManageModal::CreateKb => build_create_kb_modal_body(state, t),
        KbManageModal::RegisterFolder => build_register_kb_modal_body(state, t),
        KbManageModal::ImportExternal => {
            crate::ui::kb::import_modal::build_import_kb_modal_body(state, t)
        }
        KbManageModal::UnregisterConfirm { kb_name, .. } => {
            build_unregister_modal_body(state, &kb_name, t)
        }
        KbManageModal::NewFolder { parent_prefix } => {
            build_new_folder_modal_body(state, &parent_prefix, t)
        }
        KbManageModal::CreateView => build_create_view_modal_body(state, t),
        KbManageModal::ManageTypes => build_manage_types_modal_body(state, t),
        KbManageModal::ApplyTemplate => build_apply_template_modal_body(state, t),
        KbManageModal::RestoreHistory(request) => super::inspector::restore_prompt(*request, t),
        KbManageModal::ResolveConflict(request) => {
            super::conflict::dialog(*request, state.window_size[1], t)
        }
    };

    let card = col()
        .key("kb-manage-modal-card")
        .role("dialog")
        .label("知识库操作对话框")
        // Block input to the underlying note even when a non-text control
        // (for example a template chip) is selected in the dialog.
        .modal_tx(true, |s: &mut DesktopState, tx| {
            if s.kb.modal_busy() {
                return;
            }
            s.kb.manage_modal = None;
            tx.instant();
        })
        .w(card_w)
        .max_w(card_w)
        .shrink()
        .padding(22.0)
        .gap(16.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .fill(t.elevated_bg.alpha(1.0))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(card_body);

    let wrapper = col()
        .key("kb-manage-modal-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .child(card);

    layer.push(backdrop);
    layer.push(wrapper);
}

fn build_create_kb_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let policy_pill = build_inline_choice_pill(
        "kb-create-policy",
        &[
            ("只读", KbAgentPolicy::ReadOnly),
            ("审批写入", KbAgentPolicy::ApprovalWrite),
            ("自动写入", KbAgentPolicy::AutoWrite),
        ],
        state.kb.draft.create_policy,
        t,
        |s, pol| s.kb.draft.create_policy = pol,
    );

    col()
        .w_full()
        .gap(12.0)
        .child(
            text("新建知识库")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            text("在主机上创建全新的结构化 Markdown 目录并初始化 .pigcode-kb/manifest.json。")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(modal_field_row(
            "名称",
            settings_field_input(
                None,
                10.0,
                &state.kb.draft.create_name,
                "新建知识库名称",
                "例如：工程架构知识库",
                t,
                |s| &mut s.kb.draft.create_name,
            ),
            t,
        ))
        .child(modal_field_row(
            "目录路径（可选）",
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0).child(settings_field_input(
                    None,
                    10.0,
                    &state.kb.draft.create_path,
                    "知识库目录路径",
                    "留空则自动创建在主机默认知识库根目录",
                    t,
                    |s| &mut s.kb.draft.create_path,
                )))
                .child(pill_secondary_btn(
                    "kb-create-pick-dir",
                    "选择目录",
                    Some(&icons::FOLDER),
                    false,
                    t,
                    |s| s.kb_pick_folder(KbFolderPickPurpose::CreateLocation),
                )),
            t,
        ))
        .child(modal_field_row(
            "简介（可选）",
            settings_field_input(
                None,
                10.0,
                &state.kb.draft.create_desc,
                "知识库简介",
                "简要说明该知识库的用途",
                t,
                |s| &mut s.kb.draft.create_desc,
            ),
            t,
        ))
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("默认 Agent 权限")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(policy_pill),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("同主机全局启用")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0),
                )
                .child(
                    Switch::new(state.kb.draft.create_global_enabled)
                        .flat()
                        .label("创建后全局启用")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.kb.draft.create_global_enabled = !s.kb.draft.create_global_enabled;
                        })
                        .build(&t.kit),
                ),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .justify_end()
                .child(pill_secondary_btn(
                    "kb-create-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.kb.manage_modal = None,
                ))
                .child(pill_primary_btn(
                    "kb-create-submit",
                    "创建知识库",
                    t,
                    |s| {
                        s.kb_submit_create();
                    },
                )),
        )
}

fn build_register_kb_modal_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .gap(12.0)
        .child(
            text("挂载已有本地目录")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .radius(8.0)
                .fill(t.field_bg)
                .child(
                    icon(&icons::SHIELD_CHECK, 15.0)
                        .color(t.text_primary)
                        .a11y_hidden(),
                )
                .child(
                    text("直接使用原文件夹。浏览和检索不会改写笔记，编辑后会保存到原文件。想保留单独副本可选择「导入外部知识库」。")
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .child(modal_field_row(
            "本地目录路径",
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0).child(settings_field_input(
                    None,
                    10.0,
                    &state.kb.draft.create_path,
                    "要挂载的本地目录路径",
                    "/path/to/your/docs",
                    t,
                    |s| &mut s.kb.draft.create_path,
                )))
                .child(pill_secondary_btn(
                    "kb-register-pick-dir",
                    "浏览…",
                    Some(&icons::FOLDER),
                    false,
                    t,
                    |s| s.kb_pick_folder(KbFolderPickPurpose::RegisterExisting),
                )),
            t,
        ))
        .child(modal_field_row(
            "显示名称（可选）",
            settings_field_input(
                None,
                10.0,
                &state.kb.draft.create_name,
                "挂载后的知识库显示名",
                "留空则默认使用文件夹名称",
                t,
                |s| &mut s.kb.draft.create_name,
            ),
            t,
        ))
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .justify_end()
                .child(pill_secondary_btn(
                    "kb-register-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.kb.manage_modal = None,
                ))
                .child(pill_primary_btn("kb-register-submit", "挂载目录", t, |s| {
                    s.kb_submit_register();
                })),
        )
}

fn build_unregister_modal_body(state: &DesktopState, kb_name: &str, t: &PigcodeTheme) -> El {
    let delete_files = state.kb.draft.unregister_delete_files;
    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(
            text(format!("移除知识库「{kb_name}」"))
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            text("默认保留本地笔记和附件。移除将清除这台主机上的版本历史、回收站、书签、复核记录、问题案例和写入回执。重新挂载无法找回这些记录。换机前请先同步手机草稿，复制含隐藏目录 .pigcode-kb 的完整文件夹，并在新主机核对。")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("同时永久删除本地磁盘文件")
                                .font(t.ty_ui_medium)
                                .color(if delete_files {
                                    t.danger
                                } else {
                                    t.text_primary
                                }),
                        )
                        .child(
                            text("不可撤销的高危操作：将删除该知识库目录下的全部笔记与资源文件")
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap(),
                        ),
                )
                .child(
                    Switch::new(delete_files)
                        .flat()
                        .label("同时永久删除本地磁盘文件")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.kb.draft.unregister_delete_files = !s.kb.draft.unregister_delete_files;
                        })
                        .build(&t.kit),
                ),
        );

    if delete_files {
        body = body.child(modal_field_row(
            &format!("请输入知识库名称「{kb_name}」以确认永久删除磁盘文件"),
            settings_field_input(
                None,
                10.0,
                &state.kb.draft.unregister_confirm_name,
                "输入知识库名称确认删除",
                kb_name,
                t,
                |s| &mut s.kb.draft.unregister_confirm_name,
            ),
            t,
        ));
    }

    body.child(
        row()
            .w_full()
            .pt(6.0)
            .gap(8.0)
            .justify_end()
            .child(pill_secondary_btn(
                "kb-unreg-cancel",
                "取消",
                None,
                false,
                t,
                |s| s.kb.manage_modal = None,
            ))
            .child(instant_interactive(
                el().key("kb-unreg-confirm")
                    .role("button")
                    .label(if delete_files {
                        "确认移除并删除磁盘文件"
                    } else {
                        "仅取消注册"
                    })
                    .cursor(t.interactive_cursor())
                    .h(32.0)
                    .px(14.0)
                    .radius(16.0)
                    .center()
                    .fill(if delete_files { t.danger } else { t.primary_bg })
                    .on_press(|s: &mut DesktopState| s.kb_submit_unregister())
                    .child(
                        text(if delete_files {
                            "永久删除磁盘文件"
                        } else {
                            "仅取消注册"
                        })
                        .font(t.ty_caption)
                        .color(if delete_files {
                            Color::WHITE
                        } else {
                            t.primary_fg
                        }),
                    ),
            )),
    )
}

fn build_new_folder_modal_body(state: &DesktopState, parent_prefix: &str, t: &PigcodeTheme) -> El {
    let subtitle = if parent_prefix.is_empty() {
        "创建目录时会同时新建一篇空白笔记，你可以立即为它命名。".to_owned()
    } else {
        format!("将在「{parent_prefix}/」下创建子目录，并在新目录中写第一篇笔记。")
    };
    let input = rune::text_input(&state.kb.draft.new_folder_name, t.ty_ui)
        .key("kb-new-folder-name-input")
        .label("新文件夹路径")
        .placeholder("例如：adr 或 notes/2026", t.text_muted)
        .single_line()
        .w_full()
        .color(t.text_primary)
        .caret(t.text_primary, t.selection_bg)
        .on_edit(|s: &mut DesktopState| &mut s.kb.draft.new_folder_name)
        .on_input_key(|s: &mut DesktopState, ev, _tx: &mut Tx| match ev.key {
            Key::Enter if s.kb.draft.new_folder_name.preedit().is_none() => {
                s.kb_submit_new_folder_modal();
                true
            }
            Key::Escape => {
                s.kb.manage_modal = None;
                true
            }
            _ => false,
        });

    col()
        .w_full()
        .gap(12.0)
        .child(
            text("新建目录和笔记")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(text(subtitle).font(t.ty_caption).color(t.text_muted))
        .child(
            el().w_full()
                .h(34.0)
                .px(10.0)
                .radius(10.0)
                .border(0.5, t.control_border)
                .center_y()
                .child(input),
        )
        .child(
            row()
                .w_full()
                .pt(4.0)
                .gap(8.0)
                .justify_end()
                .child(pill_secondary_btn(
                    "kb-new-folder-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.kb.manage_modal = None,
                ))
                .child(pill_primary_btn(
                    "kb-new-folder-submit",
                    "创建并写笔记",
                    t,
                    |s| s.kb_submit_new_folder_modal(),
                )),
        )
}

fn modal_field_row(label: &str, control: El, t: &PigcodeTheme) -> El {
    col()
        .w_full()
        .gap(5.0)
        .child(
            text(label.to_owned())
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .child(control)
}
