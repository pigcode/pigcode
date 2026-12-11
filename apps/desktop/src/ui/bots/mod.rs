//! Desktop Rune `Bots` experience (`PrimaryNav::Bots`):
//! - Left Bot list (`list.rs`, rendered inside the unified secondary sidebar)
//! - Center Bot chat pane (`chat.rs`) with Main + parallel Side Threads (`WT` badge), inline
//!   `Needs you` decision cards, global `ESTOP` banner, and wide rounded composer
//! - Collapsible right Bot Settings Drawer (`drawer.rs`) styled after macOS System Settings &
//!   OpenBot grouped bordered cards (`settings_group_section` / `settings_group_card` on
//!   `t.pane_bg`, `12px` radius with crisp `1px` top border rim, hairline row dividers, and
//!   in-place `← 返回` drill-down sub-pages).

pub mod channels;
pub mod chat;
pub mod drawer;
pub mod list;
pub mod transcript;

pub(crate) mod workspace;

use pigcode_protocol::{BotAvatarConfig, BotPermissionLevel, BotSummary, ProjectId};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Switch, TextArea, TextInput, scrim};

use crate::bots_types::BotCreateAgentStatus;
use crate::state::{
    BOT_AVATAR_COLORS, BotPolicyConfirmKind, DesktopState, PrimaryNav, SettingsSection,
};
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, pill_primary_btn, pill_secondary_btn};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

/// Main right-of-sidebar area for `PrimaryNav::Bots`:
/// Center Bot Chat pane + optional collapsible right macOS-bordered Bot Settings Drawer (`320px`).
pub fn build_bots_main(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    if state.bots.create_draft.open {
        return build_create_bot_page(state, t, layer);
    }
    mount_permission_confirm_modal(state, t, layer);
    mount_clear_history_confirm_modal(state, t, layer);
    mount_create_side_task_modal(state, t, layer);
    channels::mount_create_channel_modal(state, t, layer);

    if state.bots.selected_channel.is_some() {
        let channel_pane = channels::build_bot_channel_pane(state, t, layer);
        let mut container = row()
            .key("bots-main-container")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .fill(t.pane_bg)
            .child(channel_pane);
        if state.bots.channel_drawer_open && state.selected_bot_channel_summary().is_some() {
            container = attach_bot_drawer(
                container,
                channels::build_bot_channel_drawer(state, t),
                state,
                t,
            );
        }
        return container;
    }

    let chat_pane = chat::build_bot_chat_pane(state, t, layer);

    let mut container = row()
        .key("bots-main-container")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .fill(t.pane_bg)
        .child(chat_pane);

    if state.bots.drawer_open && !state.show_workbench() && state.selected_bot_summary().is_some() {
        container = attach_bot_drawer(
            container,
            drawer::build_bot_settings_drawer(state, t, layer),
            state,
            t,
        );
    }

    container
}

fn attach_bot_drawer(container: El, drawer: El, state: &DesktopState, t: &PigcodeTheme) -> El {
    use crate::state::{BOT_DRAWER_W, MAIN_MIN_W};
    if state.workbench_full_avail() < MAIN_MIN_W + BOT_DRAWER_W + 1.0 {
        return container
            .child(
                scrim::<DesktopState>("bot-drawer-compact-scrim", |s| {
                    if s.bots.selected_channel.is_some() {
                        s.bots.channel_drawer_open = false;
                    } else {
                        s.toggle_bot_drawer();
                    }
                })
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(Color::BLACK.alpha(if t.dark { 0.42 } else { 0.22 })),
            )
            .child(drawer.pin(None, Some(0.0), Some(0.0), Some(0.0)));
    }

    container
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(drawer)
}

/// Resolves a Bot's accent tile color from `BotAvatarConfig::accent_hex` or deterministic slug fallback.
#[must_use]
pub(crate) fn bot_avatar_color(avatar: &BotAvatarConfig, slug: &str) -> Color {
    if let Some(hex) = avatar.accent_hex.as_deref()
        && let Some((r, g, b)) = parse_hex_rgb(hex)
    {
        return hex_rgb(r, g, b);
    }
    let idx = slug.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    }) % BOT_AVATAR_COLORS.len();
    let (r, g, b) = parse_hex_rgb(BOT_AVATAR_COLORS[idx]).unwrap_or((0xE0, 0x52, 0x52));
    hex_rgb(r, g, b)
}

