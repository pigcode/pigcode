//! OpenBot-inspired Multi-Bot Group Channels IM UI (`ui/bots/channels.rs`):
//! - Center Group Chat pane: header with member Bot avatar stack, multi-Bot IM bubbles (each Bot's
//!   own avatar, name, optional handoff depth caption, and markdown body), centered system loop-guard
//!   notices, `@` quick-mention pills above the rounded IM composer.
//! - Collapsible right Channel Settings Drawer (`320px`) styled after macOS System Settings &
//!   OpenBot grouped bordered cards (`settings_group_section` on `t.pane_bg`).
//! - Centered "新建群聊频道" modal.

use pigcode_protocol::{BotChannelAuthorKind, BotChannelMessage, BotChannelSummary, BotSummary};
use rune::{Color, El, Key, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Switch, TextArea, scrim};

use crate::state::{BOT_DRAWER_W, DesktopState};
use crate::ui::bots::{
    bot_avatar_color, bot_col_field_input, build_bot_avatar, format_short_bot_time,
};
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, pill_primary_btn, pill_secondary_btn, quiet_text_btn,
    settings_group_section,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};
use crate::ui::transcript::{TRANSCRIPT_DOCK_W, render_styled_markdown};

const GROUP_BOT_BUBBLE_MAX_W: f32 = 560.0;
const GROUP_USER_BUBBLE_MAX_W: f32 = 500.0;

