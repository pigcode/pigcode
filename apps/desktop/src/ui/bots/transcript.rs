//! OpenBot-inspired IM conversation stream for Desktop Bots (`ui/bots/transcript.rs`):
//! - Centered day/time markers (`今天 17:38`, `昨天 09:15`, `12月5日 14:20`) with 30-min grouping.
//! - Interactive New-Bot welcome onboarding bubble (`我是 <Bot>… 想先从哪件事开始？` + quick
//!   starter prompt chips + `- 跳过` / `- 已跳过` companion bubble).
//! - Right-aligned rounded user bubbles with quote-reply callouts, attached image thumbnails,
//!   `$skill` badges, and quiet copy/quote actions.
//! - Left-aligned rounded Bot bubbles with optional per-Bot `chat_color_hex` tint, shrink-wrap
//!   sizing for crisp short replies, full `render_styled_markdown` for rich lists/code/tables,
//!   bottom-edge emoji reaction pills, and inline `☺ / ↩ / ⋯ / N 个步骤 M 秒 ›` controls.
//! - Compact expandable OpenBot-style `AgentStepList` right underneath the bubble (never a
//!   full-width IDE top hairline separator).

use chrono::{DateTime, Local};
use pigcode_client::{ProjectedTurn, ToolStatus, TurnStatus, TurnWorkItem};
use pigcode_protocol::{BotSummary, HostId, NoticeLevel, ThreadId};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, popover, scrim};

use crate::state::{BOT_REACTION_EMOJIS, BotDrawerPage, DesktopState, SettingsSection};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};
use crate::ui::transcript::{TRANSCRIPT_DOCK_W, plain_preview, render_styled_markdown};

const IM_DAY_GAP_SECS: i64 = 30 * 60;
const BOT_BUBBLE_MAX_W: f32 = 580.0;
const USER_BUBBLE_MAX_W: f32 = 520.0;

/// Renders the active Bot conversation as an OpenBot-faithful IM bubble stream.
pub fn build_bot_im_transcript(
    bot: &BotSummary,
    state: &DesktopState,
    thread_id: &ThreadId,
    running: bool,
    is_side_thread: bool,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    crate::ui::transcript::mount_user_message_menu(state, false, t, layer);

    let full_width = state.appearance.full_width_page;
    let stage_w = crate::ui::transcript::effective_transcript_stage_width(state);
    let padding = if stage_w < 500.0 { 12.0 } else { 24.0 };
    let available = (stage_w - 2.0 * padding - 2.0).max(1.0);
    let column_w = if full_width {
        available
    } else {
        available.min(TRANSCRIPT_DOCK_W)
    };
    let bot_bubble_max_w = if full_width {
        (column_w * 0.82).max(BOT_BUBBLE_MAX_W).min(column_w)
    } else {
        column_w.min(BOT_BUBBLE_MAX_W)
    };
    let user_bubble_max_w = (column_w * 0.86).min(USER_BUBBLE_MAX_W);

    let mut column = col()
        .key("bot-im-transcript-column")
        .w_full()
        .gap(14.0)
        .selection_group(true);
    if !full_width {
        column = column.max_w(TRANSCRIPT_DOCK_W);
    }

    let visible_turns: Vec<ProjectedTurn> = state
        .store
        .timeline(thread_id)
        .map(|tl| tl.projected_turns())
        .unwrap_or_default();

    if visible_turns.is_empty() && !running {
        column = column.child(build_bot_welcome_stage(
            bot,
            state,
            is_side_thread,
            bot_bubble_max_w,
            t,
        ));
    } else {
        let mut prev_ts: Option<String> = None;
        for (idx, turn) in visible_turns.iter().enumerate() {
            let curr_ts = turn.started_at.clone().or_else(|| turn.ended_at.clone());
            if let Some(ts) = curr_ts.as_deref()
                && let Some(marker) = format_day_marker(prev_ts.as_deref(), ts)
            {
                column = column.child(build_day_marker_row(format!("bot-im-day-{idx}"), marker, t));
            }
            if curr_ts.is_some() {
                prev_ts = curr_ts;
            }

            // 1. Right-aligned User Bubble
            if turn.user_text.is_some()
                || !turn.user_attachments.is_empty()
                || !turn.user_skill_refs.is_empty()
            {
                column = column.child(build_bot_user_row(
                    thread_id,
                    turn,
                    user_bubble_max_w,
                    state,
                    t,
                ));
            }

            // 2. Left-aligned Bot Assistant Bubble (or live running activity / failure error row)
            let has_bot_content = turn.answer.is_some()
                || !turn.work.is_empty()
                || !turn.notices.is_empty()
                || turn.error.is_some()
                || matches!(turn.status, TurnStatus::Failed | TurnStatus::Interrupted)
                || !turn.status.is_ended();
            if has_bot_content {
                column = column.child(build_bot_assistant_row(
                    bot,
                    thread_id,
                    turn,
                    bot_bubble_max_w,
                    state,
                    t,
                    layer,
                ));
            }
        }

        let any_turn_active = visible_turns.iter().any(|turn| !turn.status.is_ended());
        if running && !any_turn_active {
            column = column.child(build_live_thinking_bubble(bot, None, bot_bubble_max_w, t));
        }
    }

    column = column.child(
        el().key("bot-im-bottom-spacer")
            .w_full()
            .h(18.0)
            .a11y_hidden(),
    );

    let scroller = col()
        .key(format!("bot-transcript-scroll-{}", thread_id.0))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .px(padding)
        .pt(8.0)
        .pb(16.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: state.bots.chat_stick_bottom,
        })
        .on_at_bottom_if(|s: &mut DesktopState, at| {
            let changed = s.bots.chat_stick_bottom != at;
            s.bots.chat_stick_bottom = at;
            changed
        })
        .child(column);

    el().key("bot-transcript-stage")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .on_layout_tx(|s: &mut DesktopState, rect, tx| {
            if rect[2] > 60.0 && (s.transcript_stage_width - rect[2]).abs() > 0.5 {
                s.transcript_stage_width = rect[2];
            } else {
                tx.live_only();
            }
        })
        .child(scroller)
}

/// Resolves the Bot bubble fill and optional soft hairline border from `bot.avatar.chat_color_hex`.
fn bot_bubble_colors(bot: &BotSummary, t: &PigcodeTheme) -> (Color, Option<Color>) {
    if let Some(hex) = bot.avatar.chat_color_hex.as_deref()
        && let Some((r, g, b)) = parse_hex_rgb(hex)
    {
        let tint = hex_rgb(r, g, b);
        let fill = tint.alpha(if t.dark { 0.16 } else { 0.095 });
        let border = tint.alpha(if t.dark { 0.28 } else { 0.18 });
        return (fill, Some(border));
    }
    let fill = if t.dark {
        Color::WHITE.alpha(0.068)
    } else {
        Color::BLACK.alpha(0.045)
    };
    (fill, None)
}