/// Renders a crisp rounded-square Bot avatar tile with an optional bottom-right host color dot
/// positioned strictly outside any `clip_rounded` container so outer rings are never clipped.
pub(crate) fn build_bot_avatar(
    bot: &BotSummary,
    size: f32,
    radius: f32,
    host_dot_color: Option<Color>,
    t: &PigcodeTheme,
) -> El {
    let bg = bot_avatar_color(&bot.avatar, &bot.slug);
    let glyph_size = (size * 0.50).round();
    let inner = if let Some(custom) = bot
        .avatar
        .glyph
        .as_deref()
        .or(bot.avatar.emoji.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        text(custom.to_owned())
            .font(t.ty_ui_semibold)
            .color(Color::WHITE)
    } else {
        icon(&icons::BOT, glyph_size).color(Color::WHITE)
    };

    let tile = el()
        .size(size, size)
        .radius(radius)
        .fill(bg)
        .center()
        .child(inner);

    if let Some(dot_col) = host_dot_color {
        let dot_outer = 10.0;
        let dot_inner = 6.5;
        el().size(size, size).child(tile).child(
            el().pin(None, None, Some(-2.0), Some(-2.0))
                .size(dot_outer, dot_outer)
                .radius(dot_outer * 0.5)
                .fill(t.content_bg)
                .center()
                .child(
                    el().size(dot_inner, dot_inner)
                        .radius(dot_inner * 0.5)
                        .fill(dot_col),
                ),
        )
    } else {
        tile
    }
}

#[must_use]
pub(crate) fn permission_level_label(level: BotPermissionLevel) -> &'static str {
    match level {
        BotPermissionLevel::Workspace => "工作区",
        BotPermissionLevel::Ask => "询问",
        BotPermissionLevel::Full => "完全",
    }
}

#[must_use]
pub(crate) fn permission_widening_explanation(
    from: BotPermissionLevel,
    to: BotPermissionLevel,
) -> String {
    match (from, to) {
        (_, BotPermissionLevel::Full) => {
            "提升至「完全」后，该 Bot 可在除排除目录外的任意本机路径读写文件并自动执行命令。外部高危动作仍受外部策略约束。".into()
        }
        (BotPermissionLevel::Ask, BotPermissionLevel::Workspace) => {
            "从「询问」切换至「工作区」后，该 Bot 将可在 BotHome 及已关联项目目录内自动读写文件与执行命令，不再逐条弹窗确认。".into()
        }
        (BotPermissionLevel::Workspace, BotPermissionLevel::Ask) => {
            "从「工作区」切换至「询问」后，该 Bot 可请求访问关联项目之外的本机路径（每次访问前需人工确认）。".into()
        }
        _ => format!(
            "权限等级将从「{}」调整为「{}」。",
            permission_level_label(from),
            permission_level_label(to)
        ),
    }
}

/// Formats an RFC3339 timestamp into a compact OpenBot-style list timestamp (`HH:MM` or `MM/DD`),
/// preserving already-formatted short labels verbatim.
#[must_use]
pub(crate) fn format_short_bot_time(raw: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        let local = dt.with_timezone(&chrono::Local);
        let today = chrono::Local::now().date_naive();
        if local.date_naive() == today {
            return local.format("%H:%M").to_string();
        }
        return local.format("%m/%d").to_string();
    }
    raw.trim().to_owned()
}

/// Explicit full-width single-line input (`w_full().h(32.0)`) safe inside vertical `col()` forms
/// (unlike `settings_field_input(None, ...)` which applies `grow(1.0)` along the parent axis).
pub(crate) fn bot_col_field_input(
    radius: f32,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None)
        .on_edit(on_edit)
        .build(&t.kit);

    el().w_full()
        .h(32.0)
        .px(10.0)
        .radius(radius)
        .center_y()
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(input)
}

/// Masked single-line secret input (`TextInput::plain().secure()`) safe inside vertical `col()` forms.
pub(crate) fn bot_col_secret_input(
    radius: f32,
    edit: &rune::TextEdit,
    label: &'static str,
    placeholder: impl Into<String>,
    t: &PigcodeTheme,
    on_edit: impl Fn(&mut DesktopState) -> &mut rune::TextEdit + 'static,
) -> El {
    let input = TextInput::new(edit)
        .plain()
        .secure()
        .label(label)
        .placeholder(placeholder)
        .text_style(t.ty_caption)
        .height(26.0)
        .width(None)
        .on_edit(on_edit)
        .build(&t.kit);

    el().w_full()
        .h(32.0)
        .px(10.0)
        .radius(radius)
        .center_y()
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(input)
}