/// Builds the center Multi-Bot Group Channel IM pane.
pub fn build_bot_channel_pane(state: &DesktopState, t: &PigcodeTheme, _layer: &mut Vec<El>) -> El {
    let Some(channel) = state.selected_bot_channel_summary().cloned() else {
        return el()
            .key("bot-channel-empty-pane")
            .grow(1.0)
            .h_full()
            .center()
            .child(
                text("请选择左侧 Bot 或群聊频道")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    };

    let member_bots: Vec<BotSummary> = channel
        .member_bot_ids
        .iter()
        .filter_map(|bid| state.store.bots().bot(&channel.host_id, bid).cloned())
        .collect();
    let messages = state
        .store
        .bots()
        .channel_messages(&channel.host_id, &channel.id);

    // 1. Top header bar: `# 频道名称` + member Bot mini avatar stack + host pill + settings toggle.
    let mut avatar_stack = row().gap(4.0).center_y();
    for mb in member_bots.iter().take(5) {
        avatar_stack = avatar_stack.child(build_bot_avatar(mb, 20.0, 6.0, None, t));
    }

    let host_name = state
        .store
        .host_slot(&channel.host_id)
        .map(|s| s.summary.name.clone())
        .unwrap_or_else(|| channel.host_id.0.clone());
    let host_dot = state
        .host_meta(&channel.host_id.0)
        .map(|h| h.dot.color(t.dark))
        .unwrap_or(t.primary_bg);

    let drawer_open = state.bots.channel_drawer_open;
    let mut settings_btn = el()
        .key("bot-channel-drawer-btn")
        .role("button")
        .label("群聊频道设置")
        .help("群聊频道设置")
        .cursor(t.interactive_cursor())
        .size(28.0, 28.0)
        .radius(8.0)
        .center()
        .fill(if drawer_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.bots.channel_drawer_open = !s.bots.channel_drawer_open;
            if s.bots.channel_drawer_open {
                if let Some(ch) = s.selected_bot_channel_summary().cloned() {
                    s.bots.channel_name_edit.replace_text(&ch.name);
                    s.bots.channel_topic_edit.replace_text(&ch.topic);
                }
            } else {
                s.bots.channel_delete_confirm_open = false;
            }
        })
        .child(icon(&icons::SETTINGS, 15.0).color(if drawer_open {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if !drawer_open {
        settings_btn = settings_btn.hover(t.hover).press(t.selected);
    }

    let header = row()
        .key("bot-channel-header")
        .w_full()
        .h(48.0)
        .px(18.0)
        .gap(10.0)
        .center_y()
        .child(
            el().size(24.0, 24.0)
                .radius(7.0)
                .fill(t.field_bg)
                .center()
                .child(text("#").font(t.ty_ui_semibold).color(t.text_primary)),
        )
        .child(
            text(channel.name.clone())
                .font(t.ty_ui_semibold)
                .color(t.text_primary)
                .truncate(),
        )
        .child(avatar_stack)
        .child(
            text(format!("{} 位 Bot", member_bots.len()))
                .font(t.ty_caption)
                .color(t.text_muted),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .h(24.0)
                .px(9.0)
                .gap(6.0)
                .radius(12.0)
                .center_y()
                .fill(t.field_bg)
                .child(el().size(6.0, 6.0).radius(3.0).fill(host_dot))
                .child(text(host_name).font(t.ty_small).color(t.text_secondary)),
        )
        .child(instant_interactive(settings_btn));

    // 2. Scrollable Multi-Bot IM Bubble Stream.
    let full_width = state.appearance.full_width_page;
    let mut stream_col = col()
        .key("bot-channel-messages-col")
        .w_full()
        .gap(14.0)
        .selection_group(true);
    if !full_width {
        stream_col = stream_col.max_w(TRANSCRIPT_DOCK_W);
    }

    if !channel.topic.trim().is_empty() {
        stream_col = stream_col.child(
            row().w_full().justify_center().child(
                el().px(12.0).py(5.0).radius(12.0).fill(t.field_bg).child(
                    text(channel.topic.clone())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .wrap(),
                ),
            ),
        );
    }

    if messages.is_empty() {
        stream_col = stream_col.child(
            col()
                .key("bot-channel-empty-messages")
                .w_full()
                .py(48.0)
                .gap(8.0)
                .items_center()
                .child(
                    text(format!("欢迎来到 #{}", channel.name))
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text("输入 @Bot名称 精准指派对应 Bot 协作，未 @ 时仅交由默认主协调 Bot（绝不群发风暴）。")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
        );
    } else {
        for msg in messages {
            stream_col = stream_col.child(build_channel_message_row(msg, &channel, state, t));
        }
    }

    let scroll_stage = col()
        .key("bot-channel-transcript")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(24.0)
        .py(18.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: true })
        .child(stream_col);

    // 3. Bottom Composer with `@mention` quick-insert bar.
    let mut mention_bar = row()
        .key("bot-channel-mention-bar")
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(text("快捷点名：").font(t.ty_small).color(t.text_muted));
    for mb in &member_bots {
        let dot_col = bot_avatar_color(&mb.avatar, &mb.slug);
        let handle = mb.name.clone();
        let pill = instant_interactive(
            row()
                .key(format!("bot-channel-mention-pill-{}", mb.id.0))
                .role("button")
                .label(format!("@{}", mb.name))
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .gap(5.0)
                .radius(12.0)
                .center_y()
                .fill(t.field_bg)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| s.insert_channel_mention(&handle))
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot_col))
                .child(
                    text(format!("@{}", mb.name))
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );
        mention_bar = mention_bar.child(pill);
    }

    let channel_sending = state
        .bots
        .channel_sending
        .contains(&(channel.host_id.clone(), channel.id.clone()));
    let can_send = !state.bots.channel_composer_edit.text.trim().is_empty() && !channel_sending;
    let send_btn = instant_interactive(
        el().key("bot-channel-send-btn")
            .role("button")
            .label("发送群聊消息")
            .cursor(t.interactive_cursor())
            .size(30.0, 30.0)
            .radius(15.0)
            .center()
            .fill(if can_send { t.primary_bg } else { t.field_bg })
            .on_press(|s: &mut DesktopState| s.send_bot_channel_message())
            .child(icon(&icons::ARROW_UP, 14.0).color(if can_send {
                t.primary_fg
            } else {
                t.text_muted
            })),
    );

    let placeholder = format!("在 #{} 发消息，输入 @ 点名特定 Bot…", channel.name);
    let input_box = row()
        .key("bot-channel-composer-box")
        .w_full()
        .min_h(44.0)
        .px(14.0)
        .py(7.0)
        .gap(8.0)
        .radius(22.0)
        .center_y()
        .fill(t.composer_bg)
        .border(0.5, t.control_border)
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextArea::new(&state.bots.channel_composer_edit)
                    .plain()
                    .label("群聊消息输入框")
                    .placeholder(placeholder)
                    .width(None)
                    .auto_grow(1, 5)
                    .on_edit(|s: &mut DesktopState| &mut s.bots.channel_composer_edit)
                    .on_key(|s: &mut DesktopState, ev, _tx| {
                        if ev.key == Key::Enter
                            && !ev.mods.shift
                            && s.bots.channel_composer_edit.preedit().is_none()
                        {
                            s.send_bot_channel_message();
                            return true;
                        }
                        false
                    })
                    .build(&t.kit),
            ),
        )
        .child(send_btn);

    let estop_banner = state
        .store
        .bots()
        .estop_for_host(&channel.host_id)
        .filter(|e| e.engaged)
        .map(|e| super::chat::build_estop_banner(&channel.host_id, e.reason.as_deref(), t));

    // Live channel status & pending NeedsYou approval strip for member Bots.
    let attention_members: Vec<(BotSummary, u32)> = member_bots
        .iter()
        .filter_map(|mb| {
            let cnt = state.bot_blocking_approval_count(&channel.host_id, &mb.id);
            (cnt > 0).then(|| (mb.clone(), cnt))
        })
        .collect();
    let pending_ids = state
        .bots
        .channel_pending_bots
        .get(&(channel.host_id.clone(), channel.id.clone()));
    let working_names: Vec<String> = member_bots
        .iter()
        .filter(|mb| {
            !mb.paused
                && pending_ids.is_some_and(|ids| ids.contains(&mb.id))
                && !attention_members.iter().any(|(ab, _)| ab.id == mb.id)
        })
        .map(|mb| mb.name.clone())
        .collect();

    let mut status_strip_rows: Vec<El> = Vec::new();
    for (mb, cnt) in &attention_members {
        let hid_jump = channel.host_id.clone();
        let bid_jump = mb.id.clone();
        let amber = crate::ui::theme::hex_rgb(0xD9, 0x77, 0x06);
        status_strip_rows.push(
            row()
                .key(format!("bot-channel-attention-{}", mb.id.0))
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .radius(10.0)
                .center_y()
                .fill(amber.alpha(if t.dark { 0.16 } else { 0.10 }))
                .border(0.5, amber.alpha(0.35))
                .child(icon(&icons::SHIELD_ALERT, 13.5).color(amber))
                .child(
                    text(format!(
                        "{} 有 {cnt} 项待你审批，批准后回复将自动回到本频道",
                        mb.name
                    ))
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .wrap(),
                )
                .child(pill_secondary_btn(
                    format!("bot-channel-goto-approve-{}", mb.id.0),
                    "前往审批",
                    None,
                    false,
                    t,
                    move |s| s.select_bot(hid_jump.clone(), bid_jump.clone()),
                )),
        );
    }
    if !working_names.is_empty() {
        let names = working_names.join("、");
        status_strip_rows.push(
            row()
                .key("bot-channel-working-strip")
                .w_full()
                .px(12.0)
                .py(6.0)
                .gap(7.0)
                .radius(10.0)
                .center_y()
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(t.success)
                        .a11y_hidden(),
                )
                .child(
                    text(format!("{names} 正在处理群聊任务…"))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0),
                ),
        );
    }

    let mut composer_dock = col().w_full().gap(8.0);
    if !full_width {
        composer_dock = composer_dock.max_w(TRANSCRIPT_DOCK_W);
    }
    for strip in status_strip_rows {
        composer_dock = composer_dock.child(strip);
    }
    if !member_bots.is_empty() {
        composer_dock = composer_dock.child(mention_bar);
    }
    composer_dock = composer_dock.child(input_box);

    col()
        .key("bot-channel-pane")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .fill(t.pane_bg)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .children(estop_banner)
        .child(scroll_stage)
        .child(
            col()
                .w_full()
                .px(24.0)
                .pt(8.0)
                .pb(16.0)
                .items_center()
                .child(composer_dock),
        )
}

