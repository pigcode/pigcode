//! Collapsible right Bot Settings Drawer (`ui/bots/drawer.rs`):
//! Styled after macOS System Settings & OpenBot grouped bordered cards (matching `ui/settings.rs`):
//! - Quiet section headers above `12px`-rounded cards with crisp `1px` top border rims and hairline
//!   row dividers, rendered directly on `t.pane_bg` (transparent in `透明窗口` glass mode).
//! - Unified controls: `Switch::flat()`, quiet inline choice pills with zero font-weight jump &
//!   zero secondary hover on selected items, semantic surface tokens (`settings_input_bg`,
//!   `settings_control_bg`, `settings_badge_bg`), instant motion, and `← 返回` sub-pages.

use pigcode_client::is_item_snoozed_at;
use pigcode_protocol::{
    BotBackupModel, BotCodeWorktreeMode, BotConnectorConnectionState, BotConnectorDirection,
    BotConnectorEventStatus, BotConnectorKind, BotConnectorTransport, BotDetail,
    BotExternalActionPolicy, BotItemStatus, BotLearningKind, BotLearningStatus, BotMemoryMode,
    BotPermissionLevel, BotRoutineRunStatus, BotRoutineSessionMode, BotSummary,
    BotUnattendedPolicy, ProjectId,
};
use rune::{Color, El, Icon, Key, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextArea, TextInput, popover, scrim};

use crate::state::{
    BOT_AVATAR_COLORS, BOT_AVATAR_EMOJIS, BOT_CHAT_COLORS, BOT_DRAWER_W, BotDrawerPage,
    BotItemFilter, BotRoutineSchedulePreset, DesktopState, RunningSendMode,
};
use crate::ui::bots::{
    bot_col_field_input, bot_col_secret_input, build_bot_avatar, format_short_bot_time,
};
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_text_btn, settings_field_input, settings_group_section,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

pub fn build_bot_settings_drawer(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let Some(bot) = state.selected_bot_summary().cloned() else {
        return el().w(0.0).h_full();
    };
    let detail = state.selected_bot_detail().cloned();

    let header = build_drawer_header(state.bots.drawer_page, t);
    let content = match state.bots.drawer_page {
        BotDrawerPage::Root => build_drawer_root(&bot, detail.as_ref(), state, t, layer),
        BotDrawerPage::BackupModels => {
            build_subpage_backup_models(&bot, detail.as_ref(), state, t, layer)
        }
        BotDrawerPage::Soul => build_subpage_soul(state, t),
        BotDrawerPage::Memory => build_subpage_memory(&bot, detail.as_ref(), state, t),
        BotDrawerPage::Skills => build_subpage_skills(&bot, state, t),
        BotDrawerPage::Connectors => build_subpage_connectors(&bot, state, t),
        BotDrawerPage::Routines => build_subpage_routines(&bot, state, t),
        BotDrawerPage::Items => build_subpage_items(&bot, state, t),
        BotDrawerPage::Permissions => build_subpage_permissions(&bot, detail.as_ref(), state, t),
        BotDrawerPage::Policies => build_subpage_policies(detail.as_ref(), t),
        BotDrawerPage::Advanced => build_subpage_advanced(&bot, state, t),
    };

    col()
        .key("bot-settings-drawer")
        .w(BOT_DRAWER_W)
        .min_w(BOT_DRAWER_W)
        .h_full()
        .fill(t.pane_bg)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .key("bot-drawer-scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .px(14.0)
                .py(16.0)
                .gap(16.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content),
        )
}

fn drawer_page_title(page: BotDrawerPage) -> &'static str {
    match page {
        BotDrawerPage::Root => "Bot 设置",
        BotDrawerPage::BackupModels => "备用模型",
        BotDrawerPage::Soul => "指令 (SOUL.md)",
        BotDrawerPage::Memory => "记忆 (MEMORY.md)",
        BotDrawerPage::Skills => "技能 (Skills)",
        BotDrawerPage::Connectors => "连接器与 Webhook",
        BotDrawerPage::Routines => "例程",
        BotDrawerPage::Items => "工作项",
        BotDrawerPage::Permissions => "项目与排除目录",
        BotDrawerPage::Policies => "高危与无人值守策略",
        BotDrawerPage::Advanced => "高级设置",
    }
}

fn build_drawer_header(page: BotDrawerPage, t: &PigcodeTheme) -> El {
    let close_btn = instant_interactive(
        el().key("bot-drawer-close-btn")
            .role("button")
            .label("关闭 Bot 设置")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| s.toggle_bot_drawer())
            .child(icon(&icons::CLOSE, 14.0).color(t.text_muted)),
    );

    if page == BotDrawerPage::Root {
        row()
            .key("bot-drawer-header")
            .w_full()
            .h(44.0)
            .px(16.0)
            .gap(8.0)
            .center_y()
            .child(
                text(drawer_page_title(page))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(close_btn)
    } else {
        let back_btn = instant_interactive(
            row()
                .key("bot-drawer-back-btn")
                .role("button")
                .label("返回 Bot 设置")
                .cursor(t.interactive_cursor())
                .h(28.0)
                .px(6.0)
                .gap(3.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.bots.drawer_page = BotDrawerPage::Root;
                    s.bots.clear_confirmations();
                    s.close_all_bot_popovers();
                })
                .child(icon(&icons::CHEVRON_LEFT, 13.5).color(t.text_secondary))
                .child(text("返回").font(t.ty_caption).color(t.text_secondary)),
        );

        row()
            .key("bot-drawer-header")
            .w_full()
            .h(44.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .child(back_btn)
            .child(el().w(1.0).h(14.0).fill(t.hairline).a11y_hidden())
            .child(
                text(drawer_page_title(page))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(close_btn)
    }
}

/// Shared macOS Settings drill-down navigation row inside a grouped bordered card.
fn drawer_drill_row(
    key: &'static str,
    glyph: &'static Icon,
    label: &'static str,
    value: String,
    page: BotDrawerPage,
    t: &PigcodeTheme,
) -> El {
    instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(label)
            .cursor(t.interactive_cursor())
            .w_full()
            .min_h(48.0)
            .px(14.0)
            .py(10.0)
            .gap(10.0)
            .center_y()
            .hover(t.hover)
            .press(t.selected)
            .on_press(move |s: &mut DesktopState| s.open_bot_drawer_page(page))
            .child(icon(glyph, 14.5).color(t.text_secondary))
            .child(
                text(label)
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0)
                    .truncate(),
            )
            .child(
                text(value)
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .truncate()
                    .max_w(104.0),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 13.0).color(t.text_muted)),
    )
}

fn memory_mode_label(mode: BotMemoryMode) -> &'static str {
    match mode {
        BotMemoryMode::Auto => "自动",
        BotMemoryMode::Review => "审核",
        BotMemoryMode::Off => "关闭",
    }
}