/// Closes any open Bots modal/popover on `Esc` in strict top-to-bottom visual Z-order matching
/// `build_bots_main`; returns `true` if handled.
pub(crate) fn handle_bots_escape(state: &mut DesktopState) -> bool {
    if state.nav != PrimaryNav::Bots {
        return false;
    }
    // 1. Topmost overlay modals (strictly above popovers and drawer inline confirmations so Esc
    //    always closes the visible modal rather than being silently swallowed underneath).
    if state.bots.channel_create_draft.open {
        state.bots.dismiss_channel_create_modal();
        return true;
    }
    if state.bots.side_task_draft.open {
        state.bots.dismiss_side_task_modal();
        return true;
    }
    if state.bots.create_draft.open {
        state.bots.dismiss_create_bot_modal();
        return true;
    }
    if state.bots.clear_history_modal_open {
        state.bots.clear_history_modal_open = false;
        return true;
    }
    if state.bots.permission_confirm.is_some() {
        state.bots.permission_confirm = None;
        return true;
    }
    // 2. Floating overlay popovers & menus (painted above the Bot drawer and inline confirmations).
    if state.bots.archived_popover_open
        || state.bots.model_menu_open
        || state.bots.backup_model_menu_open
        || state.bots.avatar_popover_open
        || state.bots.chat_color_popover_open
        || state.bots.pinned_popover_open
        || state.bots.reaction_picker_key.is_some()
        || state.bots.message_more_menu_key.is_some()
        || state.bots.composer_add_menu_open
        || state.bots.composer_skill_picker_open
        || state.bots.composer_context_popover_open
        || state.bots.snooze_menu_item_id.is_some()
    {
        state.close_all_bot_popovers();
        return true;
    }
    // 3. Inline drawer destructive confirmations.
    if state.bots.confirm_delete_connector.is_some() {
        state.bots.confirm_delete_connector = None;
        return true;
    }
    if state.bots.confirm_delete_skill.is_some() {
        state.bots.confirm_delete_skill = None;
        return true;
    }
    if state.bots.confirm_delete_routine.is_some() {
        state.bots.confirm_delete_routine = None;
        return true;
    }
    if state.bots.delete_confirm_open {
        state.bots.delete_confirm_open = false;
        state.bots.delete_purge_files = false;
        return true;
    }
    if state.bots.channel_delete_confirm_open {
        state.bots.channel_delete_confirm_open = false;
        return true;
    }
    if state.bots.clear_history_confirm_open {
        state.bots.clear_history_confirm_open = false;
        return true;
    }
    if state.bots.channel_drawer_open {
        state.bots.channel_drawer_open = false;
        state.bots.channel_delete_confirm_open = false;
        return true;
    }
    if state.bots.drawer_open {
        state.bots.clear_confirmations();
        if state.bots.drawer_page != crate::state::BotDrawerPage::Root {
            state.bots.drawer_page = crate::state::BotDrawerPage::Root;
        } else {
            state.bots.drawer_open = false;
        }
        return true;
    }
    false
}