fn build_day_marker_row(key: String, label: String, t: &PigcodeTheme) -> El {
    el().key(key)
        .w_full()
        .py(6.0)
        .center()
        .child(text(label).font(t.ty_small).color(t.text_muted.alpha(0.85)))
}

fn build_bot_welcome_stage(
    bot: &BotSummary,
    state: &DesktopState,
    is_side_thread: bool,
    max_w: f32,
    t: &PigcodeTheme,
) -> El {
    if is_side_thread {
        return el()
            .key("bot-topic-empty")
            .w_full()
            .py(16.0)
            .center()
            .child(
                text("发送第一条消息，开始这个话题。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            );
    }

    let now_label = format!("今天 {}", Local::now().format("%H:%M"));
    let (bubble_fill, bubble_border) = bot_bubble_colors(bot, t);

    let dismissed = state
        .bots
        .welcome_dismissed_bots
        .contains(&(bot.host_id.clone(), bot.id.clone()));

    let desc_clause = if bot.description.trim().is_empty() {
        "可以帮你处理仓库巡检、并行代码任务、定时例程和日常事务。".to_owned()
    } else {
        let trimmed = bot.description.trim();
        if trimmed.ends_with('。') || trimmed.ends_with('.') {
            trimmed.to_owned()
        } else {
            format!("{trimmed}。")
        }
    };
    let name_sep = if bot
        .name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        " "
    } else {
        ""
    };
    let greeting = format!(
        "我是{name_sep}{}，{desc_clause}想先从哪件事开始？",
        bot.name
    );

    let mut welcome_card = col()
        .key("bot-welcome-card")
        .w(max_w.min(520.0))
        .max_w(max_w)
        .min_w(0.0)
        .shrink()
        .px(16.0)
        .py(13.0)
        .gap(10.0)
        .radius(18.0)
        .fill(bubble_fill)
        .child(
            text(greeting)
                .font(t.ty_cv_ui)
                .color(if dismissed {
                    t.text_secondary
                } else {
                    t.text_primary
                })
                .wrap(),
        );
    if let Some(b) = bubble_border {
        welcome_card = welcome_card.border(0.5, b);
    }

    if dismissed {
        welcome_card = welcome_card.child(
            row()
                .key("bot-welcome-skipped-badge")
                .gap(6.0)
                .center_y()
                .child(
                    el().size(18.0, 18.0)
                        .radius(5.0)
                        .fill(if t.dark {
                            Color::WHITE.alpha(0.08)
                        } else {
                            Color::BLACK.alpha(0.06)
                        })
                        .center()
                        .child(icon(&icons::MINUS, 10.0).color(t.text_muted)),
                )
                .child(text("已跳过").font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        let starters = [
            "帮我检查当前仓库状态与潜在风险",
            "给我创建一个定时巡检例程",
            "介绍一下你的职责边界与工作方式",
        ];
        let mut chips = row().w_full().min_w(0.0).gap(6.0).flex_wrap();
        for (idx, prompt) in starters.iter().enumerate() {
            let prompt_owned = (*prompt).to_owned();
            chips = chips.child(instant_interactive(
                el().key(format!("bot-welcome-starter-{idx}"))
                    .role("button")
                    .label(prompt_owned.clone())
                    .max_w((max_w.min(520.0) - 32.0).max(1.0))
                    .min_w(0.0)
                    .shrink()
                    .cursor(t.interactive_cursor())
                    .px(10.0)
                    .py(5.5)
                    .radius(14.0)
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.send_bot_starter_prompt(prompt_owned.clone());
                    })
                    .child(
                        text(*prompt)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .wrap(),
                    ),
            ));
        }

        let skip_btn = instant_interactive(
            row()
                .key("bot-welcome-skip-btn")
                .role("button")
                .label("跳过引导")
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(6.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.dismiss_bot_welcome())
                .child(icon(&icons::MINUS, 10.5).color(t.text_muted))
                .child(text("跳过").font(t.ty_caption).color(t.text_muted)),
        );

        welcome_card = welcome_card.child(chips).child(row().child(skip_btn));
    }

    let mut stage = col()
        .key("bot-im-welcome-stage")
        .w_full()
        .gap(12.0)
        .child(build_day_marker_row(
            "bot-welcome-day-marker".into(),
            now_label,
            t,
        ))
        .child(row().w_full().justify_start().child(welcome_card));

    if dismissed {
        let mut ready_bubble = el()
            .key("bot-welcome-ready-bubble")
            .max_w(max_w)
            .min_w(0.0)
            .shrink()
            .px(15.0)
            .py(10.0)
            .radius(18.0)
            .fill(bubble_fill)
            .child(
                text("随时可以给我发消息，想做什么都行。")
                    .font(t.ty_cv_ui)
                    .color(t.text_primary)
                    .selectable(true),
            );
        if let Some(b) = bubble_border {
            ready_bubble = ready_bubble.border(0.5, b);
        }
        stage = stage.child(row().w_full().justify_start().child(ready_bubble));
    }

    stage
}

fn build_bot_user_row(
    thread_id: &ThreadId,
    turn: &ProjectedTurn,
    max_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let raw_body = turn.user_text.as_deref().unwrap_or("");
    let (quote_line, main_body) = split_quoted_reply(raw_body);
    let msg_key = format!("user:{}", turn.key);
    let copy_key = format!("bot-copy:{msg_key}");
    let is_copied = state.is_copied_feedback_active(&copy_key);

    let mut bubble = col()
        .key(format!("bot-user-bubble-{}", turn.key))
        .max_w(max_w)
        .min_w(0.0)
        .shrink()
        .px(14.0)
        .py(9.5)
        .gap(7.0)
        .radius(18.0)
        .fill(t.cv_user_fill);

    // Optional quoted reference callout at top of user bubble.
    if let Some(q) = quote_line {
        bubble = bubble.child(
            row()
                .w_full()
                .gap(7.0)
                .px(8.0)
                .py(5.0)
                .radius(10.0)
                .fill(if t.dark {
                    Color::WHITE.alpha(0.06)
                } else {
                    Color::BLACK.alpha(0.045)
                })
                .child(
                    el().w(2.0)
                        .min_h(16.0)
                        .radius(1.0)
                        .fill(t.text_muted.alpha(0.6))
                        .a11y_hidden(),
                )
                .child(
                    text(q)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    // Optional attached image thumbnails inside user bubble.
    if !turn.user_attachments.is_empty() {
        let mut grid = row().gap(6.0).flex_wrap();
        for att in &turn.user_attachments {
            let cached = state.attachment_images.get(&att.id.0).cloned();
            let mut tile = el()
                .key(format!("bot-user-att-{}", att.id.0))
                .size(92.0, 74.0)
                .radius(10.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .clip_rounded(10.0);
            if let Some(img) = cached.filter(|i| i.is_ready()) {
                let title = att.file_name.clone();
                let open_img = img.clone();
                tile = tile
                    .role("button")
                    .label(format!("查看大图 {title}"))
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| {
                        s.open_image_lightbox(title.clone(), open_img.clone());
                    })
                    .child(
                        el().w_full()
                            .h_full()
                            .pixels_fit(img.pixels(), rune::SurfaceFit::Fill),
                    );
            } else {
                tile = tile.center().child(
                    col()
                        .items_center()
                        .gap(3.0)
                        .child(icon(&icons::FILE_IMAGE, 16.0).color(t.text_muted))
                        .child(
                            text(att.file_name.clone())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate()
                                .max_w(80.0),
                        ),
                );
            }
            grid = grid.child(tile);
        }
        bubble = bubble.child(grid);
    }

    // Optional `$skill` chips.
    if !turn.user_skill_refs.is_empty() {
        let mut skills_row = row().gap(5.0).flex_wrap();
        for skill in &turn.user_skill_refs {
            skills_row = skills_row.child(
                row()
                    .key(format!("bot-user-skill-{}-{}", turn.key, skill.id))
                    .h(20.0)
                    .px(7.0)
                    .gap(3.0)
                    .center_y()
                    .radius(10.0)
                    .fill(t.primary_bg.alpha(if t.dark { 0.22 } else { 0.12 }))
                    .child(icon(&icons::SPARK, 10.0).color(t.primary_bg))
                    .child(
                        text(format!("${}", skill.name))
                            .font(t.ty_small)
                            .color(t.text_primary),
                    ),
            );
        }
        bubble = bubble.child(skills_row);
    }

    if !main_body.is_empty() {
        bubble = bubble.child(
            text(main_body.to_owned())
                .font(t.ty_cv_ui)
                .color(t.text_primary)
                .wrap()
                .selectable(true),
        );
    }

    let copy_text = raw_body.to_owned();
    let copy_key_click = copy_key.clone();
    let quote_key = msg_key.clone();
    let quote_preview = plain_preview(main_body);

    let copy_btn = instant_interactive(
        el().key(format!("bot-user-copy-{}", turn.key))
            .role("button")
            .label("复制消息")
            .help(if is_copied { "已复制" } else { "复制" })
            .help_above()
            .cursor(t.interactive_cursor())
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.copy(copy_text.clone());
                s.mark_copied(copy_key_click.clone(), "已复制消息");
            })
            .child(
                icon(
                    if is_copied {
                        &icons::CHECK
                    } else {
                        &icons::COPY
                    },
                    12.5,
                )
                .color(if is_copied { t.success } else { t.text_muted }),
            ),
    );

    let reply_btn = instant_interactive(
        el().key(format!("bot-user-reply-{}", turn.key))
            .role("button")
            .label("引用回复")
            .help("引用回复")
            .help_above()
            .cursor(t.interactive_cursor())
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(move |s: &mut DesktopState| {
                s.set_bot_reply_quote(quote_key.clone(), "你".into(), quote_preview.clone());
            })
            .child(icon(&icons::REPLY, 12.5).color(t.text_muted)),
    );

    let _ = thread_id;
    let quick_actions = row()
        .gap(2.0)
        .center_y()
        .group_opacity(0.0, 1.0)
        .child(copy_btn)
        .child(reply_btn);

    row()
        .key(format!("bot-im-user-row-{}", turn.key))
        .w_full()
        .justify_end()
        .items_end()
        .gap(6.0)
        .hover_group_pointer()
        .child(quick_actions)
        .child(bubble)
}

fn build_bot_assistant_row(
    bot: &BotSummary,
    thread_id: &ThreadId,
    turn: &ProjectedTurn,
    bubble_max_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let answer_text = turn
        .answer
        .as_ref()
        .map(|a| a.text.as_str())
        .unwrap_or("")
        .trim();
    // Some CLIs repeat the same API failure as assistant text, a failed run,
    // and a rate_limit notice. Preserve any partial answer and the raw event log.
    let duplicate_error = turn.status == TurnStatus::Failed
        && turn
            .error
            .as_deref()
            .is_some_and(|err| is_repeated_api_error(answer_text, err));
    let answer_text = if duplicate_error { "" } else { answer_text };
    let answer_streaming = turn.answer.as_ref().is_some_and(|a| a.streaming);
    let is_live = !turn.status.is_ended();

    let step_count = count_turn_steps(turn);
    let duration_secs = turn_duration_secs(turn);
    let turn_step_key = format!("{}:{}", thread_id.0, turn.key);
    let steps_expanded = state.bots.expanded_step_turns.contains(&turn_step_key);

    // While live with no answer text yet, render a warm OpenBot live activity bubble.
    if answer_text.is_empty() && is_live {
        let live_summary = latest_live_step_summary(&turn.work);
        let mut live_col = col()
            .key(format!("bot-im-live-row-{}", turn.key))
            .w_full()
            .gap(6.0)
            .child(build_live_thinking_bubble(
                bot,
                live_summary.as_deref(),
                bubble_max_w,
                t,
            ));
        if step_count > 0 {
            let toggle_key = turn_step_key.clone();
            live_col = live_col.child(row().pl(4.0).child(build_step_pill_button(
                format!("bot-step-pill-{}", turn.key),
                step_count,
                duration_secs,
                true,
                steps_expanded,
                t,
                move |s| s.toggle_bot_turn_steps(toggle_key.clone()),
            )));
            if steps_expanded {
                live_col = live_col.child(build_agent_step_list(turn, bubble_max_w, t));
            }
        }
        return live_col;
    }

    let (bubble_fill, bubble_border) = bot_bubble_colors(bot, t);
    let msg_key = format!("bot:{}", turn.key);
    let is_highlighted = state
        .bots
        .highlighted_message_key
        .as_ref()
        .is_some_and(|(tid, mk)| tid == thread_id && mk == &msg_key);
    let compact_plain = !answer_text.is_empty() && is_compact_plain_reply(answer_text);

    // 1. Bot Bubble body (shrink-wraps tightly for short plain replies, rich Markdown otherwise).
    let bubble_el = if !answer_text.is_empty() {
        let mut bubble = if compact_plain {
            el().key(format!("bot-msg-bubble-{}", turn.key))
                .max_w(bubble_max_w)
                .min_w(0.0)
                .shrink()
                .px(15.0)
                .py(10.0)
                .radius(18.0)
                .fill(bubble_fill)
                .child(
                    text(answer_text.to_owned())
                        .font(t.ty_cv_ui)
                        .color(t.text_primary)
                        .wrap()
                        .selectable(true),
                )
        } else {
            let inner_w = (bubble_max_w - 32.0).max(1.0);
            let md = render_styled_markdown(
                format!("bot-md-{}-{}", thread_id.0, turn.key),
                answer_text,
                inner_w,
                answer_streaming,
                state,
                t,
            );
            col()
                .key(format!("bot-msg-bubble-{}", turn.key))
                .max_w(bubble_max_w)
                .min_w(0.0)
                .shrink()
                .px(16.0)
                .py(12.0)
                .radius(18.0)
                .fill(bubble_fill)
                .child(md)
        };
        if is_highlighted {
            bubble = bubble.border(1.5, t.primary_bg);
        } else if let Some(b) = bubble_border {
            bubble = bubble.border(0.5, b);
        }
        Some(bubble)
    } else if turn.status == TurnStatus::Interrupted
        || (turn.status == TurnStatus::Failed && turn.error.is_none())
    {
        let label = if turn.status == TurnStatus::Interrupted {
            "已停止本次回复。"
        } else if step_count > 0 {
            "本次运行未生成回复，请展开步骤查看详情。"
        } else {
            "本次运行失败，未返回更多详情。"
        };
        let mut bubble = el()
            .key(format!("bot-msg-bubble-{}", turn.key))
            .max_w(bubble_max_w)
            .min_w(0.0)
            .shrink()
            .px(14.0)
            .py(10.0)
            .radius(18.0)
            .fill(bubble_fill)
            .child(text(label).font(t.ty_caption).color(t.text_muted));
        if is_highlighted {
            bubble = bubble.border(1.5, t.primary_bg);
        } else if let Some(b) = bubble_border {
            bubble = bubble.border(0.5, b);
        }
        Some(bubble)
    } else {
        None
    };

    // 2. Inline action cluster: ☺ (reaction) · ↩ (reply) · ⋯ (more) · N 个步骤 M 秒 ›
    let react_anchor = format!("bot-react-btn-{}", turn.key);
    let more_anchor = format!("bot-more-btn-{}", turn.key);
    let react_open = state.bots.reaction_picker_key.as_deref() == Some(msg_key.as_str());
    let more_open = state.bots.message_more_menu_key.as_deref() == Some(msg_key.as_str());
    let is_pinned = state
        .bots
        .pinned_messages
        .get(&(bot.host_id.clone(), thread_id.clone()))
        .is_some_and(|list| list.iter().any(|p| p.message_key == msg_key));

    let msg_key_react = msg_key.clone();
    let mut react_btn = el()
        .key(react_anchor.clone())
        .role("button")
        .label("表情回应")
        .help("表情回应")
        .help_above()
        .cursor(t.interactive_cursor())
        .size(24.0, 24.0)
        .radius(12.0)
        .center()
        .fill(if react_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            let next = if s.bots.reaction_picker_key.as_deref() == Some(msg_key_react.as_str()) {
                None
            } else {
                Some(msg_key_react.clone())
            };
            s.close_all_bot_popovers();
            s.bots.reaction_picker_key = next;
        })
        .child(icon(&icons::SMILE, 13.0).color(t.text_muted));
    if !react_open {
        react_btn = react_btn.hover(t.hover).press(t.selected);
    }

    let quote_key = msg_key.clone();
    let quote_author = bot.name.clone();
    let quote_preview = plain_preview(answer_text);
    let reply_btn = instant_interactive(
        el().key(format!("bot-reply-btn-{}", turn.key))
            .role("button")
            .label("引用回复")
            .help("引用回复")
            .help_above()
            .cursor(t.interactive_cursor())
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .hover(t.hover)
            .press(t.selected)
            .on_press(move |s: &mut DesktopState| {
                s.set_bot_reply_quote(
                    quote_key.clone(),
                    quote_author.clone(),
                    quote_preview.clone(),
                );
            })
            .child(icon(&icons::REPLY, 13.0).color(t.text_muted)),
    );

    let msg_key_more = msg_key.clone();
    let mut more_btn = el()
        .key(more_anchor.clone())
        .role("button")
        .label("更多操作")
        .help("更多")
        .help_above()
        .cursor(t.interactive_cursor())
        .size(24.0, 24.0)
        .radius(12.0)
        .center()
        .fill(if more_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            let next = if s.bots.message_more_menu_key.as_deref() == Some(msg_key_more.as_str()) {
                None
            } else {
                Some(msg_key_more.clone())
            };
            s.close_all_bot_popovers();
            s.bots.message_more_menu_key = next;
        })
        .child(icon(&icons::MORE_HORIZONTAL, 13.5).color(t.text_muted));
    if !more_open {
        more_btn = more_btn.hover(t.hover).press(t.selected);
    }

    if react_open {
        mount_reaction_picker_popover(thread_id.clone(), msg_key.clone(), react_anchor, t, layer);
    }
    if more_open {
        mount_message_more_popover(
            bot.host_id.clone(),
            thread_id.clone(),
            msg_key.clone(),
            bot.name.clone(),
            answer_text.to_owned(),
            is_pinned,
            step_count > 0,
            turn_step_key.clone(),
            steps_expanded,
            more_anchor,
            t,
            layer,
        );
    }

    let mut action_cluster = row()
        .key(format!("bot-msg-actions-{}", turn.key))
        .gap(3.0)
        .center_y()
        .child(instant_interactive(react_btn))
        .child(reply_btn)
        .child(instant_interactive(more_btn));

    if is_pinned {
        action_cluster = action_cluster.child(
            row()
                .pl(4.0)
                .gap(3.0)
                .center_y()
                .child(icon(&icons::PIN, 11.0).color(t.text_muted))
                .child(text("已置顶").font(t.ty_small).color(t.text_muted)),
        );
    }

    if step_count > 0 || duration_secs.is_some() {
        let toggle_key = turn_step_key.clone();
        action_cluster =
            action_cluster
                .child(el().w(4.0).a11y_hidden())
                .child(build_step_pill_button(
                    format!("bot-step-pill-{}", turn.key),
                    step_count,
                    duration_secs,
                    is_live,
                    steps_expanded,
                    t,
                    move |s| s.toggle_bot_turn_steps(toggle_key.clone()),
                ));
    }

    let mut container = col()
        .key(format!("bot-im-assistant-row-{}", turn.key))
        .w_full()
        .gap(5.0);

    // OpenBot's signature geometry:
    // - Short compact bubble: actions & `N 个步骤 M 秒 ›` sit right BESIDE the bubble!
    // - Multi-line/rich Markdown bubble: actions & `N 个步骤 M 秒 ›` sit cleanly right BELOW the bubble.
    if let Some(bubble) = bubble_el {
        if compact_plain {
            container = container.child(
                row()
                    .key(format!("bot-im-compact-wrap-{}", turn.key))
                    .w_full()
                    .justify_start()
                    .items_center()
                    .gap(8.0)
                    .flex_wrap()
                    .child(bubble)
                    .child(action_cluster),
            );
        } else {
            container = container
                .child(
                    row()
                        .key(format!("bot-im-bubble-wrap-{}", turn.key))
                        .w_full()
                        .justify_start()
                        .child(bubble),
                )
                .child(
                    row()
                        .key(format!("bot-im-actions-wrap-{}", turn.key))
                        .w_full()
                        .pl(4.0)
                        .child(action_cluster),
                );
        }
    } else if duplicate_error && step_count > 0 {
        let toggle_key = turn_step_key.clone();
        container = container.child(build_step_pill_button(
            format!("bot-step-pill-{}", turn.key),
            step_count,
            duration_secs,
            is_live,
            steps_expanded,
            t,
            move |s| s.toggle_bot_turn_steps(toggle_key.clone()),
        ));
    } else if !duplicate_error && (step_count > 0 || duration_secs.is_some()) {
        container = container.child(
            row()
                .key(format!("bot-im-actions-only-{}", turn.key))
                .w_full()
                .pl(4.0)
                .child(action_cluster),
        );
    }

    // 3. Emoji reaction pills tucked neatly below the bubble (if any).
    if let Some(emojis) = state
        .bots
        .reactions
        .get(&(thread_id.clone(), msg_key.clone()))
        && !emojis.is_empty()
    {
        let mut pills = row()
            .key(format!("bot-im-reactions-wrap-{}", turn.key))
            .pl(6.0)
            .gap(4.0)
            .flex_wrap();
        for (idx, em) in emojis.iter().enumerate() {
            let tid_click = thread_id.clone();
            let mk_click = msg_key.clone();
            let em_click = em.clone();
            pills = pills.child(instant_interactive(
                el().key(format!("bot-reaction-pill-{}-{idx}", turn.key))
                    .role("button")
                    .label(format!("移除回应 {em}"))
                    .cursor(t.interactive_cursor())
                    .h(22.0)
                    .px(7.0)
                    .radius(11.0)
                    .center()
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_bot_reaction(
                            tid_click.clone(),
                            mk_click.clone(),
                            em_click.clone(),
                        );
                    })
                    .child(text(em.clone()).font(t.ty_small).color(t.text_primary)),
            ));
        }
        container = container.child(pills);
    }

    // 4. Compact file-change summary strip when the Bot edited files in this turn.
    let file_summary_stats = turn
        .checkpoint_pair()
        .and_then(|(a, b)| state.turn_checkpoint_diffs.get(&(a.0.clone(), b.0.clone())))
        .filter(|cached| !cached.files.is_empty())
        .map(|cached| (cached.files.len(), cached.added, cached.removed))
        .or_else(|| {
            (!turn.files.is_empty()).then(|| {
                let total_added: usize = turn.files.iter().map(|f| f.added).sum();
                let total_removed: usize = turn.files.iter().map(|f| f.removed).sum();
                (turn.files.len(), total_added, total_removed)
            })
        });
    if let Some((file_count, total_added, total_removed)) = file_summary_stats {
        let mut files_row = row()
            .key(format!("bot-im-files-wrap-{}", turn.key))
            .pl(6.0)
            .gap(6.0)
            .center_y()
            .child(icon(&icons::FILE_CODE, 12.0).color(t.text_muted))
            .child(
                text(format!("已修改 {file_count} 个文件"))
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        if total_added > 0 || total_removed > 0 {
            files_row = files_row
                .child(
                    text(format!("+{total_added}"))
                        .font(t.ty_cv_mono_sm)
                        .color(t.success),
                )
                .child(
                    text(format!("-{total_removed}"))
                        .font(t.ty_cv_mono_sm)
                        .color(t.danger),
                );
        }
        container = container.child(files_row);
    }

    // 5. Turn failure error card (when `RunFailed` carries an error message, e.g. startup/protocol error).
    if let Some(err) = turn
        .error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        container = container.child(build_bot_turn_error_card(
            bot,
            thread_id,
            turn,
            err,
            bubble_max_w,
            state,
            t,
        ));
    }

    // 6. Turn notices (warnings/errors) kept visible cleanly below the bubble.
    for notice in &turn.notices {
        if notice.message.trim().eq_ignore_ascii_case("rate_limit")
            && turn.error.as_deref().is_some_and(is_quota_error)
        {
            continue;
        }
        let accent = match notice.level {
            NoticeLevel::Error => t.danger,
            NoticeLevel::Warning => t.warning,
            NoticeLevel::Info => t.text_muted,
        };
        container = container.child(
            row()
                .key(format!("bot-turn-notice-{}", notice.key))
                .max_w(bubble_max_w)
                .min_w(0.0)
                .shrink()
                .px(11.0)
                .py(7.0)
                .gap(6.0)
                .center_y()
                .radius(10.0)
                .fill(accent.alpha(if t.dark { 0.14 } else { 0.08 }))
                .child(icon(&icons::INFO_CIRCLE, 12.5).color(accent))
                .child(
                    text(notice.message.clone())
                        .font(t.ty_caption)
                        .color(accent)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    // 6. Expandable OpenBot-style `AgentStepList` right below the bubble.
    if steps_expanded && step_count > 0 {
        container = container.child(build_agent_step_list(turn, bubble_max_w, t));
    }

    container
}

fn build_live_thinking_bubble(
    bot: &BotSummary,
    step_preview: Option<&str>,
    max_w: f32,
    t: &PigcodeTheme,
) -> El {
    let (bubble_fill, bubble_border) = bot_bubble_colors(bot, t);
    let label = step_preview
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("正在处理：{s}"))
        .unwrap_or_else(|| format!("{} 正在思考…", bot.name));

    let mut bubble = row()
        .key("bot-live-thinking-bubble")
        .max_w(max_w)
        .min_w(0.0)
        .shrink()
        .px(14.0)
        .py(9.5)
        .gap(8.0)
        .center_y()
        .radius(18.0)
        .fill(bubble_fill)
        .child(el().size(7.0, 7.0).radius(3.5).fill(t.primary_bg))
        .child(
            text(label)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .max_w((max_w - 48.0).max(160.0)),
        );
    if let Some(b) = bubble_border {
        bubble = bubble.border(0.5, b);
    }
    row().w_full().justify_start().child(bubble)
}

#[allow(clippy::too_many_arguments)]
fn build_step_pill_button(
    key: String,
    step_count: usize,
    duration_secs: Option<u64>,
    is_live: bool,
    expanded: bool,
    t: &PigcodeTheme,
    on_press: impl Fn(&mut DesktopState) + 'static,
) -> El {
    let label = match (step_count, duration_secs) {
        (n, Some(s)) if n > 0 => format!("{n} 个步骤 {s} 秒"),
        (n, None) if n > 0 => {
            if is_live {
                format!("{n} 个步骤进行中")
            } else {
                format!("{n} 个步骤")
            }
        }
        (0, Some(s)) => format!("用时 {s} 秒"),
        _ => "步骤".to_owned(),
    };

    let clickable = step_count > 0;
    let mut pill = row()
        .key(key)
        .h(24.0)
        .px(6.0)
        .gap(3.0)
        .center_y()
        .radius(7.0)
        .child(text(label).font(t.ty_small).color(t.text_muted));

    if clickable {
        pill = pill
            .role("button")
            .label("展开或收起执行步骤")
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .on_press(on_press)
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    11.0,
                )
                .color(t.text_muted),
            );
        instant_interactive(pill)
    } else {
        pill
    }
}