fn build_drawer_root(
    bot: &BotSummary,
    detail: Option<&BotDetail>,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    // 1. OpenBot-style clean centered avatar with floating bottom-right `✎` pencil badge
    //    (color dots + emoji picker tucked cleanly inside an anchored popover).
    let avatar_open = state.bots.avatar_popover_open;
    let avatar_preview = build_bot_avatar(bot, 64.0, 16.0, None, t);
    let pencil_badge = el()
        .pin(None, None, Some(-3.0), Some(-3.0))
        .size(24.0, 24.0)
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .center()
        .child(icon(&icons::PENCIL, 11.5).color(t.text_primary));

    let avatar_trigger = instant_interactive(
        el().key("bot-drawer-avatar-edit-btn")
            .role("button")
            .label("编辑 Bot 头像与配色")
            .help("点击修改头像颜色与图标")
            .cursor(t.interactive_cursor())
            .size(64.0, 64.0)
            .on_press(|s: &mut DesktopState| {
                let next = !s.bots.avatar_popover_open;
                s.close_all_bot_popovers();
                s.bots.avatar_popover_open = next;
            })
            .child(avatar_preview)
            .child(pencil_badge),
    );

    if avatar_open {
        mount_avatar_editor_popover(bot, t, layer);
    }

    let avatar_block = col()
        .key("bot-drawer-avatar-block")
        .w_full()
        .py(6.0)
        .items_center()
        .child(avatar_trigger);

    // 2. Identity fields (名称 / 称号 / 描述) inside a macOS grouped bordered card.
    let identity_status = (state.bots.identity_saving || state.bots.identity_dirty).then(|| {
        text(if state.bots.identity_saving {
            "保存中…"
        } else {
            "自动保存"
        })
        .font(t.ty_small)
        .color(t.text_muted)
    });
    let mut identity_body = col().w_full().child(
        col()
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(10.0)
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("名称").font(t.ty_caption).color(t.text_muted))
                    .child(
                        el().w_full()
                            .h(32.0)
                            .px(10.0)
                            .radius(10.0)
                            .center_y()
                            .fill(t.settings_input_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.bots.name_edit)
                                    .plain()
                                    .label("Bot 名称")
                                    .placeholder("Bot 名称")
                                    .text_style(t.ty_caption)
                                    .height(26.0)
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| &mut s.bots.name_edit)
                                    .on_change(|s: &mut DesktopState, _tx| {
                                        s.mark_bot_identity_dirty();
                                    })
                                    .on_key(|s: &mut DesktopState, ev, _tx| {
                                        if ev.key == Key::Enter
                                            && s.bots.name_edit.preedit().is_none()
                                        {
                                            s.save_bot_identity();
                                            return true;
                                        }
                                        false
                                    })
                                    .build(&t.kit),
                            ),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("称号").font(t.ty_caption).color(t.text_muted))
                    .child(
                        el().w_full()
                            .h(32.0)
                            .px(10.0)
                            .radius(10.0)
                            .center_y()
                            .fill(t.settings_input_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextInput::new(&state.bots.title_edit)
                                    .plain()
                                    .label("Bot 称号")
                                    .placeholder("描述你的助手做什么")
                                    .text_style(t.ty_caption)
                                    .height(26.0)
                                    .width(None)
                                    .on_edit(|s: &mut DesktopState| &mut s.bots.title_edit)
                                    .on_change(|s: &mut DesktopState, _tx| {
                                        s.mark_bot_identity_dirty();
                                    })
                                    .on_key(|s: &mut DesktopState, ev, _tx| {
                                        if ev.key == Key::Enter
                                            && s.bots.title_edit.preedit().is_none()
                                        {
                                            s.save_bot_identity();
                                            return true;
                                        }
                                        false
                                    })
                                    .build(&t.kit),
                            ),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("描述").font(t.ty_caption).color(t.text_muted))
                    .child(
                        el().w_full()
                            .px(10.0)
                            .py(6.0)
                            .radius(10.0)
                            .fill(t.settings_input_bg)
                            .border(0.5, t.control_border)
                            .child(
                                TextArea::new(&state.bots.desc_edit)
                                    .plain()
                                    .label("Bot 描述")
                                    .placeholder("说明职责边界与日常任务…")
                                    .width(None)
                                    .auto_grow(2, 4)
                                    .on_edit(|s: &mut DesktopState| &mut s.bots.desc_edit)
                                    .on_change(|s: &mut DesktopState, _tx| {
                                        s.mark_bot_identity_dirty();
                                    })
                                    .build(&t.kit),
                            ),
                    ),
            ),
    );

    if state.bots.identity_dirty {
        identity_body = identity_body.child(hairline(t.hairline).w_full()).child(
            row()
                .w_full()
                .px(14.0)
                .py(10.0)
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(quiet_text_btn(
                    "bot-identity-reset-btn",
                    "还原",
                    t.text_muted,
                    t,
                    |s| s.sync_bot_identity_edits_from_store(true),
                ))
                .child(pill_primary_btn(
                    "bot-identity-save-btn",
                    "立即保存",
                    t,
                    |s| s.save_bot_identity(),
                )),
        );
    }
    let identity_col = settings_group_section("基本资料", identity_status, identity_body, t)
        .key("bot-drawer-identity");

    // 3. Group `核心`: primary model selector, backup models drill-down, chat color, pause flat switch.
    let model_display = bot
        .default_model_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(bot.default_agent_id.as_str())
        .to_owned();
    let model_menu_open = state.bots.model_menu_open;
    let mut model_trigger = row()
        .key("bot-drawer-model-trigger")
        .role("button")
        .label("选择主模型")
        .cursor(t.interactive_cursor())
        .h(32.0)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(16.0)
        .fill(if model_menu_open {
            t.selected
        } else {
            t.settings_control_bg
        })
        .border(0.5, t.control_border)
        .on_press(|s: &mut DesktopState| {
            let next = !s.bots.model_menu_open;
            s.close_all_bot_popovers();
            s.bots.model_menu_open = next;
        })
        .child(
            text(model_display)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .max_w(130.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text_muted));
    if !model_menu_open {
        model_trigger = model_trigger.hover(t.hover).press(t.selected);
    }
    if model_menu_open {
        mount_primary_model_popover(bot, state, t, layer);
    }

    let chat_color_open = state.bots.chat_color_popover_open;
    let (chat_color_name, chat_color_swatch) = match bot.avatar.chat_color_hex.as_deref() {
        Some(hex) => {
            let name = BOT_CHAT_COLORS
                .iter()
                .find(|(_, h)| h.eq_ignore_ascii_case(hex))
                .map_or(hex, |(n, _)| *n);
            let swatch = parse_hex_rgb(hex).map(|(r, g, b)| hex_rgb(r, g, b));
            (name, swatch)
        }
        None => ("无", None),
    };
    let mut chat_color_row = row()
        .key("bot-drawer-chat-color-trigger")
        .role("button")
        .label("聊天颜色")
        .cursor(t.interactive_cursor())
        .w_full()
        .min_h(48.0)
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .fill(if chat_color_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            let next = !s.bots.chat_color_popover_open;
            s.close_all_bot_popovers();
            s.bots.chat_color_popover_open = next;
        })
        .child(icon(&icons::PALETTE, 14.5).color(t.text_secondary))
        .child(
            text("聊天颜色")
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(text(chat_color_name).font(t.ty_caption).color(t.text_muted))
        .child(match chat_color_swatch {
            Some(c) => el().size(13.0, 13.0).radius(6.5).fill(c),
            None => el()
                .size(13.0, 13.0)
                .radius(6.5)
                .border(1.0, t.text_muted.alpha(0.55)),
        })
        .child(icon(&icons::CHEVRON_RIGHT, 13.0).color(t.text_muted));
    if !chat_color_open {
        chat_color_row = chat_color_row.hover(t.hover).press(t.selected);
    }
    if chat_color_open {
        mount_chat_color_popover(bot, t, layer);
    }

    let backup_count = detail.map_or(0, |d| d.backup_models.len());
    let core_body = col()
        .w_full()
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(14.0)
                .py(10.0)
                .gap(10.0)
                .center_y()
                .child(icon(&icons::CPU, 14.5).color(t.text_secondary))
                .child(
                    text("模型")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(instant_interactive(model_trigger)),
        )
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-backup-models",
            &icons::REPEAT,
            "备用模型",
            format!("{backup_count} 个"),
            BotDrawerPage::BackupModels,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(instant_interactive(chat_color_row))
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(text("暂停 Bot").font(t.ty_ui_medium).color(t.text_primary))
                        .child(
                            text("暂停例程与后台自主任务")
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                )
                .child(
                    Switch::new(bot.paused)
                        .flat()
                        .label("暂停 Bot")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| s.toggle_bot_paused())
                        .build(&t.kit),
                ),
        );
    let core_group =
        settings_group_section("核心", None, core_body, t).key("bot-drawer-group-core");

    // 4. Group `已知与自动化`: SOUL.md, MEMORY.md, Skills, Routines, Items.
    let pending_learnings: Vec<_> = state
        .store
        .bots()
        .learnings_for_bot(&bot.host_id, &bot.id)
        .iter()
        .filter(|p| p.status == BotLearningStatus::Pending)
        .collect();
    let pending_mem_count = pending_learnings
        .iter()
        .filter(|p| {
            matches!(
                p.kind,
                BotLearningKind::MemoryAdd
                    | BotLearningKind::MemoryReplace
                    | BotLearningKind::MemoryRemove
            )
        })
        .count();
    let pending_skill_count = pending_learnings
        .iter()
        .filter(|p| {
            matches!(
                p.kind,
                BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate
            )
        })
        .count();
    let bot_home_skills_count = state
        .store
        .bots()
        .skills_for_bot(&bot.host_id, &bot.id)
        .len();
    let memory_mode_str = detail.map_or("自动", |d| memory_mode_label(d.memory_mode));
    let memory_badge = if pending_mem_count > 0 {
        format!("待审核 {pending_mem_count} 条")
    } else {
        memory_mode_str.to_owned()
    };
    let enabled_skills_count = state
        .bots
        .enabled_skill_ids_by_bot
        .get(&(bot.host_id.clone(), bot.id.clone()))
        .map_or(0, std::collections::HashSet::len);
    let skills_badge = if pending_skill_count > 0 {
        format!("待审核 {pending_skill_count} 项")
    } else if bot_home_skills_count > 0 {
        format!("专属 {bot_home_skills_count} · 启用 {enabled_skills_count}")
    } else if enabled_skills_count > 0 {
        format!("已启用 {enabled_skills_count} 项")
    } else {
        format!(
            "{} 项可用",
            state.global_skills_for_host(&bot.host_id).len()
        )
    };
    let routines_count = state
        .store
        .bots()
        .routines_for_bot(&bot.host_id, &bot.id)
        .len();
    let connectors = state.store.bots().connectors_for_bot(&bot.host_id, &bot.id);
    let enabled_connectors = connectors.iter().filter(|c| c.enabled).count();
    let pending_pairings_count = state
        .store
        .bots()
        .pending_pairings_for_bot(&bot.host_id, &bot.id)
        .len();
    let connectors_badge = if pending_pairings_count > 0 {
        format!("待配对 {pending_pairings_count} 条")
    } else if connectors.is_empty() {
        "未配置".to_owned()
    } else {
        format!("{enabled_connectors}/{} 启用", connectors.len())
    };
    let items_count = state
        .store
        .bots()
        .items_for_bot(&bot.host_id, &bot.id)
        .len();

    let knowledge_body = col()
        .w_full()
        .child(drawer_drill_row(
            "bot-drawer-nav-soul",
            &icons::FILE_TEXT,
            "指令 (SOUL.md)",
            "编辑".into(),
            BotDrawerPage::Soul,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-memory",
            &icons::BRAIN,
            "记忆 (MEMORY.md)",
            memory_badge,
            BotDrawerPage::Memory,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-skills",
            &icons::SPARK,
            "技能",
            skills_badge,
            BotDrawerPage::Skills,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-connectors",
            &icons::PLUG,
            "连接器与 Webhook",
            connectors_badge,
            BotDrawerPage::Connectors,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-routines",
            &icons::CLOCK,
            "例程",
            format!("{routines_count} 条"),
            BotDrawerPage::Routines,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-items",
            &icons::LIST_CHECKS,
            "工作项",
            format!("{items_count} 项"),
            BotDrawerPage::Items,
            t,
        ));
    let knowledge_group = settings_group_section("已知与自动化", None, knowledge_body, t)
        .key("bot-drawer-group-knowledge");

    // 5. Group `权限与作用域`: Permission level inline pill + Projects/Excluded + Policies.
    let perm_pill = build_inline_choice_pill(
        "bot-perm-level-pill",
        &[
            ("工作区", BotPermissionLevel::Workspace),
            ("询问", BotPermissionLevel::Ask),
            ("完全", BotPermissionLevel::Full),
        ],
        bot.permission_level,
        t,
        |s, target| s.request_bot_permission_level(target),
    );
    let linked_count = detail.map_or(0, |d| d.linked_project_ids.len());
    let policy_summary = detail.map_or_else(
        || "默认".into(),
        |d| {
            let ext = match d.external_action_policy {
                BotExternalActionPolicy::Ask => "询问",
                BotExternalActionPolicy::Auto => "自动",
            };
            let unatt = match d.unattended_policy {
                BotUnattendedPolicy::ParkNeedsYou => "待处理",
                BotUnattendedPolicy::FailClosed => "拒绝",
                BotUnattendedPolicy::Auto => "自动",
            };
            format!("{ext} · {unatt}")
        },
    );

    let security_body = col()
        .w_full()
        .child(
            col()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(8.0)
                .child(
                    col()
                        .w_full()
                        .gap(2.0)
                        .child(text("权限等级").font(t.ty_ui_medium).color(t.text_primary))
                        .child(
                            text("提升权限将要求二次确认，收窄权限即时生效")
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                )
                .child(perm_pill),
        )
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-permissions",
            &icons::FOLDER,
            "关联项目与排除目录",
            format!("{linked_count} 个项目"),
            BotDrawerPage::Permissions,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-policies",
            &icons::SHIELD,
            "高危与无人值守策略",
            policy_summary,
            BotDrawerPage::Policies,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(drawer_drill_row(
            "bot-drawer-nav-advanced",
            &icons::SLIDERS,
            "高级设置",
            match state.bots.busy_message_mode {
                RunningSendMode::Queue => "排队等待".into(),
                RunningSendMode::Steer => "中断插话".into(),
            },
            BotDrawerPage::Advanced,
            t,
        ));
    let security_group = settings_group_section("权限与作用域", None, security_body, t)
        .key("bot-drawer-group-security");

    // 6. Bottom danger section: Global ESTOP & Delete Bot.
    let estop_engaged = state
        .store
        .bots()
        .estop_for_host(&bot.host_id)
        .is_some_and(|e| e.engaged);
    let hid_estop = bot.host_id.clone();

    let mut danger_body = col()
        .w_full()
        .child(
            row()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(text("全局急停 (ESTOP)").font(t.ty_ui_medium).color(
                            if estop_engaged {
                                t.danger
                            } else {
                                t.text_primary
                            },
                        ))
                        .child(
                            text(if estop_engaged {
                                "当前已冻结本主机全部 Bot"
                            } else {
                                "紧急停止该主机全部 Bot 运行"
                            })
                            .font(t.ty_caption)
                            .color(t.text_muted),
                        ),
                )
                .child(pill_secondary_btn(
                    "bot-drawer-estop-btn",
                    if estop_engaged {
                        "解除急停"
                    } else {
                        "启动急停"
                    },
                    None,
                    estop_engaged,
                    t,
                    move |s| {
                        s.set_host_estop(
                            hid_estop.clone(),
                            !estop_engaged,
                            (!estop_engaged).then(|| "桌面端手动触发急停".into()),
                        );
                    },
                )),
        )
        .child(hairline(t.hairline).w_full());

    if state.bots.delete_confirm_open {
        danger_body = danger_body.child(
            col()
                .key("bot-drawer-delete-confirm")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(10.0)
                .child(
                    text(format!("确定删除「{}」？此操作不可撤销。", bot.name))
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(8.0)
                        .child(
                            text("同时清理 BotHome 文件")
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .grow(1.0),
                        )
                        .child(
                            Switch::new(state.bots.delete_purge_files)
                                .flat()
                                .label("同时清理 BotHome 文件")
                                .hide_label()
                                .on_toggle(|s: &mut DesktopState| {
                                    s.bots.delete_purge_files = !s.bots.delete_purge_files;
                                })
                                .build(&t.kit),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(quiet_text_btn(
                            "bot-delete-cancel-btn",
                            "取消",
                            t.text_muted,
                            t,
                            |s| {
                                s.bots.delete_confirm_open = false;
                                s.bots.delete_purge_files = false;
                            },
                        ))
                        .child(quiet_text_btn(
                            "bot-delete-confirm-btn",
                            "确认删除",
                            t.danger,
                            t,
                            |s| s.confirm_delete_selected_bot(),
                        )),
                ),
        );
    } else {
        danger_body = danger_body.child(
            row()
                .w_full()
                .min_h(50.0)
                .px(14.0)
                .py(10.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::TRASH, 14.0).color(t.danger))
                .child(quiet_text_btn(
                    "bot-drawer-delete-btn",
                    "删除 Bot",
                    t.danger,
                    t,
                    |s| s.bots.delete_confirm_open = true,
                )),
        );
    }
    let danger_group = settings_group_section("安全与生命周期", None, danger_body, t)
        .key("bot-drawer-group-danger");

    col()
        .key("bot-drawer-root-body")
        .w_full()
        .gap(16.0)
        .child(avatar_block)
        .child(identity_col)
        .child(core_group)
        .child(knowledge_group)
        .child(security_group)
        .child(danger_group)
}

fn mount_primary_model_popover(
    bot: &BotSummary,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim::<DesktopState>("bot-model-menu-scrim", |s| {
        s.bots.model_menu_open = false;
    }));

    let mut menu = col()
        .w(300.0)
        .max_h(280.0)
        .padding(5.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    let agents: Vec<_> = state
        .store
        .host_slot(&bot.host_id)
        .map(|slot| slot.agents.iter().filter(|a| a.enabled).collect())
        .unwrap_or_default();

    if agents.is_empty() {
        menu = menu.child(
            el().px(8.0).py(6.0).child(
                text("当前主机暂无可用模型")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for inst in agents {
            let visible_models: Vec<_> = inst
                .models
                .iter()
                .filter(|m| !inst.hidden_models.iter().any(|h| h == &m.id))
                .collect();
            if visible_models.is_empty() {
                let default_mid = inst
                    .default_model_id
                    .clone()
                    .filter(|m| !inst.hidden_models.iter().any(|h| h == m));
                let active = bot.default_instance_id.as_deref() == Some(inst.id.as_str())
                    && bot.default_model_id == default_mid;
                let aid = inst.agent_id.clone();
                let iid = Some(inst.id.clone());
                let label = match default_mid.as_deref() {
                    Some(m) => format!("{} · {m}", inst.display_name),
                    None => inst.display_name.clone(),
                };
                let mut opt = row()
                    .key(format!("bot-model-opt-{}", inst.id))
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .h(30.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        s.set_bot_primary_model(aid.clone(), iid.clone(), default_mid.clone());
                    })
                    .child(
                        text(label)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0),
                    );
                if active {
                    opt = opt.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
                } else {
                    opt = opt.hover(t.hover).press(t.selected);
                }
                menu = menu.child(instant_interactive(opt));
            } else {
                for model in visible_models {
                    let active = bot.default_instance_id.as_deref() == Some(inst.id.as_str())
                        && bot.default_model_id.as_deref() == Some(model.id.as_str());
                    let aid = inst.agent_id.clone();
                    let iid = Some(inst.id.clone());
                    let mid = Some(model.id.clone());
                    let mut opt = row()
                        .key(format!("bot-model-opt-{}-{}", inst.id, model.id))
                        .role("button")
                        .cursor(t.interactive_cursor())
                        .w_full()
                        .h(30.0)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if active {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.set_bot_primary_model(aid.clone(), iid.clone(), mid.clone());
                        })
                        .child(
                            text(format!("{} · {}", inst.display_name, model.display_name))
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0),
                        );
                    if active {
                        opt = opt.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
                    } else {
                        opt = opt.hover(t.hover).press(t.selected);
                    }
                    menu = menu.child(instant_interactive(opt));
                }
            }
        }
    }

    let surface = popover::raised(&t.kit, menu, 10.0)
        .key("bot-model-menu-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-drawer-model-trigger",
        Placement::BottomEnd,
        6.0,
    ));
}