fn build_channel_message_row(
    msg: &BotChannelMessage,
    channel: &BotChannelSummary,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let time_str = format_short_bot_time(&msg.created_at);
    match msg.author_kind {
        BotChannelAuthorKind::System => row()
            .key(format!("bot-channel-msg-{}", msg.id.0))
            .w_full()
            .justify_center()
            .child(
                el().px(12.0).py(5.0).radius(10.0).fill(t.field_bg).child(
                    text(msg.text.clone())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .wrap(),
                ),
            ),
        BotChannelAuthorKind::User => row()
            .key(format!("bot-channel-msg-{}", msg.id.0))
            .w_full()
            .justify_end()
            .child(
                col()
                    .max_w(GROUP_USER_BUBBLE_MAX_W)
                    .shrink()
                    .min_w(0.0)
                    .gap(4.0)
                    .items_end()
                    .child(
                        col()
                            .max_w(GROUP_USER_BUBBLE_MAX_W)
                            .min_w(44.0)
                            .shrink()
                            .px(14.0)
                            .py(9.5)
                            .radius(18.0)
                            .fill(t.cv_user_fill)
                            .child(
                                text(msg.text.clone())
                                    .font(t.ty_cv_ui)
                                    .color(t.text_primary)
                                    .wrap()
                                    .selectable(true),
                            ),
                    )
                    .child(text(time_str).font(t.ty_small).color(t.text_muted)),
            ),
        BotChannelAuthorKind::Bot => {
            let author_bot = msg
                .author_bot_id
                .as_ref()
                .and_then(|bid| state.store.bots().bot(&channel.host_id, bid));
            let avatar = if let Some(b) = author_bot {
                build_bot_avatar(b, 30.0, 9.0, None, t)
            } else {
                el().size(30.0, 30.0)
                    .radius(9.0)
                    .fill(t.field_bg)
                    .center()
                    .child(icon(&icons::BOT, 15.0).color(t.text_secondary))
            };
            let default_fill = if t.dark {
                Color::WHITE.alpha(0.068)
            } else {
                Color::BLACK.alpha(0.045)
            };
            let bubble_fill = author_bot
                .and_then(|b| b.avatar.chat_color_hex.as_deref())
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| hex_rgb(r, g, b).alpha(if t.dark { 0.16 } else { 0.095 }))
                .unwrap_or(default_fill);
            let name_color = author_bot
                .map(|b| bot_avatar_color(&b.avatar, &b.slug))
                .unwrap_or(t.text_secondary);

            let mut meta_row = row().gap(6.0).center_y().child(
                text(msg.author_name.clone())
                    .font(t.ty_caption)
                    .color(name_color),
            );
            if msg.handoff_depth >= 2 {
                meta_row = meta_row.child(
                    el().px(6.0).py(1.0).radius(6.0).fill(t.field_bg).child(
                        text(format!("接力 #{}", msg.handoff_depth - 1))
                            .font(t.ty_small)
                            .color(t.text_muted),
                    ),
                );
            }
            meta_row = meta_row.child(text(time_str).font(t.ty_small).color(t.text_muted));

            row()
                .key(format!("bot-channel-msg-{}", msg.id.0))
                .w_full()
                .gap(10.0)
                .items_start()
                .child(avatar)
                .child(
                    col()
                        .max_w(GROUP_BOT_BUBBLE_MAX_W)
                        .shrink()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(meta_row)
                        .child(el().px(14.0).py(10.0).radius(16.0).fill(bubble_fill).child(
                            render_styled_markdown(
                                format!("bot-ch-md-{}", msg.id.0),
                                &msg.text,
                                GROUP_BOT_BUBBLE_MAX_W - 28.0,
                                false,
                                state,
                                t,
                            ),
                        )),
                )
        }
    }
}