/// OpenBot-inspired compact `AgentStepList` (capped at `220px` scroll height, quiet left hairline).
fn build_agent_step_list(turn: &ProjectedTurn, max_w: f32, t: &PigcodeTheme) -> El {
    let mut list = col()
        .key(format!("bot-step-list-{}", turn.key))
        .w_full()
        .max_w(max_w)
        .min_w(0.0)
        .shrink()
        .max_h(220.0)
        .pl(12.0)
        .pr(6.0)
        .py(4.0)
        .gap(6.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for item in &turn.work {
        match item {
            TurnWorkItem::Reasoning {
                key, text: body, ..
            } => {
                let preview = plain_preview(body);
                if preview.is_empty() {
                    continue;
                }
                list = list.child(
                    row()
                        .key(format!("bot-step-{key}"))
                        .w_full()
                        .gap(7.0)
                        .items_start()
                        .child(
                            el().pt(2.0)
                                .child(icon(&icons::BRAIN, 12.0).color(t.text_muted)),
                        )
                        .child(
                            text(preview)
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
            TurnWorkItem::Tool { key, tool } => {
                let (glyph, col_ic) = match tool.status {
                    ToolStatus::Completed => (&icons::CHECK, t.success),
                    ToolStatus::Error | ToolStatus::Stopped => (&icons::ALERT_CIRCLE, t.danger),
                    ToolStatus::Running => (&icons::CLOCK, t.primary_bg),
                };
                let detail = tool
                    .summary
                    .as_deref()
                    .or(tool.command.as_deref())
                    .or(tool.file_path.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!("{} · {}", tool.name, plain_preview(s)))
                    .unwrap_or_else(|| tool.name.clone());
                list = list.child(
                    row()
                        .key(format!("bot-step-{key}"))
                        .w_full()
                        .gap(7.0)
                        .items_start()
                        .child(el().pt(2.0).child(icon(glyph, 12.0).color(col_ic)))
                        .child(
                            text(detail)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
            TurnWorkItem::Subagent { key, subagent } => {
                let label = subagent
                    .summary
                    .as_deref()
                    .or(subagent.prompt.as_deref())
                    .map(plain_preview)
                    .unwrap_or_else(|| "子任务执行".into());
                let title = subagent.name.as_deref().unwrap_or("子 Agent");
                list = list.child(
                    row()
                        .key(format!("bot-step-{key}"))
                        .w_full()
                        .gap(7.0)
                        .items_start()
                        .child(
                            el().pt(2.0)
                                .child(icon(&icons::BOT, 12.0).color(t.text_secondary)),
                        )
                        .child(
                            text(format!("{title} · {label}"))
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
            TurnWorkItem::Question { key, question } => {
                let prompt = question
                    .questions
                    .first()
                    .map(|q| q.question.clone())
                    .unwrap_or_else(|| "向用户确认".into());
                list = list.child(
                    row()
                        .key(format!("bot-step-{key}"))
                        .w_full()
                        .gap(7.0)
                        .items_start()
                        .child(
                            el().pt(2.0)
                                .child(icon(&icons::INFO_CIRCLE, 12.0).color(t.warning)),
                        )
                        .child(
                            text(prompt)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
            TurnWorkItem::Message {
                key, text: body, ..
            } => {
                let preview = plain_preview(body);
                if preview.is_empty() {
                    continue;
                }
                list = list.child(
                    row()
                        .key(format!("bot-step-{key}"))
                        .w_full()
                        .gap(7.0)
                        .items_start()
                        .child(
                            el().pt(2.0)
                                .child(icon(&icons::SPARK, 11.5).color(t.text_muted)),
                        )
                        .child(
                            text(preview)
                                .font(t.ty_caption)
                                .color(t.text_muted)
                                .wrap()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                );
            }
        }
    }

    row()
        .w_full()
        .pl(8.0)
        .gap(0.0)
        .child(
            el().w(1.5)
                .min_h(16.0)
                .radius(1.0)
                .fill(t.hairline)
                .a11y_hidden(),
        )
        .child(list)
}

fn mount_reaction_picker_popover(
    thread_id: ThreadId,
    msg_key: String,
    anchor_key: String,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim::<DesktopState>("bot-reaction-scrim", |s| {
        s.bots.reaction_picker_key = None;
    }));

    let mut strip = row().padding(4.0).gap(2.0).center_y();
    for (idx, &em) in BOT_REACTION_EMOJIS.iter().enumerate() {
        let tid = thread_id.clone();
        let mk = msg_key.clone();
        let em_owned = em.to_owned();
        strip = strip.child(instant_interactive(
            el().key(format!("bot-react-choice-{idx}"))
                .role("button")
                .label(format!("添加回应 {em}"))
                .cursor(t.interactive_cursor())
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_bot_reaction(tid.clone(), mk.clone(), em_owned.clone());
                })
                .child(text(em).font(t.ty_ui).color(t.text_primary)),
        ));
    }

    let surface = popover::raised(&t.kit, strip, 16.0)
        .key("bot-reaction-picker-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        &anchor_key,
        Placement::TopStart,
        6.0,
    ));
}

#[allow(clippy::too_many_arguments)]
fn mount_message_more_popover(
    host_id: HostId,
    thread_id: ThreadId,
    msg_key: String,
    author_name: String,
    answer_text: String,
    is_pinned: bool,
    has_steps: bool,
    turn_step_key: String,
    steps_expanded: bool,
    anchor_key: String,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    layer.push(scrim::<DesktopState>("bot-more-menu-scrim", |s| {
        s.bots.message_more_menu_key = None;
    }));

    let copy_text = answer_text.clone();
    let copy_key = format!("bot-copy:{msg_key}");
    let pin_preview = plain_preview(&answer_text);

    let mut menu = col().w(160.0).padding(5.0).gap(2.0);

    menu = menu.child(instant_interactive(
        row()
            .key("bot-more-copy")
            .role("button")
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .press(t.selected)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.copy(copy_text.clone());
                s.mark_copied(copy_key.clone(), "已复制回复");
                s.bots.message_more_menu_key = None;
            })
            .child(icon(&icons::COPY, 13.0).color(t.text_secondary))
            .child(text("复制回复").font(t.ty_caption).color(t.text_primary)),
    ));

    menu = menu.child(instant_interactive(
        row()
            .key("bot-more-pin")
            .role("button")
            .cursor(t.interactive_cursor())
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .press(t.selected)
            .on_press(move |s: &mut DesktopState| {
                s.toggle_bot_pin_message(
                    host_id.clone(),
                    thread_id.clone(),
                    msg_key.clone(),
                    author_name.clone(),
                    pin_preview.clone(),
                );
            })
            .child(icon(&icons::PIN, 13.0).color(t.text_secondary))
            .child(
                text(if is_pinned {
                    "取消置顶"
                } else {
                    "置顶消息"
                })
                .font(t.ty_caption)
                .color(t.text_primary),
            ),
    ));

    if has_steps {
        menu = menu
            .child(hairline(t.hairline).w_full())
            .child(instant_interactive(
                row()
                    .key("bot-more-steps")
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .h(30.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| {
                        s.toggle_bot_turn_steps(turn_step_key.clone());
                        s.bots.message_more_menu_key = None;
                    })
                    .child(icon(&icons::ACTIVITY, 13.0).color(t.text_secondary))
                    .child(
                        text(if steps_expanded {
                            "收起执行步骤"
                        } else {
                            "查看执行步骤"
                        })
                        .font(t.ty_caption)
                        .color(t.text_primary),
                    ),
            ));
    }

    let surface = popover::raised(&t.kit, menu, 10.0)
        .key("bot-message-more-popover")
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        &anchor_key,
        Placement::TopStart,
        6.0,
    ));
}

fn is_compact_plain_reply(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 42 {
        return false;
    }
    !(trimmed.contains('\n')
        || trimmed.contains("```")
        || trimmed.contains('`')
        || trimmed.contains("**")
        || trimmed.contains("##")
        || trimmed.contains("](")
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("> "))
}

fn split_quoted_reply(raw: &str) -> (Option<String>, &str) {
    if let Some(rest) = raw.strip_prefix("> 回复 ")
        && let Some((quote_line, body)) = rest.split_once("\n\n")
    {
        return (Some(quote_line.trim().to_owned()), body.trim());
    }
    (None, raw.trim())
}

fn count_turn_steps(turn: &ProjectedTurn) -> usize {
    turn.work
        .iter()
        .filter(
            |item| !matches!(item, TurnWorkItem::Reasoning { text, .. } if text.trim().is_empty()),
        )
        .count()
}

fn latest_live_step_summary(work: &[TurnWorkItem]) -> Option<String> {
    work.iter().rev().find_map(|item| match item {
        TurnWorkItem::Tool { tool, .. } => Some(
            tool.summary
                .clone()
                .or_else(|| tool.file_path.clone())
                .unwrap_or_else(|| tool.name.clone()),
        ),
        TurnWorkItem::Subagent { subagent, .. } => subagent.name.clone(),
        TurnWorkItem::Reasoning { text, .. } if !text.trim().is_empty() => {
            Some(plain_preview(text))
        }
        _ => None,
    })
}

fn turn_duration_secs(turn: &ProjectedTurn) -> Option<u64> {
    let start = DateTime::parse_from_rfc3339(turn.started_at.as_deref()?).ok()?;
    let end = DateTime::parse_from_rfc3339(turn.ended_at.as_deref()?).ok()?;
    let delta = end.signed_duration_since(start).num_seconds();
    (delta > 0).then_some(delta as u64)
}

/// Port of OpenBot's `chat-day-markers.ts`: centered `今天 HH:MM`, `昨天 HH:MM`, or `M月D日 HH:MM`.
fn format_day_marker(previous_iso: Option<&str>, current_iso: &str) -> Option<String> {
    let curr = DateTime::parse_from_rfc3339(current_iso)
        .ok()?
        .with_timezone(&Local);
    if let Some(prev_raw) = previous_iso
        && let Ok(prev) = DateTime::parse_from_rfc3339(prev_raw)
    {
        let prev_local = prev.with_timezone(&Local);
        let same_day = prev_local.date_naive() == curr.date_naive();
        let gap = curr.signed_duration_since(prev_local).num_seconds().abs();
        if same_day && gap < IM_DAY_GAP_SECS {
            return None;
        }
    }
    let today = Local::now().date_naive();
    let age = today.signed_duration_since(curr.date_naive()).num_days();
    let hm = curr.format("%H:%M");
    match age {
        0 => Some(format!("今天 {hm}")),
        1 => Some(format!("昨天 {hm}")),
        _ => Some(format!("{} {hm}", curr.format("%-m月%-d日"))),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum BotErrorNavAction {
    OpenAgentSettings,
    OpenBotSettings,
}

pub(crate) fn is_repeated_api_error(answer: &str, err: &str) -> bool {
    answer.starts_with("API Error:") && err.trim().ends_with(answer)
}

fn is_quota_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("free usage limit")
}

pub(crate) fn classify_bot_turn_error(
    err: &str,
) -> (
    &'static str,
    Option<&'static str>,
    Option<BotErrorNavAction>,
) {
    let lower = err.to_ascii_lowercase();
    if lower.contains("url is not supported for stdio")
        || lower.contains("failed to load configuration")
        || lower.contains("config.toml")
        || (lower.contains("mcp") && (lower.contains("config") || lower.contains("配置")))
    {
        (
            "Agent MCP 配置异常，会话未能启动",
            Some("请检查本机 CLI 配置文件（如 ~/.codex/config.toml）或 Bot 工具授权后重试"),
            Some(BotErrorNavAction::OpenBotSettings),
        )
    } else if lower.contains("not logged in")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("authentication")
        || lower.contains("未登录")
        || lower.contains("凭据")
        || lower.contains("api key")
    {
        (
            "Agent 账号未登录或凭据已失效",
            Some("请前往「设置 → Agent」重新登录或检查凭据后再重试"),
            Some(BotErrorNavAction::OpenAgentSettings),
        )
    } else if lower.contains("enoent")
        || lower.contains("not found")
        || lower.contains("未安装")
        || lower.contains("找不到")
    {
        (
            "未检测到可用的 Agent CLI",
            Some("请前往「设置 → Agent」检查可执行文件路径或完成安装"),
            Some(BotErrorNavAction::OpenAgentSettings),
        )
    } else if lower.contains("estop") || err.contains("急停") {
        (
            "全局急停（ESTOP）已激活，本次运行被阻断",
            Some("解除主机急停后可直接重试原消息"),
            None,
        )
    } else if lower.contains("paused") || err.contains("已暂停") {
        (
            "当前 Bot 处于暂停状态",
            Some("在右侧设置抽屉恢复运行后即可重试"),
            Some(BotErrorNavAction::OpenBotSettings),
        )
    } else if is_quota_error(err) {
        (
            if lower.contains("free usage limit") {
                "免费额度已用完"
            } else {
                "模型请求受限"
            },
            Some("可以切换模型后重试，或稍后再试"),
            None,
        )
    } else if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connection")
        || err.contains("超时")
    {
        (
            "模型服务或网络临时异常",
            Some("原消息已保留，可直接点击重试"),
            None,
        )
    } else {
        ("本次运行失败", None, None)
    }
}

fn build_bot_turn_error_card(
    bot: &BotSummary,
    thread_id: &ThreadId,
    turn: &ProjectedTurn,
    err: &str,
    bubble_max_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let (headline, hint, nav_action) = classify_bot_turn_error(err);
    let accent = if is_quota_error(err) {
        t.warning
    } else {
        t.danger
    };
    let expanded_key = format!("error:{}:{}", thread_id.0, turn.key);
    let expanded = state.bots.expanded_step_turns.contains(&expanded_key);
    let mut details = col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(
        text(headline)
            .font(t.ty_ui_medium)
            .color(t.text_primary)
            .wrap(),
    );
    if let Some(hint_text) = hint {
        details = details.child(
            text(hint_text)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    let retry_text = turn
        .user_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let retry_skills = turn.user_skill_refs.clone();

    let mut actions = row().gap(6.0).pt(2.0).center_y().flex_wrap();

    if let Some(prompt_text) = retry_text.clone()
        && turn.status.is_ended()
    {
        let hid = bot.host_id.clone();
        let bid = bot.id.clone();
        let tid = thread_id.clone();
        let txt = prompt_text.clone();
        let skills = retry_skills.clone();
        actions = actions.child(instant_interactive(
            el().key(format!("bot-turn-retry-btn-{}", turn.key))
                .role("button")
                .label("重试原消息")
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(9.0)
                .radius(12.0)
                .center()
                .fill(accent.alpha(if t.dark { 0.24 } else { 0.14 }))
                .hover(accent.alpha(if t.dark { 0.34 } else { 0.22 }))
                .press(accent.alpha(0.3))
                .on_press(move |s: &mut DesktopState| {
                    s.retry_bot_turn_message(
                        hid.clone(),
                        bid.clone(),
                        tid.clone(),
                        txt.clone(),
                        skills.clone(),
                    );
                })
                .child(text("重试").font(t.ty_small).color(accent)),
        ));

        let txt_restore = prompt_text;
        let skills_restore = retry_skills;
        actions = actions.child(instant_interactive(
            el().key(format!("bot-turn-restore-btn-{}", turn.key))
                .role("button")
                .label("填回输入框")
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .radius(12.0)
                .center()
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.restore_bot_turn_to_composer(txt_restore.clone(), skills_restore.clone());
                })
                .child(text("填回输入框").font(t.ty_small).color(t.text_secondary)),
        ));
    }

    if let Some(nav) = nav_action {
        let (btn_label, btn_key_suffix) = match nav {
            BotErrorNavAction::OpenAgentSettings => ("前往 Agent 设置", "agent-settings"),
            BotErrorNavAction::OpenBotSettings => ("打开 Bot 设置", "bot-settings"),
        };
        actions = actions.child(instant_interactive(
            el().key(format!("bot-turn-nav-{btn_key_suffix}-{}", turn.key))
                .role("button")
                .label(btn_label)
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .radius(12.0)
                .center()
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| match nav {
                    BotErrorNavAction::OpenAgentSettings => {
                        s.open_settings(SettingsSection::Agents);
                    }
                    BotErrorNavAction::OpenBotSettings => {
                        s.open_bot_drawer_page(BotDrawerPage::Root);
                    }
                })
                .child(text(btn_label).font(t.ty_small).color(t.text_secondary)),
        ));
    }

    let disclosure = if expanded {
        "收起详情"
    } else {
        "查看详情"
    };
    actions = actions.child(instant_interactive(
        row()
            .key(format!("bot-turn-details-{}", turn.key))
            .role("button")
            .label(disclosure)
            .cursor(t.interactive_cursor())
            .h(24.0)
            .gap(3.0)
            .px(6.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| s.toggle_bot_turn_steps(expanded_key.clone()))
            .child(text(disclosure).font(t.ty_small).color(t.text_secondary))
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    10.0,
                )
                .color(t.text_muted),
            ),
    ));
    details = details.child(actions);
    if expanded {
        details = details.child(
            text(err.to_owned())
                .key(format!("bot-turn-details-text-{}", turn.key))
                .font(t.ty_small)
                .color(t.text_secondary)
                .wrap_anywhere()
                .selectable(true),
        );
    }

    row()
        .key(format!("bot-turn-error-{}", turn.key))
        .max_w(bubble_max_w)
        .min_w(0.0)
        .shrink()
        .px(12.0)
        .py(9.5)
        .gap(8.0)
        .items_start()
        .radius(12.0)
        .fill(accent.alpha(if t.dark { 0.1 } else { 0.045 }))
        .border(0.5, accent.alpha(0.22))
        .child(
            el().pt(2.0)
                .child(icon(&icons::SHIELD_ALERT, 13.5).color(accent)),
        )
        .child(details)
}