fn build_subpage_backup_models(
    bot: &BotSummary,
    detail: Option<&BotDetail>,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let backups = detail.map(|d| d.backup_models.as_slice()).unwrap_or(&[]);
    let menu_open = state.bots.backup_model_menu_open;

    let add_btn = pill_secondary_btn(
        "bot-backup-add-btn",
        "添加备用",
        Some(&icons::PLUS),
        menu_open,
        t,
        |s| {
            let next = !s.bots.backup_model_menu_open;
            s.close_all_bot_popovers();
            s.bots.backup_model_menu_open = next;
        },
    );

    if menu_open {
        layer.push(scrim::<DesktopState>("bot-backup-menu-scrim", |s| {
            s.bots.backup_model_menu_open = false;
        }));
        let mut menu = col()
            .w(240.0)
            .max_h(260.0)
            .padding(5.0)
            .gap(2.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        let agents: Vec<_> = state
            .store
            .host_slot(&bot.host_id)
            .map(|slot| slot.agents.iter().filter(|a| a.enabled).collect())
            .unwrap_or_default();
        if agents.is_empty() {
            menu = menu.child(
                el().px(8.0).py(6.0).child(
                    text("当前主机暂无可用模型")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            );
        } else {
            for inst in agents {
                let visible_models: Vec<_> = inst
                    .models
                    .iter()
                    .filter(|m| !inst.hidden_models.iter().any(|h| h == &m.id))
                    .collect();
                if visible_models.is_empty() {
                    let default_mid = inst
                        .default_model_id
                        .clone()
                        .filter(|m| !inst.hidden_models.iter().any(|h| h == m));
                    let backup = BotBackupModel {
                        agent_id: inst.agent_id.clone(),
                        instance_id: Some(inst.id.clone()),
                        model_id: default_mid.clone(),
                        effort: None,
                    };
                    let exists = backups.contains(&backup);
                    let label = match default_mid.as_deref() {
                        Some(m) => format!("{} · {m}", inst.display_name),
                        None => inst.display_name.clone(),
                    };
                    let mut opt = row()
                        .key(format!("bot-backup-pick-{}", inst.id))
                        .role("button")
                        .cursor(t.interactive_cursor())
                        .w_full()
                        .h(30.0)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if exists {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.add_bot_backup_model(backup.clone())
                        })
                        .child(
                            text(label)
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0),
                        );
                    if exists {
                        opt = opt.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
                    } else {
                        opt = opt.hover(t.hover).press(t.selected);
                    }
                    menu = menu.child(instant_interactive(opt));
                } else {
                    for model in visible_models {
                        let backup = BotBackupModel {
                            agent_id: inst.agent_id.clone(),
                            instance_id: Some(inst.id.clone()),
                            model_id: Some(model.id.clone()),
                            effort: None,
                        };
                        let exists = backups.contains(&backup);
                        let mut opt = row()
                            .key(format!("bot-backup-pick-{}-{}", inst.id, model.id))
                            .role("button")
                            .cursor(t.interactive_cursor())
                            .w_full()
                            .h(30.0)
                            .px(8.0)
                            .gap(6.0)
                            .center_y()
                            .radius(6.0)
                            .fill(if exists {
                                t.selected
                            } else {
                                Color::TRANSPARENT
                            })
                            .on_press(move |s: &mut DesktopState| {
                                s.add_bot_backup_model(backup.clone())
                            })
                            .child(
                                text(format!("{} · {}", inst.display_name, model.display_name))
                                    .font(t.ty_caption)
                                    .color(t.text_primary)
                                    .truncate()
                                    .grow(1.0),
                            );
                        if exists {
                            opt = opt.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
                        } else {
                            opt = opt.hover(t.hover).press(t.selected);
                        }
                        menu = menu.child(instant_interactive(opt));
                    }
                }
            }
        }
        let surface = popover::raised(&t.kit, menu, 10.0)
            .key("bot-backup-menu-popover")
            .on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            "bot-backup-add-btn",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let mut body = col().w_full();

    if backups.is_empty() {
        body = body.child(
            el().w_full().px(14.0).py(14.0).child(
                text("主模型触发限流或配额不足时，主机将按顺序自动切换至备用模型。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, bm) in backups.iter().enumerate() {
            if idx > 0 {
                body = body.child(hairline(t.hairline).w_full());
            }
            let title = bm
                .model_id
                .as_deref()
                .unwrap_or(bm.agent_id.as_str())
                .to_owned();
            let subtitle = bm
                .instance_id
                .as_deref()
                .unwrap_or(bm.agent_id.as_str())
                .to_owned();
            let stable_key = format!(
                "{}-{}-{}",
                bm.agent_id,
                bm.instance_id.as_deref().unwrap_or("default"),
                bm.model_id.as_deref().unwrap_or("default")
            );
            body = body.child(
                row()
                    .key(format!("bot-backup-row-{stable_key}"))
                    .w_full()
                    .min_h(54.0)
                    .px(14.0)
                    .py(11.0)
                    .gap(12.0)
                    .center_y()
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(title)
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .child(text(subtitle).font(t.ty_caption).color(t.text_muted)),
                    )
                    .child(quiet_text_btn(
                        format!("bot-backup-rm-{stable_key}"),
                        "移除",
                        t.danger,
                        t,
                        move |s| s.remove_bot_backup_model(idx),
                    )),
            );
        }
    }

    settings_group_section("配额回退链", Some(add_btn), body, t).key("bot-subpage-backup-models")
}

fn build_subpage_soul(state: &DesktopState, t: &PigcodeTheme) -> El {
    let loaded_match = state.bots.soul_loaded_for.is_some()
        && state.bots.soul_loaded_for == state.bots.selected_bot;
    let can_save = loaded_match && !state.bots.soul_loading && !state.bots.soul_saving;
    let save_label = if state.bots.soul_saving {
        "保存中…"
    } else if state.bots.soul_loading || !loaded_match {
        "加载中…"
    } else {
        "保存指令"
    };
    let save_btn = if can_save {
        pill_primary_btn("bot-soul-save-btn", save_label, t, |s| s.save_bot_soul())
    } else {
        el().key("bot-soul-save-btn")
            .h(32.0)
            .px(14.0)
            .radius(16.0)
            .center()
            .fill(t.settings_badge_bg)
            .child(text(save_label).font(t.ty_caption).color(t.text_muted))
    };

    let editor = el()
        .w_full()
        .h(340.0)
        .px(10.0)
        .py(8.0)
        .radius(10.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            TextArea::new(&state.bots.soul_edit)
                .plain()
                .label("SOUL.md 指令")
                .placeholder("编写 Bot 的核心行为准则与职责边界…")
                .width(None)
                .rows(15)
                .on_edit(|s: &mut DesktopState| &mut s.bots.soul_edit)
                .on_change(|s: &mut DesktopState, _tx| s.bots.soul_dirty = true)
                .build(&t.kit),
        );

    let body = col()
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(10.0)
        .child(
            text(if state.bots.soul_loading {
                "正在读取 SOUL.md…"
            } else {
                "每次会话启动时自动注入受信任的 <bot_soul> 块，且支持热更新。"
            })
            .font(t.ty_caption)
            .color(t.text_muted)
            .wrap(),
        )
        .child(editor);

    settings_group_section("SOUL.md 指令正文", Some(save_btn), body, t).key("bot-subpage-soul")
}

fn learning_kind_label(kind: BotLearningKind) -> &'static str {
    match kind {
        BotLearningKind::MemoryAdd => "新增记忆",
        BotLearningKind::MemoryReplace => "更新记忆",
        BotLearningKind::MemoryRemove => "遗忘记忆",
        BotLearningKind::SkillCreate => "新建技能",
        BotLearningKind::SkillUpdate => "修订技能",
    }
}

fn build_subpage_memory(
    bot: &BotSummary,
    detail: Option<&BotDetail>,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let mode = detail.map_or(BotMemoryMode::Auto, |d| d.memory_mode);
    let mode_pill = build_inline_choice_pill(
        "bot-memory-mode-pill",
        &[
            ("自动", BotMemoryMode::Auto),
            ("审核", BotMemoryMode::Review),
            ("关闭", BotMemoryMode::Off),
        ],
        mode,
        t,
        |s, m| s.set_bot_memory_mode(m),
    );

    let pending_mem_proposals: Vec<_> = state
        .store
        .bots()
        .learnings_for_bot(&bot.host_id, &bot.id)
        .iter()
        .filter(|p| {
            p.status == BotLearningStatus::Pending
                && matches!(
                    p.kind,
                    BotLearningKind::MemoryAdd
                        | BotLearningKind::MemoryReplace
                        | BotLearningKind::MemoryRemove
                )
        })
        .collect();
    let forgotten_count = state
        .store
        .bots()
        .forgotten_memory_count_for_bot(&bot.host_id, &bot.id);
    let last_reviewed_at = state
        .store
        .bots()
        .last_reviewed_at_for_bot(&bot.host_id, &bot.id);

    let reviewing = state
        .bots
        .learning_reviewing
        .contains(&(bot.host_id.clone(), bot.id.clone()));
    let review_btn = if reviewing {
        el().key("bot-memory-review-btn")
            .h(32.0)
            .px(12.0)
            .radius(16.0)
            .center()
            .fill(t.settings_badge_bg)
            .child(text("复盘中…").font(t.ty_caption).color(t.text_muted))
    } else {
        pill_secondary_btn(
            "bot-memory-review-btn",
            "复盘学习",
            Some(&icons::SPARK),
            false,
            t,
            |s| s.review_bot_learnings(true),
        )
    };

    let review_title = if pending_mem_proposals.is_empty() {
        "自动复盘与提案"
    } else {
        "待审核记忆提案"
    };
    let mut review_body = col().w_full();

    if pending_mem_proposals.is_empty() {
        let empty_hint = match last_reviewed_at {
            Some(ts) => format!(
                "暂无待审核记忆提案（上次复盘：{}）。点击「复盘学习」可从近期对话增量提炼规则。",
                format_short_bot_time(ts)
            ),
            None => {
                "暂无待审核记忆提案。点击右上角「复盘学习」可从近期对话中增量提炼持久规则与技能。"
                    .to_owned()
            }
        };
        review_body = review_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text(empty_hint)
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, prop) in pending_mem_proposals.into_iter().enumerate() {
            if idx > 0 {
                review_body = review_body.child(hairline(t.hairline).w_full());
            }
            let pid_approve = prop.id.clone();
            let pid_reject = prop.id.clone();
            let busy = state
                .bots
                .deciding_learning_ids
                .contains(&(bot.host_id.clone(), prop.id.clone()));
            let mut action_row = row()
                .w_full()
                .min_h(32.0)
                .justify_end()
                .gap(10.0)
                .center_y();
            if busy {
                action_row =
                    action_row.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
            } else {
                action_row = action_row
                    .child(quiet_text_btn(
                        format!("bot-learning-reject-{}", prop.id.0),
                        "拒绝并防复现",
                        t.danger,
                        t,
                        move |s| s.decide_bot_learning(pid_reject.clone(), false, true),
                    ))
                    .child(pill_secondary_btn(
                        format!("bot-learning-approve-{}", prop.id.0),
                        if prop.kind == BotLearningKind::MemoryRemove {
                            "批准移除"
                        } else {
                            "批准写入"
                        },
                        Some(&icons::CHECK),
                        false,
                        t,
                        move |s| s.decide_bot_learning(pid_approve.clone(), true, false),
                    ));
            }
            review_body = review_body.child(
                col()
                    .key(format!("bot-learning-mem-{}", prop.id.0))
                    .w_full()
                    .px(14.0)
                    .py(11.0)
                    .gap(6.0)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(learning_kind_label(prop.kind))
                                    .font(t.ty_small)
                                    .color(t.text_secondary),
                            )
                            .child(
                                text(format!("· {}", prop.target_doc))
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .truncate()
                                    .grow(1.0),
                            ),
                    )
                    .children(
                        prop.old_text
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|old| {
                                text(format!("原内容：{old}"))
                                    .font(t.ty_caption)
                                    .color(t.danger)
                                    .wrap()
                            }),
                    )
                    .children((!prop.summary.trim().is_empty()).then(|| {
                        text(prop.summary.clone())
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap()
                    }))
                    .children((!prop.proposed_text.trim().is_empty()).then(|| {
                        col()
                            .w_full()
                            .px(10.0)
                            .py(8.0)
                            .radius(8.0)
                            .fill(t.cv_code_block_bg)
                            .child(
                                text(
                                    if prop
                                        .old_text
                                        .as_deref()
                                        .is_some_and(|s| !s.trim().is_empty())
                                    {
                                        format!("替换为：{}", prop.proposed_text)
                                    } else {
                                        prop.proposed_text.clone()
                                    },
                                )
                                .font(t.ty_cv_mono)
                                .color(t.text_primary)
                                .wrap(),
                            )
                    }))
                    .child(action_row),
            );
        }
    }

    // Re-add Guard status hairline row inside the review card.
    let mut guard_row = row()
        .key("bot-memory-readd-guard-row")
        .w_full()
        .min_h(50.0)
        .px(14.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .child(
            text(if forgotten_count > 0 {
                format!("防复现保护：已拦截 {forgotten_count} 条规则")
            } else {
                "防复现保护：未记录拦截规则".to_owned()
            })
            .font(t.ty_caption)
            .color(t.text_muted)
            .wrap()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
        );
    if forgotten_count > 0 {
        guard_row = guard_row.child(quiet_text_btn(
            "bot-learning-clear-guards-btn",
            "清除保护",
            t.text_secondary,
            t,
            |s| s.clear_bot_learning_guards(),
        ));
    }
    review_body = review_body
        .child(hairline(t.hairline).w_full())
        .child(guard_row);
    let review_group = settings_group_section(review_title, Some(review_btn), review_body, t)
        .key("bot-memory-review-group");

    let loaded_match = state.bots.memory_loaded_for.is_some()
        && state.bots.memory_loaded_for == state.bots.selected_bot;
    let can_save = loaded_match && !state.bots.memory_loading && !state.bots.memory_saving;
    let save_label = if state.bots.memory_saving {
        "保存中…"
    } else if state.bots.memory_loading || !loaded_match {
        "加载中…"
    } else {
        "保存记忆"
    };
    let save_btn = if can_save {
        pill_primary_btn("bot-memory-save-btn", save_label, t, |s| {
            s.save_bot_memory()
        })
    } else {
        el().key("bot-memory-save-btn")
            .h(32.0)
            .px(14.0)
            .radius(16.0)
            .center()
            .fill(t.settings_badge_bg)
            .child(text(save_label).font(t.ty_caption).color(t.text_muted))
    };

    let editor = el()
        .w_full()
        .h(240.0)
        .px(10.0)
        .py(8.0)
        .radius(10.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            TextArea::new(&state.bots.memory_edit)
                .plain()
                .label("MEMORY.md 记忆")
                .placeholder("记录长期约定、仓库习惯或常见排障结论…")
                .width(None)
                .rows(10)
                .on_edit(|s: &mut DesktopState| &mut s.bots.memory_edit)
                .on_change(|s: &mut DesktopState, _tx| s.bots.memory_dirty = true)
                .build(&t.kit),
        );

    let mode_group = settings_group_section(
        "记忆写入策略",
        None,
        el().w_full().px(14.0).py(10.0).child(mode_pill),
        t,
    );
    let editor_group = settings_group_section(
        "MEMORY.md 正文",
        Some(save_btn),
        col()
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(10.0)
            .child(
                text(if state.bots.memory_loading {
                    "正在读取 MEMORY.md…"
                } else {
                    "仅允许写入持久事实与偏好，敏感凭据将被自动过滤。"
                })
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
            )
            .child(editor),
        t,
    );

    col()
        .key("bot-subpage-memory")
        .w_full()
        .gap(16.0)
        .child(mode_group)
        .child(review_group)
        .child(editor_group)
}

fn routine_run_status_meta(status: BotRoutineRunStatus, t: &PigcodeTheme) -> (&'static str, Color) {
    match status {
        BotRoutineRunStatus::QuietOk => ("静默完成", t.success),
        BotRoutineRunStatus::SkippedPrecheck => ("预检跳过", t.text_muted),
        BotRoutineRunStatus::SkippedQuota => ("配额延后", t.warning),
        BotRoutineRunStatus::SkippedEstop => ("急停跳过", t.danger),
        BotRoutineRunStatus::Running => ("运行中", t.primary_bg),
        BotRoutineRunStatus::Notified => ("已通知", t.warning),
        BotRoutineRunStatus::Failed => ("失败", t.danger),
    }
}