/// Builds the collapsible right flat-hairline Channel Settings Drawer (`320px`).
pub fn build_bot_channel_drawer(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(channel) = state.selected_bot_channel_summary().cloned() else {
        return el().w(0.0).h_full();
    };

    let host_bots: Vec<BotSummary> = state
        .store
        .bots()
        .all_bots()
        .into_iter()
        .filter(|b| b.host_id == channel.host_id)
        .cloned()
        .collect();

    let close_btn = instant_interactive(
        el().key("bot-channel-drawer-close")
            .role("button")
            .label("关闭频道设置")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.bots.channel_drawer_open = false;
                s.bots.channel_delete_confirm_open = false;
            })
            .child(icon(&icons::CLOSE, 14.0).color(t.text_muted)),
    );

    let header = row()
        .key("bot-channel-drawer-header")
        .w_full()
        .h(44.0)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .child(
            text("频道设置")
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(close_btn);

    // 1. Metadata group (macOS bordered card).
    let save_btn = pill_secondary_btn("bot-channel-meta-save-btn", "保存", None, false, t, |s| {
        s.save_channel_meta()
    });
    let meta_body = col()
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(10.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text("频道名称").font(t.ty_caption).color(t.text_muted))
                .child(bot_col_field_input(
                    10.0,
                    &state.bots.channel_name_edit,
                    "频道名称",
                    "例如：核心研发协作群",
                    t,
                    |s| &mut s.bots.channel_name_edit,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text("频道主题").font(t.ty_caption).color(t.text_muted))
                .child(bot_col_field_input(
                    10.0,
                    &state.bots.channel_topic_edit,
                    "频道主题",
                    "说明该群聊的协作目标…",
                    t,
                    |s| &mut s.bots.channel_topic_edit,
                )),
        );
    let meta_group = settings_group_section("频道信息", Some(save_btn), meta_body, t);

    // 2. Member Bots roster (macOS bordered card).
    let mut members_body = col().w_full();
    if host_bots.is_empty() {
        members_body = members_body.child(
            el().w_full().px(14.0).py(14.0).child(
                text("当前主机暂无可选 Bot")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, bot) in host_bots.iter().enumerate() {
            if idx > 0 {
                members_body = members_body.child(hairline(t.hairline).w_full());
            }
            let is_member = channel.member_bot_ids.contains(&bot.id);
            let bid = bot.id.clone();
            members_body = members_body.child(
                row()
                    .key(format!("bot-channel-member-{}", bot.id.0))
                    .w_full()
                    .min_h(52.0)
                    .px(14.0)
                    .py(10.0)
                    .gap(12.0)
                    .center_y()
                    .child(build_bot_avatar(bot, 26.0, 7.0, None, t))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                text(bot.name.clone())
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .child(
                                text(if bot.slug.eq_ignore_ascii_case(&bot.name) {
                                    format!("@{}", bot.slug)
                                } else {
                                    format!("@{} · @{}", bot.slug, bot.name)
                                })
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                            ),
                    )
                    .child(
                        Switch::new(is_member)
                            .flat()
                            .label("频道成员")
                            .hide_label()
                            .on_toggle(move |s: &mut DesktopState| {
                                s.toggle_channel_member(bid.clone());
                            })
                            .build(&t.kit),
                    ),
            );
        }
    }
    let members_group = settings_group_section("成员 Bot", None, members_body, t);

    // 3. Default coordinator Bot selector (zero broadcast storm rule).
    let mut def_pills = row().w_full().gap(4.0).flex_wrap();
    let none_active = channel.default_bot_id.is_none();
    let mut none_pill = el()
        .key("bot-channel-def-none")
        .role("button")
        .label("仅 @ 触发")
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
        .on_press(|s: &mut DesktopState| s.set_channel_default_bot(None))
        .child(text("仅 @ 触发").font(t.ty_caption).color(if none_active {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !none_active {
        none_pill = none_pill.hover(t.hover).press(t.selected);
    }
    def_pills = def_pills.child(instant_interactive(none_pill));

    for bot in host_bots
        .iter()
        .filter(|b| channel.member_bot_ids.contains(&b.id))
    {
        let active = channel.default_bot_id.as_ref() == Some(&bot.id);
        let bid = bot.id.clone();
        let mut pill = el()
            .key(format!("bot-channel-def-{}", bot.id.0))
            .role("button")
            .label(bot.name.clone())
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
            .on_press(move |s: &mut DesktopState| s.set_channel_default_bot(Some(bid.clone())))
            .child(text(bot.name.clone()).font(t.ty_caption).color(if active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !active {
            pill = pill.hover(t.hover).press(t.selected);
        }
        def_pills = def_pills.child(instant_interactive(pill));
    }

    let routing_body = col()
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .child(
            text("未 @ 指定 Bot 时仅交由主协调 Bot 响应；协作接力深度上限为 3 层，防循环风暴。")
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
        )
        .child(def_pills);
    let routing_group = settings_group_section("默认主协调 Bot", None, routing_body, t);

    // 4. Danger zone: Delete channel (macOS bordered card).
    let danger_body = if state.bots.channel_delete_confirm_open {
        col()
            .key("bot-channel-delete-confirm")
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(10.0)
            .child(
                text(format!("确定删除「#{}」及全部群聊记录？", channel.name))
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
            )
            .child(
                row()
                    .w_full()
                    .justify_end()
                    .gap(10.0)
                    .child(quiet_text_btn(
                        "bot-channel-del-cancel",
                        "取消",
                        t.text_muted,
                        t,
                        |s| s.bots.channel_delete_confirm_open = false,
                    ))
                    .child(quiet_text_btn(
                        "bot-channel-del-confirm",
                        "确认删除",
                        t.danger,
                        t,
                        |s| s.confirm_delete_selected_channel(),
                    )),
            )
    } else {
        row()
            .w_full()
            .min_h(50.0)
            .px(14.0)
            .py(10.0)
            .gap(8.0)
            .center_y()
            .child(icon(&icons::TRASH, 14.0).color(t.danger))
            .child(quiet_text_btn(
                "bot-channel-delete-btn",
                "删除群聊频道",
                t.danger,
                t,
                |s| s.bots.channel_delete_confirm_open = true,
            ))
    };
    let danger_group = settings_group_section("危险操作", None, danger_body, t);

    col()
        .key("bot-channel-drawer")
        .w(BOT_DRAWER_W)
        .min_w(BOT_DRAWER_W)
        .h_full()
        .fill(t.pane_bg)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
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
                .child(meta_group)
                .child(members_group)
                .child(routing_group)
                .child(danger_group),
        )
}

/// Mounts the centered "新建群聊频道" modal when `state.bots.channel_create_draft.open`.
pub fn mount_create_channel_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let draft = &state.bots.channel_create_draft;
    if !draft.open {
        return;
    }

    let scrim_alpha = if t.dark { 0.56 } else { 0.34 };
    layer.push(
        scrim::<DesktopState>("bot-channel-create-scrim", |s| {
            s.bots.dismiss_channel_create_modal();
        })
        .fill(Color::BLACK.alpha(scrim_alpha)),
    );

    let all_bots = state.store.bots().all_bots();
    let mut host_ids: Vec<pigcode_protocol::HostId> = Vec::new();
    for b in &all_bots {
        if !host_ids.contains(&b.host_id) {
            host_ids.push(b.host_id.clone());
        }
    }
    let host_bots: Vec<BotSummary> = all_bots
        .into_iter()
        .filter(|b| b.host_id.0 == draft.host_id)
        .cloned()
        .collect();

    let mut members_list = col().w_full().max_h(180.0).scroll(ScrollSpec {
        stick_bottom: false,
    });
    for (idx, bot) in host_bots.iter().enumerate() {
        if idx > 0 {
            members_list = members_list.child(hairline(t.hairline).w_full());
        }
        let selected = draft.member_bot_ids.contains(&bot.id);
        let bid = bot.id.clone();
        members_list = members_list.child(
            row()
                .key(format!("bot-channel-create-member-{}", bot.id.0))
                .w_full()
                .min_h(56.0)
                .py(11.0)
                .gap(10.0)
                .center_y()
                .child(build_bot_avatar(bot, 24.0, 7.0, None, t))
                .child(
                    text(bot.name.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    Switch::new(selected)
                        .flat()
                        .label("加入频道")
                        .hide_label()
                        .on_toggle(move |s: &mut DesktopState| {
                            let list = &mut s.bots.channel_create_draft.member_bot_ids;
                            if list.contains(&bid) {
                                list.retain(|id| id != &bid);
                            } else {
                                list.push(bid.clone());
                            }
                        })
                        .build(&t.kit),
                ),
        );
    }

    let mut body = col().w_full().gap(12.0);
    if host_ids.len() > 1 {
        let mut host_row = row().w_full().gap(4.0).flex_wrap();
        for hid in &host_ids {
            let active = draft.host_id == hid.0;
            let host_label = state
                .host_meta(&hid.0)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| hid.0.clone());
            let target_hid = hid.0.clone();
            let mut h_pill = el()
                .key(format!("bot-channel-create-host-{}", hid.0))
                .role("button")
                .label(host_label.clone())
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
                    if s.bots.channel_create_draft.host_id != target_hid {
                        s.bots.channel_create_draft.host_id = target_hid.clone();
                        s.bots.channel_create_draft.member_bot_ids.clear();
                        s.bots.channel_create_draft.default_bot_id = None;
                        s.bots.channel_create_draft.error = None;
                    }
                })
                .child(text(host_label).font(t.ty_caption).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                h_pill = h_pill.hover(t.hover).press(t.selected);
            }
            host_row = host_row.child(instant_interactive(h_pill));
        }
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(text("目标主机").font(t.ty_caption).color(t.text_muted))
                .child(host_row),
        );
    }
    body = body
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(text("频道名称").font(t.ty_caption).color(t.text_muted))
                .child(bot_col_field_input(
                    10.0,
                    &draft.name_edit,
                    "频道名称",
                    "例如：发布值班群 / 架构评审组",
                    t,
                    |s| &mut s.bots.channel_create_draft.name_edit,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("协作主题（可选）")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(bot_col_field_input(
                    10.0,
                    &draft.topic_edit,
                    "协作主题（可选）",
                    "描述群内多 Bot 的分工范围…",
                    t,
                    |s| &mut s.bots.channel_create_draft.topic_edit,
                )),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text("选择成员 Bot").font(t.ty_caption).color(t.text_muted))
                .child(members_list),
        );

    if let Some(err) = &draft.error {
        body = body.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
    }

    let modal = col()
        .key("bot-channel-create-modal")
        .role("dialog")
        .label("新建多 Bot 群聊频道")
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
                    text("新建多 Bot 群聊频道")
                        .font(t.ty_ui_semibold)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(instant_interactive(
                    el().key("bot-channel-create-close")
                        .role("button")
                        .label("关闭")
                        .cursor(t.interactive_cursor())
                        .size(26.0, 26.0)
                        .radius(6.0)
                        .center()
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| s.bots.dismiss_channel_create_modal())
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
                    "bot-channel-create-cancel",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.bots.dismiss_channel_create_modal(),
                ))
                .child(pill_primary_btn(
                    "bot-channel-create-submit",
                    if draft.submitting {
                        "创建中…"
                    } else {
                        "创建群聊"
                    },
                    t,
                    |s| s.submit_create_channel_draft(),
                )),
        );

    layer.push(
        el().key("bot-channel-create-wrap")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(modal),
    );
}