/// Secondary confirmation modal whenever a permission-level transition widens Bot authority.
fn mount_permission_confirm_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(confirm) = &state.bots.permission_confirm else {
        return;
    };
    let scrim_alpha = if t.dark { 0.56 } else { 0.34 };
    layer.push(
        scrim::<DesktopState>("bot-perm-confirm-scrim", |s| {
            s.cancel_bot_permission_widening();
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );

    let (dialog_title, summary_line, detail_text, confirm_label) = match confirm.kind {
        BotPolicyConfirmKind::PermissionLevel { from, to } => (
            "确认提升 Bot 权限",
            format!(
                "「{}」：{} → {}",
                confirm.bot_name,
                permission_level_label(from),
                permission_level_label(to)
            ),
            permission_widening_explanation(from, to),
            "确认提升权限",
        ),
        BotPolicyConfirmKind::ExternalActionAuto => (
            "确认开启外部动作自动放行",
            format!("「{}」：外部高危动作 询问 → 自动", confirm.bot_name),
            "开启后，该 Bot 调用第三方 MCP / 外部发送、删除、发布或支付类动作将不再弹出二次审批确认（全局急停 ESTOP 仍可随时一键中止）。".to_owned(),
            "确认开启自动",
        ),
        BotPolicyConfirmKind::UnattendedAuto => (
            "确认开启无人值守自动放行",
            format!("「{}」：无人值守策略 → 自动", confirm.bot_name),
            "开启后，定时例程与外部 IM 连接器在无人值守期间遇到需要审批的工具动作将直接放行执行，不再转为待处理卡片。请仅对高度信任的 Bot 启用。".to_owned(),
            "确认开启自动",
        ),
    };

    let dialog = col()
        .key("bot-perm-confirm-dialog")
        .role("dialog")
        .label(dialog_title)
        .w(420.0)
        .max_w(460.0)
        .padding(20.0)
        .gap(14.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::SHIELD_ALERT, 18.0).color(t.warning))
                .child(
                    text(dialog_title)
                        .font(t.ty_ui_semibold)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text(summary_line)
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text(detail_text)
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(pill_secondary_btn(
                    "bot-perm-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.cancel_bot_permission_widening(),
                ))
                .child(pill_primary_btn(
                    "bot-perm-confirm-btn",
                    confirm_label,
                    t,
                    |s| s.confirm_bot_permission_widening(),
                )),
        );

    layer.push(
        el().key("bot-perm-confirm-wrap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(dialog),
    );
}

/// Confirmation modal before `+ -> 开启新话题` rotates the Bot's main conversation to a fresh thread.
fn mount_clear_history_confirm_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.bots.clear_history_modal_open {
        return;
    }
    let bot_name = state
        .selected_bot_summary()
        .map(|b| b.name.clone())
        .unwrap_or_else(|| "当前 Bot".to_owned());
    let scrim_alpha = if t.dark { 0.56 } else { 0.34 };
    layer.push(
        scrim::<DesktopState>("bot-clear-history-scrim", |s| {
            s.bots.clear_history_modal_open = false;
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );
    let dialog = col()
        .key("bot-clear-history-dialog")
        .role("dialog")
        .label("确认开启新话题")
        .w(400.0)
        .max_w(440.0)
        .padding(20.0)
        .gap(14.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::REFRESH, 16.0).color(t.text_secondary))
                .child(
                    text("开启新话题")
                        .font(t.ty_ui_semibold)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        )
        .child(
            text(format!(
                "确定为「{bot_name}」开启新话题？当前主对话将归档保存到顶部「已归档」可随时回访，新话题将以全新空白上下文启动；SOUL、长期记忆 (MEMORY.md) 与工作项继续保留。"
            ))
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap(),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(pill_secondary_btn(
                    "bot-clear-history-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.bots.clear_history_modal_open = false,
                ))
                .child(pill_primary_btn(
                    "bot-clear-history-confirm-btn",
                    "确认开启新话题",
                    t,
                    |s| {
                        s.bots.clear_history_modal_open = false;
                        s.start_new_bot_topic();
                    },
                )),
        );
    layer.push(
        el().key("bot-clear-history-wrap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(dialog),
    );
}

/// Modal form for creating a new persistent Bot (`+` button in left Bot list).
fn build_create_bot_page(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    use crate::state::BOT_AVATAR_EMOJIS;
    use crate::ui::model_picker::{BotModelPickerMode, mount_bot_model_picker_popover};
    let draft = &state.bots.create_draft;
    let agent = state.bot_create_selected_agent();
    let can_submit = !draft.submitting
        && !draft.name_edit.text.trim().is_empty()
        && agent.is_some_and(|agent| BotCreateAgentStatus::from_instance(agent).can_create());
    let logo = |emoji: Option<&str>, size: f32| match emoji {
        Some(value) => text(value.to_owned()).font(rune::TextStyle::new(size, 500.0)),
        None => icon(&icons::BOT, size).color(Color::WHITE),
    };
    let preview_color = parse_hex_rgb(&draft.avatar_hex)
        .map(|(r, g, b)| hex_rgb(r, g, b))
        .unwrap_or(t.primary_bg);
    let mut avatars = row().justify_center().center_y().gap(6.0).flex_wrap();
    for (i, glyph) in std::iter::once(None)
        .chain(BOT_AVATAR_EMOJIS.iter().copied().map(Some))
        .enumerate()
    {
        let selected = draft.avatar_emoji.as_deref() == glyph;
        avatars = avatars.child(instant_interactive(
            el().key(format!("bot-create-avatar-{i}"))
                .role("button")
                .label(glyph.map_or("默认头像".into(), |value| format!("头像 {value}")))
                .cursor(t.interactive_cursor())
                .size(36.0, 36.0)
                .radius(9.0)
                .fill(if selected {
                    preview_color
                } else {
                    t.settings_control_bg
                })
                .center()
                .on_press(move |s: &mut DesktopState| {
                    s.bots.create_draft.avatar_emoji = glyph.map(str::to_owned)
                })
                .child(if glyph.is_none() && !selected {
                    icon(&icons::BOT, 18.0).color(t.text_secondary)
                } else {
                    logo(glyph, 19.0)
                }),
        ));
    }
    let mut colors = row().justify_center().center_y().gap(9.0).flex_wrap();
    for (i, &hex) in BOT_AVATAR_COLORS.iter().enumerate() {
        let (r, g, b) = parse_hex_rgb(hex).unwrap_or((224, 82, 82));
        let selected = draft.avatar_hex.eq_ignore_ascii_case(hex);
        colors = colors.child(instant_interactive(
            el().key(format!("bot-create-color-{i}"))
                .role("button")
                .label(format!("颜色 {hex}"))
                .cursor(t.interactive_cursor())
                .size(25.0, 25.0)
                .radius(13.0)
                .center()
                .border(
                    1.0,
                    if selected {
                        t.text_primary
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    s.bots.create_draft.avatar_hex = hex.to_owned()
                })
                .child(el().size(17.0, 17.0).radius(9.0).fill(hex_rgb(r, g, b))),
        ));
    }

    let model_label = agent.map_or_else(
        || "选择模型".to_owned(),
        |agent| {
            let model = state.bot_create_model_id(agent);
            let label = model
                .as_deref()
                .and_then(|id| agent.models.iter().find(|model| model.id == id))
                .map(|model| model.display_name.as_str())
                .unwrap_or("跟随 CLI 默认");
            format!("{} · {label}", agent.display_name)
        },
    );
    let current_host = state.bot_create_target_host();
    let host_label = state
        .hosts
        .iter()
        .find(|host| host.id == current_host.0)
        .map(|host| host.name.as_str());
    let model_trigger = instant_interactive(
        row()
            .key("bot-create-model-trigger")
            .role("button")
            .label("选择助手模型")
            .cursor(t.interactive_cursor())
            .w_full()
            .min_h(44.0)
            .px(12.0)
            .gap(10.0)
            .center_y()
            .radius(10.0)
            .border(0.5, t.settings_card_border)
            .fill(t.settings_card_bg)
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| {
                let open = s.bots.create_draft.model_menu_open;
                s.close_all_bot_popovers();
                s.bots.create_draft.model_menu_open = !open;
                s.bots.model_picker_tab = s
                    .bot_create_selected_agent()
                    .map_or(String::new(), |a| a.id.clone());
            })
            .child(text("模型").font(t.ty_ui_medium).color(t.text_primary))
            .child(
                text(model_label)
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .truncate(),
            )
            .child(icon(&icons::CHEVRON_DOWN, 14.0).color(t.text_muted)),
    );
    if draft.model_menu_open {
        mount_bot_model_picker_popover(
            BotModelPickerMode::Create {
                anchor_key: "bot-create-model-trigger",
            },
            state,
            t,
            layer,
        );
    }

    let mut form = col()
        .w_full()
        .max_w(492.0)
        .gap(14.0)
        .child(
            col()
                .w_full()
                .items_center()
                .gap(12.0)
                .child(
                    el().size(68.0, 68.0)
                        .radius(22.0)
                        .fill(preview_color)
                        .center()
                        .child(logo(draft.avatar_emoji.as_deref(), 35.0)),
                )
                .child(avatars)
                .child(colors),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("名称").font(t.ty_ui_medium).color(t.text_primary))
                .child(bot_col_field_input(
                    10.0,
                    &draft.name_edit,
                    "助手名称",
                    "例如代码值班助手",
                    t,
                    |s| &mut s.bots.create_draft.name_edit,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("助手描述").font(t.ty_ui_medium).color(t.text_primary))
                .child(
                    el().w_full()
                        .min_h(82.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(10.0)
                        .fill(t.settings_input_bg)
                        .border(0.5, t.control_border)
                        .child(
                            TextArea::new(&draft.desc_edit)
                                .plain()
                                .label("助手描述")
                                .placeholder("这个助手要帮你做什么？")
                                .width(None)
                                .rows(3)
                                .on_edit(|s: &mut DesktopState| &mut s.bots.create_draft.desc_edit)
                                .build(&t.kit),
                        ),
                ),
        )
        .child(model_trigger)
        .children(
            host_label.map(|host| text(host.to_owned()).font(t.ty_caption).color(t.text_muted)),
        );
    if agent.is_none_or(|a| !BotCreateAgentStatus::from_instance(a).can_create()) {
        form = form.child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .flex_wrap()
                .child(
                    text("请先为目标主机配置可用的模型。")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(pill_secondary_btn(
                    "bot-create-agent-settings-btn",
                    "Agent 设置",
                    None,
                    false,
                    t,
                    |s| {
                        s.close_all_bot_popovers();
                        s.open_settings(SettingsSection::Agents);
                    },
                )),
        );
    }
    if let Some(error) = &draft.error {
        form = form.child(
            text(error.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap(),
        );
    }
    let submit = if can_submit {
        pill_primary_btn("bot-create-submit-btn", "创建助手", t, |s| {
            s.submit_create_bot()
        })
    } else {
        let label = if draft.submitting {
            "创建中…"
        } else {
            "创建助手"
        };
        el().key("bot-create-submit-btn")
            .role("button")
            .label(label)
            .disabled(true)
            .h(32.0)
            .px(14.0)
            .radius(16.0)
            .center()
            .fill(t.selected)
            .child(text(label).font(t.ty_caption).color(t.text_muted))
    };

    col()
        .key("bot-create-dialog")
        .role("group")
        .label("新建助手")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.pane_bg)
        .child(
            row()
                .w_full()
                .px(18.0)
                .h(44.0)
                .center_y()
                .child(
                    text("新建助手")
                        .font(t.ty_page_title)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(pill_secondary_btn(
                    "bot-create-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.bots.dismiss_create_bot_modal(),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .key("bot-create-scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .padding(18.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(form),
        )
        .child(hairline(t.hairline).w_full())
        .child(row().w_full().px(18.0).py(10.0).justify_end().child(submit))
}

/// Modal form for launching a new parallel side thread on the selected Bot.
fn mount_create_side_task_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let draft = &state.bots.side_task_draft;
    if !draft.open {
        return;
    }
    let Some(bot) = state.selected_bot_summary() else {
        return;
    };
    let scrim_alpha = if t.dark { 0.56 } else { 0.34 };
    layer.push(
        scrim::<DesktopState>("bot-side-task-scrim", |s| {
            s.bots.dismiss_side_task_modal();
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );

    let host_projects: Vec<(Option<ProjectId>, String)> =
        std::iter::once((None, "不绑定项目（BotHome）".to_owned()))
            .chain(
                state
                    .projects
                    .iter()
                    .filter(|p| p.host_id == bot.host_id.0)
                    .map(|p| (Some(ProjectId(p.id.clone())), p.name.clone())),
            )
            .collect();

    let mut proj_bar = row().w_full().gap(4.0).center_y().flex_wrap();
    for (pid, label) in host_projects {
        let active = draft.project_id == pid;
        let proj_key = pid.as_ref().map_or("home", |p| p.0.as_str()).to_owned();
        let mut chip = el()
            .key(format!("bot-side-proj-{proj_key}"))
            .role("button")
            .cursor(t.interactive_cursor())
            .h(28.0)
            .px(10.0)
            .radius(8.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.set_side_task_project(pid.clone());
            })
            .child(text(label).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !active {
            chip = chip.hover(t.hover).press(t.selected);
        }
        proj_bar = proj_bar.child(instant_interactive(chip));
    }

    let selected_project = draft.project_id.as_ref().and_then(|pid| {
        state
            .projects
            .iter()
            .find(|p| p.host_id == bot.host_id.0 && p.id == pid.0)
    });
    let supports_worktree =
        state.side_task_project_supports_worktree(&bot.host_id, draft.project_id.as_ref());
    let run_dir_summary = match selected_project {
        None => "运行目录：Bot 专属主目录（BotHome），轻量直跑，无需 Git Worktree。".to_owned(),
        Some(proj) if !proj.is_git => {
            let dir_label = proj.root_path.as_deref().unwrap_or(proj.name.as_str());
            format!(
                "运行目录：{dir_label}（非 Git 仓库，将直接在目录中运行，不支持 Worktree 与 Checkpoint）。"
            )
        }
        Some(proj) => {
            let dir_label = proj.root_path.as_deref().unwrap_or(proj.name.as_str());
            let branch_part = proj
                .default_branch
                .as_deref()
                .map(|b| format!(" · 分支 {b}"))
                .unwrap_or_default();
            if draft.use_worktree {
                format!(
                    "运行目录：{dir_label}{branch_part}（将创建独立 Git Worktree，完成后可查看 Diff 与 Checkpoint 检查点）。"
                )
            } else {
                format!("运行目录：{dir_label}{branch_part}（将在当前工作区目录直接运行）。")
            }
        }
    };

    let worktree_control = if supports_worktree {
        Switch::new(draft.use_worktree)
            .flat()
            .label("自动隔离 Git Worktree")
            .hide_label()
            .on_toggle(|s: &mut DesktopState| {
                s.bots.side_task_draft.use_worktree = !s.bots.side_task_draft.use_worktree;
            })
            .build(&t.kit)
    } else {
        el().key("bot-side-wt-disabled-pill")
            .h(22.0)
            .px(8.0)
            .radius(11.0)
            .center()
            .fill(t.field_bg)
            .child(text("不可用").font(t.ty_small).color(t.text_muted))
    };

    let mut body = col()
        .w_full()
        .gap(12.0)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("任务标题").font(t.ty_caption).color(t.text_muted))
                .child(bot_col_field_input(
                    10.0,
                    &draft.title_edit,
                    "任务标题",
                    "例如：修复 clippy 告警",
                    t,
                    |s| &mut s.bots.side_task_draft.title_edit,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("任务指令").font(t.ty_caption).color(t.text_muted))
                .child(
                    el().w_full()
                        .h(96.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(10.0)
                        .fill(t.settings_input_bg)
                        .border(0.5, t.control_border)
                        .child(
                            TextArea::new(&draft.prompt_edit)
                                .plain()
                                .label("任务指令")
                                .placeholder("描述希望 Bot 在并行侧线程中执行的任务…")
                                .width(None)
                                .rows(4)
                                .on_edit(|s: &mut DesktopState| {
                                    &mut s.bots.side_task_draft.prompt_edit
                                })
                                .build(&t.kit),
                        ),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("目标项目").font(t.ty_caption).color(t.text_muted))
                .child(proj_bar),
        )
        .child(
            row()
                .key("bot-side-task-dir-hint")
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(7.0)
                .items_start()
                .radius(9.0)
                .fill(t.field_bg)
                .child(
                    el().pt(1.5)
                        .child(icon(&icons::FOLDER, 12.5).color(t.text_muted)),
                )
                .child(
                    text(run_dir_summary)
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(text("自动隔离 Git Worktree").font(t.ty_ui_medium).color(
                            if supports_worktree {
                                t.text_primary
                            } else {
                                t.text_muted
                            },
                        ))
                        .child(
                            text(if supports_worktree {
                                "在独立分支工作树中执行代码修改，不干扰主工作区"
                            } else {
                                "仅绑定有效 Git 项目时支持自动隔离 Worktree 与 Checkpoint"
                            })
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap(),
                        ),
                )
                .child(worktree_control),
        );

    if let Some(err) = &draft.error {
        body = body.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
    }

    let dialog = col()
        .key("bot-side-task-dialog")
        .role("dialog")
        .label("新建并行侧线程")
        .w(440.0)
        .padding(20.0)
        .gap(14.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(format!("新建侧线程 · {}", bot.name))
                        .font(t.ty_ui_semibold)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .child(instant_interactive(
                    el().key("bot-side-task-close-btn")
                        .role("button")
                        .label("关闭")
                        .cursor(t.interactive_cursor())
                        .size(26.0, 26.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| s.bots.dismiss_side_task_modal())
                        .child(icon(&icons::CLOSE, 14.0).color(t.text_muted)),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(body)
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .center_y()
                .child(pill_secondary_btn(
                    "bot-side-task-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.bots.dismiss_side_task_modal(),
                ))
                .child(pill_primary_btn(
                    "bot-side-task-submit-btn",
                    if draft.submitting {
                        "启动中…"
                    } else {
                        "启动侧线程"
                    },
                    t,
                    |s| s.submit_create_side_task(),
                )),
        );

    layer.push(
        el().key("bot-side-task-wrap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(dialog),
    );
}