fn build_subpage_routines(bot: &BotSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let routines = state.store.bots().routines_for_bot(&bot.host_id, &bot.id);
    let runs = state
        .store
        .bots()
        .routine_runs_for_bot(&bot.host_id, &bot.id);
    let draft = &state.bots.routine_draft;

    let toggle_form_btn = pill_secondary_btn(
        "bot-routine-new-btn",
        if draft.open { "收起" } else { "新建例程" },
        if draft.open { None } else { Some(&icons::PLUS) },
        draft.open,
        t,
        |s| {
            // P1 #26 / D4: Always bump draft_gen and clear `editing_id`/stale fields on toggle.
            if s.bots.routine_draft.open {
                s.bots.reset_routine_draft();
            } else {
                s.bots.open_new_routine_draft();
            }
        },
    );

    let mut routines_body = col().w_full();

    if draft.open {
        let mut preset_pill = row()
            .key("bot-routine-preset-pill")
            .w_full()
            .gap(4.0)
            .flex_wrap();
        for (idx, (label, preset)) in [
            ("间隔", BotRoutineSchedulePreset::Interval),
            ("每天", BotRoutineSchedulePreset::Daily),
            ("工作日", BotRoutineSchedulePreset::Weekdays),
            ("每周", BotRoutineSchedulePreset::Weekly),
            ("自定义", BotRoutineSchedulePreset::CustomCron),
            ("单次", BotRoutineSchedulePreset::Once),
        ]
        .into_iter()
        .enumerate()
        {
            let active = draft.schedule_preset == preset;
            let mut item = el()
                .key(format!("bot-routine-preset-{idx}"))
                .role("button")
                .label(label)
                .cursor(t.interactive_cursor())
                .h(28.0)
                .px(9.0)
                .radius(8.0)
                .center()
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.bots.routine_draft.schedule_preset = preset;
                    s.bots.routine_draft.sync_schedule_from_visual();
                })
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                item = item.hover(t.hover).press(t.selected);
            }
            preset_pill = preset_pill.child(instant_interactive(item));
        }
        let session_pill = build_inline_choice_pill(
            "bot-routine-session-pill",
            &[
                ("独立", BotRoutineSessionMode::Isolated),
                ("复用", BotRoutineSessionMode::ReuseSideThread),
                ("主对话", BotRoutineSessionMode::BotHome),
            ],
            draft.session_mode,
            t,
            |s, mode| s.bots.routine_draft.session_mode = mode,
        );

        let visual_schedule_block = match draft.schedule_preset {
            BotRoutineSchedulePreset::Interval => {
                let mut opts = row().w_full().gap(6.0).flex_wrap();
                for (mins, label) in [
                    (15u32, "15 分钟"),
                    (30, "30 分钟"),
                    (60, "1 小时"),
                    (120, "2 小时"),
                    (360, "6 小时"),
                    (720, "12 小时"),
                ] {
                    let active = draft.interval_minutes == mins;
                    let mut pill = el()
                        .key(format!("bot-routine-iv-{mins}"))
                        .role("button")
                        .label(format!("每 {label}"))
                        .cursor(t.interactive_cursor())
                        .h(28.0)
                        .px(9.0)
                        .radius(8.0)
                        .center()
                        .fill(if active {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.bots.routine_draft.interval_minutes = mins;
                            s.bots.routine_draft.sync_schedule_from_visual();
                        })
                        .child(text(label).font(t.ty_caption).color(if active {
                            t.text_primary
                        } else {
                            t.text_muted
                        }));
                    if !active {
                        pill = pill.hover(t.hover).press(t.selected);
                    }
                    opts = opts.child(instant_interactive(pill));
                }
                col()
                    .key("bot-routine-visual-interval")
                    .w_full()
                    .gap(6.0)
                    .child(
                        text("执行频率（最低 15 分钟）")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    )
                    .child(opts)
            }
            BotRoutineSchedulePreset::Daily
            | BotRoutineSchedulePreset::Weekdays
            | BotRoutineSchedulePreset::Weekly => {
                let mut block = col().key("bot-routine-visual-time").w_full().gap(8.0);
                if draft.schedule_preset == BotRoutineSchedulePreset::Weekly {
                    let day_labels = ["一", "二", "三", "四", "五", "六", "日"];
                    let mut days_row = row().w_full().gap(4.0);
                    for (idx, lbl) in day_labels.iter().enumerate() {
                        let on = draft.weekdays[idx];
                        let mut day_btn = el()
                            .key(format!("bot-routine-dow-{idx}"))
                            .role("button")
                            .label(format!("周{lbl}"))
                            .cursor(t.interactive_cursor())
                            .size(30.0, 28.0)
                            .radius(8.0)
                            .center()
                            .fill(if on { t.selected } else { Color::TRANSPARENT })
                            .on_press(move |s: &mut DesktopState| {
                                s.bots.routine_draft.weekdays[idx] =
                                    !s.bots.routine_draft.weekdays[idx];
                                if !s.bots.routine_draft.weekdays.iter().any(|&v| v) {
                                    s.bots.routine_draft.weekdays[idx] = true;
                                }
                                s.bots.routine_draft.sync_schedule_from_visual();
                            })
                            .child(text(*lbl).font(t.ty_caption).color(if on {
                                t.text_primary
                            } else {
                                t.text_muted
                            }));
                        if !on {
                            day_btn = day_btn.hover(t.hover).press(t.selected);
                        }
                        days_row = days_row.child(instant_interactive(day_btn));
                    }
                    block = block
                        .child(text("重复星期").font(t.ty_caption).color(t.text_muted))
                        .child(days_row);
                }

                let hh = draft.hour;
                let mm = draft.minute;
                let time_row = row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(
                        text("触发时间")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .grow(1.0),
                    )
                    .child(instant_interactive(
                        el().key("bot-routine-hour-dec")
                            .role("button")
                            .label("小时减 1")
                            .cursor(t.interactive_cursor())
                            .size(28.0, 28.0)
                            .radius(14.0)
                            .center()
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| {
                                s.bots.routine_draft.hour = (s.bots.routine_draft.hour + 23) % 24;
                                s.bots.routine_draft.sync_schedule_from_visual();
                            })
                            .child(icon(&icons::MINUS, 11.0).color(t.text_primary)),
                    ))
                    .child(
                        text(format!("{hh:02}:{mm:02}"))
                            .font(t.ty_cv_mono)
                            .color(t.text_primary),
                    )
                    .child(instant_interactive(
                        el().key("bot-routine-hour-inc")
                            .role("button")
                            .label("小时加 1")
                            .cursor(t.interactive_cursor())
                            .size(28.0, 28.0)
                            .radius(14.0)
                            .center()
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| {
                                s.bots.routine_draft.hour = (s.bots.routine_draft.hour + 1) % 24;
                                s.bots.routine_draft.sync_schedule_from_visual();
                            })
                            .child(icon(&icons::PLUS, 11.0).color(t.text_primary)),
                    ))
                    .child(instant_interactive(
                        el().key("bot-routine-min-step")
                            .role("button")
                            .label("切换分钟 00/15/30/45")
                            .help("切换 00/15/30/45 分")
                            .cursor(t.interactive_cursor())
                            .h(28.0)
                            .px(8.0)
                            .radius(8.0)
                            .center()
                            .fill(t.settings_control_bg)
                            .border(0.5, t.control_border)
                            .hover(t.hover)
                            .press(t.selected)
                            .on_press(|s: &mut DesktopState| {
                                s.bots.routine_draft.minute =
                                    (s.bots.routine_draft.minute + 15) % 60;
                                s.bots.routine_draft.sync_schedule_from_visual();
                            })
                            .child(text("+15分").font(t.ty_small).color(t.text_secondary)),
                    ));
                block.child(time_row).child(
                    text(format!("已生成 Cron：{}", draft.schedule_edit.text))
                        .font(t.ty_small)
                        .color(t.text_muted),
                )
            }
            BotRoutineSchedulePreset::CustomCron => col()
                .key("bot-routine-visual-cron")
                .w_full()
                .gap(4.0)
                .child(
                    text("5 位 Cron 表达式")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(bot_col_field_input(
                    10.0,
                    &draft.schedule_edit,
                    "Cron 表达式",
                    "例如：0 9 * * 1-5",
                    t,
                    |s| &mut s.bots.routine_draft.schedule_edit,
                )),
            BotRoutineSchedulePreset::Once => col()
                .key("bot-routine-visual-once")
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text("执行时间")
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .grow(1.0),
                        )
                        .child(quiet_text_btn(
                            "bot-routine-once-1h",
                            "+1 小时",
                            t.text_secondary,
                            t,
                            |s| {
                                let ts = (chrono::Local::now() + chrono::Duration::hours(1))
                                    .to_rfc3339();
                                s.bots.routine_draft.schedule_edit.replace_text(&ts);
                            },
                        )),
                )
                .child(bot_col_field_input(
                    10.0,
                    &draft.schedule_edit,
                    "RFC3339 时间戳",
                    "例如：2026-12-07T09:00:00+08:00",
                    t,
                    |s| &mut s.bots.routine_draft.schedule_edit,
                )),
        };

        let mut form = col()
            .key("bot-routine-create-form")
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(10.0)
            .child(bot_col_field_input(
                10.0,
                &draft.name_edit,
                "例程名称",
                "例程名称（如：每小时 clippy 巡检）",
                t,
                |s| &mut s.bots.routine_draft.name_edit,
            ))
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("调度周期").font(t.ty_caption).color(t.text_muted))
                    .child(preset_pill),
            )
            .child(visual_schedule_block)
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("时区").font(t.ty_caption).color(t.text_muted))
                    .child(bot_col_field_input(
                        10.0,
                        &draft.timezone_edit,
                        "时区",
                        "例如：+08:00、Asia/Shanghai 或 UTC",
                        t,
                        |s| &mut s.bots.routine_draft.timezone_edit,
                    )),
            )
            .child(bot_col_field_input(
                10.0,
                &draft.precheck_edit,
                "预检命令（可选）",
                "预检命令（零成本门禁，非零退出跳过）",
                t,
                |s| &mut s.bots.routine_draft.precheck_edit,
            ))
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("会话模式").font(t.ty_caption).color(t.text_muted))
                    .child(session_pill),
            )
            .child({
                let host_projects: Vec<_> = state
                    .projects
                    .iter()
                    .filter(|p| p.host_id == bot.host_id.0)
                    .collect();
                let mut proj_row = row().w_full().gap(4.0).flex_wrap();
                let none_active = draft.target_project_id.is_none();
                let mut none_pill = el()
                    .key("bot-routine-proj-none")
                    .role("button")
                    .label("默认 Bot 家目录")
                    .cursor(t.interactive_cursor())
                    .h(28.0)
                    .px(9.0)
                    .radius(8.0)
                    .center()
                    .fill(if none_active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(|s: &mut DesktopState| {
                        s.bots.routine_draft.target_project_id = None;
                    })
                    .child(text("默认家目录").font(t.ty_caption).color(if none_active {
                        t.text_primary
                    } else {
                        t.text_muted
                    }));
                if !none_active {
                    none_pill = none_pill.hover(t.hover).press(t.selected);
                }
                proj_row = proj_row.child(instant_interactive(none_pill));
                for proj in host_projects {
                    let pid = ProjectId(proj.id.clone());
                    let active = draft.target_project_id.as_ref() == Some(&pid);
                    let pid_click = pid.clone();
                    let mut p_pill = el()
                        .key(format!("bot-routine-proj-{}", proj.id))
                        .role("button")
                        .label(proj.name.clone())
                        .cursor(t.interactive_cursor())
                        .h(28.0)
                        .px(9.0)
                        .radius(8.0)
                        .center()
                        .fill(if active {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.bots.routine_draft.target_project_id = Some(pid_click.clone());
                        })
                        .child(text(proj.name.clone()).font(t.ty_caption).color(if active {
                            t.text_primary
                        } else {
                            t.text_muted
                        }));
                    if !active {
                        p_pill = p_pill.hover(t.hover).press(t.selected);
                    }
                    proj_row = proj_row.child(instant_interactive(p_pill));
                }
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text("目标工作区项目（可选）")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    )
                    .child(proj_row)
            })
            .child(
                el().w_full()
                    .h(80.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(10.0)
                    .fill(t.settings_input_bg)
                    .border(0.5, t.control_border)
                    .child(
                        TextArea::new(&draft.prompt_edit)
                            .plain()
                            .label("例程指令")
                            .placeholder("例程触发后要执行的指令…")
                            .width(None)
                            .rows(3)
                            .on_edit(|s: &mut DesktopState| &mut s.bots.routine_draft.prompt_edit)
                            .build(&t.kit),
                    ),
            );
        if let Some(err) = &draft.error {
            form = form.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
        }
        form = form.child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(quiet_text_btn(
                    "bot-routine-form-cancel",
                    "取消",
                    t.text_muted,
                    t,
                    |s| s.bots.reset_routine_draft(),
                ))
                .child(pill_primary_btn(
                    "bot-routine-form-save",
                    if draft.submitting {
                        "保存中…"
                    } else if draft.editing_id.is_some() {
                        "保存修改"
                    } else {
                        "保存例程"
                    },
                    t,
                    |s| s.submit_bot_routine(),
                )),
        );
        routines_body = routines_body
            .child(form)
            .child(hairline(t.hairline).w_full());
    }

    if routines.is_empty() {
        routines_body = routines_body.child(
            el().w_full().px(14.0).py(14.0).child(
                text("暂无定时例程，点击「新建例程」创建主机定时例程。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, rtn) in routines.iter().enumerate() {
            if idx > 0 {
                routines_body = routines_body.child(hairline(t.hairline).w_full());
            }
            let rid_toggle = rtn.id.clone();
            let next_enabled = !rtn.enabled;
            let rid_run = rtn.id.clone();
            let rid_del = rtn.id.clone();
            let rtn_for_edit = rtn.clone();
            let sched_str = rtn.schedule_spec.as_deref().unwrap_or("手动");
            let next_str = rtn
                .next_run_at
                .as_deref()
                .map(|n| format!(" · 下次 {}", format_short_bot_time(n)))
                .unwrap_or_default();
            let rid_key = rtn.id.0.as_str();

            let mut item_col = col()
                .key(format!("bot-routine-row-{rid_key}"))
                .w_full()
                .px(14.0)
                .py(11.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(rtn.name.clone())
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(
                            Switch::new(rtn.enabled)
                                .flat()
                                .label("启停例程")
                                .hide_label()
                                .on_toggle(move |s: &mut DesktopState| {
                                    s.toggle_bot_routine(rid_toggle.clone(), next_enabled);
                                })
                                .build(&t.kit)
                                .key(format!("bot-routine-toggle-{rid_key}")),
                        ),
                )
                .child(
                    text(format!("{sched_str}{next_str}"))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                );

            if let Some(cmd) = rtn.precheck_cmd.as_deref().filter(|s| !s.is_empty()) {
                item_col = item_col.child(
                    text(format!("预检：{cmd}"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
            if let Some(reason) = rtn.auto_paused_reason.as_deref() {
                item_col = item_col.child(
                    text(format!("已自动熔断暂停：{reason}"))
                        .font(t.ty_small)
                        .color(t.danger)
                        .wrap(),
                );
            }

            let confirming_del = state
                .bots
                .confirm_delete_routine
                .as_ref()
                .is_some_and(|(h, b, r, _)| h == &bot.host_id && b == &bot.id && r == &rtn.id);
            let hid_del = bot.host_id.clone();
            let bid_del = bot.id.clone();
            let rname_del = rtn.name.clone();
            let rid_del_confirm = rid_del.clone();

            let mut actions_row = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(pill_secondary_btn(
                    format!("bot-routine-run-{rid_key}"),
                    "立即运行",
                    Some(&icons::PLAY),
                    false,
                    t,
                    move |s| s.run_bot_routine_now(rid_run.clone()),
                ))
                .child(el().grow(1.0));
            if confirming_del {
                actions_row = actions_row
                    .child(text("确认删除？").font(t.ty_small).color(t.danger).nowrap())
                    .child(quiet_text_btn(
                        format!("bot-routine-del-cancel-{rid_key}"),
                        "取消",
                        t.text_secondary,
                        t,
                        |s| s.bots.confirm_delete_routine = None,
                    ))
                    .child(quiet_text_btn(
                        format!("bot-routine-del-confirm-{rid_key}"),
                        "确认",
                        t.danger,
                        t,
                        move |s| {
                            s.bots.confirm_delete_routine = None;
                            s.delete_bot_routine(rid_del_confirm.clone());
                        },
                    ));
            } else {
                actions_row = actions_row
                    .child(quiet_text_btn(
                        format!("bot-routine-edit-{rid_key}"),
                        "编辑",
                        t.text_secondary,
                        t,
                        move |s| s.edit_bot_routine(&rtn_for_edit),
                    ))
                    .child(quiet_text_btn(
                        format!("bot-routine-del-{rid_key}"),
                        "删除",
                        t.danger,
                        t,
                        move |s| {
                            s.bots.confirm_delete_routine = Some((
                                hid_del.clone(),
                                bid_del.clone(),
                                rid_del.clone(),
                                rname_del.clone(),
                            ));
                        },
                    ));
            }
            item_col = item_col.child(actions_row);
            routines_body = routines_body.child(item_col);
        }
    }
    let routines_group =
        settings_group_section("定时例程", Some(toggle_form_btn), routines_body, t);

    // Recent execution ledger (macOS bordered card).
    let mut runs_body = col().w_full();

    if runs.is_empty() {
        runs_body = runs_body.child(
            el().w_full()
                .px(14.0)
                .py(12.0)
                .child(text("暂无执行记录").font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for (idx, run) in runs.iter().take(12).enumerate() {
            if idx > 0 {
                runs_body = runs_body.child(hairline(t.hairline).w_full());
            }
            let (status_label, status_col) = routine_run_status_meta(run.status, t);
            let ts = format_short_bot_time(&run.started_at);
            let summary = run.summary.as_deref().unwrap_or("—");
            runs_body = runs_body.child(
                col()
                    .key(format!("bot-routine-run-row-{}", run.id.0))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .gap(3.0)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().px(6.0)
                                    .py(1.5)
                                    .radius(5.0)
                                    .fill(status_col.alpha(if t.dark { 0.18 } else { 0.12 }))
                                    .child(text(status_label).font(t.ty_small).color(status_col)),
                            )
                            .child(el().grow(1.0))
                            .child(text(ts).font(t.ty_small).color(t.text_muted)),
                    )
                    .child(
                        text(summary.to_owned())
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );
        }
    }
    let runs_group =
        settings_group_section("最近执行记录", None, runs_body, t).key("bot-routine-runs-group");

    col()
        .key("bot-subpage-routines")
        .w_full()
        .gap(16.0)
        .child(routines_group)
        .child(runs_group)
}

fn item_status_meta(status: BotItemStatus, t: &PigcodeTheme) -> (&'static str, Color) {
    match status {
        BotItemStatus::NeedsYou => ("待处理", t.warning),
        BotItemStatus::Working => ("进行中", t.primary_bg),
        BotItemStatus::Waiting => ("等待中", t.text_secondary),
        BotItemStatus::Planned => ("计划中", t.text_muted),
        BotItemStatus::Done => ("已完成", t.success),
        BotItemStatus::Canceled => ("已取消", t.text_muted),
    }
}

fn build_subpage_items(bot: &BotSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let filter_pill = build_inline_choice_pill(
        "bot-items-filter-pill",
        &[
            ("全部", BotItemFilter::All),
            ("待处理", BotItemFilter::NeedsYou),
            ("进行中", BotItemFilter::Active),
            ("已关闭", BotItemFilter::Closed),
        ],
        state.bots.item_filter,
        t,
        |s, f| s.bots.item_filter = f,
    );

    let now_ms = crate::state::now_unix_ms();
    let items: Vec<_> = state
        .store
        .bots()
        .items_for_bot(&bot.host_id, &bot.id)
        .into_iter()
        .filter(|item| match state.bots.item_filter {
            BotItemFilter::All => true,
            BotItemFilter::NeedsYou => {
                item.status == BotItemStatus::NeedsYou && !is_item_snoozed_at(item, now_ms)
            }
            BotItemFilter::Active => matches!(
                item.status,
                BotItemStatus::Planned | BotItemStatus::Working | BotItemStatus::Waiting
            ),
            BotItemFilter::Closed => {
                matches!(item.status, BotItemStatus::Done | BotItemStatus::Canceled)
            }
        })
        .collect();

    let mut body = col()
        .w_full()
        .child(el().w_full().px(14.0).py(10.0).child(filter_pill))
        .child(hairline(t.hairline).w_full());

    if items.is_empty() {
        body = body.child(
            el().w_full().px(14.0).py(14.0).child(
                text("当前筛选条件下暂无工作项")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, item) in items.into_iter().enumerate() {
            if idx > 0 {
                body = body.child(hairline(t.hairline).w_full());
            }
            let (st_label, st_col) = item_status_meta(item.status, t);
            let item_id_key = item.id.0.as_str();
            let mut item_col = col()
                .key(format!("bot-drawer-item-{item_id_key}"))
                .w_full()
                .px(14.0)
                .py(11.0)
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(format!("#{}", item.number))
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        )
                        .child(
                            text(item.title.clone())
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(
                            el().px(6.0)
                                .py(1.5)
                                .radius(5.0)
                                .fill(st_col.alpha(if t.dark { 0.18 } else { 0.12 }))
                                .child(text(st_label).font(t.ty_small).color(st_col)),
                        ),
                );
            if let Some(note) = item
                .close_note
                .as_deref()
                .or(item.wait_reason.as_deref())
                .filter(|s| !s.is_empty())
            {
                item_col = item_col.child(
                    text(note.to_owned())
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                );
            }
            if item.status == BotItemStatus::NeedsYou
                && let Some(q) = &item.question
                && !q.options.is_empty()
            {
                let rec = q.recommended_index.unwrap_or(0);
                let opt_text = q
                    .options
                    .get(rec as usize)
                    .cloned()
                    .unwrap_or_else(|| "确认推荐方案".into());
                let hid = item.host_id.clone();
                let iid = item.id.clone();
                let ver = item.version;
                item_col = item_col.child(row().pt(4.0).child(pill_primary_btn(
                    format!("bot-drawer-item-quick-{item_id_key}"),
                    opt_text,
                    t,
                    move |s| {
                        s.answer_bot_item(hid.clone(), iid.clone(), ver, Some(rec), None);
                    },
                )));
            }
            body = body.child(item_col);
        }
    }

    settings_group_section("工作项追踪", None, body, t).key("bot-subpage-items")
}

fn build_subpage_permissions(
    bot: &BotSummary,
    detail: Option<&BotDetail>,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let linked_ids = detail
        .map(|d| d.linked_project_ids.as_slice())
        .unwrap_or(&[]);
    let excluded = detail.map(|d| d.excluded_folders.as_slice()).unwrap_or(&[]);

    let host_projects: Vec<(ProjectId, String)> = state
        .projects
        .iter()
        .filter(|p| p.host_id == bot.host_id.0)
        .map(|p| (ProjectId(p.id.clone()), p.name.clone()))
        .collect();

    let mut proj_body = col().w_full();

    if host_projects.is_empty() {
        proj_body = proj_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text("当前主机暂无项目")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, (pid, pname)) in host_projects.into_iter().enumerate() {
            if idx > 0 {
                proj_body = proj_body.child(hairline(t.hairline).w_full());
            }
            let is_linked = linked_ids.contains(&pid);
            let pid_key = pid.0.clone();
            let pid_toggle = pid.clone();
            proj_body = proj_body.child(
                row()
                    .key(format!("bot-perm-proj-{pid_key}"))
                    .w_full()
                    .min_h(52.0)
                    .px(14.0)
                    .py(10.0)
                    .gap(12.0)
                    .center_y()
                    .child(icon(&icons::FOLDER, 14.0).color(t.text_secondary))
                    .child(
                        text(pname)
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0),
                    )
                    .child(
                        Switch::new(is_linked)
                            .flat()
                            .label("关联项目")
                            .hide_label()
                            .on_toggle(move |s: &mut DesktopState| {
                                s.toggle_bot_linked_project(pid_toggle.clone());
                            })
                            .build(&t.kit),
                    ),
            );
        }
    }
    let proj_group =
        settings_group_section("关联项目", None, proj_body, t).key("bot-subpage-linked-projects");

    let mut excl_body = col().w_full();

    if excluded.is_empty() {
        excl_body = excl_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text("未配置排除路径，可添加如 `.env`、`secrets/` 或敏感绝对路径。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, folder) in excluded.iter().enumerate() {
            if idx > 0 {
                excl_body = excl_body.child(hairline(t.hairline).w_full());
            }
            excl_body = excl_body.child(
                row()
                    .key(format!("bot-excl-row-{folder}"))
                    .w_full()
                    .min_h(48.0)
                    .px(14.0)
                    .py(10.0)
                    .gap(12.0)
                    .center_y()
                    .child(
                        text(folder.clone())
                            .font(t.ty_cv_mono)
                            .color(t.text_primary)
                            .truncate()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    )
                    .child(quiet_text_btn(
                        format!("bot-excl-rm-{folder}"),
                        "移除",
                        t.danger,
                        t,
                        move |s| s.remove_bot_excluded_folder(idx),
                    )),
            );
        }
    }

    excl_body = excl_body.child(hairline(t.hairline).w_full()).child(
        row()
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(8.0)
            .center_y()
            .child(settings_field_input(
                None,
                10.0,
                &state.bots.excluded_folder_edit,
                "新增排除目录",
                "例如：.env 或 secrets/",
                t,
                |s| &mut s.bots.excluded_folder_edit,
            ))
            .child(pill_secondary_btn(
                "bot-excl-add-btn",
                "添加",
                None,
                false,
                t,
                |s| s.add_bot_excluded_folder(),
            )),
    );
    let excl_group = settings_group_section("排除目录（始终拒绝）", None, excl_body, t)
        .key("bot-subpage-excluded-folders");

    col()
        .key("bot-subpage-permissions")
        .w_full()
        .gap(16.0)
        .child(proj_group)
        .child(excl_group)
}

fn build_subpage_policies(detail: Option<&BotDetail>, t: &PigcodeTheme) -> El {
    let ext_policy = detail.map_or(BotExternalActionPolicy::Ask, |d| d.external_action_policy);
    let unatt_policy = detail.map_or(BotUnattendedPolicy::ParkNeedsYou, |d| d.unattended_policy);
    let wt_mode = detail.map_or(BotCodeWorktreeMode::Auto, |d| d.code_task_worktree_mode);
    let max_tasks = detail.map_or(4, |d| d.max_concurrent_tasks);
    let notify = detail.map(|d| d.notify_policy.clone()).unwrap_or_default();

    let ext_pill = build_inline_choice_pill(
        "bot-policy-external-pill",
        &[
            ("询问", BotExternalActionPolicy::Ask),
            ("自动", BotExternalActionPolicy::Auto),
        ],
        ext_policy,
        t,
        |s, val| {
            // P1 #23: Require confirmation modal before widening `external_action_policy -> Auto`.
            s.request_bot_external_action_policy(val);
        },
    );

    let unatt_pill = build_inline_choice_pill(
        "bot-policy-unattended-pill",
        &[
            ("待处理卡片", BotUnattendedPolicy::ParkNeedsYou),
            ("拒绝", BotUnattendedPolicy::FailClosed),
            ("自动", BotUnattendedPolicy::Auto),
        ],
        unatt_policy,
        t,
        |s, val| {
            // P1 #23: Require confirmation modal before widening `unattended_policy -> Auto`.
            s.request_bot_unattended_policy(val);
        },
    );

    let wt_pill = build_inline_choice_pill(
        "bot-policy-worktree-pill",
        &[
            ("自动隔离", BotCodeWorktreeMode::Auto),
            ("共享", BotCodeWorktreeMode::Shared),
        ],
        wt_mode,
        t,
        |s, val| {
            s.update_bot_policy_patch(|params, det| {
                params.code_task_worktree_mode = Some(val);
                det.code_task_worktree_mode = val;
            });
        },
    );

    let stepper = row()
        .gap(6.0)
        .center_y()
        .child(instant_interactive(
            el().key("bot-policy-conc-dec")
                .role("button")
                .label("减少并发上限")
                .cursor(t.interactive_cursor())
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .fill(t.settings_control_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    let next = max_tasks.saturating_sub(1).max(1);
                    if next == max_tasks {
                        return;
                    }
                    s.update_bot_policy_patch(|params, det| {
                        params.max_concurrent_tasks = Some(next);
                        det.max_concurrent_tasks = next;
                    });
                })
                .child(icon(&icons::MINUS, 12.0).color(t.text_primary)),
        ))
        .child(
            el().min_w(28.0).center().child(
                text(max_tasks.to_string())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            ),
        )
        .child(instant_interactive(
            el().key("bot-policy-conc-inc")
                .role("button")
                .label("增加并发上限")
                .cursor(t.interactive_cursor())
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .fill(t.settings_control_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    let next = (max_tasks + 1).min(16);
                    if next == max_tasks {
                        return;
                    }
                    s.update_bot_policy_patch(|params, det| {
                        params.max_concurrent_tasks = Some(next);
                        det.max_concurrent_tasks = next;
                    });
                })
                .child(icon(&icons::PLUS, 12.0).color(t.text_primary)),
        ));

    let execution_body = col()
        .w_full()
        .child(
            col()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(8.0)
                .child(
                    text("外部高危动作")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(ext_pill),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(8.0)
                .child(
                    text("无人值守审批策略")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(unatt_pill),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(8.0)
                .child(
                    text("代码任务 Worktree")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(wt_pill),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(16.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("最大并发侧线程")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(
                            text("1–16 个并行任务")
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                )
                .child(stepper),
        );
    let execution_group = settings_group_section("执行与安全门禁", None, execution_body, t);

    let n_needs = notify.needs_you;
    let n_fail = notify.failures;
    let n_done = notify.task_complete;
    let notify_body = col()
        .w_full()
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(14.0)
                .py(10.0)
                .gap(16.0)
                .center_y()
                .child(
                    text("待处理提醒 (Needs you)")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    Switch::new(n_needs)
                        .flat()
                        .label("待处理提醒")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.update_bot_policy_patch(|params, det| {
                                det.notify_policy.needs_you = !det.notify_policy.needs_you;
                                params.notify_policy = Some(det.notify_policy.clone());
                            });
                        })
                        .build(&t.kit),
                ),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(14.0)
                .py(10.0)
                .gap(16.0)
                .center_y()
                .child(
                    text("失败提醒")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    Switch::new(n_fail)
                        .flat()
                        .label("失败提醒")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.update_bot_policy_patch(|params, det| {
                                det.notify_policy.failures = !det.notify_policy.failures;
                                params.notify_policy = Some(det.notify_policy.clone());
                            });
                        })
                        .build(&t.kit),
                ),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .min_h(52.0)
                .px(14.0)
                .py(10.0)
                .gap(16.0)
                .center_y()
                .child(
                    text("任务完成提醒")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    Switch::new(n_done)
                        .flat()
                        .label("任务完成提醒")
                        .hide_label()
                        .on_toggle(|s: &mut DesktopState| {
                            s.update_bot_policy_patch(|params, det| {
                                det.notify_policy.task_complete = !det.notify_policy.task_complete;
                                params.notify_policy = Some(det.notify_policy.clone());
                            });
                        })
                        .build(&t.kit),
                ),
        );
    let notify_group = settings_group_section(
        "通知策略",
        Some(icon(&icons::BELL, 13.5).color(t.text_muted)),
        notify_body,
        t,
    );

    col()
        .key("bot-subpage-policies")
        .w_full()
        .gap(16.0)
        .child(execution_group)
        .child(notify_group)
}

fn mount_avatar_editor_popover(bot: &BotSummary, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(scrim::<DesktopState>("bot-avatar-editor-scrim", |s| {
        s.bots.avatar_popover_open = false;
    }));

    let current_hex = bot
        .avatar
        .accent_hex
        .as_deref()
        .unwrap_or(BOT_AVATAR_COLORS[0]);
    let mut color_dots = row().gap(8.0).center_y();
    for (idx, &hex) in BOT_AVATAR_COLORS.iter().enumerate() {
        let active = current_hex.eq_ignore_ascii_case(hex);
        let (r, g, b) = parse_hex_rgb(hex).unwrap_or((0xE0, 0x52, 0x52));
        let hex_owned = hex.to_owned();
        color_dots = color_dots.child(instant_interactive(
            el().key(format!("bot-drawer-color-{idx}"))
                .role("button")
                .label(format!("切换颜色 {hex}"))
                .cursor(t.interactive_cursor())
                .size(22.0, 22.0)
                .radius(11.0)
                .border(
                    if active { 1.5 } else { 0.0 },
                    if active {
                        t.text_primary
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .center()
                .on_press(move |s: &mut DesktopState| s.set_bot_avatar_color(hex_owned.clone()))
                .child(el().size(14.0, 14.0).radius(7.0).fill(hex_rgb(r, g, b))),
        ));
    }

    let current_emoji = bot
        .avatar
        .emoji
        .as_deref()
        .or(bot.avatar.glyph.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let default_emoji_active = current_emoji.is_none();
    let mut default_emoji_btn = el()
        .key("bot-drawer-emoji-default")
        .role("button")
        .label("默认机器人图标")
        .cursor(t.interactive_cursor())
        .size(28.0, 28.0)
        .radius(8.0)
        .center()
        .fill(if default_emoji_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.set_bot_avatar_emoji(None))
        .child(icon(&icons::BOT, 14.0).color(if default_emoji_active {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !default_emoji_active {
        default_emoji_btn = default_emoji_btn.hover(t.hover).press(t.selected);
    }

    let mut emoji_row = row()
        .key("bot-drawer-emoji-picker")
        .gap(4.0)
        .center_y()
        .child(instant_interactive(default_emoji_btn));
    for (idx, &em) in BOT_AVATAR_EMOJIS.iter().enumerate() {
        let active = current_emoji == Some(em);
        let em_owned = em.to_owned();
        let mut pill = el()
            .key(format!("bot-drawer-emoji-{idx}"))
            .role("button")
            .label(format!("切换图标 {em}"))
            .cursor(t.interactive_cursor())
            .size(28.0, 28.0)
            .radius(8.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| s.set_bot_avatar_emoji(Some(em_owned.clone())))
            .child(text(em).font(t.ty_ui).color(if active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        emoji_row = emoji_row.child(instant_interactive(pill));
    }

    let body = col()
        .padding(12.0)
        .gap(10.0)
        .child(text("头像主题色").font(t.ty_small).color(t.text_muted))
        .child(color_dots)
        .child(hairline(t.hairline).w_full())
        .child(text("头像图标").font(t.ty_small).color(t.text_muted))
        .child(emoji_row);

    let surface = popover::raised(&t.kit, body, 12.0)
        .key("bot-avatar-editor-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-drawer-avatar-edit-btn",
        Placement::Bottom,
        8.0,
    ));
}

fn mount_chat_color_popover(bot: &BotSummary, t: &PigcodeTheme, layer: &mut Vec<El>) {
    layer.push(scrim::<DesktopState>("bot-chat-color-scrim", |s| {
        s.bots.chat_color_popover_open = false;
    }));

    let current = bot.avatar.chat_color_hex.as_deref();
    let mut menu = col().w(188.0).padding(6.0).gap(2.0);

    let none_active = current.is_none();
    let mut none_opt = row()
        .key("bot-chat-color-none")
        .role("button")
        .cursor(t.interactive_cursor())
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(if none_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| s.set_bot_chat_color(None))
        .child(
            el().size(12.0, 12.0)
                .radius(6.0)
                .border(1.0, t.text_muted.alpha(0.6)),
        )
        .child(
            text("无（默认中性）")
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.0),
        );
    if none_active {
        none_opt = none_opt.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
    } else {
        none_opt = none_opt.hover(t.hover).press(t.selected);
    }
    menu = menu.child(instant_interactive(none_opt));

    for (idx, &(name, hex)) in BOT_CHAT_COLORS.iter().enumerate() {
        let active = current.is_some_and(|c| c.eq_ignore_ascii_case(hex));
        let (r, g, b) = parse_hex_rgb(hex).unwrap_or((0xE0, 0x52, 0x52));
        let hex_owned = hex.to_owned();
        let mut opt = row()
            .key(format!("bot-chat-color-opt-{idx}"))
            .role("button")
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| s.set_bot_chat_color(Some(hex_owned.clone())))
            .child(el().size(12.0, 12.0).radius(6.0).fill(hex_rgb(r, g, b)))
            .child(
                text(name)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
            );
        if active {
            opt = opt.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
        } else {
            opt = opt.hover(t.hover).press(t.selected);
        }
        menu = menu.child(instant_interactive(opt));
    }

    let surface = popover::raised(&t.kit, menu, 10.0)
        .key("bot-chat-color-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "bot-drawer-chat-color-trigger",
        Placement::BottomEnd,
        6.0,
    ));
}

fn build_subpage_skills(bot: &BotSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let q = state
        .bots
        .skills_search_edit
        .text
        .trim()
        .to_ascii_lowercase();
    let enabled_set = state
        .bots
        .enabled_skill_ids_by_bot
        .get(&(bot.host_id.clone(), bot.id.clone()));

    let pending_skill_proposals: Vec<_> = state
        .store
        .bots()
        .learnings_for_bot(&bot.host_id, &bot.id)
        .iter()
        .filter(|p| {
            p.status == BotLearningStatus::Pending
                && matches!(
                    p.kind,
                    BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate
                )
        })
        .collect();
    let bot_skills = state.store.bots().skills_for_bot(&bot.host_id, &bot.id);

    let filtered: Vec<_> = state
        .global_skills_for_host(&bot.host_id)
        .iter()
        .filter(|sk| {
            q.is_empty()
                || sk.name.to_ascii_lowercase().contains(&q)
                || sk.description.to_ascii_lowercase().contains(&q)
        })
        .collect();

    let reviewing = state
        .bots
        .learning_reviewing
        .contains(&(bot.host_id.clone(), bot.id.clone()));
    let distill_btn = if reviewing {
        el().key("bot-skill-review-btn")
            .h(32.0)
            .px(12.0)
            .radius(16.0)
            .center()
            .fill(t.settings_badge_bg)
            .child(text("提炼中…").font(t.ty_caption).color(t.text_muted))
    } else {
        pill_secondary_btn(
            "bot-skill-review-btn",
            "提炼技能",
            Some(&icons::SPARK),
            false,
            t,
            |s| s.review_bot_learnings(true),
        )
    };

    let mut page = col().key("bot-subpage-skills").w_full().gap(16.0);

    // 1. Pending skill distillation drafts (when present).
    if !pending_skill_proposals.is_empty() {
        let mut draft_body = col().w_full();
        for (idx, prop) in pending_skill_proposals.into_iter().enumerate() {
            if idx > 0 {
                draft_body = draft_body.child(hairline(t.hairline).w_full());
            }
            let pid_approve = prop.id.clone();
            let pid_reject = prop.id.clone();
            let busy = state
                .bots
                .deciding_learning_ids
                .contains(&(bot.host_id.clone(), prop.id.clone()));
            let slug_label = prop
                .skill_slug
                .as_deref()
                .map(|s| format!("${s}"))
                .unwrap_or_else(|| prop.target_doc.clone());
            let mut action_row = row()
                .w_full()
                .min_h(32.0)
                .justify_end()
                .gap(10.0)
                .center_y();
            if busy {
                action_row =
                    action_row.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
            } else {
                action_row = action_row
                    .child(quiet_text_btn(
                        format!("bot-skill-draft-reject-{}", prop.id.0),
                        "拒绝",
                        t.danger,
                        t,
                        move |s| s.decide_bot_learning(pid_reject.clone(), false, true),
                    ))
                    .child(pill_secondary_btn(
                        format!("bot-skill-draft-approve-{}", prop.id.0),
                        "生成 SKILL.md",
                        Some(&icons::CHECK),
                        false,
                        t,
                        move |s| s.decide_bot_learning(pid_approve.clone(), true, false),
                    ));
            }
            draft_body = draft_body.child(
                col()
                    .key(format!("bot-skill-draft-{}", prop.id.0))
                    .w_full()
                    .px(14.0)
                    .py(11.0)
                    .gap(6.0)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(learning_kind_label(prop.kind))
                                    .font(t.ty_small)
                                    .color(t.text_secondary),
                            )
                            .child(
                                text(slug_label)
                                    .font(t.ty_cv_mono)
                                    .color(t.text_muted)
                                    .truncate()
                                    .grow(1.0),
                            ),
                    )
                    .child(
                        text(prop.title.clone())
                            .font(t.ty_ui_medium)
                            .color(t.text_primary)
                            .wrap(),
                    )
                    .children((!prop.summary.trim().is_empty()).then(|| {
                        text(prop.summary.clone())
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap()
                    }))
                    .children((!prop.proposed_text.trim().is_empty()).then(|| {
                        col()
                            .w_full()
                            .px(10.0)
                            .py(8.0)
                            .radius(8.0)
                            .fill(t.cv_code_block_bg)
                            .child(
                                text(prop.proposed_text.clone())
                                    .font(t.ty_cv_mono)
                                    .color(t.text_primary)
                                    .wrap(),
                            )
                    }))
                    .child(action_row),
            );
        }
        page = page.child(
            settings_group_section("待审核技能草案", None, draft_body, t)
                .key("bot-skills-pending-group"),
        );
    }

    // 2. Bot-scoped learned skills (`<bot_home>/skills/<slug>/SKILL.md`).
    let mut learned_body = col().w_full();
    if bot_skills.is_empty() {
        learned_body = learned_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text("尚未沉淀 Bot 专属技能。对话中跑通的多步骤流程可通过右上角「提炼技能」生成 SKILL.md。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, bsk) in bot_skills.iter().enumerate() {
            if idx > 0 {
                learned_body = learned_body.child(hairline(t.hairline).w_full());
            }
            let bsk_insert = bsk.clone();
            let slug_expand = bsk.slug.clone();
            let slug_del = bsk.slug.clone();
            let slug_confirm = bsk.slug.clone();
            let expanded = state.bots.expanded_bot_skill_slugs.contains(&(
                bot.host_id.clone(),
                bot.id.clone(),
                bsk.slug.clone(),
            ));
            let confirming_del = state.bots.confirm_delete_skill.as_ref()
                == Some(&(bot.host_id.clone(), bot.id.clone(), bsk.slug.clone()));
            let mut skill_col = col()
                .key(format!("bot-home-skill-{}", bsk.slug))
                .w_full()
                .px(14.0)
                .py(11.0)
                .gap(6.0)
                .child(
                    col()
                        .w_full()
                        .gap(3.0)
                        .child(
                            row()
                                .w_full()
                                .gap(6.0)
                                .center_y()
                                .child(
                                    text(format!("${}", bsk.slug))
                                        .font(t.ty_ui_medium)
                                        .color(t.text_primary)
                                        .truncate()
                                        .grow(1.0)
                                        .shrink()
                                        .min_w(0.0),
                                )
                                .child(
                                    text(format!("v{}", bsk.revision))
                                        .font(t.ty_small)
                                        .color(t.text_muted),
                                ),
                        )
                        .children((!bsk.description.trim().is_empty()).then(|| {
                            text(bsk.description.clone())
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap()
                        })),
                );
            if expanded && !bsk.instructions.trim().is_empty() {
                skill_col = skill_col.child(
                    col()
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(t.cv_code_block_bg)
                        .child(
                            text(bsk.instructions.clone())
                                .font(t.ty_cv_mono)
                                .color(t.text_primary)
                                .wrap(),
                        ),
                );
            }
            if confirming_del {
                skill_col = skill_col.child(
                    row()
                        .key(format!("bot-home-skill-del-confirm-{}", bsk.slug))
                        .w_full()
                        .py(4.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(format!("确认删除专属技能 ${}？", bsk.slug))
                                .font(t.ty_caption)
                                .color(t.danger)
                                .grow(1.0)
                                .wrap(),
                        )
                        .child(quiet_text_btn(
                            format!("bot-home-skill-del-cancel-{}", bsk.slug),
                            "取消",
                            t.text_muted,
                            t,
                            |s| s.bots.confirm_delete_skill = None,
                        ))
                        .child(quiet_text_btn(
                            format!("bot-home-skill-del-ok-{}", bsk.slug),
                            "确认删除",
                            t.danger,
                            t,
                            move |s| s.delete_bot_skill(slug_confirm.clone()),
                        )),
                );
            } else {
                skill_col = skill_col.child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(10.0)
                        .center_y()
                        .child(quiet_text_btn(
                            format!("bot-home-skill-del-{}", bsk.slug),
                            "删除",
                            t.danger,
                            t,
                            move |s| s.request_delete_bot_skill(slug_del.clone()),
                        ))
                        .child(quiet_text_btn(
                            format!("bot-home-skill-preview-{}", bsk.slug),
                            if expanded { "收起" } else { "预览" },
                            t.text_secondary,
                            t,
                            move |s| s.toggle_bot_skill_expanded(slug_expand.clone()),
                        ))
                        .child(pill_secondary_btn(
                            format!("bot-home-skill-insert-{}", bsk.slug),
                            "插入",
                            None,
                            false,
                            t,
                            move |s| s.attach_bot_home_skill_to_composer(&bsk_insert),
                        )),
                );
            }
            learned_body = learned_body.child(skill_col);
        }
    }
    page = page.child(
        settings_group_section("Bot 专属技能", Some(distill_btn), learned_body, t)
            .key("bot-skills-learned-group"),
    );

    // 3. Global skills catalog (search + toggle).
    let mut global_body = col()
        .w_full()
        .child(
            col()
                .w_full()
                .px(14.0)
                .py(11.0)
                .gap(8.0)
                .child(
                    text("本次会话启用后会自动附加到该 Bot 的新对话，也可点击「插入」单次挂载到输入框。")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                )
                .child(bot_col_field_input(
                    10.0,
                    &state.bots.skills_search_edit,
                    "搜索技能",
                    "搜索可用技能…",
                    t,
                    |s| &mut s.bots.skills_search_edit,
                )),
        )
        .child(hairline(t.hairline).w_full());

    if filtered.is_empty() {
        global_body = global_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text("当前暂无匹配的全局技能，可在左侧「设置 → Skills」中导入或创建。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, sk) in filtered.into_iter().enumerate() {
            if idx > 0 {
                global_body = global_body.child(hairline(t.hairline).w_full());
            }
            let enabled = enabled_set.is_some_and(|s| s.contains(&sk.id));
            let sid_toggle = sk.id.clone();
            let sk_insert = sk.clone();
            global_body = global_body.child(
                row()
                    .key(format!("bot-drawer-skill-{}", sk.id))
                    .w_full()
                    .min_h(54.0)
                    .px(14.0)
                    .py(10.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(format!("${}", sk.name))
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .children((!sk.description.trim().is_empty()).then(|| {
                                text(sk.description.clone())
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .truncate()
                            })),
                    )
                    .child(quiet_text_btn(
                        format!("bot-drawer-skill-insert-{}", sk.id),
                        "插入",
                        t.text_secondary,
                        t,
                        move |s| s.attach_bot_composer_skill(&sk_insert),
                    ))
                    .child(
                        Switch::new(enabled)
                            .flat()
                            .label("默认启用技能")
                            .hide_label()
                            .on_toggle(move |s: &mut DesktopState| {
                                s.toggle_bot_enabled_skill(sid_toggle.clone());
                            })
                            .build(&t.kit),
                    ),
            );
        }
    }

    page.child(
        settings_group_section("全局技能库", None, global_body, t).key("bot-skills-global-group"),
    )
}

fn connector_kind_label(kind: BotConnectorKind) -> &'static str {
    match kind {
        BotConnectorKind::Webhook => "Webhook",
        BotConnectorKind::Telegram => "Telegram",
        BotConnectorKind::Feishu => "飞书",
        BotConnectorKind::Slack => "Slack",
        BotConnectorKind::Discord => "Discord",
        BotConnectorKind::McpChannel => "MCP 插件",
    }
}

fn connector_transport_label(transport: BotConnectorTransport) -> &'static str {
    match transport {
        BotConnectorTransport::Outbound => "出站长连接",
        BotConnectorTransport::Webhook => "Webhook",
        BotConnectorTransport::McpPlugin => "MCP 推送",
    }
}

