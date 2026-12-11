//! OpenBot-inspired left Bot list (`ui/bots/list.rs`), mounted inside the unified secondary
//! sidebar when `state.nav == PrimaryNav::Bots`.

use pigcode_protocol::{BotChannelSummary, BotSummary};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{BotListFilter, DesktopState};
use crate::ui::bots::{build_bot_avatar, format_short_bot_time};
use crate::ui::icons;
use crate::ui::settings::{build_inline_choice_pill, instant_interactive, pill_primary_btn};
use crate::ui::theme::PigcodeTheme;

pub fn build_bot_list(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    // 1. Header row: rounded search pill + circular `+` button (matching OpenBot Screenshot 1).
    let search_pill = el()
        .key("bots-search-pill")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(30.0)
        .px(10.0)
        .radius(15.0)
        .center_y()
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&state.bots.search_edit)
                .plain()
                .label("搜索助手或群聊")
                .placeholder("搜索助手或群聊")
                .leading_icon(&icons::SEARCH)
                .text_style(t.ty_caption)
                .height(24.0)
                .width(None)
                .on_edit(|s: &mut DesktopState| &mut s.bots.search_edit)
                .build(&t.kit),
        );

    let add_btn = instant_interactive(
        el().key("bots-create-btn")
            .role("button")
            .label("新建助手或群聊")
            .help("新建助手或群聊")
            .cursor(t.interactive_cursor())
            .size(30.0, 30.0)
            .radius(15.0)
            .center()
            .fill(t.primary_bg)
            .on_press(|s: &mut DesktopState| {
                let open = !s.bots.create_menu_open;
                s.close_all_bot_popovers();
                s.bots.create_menu_open = open;
            })
            .child(icon(&icons::PLUS, 14.5).color(t.primary_fg)),
    );

    if state.bots.create_menu_open {
        layer.push(
            scrim::<DesktopState>("bots-create-menu-scrim", |s| {
                s.bots.create_menu_open = false
            })
            .fill(Color::TRANSPARENT),
        );
        let menu = col()
            .key("bots-create-menu")
            .w(160.0)
            .padding(5.0)
            .gap(2.0)
            .child(create_menu_item(
                "bots-new-assistant",
                "新建助手",
                &icons::BOT,
                t,
                |s| {
                    s.close_all_bot_popovers();
                    s.open_create_bot_modal();
                },
            ))
            .child(create_menu_item(
                "bots-channel-create-btn",
                "新建群聊",
                &icons::MESSAGE_SQUARE,
                t,
                |s| {
                    s.close_all_bot_popovers();
                    s.open_create_channel_modal();
                },
            ));
        layer.push(popover::anchored(
            &t.kit,
            popover::raised(&t.kit, menu, 10.0),
            "bots-create-btn",
            Placement::BottomEnd,
            5.0,
        ));
    }

    let header_row = row()
        .key("bots-list-header")
        .w_full()
        .px(10.0)
        .pt(10.0)
        .pb(6.0)
        .gap(8.0)
        .center_y()
        .child(search_pill)
        .child(add_btn);

    // 2. Filter strip: quiet inline choice pills `全部 | 未读 | 待处理` + optional ESTOP tag.
    let filter_pills = build_inline_choice_pill(
        "bots-list-filter",
        &[
            ("全部", BotListFilter::All),
            ("未读", BotListFilter::Unread),
            ("待处理", BotListFilter::NeedsYou),
        ],
        state.bots.filter,
        t,
        |s, filter| s.set_bot_list_filter(filter),
    );

    let mut filter_row = row()
        .key("bots-list-filter-row")
        .w_full()
        .px(10.0)
        .pb(8.0)
        .gap(6.0)
        .center_y()
        .child(filter_pills)
        .child(el().grow(1.0));

    if state.store.bots().any_host_estop_engaged() {
        filter_row = filter_row.child(
            row()
                .key("bots-list-estop-pill")
                .h(20.0)
                .px(6.0)
                .gap(4.0)
                .radius(10.0)
                .center_y()
                .fill(t.danger.alpha(0.14))
                .child(el().size(5.0, 5.0).radius(2.5).fill(t.danger))
                .child(text("急停").font(t.ty_small).color(t.danger)),
        );
    }

    // 3. Collect, filter, and sort cross-host Bots.
    let query = state.bots.search_edit.text.trim().to_ascii_lowercase();
    let all_bots = state.store.bots().all_bots();
    let multi_host = {
        let mut hosts = std::collections::HashSet::new();
        for b in &all_bots {
            hosts.insert(&b.host_id);
        }
        hosts.len() > 1
    };

    let filtered: Vec<&BotSummary> = all_bots
        .iter()
        .copied()
        .filter(|bot| {
            // P1 #29: Align list filter and sort priority with the left-rail badge (`NeedsYou` +
            // pending approvals/questions + pending learnings + unexpired DM pairings).
            let attention = state.bot_attention_count(&bot.host_id, &bot.id);
            let filter_ok = match state.bots.filter {
                BotListFilter::All => true,
                BotListFilter::Unread => attention > 0 || bot.main_unread || bot.side_unread_dot,
                BotListFilter::NeedsYou => attention > 0,
            };
            if !filter_ok {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            bot.name.to_ascii_lowercase().contains(&query)
                || bot.title.to_ascii_lowercase().contains(&query)
                || bot.description.to_ascii_lowercase().contains(&query)
                || bot
                    .last_preview
                    .as_deref()
                    .is_some_and(|p| p.to_ascii_lowercase().contains(&query))
        })
        .collect();

    let channels = state.store.bots().all_channels();
    let mut entries = Vec::new();
    for bot in filtered {
        entries.push((
            state.bot_attention_count(&bot.host_id, &bot.id),
            bot.updated_at.as_str(),
            bot.name.as_str(),
            bot.id.0.as_str(),
            build_bot_list_row(bot, multi_host, state, t),
        ));
    }
    for ch in &channels {
        let key = (ch.host_id.clone(), ch.id.clone());
        let unread = state.bots.selected_channel.as_ref() != Some(&key)
            && ch.last_message_at.as_ref().is_some_and(|at| {
                state
                    .bots
                    .channel_read_at
                    .get(&key)
                    .is_none_or(|seen| at > seen)
            });
        let attention = ch.needs_attention.unwrap_or_else(|| {
            state
                .store
                .bots()
                .channel_messages(&ch.host_id, &ch.id)
                .iter()
                .flat_map(|msg| &msg.dispatches)
                .any(|dispatch| {
                    dispatch.status.can_retry()
                        || dispatch
                            .thread_id
                            .as_ref()
                            .and_then(|id| state.store.thread(id))
                            .is_some_and(|th| th.pending_kind.is_some())
                })
        });
        if (state.bots.filter == BotListFilter::Unread && !unread && !attention)
            || (state.bots.filter == BotListFilter::NeedsYou && !attention)
        {
            continue;
        }
        if !query.is_empty()
            && ![
                ch.name.as_str(),
                ch.topic.as_str(),
                ch.last_message_preview.as_deref().unwrap_or(""),
            ]
            .iter()
            .any(|value| value.to_ascii_lowercase().contains(&query))
        {
            continue;
        }
        entries.push((
            u32::from(attention),
            ch.last_message_at.as_deref().unwrap_or(&ch.updated_at),
            ch.name.as_str(),
            ch.id.0.as_str(),
            build_channel_list_row(ch, state, t, unread),
        ));
    }
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(a.1))
            .then_with(|| a.2.cmp(b.2))
            .then_with(|| a.3.cmp(b.3))
    });

    // 4. Scrollable Bot rows or calm empty state.
    let mut body = col()
        .key("bots-list-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .py(8.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if all_bots.is_empty() && channels.is_empty() {
        body = body.child(
            col()
                .key("bots-list-empty")
                .w_full()
                .px(12.0)
                .py(36.0)
                .gap(10.0)
                .items_center()
                .child(icon(&icons::BOT, 26.0).color(t.text_muted.alpha(0.75)))
                .child(
                    text("还没有助手")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text("创建常驻 Bot 协助巡检仓库、隔离 Worktree 修复问题或定时值守")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                )
                .child(el().h(4.0))
                .child(pill_primary_btn(
                    "bots-empty-create-btn",
                    "创建第一个助手",
                    t,
                    |s| s.open_create_bot_modal(),
                )),
        );
    } else if entries.is_empty() {
        body = body.child(
            el().key("bots-list-no-match")
                .w_full()
                .px(12.0)
                .py(28.0)
                .center()
                .child(
                    text("没有匹配的对话")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    } else {
        body = body.children(entries.into_iter().map(|(_, _, _, _, item)| item));
    }

    col()
        .key("bots-sidebar")
        .w(state.sidebar_width)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .fill(t.pane_bg)
        .child(header_row)
        .child(filter_row)
        .child(hairline(t.hairline).w_full())
        .child(body)
}

fn create_menu_item(
    key: &'static str,
    name: &'static str,
    glyph: &'static rune::Icon,
    t: &PigcodeTheme,
    action: fn(&mut DesktopState),
) -> El {
    instant_interactive(
        row()
            .key(key)
            .role("button")
            .label(name)
            .w_full()
            .h(32.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .on_press(action)
            .child(icon(glyph, 15.0).color(t.text_secondary))
            .child(text(name).font(t.ty_ui).color(t.text_primary)),
    )
}

fn build_bot_list_row(
    bot: &BotSummary,
    multi_host: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let selected = state.bots.selected_channel.is_none()
        && state.bots.selected_bot.as_ref() == Some(&(bot.host_id.clone(), bot.id.clone()));

    let host_dot_color = if multi_host {
        state.host_meta(&bot.host_id.0).map(|h| h.dot.color(t.dark))
    } else {
        None
    };

    let avatar = build_bot_avatar(bot, 36.0, 10.0, host_dot_color, t);
    let time_str = format_short_bot_time(&bot.updated_at);

    let preview_str = bot
        .last_preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = bot.title.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .or_else(|| {
            let trimmed = bot.description.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .unwrap_or("随时可以发消息");

    let needs_you_count = state.bot_attention_count(&bot.host_id, &bot.id);
    let trailing_indicator = if needs_you_count > 0 {
        let count_str = if needs_you_count > 99 {
            "99+".to_owned()
        } else {
            needs_you_count.to_string()
        };
        Some(
            el().key(format!("bot-needs-badge-{}-{}", bot.host_id.0, bot.id.0))
                .min_w(18.0)
                .h(18.0)
                .px(5.0)
                .radius(9.0)
                .center()
                .fill(crate::ui::theme::hex_rgb(0xD9, 0x77, 0x06))
                .child(text(count_str).font(t.ty_small).color(Color::WHITE)),
        )
    } else if bot.paused {
        Some(
            el().px(5.0)
                .py(1.0)
                .radius(5.0)
                .fill(t.settings_badge_bg)
                .child(text("已暂停").font(t.ty_small).color(t.text_muted)),
        )
    } else if bot.side_unread_dot
        || (bot.main_unread && !(selected && state.bots.active_side_thread_id.is_none()))
    {
        Some(
            el().size(6.5, 6.5)
                .radius(3.25)
                .fill(t.primary_bg)
                .a11y_hidden(),
        )
    } else {
        None
    };

    let top_line = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(bot.name.clone())
                .font(t.ty_ui)
                .color(if selected {
                    t.text_primary
                } else {
                    t.text_body
                })
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(text(time_str).font(t.ty_small).color(t.text_muted));

    let bottom_line = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(preview_str.to_owned())
                .font(t.ty_caption)
                .color(t.text_muted)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .children(trailing_indicator);

    let hid = bot.host_id.clone();
    let bid = bot.id.clone();
    let mut item = row()
        .key(format!("bot-row-{}-{}", bot.host_id.0, bot.id.0))
        .role("button")
        .label(bot.name.clone())
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .cursor(t.interactive_cursor())
        .fill(if selected {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_bot(hid.clone(), bid.clone());
        })
        .child(avatar)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(top_line)
                .child(bottom_line),
        );

    if !selected {
        item = item.hover(t.hover).press(t.selected);
    }

    instant_interactive(item)
}

fn build_channel_list_row(
    ch: &BotChannelSummary,
    state: &DesktopState,
    t: &PigcodeTheme,
    unread: bool,
) -> El {
    let selected =
        state.bots.selected_channel.as_ref() == Some(&(ch.host_id.clone(), ch.id.clone()));
    let preview = ch
        .last_message_preview
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let tp = ch.topic.trim();
            (!tp.is_empty()).then_some(tp)
        })
        .unwrap_or("还没有消息");
    let time_str = format_short_bot_time(ch.last_message_at.as_deref().unwrap_or(&ch.created_at));
    let avatar = super::build_channel_avatar(ch, state, 36.0, t);
    let hid = ch.host_id.clone();
    let cid = ch.id.clone();
    let mut item = row()
        .key(format!("bot-channel-row-{}-{}", ch.host_id.0, ch.id.0))
        .role("button")
        .label(format!("群聊 · {}", ch.name))
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .cursor(t.interactive_cursor())
        .fill(if selected {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_bot_channel(hid.clone(), cid.clone());
        })
        .child(avatar)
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
                            text(ch.name.clone())
                                .font(t.ty_ui)
                                .color(if selected {
                                    t.text_primary
                                } else {
                                    t.text_body
                                })
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .children(
                            unread.then(|| el().size(6.0, 6.0).radius(3.0).fill(t.primary_bg)),
                        )
                        .child(text(time_str).font(t.ty_small).color(t.text_muted)),
                )
                .child(
                    text(preview.to_owned())
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                ),
        );

    if !selected {
        item = item.hover(t.hover).press(t.selected);
    }
    instant_interactive(item)
}