fn connector_connection_state_meta(
    state: BotConnectorConnectionState,
    t: &PigcodeTheme,
) -> (&'static str, Color) {
    match state {
        BotConnectorConnectionState::Idle => ("待机", t.text_muted),
        BotConnectorConnectionState::Connecting => ("连接中…", t.warning),
        BotConnectorConnectionState::Connected => ("已连接", t.success),
        BotConnectorConnectionState::Error => ("连接异常", t.danger),
        BotConnectorConnectionState::Stopped => ("已停止", t.text_muted),
    }
}

fn connector_event_status_meta(
    status: BotConnectorEventStatus,
    t: &PigcodeTheme,
) -> (&'static str, Color) {
    match status {
        BotConnectorEventStatus::Accepted => ("已接入", t.success),
        BotConnectorEventStatus::Delivered => ("已送达", t.success),
        BotConnectorEventStatus::ParkedNeedsYou => ("待审批拦截", t.warning),
        BotConnectorEventStatus::SkippedDuplicate => ("去重跳过", t.text_muted),
        BotConnectorEventStatus::SkippedPaused => ("暂停跳过", t.text_muted),
        BotConnectorEventStatus::SkippedEstop => ("急停拦截", t.danger),
        BotConnectorEventStatus::RejectedSignature => ("验签失败", t.danger),
        BotConnectorEventStatus::RejectedSender => ("发送者未授权", t.danger),
        BotConnectorEventStatus::Failed => ("失败", t.danger),
    }
}

fn build_subpage_connectors(bot: &BotSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let connectors = state.store.bots().connectors_for_bot(&bot.host_id, &bot.id);
    let events = state
        .store
        .bots()
        .connector_events_for_bot(&bot.host_id, &bot.id);
    let pending_pairings = state
        .store
        .bots()
        .pending_pairings_for_bot(&bot.host_id, &bot.id);
    let draft = &state.bots.connector_draft;

    let toggle_btn = pill_secondary_btn(
        "bot-connector-new-btn",
        if draft.open {
            "收起"
        } else {
            "添加连接器"
        },
        if draft.open { None } else { Some(&icons::PLUS) },
        draft.open,
        t,
        |s| {
            if s.bots.connector_draft.open {
                s.bots.reset_connector_draft();
            } else {
                s.bots.open_new_connector_draft();
            }
        },
    );

    let mut connectors_body = col().w_full();

    if draft.open {
        let mut kind_row = row()
            .key("bot-connector-kind-pill")
            .w_full()
            .gap(4.0)
            .flex_wrap();
        for (idx, (label, kind)) in [
            ("飞书", BotConnectorKind::Feishu),
            ("Telegram", BotConnectorKind::Telegram),
            ("Slack", BotConnectorKind::Slack),
            ("Discord", BotConnectorKind::Discord),
            ("Webhook", BotConnectorKind::Webhook),
            ("MCP 插件", BotConnectorKind::McpChannel),
        ]
        .into_iter()
        .enumerate()
        {
            let active = draft.kind == kind;
            let mut pill = el()
                .key(format!("bot-connector-kind-{idx}"))
                .role("button")
                .label(label)
                .cursor(t.interactive_cursor())
                .h(28.0)
                .px(9.0)
                .radius(8.0)
                .center()
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.bots.connector_draft.set_kind(kind);
                })
                .child(text(label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                pill = pill.hover(t.hover).press(t.selected);
            }
            kind_row = kind_row.child(instant_interactive(pill));
        }

        let labeled_field = |key: &'static str, caption: &'static str, input: El| {
            col()
                .key(key)
                .w_full()
                .gap(4.0)
                .child(text(caption).font(t.ty_caption).color(t.text_muted))
                .child(input)
        };
        let clearable_secret_header =
            |caption: &'static str,
             has_existing: bool,
             clearing: bool,
             clear_key: &'static str,
             on_toggle: fn(&mut DesktopState)| {
                let mut hdr = row().w_full().gap(6.0).center_y().child(
                    text(caption)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                );
                if has_existing {
                    hdr = hdr.child(quiet_text_btn(
                        clear_key,
                        if clearing {
                            "将清除（取消）"
                        } else {
                            "清除已存"
                        },
                        if clearing { t.danger } else { t.text_muted },
                        t,
                        on_toggle,
                    ));
                }
                hdr
            };

        let editing = draft.editing_id.is_some();
        let supports_outbound = matches!(
            draft.kind,
            BotConnectorKind::Feishu
                | BotConnectorKind::Telegram
                | BotConnectorKind::Slack
                | BotConnectorKind::Discord
        );
        let is_outbound = draft.transport == BotConnectorTransport::Outbound;
        let is_mcp = draft.kind == BotConnectorKind::McpChannel
            || draft.transport == BotConnectorTransport::McpPlugin;

        let mut form = col()
            .key("bot-connector-create-form")
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(10.0)
            .children(editing.then(|| {
                text("正在原地编辑连接器：未填写的密钥保持不变，可点击右侧「清除已存」主动移除。")
                    .key("bot-conn-form-edit-hint")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap()
            }))
            .child(
                col()
                    .key("bot-conn-form-kind")
                    .w_full()
                    .gap(4.0)
                    .child(text("渠道类型").font(t.ty_caption).color(t.text_muted))
                    .child(kind_row),
            );

        if supports_outbound {
            let transport_pill = build_inline_choice_pill(
                "bot-connector-transport-pill",
                &[
                    ("出站长连接", BotConnectorTransport::Outbound),
                    ("Webhook 回调", BotConnectorTransport::Webhook),
                ],
                draft.transport,
                t,
                |s, tr| s.bots.connector_draft.set_transport(tr),
            );
            form = form.child(
                col()
                    .key("bot-conn-form-transport")
                    .w_full()
                    .gap(4.0)
                    .child(
                        text("接入方式（出站无需公网端口）")
                            .font(t.ty_caption)
                            .color(t.text_muted),
                    )
                    .child(transport_pill),
            );
        }

        form = form.child(labeled_field(
            "bot-conn-form-name",
            "连接器名称",
            bot_col_field_input(
                10.0,
                &draft.name_edit,
                "连接器名称",
                "例如：飞书研发群 / Telegram 个人助手",
                t,
                |s| &mut s.bots.connector_draft.name_edit,
            ),
        ));

        if is_mcp {
            form = form
                .child(labeled_field(
                    "bot-conn-form-mcp-cmd",
                    "MCP 通道插件命令",
                    bot_col_field_input(
                        10.0,
                        &draft.mcp_command_edit,
                        "MCP 通道插件命令",
                        "例如：npx / python3 / /usr/local/bin/my-channel-mcp",
                        t,
                        |s| &mut s.bots.connector_draft.mcp_command_edit,
                    ),
                ))
                .child(labeled_field(
                    "bot-conn-form-mcp-args",
                    "启动参数（空格分隔，可选）",
                    bot_col_field_input(
                        10.0,
                        &draft.mcp_args_edit,
                        "启动参数",
                        "例如：-m my_channel_plugin --stdio",
                        t,
                        |s| &mut s.bots.connector_draft.mcp_args_edit,
                    ),
                ));
        } else if is_outbound {
            match draft.kind {
                BotConnectorKind::Feishu => {
                    form = form
                        .child(labeled_field(
                            "bot-conn-form-app-id",
                            "飞书 App ID",
                            bot_col_field_input(
                                10.0,
                                &draft.app_id_edit,
                                "飞书 App ID",
                                "cli_xxxxxxxxxxxxxxxx",
                                t,
                                |s| &mut s.bots.connector_draft.app_id_edit,
                            ),
                        ))
                        .child(
                            col()
                                .key("bot-conn-form-app-secret")
                                .w_full()
                                .gap(4.0)
                                .child(clearable_secret_header(
                                    "飞书 App Secret（加密存储）",
                                    editing && draft.existing_has_app_secret,
                                    draft.clear_app_secret,
                                    "bot-conn-clear-app-secret",
                                    |s| {
                                        s.bots.connector_draft.clear_app_secret =
                                            !s.bots.connector_draft.clear_app_secret
                                    },
                                ))
                                .child(bot_col_secret_input(
                                    10.0,
                                    &draft.app_secret_edit,
                                    "飞书 App Secret",
                                    if editing && draft.existing_has_app_secret {
                                        "已保存 · 留空保持不变"
                                    } else {
                                        "飞书开放平台应用凭证 App Secret"
                                    },
                                    t,
                                    |s| &mut s.bots.connector_draft.app_secret_edit,
                                )),
                        );
                }
                BotConnectorKind::Slack => {
                    form = form
                        .child(
                            col()
                                .key("bot-conn-form-app-token")
                                .w_full()
                                .gap(4.0)
                                .child(clearable_secret_header(
                                    "Slack App-Level Token (xapp-…，Socket Mode)",
                                    editing && draft.existing_has_app_token,
                                    draft.clear_app_token,
                                    "bot-conn-clear-app-token",
                                    |s| {
                                        s.bots.connector_draft.clear_app_token =
                                            !s.bots.connector_draft.clear_app_token
                                    },
                                ))
                                .child(bot_col_secret_input(
                                    10.0,
                                    &draft.app_token_edit,
                                    "Slack App-Level Token",
                                    if editing && draft.existing_has_app_token {
                                        "已保存 · 留空保持不变"
                                    } else {
                                        "xapp-1-…"
                                    },
                                    t,
                                    |s| &mut s.bots.connector_draft.app_token_edit,
                                )),
                        )
                        .child(
                            col()
                                .key("bot-conn-form-slack-bot-token")
                                .w_full()
                                .gap(4.0)
                                .child(clearable_secret_header(
                                    "Slack Bot Token (xoxb-…，加密存储)",
                                    editing && draft.existing_has_bot_token,
                                    draft.clear_bot_token,
                                    "bot-conn-clear-bot-token",
                                    |s| {
                                        s.bots.connector_draft.clear_bot_token =
                                            !s.bots.connector_draft.clear_bot_token
                                    },
                                ))
                                .child(bot_col_secret_input(
                                    10.0,
                                    &draft.bot_token_edit,
                                    "Slack Bot Token",
                                    if editing && draft.existing_has_bot_token {
                                        "已保存 · 留空保持不变"
                                    } else {
                                        "xoxb-…"
                                    },
                                    t,
                                    |s| &mut s.bots.connector_draft.bot_token_edit,
                                )),
                        );
                }
                BotConnectorKind::Telegram | BotConnectorKind::Discord => {
                    let placeholder = if draft.kind == BotConnectorKind::Telegram {
                        "123456789:AAH…（BotFather 获取）"
                    } else {
                        "Discord Bot Token（需开启 Message Content Intent）"
                    };
                    form = form.child(
                        col()
                            .key("bot-conn-form-outbound-bot-token")
                            .w_full()
                            .gap(4.0)
                            .child(clearable_secret_header(
                                "Bot Token（AES-GCM 加密存储）",
                                editing && draft.existing_has_bot_token,
                                draft.clear_bot_token,
                                "bot-conn-clear-bot-token",
                                |s| {
                                    s.bots.connector_draft.clear_bot_token =
                                        !s.bots.connector_draft.clear_bot_token
                                },
                            ))
                            .child(bot_col_secret_input(
                                10.0,
                                &draft.bot_token_edit,
                                "Bot Token",
                                if editing && draft.existing_has_bot_token {
                                    "已保存 · 留空保持不变"
                                } else {
                                    placeholder
                                },
                                t,
                                |s| &mut s.bots.connector_draft.bot_token_edit,
                            )),
                    );
                }
                _ => {}
            }
        } else {
            // Webhook mode (Generic HMAC Webhook or IM Webhook fallback)
            form = form
                .child(
                    col()
                        .key("bot-conn-form-outbound-url")
                        .w_full()
                        .gap(4.0)
                        .child(clearable_secret_header(
                            "出站 Webhook URL（可选，加密存储）",
                            editing && draft.existing_has_outbound_url,
                            draft.clear_outbound_url,
                            "bot-conn-clear-outbound-url",
                            |s| {
                                s.bots.connector_draft.clear_outbound_url =
                                    !s.bots.connector_draft.clear_outbound_url
                            },
                        ))
                        .child(bot_col_field_input(
                            10.0,
                            &draft.outbound_url_edit,
                            "出站 Webhook URL（可选）",
                            if editing && draft.existing_has_outbound_url {
                                "已保存 · 留空保持不变"
                            } else {
                                "https://hooks.example.com/…"
                            },
                            t,
                            |s| &mut s.bots.connector_draft.outbound_url_edit,
                        )),
                )
                .child(
                    col()
                        .key("bot-conn-form-signing-secret")
                        .w_full()
                        .gap(4.0)
                        .child(clearable_secret_header(
                            "入站验签密钥（AES-GCM 加密存储）",
                            editing && draft.existing_has_signing_secret,
                            draft.clear_signing_secret,
                            "bot-conn-clear-signing-secret",
                            |s| {
                                s.bots.connector_draft.clear_signing_secret =
                                    !s.bots.connector_draft.clear_signing_secret
                            },
                        ))
                        .child(bot_col_secret_input(
                            10.0,
                            &draft.signing_secret_edit,
                            "入站验签密钥（AES-GCM 加密存储）",
                            if editing && draft.existing_has_signing_secret {
                                "已保存 · 留空保持不变"
                            } else {
                                "IM 必填：Feishu / Telegram / Slack / HMAC"
                            },
                            t,
                            |s| &mut s.bots.connector_draft.signing_secret_edit,
                        )),
                )
                .child(
                    col()
                        .key("bot-conn-form-wh-bot-token")
                        .w_full()
                        .gap(4.0)
                        .child(clearable_secret_header(
                            "Bot Token（可选，加密存储）",
                            editing && draft.existing_has_bot_token,
                            draft.clear_bot_token,
                            "bot-conn-clear-bot-token",
                            |s| {
                                s.bots.connector_draft.clear_bot_token =
                                    !s.bots.connector_draft.clear_bot_token
                            },
                        ))
                        .child(bot_col_secret_input(
                            10.0,
                            &draft.bot_token_edit,
                            "Bot Token（可选，加密存储）",
                            if editing && draft.existing_has_bot_token {
                                "已保存 · 留空保持不变"
                            } else {
                                "Bearer Token 或平台 Bot Token"
                            },
                            t,
                            |s| &mut s.bots.connector_draft.bot_token_edit,
                        )),
                );
        }

        form = form
            .child(labeled_field(
                "bot-conn-form-chat-target",
                "目标群 / Chat ID（可选）",
                bot_col_field_input(
                    10.0,
                    &draft.chat_target_edit,
                    "目标群 / Chat ID（可选）",
                    "例如：oc_xxx / -100123456 / C01234",
                    t,
                    |s| &mut s.bots.connector_draft.chat_target_edit,
                ),
            ))
            .child(labeled_field(
                "bot-conn-form-allowed-senders",
                "允许的发送者白名单（留空将触发 8 位私聊配对码）",
                bot_col_field_input(
                    10.0,
                    &draft.allowed_senders_edit,
                    "允许的发送者（逗号分隔）",
                    "平台用户 ID（open_id / Uxxx），留空自动走 8 位配对，或填 * 放行",
                    t,
                    |s| &mut s.bots.connector_draft.allowed_senders_edit,
                ),
            ))
            .child(
                row()
                    .key("bot-conn-form-mention-only")
                    .w_full()
                    .min_h(56.0)
                    .py(11.0)
                    .center_y()
                    .gap(8.0)
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("群聊仅 @Bot 时响应")
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary),
                            )
                            .child(
                                text("防止群内闲聊误触发 Bot，私聊消息不受此限制")
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .wrap(),
                            ),
                    )
                    .child(
                        Switch::new(draft.group_mention_only)
                            .flat()
                            .label("群聊仅 @Bot 时响应")
                            .hide_label()
                            .on_toggle(|s: &mut DesktopState| {
                                s.bots.connector_draft.group_mention_only =
                                    !s.bots.connector_draft.group_mention_only;
                            })
                            .build(&t.kit),
                    ),
            )
            .child(
                row()
                    .key("bot-conn-form-auto-reply")
                    .w_full()
                    .min_h(56.0)
                    .py(11.0)
                    .center_y()
                    .gap(8.0)
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("自动出站回复")
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary),
                            )
                            .child(
                                text("受「高危与无人值守策略」保护，未授权时自动转入待处理审批")
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .wrap(),
                            ),
                    )
                    .child(
                        Switch::new(draft.auto_reply)
                            .flat()
                            .label("自动出站回复")
                            .hide_label()
                            .on_toggle(|s: &mut DesktopState| {
                                s.bots.connector_draft.auto_reply =
                                    !s.bots.connector_draft.auto_reply;
                            })
                            .build(&t.kit),
                    ),
            );
        if let Some(err) = &draft.error {
            form = form.child(
                text(err.clone())
                    .key("bot-conn-form-error")
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
            );
        }
        form = form.child(
            row()
                .key("bot-conn-form-actions")
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(quiet_text_btn(
                    "bot-connector-cancel-btn",
                    "取消",
                    t.text_muted,
                    t,
                    |s| s.bots.reset_connector_draft(),
                ))
                .child(pill_primary_btn(
                    "bot-connector-save-btn",
                    if draft.submitting {
                        "保存中…"
                    } else if editing {
                        "保存修改"
                    } else {
                        "保存连接器"
                    },
                    t,
                    |s| s.submit_bot_connector_draft(),
                )),
        );
        connectors_body = connectors_body
            .child(form)
            .child(hairline(t.hairline).w_full());
    }

    if connectors.is_empty() {
        connectors_body = connectors_body.child(
            el().w_full().px(14.0).py(14.0).child(
                text("尚未配置外部连接器。支持飞书、Telegram、Slack、Discord 出站长连接（零公网端口）、MCP 推送插件与通用 HMAC Webhook。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, conn) in connectors.iter().enumerate() {
            if idx > 0 {
                connectors_body = connectors_body.child(hairline(t.hairline).w_full());
            }
            let cid_toggle = conn.id.clone();
            let cid_test = conn.id.clone();
            let cid_del = conn.id.clone();
            let cid_del_confirm = conn.id.clone();
            let conn_name_del = conn.name.clone();
            let conn_for_edit = conn.clone();
            let next_enabled = !conn.enabled;
            let testing = state
                .bots
                .testing_connector_ids
                .contains(&(bot.host_id.clone(), conn.id.clone()));
            let confirming_del =
                state
                    .bots
                    .confirm_delete_connector
                    .as_ref()
                    .is_some_and(|(hid, bid, cid, _)| {
                        hid == &bot.host_id && bid == &bot.id && cid == &conn.id
                    });

            let (conn_state_label, conn_state_color) =
                connector_connection_state_meta(conn.connection_state, t);
            let mut meta_parts: Vec<String> = vec![
                connector_kind_label(conn.kind).to_owned(),
                connector_transport_label(conn.transport).to_owned(),
            ];
            if conn.group_mention_only {
                meta_parts.push("群仅 @Bot".into());
            }
            if conn.auto_reply {
                meta_parts.push("自动回复".into());
            }
            if let Some(ref target) = conn.chat_target {
                meta_parts.push(target.clone());
            }
            if conn.allowed_senders.iter().any(|s| s == "*") {
                meta_parts.push("允许所有来源".into());
            } else if !conn.allowed_senders.is_empty() {
                meta_parts.push(format!("白名单 {} 人", conn.allowed_senders.len()));
            } else if conn.kind != BotConnectorKind::Webhook {
                meta_parts.push("8 位私聊配对保护".into());
            }
            if conn.pending_pairing_count > 0 {
                meta_parts.push(format!("{} 条待配对", conn.pending_pairing_count));
            }

            let mut item = col()
                .key(format!("bot-connector-row-{}", conn.id.0))
                .w_full()
                .px(14.0)
                .py(11.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    row()
                                        .w_full()
                                        .gap(6.0)
                                        .center_y()
                                        .child(
                                            text(conn.name.clone())
                                                .font(t.ty_ui_medium)
                                                .color(t.text_primary)
                                                .truncate()
                                                .shrink()
                                                .min_w(0.0),
                                        )
                                        .child(
                                            text(conn_state_label)
                                                .font(t.ty_small)
                                                .color(conn_state_color),
                                        ),
                                )
                                .child(
                                    text(meta_parts.join(" · "))
                                        .font(t.ty_caption)
                                        .color(t.text_muted)
                                        .truncate(),
                                ),
                        )
                        .child(
                            Switch::new(conn.enabled)
                                .flat()
                                .label("启用连接器")
                                .hide_label()
                                .on_toggle(move |s: &mut DesktopState| {
                                    s.toggle_bot_connector_enabled(
                                        cid_toggle.clone(),
                                        next_enabled,
                                    );
                                })
                                .build(&t.kit),
                        ),
                );

            if let Some(ref url) = conn.inbound_url {
                let copy_url = url.clone();
                let copy_btn = instant_interactive(
                    el().key(format!("bot-connector-copy-{}", conn.id.0))
                        .role("button")
                        .label("复制入站地址")
                        .cursor(t.interactive_cursor())
                        .h(22.0)
                        .px(6.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.copy(copy_url.clone());
                            s.show_toast("已复制 Webhook 入站地址");
                        })
                        .child(text("复制").font(t.ty_small).color(t.text_secondary)),
                );
                item = item.child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(url.clone())
                                .font(t.ty_cv_mono)
                                .color(t.text_muted)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(copy_btn),
                );
            }

            if let Some(ref err) = conn.connection_error {
                item = item.child(
                    text(format!("连接状态异常：{err}"))
                        .font(t.ty_small)
                        .color(t.danger)
                        .wrap(),
                );
            }
            if let Some(ref err) = conn.last_error {
                item = item.child(
                    text(format!("最近异常：{err}"))
                        .font(t.ty_small)
                        .color(t.danger)
                        .wrap(),
                );
            }

            if confirming_del {
                item = item.child(
                    row()
                        .key(format!("bot-connector-del-confirm-{}", conn.id.0))
                        .w_full()
                        .py(4.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(format!("确认删除连接器「{}」？", conn.name))
                                .font(t.ty_caption)
                                .color(t.danger)
                                .grow(1.0)
                                .wrap(),
                        )
                        .child(quiet_text_btn(
                            format!("bot-connector-del-cancel-{}", conn.id.0),
                            "取消",
                            t.text_muted,
                            t,
                            |s| s.bots.confirm_delete_connector = None,
                        ))
                        .child(quiet_text_btn(
                            format!("bot-connector-del-ok-{}", conn.id.0),
                            "确认删除",
                            t.danger,
                            t,
                            move |s| s.delete_bot_connector(cid_del_confirm.clone()),
                        )),
                );
            } else {
                item = item.child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(10.0)
                        .center_y()
                        .child(quiet_text_btn(
                            format!("bot-connector-del-{}", conn.id.0),
                            "删除",
                            t.danger,
                            t,
                            move |s| {
                                s.request_delete_bot_connector(
                                    cid_del.clone(),
                                    conn_name_del.clone(),
                                )
                            },
                        ))
                        .child(quiet_text_btn(
                            format!("bot-connector-edit-{}", conn.id.0),
                            "编辑",
                            t.text_secondary,
                            t,
                            move |s| s.edit_bot_connector(&conn_for_edit),
                        ))
                        .child(if testing {
                            el().key(format!("bot-connector-test-{}", conn.id.0))
                                .h(32.0)
                                .px(12.0)
                                .radius(16.0)
                                .center()
                                .fill(t.settings_badge_bg)
                                .child(text("测试中…").font(t.ty_caption).color(t.text_muted))
                        } else {
                            pill_secondary_btn(
                                format!("bot-connector-test-{}", conn.id.0),
                                "测试连接",
                                None,
                                false,
                                t,
                                move |s| s.test_bot_connector(cid_test.clone()),
                            )
                        }),
                );
            }

            connectors_body = connectors_body.child(item);
        }
    }

    let mut page = col()
        .key("bot-subpage-connectors")
        .w_full()
        .gap(16.0)
        .child(settings_group_section(
            "外部连接器",
            Some(toggle_btn),
            connectors_body,
            t,
        ));

    // Pending 8-digit DM pairing approval queue (zero-friction allowlist onboarding).
    if !pending_pairings.is_empty() {
        let mut pairing_body = col().w_full();
        for (idx, req) in pending_pairings.into_iter().enumerate() {
            if idx > 0 {
                pairing_body = pairing_body.child(hairline(t.hairline).w_full());
            }
            let busy = state
                .bots
                .resolving_pairing_codes
                .contains(&(req.host_id.clone(), req.code.clone()));
            let hid_ok = req.host_id.clone();
            let code_ok = req.code.clone();
            let hid_no = req.host_id.clone();
            let code_no = req.code.clone();
            let mut action_row = row().w_full().min_h(32.0).justify_end().gap(8.0).center_y();
            if busy {
                action_row =
                    action_row.child(text("处理中…").font(t.ty_caption).color(t.text_muted));
            } else {
                action_row = action_row
                    .child(quiet_text_btn(
                        format!("bot-pairing-reject-{}", req.code),
                        "拒绝",
                        t.danger,
                        t,
                        move |s| {
                            s.resolve_bot_connector_pairing(hid_no.clone(), code_no.clone(), false)
                        },
                    ))
                    .child(pill_secondary_btn(
                        format!("bot-pairing-approve-{}", req.code),
                        "批准加入白名单",
                        Some(&icons::CHECK),
                        false,
                        t,
                        move |s| {
                            s.resolve_bot_connector_pairing(hid_ok.clone(), code_ok.clone(), true)
                        },
                    ));
            }
            pairing_body = pairing_body.child(
                col()
                    .key(format!("bot-pairing-row-{}", req.code))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .gap(5.0)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(req.sender_label.clone())
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0),
                            )
                            .child(
                                text(req.code.clone())
                                    .font(t.ty_cv_mono)
                                    .color(t.text_primary),
                            ),
                    )
                    .child(
                        text(format!(
                            "{} · {} · ID {}",
                            connector_kind_label(req.kind),
                            req.connector_name,
                            req.sender_id
                        ))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                    )
                    .child(action_row),
            );
        }
        page = page.child(
            settings_group_section("待批准私聊配对（8 位码）", None, pairing_body, t)
                .key("bot-connector-pairings-group"),
        );
    }

    // Recent inbound/outbound ledger.
    let mut ledger_body = col().w_full();
    if events.is_empty() {
        ledger_body = ledger_body.child(
            el().w_full().px(14.0).py(12.0).child(
                text("暂无收发记录。外部触发或点击「测试连接」后将在此记录审计摘要。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, ev) in events.iter().take(12).enumerate() {
            if idx > 0 {
                ledger_body = ledger_body.child(hairline(t.hairline).w_full());
            }
            let dir_str = match ev.direction {
                BotConnectorDirection::Inbound => "入站",
                BotConnectorDirection::Outbound => "出站",
            };
            let (status_label, status_color) = connector_event_status_meta(ev.status, t);
            let time_str = format_short_bot_time(&ev.created_at);
            ledger_body = ledger_body.child(
                col()
                    .key(format!("bot-connector-ev-{}", ev.id.0))
                    .w_full()
                    .px(14.0)
                    .py(10.0)
                    .gap(3.0)
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(text(dir_str).font(t.ty_small).color(t.text_secondary))
                            .child(text(status_label).font(t.ty_small).color(status_color))
                            .children(ev.sender_label.as_deref().map(|s| {
                                text(format!("· {s}"))
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .truncate()
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                            }))
                            .child(text(time_str).font(t.ty_small).color(t.text_muted)),
                    )
                    .child(
                        text(ev.summary.clone())
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .wrap(),
                    ),
            );
        }
    }

    page.child(
        settings_group_section("最近收发记录", None, ledger_body, t)
            .key("bot-connector-events-group"),
    )
}

fn build_subpage_advanced(bot: &BotSummary, state: &DesktopState, t: &PigcodeTheme) -> El {
    let busy_pill = build_inline_choice_pill(
        "bot-advanced-busy-pill",
        &[
            ("排队等待", RunningSendMode::Queue),
            ("中断并插话", RunningSendMode::Steer),
        ],
        state.bots.busy_message_mode,
        t,
        |s, mode| s.bots.busy_message_mode = mode,
    );

    let behavior_body = col()
        .w_full()
        .min_h(54.0)
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .child(
            text("忙时消息处理")
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        )
        .child(
            text("当 Bot 正在生成回复时再发消息：排队等待完成，或立即中断并插话。")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        )
        .child(busy_pill);
    let behavior_group = settings_group_section("对话行为", None, behavior_body, t);

    let mut history_body = col()
        .w_full()
        .child(
            row()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(16.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("开启新对话")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(
                            text("压缩当前上下文并以干净视图开始新话题")
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap(),
                        ),
                )
                .child(pill_secondary_btn(
                    "bot-advanced-new-chat-btn",
                    "新对话",
                    Some(&icons::REFRESH),
                    false,
                    t,
                    |s| s.bots.clear_history_confirm_open = true,
                )),
        )
        .child(hairline(t.hairline).w_full());

    if state.bots.clear_history_confirm_open {
        history_body = history_body.child(
            col()
                .key("bot-advanced-clear-confirm")
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(8.0)
                .child(
                    text(format!(
                        "确定清空「{}」当前对话视图并压缩上下文？长期记忆 (MEMORY.md) 不受影响。",
                        bot.name
                    ))
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(8.0)
                        .child(quiet_text_btn(
                            "bot-advanced-clear-cancel",
                            "取消",
                            t.text_muted,
                            t,
                            |s| s.bots.clear_history_confirm_open = false,
                        ))
                        .child(quiet_text_btn(
                            "bot-advanced-clear-confirm-btn",
                            "确认清空",
                            t.danger,
                            t,
                            |s| s.clear_active_bot_chat_history(),
                        )),
                ),
        );
    } else {
        history_body = history_body.child(
            row()
                .w_full()
                .min_h(54.0)
                .px(14.0)
                .py(11.0)
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("清空历史记录")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(
                            text("隐藏当前对话历史并重置上下文，保留 SOUL 与 MEMORY")
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap(),
                        ),
                )
                .child(quiet_text_btn(
                    "bot-advanced-clear-btn",
                    "清空",
                    t.danger,
                    t,
                    |s| s.bots.clear_history_confirm_open = true,
                )),
        );
    }
    let history_group = settings_group_section("对话与历史", None, history_body, t);

    col()
        .key("bot-subpage-advanced")
        .w_full()
        .gap(16.0)
        .child(behavior_group)
        .child(history_group)
}
