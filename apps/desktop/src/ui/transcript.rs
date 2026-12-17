//! Conversation transcript view (`ui/transcript.rs`):
//! - Full-width scroll viewport with centered readable column (`max_w = 780px`, full-width when
//!   `appearance.full_width_page` is enabled) and a zero-rebuild scroll-driven jump-to-bottom pill.
//! - Continuous cross-message text selection (`.selection_group(true)` on the transcript column,
//!   `.selectable(true)` on user messages, reasoning, tool outputs, notices/errors, and Markdown
//!   with `.selection_group(false)` on inner Markdown roots so drag-select & Cmd/Ctrl+A/C span
//!   paragraphs and turns seamlessly with a graphite-matched selection highlight).
//! - `rune_kit::Markdown` wired with `Highlighter::builtin()`, custom `code_frame` (language label,
//!   line-wrap toggle, working one-click Copy button), `diff_frame`, and 15/24 RFC 04 typography.
//! - Electron-faithful two-layer Turn + SummaryGroup collapsing model powered by
//!   `pigcode_client::ThreadTimeline::projected_turns()`:
//!   - **Layer 1 (`WorkHeader`)**: completed turns with a final answer collapse their entire `work`
//!     process behind a quiet `用时 N 秒 ›` header (default collapsed, independently toggleable per
//!     turn); active, failed, interrupted, or answerless turns keep `work` open.
//!   - **Layer 2 (`WorkList` + `SummaryGroup`)**: consecutive reasoning & Explore/Run/Change tool
//!     waves fold into a single `SummaryGroup` (default collapsed, priority representative icon +
//!     concise Chinese stats, live tail preview while running, and a 1px vertical hairline +
//!     height-capped scrollable list when expanded).

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone, Utc};
use pigcode_client::{
    ProjectedTurn, SummaryCounts, SummaryIconKind, ThreadTimeline, ToolFamily, ToolStatus,
    TurnNotice, TurnQuestionItem, TurnStatus, TurnSubagentCall, TurnToolCall, TurnWorkItem,
    WorkEntry, active_summary_item, classify_tool_family, summary_counts, summary_icon_kind,
};
use pigcode_protocol::{
    CheckpointId, CheckpointPhase, DelegatedTaskStatus, NoticeLevel, PendingRequestKind, RunId,
    SkillRef, ThreadEvent, ThreadEventPayload, ThreadId,
};
use rune::{
    Anim, Color, Easing, El, Icon, Image, LoopSpec, ScrollPos, ScrollSpec, Spring, SurfaceFit,
    TextStyle, Tx, col, el, hairline, icon, row, text,
};
use rune_kit::syntax::Highlighter;
use rune_kit::{Markdown, Placement, popover, scrim};
use serde_json::json;

use crate::state::{
    DesktopState, HomeView, PreviewIconKind, SummaryPreviewSnapshot, UserMessageMenuState,
    WorkbenchTab, WorkbenchTabKind,
};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::PigcodeTheme;

/// Comfortable editorial reading width for the centered transcript column, ported directly
/// from `anomalyco/opencode-rune` (`crates/opencode-ui/src/style.rs::CONTENT_W = 696.0`, i.e.,
/// `--container-session: 744px` minus `24px` side padding each side).
pub const TRANSCRIPT_MAX_W: f32 = 696.0;

/// Composer dock width (`CONTENT_W + 2 * DOCK_SIDE = 720.0`, 12pt wider on each side than reply
/// prose, matching `anomalyco/opencode-rune` `crates/opencode-ui/src/style.rs::DOCK_W`).
pub const TRANSCRIPT_DOCK_W: f32 = TRANSCRIPT_MAX_W + 24.0;

/// Maximum user message bubble width (`64ch` of 14px Inter = `570.5pt`, matching
/// `anomalyco/opencode-rune` `crates/opencode-ui/src/style.rs::BUBBLE_MAX`).
const BUBBLE_MAX: f32 = 570.5;

/// Effective transcript stage width: computes the exact target stage width from current panel
/// visibility (`content_width` minus sidebar, workbench, and docked `ThreadDetails`) and adopts
/// the layout-measured `transcript_stage_width` once it converges within `24pt`, eliminating
/// 1-frame stale widths whenever a side panel opens, closes, or docks.
pub(super) fn effective_transcript_stage_width(state: &DesktopState) -> f32 {
    if state.nav == crate::state::PrimaryNav::Home
        && state.workbench.open
        && state.workbench.maximized
        && state.workbench.full_view_chat.surface == crate::state::FullViewSurface::SidePane
        && state.workbench.full_view_chat.floating_mode == crate::state::FloatingChatMode::Expanded
    {
        return (state.workbench.full_view_chat.floating_width() - 20.0).max(240.0);
    }
    let sidebar_used = if state.sidebar_open {
        state.sidebar_width + 1.0
    } else {
        0.0
    };
    let workbench = state.current_workbench();
    let workbench_used =
        if state.show_workbench() && !workbench.maximized && !state.workbench_uses_overlay() {
            state.workbench_split_width() + 1.0
        } else {
            0.0
        };
    let (right_used, docked_details_used) = if state.nav == crate::state::PrimaryNav::Bots {
        (workbench_used, 0.0)
    } else {
        let details = if state.can_dock_thread_details() && state.thread_details_open {
            288.0
        } else {
            0.0
        };
        (workbench_used, details)
    };
    let computed =
        (state.content_width - sidebar_used - right_used - docked_details_used).max(260.0);
    if state.transcript_stage_width > 60.0
        && (state.transcript_stage_width - computed).abs() <= 24.0
    {
        state.transcript_stage_width
    } else {
        computed
    }
}

/// Left padding on `thread-transcript-scroll` ensuring the left-edge Turn Navigator never crowds
/// or overlaps transcript tables/code frames at `640..780px` stage widths while keeping wide
/// viewports cleanly centered.
fn transcript_left_padding(
    state: &DesktopState,
    show_turn_nav: bool,
    stage_w: f32,
    rail_w: f32,
) -> f32 {
    if !show_turn_nav {
        return 24.0;
    }
    let min_clear = rail_w + 8.0;
    if state.appearance.full_width_page {
        return min_clear.max(24.0);
    }
    let natural_gutter = (stage_w - TRANSCRIPT_MAX_W) * 0.5;
    if natural_gutter < min_clear {
        min_clear
    } else {
        24.0
    }
}

/// Computes the exact available text column width for Markdown tables & code blocks so
/// `rune_kit::MarkdownStyle::text_width` fits multi-column tables cleanly inside the viewport
/// with cell wrapping and zero horizontal right-edge overflow, accounting for docked
/// `ThreadDetails` and Turn Navigator left clearance.
pub(crate) fn transcript_text_width(state: &DesktopState) -> f32 {
    let stage_w = effective_transcript_stage_width(state);
    let show_nav_est = stage_w >= TURN_NAV_MIN_STAGE_W;
    let rail_w = if stage_w >= TURN_NAV_WIDE_STAGE_W {
        48.0
    } else {
        32.0
    };
    let left_pad = transcript_left_padding(state, show_nav_est, stage_w, rail_w);
    let viewport_inner = (stage_w - left_pad - 24.0).max(260.0);
    if state.appearance.full_width_page {
        viewport_inner
    } else {
        viewport_inner.min(TRANSCRIPT_MAX_W)
    }
}

/// Maximum height of an expanded [`WorkEntry::SummaryGroup`] inner trace list before scrolling
/// (matches `pigcode-electron` `calc(16lh + 15 * 8px)` = `16 * 24 + 120 = 504px`, capped comfortably).
const SUMMARY_GROUP_MAX_H: f32 = 420.0;

/// Stable collapse-state key for a turn's Layer 1 `WorkHeader`.
#[must_use]
pub fn work_block_key(scope: &str, turn_key: &str) -> String {
    format!("work:{scope}:{turn_key}")
}

/// Stable collapse-state key for a Layer 2 `SummaryGroup`.
#[must_use]
pub fn summary_block_key(scope: &str, turn_key: &str, group_key: &str) -> String {
    format!("summary:{scope}:{turn_key}:{group_key}")
}

/// Stable collapse-state key for a standalone reasoning block.
#[must_use]
pub fn reasoning_block_key(scope: &str, turn_key: &str, item_key: &str) -> String {
    format!("reasoning:{scope}:{turn_key}:{item_key}")
}

/// Stable collapse-state key for an individual tool detail inset/diff preview.
#[must_use]
pub fn tool_block_key(scope: &str, tool_id: &str) -> String {
    format!("tool:{scope}:{tool_id}")
}

/// Stable collapse-state key for a nested subagent detail card.
#[must_use]
pub fn subagent_block_key(scope: &str, tool_id: &str) -> String {
    format!("subagent:{scope}:{tool_id}")
}

/// Lightweight image descriptor rendered inside a user message bubble.
struct BubbleImageItem {
    key: String,
    title: String,
    image: Option<Image>,
    width: Option<u32>,
    height: Option<u32>,
}

fn turn_nav_prompt_label(body: &str, attachment_count: usize, skills: &[SkillRef]) -> String {
    let trimmed = body.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if !skills.is_empty() {
        skills
            .iter()
            .map(|s| format!("${}", s.name))
            .collect::<Vec<_>>()
            .join(" ")
    } else if attachment_count > 0 {
        format!("{attachment_count} 张图片")
    } else {
        String::new()
    }
}

fn bubble_images_for_drafts(
    drafts: &[crate::composer::ComposerImageDraft],
    state: &DesktopState,
) -> Vec<BubbleImageItem> {
    drafts
        .iter()
        .map(|draft| {
            let local_key = format!("local:{}", draft.local_id);
            let image = state
                .attachment_images
                .get(&local_key)
                .or_else(|| state.composer_image_handles.get(&draft.local_id))
                .cloned();
            BubbleImageItem {
                key: local_key,
                title: draft.file_name.clone(),
                image,
                width: draft.width,
                height: draft.height,
            }
        })
        .collect()
}

/// Lightweight user-turn descriptor powering the left-edge Side Turn Navigator (`turn-navigator`).
struct TurnNavItem {
    scope: String,
    turn_key: String,
    user_key: String,
    user_prompt: String,
    assistant_preview: String,
}

/// Minimum transcript stage width to display the compact (`32px`) Side Turn Navigator.
const TURN_NAV_MIN_STAGE_W: f32 = 640.0;
/// Transcript stage width above which the Side Turn Navigator widens to `48px`.
const TURN_NAV_WIDE_STAGE_W: f32 = 864.0;
/// Number of neighbor ticks on each side participating in the fisheye hover staircase.
const TURN_NAV_BUMP_REACH: usize = 4;

/// Strips Markdown formatting markers into concise plain preview text for the Turn Navigator card.
pub(crate) fn plain_preview(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(256));
    let mut in_fence = false;
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        // Strip leading heading `#`, blockquote `>`, and list markers `- ` / `* ` / `1. `.
        let mut s = trimmed;
        while let Some(rest) = s
            .strip_prefix('#')
            .or_else(|| s.strip_prefix('>'))
            .map(str::trim_start)
        {
            s = rest;
        }
        if let Some(rest) = s
            .strip_prefix("- [x] ")
            .or_else(|| s.strip_prefix("- [X] "))
            .or_else(|| s.strip_prefix("- [ ] "))
            .or_else(|| s.strip_prefix("- "))
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("+ "))
        {
            s = rest.trim_start();
        } else {
            let digits = s.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0
                && let Some(rest) = s[digits..].strip_prefix(". ")
            {
                s = rest.trim_start();
            }
        }
        if s.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        // Convert inline `[label](url)` -> `label`, and strip `*`, `_`, `` ` ``, `~`.
        let chars: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '['
                && let Some(close_br) = chars[i + 1..].iter().position(|&c| c == ']')
            {
                let close_br = i + 1 + close_br;
                if close_br + 1 < chars.len()
                    && chars[close_br + 1] == '('
                    && let Some(close_par) = chars[close_br + 2..].iter().position(|&c| c == ')')
                {
                    for &ch in &chars[i + 1..close_br] {
                        if !matches!(ch, '`' | '*' | '~') {
                            out.push(ch);
                        }
                    }
                    i = close_br + 2 + close_par + 1;
                    continue;
                }
            }
            let ch = chars[i];
            if !matches!(ch, '`' | '*' | '~') {
                out.push(ch);
            }
            i += 1;
        }
        if out.len() >= 280 {
            break;
        }
    }
    // Collapse consecutive ASCII whitespace.
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() && in_fence {
        raw.trim().to_owned()
    } else {
        collapsed
    }
}

/// Renders the full transcript area: scrollable viewport with centered readable column +
/// left-edge Side Turn Navigator + scroll-driven floating "回到底部" pill + anchored user menu.
pub fn build_transcript_stage(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    mount_user_message_menu(state, true, t, layer);

    let (column, user_turns) = if state.live_mode {
        build_live_column(state, t)
    } else {
        build_sample_column(state, t)
    };

    if let Ok(mut m) = state.turn_nav_scroll_metrics.lock() {
        m.turn_tops.truncate(user_turns.len());
    }

    let stage_w = effective_transcript_stage_width(state);
    let show_turn_nav = user_turns.len() >= 2 && stage_w >= TURN_NAV_MIN_STAGE_W;
    let rail_w = if stage_w >= TURN_NAV_WIDE_STAGE_W {
        48.0
    } else {
        32.0
    };

    let jump_op = state.transcript_jump_opacity.clone();
    let at_bottom_flag = state.transcript_at_bottom.clone();
    let at_bottom_exact = state.transcript_at_bottom_exact.clone();
    let nav_metrics_vp = state.turn_nav_scroll_metrics.clone();
    let nav_metrics_scroll = state.turn_nav_scroll_metrics.clone();
    let nav_active_atomic = state.turn_nav_active_atomic.clone();
    let stick_bottom = state.transcript_stick_bottom
        && state.transcript_follow_bottom
        && state.transcript_at_bottom_exact.load(Ordering::Relaxed);
    state
        .transcript_committed_stick_bottom
        .store(stick_bottom, Ordering::Relaxed);
    let left_pad = transcript_left_padding(state, show_turn_nav, stage_w, rail_w);
    let scroller = col()
        .key("thread-transcript-scroll")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .pl(left_pad)
        .pr(24.0)
        .pt(8.0)
        .pb(20.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom })
        .on_layout_any(move |rect, tx| {
            tx.live_only();
            if let Ok(mut m) = nav_metrics_vp.lock() {
                m.scroll_viewport_top = rect[1];
                m.scroll_viewport_h = rect[3];
            }
        })
        .on_scroll_offset(move |pos: ScrollPos| {
            let dist_from_bottom = (pos.max[1] - pos.offset[1]).max(0.0);
            at_bottom_exact.store(dist_from_bottom <= 1.0, Ordering::Relaxed);
            let show = pos.max[1] > 48.0 && dist_from_bottom > 72.0;
            at_bottom_flag.store(!show, Ordering::Relaxed);
            jump_op.set(if show { 1.0 } else { 0.0 });

            if let Ok(mut m) = nav_metrics_scroll.lock() {
                m.scroll_y = pos.offset[1];
                m.scroll_viewport_h = pos.viewport[1];
                if !m.turn_tops.is_empty() {
                    let next_idx = if dist_from_bottom <= 2.0 {
                        m.turn_tops.len().saturating_sub(1)
                    } else {
                        let threshold = pos.offset[1] + pos.viewport[1] / 3.0;
                        m.turn_tops
                            .iter()
                            .rposition(|&top| top <= threshold)
                            .unwrap_or(0)
                    };
                    nav_active_atomic.store(next_idx, Ordering::Relaxed);
                }
            }
        })
        .on_at_bottom_if(|s: &mut DesktopState, at| {
            s.transcript_at_bottom_exact.store(at, Ordering::Relaxed);
            let changed = s.transcript_follow_bottom != at
                || (at
                    && s.transcript_stick_bottom
                    && !s.transcript_committed_stick_bottom.load(Ordering::Relaxed));
            s.transcript_follow_bottom = at;
            changed
        })
        .child(column);

    let turn_nav_overlay =
        show_turn_nav.then(|| build_turn_navigator(&user_turns, rail_w, state, t, layer));

    let jump_pill = el()
        .key("transcript-jump-bottom-btn")
        .role("button")
        .label("回到底部")
        .help("回到底部")
        .help_above()
        .size(32.0, 32.0)
        .center()
        .radius(16.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .box_shadow(t.overlay_shadow_key)
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .live_opacity(&state.transcript_jump_opacity)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            s.reset_transcript_follow_bottom();
            tx.scroll_to_bottom("thread-transcript-scroll");
        })
        .child(icon(&icons::ARROW_DOWN, 15.0).color(t.text_primary));

    let jump_overlay = row()
        .key("transcript-jump-overlay")
        .pin(Some(0.0), None, Some(0.0), Some(12.0))
        .w_full()
        .justify_center()
        .child(jump_pill);

    el().key("thread-transcript-stage")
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
        .children(turn_nav_overlay)
        .child(jump_overlay)
}

/// Left-edge vertically-centered minimap rail (`turn-navigator`) with `BUMP_REACH = 4` fisheye
/// hover staircase, bookmark tinting, click jump, and scrim-free anchored hover preview card.
fn build_turn_navigator(
    user_turns: &[TurnNavItem],
    rail_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let active_idx = state
        .turn_nav_active_idx
        .min(user_turns.len().saturating_sub(1));
    let hovered_idx = state
        .turn_nav_hovered_rail
        .or(state.force_turn_nav_preview_idx);

    let mut rail = col().key("turn-navigator").w(rail_w).py(6.0).gap(0.0);

    for (idx, item) in user_turns.iter().enumerate() {
        let is_active = idx == active_idx;
        let is_bookmarked = state.is_turn_bookmarked(&item.scope, &item.turn_key);

        let idle_w = if is_active || is_bookmarked {
            10.0
        } else {
            6.0
        };
        let idle_color = if is_active {
            t.text_primary
        } else if is_bookmarked {
            t.text_primary.alpha(0.62)
        } else {
            t.text_primary.alpha(0.24)
        };

        let (bar_w, bar_color) = if let Some(h) = hovered_idx {
            let d = idx.abs_diff(h);
            if d < TURN_NAV_BUMP_REACH {
                let bump_w: f32 = match d {
                    0 => 20.0,
                    1 => 14.0,
                    2 => 10.0,
                    _ => 7.5,
                };
                let bump_alpha: f32 = match d {
                    0 => 1.0,
                    1 => 0.72,
                    2 => 0.50,
                    _ => 0.34,
                };
                let color = if is_active || d == 0 {
                    t.text_primary
                } else {
                    let base_a: f32 = if is_bookmarked { 0.62 } else { 0.24 };
                    t.text_primary.alpha(base_a.max(bump_alpha))
                };
                (bump_w.max(idle_w), color)
            } else {
                (idle_w, idle_color)
            }
        } else {
            (idle_w, idle_color)
        };

        let mut bar = el()
            .key(format!("turn-nav-bar-{idx}"))
            .w(bar_w)
            .h(2.5)
            .radius(1.25)
            .fill(bar_color);
        if !t.reduce_motion {
            bar = bar.motion(Spring::new(0.14, 0.0));
        }

        let jump_user_key = item.user_key.clone();
        let prompt_label = plain_preview(&item.user_prompt);
        let item_row = row()
            .key(format!("turn-nav-item-{idx}"))
            .role("button")
            .label(format!("跳转到第 {} 轮：{}", idx + 1, prompt_label))
            .w_full()
            .h(12.0)
            .pl(12.0)
            .center_y()
            .cursor(t.interactive_cursor())
            .on_hover_change(move |s: &mut DesktopState, hovered: bool, tx: &mut Tx| {
                if s.is_reduced_motion() {
                    tx.instant();
                } else {
                    tx.motion(Spring::new(0.14, 0.0));
                }
                if hovered {
                    s.turn_nav_hovered_rail = Some(idx);
                    s.turn_nav_active_preview = Some(idx);
                    s.turn_nav_close_deadline = None;
                } else if s.turn_nav_hovered_rail == Some(idx) {
                    s.turn_nav_hovered_rail = None;
                    if !s.turn_nav_hovered_card {
                        s.turn_nav_close_deadline =
                            Some(Instant::now() + Duration::from_millis(140));
                    }
                }
            })
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                // Clear bottom-following before jumping so Wave 12's `stick_bottom` never snaps
                // the viewport back down on subsequent frames or window refocus.
                s.transcript_follow_bottom = false;
                s.transcript_at_bottom_exact.store(false, Ordering::Relaxed);
                s.turn_nav_active_idx = idx;
                s.turn_nav_active_atomic.store(idx, Ordering::Relaxed);
                tx.scroll_key_to(jump_user_key.clone(), 12.0);
            })
            .child(bar);

        rail = rail.child(item_row);
    }

    // Mount hover preview card (NO scrim) anchored with `offset = 0.0` inside a `pl(6.0)` hit
    // hover-bridge wrapper so moving pointer from a tick bar to the bookmark button has zero
    // dead gap and zero flicker (paired with the 140ms leave grace deadline).
    let preview_idx = state
        .force_turn_nav_preview_idx
        .or(state.turn_nav_active_preview);
    if let Some(pidx) = preview_idx
        && let Some(item) = user_turns.get(pidx)
    {
        let bookmarked = state.is_turn_bookmarked(&item.scope, &item.turn_key);
        let bm_scope = item.scope.clone();
        let bm_turn_key = item.turn_key.clone();
        let jump_key_card = item.user_key.clone();
        let prompt_title = plain_preview(&item.user_prompt);
        let bookmark_btn = el()
            .key(format!("turn-nav-bookmark-{pidx}"))
            .role("button")
            .label(if bookmarked {
                "取消书签"
            } else {
                "添加书签"
            })
            .help(if bookmarked {
                "取消书签"
            } else {
                "添加书签"
            })
            .help_above()
            .size(22.0, 22.0)
            .radius(6.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.toggle_turn_bookmark(&bm_scope, &bm_turn_key);
            })
            .child(
                icon(
                    if bookmarked {
                        &icons::BOOKMARK_FILLED
                    } else {
                        &icons::BOOKMARK
                    },
                    13.0,
                )
                .color(if bookmarked {
                    t.text_primary
                } else {
                    t.text_muted
                }),
            );

        let card = col()
            .key("turn-nav-preview-card")
            .w(276.0)
            .radius(14.0)
            .fill(t.elevated_bg)
            .border(0.5, t.hairline)
            .box_shadow(t.overlay_shadow_key)
            .px(14.0)
            .py(12.0)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        el().role("button")
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .cursor(t.interactive_cursor())
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                s.transcript_follow_bottom = false;
                                s.transcript_at_bottom_exact.store(false, Ordering::Relaxed);
                                s.turn_nav_active_idx = pidx;
                                s.turn_nav_active_atomic.store(pidx, Ordering::Relaxed);
                                tx.scroll_key_to(jump_key_card.clone(), 12.0);
                            })
                            .child(
                                text(prompt_title)
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate(),
                            ),
                    )
                    .child(bookmark_btn),
            )
            .child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .max_h(58.0)
                    .clip_rounded(0.0)
                    .child(
                        text(item.assistant_preview.clone())
                            .w_full()
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap_anywhere()
                            .max_lines(3),
                    ),
            );

        let bridge = el()
            .key("turn-nav-preview-bridge")
            .pl(6.0)
            .hit()
            .on_hover_change(|s: &mut DesktopState, hovered: bool, tx: &mut Tx| {
                tx.instant();
                s.turn_nav_hovered_card = hovered;
                if hovered {
                    s.turn_nav_close_deadline = None;
                } else if s.turn_nav_hovered_rail.is_none() {
                    s.turn_nav_close_deadline = Some(Instant::now() + Duration::from_millis(140));
                }
            })
            .child(card);

        layer.push(popover::anchored(
            &t.kit,
            bridge,
            &format!("turn-nav-item-{pidx}"),
            Placement::RightStart,
            0.0,
        ));
    }

    col()
        .key("turn-navigator-rail-wrap")
        .pin(Some(0.0), Some(0.0), None, Some(0.0))
        .w(rail_w)
        .justify_center()
        .child(rail)
}

fn transcript_column_shell(state: &DesktopState) -> El {
    let mut column = col()
        .key("thread-transcript-column")
        .w_full()
        .min_w(0.0)
        .gap(0.0)
        .selection_group(true);
    if !state.appearance.full_width_page {
        column = column.max_w(TRANSCRIPT_MAX_W);
    }
    column
}

fn user_message_text_style(t: &PigcodeTheme) -> TextStyle {
    // Matches `anomalyco/opencode-rune` `BUBBLE` (`14/21`, weight `440`).
    t.ty_user_bubble
}

/// Formats an RFC 3339 timestamp string into `opencode-rune`'s Chinese menu header
/// (`今天, HH:MM` / `昨天, HH:MM` / `M月D日, HH:MM`).
fn format_menu_timestamp_rfc3339(raw: Option<&str>) -> String {
    let Some(s) = raw.filter(|s| !s.trim().is_empty()) else {
        return "刚刚".into();
    };
    let Ok(parsed) = DateTime::parse_from_rfc3339(s) else {
        return "刚刚".into();
    };
    format_menu_timestamp_local(parsed.with_timezone(&Local))
}

fn format_menu_timestamp_ms(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => format_menu_timestamp_local(dt),
        None => "刚刚".into(),
    }
}

fn format_menu_timestamp_local(dt: DateTime<Local>) -> String {
    let today = Local::now().date_naive();
    let d = dt.date_naive();
    let hm = dt.format("%H:%M");
    if d == today {
        format!("今天, {hm}")
    } else if Some(d) == today.pred_opt() {
        format!("昨天, {hm}")
    } else {
        format!("{}, {hm}", dt.format("%-m月%-d日"))
    }
}

/// Resolves the user message's `created_at` RFC 3339 timestamp from the timeline events.
fn resolve_turn_user_timestamp(tl: &ThreadTimeline, turn: &ProjectedTurn) -> String {
    let raw = turn
        .user_seq
        .and_then(|seq| {
            tl.events
                .iter()
                .find(|ev| ev.seq == seq)
                .map(|ev| ev.created_at.as_str())
        })
        .or(turn.started_at.as_deref());
    format_menu_timestamp_rfc3339(raw)
}

fn build_live_column(state: &DesktopState, t: &PigcodeTheme) -> (El, Vec<TurnNavItem>) {
    let mut column = transcript_column_shell(state);
    let mut nav_items = Vec::new();

    // Optimistic New-Thread -> Active-Thread view: mounts `u-local-{id}` directly under
    // `thread-transcript-column` with `pt(12.0)` so `Tx::launch` flies seamlessly out of the
    // centered New-Thread composer AND keeps the exact same NodeId when `ThreadCreated`,
    // `MessageUser`, and `RunStarted` arrive mid-flight.
    if let HomeView::PendingThread(pending_id) = state.home_view {
        if let Some(opt) = state.pending_live_sends.iter().find(|o| o.id == pending_id) {
            let user_key = format!("u-local-{}", opt.id);
            let nav_idx = nav_items.len();
            let bubble_imgs = bubble_images_for_drafts(&opt.attachments, state);
            nav_items.push(TurnNavItem {
                scope: "pending".into(),
                turn_key: user_key.clone(),
                user_key: user_key.clone(),
                user_prompt: turn_nav_prompt_label(
                    &opt.text,
                    opt.attachments.len(),
                    &opt.skill_refs,
                ),
                assistant_preview: "正在回复…".into(),
            });
            column = column.child(render_user_turn(
                user_key,
                Some(nav_idx),
                &opt.text,
                &[],
                &opt.skill_refs,
                &bubble_imgs,
                12.0,
                format_menu_timestamp_ms(opt.created_at_ms),
                None,
                None,
                None,
                state,
                t,
            ));
        }
        column = column.child(el().key("pending-thread-status").w_full().pt(20.0).child(
            render_active_turn_status(TurnStatus::Running, None, false, t),
        ));
        return (
            column.child(
                el().key("transcript-bottom-spacer")
                    .w_full()
                    .h(28.0)
                    .a11y_hidden(),
            ),
            nav_items,
        );
    }

    let thread_scope = state
        .active_thread()
        .map(|th| th.id.as_str())
        .unwrap_or("live");

    let pending_unmatched: Vec<&crate::state::OptimisticUserMessage> = state
        .pending_live_sends
        .iter()
        .filter(|o| o.matched_seq.is_none() && o.thread_id.as_deref() == Some(thread_scope))
        .collect();

    let Some(tl) = state.active_timeline() else {
        if !pending_unmatched.is_empty() {
            for (idx, opt) in pending_unmatched.iter().enumerate() {
                let user_key = format!("u-local-{}", opt.id);
                let nav_idx = nav_items.len();
                let bubble_imgs = bubble_images_for_drafts(&opt.attachments, state);
                nav_items.push(TurnNavItem {
                    scope: thread_scope.to_owned(),
                    turn_key: user_key.clone(),
                    user_key: user_key.clone(),
                    user_prompt: turn_nav_prompt_label(
                        &opt.text,
                        opt.attachments.len(),
                        &opt.skill_refs,
                    ),
                    assistant_preview: if state.is_active_thread_running() {
                        "正在回复…".into()
                    } else {
                        "暂无回复".into()
                    },
                });
                column = column.child(render_user_turn(
                    user_key,
                    Some(nav_idx),
                    &opt.text,
                    &[],
                    &opt.skill_refs,
                    &bubble_imgs,
                    if idx == 0 { 12.0 } else { 32.0 },
                    format_menu_timestamp_ms(opt.created_at_ms),
                    None,
                    None,
                    None,
                    state,
                    t,
                ));
            }
            if state.is_active_thread_running() {
                column = column.child(el().key("pending-thread-status").w_full().pt(20.0).child(
                    render_active_turn_status(TurnStatus::Running, None, false, t),
                ));
            }
            return (
                column.child(
                    el().key("transcript-bottom-spacer")
                        .w_full()
                        .h(28.0)
                        .a11y_hidden(),
                ),
                nav_items,
            );
        }
        return (
            column.child(
                row().w_full().py(28.0).justify_center().child(
                    text("正在加载会话记录…")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            ),
            nav_items,
        );
    };

    if tl.has_more {
        column = column.child(
            row().w_full().justify_center().child(
                el().key("thread-load-older-btn")
                    .role("button")
                    .h(26.0)
                    .px(12.0)
                    .radius(13.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(|s: &mut DesktopState| s.load_older_thread_events())
                    .child(
                        text("加载更早消息")
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                    ),
            ),
        );
    }

    let turns = tl.projected_turns();
    if turns.is_empty() && pending_unmatched.is_empty() && !state.is_active_thread_running() {
        return (
            column.child(
                row().w_full().py(28.0).justify_center().child(
                    text("暂无消息，在下方输入开始对话")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
            ),
            nav_items,
        );
    }

    for (idx, turn) in turns.iter().enumerate() {
        let timestamp_label = resolve_turn_user_timestamp(tl, turn);
        let fork_through_seq = turns[idx + 1..]
            .iter()
            .find_map(|next| next.user_seq)
            .map(|seq| seq.saturating_sub(1));
        let rewind_baseline_cp = turns[idx..].iter().find_map(|later| {
            later
                .checkpoints
                .iter()
                .find(|cp| cp.phase == CheckpointPhase::Baseline)
                .map(|cp| cp.checkpoint_id.0.clone())
        });
        column = append_projected_turn(
            column,
            thread_scope,
            idx == 0,
            turn,
            timestamp_label,
            fork_through_seq,
            rewind_baseline_cp,
            &mut nav_items,
            state,
            t,
        );
    }

    // Optimistic live user bubbles mounted DIRECTLY under `thread-transcript-column` with the
    // exact same path (`.../thread-transcript-column/u-local-{id}/#0/bubble`) and top padding
    // (`12.0` if first turn else `32.0`) that `append_projected_turn` uses once the daemon echoes
    // `MessageUser`, so mid-flight `NodeId` and `bubble.local` never change on poll reconciliation!
    for (idx, opt) in pending_unmatched.iter().enumerate() {
        let pt = if turns.is_empty() && idx == 0 {
            12.0
        } else {
            32.0
        };
        let user_key = format!("u-local-{}", opt.id);
        let nav_idx = nav_items.len();
        let bubble_imgs = bubble_images_for_drafts(&opt.attachments, state);
        nav_items.push(TurnNavItem {
            scope: thread_scope.to_owned(),
            turn_key: user_key.clone(),
            user_key: user_key.clone(),
            user_prompt: turn_nav_prompt_label(&opt.text, opt.attachments.len(), &opt.skill_refs),
            assistant_preview: if state.is_active_thread_running() {
                "正在回复…".into()
            } else {
                "暂无回复".into()
            },
        });
        column = column.child(render_user_turn(
            user_key,
            Some(nav_idx),
            &opt.text,
            &[],
            &opt.skill_refs,
            &bubble_imgs,
            pt,
            format_menu_timestamp_ms(opt.created_at_ms),
            None,
            None,
            None,
            state,
            t,
        ));
    }

    // Fallback running line if the host reported an active run before any turn event arrived.
    let any_turn_active = turns.iter().any(|turn| !turn.status.is_ended());
    if state.is_active_thread_running() && !any_turn_active {
        let active_is_compaction = tl
            .active_run
            .as_ref()
            .is_some_and(|r| r.id.0.starts_with("run_compact_"));
        column = column.child(el().w_full().pt(20.0).child(render_active_turn_status(
            TurnStatus::Running,
            None,
            active_is_compaction,
            t,
        )));
    }

    (
        column.child(
            el().key("transcript-bottom-spacer")
                .w_full()
                .h(28.0)
                .a11y_hidden(),
        ),
        nav_items,
    )
}

/// Renders a live streaming transcript column for a delegated child thread inside the main
/// conversation's subagent tab, reusing the exact same projected turn pipeline.
pub fn build_subagent_workbench_transcript(
    child_thread_id: &str,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let tid = pigcode_protocol::ThreadId(child_thread_id.to_owned());
    let mut column = col()
        .key(format!("wb-subagent-column-{child_thread_id}"))
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .pt(8.0)
        .pb(20.0)
        .gap(0.0);
    if !state.appearance.full_width_page {
        column = column.max_w(TRANSCRIPT_DOCK_W);
    }

    let Some(tl) = state.store.timeline(&tid) else {
        return column.child(
            row().w_full().py(28.0).justify_center().child(
                text("正在加载子代理运行记录…")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    };

    let is_running = state.store.thread(&tid).is_some_and(|th| {
        matches!(
            th.status,
            pigcode_protocol::ThreadStatus::Running | pigcode_protocol::ThreadStatus::Queued
        )
    });
    let turns = tl.projected_turns();
    if turns.is_empty() && !is_running {
        return column.child(
            row().w_full().py(28.0).justify_center().child(
                text("等待子代理输出…")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    }

    let scope = format!("wb-sub-{child_thread_id}");
    let mut dummy_nav = Vec::new();
    for (idx, turn) in turns.iter().enumerate() {
        let timestamp_label = resolve_turn_user_timestamp(tl, turn);
        column = append_projected_turn(
            column,
            &scope,
            idx == 0,
            turn,
            timestamp_label,
            None,
            None,
            &mut dummy_nav,
            state,
            t,
        );
    }

    let any_turn_active = turns.iter().any(|turn| !turn.status.is_ended());
    if is_running && !any_turn_active {
        column = column.child(el().w_full().pt(16.0).child(render_active_turn_status(
            TurnStatus::Running,
            None,
            false,
            t,
        )));
    }

    column.child(el().w_full().h(20.0).a11y_hidden())
}

/// Showcase / headless snapshot transcript built from canonical [`ThreadEvent`]s through the
/// exact same [`ThreadTimeline::projected_turns()`] + two-layer `WorkHeader` / `SummaryGroup`
/// pipeline used in live mode.
fn build_sample_column(state: &DesktopState, t: &PigcodeTheme) -> (El, Vec<TurnNavItem>) {
    let timeline = sample_showcase_timeline();
    let turns = timeline.projected_turns();
    let scope = "th_showcase";

    let mut column = transcript_column_shell(state);
    let mut nav_items = Vec::new();
    for (idx, turn) in turns.iter().enumerate() {
        let timestamp_label = if idx == 0 {
            "今天, 10:00".into()
        } else {
            "今天, 10:02".into()
        };
        let fork_through_seq = turns[idx + 1..]
            .iter()
            .find_map(|next| next.user_seq)
            .map(|seq| seq.saturating_sub(1));
        let rewind_baseline_cp = turns[idx..].iter().find_map(|later| {
            later
                .checkpoints
                .iter()
                .find(|cp| cp.phase == CheckpointPhase::Baseline)
                .map(|cp| cp.checkpoint_id.0.clone())
        });
        column = append_projected_turn(
            column,
            scope,
            idx == 0,
            turn,
            timestamp_label,
            fork_through_seq,
            rewind_baseline_cp,
            &mut nav_items,
            state,
            t,
        );
    }

    // Render any live messages submitted through the composer in showcase mode (skip M0 welcome),
    // mounted directly under `thread-transcript-column` keyed `u-local-{id}/bubble` so
    // `Tx::launch` flies them smoothly out of `composer_input`.
    for msg in state.composer.messages.iter().skip(1) {
        let user_key = format!("u-local-{}", msg.id);
        let nav_idx = nav_items.len();
        let bubble_imgs = bubble_images_for_drafts(&msg.attachments, state);
        nav_items.push(TurnNavItem {
            scope: scope.to_owned(),
            turn_key: user_key.clone(),
            user_key: user_key.clone(),
            user_prompt: turn_nav_prompt_label(&msg.text, msg.attachments.len(), &msg.skill_refs),
            assistant_preview: "暂无回复".into(),
        });
        column = column.child(render_user_turn(
            user_key,
            Some(nav_idx),
            &msg.text,
            &msg.pills,
            &msg.skill_refs,
            &bubble_imgs,
            32.0,
            "今天, 10:05".into(),
            None,
            None,
            None,
            state,
            t,
        ));
    }

    (
        column.child(
            el().key("transcript-bottom-spacer")
                .w_full()
                .h(28.0)
                .a11y_hidden(),
        ),
        nav_items,
    )
}

/// Builds a realistic two-turn showcase timeline exercising:
/// - Turn 1 (`run_sample_1`, 18s): baseline/final checkpoints, reasoning, intermediate narration,
///   and a mixed Explore + Edit(diff) + Bash wave merged into ONE `SummaryGroup`
///   (`已查阅 3 项，已执行 4 命令，已修改 1 文件`) + Markdown answer with Rust `code_frame`.
/// - Turn 2 (`run_sample_2`, 26s): multi-wave 8-command verification interleaved with 3 reasoning
///   blocks + checkpoints that collapse cleanly into ONE `SummaryGroup` (`已执行 8 命令`).
pub fn sample_showcase_timeline() -> ThreadTimeline {
    let mut tl = ThreadTimeline::default();
    let tid = ThreadId("th_showcase".into());
    let mut seq = 0u64;
    let mut push = |run_id: &str, ts: &str, payload: ThreadEventPayload| {
        seq += 1;
        tl.apply_event(ThreadEvent {
            seq,
            thread_id: tid.clone(),
            run_id: Some(RunId(run_id.into())),
            created_at: ts.into(),
            payload,
        });
    };

    // --- Turn 1: Inspect + Edit + Verify (18s) ---
    let r1 = "run_sample_1";
    push(
        r1,
        "2026-12-01T10:00:00Z",
        ThreadEventPayload::MessageUser {
            text: "检查 README 是否需要更新，并核对协议超时与重试配置".into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
        },
    );
    push(
        r1,
        "2026-12-01T10:00:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        r1,
        "2026-12-01T10:00:00Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_sample_1_base".into()),
            phase: CheckpointPhase::Baseline,
            label: Some("更新超时配置与 README 前".into()),
        },
    );
    push(
        r1,
        "2026-12-01T10:00:01Z",
        ThreadEventPayload::Reasoning {
            text: "先检查 README.md 是否包含过期的超时说明，再定位 pigcode-protocol 中的客户端构造逻辑，确认默认值与重试策略后再运行测试验证。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:02Z",
        ThreadEventPayload::MessageAssistant {
            text: "我先核对 README 文档和协议层的客户端构造实现，再补充超时与重试配置。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:03Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "sample-tool-read-0".into(),
            tool_name: "Read".into(),
            summary: Some("README.md".into()),
            input: Some(json!({ "file_path": "README.md" })),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:04Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "sample-tool-read-0".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("# Pigcode\n\nLocal-first multi-host agent desktop.".into()),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:05Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "sample-tool-search-0".into(),
            tool_name: "Glob".into(),
            summary: Some("crates/pigcode-protocol/src/**/*.rs".into()),
            input: Some(json!({ "pattern": "crates/pigcode-protocol/src/**/*.rs" })),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:05Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "sample-tool-search-0".into(),
            tool_name: "Glob".into(),
            is_error: false,
            output: Some(
                "crates/pigcode-protocol/src/lib.rs\ncrates/pigcode-protocol/src/protocol.rs"
                    .into(),
            ),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:06Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "sample-tool-read-1".into(),
            tool_name: "Read".into(),
            summary: Some("crates/pigcode-protocol/src/protocol.rs".into()),
            input: Some(json!({ "file_path": "crates/pigcode-protocol/src/protocol.rs" })),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:06Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "sample-tool-read-1".into(),
            tool_name: "Read".into(),
            is_error: false,
            output: Some("let timeout = Duration::from_secs(5);".into()),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:08Z",
        ThreadEventPayload::Reasoning {
            text: "当前默认超时仅 5 秒且缺少重试上限；将超时调整为 30 秒并设置 retry_limit = 3，再跑协议单测与状态检查。".into(),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:09Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "sample-tool-edit-1".into(),
            tool_name: "Edit".into(),
            summary: Some("crates/pigcode-protocol/src/protocol.rs".into()),
            input: Some(json!({
                "file_path": "crates/pigcode-protocol/src/protocol.rs",
                "old_string": "let timeout = Duration::from_secs(5);",
                "new_string": "let timeout = Duration::from_secs(30);\nlet retry_limit: u32 = 3;\nlet backoff = Duration::from_millis(250);"
            })),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:10Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "sample-tool-edit-1".into(),
            tool_name: "Edit".into(),
            is_error: false,
            output: Some(
                concat!(
                    "@@ -14,5 +14,7 @@ pub fn build_client()\n",
                    "     let mut client = Client::new(config);\n",
                    "-    let timeout = Duration::from_secs(5);\n",
                    "+    let timeout = Duration::from_secs(30);\n",
                    "+    let retry_limit: u8 = 3;\n",
                    "     client.set_timeout(timeout);",
                )
                .into(),
            ),
            parent_tool_use_id: None,
        },
    );
    for (tid, cmd, out) in [
        (
            "sample-tool-shell-0",
            "git status --short",
            " M Cargo.toml\n M README.md\n M crates/pigcode-protocol/src/protocol.rs",
        ),
        (
            "sample-tool-shell-1",
            "cargo test -p pigcode-protocol",
            "test result: ok. 14 passed; 0 failed; 0 ignored",
        ),
        (
            "sample-tool-shell-2",
            "cargo clippy -p pigcode-protocol --all-targets -- -D warnings",
            "Finished `dev` profile target(s) in 1.12s",
        ),
        (
            "sample-tool-shell-3",
            "git diff --stat",
            " crates/pigcode-protocol/src/protocol.rs | 4 ++-\n 1 file changed, 3 insertions(+), 1 deletion(-)",
        ),
    ] {
        push(
            r1,
            "2026-12-01T10:00:13Z",
            ThreadEventPayload::ToolStarted {
                tool_id: tid.into(),
                tool_name: "Bash".into(),
                summary: Some(cmd.into()),
                input: Some(json!({ "command": cmd })),
                parent_tool_use_id: None,
            },
        );
        push(
            r1,
            "2026-12-01T10:00:15Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: tid.into(),
                tool_name: "Bash".into(),
                is_error: false,
                output: Some(out.into()),
                parent_tool_use_id: None,
            },
        );
    }

    // Standalone PlanCard (`ExitPlanMode`) breaking the summary group cleanly
    let plan_md = "\
# 抽出协议超时与重试策略

1. 新建 `crates/pigcode-protocol/src/protocol.rs` 中的默认超时常量 `DEFAULT_TIMEOUT_SECS = 30`
2. 保持 `Client::new` 对外签名不变，补齐 `set_retries(3)` 链式接口
3. 为 `build_client` 补充单元测试并执行全量 `cargo test` 与 `clippy`";
    push(
        r1,
        "2026-12-01T10:00:16Z",
        ThreadEventPayload::ToolStarted {
            tool_id: "sample-tool-plan-1".into(),
            tool_name: "ExitPlanMode".into(),
            summary: Some("抽出协议超时与重试策略".into()),
            input: Some(json!({ "plan": plan_md })),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:16Z",
        ThreadEventPayload::ToolCompleted {
            tool_id: "sample-tool-plan-1".into(),
            tool_name: "ExitPlanMode".into(),
            is_error: false,
            output: Some(plan_md.into()),
            parent_tool_use_id: None,
        },
    );

    push(
        r1,
        "2026-12-01T10:00:16Z",
        ThreadEventPayload::SubagentStarted {
            tool_id: "sample-subagent-t1-explore".into(),
            name: Some("Explore".into()),
            prompt: Some("扫描 README.md 与 Cargo.toml，确认新特性说明是否完整。".into()),
            child_thread_id: None,
            target_agent_id: None,
            target_model_id: None,
            isolation: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:16Z",
        ThreadEventPayload::SubagentCompleted {
            tool_id: "sample-subagent-t1-explore".into(),
            is_error: false,
            summary: Some("检查 README 是否需要更新".into()),
            child_thread_id: None,
        },
    );

    let assistant_md_1 = "\
已核对协议超时配置，将默认超时调整为 `30s` 并补齐重试上限：

```rust
pub fn build_client() -> Result<Client, ProtocolError> {
    let mut client = Client::new(ClientConfig::default());
    client.set_timeout(Duration::from_secs(30)).set_retries(3);
    Ok(client)
}
```

- 已核对 `README.md` 与 `Cargo.toml`，协议单测与静态检查均已通过。";

    push(
        r1,
        "2026-12-01T10:00:17Z",
        ThreadEventPayload::MessageAssistant {
            text: assistant_md_1.into(),
            parent_tool_use_id: None,
        },
    );
    push(
        r1,
        "2026-12-01T10:00:18Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_sample_1_final".into()),
            phase: CheckpointPhase::Final,
            label: Some("协议超时与单测验证完成".into()),
        },
    );
    push(
        r1,
        "2026-12-01T10:00:18Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: Some(CheckpointId("cp_sample_1_final".into())),
        },
    );

    // --- Turn 2: Mixed collapsed SummaryGroup + intermediate narration + 8-command expanded SummaryGroup (26s) ---
    let r2 = "run_sample_2";
    push(
        r2,
        "2026-12-01T10:02:00Z",
        ThreadEventPayload::MessageUser {
            text: "执行全量工作区测试与静态检查，确认没有回归".into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
        },
    );
    push(
        r2,
        "2026-12-01T10:02:00Z",
        ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: Some("claude".into()),
            model_id: Some("claude-sonnet-4-5".into()),
        },
    );
    push(
        r2,
        "2026-12-01T10:02:00Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_sample_2_base".into()),
            phase: CheckpointPhase::Baseline,
            label: Some("全量测试前".into()),
        },
    );

    // Wave A: Read-only exploration -> folds into SummaryGroup #1 (`已查阅 3 项`), keeping Turn 2
    // strictly read-only so Turn 2 renders NO `FileSummary` card even when workspace has dirty diff.
    for (tid, name, summary, fp, out) in [
        (
            "sample-v-read-1",
            "Read",
            "Cargo.toml",
            Some("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\", \"apps/desktop\"]",
        ),
        (
            "sample-v-glob-1",
            "Glob",
            "crates/pigcode-client/src/**/*.rs",
            None,
            "crates/pigcode-client/src/lib.rs\ncrates/pigcode-client/src/timeline.rs",
        ),
        (
            "sample-v-read-2",
            "Read",
            "crates/pigcode-client/src/timeline.rs",
            Some("crates/pigcode-client/src/timeline.rs"),
            "pub fn group_summaries(work: &[TurnWorkItem]) -> Vec<WorkEntry>",
        ),
    ] {
        push(
            r2,
            "2026-12-01T10:02:02Z",
            ThreadEventPayload::ToolStarted {
                tool_id: tid.into(),
                tool_name: name.into(),
                summary: Some(summary.into()),
                input: fp.map(|p| json!({ "file_path": p })),
                parent_tool_use_id: None,
            },
        );
        push(
            r2,
            "2026-12-01T10:02:03Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: tid.into(),
                tool_name: name.into(),
                is_error: false,
                output: Some(out.into()),
                parent_tool_use_id: None,
            },
        );
    }

    // Intermediate assistant narration (preserved inside `turn.work`, separates SummaryGroup #1 and #2)
    push(
        r2,
        "2026-12-01T10:02:04Z",
        ThreadEventPayload::MessageAssistant {
            text: "已核对工作区成员并补齐时间线投影逻辑，下面分批执行全量测试与静态检查。".into(),
            parent_tool_use_id: None,
        },
    );

    struct SampleWave<'a> {
        thought: &'a str,
        cmds: &'a [(&'a str, &'a str, &'a str)],
    }

    let verify_waves: &[SampleWave<'_>] = &[
        SampleWave {
            thought: "第一轮先跑核心协议与客户端状态机单测，确认事件投影与序列化无异常。",
            cmds: &[
                (
                    "sample-v-cmd-1",
                    "cargo test -p pigcode-protocol",
                    "test result: ok. 14 passed; 0 failed",
                ),
                (
                    "sample-v-cmd-2",
                    "cargo test -p pigcode-client",
                    "test result: ok. 9 passed; 0 failed",
                ),
                (
                    "sample-v-cmd-3",
                    "cargo test -p pigcode-terminal",
                    "test result: ok. 6 passed; 0 failed",
                ),
            ],
        },
        SampleWave {
            thought: "核心 crate 均已通过，继续验证桌面端 UI 门禁与无头渲染测试。",
            cmds: &[
                (
                    "sample-v-cmd-4",
                    "cargo test -p pigcode-desktop -- --nocapture",
                    "test result: ok. 29 passed; 0 failed",
                ),
                (
                    "sample-v-cmd-5",
                    "cargo clippy -p pigcode-client --all-targets -- -D warnings",
                    "Finished `dev` profile target(s)",
                ),
                (
                    "sample-v-cmd-6",
                    "cargo clippy -p pigcode-desktop --all-targets -- -D warnings",
                    "Finished `dev` profile target(s)",
                ),
            ],
        },
        SampleWave {
            thought: "单测与 clippy 全部零警告，最后核对工作区改动清单与分支状态。",
            cmds: &[
                (
                    "sample-v-cmd-7",
                    "git status --short",
                    " M crates/pigcode-client/src/timeline.rs\n M apps/desktop/src/ui/transcript.rs",
                ),
                (
                    "sample-v-cmd-8",
                    "git diff --stat",
                    " 2 files changed, 412 insertions(+), 108 deletions(-)",
                ),
            ],
        },
    ];

    for wave in verify_waves {
        push(
            r2,
            "2026-12-01T10:02:06Z",
            ThreadEventPayload::Reasoning {
                text: wave.thought.into(),
                parent_tool_use_id: None,
            },
        );
        for (tid, cmd, out) in wave.cmds {
            push(
                r2,
                "2026-12-01T10:02:10Z",
                ThreadEventPayload::ToolStarted {
                    tool_id: (*tid).into(),
                    tool_name: "Bash".into(),
                    summary: Some((*cmd).into()),
                    input: Some(json!({ "command": *cmd })),
                    parent_tool_use_id: None,
                },
            );
            push(
                r2,
                "2026-12-01T10:02:14Z",
                ThreadEventPayload::ToolCompleted {
                    tool_id: (*tid).into(),
                    tool_name: "Bash".into(),
                    is_error: false,
                    output: Some((*out).into()),
                    parent_tool_use_id: None,
                },
            );
        }
    }

    // Subagent invocation (`Explore`) matching Electron `timeline-work-middle-light.png`
    push(
        r2,
        "2026-12-01T10:02:22Z",
        ThreadEventPayload::SubagentStarted {
            tool_id: "sample-subagent-explore-1".into(),
            name: Some("Explore".into()),
            prompt: Some("扫描 README.md 与 Cargo.toml，确认新特性说明是否完整。".into()),
            child_thread_id: None,
            target_agent_id: None,
            target_model_id: None,
            isolation: None,
        },
    );
    push(
        r2,
        "2026-12-01T10:02:24Z",
        ThreadEventPayload::SubagentCompleted {
            tool_id: "sample-subagent-explore-1".into(),
            is_error: false,
            summary: Some("检查 README 是否需要更新".into()),
            child_thread_id: None,
        },
    );

    let assistant_md_2 = "\
完成了，格式化与校验逻辑已抽到 `crates/pigcode-client/src/timeline.rs`，以下是本次变更评审摘要：

## 改动

| 改动 | 判断 |
| --- | --- |
| `membership-gate.tsx` + 两个测试 | 登录页/会员门视觉重做：去装饰、放大 logo 与主操作按钮，并补充边界单测 |
| 删除 `docs/verification/2026-09-11-ask-tool/*`（14 个证据文件） | 与项目「证据留存」的惯例相反，建议确认是否需要回迁到归档目录后再合并 |
| 删除根目录 3 个 `.node` 产物 | 平台子包 `cursor-runtime-native-<platform>` 已有独立构建产物，清理根目录残留合理 |
| `.omc/*`、`.cursor/rules/pigcursor-workflow.mdc`、`.zcodeignore` | 本地工具状态与工作流规则，是否入库需按团队约定处理并同步更新忽略规则 |

```rust
pub fn format_summary(count: usize) -> String {
    format!(\"已核对 {count} 项检查，全量工作区零回归\")
}
```

- [x] `clippy --all-targets -- -D warnings` 通过
- [x] 全量工作区 42 条测试全部通过
- [ ] README 的用法说明留到下一步

> 排版基于 `opencode-rune` 原生 Rune/Parley 指标（14/22.4 正文、13/20 表格与代码块），窄屏下自动折行无右侧截断。";

    push(
        r2,
        "2026-12-01T10:02:25Z",
        ThreadEventPayload::MessageAssistant {
            text: assistant_md_2.into(),
            parent_tool_use_id: None,
        },
    );
    push(
        r2,
        "2026-12-01T10:02:26Z",
        ThreadEventPayload::CheckpointCreated {
            checkpoint_id: CheckpointId("cp_sample_2_final".into()),
            phase: CheckpointPhase::Final,
            label: Some("全量检查通过".into()),
        },
    );
    push(
        r2,
        "2026-12-01T10:02:26Z",
        ThreadEventPayload::RunCompleted {
            checkpoint_id: Some(CheckpointId("cp_sample_2_final".into())),
        },
    );

    tl
}

// ---------------------------------------------------------------------------
// Layer 1: ProjectedTurn + WorkHeader + Final Answer + Notices + Status
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn append_projected_turn(
    mut column: El,
    scope: &str,
    is_first_turn: bool,
    turn: &ProjectedTurn,
    timestamp_label: String,
    fork_through_seq: Option<u64>,
    rewind_baseline_cp: Option<String>,
    nav_items: &mut Vec<TurnNavItem>,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let has_user = turn.has_user_message();
    let is_model_only_wakeup = turn.subagent_wakeup_info().is_some();

    // 1. User prompt bubble. Synthetic `<subagent_result>` wakeup messages are strictly model-only
    //    (matching ZCode's `visibility: "model-only"`), so they are hidden from both the transcript
    //    and the turn navigator while the parent assistant's continuation renders seamlessly below.
    if has_user && !is_model_only_wakeup {
        let body = turn.user_text.as_deref().unwrap_or("");
        let matched_opt = turn.user_seq.and_then(|seq| {
            state
                .pending_live_sends
                .iter()
                .find(|o| o.thread_id.as_deref() == Some(scope) && o.matched_seq == Some(seq))
        });
        let matched_local_id = matched_opt.map(|o| o.id);
        let user_key = match (matched_local_id, turn.user_seq) {
            (Some(local_id), _) => format!("u-local-{local_id}"),
            (None, Some(seq)) => format!("turn-user-{seq}"),
            (None, None) => format!("turn-user-{}", turn.key),
        };
        let assistant_preview = turn
            .answer
            .as_ref()
            .map(|a| plain_preview(&a.text))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !turn.status.is_ended() {
                    "正在回复…".into()
                } else {
                    "暂无回复".into()
                }
            });
        let pt = if is_first_turn { 12.0 } else { 32.0 };
        let bubble_imgs: Vec<BubbleImageItem> = turn
            .user_attachments
            .iter()
            .enumerate()
            .map(|(idx, att)| {
                let image = state.attachment_images.get(&att.id.0).cloned().or_else(|| {
                    matched_opt
                        .and_then(|o| o.attachments.get(idx))
                        .and_then(|d| state.composer_image_handles.get(&d.local_id).cloned())
                });
                BubbleImageItem {
                    key: att.id.0.clone(),
                    title: att.file_name.clone(),
                    image,
                    width: att.width,
                    height: att.height,
                }
            })
            .collect();
        let skill_refs: &[SkillRef] = if !turn.user_skill_refs.is_empty() {
            &turn.user_skill_refs
        } else if let Some(opt) = matched_opt {
            &opt.skill_refs
        } else {
            &[]
        };
        let display_body = crate::composer::strip_subagent_routing_suffix(body);
        let nav_idx = nav_items.len();
        nav_items.push(TurnNavItem {
            scope: scope.to_owned(),
            turn_key: turn.key.clone(),
            user_key: user_key.clone(),
            user_prompt: turn_nav_prompt_label(
                display_body,
                turn.user_attachments.len(),
                skill_refs,
            ),
            assistant_preview,
        });
        let baseline_cp = rewind_baseline_cp.or_else(|| {
            turn.checkpoints
                .iter()
                .find(|cp| cp.phase == CheckpointPhase::Baseline)
                .map(|cp| cp.checkpoint_id.0.clone())
        });
        column = column.child(render_user_turn(
            user_key,
            Some(nav_idx),
            display_body,
            &[],
            skill_refs,
            &bubble_imgs,
            pt,
            timestamp_label,
            baseline_cp,
            turn.user_seq,
            fork_through_seq,
            state,
            t,
        ));
    }

    // 2..8. Assistant work, notices, final answer, error/status, file summary, and turn actions.
    // Positioned as a sibling directly after the user bubble with crisp 20pt breathing room
    // (`timeline.css` `.turn { gap: 20px }` & `opencode-rune` `rhythm::M = 20pt`).
    let mut turn_col = col()
        .key(format!("turn-{}", turn.key))
        .w_full()
        .min_w(0.0)
        .pt(if has_user && !is_model_only_wakeup {
            20.0
        } else if is_model_only_wakeup {
            12.0
        } else {
            0.0
        })
        .pb(16.0)
        .gap(20.0);
    let mut has_body = false;

    let promoted_subagents = turn.delegated_subagents();
    let has_promoted_subagents = !promoted_subagents.is_empty();

    // 2. Layer 1: Outer `WorkHeader` + Layer 2: `WorkList` (direct children of `.turn`, `gap: 20px`)
    if turn.has_non_promoted_work() {
        has_body = true;
        let forced = turn.is_work_forced_open();
        let can_toggle = turn.can_toggle_work();
        let w_key = work_block_key(scope, &turn.key);
        let work_open = if forced {
            true
        } else {
            state.is_transcript_block_expanded(&w_key, false)
        };

        let mut work_section = col()
            .key(format!("turn-work-{}", turn.key))
            .w_full()
            .min_w(0.0)
            .gap(20.0);

        if turn.status.is_ended() {
            work_section =
                work_section.child(render_work_header(turn, &w_key, can_toggle, work_open, t));
        }

        if work_open {
            work_section = work_section.child(render_work_list(
                scope,
                turn,
                has_promoted_subagents,
                state,
                t,
            ));
        } else if let Some(thumb) = render_latest_group_screenshot_thumbnail(
            &turn.key,
            "turn-collapsed",
            &turn.work,
            state,
            t,
        ) {
            work_section = work_section.child(thumb);
        }

        turn_col = turn_col.child(work_section);
    }

    // 2b. First-class persistent cross-agent Subagent cards (ZCode style: NEVER hidden inside
    //     the collapsed `用时 N 秒 >` trace; stay visible with live brand icon, telemetry &
    //     one-click Workbench jump).
    if has_promoted_subagents {
        has_body = true;
        let mut cards = col()
            .key(format!("turn-subagents-{}", turn.key))
            .w_full()
            .min_w(0.0)
            .gap(8.0);
        for subagent in promoted_subagents {
            cards = cards.child(render_promoted_subagent_card(scope, subagent, state, t));
        }
        turn_col = turn_col.child(cards);
    }

    // 3. Pre-answer notices (always outside `work` so they stay visible when work is collapsed).
    //    Post-answer notices (e.g. `/compact` after the turn ended) render at Step 9 below the answer.
    //    Resolved or ended-turn `run.stalled` notices are archived quietly inside `work` instead of
    //    leaving a bright warning banner above a completed final answer.
    let answer_seq = turn.answer.as_ref().and_then(|a| a.seq);
    let is_post_answer_notice = |n: &TurnNotice| -> bool {
        let Some(ans_seq) = answer_seq else {
            return false;
        };
        n.key
            .strip_prefix("notice-")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|n_seq| n_seq > ans_seq)
    };
    for notice in turn.notices.iter().filter(|n| {
        !is_archived_stall_notice(n, turn)
            && !is_post_answer_notice(n)
            && !is_redundant_error_notice(n, turn)
    }) {
        has_body = true;
        let (level, display_msg) = format_notice_display(notice, turn.status);
        turn_col = turn_col.child(render_notice_banner(
            format!("turn-notice-{}-{}", turn.key, notice.key),
            level,
            &display_msg,
            t,
        ));
    }

    // 4. Final assistant answer (rendered outside `work`, always visible even when work collapses)
    if let Some(answer) = &turn.answer {
        has_body = true;
        let md_key = format!("turn-answer-{}", turn.key);
        turn_col = turn_col.child(render_assistant_message(
            md_key,
            &answer.text,
            answer.streaming,
            state,
            t,
        ));
    }

    // 5. Turn error / interrupted banners (outside `work`)
    if let Some(err) = turn.error.as_deref() {
        has_body = true;
        turn_col = turn_col.child(render_error_banner(
            format!("turn-error-{}", turn.key),
            err,
            t,
        ));
    } else if turn.status == TurnStatus::Interrupted {
        has_body = true;
        turn_col = turn_col.child(render_interrupted_banner(
            format!("turn-interrupted-{}", turn.key),
            turn.interrupted_reason.as_deref(),
            t,
        ));
    }

    // 6. Quiet running/queued status line when turn is active and not waiting for approval/question
    let has_streaming_answer = turn
        .answer
        .as_ref()
        .is_some_and(|a| !a.text.trim().is_empty());
    if matches!(turn.status, TurnStatus::Queued | TurnStatus::Running) && !has_streaming_answer {
        has_body = true;
        let elapsed = active_turn_elapsed_secs(turn.started_at.as_deref());
        turn_col = turn_col.child(render_active_turn_status(
            turn.status,
            elapsed,
            turn.is_compaction(),
            t,
        ));
    }

    // 7. Accurate per-turn `FileSummary` card (`改了 N 个文件 +a -d`, matches `file-summary.tsx`):
    //    Prefers cached immutable `TurnCheckpointDiff` for `(baseline, final)` if loaded (rendering
    //    nothing when 0 files changed), else falls back to `turn.files` extracted from this turn's
    //    completed `FileWrite` tools (rendering nothing on read-only turns).
    if turn.status.is_ended()
        && let Some(summary_el) = render_accurate_turn_file_summary(scope, turn, state, t)
    {
        has_body = true;
        turn_col = turn_col.child(summary_el);
    }

    // 8. TurnActions tucked directly below the turn (Copy icon + optional Checkpoint icon —
    //    matches `turn-actions.tsx` & `timeline.css` `.turn-actions { margin-top: -12px }`)
    if turn.status.is_ended()
        && let Some(answer) = &turn.answer
        && !answer.streaming
        && !answer.text.trim().is_empty()
    {
        has_body = true;
        turn_col = turn_col.child(render_turn_actions(
            format!("turn-answer-{}", turn.key),
            &answer.text,
            !turn.checkpoints.is_empty(),
            state,
            t,
        ));
    }

    // 9. Post-answer notices (e.g. `/compact` triggered after the reply finished)
    for notice in turn.notices.iter().filter(|n| {
        !is_archived_stall_notice(n, turn)
            && is_post_answer_notice(n)
            && !is_redundant_error_notice(n, turn)
    }) {
        has_body = true;
        let (level, display_msg) = format_notice_display(notice, turn.status);
        turn_col = turn_col.child(render_notice_banner(
            format!("turn-notice-{}-{}", turn.key, notice.key),
            level,
            &display_msg,
            t,
        ));
    }

    if has_body {
        column = column.child(turn_col);
    }
    column
}

fn format_work_header_label(turn: &ProjectedTurn) -> String {
    if turn.status == TurnStatus::Interrupted {
        return "已停止".into();
    }
    match turn.elapsed_secs() {
        Some(0) => "用时不到 1 秒".into(),
        Some(secs) if secs < 60 => format!("用时 {secs} 秒"),
        Some(secs) => {
            let mins = secs / 60;
            let rem = secs % 60;
            if rem == 0 {
                format!("用时 {mins} 分")
            } else {
                format!("用时 {mins} 分 {rem} 秒")
            }
        }
        None => "已处理".into(),
    }
}

/// Layer 1 `WorkHeader` matched to `pigcode-electron` `.work-head` & `opencode-rune`:
/// quiet hover-darken-only text + chevron (zero box hover fill) over a full-width `1px` hairline.
fn render_work_header(
    turn: &ProjectedTurn,
    block_key: &str,
    can_toggle: bool,
    open: bool,
    t: &PigcodeTheme,
) -> El {
    let label = format_work_header_label(turn);
    let inner = if !can_toggle {
        row()
            .center_y()
            .child(text(label).font(t.ty_cv_ui).color(t.cv_subtle))
    } else {
        let chevron = if open {
            &icons::CHEVRON_DOWN
        } else {
            &icons::CHEVRON_RIGHT
        };
        let toggle_block_key = block_key.to_owned();
        let a11y_label = if open {
            format!("收起处理过程（{label}）")
        } else {
            format!("展开处理过程（{label}）")
        };

        row()
            .key(format!("work-toggle-{}", turn.key))
            .role("button")
            .label(a11y_label)
            .gap(8.0)
            .center_y()
            .cursor(t.interactive_cursor())
            .hover_group_pointer()
            .on_press(move |s: &mut DesktopState| {
                s.toggle_transcript_block(&toggle_block_key, false);
            })
            .child(
                text(label)
                    .font(t.ty_cv_ui)
                    .color(t.cv_subtle)
                    .group_color(t.text_primary),
            )
            .child(
                icon(chevron, 13.0)
                    .color(t.cv_subtlest)
                    .group_color(t.text_primary),
            )
    };

    col()
        .key(format!("work-header-{}", turn.key))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(row().w_full().center_y().child(inner))
        .child(el().w_full().h(1.0).fill(t.cv_hairline).a11y_hidden())
}

fn active_turn_elapsed_secs(started_at: Option<&str>) -> Option<u64> {
    let raw = started_at.filter(|s| !s.trim().is_empty())?;
    let started = DateTime::parse_from_rfc3339(raw).ok()?.with_timezone(&Utc);
    let secs = (Utc::now() - started).num_seconds();
    (0..=86_400).contains(&secs).then_some(secs as u64)
}

fn format_running_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins} 分")
        } else {
            format!("{mins} 分 {rem} 秒")
        }
    }
}

/// 3×3 dot-matrix active indicator matching `pigcode-electron/packages/ui-primitives/src/styles/indicators.css`
/// (8-frame wandering pulse cycle; static 3rd frame under `reduce_motion`).
fn render_dot_matrix(t: &PigcodeTheme) -> El {
    const STATIC_ON: [bool; 9] = [true, true, false, true, true, false, false, false, true];
    const DELAYS: [f64; 9] = [0.175, 0.525, 0.875, 0.0, 0.35, 0.70, 1.05, 0.175, 0.525];

    let mut grid = col()
        .key("live-dot-matrix")
        .size(11.0, 11.0)
        .justify_between()
        .a11y_hidden();

    for r in 0..3 {
        let mut row_el = row().w_full().justify_between();
        for c in 0..3 {
            let idx = r * 3 + c;
            let mut dot = el()
                .key(format!("dm-{idx}"))
                .size(2.5, 2.5)
                .radius(1.25)
                .fill(t.cv_subtle);
            if t.reduce_motion {
                dot = dot.opacity(if STATIC_ON[idx] { 1.0 } else { 0.12 });
            } else {
                dot = dot.looping(LoopSpec::opacity(1.4, DELAYS[idx], 0.12, 1.0));
            }
            row_el = row_el.child(dot);
        }
        grid = grid.child(row_el);
    }

    el().size(15.0, 15.0).center().child(grid)
}

fn render_active_turn_status(
    status: TurnStatus,
    elapsed_secs: Option<u64>,
    is_compaction: bool,
    t: &PigcodeTheme,
) -> El {
    let label = match (status, is_compaction) {
        (TurnStatus::Queued, true) => "排队压缩上下文",
        (_, true) => "正在压缩上下文",
        (TurnStatus::Queued, false) => "排队中",
        (_, false) => "工作中",
    };
    let mut line = row()
        .key("live-running-indicator")
        .gap(8.0)
        .center_y()
        .child(render_dot_matrix(t))
        .child(render_shimmer_text(
            "live-running-label",
            label,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        ));
    if let Some(secs) = elapsed_secs {
        line = line.child(
            text(format_running_duration(secs))
                .key("live-running-time")
                .font(t.ty_cv_mono_sm)
                .color(t.cv_subtlest),
        );
    }
    line
}

fn render_turn_actions(
    md_key: String,
    body: &str,
    show_checkpoint_jump: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let copy_key = format!("copy-{md_key}");
    let copied = state.is_copied_feedback_active(&copy_key);
    let body_owned = body.to_owned();
    let copy_btn_key = format!("{md_key}-copy-btn");
    let force_copy_help = state.force_tooltip_key.as_deref() == Some(copy_btn_key.as_str());

    let mut copy_btn = el()
        .key(copy_btn_key)
        .role("button")
        .label("复制回答")
        .help(if copied { "已复制" } else { "复制回答" })
        .help_above()
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.copy(&body_owned);
            s.mark_copied(copy_key.clone(), "已复制回答");
        })
        .child(
            icon(if copied { &icons::CHECK } else { &icons::COPY }, 12.5).color(if copied {
                t.cv_added
            } else {
                t.cv_subtle
            }),
        );
    if force_copy_help {
        copy_btn = copy_btn.help_open(true);
    }

    let mut actions = row()
        .key(format!("{md_key}-actions"))
        .w_full()
        .mt(-12.0)
        .gap(4.0)
        .center_y()
        .child(copy_btn);

    if show_checkpoint_jump {
        let cp_btn_key = format!("{md_key}-cp-btn");
        let force_cp_help = state.force_tooltip_key.as_deref() == Some(cp_btn_key.as_str());
        let mut cp_btn = el()
            .key(cp_btn_key)
            .role("button")
            .label("查看检查点")
            .help("查看检查点")
            .help_above()
            .size(24.0, 24.0)
            .center()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                open_checkpoints_tab(s);
            })
            .child(icon(&icons::CLOCK, 12.5).color(t.cv_subtle));
        if force_cp_help {
            cp_btn = cp_btn.help_open(true);
        }
        actions = actions.child(cp_btn);
    }

    actions
}

/// Renders a turn's `FileSummary` strictly from this turn's immutable `(baseline, final)`
/// checkpoint diff (when cached) or this turn's completed `FileWrite` tools (`turn.files`).
/// Returns `None` for read-only turns or 0-file diffs (never leaks unrelated repo dirty files).
fn render_accurate_turn_file_summary(
    scope: &str,
    turn: &ProjectedTurn,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> Option<El> {
    let cp_pair = turn
        .checkpoint_pair()
        .map(|(a, b)| (a.0.clone(), b.0.clone()));
    if let Some(pair) = &cp_pair
        && let Some(cached) = state.turn_checkpoint_diffs.get(pair)
    {
        if cached.files.is_empty() {
            return None;
        }
        return Some(render_file_summary_card(
            format!("turn-files-{}", turn.key),
            format!("files:{scope}:{}", turn.key),
            Some(pair.clone()),
            cached.files.len(),
            cached.added,
            cached.removed,
            &cached.files,
            state,
            t,
        ));
    }

    if turn.files.is_empty() {
        return None;
    }
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let entries: Vec<(String, usize, usize)> = turn
        .files
        .iter()
        .map(|f| {
            total_added += f.added;
            total_removed += f.removed;
            (f.path.clone(), f.added, f.removed)
        })
        .collect();
    Some(render_file_summary_card(
        format!("turn-files-{}", turn.key),
        format!("files:{scope}:{}", turn.key),
        cp_pair,
        entries.len(),
        total_added,
        total_removed,
        &entries,
        state,
        t,
    ))
}

/// Expandable `FileSummary` card matched 1:1 to `pigcode-electron` `file-summary.tsx` & `file-summary.css`:
/// `height: 40px`, `border-radius: 12px`, `border: 1px solid var(--cv-border)`, `background: var(--cv-card)`,
/// leading chevron + `15px` medium `"改了 N 个文件"` + adjacent `+a -d`; expanding lists per-file rows
/// with filename, relative parent path, `+a -d`, and a `"审查"` button opening the Diff tab.
#[allow(clippy::too_many_arguments)]
fn render_file_summary_card(
    card_key: String,
    block_key: String,
    turn_cp_pair: Option<(String, String)>,
    diff_count: usize,
    diff_added: usize,
    diff_removed: usize,
    entries: &[(String, usize, usize)],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let can_expand = !entries.is_empty();
    let expanded = can_expand && state.is_transcript_block_expanded(&block_key, false);
    let chev = if expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let toggle_key = block_key.clone();
    let head_pair = turn_cp_pair.clone();

    let mut head = row()
        .key(format!("{card_key}-head"))
        .role("button")
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .on_press(move |s: &mut DesktopState| {
            if can_expand {
                s.toggle_transcript_block(&toggle_key, false);
            } else {
                s.open_diff_for_turn_or_session(head_pair.clone());
            }
        })
        .child(icon(chev, 12.0).color(t.cv_subtlest))
        .child(
            text(format!("改了 {diff_count} 个文件"))
                .font(t.ty_cv_ui_medium)
                .color(t.text_primary),
        );

    if diff_added > 0 || diff_removed > 0 {
        head = head.child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text(format!("+{diff_added}"))
                        .font(t.ty_cv_ui)
                        .color(t.cv_added),
                )
                .child(
                    text(format!("-{diff_removed}"))
                        .font(t.ty_cv_ui)
                        .color(t.cv_removed),
                ),
        );
    }

    let mut card = col()
        .key(&card_key)
        .w_full()
        .min_w(0.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .clip_rounded(12.0)
        .child(head);

    if expanded {
        let mut list = col().w_full().min_w(0.0);
        for (idx, (path, add, rem)) in entries.iter().enumerate() {
            if idx > 0 {
                list = list.child(el().w_full().h(1.0).fill(t.cv_hairline).a11y_hidden());
            }
            let (name, parent) = split_file_path(path);
            let fp_open = path.clone();
            let fp_row_diff = path.clone();
            let fp_review_diff = path.clone();
            let row_pair = turn_cp_pair.clone();
            let review_pair = turn_cp_pair.clone();
            let mut file_btn = row()
                .key(format!("{card_key}-file-{idx}"))
                .role("button")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .px(4.0)
                .py(2.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.open_diff_for_file(&fp_row_diff, row_pair.clone(), tx);
                })
                .child(icon(&icons::FILE, 15.0).color(t.cv_file_fg))
                .child(
                    text(name.to_owned())
                        .font(t.ty_cv_ui_medium)
                        .color(t.text_primary)
                        .truncate(),
                );
            if let Some(dir) = parent {
                file_btn = file_btn.child(
                    text(dir.to_owned())
                        .font(t.ty_cv_ui)
                        .color(t.cv_subtlest)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            }
            if *add > 0 || *rem > 0 {
                file_btn = file_btn.child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .children((*add > 0).then(|| {
                            text(format!("+{add}"))
                                .font(t.ty_cv_diff_count)
                                .color(t.cv_added)
                        }))
                        .children((*rem > 0).then(|| {
                            text(format!("-{rem}"))
                                .font(t.ty_cv_diff_count)
                                .color(t.cv_removed)
                        })),
                );
            }

            let review_btn = el()
                .key(format!("{card_key}-review-{idx}"))
                .role("button")
                .h(28.0)
                .px(8.0)
                .radius(8.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(t.elevated_bg)
                .border(1.0, t.hairline)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.open_diff_for_file(&fp_review_diff, review_pair.clone(), tx);
                })
                .child(text("审查").font(t.ty_cv_sm).color(t.text_primary));

            let open_btn = el()
                .role("button")
                .label(format!("打开文件 {path}"))
                .help("在工作台打开")
                .help_above()
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.open_workspace_file_from_trace(&fp_open);
                })
                .child(icon(&icons::EXTERNAL_LINK, 12.5).color(t.cv_subtle));

            list = list.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .fill(t.content_bg.alpha(0.55))
                    .child(file_btn)
                    .child(review_btn)
                    .child(open_btn),
            );
        }
        card = card
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden())
            .child(list);
    }

    card
}

fn split_file_path(path: &str) -> (&str, Option<&str>) {
    match path.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (name, (!dir.is_empty()).then_some(dir)),
        _ => (path, None),
    }
}

// ---------------------------------------------------------------------------
// Layer 2: WorkList + SummaryGroup
// ---------------------------------------------------------------------------

fn render_work_list(
    scope: &str,
    turn: &ProjectedTurn,
    skip_promoted_subagents: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let entries = if skip_promoted_subagents {
        turn.grouped_work_excluding_promoted_subagents()
    } else {
        turn.grouped_work()
    };
    let is_turn_active = !turn.status.is_ended();
    let has_streaming_answer = turn
        .answer
        .as_ref()
        .is_some_and(|a| !a.text.trim().is_empty());

    // Exact `pigcode-electron` `.turn-work { gap: 16px }`
    let mut list = col()
        .key(format!("work-list-{}", turn.key))
        .w_full()
        .min_w(0.0)
        .gap(16.0);

    for (entry_idx, entry) in entries.iter().enumerate() {
        let is_tail = is_turn_active && !has_streaming_answer && entry_idx + 1 == entries.len();
        match entry {
            WorkEntry::SummaryGroup { key, items } => {
                list = list.child(render_summary_group(
                    scope, &turn.key, key, items, is_tail, state, t,
                ));
            }
            WorkEntry::Item(item) => {
                list = list.child(render_standalone_work_item(
                    scope, &turn.key, item, state, t,
                ));
            }
        }
    }

    if let Some(note) = format_archived_stall_work_note(turn) {
        list = list.child(
            row()
                .key(format!("work-stall-note-{}", turn.key))
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::CLOCK, 13.0).color(t.cv_subtlest))
                .child(
                    text(note)
                        .font(t.ty_cv_sm)
                        .color(t.cv_subtle)
                        .wrap()
                        .selectable(true)
                        .selection_color(t.selection_bg)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    list
}

fn render_standalone_work_item(
    scope: &str,
    turn_key: &str,
    item: &TurnWorkItem,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    match item {
        // Intermediate formal assistant output acts as a clear visual divider between tool groups
        // (matching `opencode-rune` `rhythm::M = 20pt` prose-to-activity breathing room).
        TurnWorkItem::Message {
            key, text: body, ..
        } => el()
            .key(format!("turn-msg-divider-{turn_key}-{key}"))
            .w_full()
            .min_w(0.0)
            .py(4.0)
            .child(render_assistant_message(
                format!("turn-msg-{turn_key}-{key}"),
                body,
                false,
                state,
                t,
            )),
        TurnWorkItem::Reasoning {
            key,
            text: thought,
            streaming,
            ..
        } => {
            let block_key = reasoning_block_key(scope, turn_key, key);
            let toggle_key = format!("reasoning-toggle-{turn_key}-{key}");
            let label = if *streaming { "正在思考" } else { "思考" };
            render_reasoning_block(
                format!("reasoning-{turn_key}-{key}"),
                &block_key,
                toggle_key,
                label,
                thought,
                *streaming,
                true,
                state,
                t,
            )
        }
        TurnWorkItem::Tool { tool, .. } => render_tool_item(scope, tool, true, state, t),
        TurnWorkItem::Subagent { subagent, .. } => render_subagent_block(scope, subagent, state, t),
        TurnWorkItem::Question { question, .. } => render_question_block(question, t),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_summary_group(
    scope: &str,
    turn_key: &str,
    group_key: &str,
    items: &[TurnWorkItem],
    is_tail: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let block_key = summary_block_key(scope, turn_key, group_key);
    let expanded = state.is_transcript_block_expanded(&block_key, false);
    let toggle_block_key = block_key.clone();

    let any_error = items.iter().any(|item| {
        matches!(
            item,
            TurnWorkItem::Tool { tool, .. } if tool.status == ToolStatus::Error
        )
    });

    let live_preview = is_tail && !expanded;
    let chevron = if expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };

    // Quiet hover-darken-only trigger (no gray hover box fill; foreground deepens to `text_primary`).
    let toggle = if live_preview {
        let snap = build_live_tail_snapshot(items);
        let a11y_label = if snap.detail.is_empty() {
            format!("展开{}", snap.verb)
        } else {
            format!("展开{} {}", snap.verb, snap.detail)
        };
        let roll_key = format!("summary-roll:{scope}:{turn_key}:{group_key}");
        let roll = state
            .transcript_motion
            .sync_preview_roll(&roll_key, snap, t.reduce_motion);
        // Use the full remaining row width right up to the trailing chevron in both centered
        // (696px) and full-width modes (deducting only icon + `正在思考` + gaps + chevron ~92px).
        let max_marquee_w = marquee_max_width(state);
        let pad = 4.0;
        let out_layer = {
            let mut out = el()
                .key("preview-out")
                .pin(Some(0.0), Some(0.0), Some(0.0), None)
                .h(24.0)
                .live_offset(roll.out_offset)
                .live_opacity(roll.out_opacity)
                .a11y_hidden();
            if let Some(prev) = &roll.outgoing {
                out = out.child(render_summary_preview_line(
                    &format!("summary-out-{turn_key}-{group_key}"),
                    prev,
                    false,
                    max_marquee_w,
                    state,
                    t,
                ));
            }
            out
        };
        let in_layer = el()
            .key("preview-in")
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(24.0)
            .live_offset(roll.in_offset)
            .live_opacity(roll.in_opacity)
            .child(render_summary_preview_line(
                &format!("summary-in-{turn_key}-{group_key}"),
                &roll.current,
                true,
                max_marquee_w,
                state,
                t,
            ));
        let roll_viewport = el()
            .key(format!("summary-tail-slot-{turn_key}-{group_key}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(24.0 + 2.0 * pad)
            .py(pad)
            .mt(-pad)
            .mb(-pad)
            .clip_fade(0.0, pad, 0.0, pad)
            .child(
                el().key(format!("summary-roll-stage-{turn_key}-{group_key}"))
                    .w_full()
                    .min_w(0.0)
                    .h(24.0)
                    .child(out_layer)
                    .child(in_layer),
            );

        row()
            .key(format!("summary-toggle-{turn_key}-{group_key}"))
            .role("button")
            .label(a11y_label)
            .w_full()
            .min_h(24.0)
            .gap(8.0)
            .center_y()
            .cursor(t.interactive_cursor())
            .hover_group_pointer()
            .on_press(move |s: &mut DesktopState| {
                s.toggle_transcript_block(&toggle_block_key, false);
            })
            .child(roll_viewport)
            .child(
                icon(chevron, 12.0)
                    .color(t.cv_subtlest)
                    .group_color(t.text_primary)
                    .group_opacity(0.0, 1.0),
            )
    } else {
        let counts = summary_counts(items);
        let icon_kind = summary_icon_kind(items);
        let lead_icon = summary_group_icon(icon_kind);
        let label_text = format_summary_group_label(&counts, is_tail, expanded);
        let icon_color = if any_error { t.danger } else { t.cv_subtle };
        let text_color = if any_error { t.danger } else { t.cv_subtle };

        let mut lead_glyph = icon(lead_icon, 14.5).color(icon_color);
        if !any_error {
            lead_glyph = lead_glyph.group_color(t.text_primary);
        }
        let mut lbl = text(label_text.clone())
            .font(t.ty_cv_ui)
            .color(text_color)
            .truncate()
            .shrink()
            .min_w(0.0);
        if !any_error {
            lbl = lbl.group_color(t.text_primary);
        }

        row()
            .key(format!("summary-toggle-{turn_key}-{group_key}"))
            .role("button")
            .label(if expanded {
                format!("收起{label_text}")
            } else {
                format!("展开{label_text}")
            })
            .min_h(24.0)
            .gap(8.0)
            .center_y()
            .cursor(t.interactive_cursor())
            .hover_group_pointer()
            .on_press(move |s: &mut DesktopState| {
                s.toggle_transcript_block(&toggle_block_key, false);
            })
            .child(lead_glyph)
            .child(lbl)
            .child(
                icon(chevron, 12.0)
                    .color(t.cv_subtlest)
                    .group_color(t.text_primary),
            )
    };

    let mut container = col()
        .key(format!("summary-group-{turn_key}-{group_key}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(row().w_full().min_w(0.0).center_y().child(toggle));

    if !expanded {
        if let Some(thumb) =
            render_latest_group_screenshot_thumbnail(turn_key, group_key, items, state, t)
        {
            container = container.child(thumb);
        }
        return container;
    }

    // Expanded inner trace following `opencode-rune` nested rail (`crates/opencode-ui/src/style.rs`:
    // 1px vertical rail 2pt in, content 14pt in, `gap: 10px`, `scroll_edge_fade(24.0)`).
    // All collapsible items inside `SummaryGroup` (Reasoning, Shell, Tools) default-collapse
    // cleanly so expanding a group presents a scannable trace list; clicking any row expands it.
    let mut inner_col = col()
        .key(format!("summary-scroll-{turn_key}-{group_key}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .max_h(SUMMARY_GROUP_MAX_H)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: is_tail,
        })
        .scroll_edge_fade(24.0);

    for item in items {
        match item {
            TurnWorkItem::Reasoning {
                key,
                text: thought,
                streaming,
                ..
            } => {
                if !thought.trim().is_empty() {
                    inner_col = inner_col.child(render_inline_group_reasoning(
                        scope, turn_key, key, thought, *streaming, state, t,
                    ));
                }
            }
            TurnWorkItem::Tool { tool, .. } => {
                inner_col = inner_col.child(render_tool_item(scope, tool, false, state, t));
            }
            _ => {}
        }
    }

    container = container.child(
        row()
            .w_full()
            .min_w(0.0)
            .pl(2.0)
            .gap(11.0)
            .items_stretch()
            .child(el().w(1.0).fill(t.hairline).a11y_hidden())
            .child(inner_col),
    );
    container
}

/// Renders thinking/reasoning inline inside an expanded `SummaryGroup`:
/// - **Default collapsed (`default_open = false`)** with a `13px` (`t.ty_cv_ui`) header matching
///   sibling tool rows (`🧠 思考 · <heading or first-line snippet> >`), instant hover darkening.
/// - **Expanded body** renders as muted Markdown via [`PigcodeTheme::thought_markdown_style`]
///   (`13/20` in `cv_subtle`) wrapped in the `opencode-rune` second-level `14px` interactive
///   nested rail (brightens on hover and collapses the thought on click).
fn render_inline_group_reasoning(
    scope: &str,
    turn_key: &str,
    item_key: &str,
    thought: &str,
    streaming: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let block_key = reasoning_block_key(scope, turn_key, item_key);
    let expanded = state.is_transcript_block_expanded(&block_key, false);
    let toggle_block_key = block_key.clone();
    let rail_block_key = block_key.clone();
    let root_key = format!("group-reasoning-{turn_key}-{item_key}");
    let toggle_key = format!("group-reasoning-toggle-{turn_key}-{item_key}");
    let tag = if streaming { "正在思考" } else { "思考" };
    let chevron = if expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };

    let heading_preview = (!expanded)
        .then(|| extract_reasoning_heading(thought))
        .flatten();

    let label_el = if streaming {
        render_shimmer_text(
            format!("{root_key}-shimmer"),
            tag,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(tag)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };

    let mut header = row()
        .key(toggle_key)
        .role("button")
        .label(if expanded {
            "收起思考"
        } else {
            "展开思考"
        })
        .shrink()
        .min_w(0.0)
        .min_h(22.0)
        .gap(6.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_transcript_block(&toggle_block_key, false);
        })
        .child(
            icon(&icons::BRAIN, 13.5)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        )
        .child(label_el);

    if let Some(h) = heading_preview {
        header = header.child(
            text(format!("· {h}"))
                .font(t.ty_cv_ui)
                .color(t.cv_subtle)
                .group_color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    }

    header = header.child(
        icon(chevron, 12.0)
            .color(t.cv_subtlest)
            .group_color(t.text_primary),
    );

    let mut block = col()
        .key(root_key.clone())
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(row().w_full().min_w(0.0).center_y().child(header));

    if expanded {
        let body =
            render_thought_markdown(format!("{root_key}-body"), thought, streaming, state, t);
        let body_scroll = col()
            .w_full()
            .min_w(0.0)
            .max_h(180.0)
            .scroll(ScrollSpec {
                stick_bottom: streaming,
            })
            .child(body);

        block = block.child(render_collapsible_nested_rail(
            format!("{root_key}-rail"),
            body_scroll,
            rail_block_key,
            false,
            t,
        ));
    }

    block
}

/// Interactive `opencode-rune` `nested_collapsible` rail (`crates/opencode-ui/src/style.rs:304-337`):
/// `14px` left indent with a `14px` clickable rail strip on the left containing a `1px` vertical
/// hairline `2px` in (matching `t.hairline` visibility at `0.5` rest opacity, brightening
/// instantaneously to `2x` on `1.0` hover, and collapsing the thought block on click without
/// entering Tab order).
fn render_collapsible_nested_rail(
    rail_key: String,
    content: El,
    block_key: String,
    default_open: bool,
    t: &PigcodeTheme,
) -> El {
    // At rest (`group_opacity = 0.5`), effective alpha matches `t.hairline` (crisp, matching the
    // outer `SummaryGroup` rail); on hover (`group_opacity = 1.0`), it doubles to signal collapse.
    let rail_color = t.hairline.alpha((t.hairline.a * 2.0).min(0.45));
    let rail_line = el()
        .key(format!("{rail_key}-line"))
        .pin(Some(2.0), Some(0.0), None, Some(0.0))
        .w(1.0)
        .fill(rail_color)
        .group_opacity(0.5, 1.0)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .a11y_hidden();
    let rail_strip = el()
        .key(rail_key)
        .pin(Some(0.0), Some(2.0), None, Some(2.0))
        .w(14.0)
        .cursor(t.interactive_cursor())
        .hover_group()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .focusable(false)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_transcript_block(&block_key, default_open);
        })
        .child(rail_line);
    col()
        .w_full()
        .min_w(0.0)
        .pl(14.0)
        .child(rail_strip)
        .child(content)
}

/// Renders an expanded reasoning body as muted `13/20` Markdown (`opencode-rune` `style.rs:132`),
/// inheriting `cv_subtle` across text, bold, headings, and inline code chips while keeping
/// cross-message selection continuous inside the enclosing `.selection_group(true)`.
fn render_thought_markdown(
    body_key: String,
    thought: &str,
    streaming: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let text_w = (transcript_text_width(state) - 38.0).max(220.0);
    let md_style = t.thought_markdown_style(text_w);
    let mut md = Markdown::new(thought.trim())
        .style(md_style)
        .highlighter(Highlighter::builtin())
        .selectable(true)
        .scroll_wide(true)
        .wrap_anywhere(true)
        .streaming(streaming);
    if streaming && !t.reduce_motion {
        md = md.reveal(0.18);
    }
    md.build(&t.kit).key(body_key).selection_group(false)
}

fn summary_group_icon(kind: SummaryIconKind) -> &'static Icon {
    match kind {
        SummaryIconKind::Browser => &icons::GLOBE,
        SummaryIconKind::ComputerUse => &icons::LAPTOP,
        SummaryIconKind::Change => &icons::PENCIL,
        SummaryIconKind::Run => &icons::TERMINAL,
        SummaryIconKind::Explore => &icons::SEARCH,
        SummaryIconKind::Reasoning => &icons::BRAIN,
    }
}

fn format_summary_group_label(counts: &SummaryCounts, is_tail: bool, expanded: bool) -> String {
    if counts.total_actions() == 0 {
        return "思考过程".into();
    }

    // Change-only collapsed shortcut: display concise edited filename(s) like Electron `summary-group.tsx`.
    if !expanded
        && counts.explore == 0
        && counts.run == 0
        && counts.browser == 0
        && counts.computer_use == 0
        && counts.unresolved == 0
        && !counts.files.is_empty()
    {
        let verb = if is_tail { "修改" } else { "已修改" };
        return match counts.files.as_slice() {
            [only] => format!("{verb} {}", short_filename(only)),
            [first, second] => {
                format!(
                    "{verb} {}、{}",
                    short_filename(first),
                    short_filename(second)
                )
            }
            [first, ..] => format!(
                "{verb} {} 等 {} 个文件",
                short_filename(first),
                counts.files.len()
            ),
            [] => unreachable!(),
        };
    }

    let mut parts: Vec<String> = Vec::new();
    if counts.browser > 0 {
        parts.push(if is_tail {
            format!("在内置浏览器执行 {} 项操作", counts.browser)
        } else {
            format!("已在内置浏览器完成 {} 项操作", counts.browser)
        });
    }
    if counts.computer_use > 0 {
        if let Some(app) = counts
            .computer_use_app
            .as_deref()
            .filter(|a| !a.trim().is_empty())
        {
            parts.push(if is_tail {
                format!("操作「{app}」{} 步", counts.computer_use)
            } else {
                format!("已操作「{app}」{} 步", counts.computer_use)
            });
        } else {
            parts.push(if is_tail {
                format!("操作桌面 {} 步", counts.computer_use)
            } else {
                format!("已操作桌面 {} 步", counts.computer_use)
            });
        }
    }
    if counts.explore > 0 {
        parts.push(if is_tail {
            format!("查阅 {} 项", counts.explore)
        } else {
            format!("已查阅 {} 项", counts.explore)
        });
    }
    if counts.run > 0 {
        parts.push(if is_tail {
            format!("执行 {} 命令", counts.run)
        } else {
            format!("已执行 {} 命令", counts.run)
        });
    }
    if !counts.files.is_empty() {
        parts.push(if is_tail {
            format!("修改 {} 文件", counts.files.len())
        } else {
            format!("已修改 {} 文件", counts.files.len())
        });
    }
    if counts.unresolved > 0 {
        parts.push(if is_tail {
            format!("修改 {} 处", counts.unresolved)
        } else {
            format!("已修改 {} 处", counts.unresolved)
        });
    }
    parts.join("，")
}

/// Renders an inline clickable rounded screenshot thumbnail card (`max_h: 220px`) opening the
/// full-screen zoomable `image_lightbox` on click.
fn render_tool_screenshot_thumbnail_card(
    key: String,
    shot: &pigcode_client::ToolScreenshotAttachment,
    fallback_title: &str,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> Option<El> {
    let img = state.attachment_images.get(&shot.attachment_id)?.clone();
    if img.size().is_none() && img.intrinsic_size().is_none() {
        return None;
    }
    let natural = img
        .intrinsic_size()
        .or_else(|| img.size().map(|[w, h]| [w as f32, h as f32]))
        .or_else(|| shot.image_size.map(|[w, h]| [w as f32, h as f32]))
        .unwrap_or([360.0, 202.0]);
    let ratio = if natural[1] > 1.0 {
        (natural[0] / natural[1]).clamp(0.45, 2.4)
    } else {
        16.0 / 9.0
    };
    let max_h = 220.0_f32;
    let max_w = 380.0_f32;
    let (card_w, card_h) = if max_h * ratio <= max_w {
        ((max_h * ratio).max(160.0), max_h)
    } else {
        (max_w, (max_w / ratio).clamp(110.0, max_h))
    };
    let title = shot
        .label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_title)
        .to_owned();
    let dim_badge = format!(
        "{}×{}",
        natural[0].round() as u32,
        natural[1].round() as u32
    );
    let open_img = img.clone();
    let open_title = title.clone();

    Some(
        el().key(key)
            .role("button")
            .label(format!("放大查看截图：{title}"))
            .help("点击全屏查看截图")
            .w(card_w)
            .h(card_h)
            .radius(10.0)
            .clip_rounded(10.0)
            .fill(t.field_bg)
            .border(0.5, t.control_border)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.open_image_lightbox(open_title.clone(), open_img.clone());
            })
            .child(
                el().w_full()
                    .h_full()
                    .pixels_fit(img.pixels(), SurfaceFit::Fit),
            )
            .child(
                el().pin(None, None, Some(8.0), Some(8.0))
                    .h(20.0)
                    .px(7.0)
                    .radius(10.0)
                    .center()
                    .fill(t.elevated_bg.alpha(if t.dark { 0.86 } else { 0.92 }))
                    .border(0.5, t.hairline)
                    .child(text(dim_badge).font(t.ty_small).color(t.text_secondary)),
            ),
    )
}

fn render_latest_group_screenshot_thumbnail(
    turn_key: &str,
    group_key: &str,
    items: &[TurnWorkItem],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> Option<El> {
    for item in items.iter().rev() {
        let TurnWorkItem::Tool { tool, .. } = item else {
            continue;
        };
        if tool.status == ToolStatus::Error || tool.status == ToolStatus::Running {
            continue;
        }
        let shots = pigcode_client::extract_tool_screenshot_attachments(tool);
        if let Some(last) = shots.last() {
            let fallback = if classify_tool_family(&tool.name) == ToolFamily::Browser {
                "内置浏览器截图"
            } else {
                "桌面控制截图"
            };
            if let Some(card) = render_tool_screenshot_thumbnail_card(
                format!("summary-shot-{turn_key}-{group_key}"),
                last,
                fallback,
                state,
                t,
            ) {
                return Some(card);
            }
        }
    }
    None
}

fn preview_icon_glyph(kind: PreviewIconKind) -> &'static Icon {
    match kind {
        PreviewIconKind::Brain => &icons::BRAIN,
        PreviewIconKind::File => &icons::FILE,
        PreviewIconKind::Search => &icons::SEARCH,
        PreviewIconKind::Pencil => &icons::PENCIL,
        PreviewIconKind::Globe => &icons::GLOBE,
        PreviewIconKind::Laptop => &icons::LAPTOP,
        PreviewIconKind::Terminal => &icons::TERMINAL,
        PreviewIconKind::Plug => &icons::PLUG,
        PreviewIconKind::Spark => &icons::SPARK,
    }
}

/// Builds a live `SummaryGroup` tail preview snapshot matching `pigcode-electron` `summary-group.tsx`:
/// shows the active item (`active_summary_item`) or the latest item (`items.last()`) so completed
/// commands remain visible (`已执行 ...`) until the next reasoning or tool begins.
fn build_live_tail_snapshot(items: &[TurnWorkItem]) -> SummaryPreviewSnapshot {
    let Some(current) = active_summary_item(items).or_else(|| items.last()) else {
        return SummaryPreviewSnapshot {
            item_key: "idle".into(),
            icon: PreviewIconKind::Spark,
            verb: "正在处理".into(),
            detail: String::new(),
            is_reasoning: false,
            is_running: true,
            is_error: false,
        };
    };
    match current {
        TurnWorkItem::Reasoning {
            key,
            text,
            streaming,
            ..
        } => SummaryPreviewSnapshot {
            item_key: format!("r-{key}"),
            icon: PreviewIconKind::Brain,
            verb: if *streaming { "正在思考" } else { "思考" }.into(),
            detail: latest_reasoning_line(text),
            is_reasoning: true,
            is_running: *streaming,
            is_error: false,
        },
        TurnWorkItem::Tool { tool, .. } => {
            let family = classify_tool_family(&tool.name);
            let is_running = tool.status == ToolStatus::Running;
            let is_error = tool.status == ToolStatus::Error;
            let (icon_kind, verb) = match family {
                ToolFamily::FileRead => (
                    PreviewIconKind::File,
                    if is_running {
                        "正在读取"
                    } else {
                        "已读取"
                    },
                ),
                ToolFamily::Search | ToolFamily::WebFetch => (
                    PreviewIconKind::Search,
                    if is_running {
                        "正在搜索"
                    } else {
                        "已搜索"
                    },
                ),
                ToolFamily::FileWrite => (
                    PreviewIconKind::Pencil,
                    if is_running {
                        "正在修改"
                    } else {
                        "已修改"
                    },
                ),
                ToolFamily::Browser => (
                    PreviewIconKind::Globe,
                    if is_running {
                        "正在浏览"
                    } else {
                        "已浏览"
                    },
                ),
                ToolFamily::ComputerUse => (
                    PreviewIconKind::Laptop,
                    if is_running {
                        "正在操作桌面"
                    } else {
                        "已操作桌面"
                    },
                ),
                ToolFamily::Shell | ToolFamily::TaskOutput | ToolFamily::TaskStop => (
                    PreviewIconKind::Terminal,
                    if is_running {
                        "正在执行"
                    } else {
                        "已执行"
                    },
                ),
                _ => (
                    PreviewIconKind::Plug,
                    if is_running {
                        "正在调用"
                    } else {
                        "已调用"
                    },
                ),
            };
            let detail = tool
                .summary
                .as_deref()
                .and_then(single_line_preview)
                .unwrap_or_else(|| display_tool_target(tool));
            SummaryPreviewSnapshot {
                item_key: format!("t-{}", tool.id),
                icon: icon_kind,
                verb: verb.into(),
                detail,
                is_reasoning: false,
                is_running,
                is_error,
            }
        }
        _ => SummaryPreviewSnapshot {
            item_key: "other".into(),
            icon: PreviewIconKind::Spark,
            verb: "正在处理".into(),
            detail: String::new(),
            is_reasoning: false,
            is_running: true,
            is_error: false,
        },
    }
}

/// Renders one `SummaryGroup` tail preview line (`[🧠 正在思考] <moving marquee>` or
/// `[>_ 已执行 Peek at sibling demo directories]`) with zero `·` dot separator (8pt gap matching
/// `pigcode-electron/packages/ui-primitives/src/styles/tool-row.css`).
fn render_summary_preview_line(
    slot_prefix: &str,
    snap: &SummaryPreviewSnapshot,
    is_live_in: bool,
    max_marquee_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let icon_color = if snap.is_error { t.danger } else { t.cv_subtle };
    let mut lead = icon(preview_icon_glyph(snap.icon), 15.0).color(icon_color);
    if !snap.is_error {
        lead = lead.group_color(t.text_primary);
    }

    let verb_el = if snap.is_running && !snap.is_error {
        render_shimmer_text(
            format!("{slot_prefix}-verb"),
            &snap.verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        let mut lbl = text(snap.verb.clone())
            .font(t.ty_cv_ui)
            .color(if snap.is_error { t.danger } else { t.cv_subtle });
        if !snap.is_error {
            lbl = lbl.group_color(t.text_primary);
        }
        lbl
    };

    let mut line = row()
        .key(format!("{slot_prefix}-row"))
        .w_full()
        .min_w(0.0)
        .h(24.0)
        .gap(8.0)
        .center_y()
        .child(lead)
        .child(verb_el);

    if !snap.detail.is_empty() {
        if snap.is_reasoning {
            if is_live_in {
                line = line.child(render_reasoning_marquee(
                    &format!("{slot_prefix}-marquee"),
                    &snap.detail,
                    max_marquee_w,
                    state,
                    t,
                ));
            } else {
                // Frozen outgoing reasoning line during upward roll exit (left-only fade matching
                // `pigcode-electron` `tool-cards.css:348`).
                let approx_w = approx_label_width(&snap.detail, t.ty_cv_ui.size);
                let overflow = (approx_w - max_marquee_w).max(0.0);
                let left_fade = if overflow > 0.0 { 24.0 } else { 0.0 };
                line = line.child(
                    el().w(approx_w.min(max_marquee_w).max(1.0))
                        .h(22.0)
                        .shrink()
                        .min_w(0.0)
                        .clip_fade(left_fade, 0.0, 0.0, 0.0)
                        .child(
                            row()
                                .absolute(0.0, 0.0)
                                .h(22.0)
                                .center_y()
                                .offset(-overflow, 0.0)
                                .child(
                                    text(snap.detail.clone())
                                        .font(t.ty_cv_ui)
                                        .color(t.cv_subtlest),
                                ),
                        ),
                );
            }
        } else {
            line = line.child(
                text(snap.detail.clone())
                    .font(t.ty_cv_ui)
                    .color(t.cv_subtlest)
                    .group_color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        }
    }

    line
}

/// Available horizontal width for the streaming reasoning marquee viewport: uses the full
/// remaining transcript row width right up to the trailing chevron in both centered (`696px`)
/// and full-width modes (reserving ~`92px` for icon + `正在思考` + gaps + chevron).
pub(crate) fn marquee_max_width(state: &DesktopState) -> f32 {
    (transcript_text_width(state) - 92.0).max(160.0)
}

/// Single-line horizontal moving-text marquee matching `pigcode-electron` `.reasoning-peek`:
/// as new reasoning tokens stream onto the latest line, the inner unwrapped text track smoothly
/// glides leftward via a GPU `Live<[f32; 2]>` track inside a soft-faded viewport (`clip_fade`),
/// keeping short text flush beside `正在思考` with zero wasted gap and honoring `reduce_motion`.
fn render_reasoning_marquee(
    slot_key: &str,
    peek: &str,
    max_viewport_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let font_size = t.ty_cv_ui.size;
    let approx_w = approx_label_width(peek, font_size);
    let frame = state.transcript_motion.sync_marquee(
        slot_key,
        peek,
        approx_w,
        |delta| approx_label_width(delta, font_size),
        max_viewport_w,
        t.reduce_motion,
    );
    let left_fade = if frame.overflow > 0.5 { 24.0 } else { 0.0 };
    let vp_key = slot_key.to_owned();
    let requested_display_w = frame.display_w;
    let measure_key = slot_key.to_owned();
    let measure_text = peek.to_owned();
    let reduce_motion = t.reduce_motion;

    el().key(format!("{slot_key}-viewport"))
        .w(frame.display_w)
        .h(22.0)
        .shrink()
        .min_w(0.0)
        .clip_fade(left_fade, 0.0, 0.0, 0.0)
        .on_layout(move |s: &mut DesktopState, rect| {
            s.transcript_motion.record_marquee_viewport_width(
                &vp_key,
                rect[2],
                requested_display_w,
                reduce_motion,
            );
        })
        .child(
            row()
                .key(format!("{slot_key}-track"))
                .absolute(0.0, 0.0)
                .h(22.0)
                .center_y()
                .live_offset(frame.offset)
                .on_layout(move |s: &mut DesktopState, rect| {
                    s.transcript_motion.record_marquee_width(
                        &measure_key,
                        &measure_text,
                        rect[2],
                        max_viewport_w,
                        reduce_motion,
                    );
                })
                .child(
                    text(peek.to_owned())
                        .font(t.ty_cv_ui)
                        .color(t.cv_subtlest)
                        .group_color(t.text_primary),
                ),
        )
}

/// Returns the latest non-empty line of streaming reasoning text (exact match to
/// `pigcode-electron/packages/ui-chat/src/reasoning.tsx::lastLine`).
fn latest_reasoning_line(thought: &str) -> String {
    thought
        .trim()
        .rsplit('\n')
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn short_filename(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

// ---------------------------------------------------------------------------
// User Message (`opencode-rune` bubble + hover chevron menu),
// Reasoning, Assistant Markdown & Code Frames
// ---------------------------------------------------------------------------

/// Chevron inset from top/right inside the user bubble (`8 + (21 - 20) / 2 = 8.5`, matching
/// `anomalyco/opencode-rune` `crates/session-view/src/timeline/parts.rs::MENU_INSET`).
const USER_MENU_INSET: f32 = 8.5;

#[allow(clippy::too_many_arguments)]
fn render_user_turn(
    key: String,
    nav_idx: Option<usize>,
    body: &str,
    pills: &[String],
    skill_refs: &[SkillRef],
    images: &[BubbleImageItem],
    pt: f32,
    timestamp_label: String,
    checkpoint_id: Option<String>,
    user_seq: Option<u64>,
    fork_through_seq: Option<u64>,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let anchor_key = format!("user-menu-{key}");
    let menu_open = state
        .user_message_menu
        .as_ref()
        .is_some_and(|m| m.anchor_key == anchor_key);

    let fill = t.cv_user_fill;
    let msg_key_for_btn = key.clone();
    let body_for_btn = body.to_owned();
    let ts_for_btn = timestamp_label.clone();
    let cp_for_btn = checkpoint_id.clone();
    let skills_for_btn = skill_refs.to_vec();
    let anchor_for_btn = anchor_key.clone();

    let msg_key_for_rclick = key.clone();
    let body_for_rclick = body.to_owned();
    let ts_for_rclick = timestamp_label;
    let cp_for_rclick = checkpoint_id;
    let skills_for_rclick = skill_refs.to_vec();
    let anchor_for_rclick = anchor_key.clone();

    let mut chevron_btn = el()
        .key(anchor_key)
        .role("button")
        .label("消息操作")
        .help("消息操作")
        .help_above()
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .cursor(t.interactive_cursor())
        .on_press(move |s: &mut DesktopState| {
            let same = s
                .user_message_menu
                .as_ref()
                .is_some_and(|m| m.anchor_key == anchor_for_btn);
            if same {
                s.user_message_menu = None;
            } else {
                s.user_message_menu = Some(UserMessageMenuState {
                    message_key: msg_key_for_btn.clone(),
                    anchor_key: anchor_for_btn.clone(),
                    body: body_for_btn.clone(),
                    timestamp_label: ts_for_btn.clone(),
                    checkpoint_id: cp_for_btn.clone(),
                    user_seq,
                    fork_through_seq,
                    skill_refs: skills_for_btn.clone(),
                });
            }
        })
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.cv_subtle));
    if menu_open {
        chevron_btn = chevron_btn.fill(t.selected);
    } else {
        chevron_btn = chevron_btn.hover(t.hover).press(t.selected);
    }

    // 16pt horizontal fade of the bubble surface directly left of the 20x20 chevron so wrapped
    // prompt words never clash with the corner trigger (`opencode-rune` `parts.rs:208-213`).
    let fade = el()
        .key("menu-fade")
        .w(16.0)
        .h(20.0)
        .linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, fill.alpha(0.0)), (1.0, fill)],
        )
        .a11y_hidden();
    let under = el()
        .key("menu-under")
        .size(20.0, 20.0)
        .fill(fill)
        .child(chevron_btn);
    let corner_base = row()
        .key("menu")
        .pin(None, Some(USER_MENU_INSET), Some(USER_MENU_INSET), None)
        .h(20.0)
        .radius(4.0)
        .child(fade)
        .child(under);
    let corner = if menu_open {
        corner_base.opacity(1.0)
    } else {
        corner_base.group_opacity(0.0, 1.0)
    };

    // Exact `opencode-rune` user bubble (`14/21`, `px(12) py(8)`, `r=10`, soft neutral `cv_user_fill`,
    // NO outer border, NO external copy button, NO model caption underneath). Mounted directly
    // under `thread-transcript-column` so `{key}/#0/bubble` stays 100% invariant mid-flight.
    let mut bubble = col()
        .key("bubble")
        .max_w(BUBBLE_MAX)
        .min_w(48.0)
        .shrink()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .radius(10.0)
        .fill(fill)
        .hover_group_pointer()
        .on_secondary_press(move |s: &mut DesktopState, _press, _tx: &mut Tx| {
            s.user_message_menu = Some(UserMessageMenuState {
                message_key: msg_key_for_rclick.clone(),
                anchor_key: anchor_for_rclick.clone(),
                body: body_for_rclick.clone(),
                timestamp_label: ts_for_rclick.clone(),
                checkpoint_id: cp_for_rclick.clone(),
                user_seq,
                fork_through_seq,
                skill_refs: skills_for_rclick.clone(),
            });
        });

    if !images.is_empty() {
        let single = images.len() == 1;
        let mut grid = row().gap(6.0).flex_wrap();
        for item in images {
            let (tile_w, tile_h) = if single {
                let nat = item
                    .image
                    .as_ref()
                    .and_then(|img| {
                        img.intrinsic_size()
                            .or_else(|| img.size().map(|[w, h]| [w as f32, h as f32]))
                    })
                    .or_else(|| Some([item.width? as f32, item.height? as f32]));
                if let Some([nw, nh]) = nat
                    && nw > 0.0
                    && nh > 0.0
                {
                    let scale = (180.0 / nw).min(132.0 / nh).min(1.0);
                    (
                        (nw * scale).clamp(72.0, 180.0),
                        (nh * scale).clamp(56.0, 132.0),
                    )
                } else {
                    (160.0, 112.0)
                }
            } else {
                (84.0, 84.0)
            };

            let mut tile = el()
                .key(format!("user-bubble-img-{}", item.key))
                .size(tile_w, tile_h)
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .clip_rounded(8.0);

            if let Some(img) = item.image.as_ref().filter(|i| i.is_ready()).cloned() {
                let title = item.title.clone();
                let open_img = img.clone();
                tile = tile
                    .role("button")
                    .label(format!("查看大图 {}", item.title))
                    .help(item.title.clone())
                    .help_above()
                    .cursor(t.interactive_cursor())
                    .on_press(move |s: &mut DesktopState| {
                        s.open_image_lightbox(title.clone(), open_img.clone());
                    })
                    .child(
                        el().w_full()
                            .h_full()
                            .pixels_fit(img.pixels(), SurfaceFit::Fill),
                    );
            } else {
                tile = tile.center().child(
                    icon(&icons::FILE_IMAGE, if single { 20.0 } else { 16.0 }).color(t.text_muted),
                );
            }
            grid = grid.child(tile);
        }
        bubble = bubble.child(grid);
    }

    let skill_style = rune::PillStyle::new()
        .bg(Color::TRANSPARENT)
        .fg(t.skill_mention_fg)
        .icon(&icons::WAND_SPARKLES)
        .pad_x(2.0)
        .margin_x(2.0);
    let (display_body, inline_pills, remaining_legacy_skills) =
        build_inline_user_message_pills(body, skill_refs, skill_style);

    if !remaining_legacy_skills.is_empty() {
        let mut skill_row = row()
            .key(format!("user-bubble-skills-{key}"))
            .gap(6.0)
            .flex_wrap();
        for skill in &remaining_legacy_skills {
            skill_row = skill_row.child(
                row()
                    .key(format!("user-bubble-skill-{key}-{}", skill.id))
                    .h(22.0)
                    .px(8.0)
                    .gap(4.0)
                    .center_y()
                    .radius(11.0)
                    .fill(t.content_bg.alpha(if t.dark { 0.45 } else { 0.85 }))
                    .border(0.5, t.hairline)
                    .child(icon(&icons::WAND_SPARKLES, 11.5).color(t.skill_mention_fg))
                    .child(
                        text(skill.name.clone())
                            .font(t.ty_small)
                            .color(t.skill_mention_fg),
                    ),
            );
        }
        bubble = bubble.child(skill_row);
    }

    if !display_body.trim().is_empty() {
        let mut body_el = text(display_body)
            .font(user_message_text_style(t))
            .color(t.text_primary)
            .wrap_anywhere()
            .selectable(true)
            .selection_color(t.selection_bg)
            .copy_breaks(2, 2);
        if !inline_pills.is_empty() {
            body_el = body_el.pills(inline_pills);
        }
        bubble = bubble.child(body_el);
    }

    if !pills.is_empty() {
        let mut pill_row = row().gap(6.0).flex_wrap();
        for p in pills {
            pill_row = pill_row.child(
                row()
                    .gap(4.0)
                    .center_y()
                    .child(icon(&icons::FILE, 13.5).color(t.cv_file_fg))
                    .child(text(p.clone()).font(t.ty_cv_ui_medium).color(t.cv_file_fg)),
            );
        }
        bubble = bubble.child(pill_row);
    }

    bubble = bubble.child(corner);

    let mut outer = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .pt(pt)
        .justify_end()
        .child(row().w_frac(0.82).justify_end().child(bubble));

    if let Some(idx) = nav_idx {
        let metrics = state.turn_nav_scroll_metrics.clone();
        outer = outer.on_layout_any(move |rect, tx| {
            tx.live_only();
            if let Ok(mut m) = metrics.lock() {
                let content_top = (rect[1] - m.scroll_viewport_top) + m.scroll_y;
                if m.turn_tops.len() <= idx {
                    m.turn_tops.resize(idx + 1, content_top);
                }
                m.turn_tops[idx] = content_top;
            }
        });
    }

    outer
}

/// Mounts the floating user-message action menu (timestamp header + `复制消息` / `从此消息创建新会话`
/// / `撤销对话和代码` & `仅撤销对话` or `撤销`) into the app's top overlay `layer` when opened from
/// a user bubble's `v` chevron or right-click context menu.
pub(crate) fn mount_user_message_menu(
    state: &DesktopState,
    allow_home_mutations: bool,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let Some(menu) = state.user_message_menu.as_ref() else {
        return;
    };

    let body_copy = menu.body.clone();
    let body_fork = menu.body.clone();
    let body_undo = menu.body.clone();
    let body_undo_chat = menu.body.clone();
    let cp_undo = menu.checkpoint_id.clone();
    let has_checkpoint = cp_undo.is_some();
    let user_seq = menu.user_seq;
    let fork_through_seq = menu.fork_through_seq;
    let skills_undo = menu.skill_refs.clone();
    let skills_undo_chat = menu.skill_refs.clone();
    let copy_feedback_key = format!("copy-{}", menu.anchor_key);

    let menu_item =
        |item_key: &'static str, glyph: &'static Icon, label: &'static str, danger: bool| {
            let fg = if danger { t.danger } else { t.text_primary };
            let icon_fg = if danger { t.danger } else { t.cv_subtle };
            instant_interactive(
                row()
                    .key(item_key)
                    .role("menuitem")
                    .label(label)
                    .w_full()
                    .h(30.0)
                    .px(10.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .press(t.selected)
                    .child(icon(glyph, 13.5).color(icon_fg))
                    .child(text(label).font(t.ty_cv_sm).color(fg)),
            )
        };

    let mut card = col()
        .key("user-message-menu-popover")
        .w(200.0)
        .px(4.0)
        .py(4.0)
        .gap(2.0)
        .child(
            row()
                .key("user-menu-timestamp")
                .w_full()
                .px(10.0)
                .py(5.0)
                .center_y()
                .child(
                    text(menu.timestamp_label.clone())
                        .font(t.ty_cv_sm)
                        .color(t.cv_subtlest),
                ),
        )
        .child(hairline(t.hairline).w_full().my(2.0))
        .child(
            menu_item("user-menu-copy", &icons::COPY, "复制消息", false).on_press_tx(
                move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&body_copy);
                    s.user_message_menu = None;
                    s.mark_copied(copy_feedback_key.clone(), "已复制消息");
                },
            ),
        );

    if allow_home_mutations {
        card = card
            .child(
                menu_item("user-menu-fork", &icons::FORK, "从此消息创建新会话", false).on_press_tx(
                    move |s: &mut DesktopState, tx: &mut Tx| {
                        s.fork_new_thread_from_message(&body_fork, fork_through_seq, tx);
                    },
                ),
            )
            .child(hairline(t.hairline).w_full().my(2.0));

        if has_checkpoint {
            card = card
                .child(
                    menu_item("user-menu-undo", &icons::UNDO, "撤销对话和代码", false).on_press_tx(
                        move |s: &mut DesktopState, tx: &mut Tx| {
                            s.undo_user_message(
                                &body_undo,
                                user_seq,
                                cp_undo.as_deref(),
                                &skills_undo,
                                true,
                                tx,
                            );
                        },
                    ),
                )
                .child(
                    menu_item(
                        "user-menu-undo-chat-only",
                        &icons::UNDO,
                        "仅撤销对话",
                        false,
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.undo_user_message(
                            &body_undo_chat,
                            user_seq,
                            None,
                            &skills_undo_chat,
                            false,
                            tx,
                        );
                    }),
                );
        } else {
            card = card.child(
                menu_item("user-menu-undo", &icons::UNDO, "撤销", false).on_press_tx(
                    move |s: &mut DesktopState, tx: &mut Tx| {
                        s.undo_user_message(&body_undo, user_seq, None, &skills_undo, false, tx);
                    },
                ),
            );
        }
    }

    layer.push(
        scrim::<DesktopState>("user-message-menu-scrim", |s| {
            s.user_message_menu = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, card, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        &menu.anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
}

#[allow(clippy::too_many_arguments)]
fn render_reasoning_block(
    key: String,
    block_key: &str,
    toggle_key: String,
    heading: &str,
    thought: &str,
    streaming: bool,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    // Matches `pigcode-electron/packages/ui-chat/src/reasoning.tsx`: standalone reasoning defaults
    // to collapsed (`default_open = false`), showing `[🧠 正在思考]` + single-line horizontal
    // moving-text marquee while streaming (click expands full scrollable reasoning body).
    let expanded = state.is_transcript_block_expanded(block_key, false);
    let chevron = if expanded {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let toggle_block_key = block_key.to_owned();
    let rail_block_key = block_key.to_owned();

    // Quiet hover-darken-only trigger (no gray hover box fill). `.shrink().min_w(0.0)` keeps
    // tight hug on short text while capping cleanly at the parent column on overflowing marquees.
    let mut toggle = row()
        .key(toggle_key)
        .role("button")
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut DesktopState| {
            s.toggle_transcript_block(&toggle_block_key, false);
        });
    if show_icon {
        toggle = toggle.child(
            icon(&icons::BRAIN, 15.0)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        );
    }
    let heading_el = if streaming {
        render_shimmer_text(
            format!("{key}-heading-shimmer"),
            heading,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(heading.to_owned())
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    toggle = toggle.child(heading_el);

    if streaming && !expanded {
        let peek = latest_reasoning_line(thought);
        if !peek.is_empty() {
            let max_marquee_w = marquee_max_width(state);
            toggle = toggle.child(render_reasoning_marquee(
                &format!("reasoning-marquee-{block_key}"),
                &peek,
                max_marquee_w,
                state,
                t,
            ));
        }
    }

    toggle = toggle.child(
        icon(chevron, 12.5)
            .color(t.cv_subtlest)
            .group_color(t.text_primary),
    );

    let body_key = format!("{key}-body");
    let rail_key = format!("{key}-rail");
    let mut block = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(if show_icon { 12.0 } else { 4.0 })
        .child(row().w_full().min_w(0.0).center_y().child(toggle));

    if expanded {
        let reasoning_md = render_thought_markdown(body_key, thought, streaming, state, t);
        let body_scroll = col()
            .w_full()
            .min_w(0.0)
            .max_h(240.0)
            .scroll(ScrollSpec {
                stick_bottom: streaming,
            })
            .child(reasoning_md);

        if show_icon {
            // Standalone reasoning: interactive `opencode-rune` nested rail (`14pt` indent).
            block = block.child(render_collapsible_nested_rail(
                rail_key,
                body_scroll,
                rail_block_key,
                false,
                t,
            ));
        } else {
            block = block.child(body_scroll);
        }
    }

    block
}

fn render_assistant_message(
    md_key: String,
    body: &str,
    streaming: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    render_styled_markdown(
        md_key,
        body,
        transcript_text_width(state),
        streaming,
        state,
        t,
    )
}

/// Shared `opencode-rune`-grade Markdown renderer used by both the conversation transcript and
/// the workbench Markdown file preview: `transcript_markdown_style(text_w)`, `Highlighter::builtin()`,
/// custom monochrome `code_frame` (language label + wrap toggle + one-click Copy) and `diff_frame`,
/// selectable across paragraphs inside an enclosing `.selection_group(true)`.
pub(crate) fn render_styled_markdown(
    md_key: String,
    body: &str,
    text_w: f32,
    streaming: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let md_style = t.transcript_markdown_style(text_w);
    let wrapped_set: HashSet<String> = state.wrapped_code_blocks.clone();
    let copied_active = state.copied_feedback_key.clone();

    let key_for_wrap = md_key.clone();
    let key_for_code = md_key.clone();
    let key_for_diff = md_key.clone();
    let copied_for_code = copied_active.clone();
    let copied_for_diff = copied_active;

    let card_bg = t.cv_code_block_bg;
    let hairline_col = t.hairline;
    let hover_col = t.hover;
    let selected_col = t.selected;
    let cv_subtle = t.cv_subtle;
    let text_primary = t.text_primary;
    let success_col = t.cv_added;
    let ty_lang = t.ty_cv_mono_sm;
    let cursor = t.interactive_cursor();

    let rendered = Markdown::new(body)
        .style(md_style)
        .highlighter(Highlighter::builtin())
        .selectable(true)
        .scroll_wide(true)
        .wrap_anywhere(true)
        .streaming(streaming)
        .code_wrap(move |index, _src| wrapped_set.contains(&format!("{key_for_wrap}:{index}")))
        .code_frame(move |card, cf| {
            let block_id = format!("{key_for_code}:{}", cf.index);
            let copy_key = format!("code-copy:{block_id}");
            let is_copied = copied_for_code.as_deref() == Some(copy_key.as_str());
            let lang_label = cf
                .language
                .filter(|l| !l.trim().is_empty())
                .unwrap_or("text")
                .to_ascii_lowercase();
            let src_copy = cf.source.to_owned();
            let wrap_id = block_id.clone();

            // `opencode-rune` crisp code card (`radius: 8px`, `0.5px` hairline, `24x24` `r=6`
            // Wrap & Copy icon buttons) with clean language header and working wrap/copy.
            let mut wrap_btn = el()
                .key(format!("code-wrap-{block_id}"))
                .role("button")
                .label("切换自动换行")
                .help(if cf.wrapped {
                    "取消自动换行"
                } else {
                    "自动换行"
                })
                .help_above()
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .cursor(cursor)
                .fill(if cf.wrapped {
                    selected_col
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_code_block_wrap(&wrap_id);
                })
                .child(icon(&icons::WRAP_TEXT, 12.5).color(if cf.wrapped {
                    text_primary
                } else {
                    cv_subtle
                }));
            if !cf.wrapped {
                wrap_btn = wrap_btn.hover(hover_col).press(selected_col);
            }

            let copy_btn = el()
                .key(format!("code-copy-{block_id}"))
                .role("button")
                .label("复制代码")
                .help(if is_copied {
                    "已复制"
                } else {
                    "复制代码"
                })
                .help_above()
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .cursor(cursor)
                .hover(hover_col)
                .press(selected_col)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&src_copy);
                    s.mark_copied(copy_key.clone(), "已复制代码");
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
                    .color(if is_copied { success_col } else { cv_subtle }),
                );

            let header = row()
                .key(format!("code-header-{block_id}"))
                .w_full()
                .pl(12.0)
                .pr(6.0)
                .pt(6.0)
                .gap(2.0)
                .center_y()
                .child(text(lang_label).font(ty_lang).color(cv_subtle))
                .child(el().grow(1.0))
                .child(wrap_btn)
                .child(copy_btn);

            col()
                .key(format!("code-frame-{block_id}"))
                .w_full()
                .min_w(0.0)
                .radius(8.0)
                .fill(card_bg)
                .border(0.5, hairline_col)
                .clip_rounded(8.0)
                .child(header)
                .child(card)
        })
        .diff_frame(move |card, df| {
            let block_id = format!("{key_for_diff}:diff:{}", df.index);
            let copy_key = format!("diff-copy:{block_id}");
            let is_copied = copied_for_diff.as_deref() == Some(copy_key.as_str());
            let src_copy = df.source.to_owned();

            let copy_btn = el()
                .key(format!("diff-copy-{block_id}"))
                .role("button")
                .label("复制 Diff")
                .help(if is_copied {
                    "已复制"
                } else {
                    "复制 Diff"
                })
                .help_above()
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .cursor(cursor)
                .hover(hover_col)
                .press(selected_col)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&src_copy);
                    s.mark_copied(copy_key.clone(), "已复制 Diff");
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
                    .color(if is_copied { success_col } else { cv_subtle }),
                );

            let header = row()
                .key(format!("code-header-{block_id}"))
                .w_full()
                .pl(12.0)
                .pr(8.0)
                .pt(8.0)
                .gap(2.0)
                .center_y()
                .child(text("diff").font(ty_lang).color(cv_subtle))
                .child(el().grow(1.0))
                .child(copy_btn);

            col()
                .key(format!("diff-frame-{block_id}"))
                .w_full()
                .min_w(0.0)
                .radius(8.0)
                .fill(card_bg)
                .border(0.5, hairline_col)
                .clip_rounded(8.0)
                .child(header)
                .child(card)
        })
        .build(&t.kit)
        .key(md_key.clone())
        // Clear inner Markdown selection_group so selection seamlessly crosses turns & messages
        // inside the enclosing `thread-transcript-column` `.selection_group(true)`.
        .selection_group(false);

    el().key(format!("{md_key}-wrap"))
        .w_full()
        .min_w(0.0)
        .child(rendered)
}

// ---------------------------------------------------------------------------
// Differentiated Tool Rows (Read / Search / Edit+Diff / Shell+Output / Other)
// ---------------------------------------------------------------------------

fn render_tool_item(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    match classify_tool_family(&tool.name) {
        ToolFamily::SwitchMode => render_plan_card(scope, tool, state, t),
        ToolFamily::FileRead => render_read_tool_row(scope, tool, show_icon, state, t),
        ToolFamily::Search | ToolFamily::WebFetch => {
            render_search_tool_row(scope, tool, show_icon, state, t)
        }
        ToolFamily::FileWrite => render_edit_tool_row(scope, tool, show_icon, state, t),
        ToolFamily::Shell | ToolFamily::TaskOutput | ToolFamily::TaskStop => {
            render_shell_tool_row(scope, tool, show_icon, state, t)
        }
        ToolFamily::Browser => render_automation_tool_row(scope, tool, true, show_icon, state, t),
        ToolFamily::ComputerUse => {
            render_automation_tool_row(scope, tool, false, show_icon, state, t)
        }
        _ => render_other_tool_row(scope, tool, show_icon, &icons::PLUG, state, t),
    }
}

/// Plan card matched 1:1 to `pigcode-electron` `tools/plan.tsx` & `tool-cards.css`:
/// `12px`-radius `elevated_bg` card, `1px` border, `📋 计划` header + `28x28` icon-only Copy button,
/// and rendered `15/24` Markdown plan body.
fn render_plan_card(
    scope: &str,
    tool: &TurnToolCall,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let plan_text = tool
        .output
        .as_deref()
        .or(tool.summary.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(plan_md) = plan_text else {
        return render_other_tool_row(scope, tool, true, &icons::LIST_CHECKS, state, t);
    };

    let copy_key = format!("plan-copy:{}", tool.id);
    let copied = state.is_copied_feedback_active(&copy_key);
    let plan_copy = plan_md.to_owned();

    let header = row()
        .w_full()
        .h(40.0)
        .pt(8.0)
        .pl(16.0)
        .pr(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::LIST_CHECKS, 15.0).color(t.cv_subtle))
        .child(
            text("计划")
                .font(t.ty_cv_ui_medium)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(
            el().key(format!("plan-copy-btn-{}", tool.id))
                .role("button")
                .label("复制计划")
                .help(if copied { "已复制" } else { "复制计划" })
                .help_above()
                .size(28.0, 28.0)
                .radius(8.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&plan_copy);
                    s.mark_copied(copy_key.clone(), "已复制计划");
                })
                .child(
                    icon(if copied { &icons::CHECK } else { &icons::COPY }, 12.5)
                        .color(if copied { t.cv_added } else { t.cv_subtle }),
                ),
        );

    let body = el()
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .pt(8.0)
        .pb(16.0)
        .child(render_assistant_message(
            format!("plan-md-{}", tool.id),
            plan_md,
            false,
            state,
            t,
        ));

    col()
        .key(format!("plan-card-{}", tool.id))
        .w_full()
        .min_w(0.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .clip_rounded(12.0)
        .child(header)
        .child(body)
}

fn tool_status_color(tool: &TurnToolCall, t: &PigcodeTheme) -> Color {
    match tool.status {
        ToolStatus::Running => t.warning,
        ToolStatus::Error => t.danger,
        ToolStatus::Completed | ToolStatus::Stopped => t.cv_subtlest,
    }
}

/// Returns the first non-empty trimmed line of `raw` for single-line `.truncate()` rows.
///
/// Rune's `El::truncate()` disables soft wrapping (`wrap = false`) with `max_lines = 0`, so hard
/// line breaks would still expand the row vertically and bypass line-0 ellipsis detection. When
/// `raw` contains additional non-empty lines, a trailing ` …` marks the omitted continuation.
pub(crate) fn single_line_preview(raw: &str) -> Option<String> {
    let mut lines = raw
        .split(|c| {
            matches!(
                c,
                '\r' | '\n' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
            )
        })
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    if lines.next().is_some() && !first.ends_with('…') {
        Some(format!("{first} …"))
    } else {
        Some(first.to_owned())
    }
}

fn display_tool_target(tool: &TurnToolCall) -> String {
    tool.command
        .as_deref()
        .or(tool.file_path.as_deref())
        .or(tool.summary.as_deref())
        .and_then(single_line_preview)
        .unwrap_or_else(|| pigcode_client::timeline::strip_mcp_tool_prefix(&tool.name).to_owned())
}

fn display_file_target(tool: &TurnToolCall) -> String {
    tool.file_path
        .as_deref()
        .or(tool.summary.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(short_filename)
        .unwrap_or(tool.name.as_str())
        .to_owned()
}

fn render_pending_approval_badge(t: &PigcodeTheme) -> El {
    el().px(6.0)
        .py(1.0)
        .radius(4.0)
        .border(0.5, t.warning.alpha(0.5))
        .child(text("等待审批").font(t.ty_small).color(t.warning))
}

/// Read row matched to `pigcode-electron` `tool-row.css` & `opencode-rune`:
/// quiet hover-darken-only verb + FileChip (`15px` file icon + primary filename) + optional red `"执行失败"`.
fn render_read_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let verb = match tool.status {
        ToolStatus::Running => "正在读取",
        ToolStatus::Stopped => "已停止读取",
        ToolStatus::Completed | ToolStatus::Error => "已读取",
    };
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let target = display_file_target(tool);
    let file_path = tool.file_path.clone().or_else(|| {
        tool.summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains(' '))
            .map(str::to_owned)
    });
    let block_key = tool_block_key(scope, &tool.id);
    let has_output = tool
        .output
        .as_deref()
        .is_some_and(|out| !out.trim().is_empty());
    let expanded = state.is_transcript_block_expanded(&block_key, false);

    // Quiet hover-darken-only trigger (zero gray hover box fill).
    let mut line = row()
        .key(format!("live-tool-row-{}", tool.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if let Some(ref fp) = file_path {
                s.open_workspace_file_from_trace(fp);
            } else if has_output {
                s.toggle_transcript_block(&block_key, false);
            }
        });

    if show_icon {
        let mut g = icon(&icons::FILE, 15.0).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        line = line.child(g);
    }
    let verb_el = if is_running {
        render_shimmer_text(
            format!("tool-verb-{}", tool.id),
            verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(verb)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    line = line.child(verb_el).child(
        row()
            .gap(6.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .child(icon(&icons::FILE, 14.5).color(t.cv_file_fg))
            .child(
                text(target)
                    .font(t.ty_cv_ui)
                    .color(t.cv_subtle)
                    .group_color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            ),
    );
    if is_error {
        line = line.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
    }
    if tool.pending_approval {
        line = line.child(render_pending_approval_badge(t));
    }

    let mut wrap = col().w_full().min_w(0.0).gap(8.0).child(line);
    if expanded
        && let Some(out) = tool.output.as_deref()
        && !out.trim().is_empty()
    {
        wrap = wrap.child(render_tool_output_inset(
            &tool.id, None, out, is_error, state, t,
        ));
    }
    wrap
}

/// Search / Glob row matched to `pigcode-electron` & `opencode-rune`:
/// quiet hover-darken-only verb + pattern + expandable output.
fn render_search_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let verb = match tool.status {
        ToolStatus::Running => "正在搜索",
        ToolStatus::Stopped => "已停止搜索",
        ToolStatus::Completed | ToolStatus::Error => "已搜索",
    };
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let target = tool
        .summary
        .as_deref()
        .and_then(single_line_preview)
        .unwrap_or_else(|| tool.name.clone());
    let has_output = tool
        .output
        .as_deref()
        .is_some_and(|out| !out.trim().is_empty());
    let block_key = tool_block_key(scope, &tool.id);
    let expanded = state.is_transcript_block_expanded(&block_key, false);

    let mut line = row()
        .key(format!("live-tool-row-{}", tool.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if has_output {
                s.toggle_transcript_block(&block_key, false);
            }
        });

    if show_icon {
        let mut g = icon(&icons::SEARCH, 15.0).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        line = line.child(g);
    }
    let verb_el = if is_running {
        render_shimmer_text(
            format!("tool-verb-{}", tool.id),
            verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(verb)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    line = line.child(verb_el).child(
        text(target)
            .font(t.ty_cv_ui)
            .color(t.cv_subtle)
            .group_color(t.text_primary)
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if is_error {
        line = line.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
    }
    if tool.pending_approval {
        line = line.child(render_pending_approval_badge(t));
    }
    if has_output && expanded {
        line = line.child(
            icon(&icons::CHEVRON_DOWN, 12.5)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        );
    }

    let mut wrap = col().w_full().min_w(0.0).gap(8.0).child(line);
    if expanded
        && let Some(out) = tool.output.as_deref()
        && !out.trim().is_empty()
    {
        wrap = wrap.child(render_tool_output_inset(
            &tool.id, None, out, is_error, state, t,
        ));
    }
    wrap
}

/// Edit / Write row matched to `pigcode-electron` & `opencode-rune`:
/// quiet hover-darken-only verb + FileChip + mono `+a -d` diff counts + expandable inline diff preview.
fn render_edit_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let lower = tool.name.to_ascii_lowercase();
    let is_write = lower.contains("write") || lower.contains("create");
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let verb = match tool.status {
        ToolStatus::Running => {
            if is_write {
                "正在写入"
            } else {
                "正在修改"
            }
        }
        ToolStatus::Stopped => "已停止修改",
        ToolStatus::Completed | ToolStatus::Error => {
            if is_write {
                "已写入"
            } else {
                "已修改"
            }
        }
    };
    let target = display_file_target(tool);
    let open_path = tool.file_path.clone();
    let diff_lines = tool.output.as_deref().map(extract_diff_preview_lines);
    let (added, removed) = diff_lines
        .as_deref()
        .map(count_diff_lines)
        .unwrap_or((0, 0));
    let has_preview = tool.output.as_deref().is_some_and(|o| !o.trim().is_empty());
    let block_key = tool_block_key(scope, &tool.id);
    let expanded = state.is_transcript_block_expanded(&block_key, false);

    // Quiet hover-darken-only trigger (no gray hover fill box).
    let mut header = row()
        .key(format!("live-tool-row-{}", tool.id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .hover_group_pointer();

    if show_icon {
        let mut g = icon(&icons::PENCIL, 15.0).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        header = header.child(g);
    }
    let verb_el = if is_running {
        render_shimmer_text(
            format!("tool-verb-{}", tool.id),
            verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(verb)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    header = header.child(verb_el);

    let file_chip_inner = row()
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(icon(&icons::FILE, 14.5).color(t.cv_file_fg))
        .child(
            text(target)
                .font(t.ty_cv_ui)
                .color(t.cv_subtle)
                .group_color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if let Some(fp) = open_path {
        header = header.child(
            el().key(format!("tool-edit-file-{}", tool.id))
                .role("button")
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    s.open_workspace_file_from_trace(&fp);
                })
                .child(file_chip_inner)
                .shrink()
                .min_w(0.0),
        );
    } else {
        header = header.child(file_chip_inner);
    }

    if added > 0 || removed > 0 {
        header = header.child(
            row()
                .gap(4.0)
                .center_y()
                .children((added > 0).then(|| {
                    text(format!("+{added}"))
                        .font(t.ty_cv_diff_count)
                        .color(t.cv_added)
                }))
                .children((removed > 0).then(|| {
                    text(format!("-{removed}"))
                        .font(t.ty_cv_diff_count)
                        .color(t.cv_removed)
                })),
        );
    }
    if is_error {
        header = header.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
    }
    if tool.pending_approval {
        header = header.child(render_pending_approval_badge(t));
    }
    if has_preview {
        let preview_tip = if expanded {
            "收起改动预览"
        } else {
            "展开改动预览"
        };
        header = header.child(
            el().key(format!("tool-edit-toggle-{}", tool.id))
                .role("button")
                .label(preview_tip)
                .help(preview_tip)
                .help_above()
                .size(22.0, 22.0)
                .center()
                .cursor(t.interactive_cursor())
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_transcript_block(&block_key, false);
                })
                .child(
                    icon(
                        if expanded {
                            &icons::CHEVRON_DOWN
                        } else {
                            &icons::CHEVRON_RIGHT
                        },
                        12.5,
                    )
                    .color(t.cv_subtlest)
                    .group_color(t.text_primary),
                ),
        );
    }

    let mut wrap = col().w_full().min_w(0.0).gap(8.0).child(header);
    if expanded
        && let Some(out) = tool.output.as_deref()
        && !out.trim().is_empty()
    {
        if let Some(lines) = diff_lines.filter(|l| !l.is_empty()) {
            wrap = wrap.child(render_inline_diff_preview(&tool.id, &lines, t));
        } else {
            wrap = wrap.child(render_tool_output_inset(
                &tool.id, None, out, is_error, state, t,
            ));
        }
    }
    wrap
}

/// Terminal-style Shell/Command row:
/// quiet hover-darken-only `$ command` mono line expanding into a unified single-card Shell output.
fn render_shell_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let verb = match tool.status {
        ToolStatus::Running => "正在执行",
        ToolStatus::Stopped => "已停止",
        ToolStatus::Completed | ToolStatus::Error => "已执行",
    };
    let command = tool
        .command
        .as_deref()
        .or(tool.summary.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(tool.name.as_str())
        .to_owned();
    let command_preview = single_line_preview(&command).unwrap_or_else(|| command.clone());
    let has_detail =
        !command.is_empty() || tool.output.as_deref().is_some_and(|o| !o.trim().is_empty());
    // Inside `SummaryGroup` (`!show_icon`), all tool cards default-collapse cleanly even on error
    // (inline red `执行失败` stays visible); standalone live/error/pending rows keep auto-open.
    let default_open = show_icon && (is_error || is_running || tool.pending_approval);
    let block_key = tool_block_key(scope, &tool.id);
    let expanded = state.is_transcript_block_expanded(&block_key, default_open);

    // Quiet hover-darken-only trigger (no gray hover box fill).
    let mut line = row()
        .key(format!("live-tool-row-{}", tool.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .min_h(22.0)
        .gap(6.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if has_detail {
                s.toggle_transcript_block(&block_key, default_open);
            }
        });

    if show_icon {
        let mut g = icon(&icons::TERMINAL, 14.0).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        line = line.child(g);
    }
    let verb_el = if is_running {
        render_shimmer_text(
            format!("tool-verb-{}", tool.id),
            verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(verb)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    line = line.child(verb_el).child(
        text(format!("$ {command_preview}"))
            .font(t.ty_tool_code)
            .color(t.cv_subtle)
            .group_color(t.text_primary)
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if is_error {
        line = line.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
    }
    if tool.pending_approval {
        line = line.child(render_pending_approval_badge(t));
    }
    if has_detail {
        line = line.child(
            icon(
                if expanded {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                11.5,
            )
            .color(t.cv_subtlest)
            .group_color(t.text_primary),
        );
    }

    let mut wrap = col().w_full().min_w(0.0).gap(6.0).child(line);
    if expanded && has_detail {
        let out_str = tool.output.as_deref().unwrap_or("");
        wrap = wrap.child(render_tool_output_inset(
            &tool.id,
            Some(&command),
            out_str,
            is_error,
            state,
            t,
        ));
    }
    wrap
}

fn human_automation_tool_verb(
    short_name: &str,
    is_running: bool,
    is_browser: bool,
) -> &'static str {
    let low = short_name.to_ascii_lowercase();
    if is_browser {
        match low.as_str() {
            "browser_open" => {
                if is_running {
                    "正在打开网页"
                } else {
                    "已打开网页"
                }
            }
            "browser_attach_chrome" => {
                if is_running {
                    "正在连接 Chrome"
                } else {
                    "已连接 Chrome"
                }
            }
            "browser_snapshot" => {
                if is_running {
                    "正在读取页面结构"
                } else {
                    "已读取页面结构"
                }
            }
            "browser_find" | "browser_query" => {
                if is_running {
                    "正在查找页面元素"
                } else {
                    "已查找页面元素"
                }
            }
            "browser_get_text" => {
                if is_running {
                    "正在提取正文"
                } else {
                    "已提取正文"
                }
            }
            "browser_screenshot" => {
                if is_running {
                    "正在截取网页"
                } else {
                    "已截取网页"
                }
            }
            "browser_run" => {
                if is_running {
                    "正在操作网页"
                } else {
                    "已操作网页"
                }
            }
            "browser_console_messages" => {
                if is_running {
                    "正在查看控制台"
                } else {
                    "已查看控制台"
                }
            }
            "browser_network_requests" => {
                if is_running {
                    "正在查看网络请求"
                } else {
                    "已查看网络请求"
                }
            }
            "browser_diagnostics" => {
                if is_running {
                    "正在诊断页面"
                } else {
                    "已诊断页面"
                }
            }
            "browser_request_human" => "等待人工接管",
            "browser_resize" => {
                if is_running {
                    "正在调整视口"
                } else {
                    "已调整视口"
                }
            }
            "browser_recording" => {
                if is_running {
                    "正在录制演示"
                } else {
                    "已录制演示"
                }
            }
            "browser_check_url" => {
                if is_running {
                    "正在检查网址策略"
                } else {
                    "已检查网址策略"
                }
            }
            "browser_list_tabs" => {
                if is_running {
                    "正在列举标签页"
                } else {
                    "已列举标签页"
                }
            }
            "browser_close_tab" | "browser_finalize_tabs" => {
                if is_running {
                    "正在整理标签页"
                } else {
                    "已整理标签页"
                }
            }
            "browser_clipboard" => {
                if is_running {
                    "正在访问网页剪贴板"
                } else {
                    "已访问网页剪贴板"
                }
            }
            "browser_download_media" | "browser_list_downloads" => {
                if is_running {
                    "正在处理网页下载"
                } else {
                    "已处理网页下载"
                }
            }
            "browser_upload_image" => {
                if is_running {
                    "正在上传图片"
                } else {
                    "已上传图片"
                }
            }
            "browser_compile_skill" => {
                if is_running {
                    "正在编译网页技能"
                } else {
                    "已编译网页技能"
                }
            }
            _ => {
                if is_running {
                    "正在浏览网页"
                } else {
                    "已浏览网页"
                }
            }
        }
    } else {
        match low.as_str() {
            "computer_permissions" => {
                if is_running {
                    "正在检查桌面权限"
                } else {
                    "已检查桌面权限"
                }
            }
            "computer_windows" => {
                if is_running {
                    "正在列举窗口"
                } else {
                    "已列举窗口"
                }
            }
            "computer_displays" | "computer_switch_display" => {
                if is_running {
                    "正在检查显示器"
                } else {
                    "已检查显示器"
                }
            }
            "computer_request_access" | "computer_list_granted_apps" => {
                if is_running {
                    "正在申请应用授权"
                } else {
                    "已检查应用授权"
                }
            }
            "computer_open_app" => {
                if is_running {
                    "正在打开应用"
                } else {
                    "已打开应用"
                }
            }
            "computer_focus_app" => {
                if is_running {
                    "正在切换应用焦点"
                } else {
                    "已切换应用焦点"
                }
            }
            "computer_screenshot" => {
                if is_running {
                    "正在截取桌面"
                } else {
                    "已截取桌面"
                }
            }
            "computer_appshot" => {
                if is_running {
                    "正在采集窗口画面"
                } else {
                    "已采集窗口画面"
                }
            }
            "computer_ax_snapshot" | "computer_ax_find" | "computer_ax_elements" => {
                if is_running {
                    "正在读取控件树"
                } else {
                    "已读取控件树"
                }
            }
            "computer_ax_press" | "computer_ax_perform_action" => {
                if is_running {
                    "正在点击控件"
                } else {
                    "已点击控件"
                }
            }
            "computer_ax_set_value" | "computer_ax_select_text" => {
                if is_running {
                    "正在编辑控件"
                } else {
                    "已编辑控件"
                }
            }
            "computer_click" => {
                if is_running {
                    "正在点击屏幕"
                } else {
                    "已点击屏幕"
                }
            }
            "computer_type" | "computer_paste" => {
                if is_running {
                    "正在输入文本"
                } else {
                    "已输入文本"
                }
            }
            "computer_key" => {
                if is_running {
                    "正在发送快捷键"
                } else {
                    "已发送快捷键"
                }
            }
            "computer_scroll" => {
                if is_running {
                    "正在滚动窗口"
                } else {
                    "已滚动窗口"
                }
            }
            "computer_read_clipboard" | "computer_write_clipboard" => {
                if is_running {
                    "正在访问剪贴板"
                } else {
                    "已访问剪贴板"
                }
            }
            "computer_run" => {
                if is_running {
                    "正在执行桌面动作"
                } else {
                    "已执行桌面动作"
                }
            }
            _ => {
                if is_running {
                    "正在操作桌面"
                } else {
                    "已操作桌面"
                }
            }
        }
    }
}

fn clean_automation_summary(tool: &TurnToolCall, short_name: &str) -> Option<String> {
    if let Some(s) = tool.summary.as_deref().and_then(single_line_preview) {
        // Hide raw redundant tool names when summary only echoes the raw MCP tool name.
        if s != tool.name && s != short_name {
            return Some(s);
        }
    }
    // Extract a concise one-line target hint from structured JSON output when available.
    let out = tool.output.as_deref()?;
    if let Some(val) = pigcode_client::parse_leading_json(out) {
        if let Some(url) = val
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|u| !u.is_empty())
        {
            return Some(url.to_owned());
        }
        if let Some(app) = val
            .get("window")
            .and_then(|w| w.get("appName"))
            .and_then(|v| v.as_str())
            .filter(|a| !a.is_empty())
        {
            return Some(app.to_owned());
        }
        if let Some(steps) = val.get("steps").and_then(|v| v.as_array()) {
            let n = steps.len();
            if n > 0 {
                return Some(format!("{n} 步动作"));
            }
        }
        if let Some(count) = val
            .get("nodeCount")
            .or_else(|| val.get("elementCount"))
            .or_else(|| val.get("matchCount"))
            .and_then(|v| v.as_u64())
        {
            return Some(format!("{count} 个控件"));
        }
    }
    None
}

fn render_automation_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    is_browser: bool,
    show_icon: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let short_name = pigcode_client::timeline::strip_mcp_tool_prefix(&tool.name);
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let glyph = if is_browser {
        &icons::GLOBE
    } else {
        &icons::LAPTOP
    };
    let verb = human_automation_tool_verb(short_name, is_running, is_browser);
    let target_pill = clean_automation_summary(tool, short_name);
    let has_output = tool.output.as_deref().is_some_and(|o| !o.trim().is_empty());
    let is_browser_screenshot = is_browser && short_name == "browser_screenshot";
    let default_open = show_icon && is_error;
    let block_key = tool_block_key(scope, &tool.id);
    let expanded = state.is_transcript_block_expanded(&block_key, default_open);

    let mut line = row()
        .key(format!("live-tool-row-{}", tool.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .min_h(22.0)
        .gap(7.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if has_output {
                s.toggle_transcript_block(&block_key, default_open);
            }
        });

    if show_icon {
        let mut g = icon(glyph, 14.5).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        line = line.child(g);
    }

    let verb_el = if is_running {
        render_shimmer_text(
            format!("tool-verb-{}", tool.id),
            verb,
            t.ty_cv_ui,
            t.cv_subtlest,
            t.text_primary,
            t,
        )
    } else {
        text(verb)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary)
    };
    line = line.child(verb_el);

    if let Some(target_text) = target_pill {
        line = line.child(
            el().h(20.0)
                .px(7.0)
                .max_w(280.0)
                .radius(10.0)
                .center_y()
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .shrink()
                .min_w(0.0)
                .child(
                    text(target_text)
                        .font(t.ty_small)
                        .color(t.cv_subtle)
                        .group_color(t.text_primary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    if is_browser_screenshot && !is_error && !is_running {
        let parsed_out = tool
            .output
            .as_deref()
            .and_then(pigcode_client::parse_leading_json);
        let jump_tab_id = parsed_out.as_ref().and_then(|v| {
            v.get("tabId")
                .or_else(|| v.get("tab_id"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });
        let jump_url = parsed_out.as_ref().and_then(|v| {
            v.get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| s.starts_with("http"))
                .map(ToOwned::to_owned)
        });
        line = line.child(
            el().key(format!("tool-open-preview-{}", tool.id))
                .role("button")
                .h(20.0)
                .px(7.0)
                .radius(10.0)
                .center()
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    if let Some(ref tid) = jump_tab_id {
                        let active_tid = match &s.home_view {
                            crate::state::HomeView::Thread(t) => Some(t.clone()),
                            _ => None,
                        };
                        s.open_workbench_browser_tab(
                            tid,
                            active_tid.as_deref(),
                            jump_url.as_deref(),
                        );
                    } else {
                        s.open_workbench_browser(jump_url.as_deref());
                    }
                })
                .child(
                    text("查看画面")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .single_line(),
                ),
        );
    }

    if is_error {
        let is_policy_block = tool.output.as_deref().is_some_and(|o| {
            o.contains("硬阻断")
                || o.contains("策略")
                || o.contains("拒绝")
                || o.contains("\"never\"")
        });
        line = line.child(
            text(if is_policy_block {
                "已拦截"
            } else {
                "执行失败"
            })
            .font(t.ty_cv_ui)
            .color(t.danger),
        );
    }
    if tool.pending_approval {
        line = line.child(render_pending_approval_badge(t));
    }
    if has_output && expanded {
        line = line.child(
            icon(&icons::CHEVRON_DOWN, 12.0)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        );
    }

    let mut wrap = col().w_full().min_w(0.0).gap(6.0).child(line);
    if !is_error && !is_running {
        let shots = pigcode_client::extract_tool_screenshot_attachments(tool);
        let fallback_title = if is_browser {
            "内置浏览器截图"
        } else {
            "桌面控制截图"
        };
        for (idx, shot) in shots.iter().enumerate() {
            if let Some(card) = render_tool_screenshot_thumbnail_card(
                format!("tool-screenshot-card-{}-{idx}", tool.id),
                shot,
                fallback_title,
                state,
                t,
            ) {
                wrap = wrap.child(card);
            }
        }
    }
    if expanded
        && let Some(out) = tool.output.as_deref()
        && !out.trim().is_empty()
    {
        wrap = wrap.child(render_tool_output_inset(
            &tool.id, None, out, is_error, state, t,
        ));
    }
    wrap
}

fn render_other_tool_row(
    scope: &str,
    tool: &TurnToolCall,
    show_icon: bool,
    glyph: &'static Icon,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let is_running = tool.status == ToolStatus::Running;
    let is_error = tool.status == ToolStatus::Error;
    let has_output = tool.output.as_deref().is_some_and(|o| !o.trim().is_empty());
    // Inside `SummaryGroup` (`!show_icon`), all tool cards default-collapse cleanly even on error.
    let default_open = show_icon && is_error;
    let block_key = tool_block_key(scope, &tool.id);
    let expanded = state.is_transcript_block_expanded(&block_key, default_open);
    let display_name = pigcode_client::timeline::strip_mcp_tool_prefix(&tool.name).to_owned();

    // Quiet hover-darken-only trigger (no gray hover box fill).
    let mut line = row()
        .key(format!("live-tool-row-{}", tool.id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if has_output {
                s.toggle_transcript_block(&block_key, default_open);
            }
        });

    if show_icon {
        let mut g = icon(glyph, 15.0).color(tool_status_color(tool, t));
        if !is_error && !is_running {
            g = g.group_color(t.text_primary);
        }
        line = line.child(g);
    }
    line = line.child(
        text(display_name)
            .font(t.ty_cv_ui)
            .color(t.cv_subtlest)
            .group_color(t.text_primary),
    );
    if let Some(s) = tool.summary.as_deref().and_then(single_line_preview) {
        line = line.child(
            text(s)
                .font(t.ty_cv_ui)
                .color(t.cv_subtle)
                .group_color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    }
    if is_error {
        line = line.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
    }
    if tool.pending_approval {
        line = line.child(render_pending_approval_badge(t));
    }
    if has_output && expanded {
        line = line.child(
            icon(&icons::CHEVRON_DOWN, 12.5)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        );
    }

    let mut wrap = col().w_full().min_w(0.0).gap(8.0).child(line);
    if expanded
        && let Some(out) = tool.output.as_deref()
        && !out.trim().is_empty()
    {
        wrap = wrap.child(render_tool_output_inset(
            &tool.id, None, out, is_error, state, t,
        ));
    }
    wrap
}

/// Unified single-card Shell / Tool Output container (`r=8`, single `code_inset_bg` `#FAFAFA`/`#242424`
/// fill, `0.5px` hairline border, zero shadow, zero split mid-card divider):
/// - Quiet top-left `Shell` (or `输出`) label
/// - **ONE** top-right `24x24` Copy icon button with tooltip (`复制输出` / `复制命令`)
/// - Optional `$ command` + scrollable monospace output seamlessly inside the same card
/// - Quiet bottom-right footer (`退出码 N` / `执行失败`) when a non-zero exit code or error occurs.
fn render_tool_output_inset(
    tool_id: &str,
    command: Option<&str>,
    output: &str,
    is_error: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let trimmed_out = output.trim_end();
    let clipped: String = if trimmed_out.chars().count() > 1600 {
        let head: String = trimmed_out.chars().take(1600).collect();
        format!("{head}\n…（输出已截断）")
    } else {
        trimmed_out.to_owned()
    };

    let cmd_mono = t.ty_tool_code;
    let copy_key = format!("tool-copy:{tool_id}");
    let copied = state.is_copied_feedback_active(&copy_key);
    let (copy_payload, copy_tip, copy_toast) = if !trimmed_out.is_empty() {
        (trimmed_out.to_owned(), "复制输出", "已复制输出")
    } else if let Some(cmd) = command {
        (cmd.to_owned(), "复制命令", "已复制命令")
    } else {
        (String::new(), "复制输出", "已复制输出")
    };

    let copy_btn = el()
        .key(format!("tool-copy-btn-{tool_id}"))
        .role("button")
        .label(copy_tip)
        .help(if copied { "已复制" } else { copy_tip })
        .help_above()
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.copy(&copy_payload);
            s.mark_copied(copy_key.clone(), copy_toast);
        })
        .child(
            icon(if copied { &icons::CHECK } else { &icons::COPY }, 12.0).color(if copied {
                t.cv_added
            } else {
                t.cv_subtle
            }),
        );

    let card_title = if command.is_some() { "Shell" } else { "输出" };
    let header = row()
        .key(format!("tool-inset-head-{tool_id}"))
        .w_full()
        .min_w(0.0)
        .pl(14.0)
        .pr(10.0)
        .pt(8.0)
        .pb(2.0)
        .center_y()
        .child(text(card_title).font(t.ty_cv_sm).color(t.cv_subtlest))
        .child(el().grow(1.0))
        .child(copy_btn);

    let mut body = col().w_full().min_w(0.0).px(14.0).pt(4.0).pb(10.0).gap(6.0);

    if let Some(cmd) = command {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .items_start()
                .child(text("$").font(cmd_mono).color(t.cv_subtlest))
                .child(
                    text(cmd.to_owned())
                        .font(cmd_mono)
                        .color(t.text_primary)
                        .wrap_anywhere()
                        .selectable(true)
                        .selection_color(t.selection_bg)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }

    if !clipped.is_empty() {
        body = body.child(
            col()
                .w_full()
                .min_w(0.0)
                .max_h(184.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(clipped)
                        .font(cmd_mono)
                        .color(t.cv_subtle)
                        .wrap_anywhere()
                        .selectable(true)
                        .selection_color(t.selection_bg)
                        .copy_breaks(2, 2),
                ),
        );
    }

    let footer_label = match extract_exit_code(trimmed_out) {
        Some(code) if code != 0 => Some(format!("退出码 {code}")),
        Some(_) if is_error => Some("执行失败".into()),
        None if is_error => Some("执行失败".into()),
        _ => None,
    };

    let mut card = col()
        .key(format!("tool-inset-{tool_id}"))
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .fill(t.code_inset_bg)
        .border(0.5, t.hairline)
        .clip_rounded(8.0)
        .child(header)
        .child(body);

    if let Some(status_text) = footer_label {
        card = card.child(
            row()
                .key(format!("tool-inset-footer-{tool_id}"))
                .w_full()
                .px(14.0)
                .pb(8.0)
                .justify_end()
                .center_y()
                .child(text(status_text).font(t.ty_cv_sm).color(t.cv_subtlest)),
        );
    }

    card
}

fn extract_diff_preview_lines(output: &str) -> Vec<&str> {
    let lines: Vec<&str> = output.lines().take(24).collect();
    let looks_like_diff = lines.iter().any(|l| {
        l.starts_with("@@")
            || l.starts_with("+++ ")
            || l.starts_with("--- ")
            || (l.starts_with('+') && !l.starts_with("+++"))
            || (l.starts_with('-') && !l.starts_with("---"))
    });
    if looks_like_diff { lines } else { Vec::new() }
}

fn count_diff_lines(lines: &[&str]) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in lines {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

/// Inline diff preview matched 1:1 to `pigcode-electron` `tool-cards.css` `.inline-diff`:
/// `border-radius: 12px`, `border: 1px solid var(--cv-border)`, `background: var(--cv-card)`,
/// `12/20` mono, and `3px` left accent bar on added/removed lines.
fn render_inline_diff_preview(tool_id: &str, lines: &[&str], t: &PigcodeTheme) -> El {
    let diff_mono = TextStyle {
        line_height: 20.0,
        ..t.ty_cv_mono
    };
    let mut body = col().w_full().py(4.0);
    for (idx, raw) in lines.iter().enumerate() {
        let is_hunk = raw.starts_with("@@") || raw.starts_with("+++") || raw.starts_with("---");
        let is_add = !is_hunk && raw.starts_with('+');
        let is_del = !is_hunk && raw.starts_with('-');
        let (bg, fg, bar_col) = if is_hunk {
            (Color::TRANSPARENT, t.cv_subtlest, Color::TRANSPARENT)
        } else if is_add {
            (t.diff_add_bg, t.text_primary, t.cv_added)
        } else if is_del {
            (t.diff_del_bg, t.text_primary, t.cv_removed)
        } else {
            (Color::TRANSPARENT, t.cv_subtle, Color::TRANSPARENT)
        };
        let shown = if raw.is_empty() { " " } else { *raw };
        body = body.child(
            row()
                .key(format!("edit-diff-{tool_id}-{idx}"))
                .w_full()
                .fill(bg)
                .items_stretch()
                .child(el().w(3.0).fill(bar_col).a11y_hidden())
                .child(
                    el().grow(1.0).shrink().min_w(0.0).px(10.0).child(
                        text(shown.to_owned())
                            .font(diff_mono)
                            .color(fg)
                            .wrap()
                            .selectable(true)
                            .selection_color(t.selection_bg),
                    ),
                ),
        );
    }

    let footer = row()
        .w_full()
        .h(28.0)
        .px(12.0)
        .center_y()
        .child(el().grow(1.0))
        .child(
            row()
                .key(format!("edit-open-diff-{tool_id}"))
                .role("button")
                .h(22.0)
                .px(6.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    open_diff_tab(s);
                })
                .child(icon(&icons::DIFF_PM, 11.5).color(t.cv_subtle))
                .child(
                    text("在工作台查看完整改动")
                        .font(t.ty_cv_sm)
                        .color(t.cv_subtle),
                ),
        );

    col()
        .key(format!("tool-diff-preview-{tool_id}"))
        .w_full()
        .min_w(0.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .clip_rounded(12.0)
        .child(body)
        .child(el().w_full().h(1.0).fill(t.cv_hairline).a11y_hidden())
        .child(footer)
}

// ---------------------------------------------------------------------------
// Subagent, Wakeup Strip, Question, Notice, Error, Interrupted
// ---------------------------------------------------------------------------

/// Suppresses redundant terse adapter notices (`unknown`, `rate_limit`, or messages already
/// surfaced verbatim in `turn.error`) when a formal error banner is rendered for the same turn.
fn is_redundant_error_notice(notice: &TurnNotice, turn: &ProjectedTurn) -> bool {
    let Some(err) = turn.error.as_deref() else {
        return false;
    };
    let msg = notice.message.trim();
    if msg.is_empty() {
        return true;
    }
    let lower = msg.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "unknown" | "rate_limit" | "error" | "api_error" | "overloaded_error"
    ) {
        return true;
    }
    notice.level == NoticeLevel::Error && (err.contains(msg) || msg.contains(err.trim()))
}

pub(crate) fn strip_subagent_brand_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((prefix, rest)) = trimmed.split_once(" · ") {
        let lower = prefix.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "claude"
                | "claude code"
                | "codex"
                | "opencode"
                | "antigravity"
                | "gemini"
                | "gemini cli"
        ) {
            let clean = rest.trim();
            if !clean.is_empty() {
                return clean;
            }
        }
    }
    trimmed
}

pub(crate) fn display_agent_name(agent_id: &str) -> &'static str {
    match agent_id.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        "antigravity" => "Antigravity",
        "gemini" => "Gemini CLI",
        _ => "Agent",
    }
}

pub(crate) fn compact_model_label(model: &str) -> &str {
    let trimmed = model.trim();
    trimmed
        .rsplit_once('/')
        .map(|(_, tail)| tail)
        .filter(|tail| !tail.is_empty())
        .unwrap_or(trimmed)
}

pub(crate) fn format_duration_compact_ms(ms: u64) -> String {
    let secs = ms / 1000;
    if secs == 0 {
        "<1s".to_owned()
    } else if secs < 60 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        }
    }
}

/// Minimalist ZCode-aligned inline Subagent row (`aEn` + `TT` parity) mounted directly in the turn
/// flow: zero outer card box, zero nested bordered buttons — just official Agent brand icon, crisp
/// title, subtle inline live activity / model context, quiet right-aligned duration or attention
/// status, and one-click jump directly into the right-hand Workbench tab.
fn render_promoted_subagent_card(
    scope: &str,
    subagent: &TurnSubagentCall,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let live_task = subagent.child_thread_id.as_ref().and_then(|cid| {
        state
            .delegated_tasks_by_thread
            .values()
            .flatten()
            .find(|task| task.child_thread_id == *cid)
    });

    let agent_id = live_task
        .map(|d| d.target_agent_id.as_str())
        .or(subagent.target_agent_id.as_deref())
        .unwrap_or("");
    let instance_id = live_task.and_then(|d| d.target_instance_id.as_deref());
    let agent_label = display_agent_name(agent_id);
    let raw_title = live_task
        .map(|d| d.title.as_str())
        .or(subagent.name.as_deref())
        .unwrap_or("子代理任务");
    let clean_title = strip_subagent_brand_prefix(raw_title).to_owned();
    let model_id = live_task
        .and_then(|d| d.target_model_id.as_deref())
        .or(subagent.target_model_id.as_deref())
        .filter(|m| !m.trim().is_empty());
    let isolation = live_task
        .map(|d| d.isolation.as_str())
        .or(subagent.isolation.as_deref())
        .unwrap_or("shared");

    let summary_text = live_task
        .and_then(|d| d.result_summary.as_deref())
        .or(subagent.summary.as_deref())
        .filter(|s| !s.trim().is_empty());
    let error_text = live_task
        .and_then(|d| d.error_message.as_deref())
        .filter(|s| !s.trim().is_empty());

    let (is_running, is_attention, is_failed, trailing_label, trailing_color) = if let Some(task) =
        live_task
    {
        match task.pending_kind {
            Some(PendingRequestKind::Approval) => {
                (true, true, false, "等待审批".to_owned(), t.warning)
            }
            Some(PendingRequestKind::Question) => {
                (true, true, false, "等待回答".to_owned(), t.warning)
            }
            None => match task.status {
                DelegatedTaskStatus::Starting
                | DelegatedTaskStatus::Queued
                | DelegatedTaskStatus::Running
                | DelegatedTaskStatus::Waiting => {
                    let elapsed = task
                        .duration_ms
                        .map(format_duration_compact_ms)
                        .unwrap_or_else(|| "运行中".to_owned());
                    (true, false, false, elapsed, t.warning)
                }
                DelegatedTaskStatus::Completed => {
                    let elapsed = task
                        .duration_ms
                        .map(format_duration_compact_ms)
                        .unwrap_or_default();
                    (false, false, false, elapsed, t.cv_subtlest)
                }
                DelegatedTaskStatus::Failed => (false, false, true, "失败".to_owned(), t.danger),
                DelegatedTaskStatus::Cancelled | DelegatedTaskStatus::Interrupted => {
                    (false, false, false, "已停止".to_owned(), t.cv_subtlest)
                }
            },
        }
    } else {
        match subagent.status {
            ToolStatus::Running => (true, false, false, "运行中".to_owned(), t.warning),
            ToolStatus::Completed => (false, false, false, String::new(), t.cv_subtlest),
            ToolStatus::Error => (false, false, true, "失败".to_owned(), t.danger),
            ToolStatus::Stopped => (false, false, false, "已停止".to_owned(), t.cv_subtlest),
        }
    };

    // Quiet single-line secondary context: live activity while running, otherwise compact Agent/model.
    let live_activity = live_task
        .filter(|d| !d.status.is_terminal())
        .and_then(|d| d.current_activity.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let secondary_text = if let Some(act) = live_activity {
        act.to_owned()
    } else if is_failed {
        error_text
            .and_then(|e| e.lines().map(str::trim).find(|l| !l.is_empty()))
            .unwrap_or(agent_label)
            .to_owned()
    } else {
        let mut parts = vec![agent_label.to_owned()];
        if let Some(m) = model_id {
            parts.push(compact_model_label(m).to_owned());
        }
        if isolation == "worktree" {
            parts.push("Worktree".to_owned());
        }
        parts.join(" · ")
    };

    let block_key = subagent_block_key(scope, &subagent.tool_id);
    let expanded = state.is_transcript_block_expanded(&block_key, false);
    let has_detail = subagent.prompt.is_some() || summary_text.is_some() || error_text.is_some();
    let toggle_key = block_key.clone();
    let child_tid_for_click = subagent.child_thread_id.as_ref().map(|c| c.0.clone());
    let title_for_click = clean_title.clone();
    let can_interact = child_tid_for_click.is_some() || has_detail;

    let mut line = row()
        .key(format!("live-subagent-open-wb-{}", subagent.tool_id))
        .role("button")
        .label(if child_tid_for_click.is_some() {
            format!("查看子代理标签页：{clean_title}")
        } else {
            clean_title.clone()
        })
        .w_full()
        .min_w(0.0)
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(if is_attention {
            t.warning.alpha(0.08)
        } else {
            Color::TRANSPARENT
        })
        .cursor(if can_interact {
            t.interactive_cursor()
        } else {
            rune::Cursor::Default
        })
        .hover(if is_attention {
            t.warning.alpha(0.14)
        } else {
            t.hover
        })
        .press(t.selected)
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            if let Some(ref cid) = child_tid_for_click {
                tx.instant();
                s.open_subagent_tab(cid, Some(&title_for_click));
            } else if has_detail {
                s.toggle_transcript_block(&toggle_key, false);
            }
        })
        .child(icons::agent_brand_icon(
            agent_id,
            instance_id,
            agent_label,
            15.0,
            t,
        ))
        .child(
            text(clean_title)
                .font(t.ty_cv_ui_medium)
                .color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(secondary_text)
                .font(t.ty_cv_sm)
                .color(if is_failed { t.danger } else { t.cv_subtlest })
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );

    if is_running && !is_attention {
        line = line.child(el().size(5.5, 5.5).radius(2.75).fill(t.warning));
    }

    if !trailing_label.is_empty() {
        line = line.child(text(trailing_label).font(t.ty_small).color(trailing_color));
    }

    if can_interact {
        line = line.child(
            icon(&icons::CHEVRON_RIGHT, 12.0)
                .color(t.cv_subtlest)
                .group_color(t.text_secondary),
        );
    }

    // Fallback inline expansion only when there is no linked Workbench child thread.
    if subagent.child_thread_id.is_none() && expanded && has_detail {
        let mut detail = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .pl(12.0)
            .py(4.0)
            .gap(6.0);
        if let Some(p) = subagent.prompt.as_deref() {
            detail = detail.child(
                text(p.to_owned())
                    .font(t.ty_cv_sm)
                    .color(t.text_secondary)
                    .wrap(),
            );
        }
        if let Some(sum) = error_text.or(summary_text) {
            detail = detail.child(
                text(sum.to_owned())
                    .font(t.ty_cv_sm)
                    .color(if is_failed { t.danger } else { t.text_primary })
                    .wrap(),
            );
        }
        let guided_detail = row()
            .w_full()
            .min_w(0.0)
            .pl(15.0)
            .child(el().w(1.0).fill(t.cv_hairline).a11y_hidden())
            .child(detail);
        return col()
            .key(format!("live-subagent-{}", subagent.tool_id))
            .w_full()
            .min_w(0.0)
            .gap(2.0)
            .child(line)
            .child(guided_detail);
    }

    el().key(format!("live-subagent-{}", subagent.tool_id))
        .w_full()
        .min_w(0.0)
        .child(line)
}

/// Subagent row matched 1:1 to `pigcode-electron` `subagent-card.tsx` & `timeline-work-middle-light.png`:
/// quiet inline `15/24` `ToolRow` (`BOT` 15px + `"子 Agent"` + olive-green `subagent.name` + task summary);
/// clicking expands a `.tool-card` with prompt and result.
fn render_subagent_block(
    scope: &str,
    subagent: &TurnSubagentCall,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let role_name = subagent
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Agent");
    let preview = subagent
        .summary
        .as_deref()
        .or(subagent.prompt.as_deref())
        .unwrap_or("");

    let block_key = subagent_block_key(scope, &subagent.tool_id);
    let expanded = state.is_transcript_block_expanded(&block_key, false);
    let has_detail = subagent.prompt.is_some() || subagent.summary.is_some();
    let toggle_key = block_key.clone();

    // Quiet hover-darken-only trigger (no gray hover box fill; preserves olive `cv_subagent_fg`).
    let mut line = row()
        .key(format!("live-subagent-toggle-{}", subagent.tool_id))
        .role("button")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .cursor(t.interactive_cursor())
        .hover_group_pointer()
        .on_press(move |s: &mut DesktopState| {
            if has_detail {
                s.toggle_transcript_block(&toggle_key, false);
            }
        })
        .child(
            icon(&icons::BOT, 15.0)
                .color(t.cv_subtle)
                .group_color(t.text_primary),
        )
        .child(
            text("子 Agent")
                .font(t.ty_cv_ui)
                .color(t.cv_subtle)
                .group_color(t.text_primary),
        )
        .child(
            text(role_name.to_owned())
                .font(t.ty_cv_ui)
                .color(t.cv_subagent_fg),
        );

    if !preview.is_empty() {
        line = line.child(
            text(preview.to_owned())
                .font(t.ty_cv_ui)
                .color(t.cv_subtle)
                .group_color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    }

    if subagent.isolation.as_deref() == Some("worktree") {
        line = line.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(text("Worktree").font(t.ty_small).color(t.text_muted)),
        );
    }

    match subagent.status {
        ToolStatus::Error => {
            line = line.child(text("执行失败").font(t.ty_cv_ui).color(t.danger));
        }
        ToolStatus::Stopped => {
            line = line.child(text("已停止").font(t.ty_cv_ui).color(t.cv_subtlest));
        }
        ToolStatus::Running => {
            line = line.child(el().size(6.0, 6.0).radius(3.0).fill(t.warning));
        }
        ToolStatus::Completed => {}
    }

    if let Some(child_tid) = subagent.child_thread_id.as_ref() {
        let open_cid = child_tid.0.clone();
        let open_title = role_name.to_owned();
        line = line.child(
            row()
                .key(format!("live-subagent-open-wb-{}", subagent.tool_id))
                .role("button")
                .label("查看子代理标签页")
                .px(7.0)
                .py(2.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.hairline)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.instant();
                    s.open_subagent_tab(&open_cid, Some(&open_title));
                })
                .child(icon(&icons::BOT, 11.5).color(t.text_secondary))
                .child(text("查看详情").font(t.ty_small).color(t.text_secondary)),
        );
    }

    if has_detail && expanded {
        line = line.child(
            icon(&icons::CHEVRON_DOWN, 12.5)
                .color(t.cv_subtlest)
                .group_color(t.text_primary),
        );
    }

    let mut wrap = col()
        .key(format!("live-subagent-{}", subagent.tool_id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(line);

    if expanded && has_detail {
        let mut detail = col()
            .w_full()
            .px(16.0)
            .py(12.0)
            .gap(12.0)
            .radius(12.0)
            .fill(t.elevated_bg)
            .border(1.0, t.hairline);
        if let Some(p) = subagent.prompt.as_deref() {
            detail = detail.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("指令").font(t.ty_cv_sm).color(t.cv_subtle))
                    .child(
                        text(p.to_owned())
                            .font(t.ty_transcript)
                            .color(t.text_primary)
                            .wrap()
                            .selectable(true)
                            .selection_color(t.selection_bg),
                    ),
            );
        }
        if let Some(sum) = subagent.summary.as_deref() {
            detail = detail.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(text("结果").font(t.ty_cv_sm).color(t.cv_subtle))
                    .child(
                        text(sum.to_owned())
                            .font(t.ty_transcript)
                            .color(if subagent.status == ToolStatus::Error {
                                t.danger
                            } else {
                                t.text_primary
                            })
                            .wrap()
                            .selectable(true)
                            .selection_color(t.selection_bg),
                    ),
            );
        }
        wrap = wrap.child(detail);
    }

    wrap
}

fn render_question_block(question: &TurnQuestionItem, t: &PigcodeTheme) -> El {
    let answered = !question.answers.is_empty();
    let status_label = if answered {
        "已回答"
    } else {
        "等待回答"
    };
    let mut card = col()
        .key(format!("turn-question-{}", question.request_id.0))
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.elevated_bg)
        .border(1.0, t.hairline)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(icon(&icons::INFO_CIRCLE, 15.0).color(t.cv_subtle))
                .child(
                    text("交互确认")
                        .font(t.ty_cv_ui_medium)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(text(status_label).font(t.ty_cv_sm).color(if answered {
                    t.cv_subtlest
                } else {
                    t.warning
                })),
        );

    for q in &question.questions {
        let mut q_col = col().w_full().min_w(0.0).gap(3.0).child(
            text(q.question.clone())
                .font(t.ty_cv_ui_medium)
                .color(t.text_primary)
                .wrap()
                .selectable(true)
                .selection_color(t.selection_bg),
        );
        if let Some(ans) = question.answers.iter().find(|a| a.question_id == q.id) {
            let mut parts: Vec<String> = ans.selected.clone();
            if let Some(custom) = ans.custom_text.as_deref().filter(|s| !s.trim().is_empty()) {
                parts.push(custom.trim().to_owned());
            }
            if !parts.is_empty() {
                q_col = q_col.child(
                    text(parts.join("、"))
                        .font(t.ty_cv_ui)
                        .color(t.cv_subtle)
                        .wrap()
                        .selectable(true)
                        .selection_color(t.selection_bg),
                );
            }
        }
        card = card.child(q_col);
    }

    card
}

fn is_archived_stall_notice(notice: &TurnNotice, turn: &ProjectedTurn) -> bool {
    if !notice.is_stall_notice() || turn.work.is_empty() {
        return false;
    }
    notice.resolved || turn.status.is_ended()
}

fn format_stall_secs(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} 分钟", secs / 60)
    } else {
        format!("{secs} 秒")
    }
}

fn extract_stall_duration_label(message: &str) -> String {
    if let Some(rest) = message.split("has produced no events for ").nth(1) {
        let token = rest.trim_end_matches('.').trim();
        if let Some(ms) = token.strip_suffix("ms")
            && !ms.is_empty()
            && ms.chars().all(|c| c.is_ascii_digit())
        {
            return format!("{ms}ms");
        }
        if let Some(secs_str) = token.strip_suffix('s')
            && let Ok(secs) = secs_str.parse::<u64>()
        {
            return format_stall_secs(secs);
        }
    }
    if let Some(rest) = message.split("超过 ").nth(1) {
        let token = rest.split("无新进展").next().unwrap_or("").trim();
        if !token.is_empty() {
            return token.to_owned();
        }
    }
    "2 分钟".to_owned()
}

fn format_archived_stall_work_note(turn: &ProjectedTurn) -> Option<String> {
    let archived: Vec<&TurnNotice> = turn
        .notices
        .iter()
        .filter(|n| is_archived_stall_notice(n, turn))
        .collect();
    let latest = *archived.last()?;
    let dur = extract_stall_duration_label(&latest.message);
    let recovered = archived.iter().all(|n| n.resolved) || turn.status == TurnStatus::Completed;
    let count_suffix = if archived.len() > 1 {
        format!("（共 {} 次）", archived.len())
    } else {
        String::new()
    };
    if recovered {
        Some(format!(
            "执行期间曾等待响应超过 {dur}{count_suffix}，随后已恢复"
        ))
    } else {
        Some(format!("执行曾超过 {dur}无新进展{count_suffix}"))
    }
}

fn format_notice_display(notice: &TurnNotice, turn_status: TurnStatus) -> (NoticeLevel, String) {
    if notice.is_stall_notice() {
        let dur = extract_stall_duration_label(&notice.message);
        return if !notice.resolved && !turn_status.is_ended() {
            (
                NoticeLevel::Warning,
                format!(
                    "当前运行已超过 {dur}无新进展，可能正在等待响应或系统权限弹窗；如持续无变化可点击停止后重试。"
                ),
            )
        } else if notice.resolved || turn_status == TurnStatus::Completed {
            (
                NoticeLevel::Info,
                format!("执行期间曾等待响应超过 {dur}，随后已恢复"),
            )
        } else {
            (NoticeLevel::Info, format!("执行曾超过 {dur}无新进展"))
        };
    }

    match notice.notice_key.as_deref() {
        Some("host.restarted") => (
            notice.level,
            "服务在运行期间重启，该轮已自动中断。".to_owned(),
        ),
        Some("agent.session_handoff") => (
            notice.level,
            "原会话上下文不可用，已自动切换新会话并携带历史记录继续执行。".to_owned(),
        ),
        _ => (notice.level, notice.message.clone()),
    }
}

fn render_notice_banner(key: String, level: NoticeLevel, message: &str, t: &PigcodeTheme) -> El {
    let (glyph, icon_color, text_color, bg, border): (&'static Icon, Color, Color, Color, Color) =
        match level {
            NoticeLevel::Info => (
                &icons::INFO_CIRCLE,
                t.cv_subtle,
                t.cv_subtle,
                t.cv_inline_code,
                t.cv_hairline,
            ),
            NoticeLevel::Warning => (
                &icons::ALERT_CIRCLE,
                t.warning,
                t.text_primary,
                t.warning.alpha(0.08),
                t.warning.alpha(0.24),
            ),
            NoticeLevel::Error => (
                &icons::ALERT_CIRCLE,
                t.danger,
                t.danger,
                t.danger.alpha(0.08),
                t.danger.alpha(0.22),
            ),
        };

    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_start()
        .radius(8.0)
        .fill(bg)
        .border(1.0, border)
        .child(el().pt(2.5).child(icon(glyph, 14.0).color(icon_color)))
        .child(
            text(message.to_owned())
                .font(t.ty_cv_sm)
                .color(text_color)
                .wrap()
                .selectable(true)
                .selection_color(t.selection_bg)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

fn render_error_banner(key: String, message: &str, t: &PigcodeTheme) -> El {
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_start()
        .radius(8.0)
        .fill(t.cv_removed.alpha(0.10))
        .child(
            el().pt(4.0)
                .child(icon(&icons::ALERT_CIRCLE, 15.0).color(t.danger)),
        )
        .child(
            text(format!("运行失败：{message}"))
                .font(t.ty_cv_ui)
                .color(t.danger)
                .wrap()
                .selectable(true)
                .selection_color(t.selection_bg)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

fn render_interrupted_banner(key: String, reason: Option<&str>, t: &PigcodeTheme) -> El {
    let label = match reason.filter(|r| !r.trim().is_empty()) {
        Some(r) => format!("运行已中断（{}）", r.trim()),
        None => "运行已中断".into(),
    };
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.cv_inline_code)
        .child(icon(&icons::STOP_CIRCLE, 14.0).color(t.cv_subtle))
        .child(
            text(label)
                .font(t.ty_cv_sm)
                .color(t.cv_subtle)
                .wrap()
                .selectable(true)
                .selection_color(t.selection_bg)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

fn open_diff_tab(s: &mut DesktopState) {
    s.open_diff_for_turn_or_session(None);
}

fn open_checkpoints_tab(s: &mut DesktopState) {
    s.workbench.open_or_replace_new_tab(WorkbenchTab {
        id: "tab:checkpoints".into(),
        kind: WorkbenchTabKind::Checkpoints,
        title: "检查点".into(),
        badge: None,
        closable: true,
        preview: false,
    });
}

// ---------------------------------------------------------------------------
// Streaming Shimmer, Thought Heading Extraction, and Exit-Code Parsing
// ---------------------------------------------------------------------------

/// GPU-driven soft-clip text shimmer matching `anomalyco/opencode-rune` `working.rs`:
/// a soft-edged band slides across a lit copy of `words` via `LoopSpec::slide` (zero Rust
/// rebuilds per frame), falling back to calm static text when `t.reduce_motion` is enabled.
fn render_shimmer_text(
    key: impl Into<String>,
    words: &str,
    font: TextStyle,
    base_color: Color,
    lit_color: Color,
    t: &PigcodeTheme,
) -> El {
    // Status verbs (`正在思考`, `正在执行`, `工作中`) must never shrink or ellipsize when
    // paired with a wide trailing marquee or file path.
    let base = text(words.to_owned())
        .key("base")
        .font(font)
        .color(base_color);
    if t.reduce_motion || words.trim().is_empty() {
        return row().key(key).child(base);
    }

    let approx_w = approx_label_width(words, font.size).clamp(48.0, 480.0);
    let band_w = (approx_w * 0.36).clamp(32.0, 96.0);
    let soft = band_w * 0.45;
    let x0 = -band_w;
    let x1 = approx_w + band_w * 0.65;
    let period = 1.85;
    let spec_window =
        LoopSpec::slide(period, [x0 / band_w, 0.0], [x1 / band_w, 0.0]).easing(Easing::LINEAR);
    let spec_copy =
        LoopSpec::slide(period, [-x0 / band_w, 0.0], [-x1 / band_w, 0.0]).easing(Easing::LINEAR);

    let lit_copy = el()
        .key("lit")
        .absolute(0.0, 0.0)
        .w(band_w)
        .h_full()
        .looping(spec_copy)
        .child(
            text(words.to_owned())
                .font(font)
                .color(lit_color)
                .absolute(0.0, 0.0),
        );
    let sheen = el()
        .key("sheen")
        .absolute(0.0, 0.0)
        .w(band_w)
        .h_full()
        .clip_fade(soft, 0.0, soft, 0.0)
        .looping(spec_window)
        .child(lit_copy);

    row().key(key).clip_rounded(0.0).child(base).child(sheen)
}

fn approx_label_width(words: &str, font_size: f32) -> f32 {
    words
        .chars()
        .map(|c| {
            if !c.is_ascii() {
                font_size * 1.0
            } else {
                match c {
                    'i' | 'l' | 'I' | 'j' | 'f' | 't' | 'r' | ' ' | '.' | ',' | ':' | ';' | '!'
                    | '\'' | '`' | '|' => font_size * 0.34,
                    'm' | 'w' | 'M' | 'W' | '@' | '%' => font_size * 0.82,
                    'A'..='Z' => font_size * 0.66,
                    _ => font_size * 0.55,
                }
            }
        })
        .sum()
}

/// Extracts the latest completed Markdown heading (`**Heading**`, `# Heading`, or concise first
/// sentence) from a reasoning stream, matching `opencode-rune` `working/heading.rs`.
fn extract_reasoning_heading(thought: &str) -> Option<String> {
    let mut latest_heading: Option<String> = None;
    for raw in thought.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let clean = rest.trim_start_matches('#').trim();
            if !clean.is_empty() {
                latest_heading = Some(clean.to_owned());
            }
            continue;
        }
        if let Some(inner) = line.strip_prefix("**").and_then(|s| s.strip_suffix("**")) {
            let clean = inner.trim();
            if !clean.is_empty() && !clean.contains("**") {
                latest_heading = Some(clean.to_owned());
            }
        }
    }
    if latest_heading.is_some() {
        return latest_heading;
    }
    thought
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Parses a numeric exit code from common shell output formats (e.g. `exit code 1`,
/// `exit status: 127`, `exited with code 2`, `退出码 1`) for the unified Shell card footer.
fn extract_exit_code(output: &str) -> Option<i32> {
    const PATTERNS: &[&str] = &[
        "退出码:",
        "退出码：",
        "退出码 ",
        "exit code:",
        "exit code ",
        "exit status:",
        "exit status ",
        "exited with code ",
        "exited with status ",
    ];
    for line in output.lines().rev() {
        let lower = line.to_ascii_lowercase();
        for pat in PATTERNS {
            if let Some(idx) = lower.rfind(pat) {
                let tail = lower[idx + pat.len()..].trim_start();
                let digits: String = tail
                    .chars()
                    .enumerate()
                    .take_while(|&(i, c)| c.is_ascii_digit() || (i == 0 && c == '-'))
                    .map(|(_, c)| c)
                    .collect();
                if let Ok(code) = digits.parse::<i32>() {
                    return Some(code);
                }
            }
        }
    }
    None
}

/// Rewrites inline `$<skill-name>` tokens in `body` that match any entry in `skill_refs` into
/// Rune inline `(Range<usize>, PillStyle)` spans (stripping the `$` prefix for single-line inline
/// rendering like `使用 🪄 computer-use 给我测试一下`), returning:
/// `(display_body, inline_pills, remaining_legacy_skills)`.
#[allow(clippy::type_complexity)]
pub(crate) fn build_inline_user_message_pills(
    body: &str,
    skill_refs: &[SkillRef],
    skill_style: rune::PillStyle,
) -> (
    String,
    Vec<(std::ops::Range<usize>, rune::PillStyle)>,
    Vec<SkillRef>,
) {
    let (matches, matched_flags) =
        crate::composer::find_inline_skill_token_matches(body, skill_refs);
    if matches.is_empty() {
        return (body.to_owned(), Vec::new(), skill_refs.to_vec());
    }

    let mut display_body = String::with_capacity(body.len());
    let mut inline_pills = Vec::with_capacity(matches.len());
    let mut cursor = 0usize;
    for m in matches {
        if m.full_range.start > cursor {
            display_body.push_str(&body[cursor..m.full_range.start]);
        }
        let start = display_body.len();
        display_body.push_str(&body[m.name_range.clone()]);
        let end = display_body.len();
        inline_pills.push((start..end, skill_style));
        cursor = m.full_range.end;
    }
    if cursor < body.len() {
        display_body.push_str(&body[cursor..]);
    }

    let remaining_legacy_skills = skill_refs
        .iter()
        .enumerate()
        .filter(|&(idx, _)| !matched_flags[idx])
        .map(|(_, skill)| skill.clone())
        .collect();

    (display_body, inline_pills, remaining_legacy_skills)
}

#[cfg(test)]
mod tests {
    use pigcode_protocol::SkillRef;
    use rune::{Color, PillStyle};

    use super::build_inline_user_message_pills;
    use crate::ui::icons;

    fn test_skill_style() -> PillStyle {
        PillStyle::new()
            .bg(Color::TRANSPARENT)
            .fg(Color::WHITE)
            .icon(&icons::WAND_SPARKLES)
            .pad_x(2.0)
            .margin_x(2.0)
    }

    #[test]
    fn inline_user_message_pills_strips_dollar_and_computes_exact_utf8_range() {
        let refs = vec![SkillRef {
            id: "managed-global:computer-use".into(),
            name: "computer-use".into(),
        }];
        let (display, pills, remaining) = build_inline_user_message_pills(
            "使用 $computer-use 给我测试一下",
            &refs,
            test_skill_style(),
        );
        assert_eq!(display, "使用 computer-use 给我测试一下");
        assert_eq!(pills.len(), 1);
        assert_eq!(&display[pills[0].0.clone()], "computer-use");
        assert!(remaining.is_empty());
    }

    #[test]
    fn inline_user_message_pills_supports_cjk_adjacent_without_spaces_and_multiple_occurrences() {
        let refs = vec![SkillRef {
            id: "managed-global:computer-use".into(),
            name: "computer-use".into(),
        }];
        let (display, pills, remaining) = build_inline_user_message_pills(
            "使用$computer-use给我测试一下，再调用$computer-use截屏",
            &refs,
            test_skill_style(),
        );
        assert_eq!(
            display,
            "使用computer-use给我测试一下，再调用computer-use截屏"
        );
        assert_eq!(pills.len(), 2);
        assert_eq!(&display[pills[0].0.clone()], "computer-use");
        assert_eq!(&display[pills[1].0.clone()], "computer-use");
        assert!(remaining.is_empty());
    }

    #[test]
    fn inline_user_message_pills_rejects_partial_identifiers_and_keeps_legacy_fallback() {
        let refs = vec![
            SkillRef {
                id: "managed-global:computer-use".into(),
                name: "computer-use".into(),
            },
            SkillRef {
                id: "managed-global:browser-use".into(),
                name: "browser-use".into(),
            },
        ];
        // Partial suffix (`$computer-use-extra`), glued prefix (`foo$computer-use`), double dollar (`$$computer-use`)
        // must NOT match; unmatched skills remain in `remaining_legacy_skills`.
        let (display, pills, remaining) = build_inline_user_message_pills(
            "跳过 $computer-use-extra 和 foo$computer-use 以及 $$computer-use",
            &refs,
            test_skill_style(),
        );
        assert_eq!(
            display,
            "跳过 $computer-use-extra 和 foo$computer-use 以及 $$computer-use"
        );
        assert!(pills.is_empty());
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].name, "computer-use");
        assert_eq!(remaining[1].name, "browser-use");

        // Legacy historical message whose body does not contain `$browser-use` keeps it in fallback.
        let (display2, pills2, remaining2) = build_inline_user_message_pills(
            "帮我打开计算器并用 $computer-use 点击 7",
            &refs,
            test_skill_style(),
        );
        assert_eq!(display2, "帮我打开计算器并用 computer-use 点击 7");
        assert_eq!(pills2.len(), 1);
        assert_eq!(&display2[pills2[0].0.clone()], "computer-use");
        assert_eq!(remaining2.len(), 1);
        assert_eq!(remaining2[0].name, "browser-use");
    }

    #[test]
    fn inline_user_message_pills_matches_legacy_pigcode_prefix_case_insensitively() {
        let refs = vec![SkillRef {
            id: "managed-global:pigcode-computer-use".into(),
            name: "pigcode-computer-use".into(),
        }];
        let (display, pills, remaining) = build_inline_user_message_pills(
            "请用 $Computer-Use 打开计算器",
            &refs,
            test_skill_style(),
        );
        assert_eq!(display, "请用 Computer-Use 打开计算器");
        assert_eq!(pills.len(), 1);
        assert_eq!(&display[pills[0].0.clone()], "Computer-Use");
        assert!(remaining.is_empty());
    }

    #[test]
    fn inline_user_message_pills_prefers_longest_overlapping_skill_name_and_adjacent_pair() {
        let refs = vec![
            SkillRef {
                id: "managed-global:web".into(),
                name: "web".into(),
            },
            SkillRef {
                id: "managed-global:web-gui-tester".into(),
                name: "web-gui-tester".into(),
            },
        ];
        let (display, pills, remaining) = build_inline_user_message_pills(
            "先用 $web-gui-tester 再用 $web 检查页面",
            &refs,
            test_skill_style(),
        );
        assert_eq!(display, "先用 web-gui-tester 再用 web 检查页面");
        assert_eq!(pills.len(), 2);
        assert_eq!(&display[pills[0].0.clone()], "web-gui-tester");
        assert_eq!(&display[pills[1].0.clone()], "web");
        assert!(remaining.is_empty());

        // Adjacent serialized pair `$computer-use $browser-use` renders two clean inline pills.
        let pair_refs = vec![
            SkillRef {
                id: "managed-global:computer-use".into(),
                name: "computer-use".into(),
            },
            SkillRef {
                id: "managed-global:browser-use".into(),
                name: "browser-use".into(),
            },
        ];
        let (pair_display, pair_pills, pair_rem) = build_inline_user_message_pills(
            "$computer-use $browser-use",
            &pair_refs,
            test_skill_style(),
        );
        assert_eq!(pair_display, "computer-use browser-use");
        assert_eq!(pair_pills.len(), 2);
        assert_eq!(&pair_display[pair_pills[0].0.clone()], "computer-use");
        assert_eq!(&pair_display[pair_pills[1].0.clone()], "browser-use");
        assert!(pair_rem.is_empty());
    }

    fn make_tool(
        id: &str,
        name: &str,
        command: Option<&str>,
        summary: Option<&str>,
        output: Option<&str>,
    ) -> pigcode_client::TurnToolCall {
        pigcode_client::TurnToolCall {
            id: id.into(),
            name: name.into(),
            summary: summary.map(str::to_owned),
            command: command.map(str::to_owned),
            file_path: None,
            output: output.map(str::to_owned),
            status: pigcode_client::ToolStatus::Completed,
            pending_approval: false,
        }
    }

    #[test]
    fn multiline_shell_tool_row_collapses_header_to_single_line_and_keeps_full_command_when_expanded()
     {
        use crate::state::DesktopState;
        use crate::ui::theme::{
            BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES, BUNDLED_FONTS, PigcodeTheme,
        };

        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);

        const HEREDOC: &str = "python3 - <<'EOF'\nfrom playwright.sync_api import sync_playwright\nimport pathlib\nurl = pathlib.Path('index.html').resolve().as_uri()\nwith sync_playwright() as p:\n    b = p.chromium.launch(executable_path='/Applications/Chromium.app/Contents/MacOS/Chromium')\nEOF";
        fn view(s: &DesktopState, _: &mut rune::Cx<DesktopState>) -> rune::El {
            let t = PigcodeTheme::build_with_appearance(false, s.accent, &s.appearance);
            let tool = make_tool(
                "cmd-heredoc",
                "Bash",
                Some(HEREDOC),
                Some("Run playwright screenshot check"),
                Some("logs: []\n"),
            );
            rune::col()
                .w_full()
                .child(super::render_shell_tool_row("th_test", &tool, false, s, &t))
        }

        let mut rt = rune::Runtime::new(
            DesktopState::default(),
            view,
            (560.0, 480.0),
            rune::Env::new(false, 2.0),
        );
        rt.frame(0.0);

        let elems = rt.elements();
        let header = elems
            .iter()
            .find(|e| e.key.as_deref() == Some("live-tool-row-cmd-heredoc"))
            .expect("shell header row must render");
        assert!(
            header.rect[3] <= 28.0,
            "collapsed shell header must stay single-line height, got {}",
            header.rect[3]
        );
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("$ python3 - <<'EOF' …")),
            "collapsed shell header must show first line with ellipsis indicator"
        );
        assert!(
            !elems.iter().any(|e| {
                e.text
                    .as_deref()
                    .is_some_and(|txt| txt.contains("sync_playwright"))
            }),
            "collapsed shell header must not leak subsequent lines of the heredoc"
        );

        // Clicking the header expands the unified Shell card with the full multiline command intact.
        let (hx, hy) = rt
            .find("live-tool-row-cmd-heredoc")
            .expect("shell header clickable");
        rt.pointer_move(hx, hy);
        rt.pointer_down(hx, hy);
        rt.pointer_up(hx, hy);
        rt.frame(1.0 / 60.0);

        let expanded_elems = rt.elements();
        let expanded_header = expanded_elems
            .iter()
            .find(|e| e.key.as_deref() == Some("live-tool-row-cmd-heredoc"))
            .expect("shell header must remain rendered when expanded");
        assert!(
            expanded_header.rect[3] <= 28.0,
            "expanded shell header must remain single-line height, got {}",
            expanded_header.rect[3]
        );
        assert!(
            expanded_elems
                .iter()
                .any(|e| e.key.as_deref() == Some("tool-inset-cmd-heredoc")),
            "clicking shell header must open expanded Shell card"
        );
        assert!(
            expanded_elems
                .iter()
                .any(|e| e.text.as_deref() == Some(HEREDOC)),
            "expanded Shell card must preserve the full multiline command verbatim"
        );
    }

    #[test]
    fn shell_tool_row_handles_single_line_trailing_blanks_crlf_and_long_first_line() {
        use crate::state::DesktopState;
        use crate::ui::theme::{
            BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES, BUNDLED_FONTS, PigcodeTheme,
        };

        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);

        fn view(s: &DesktopState, _: &mut rune::Cx<DesktopState>) -> rune::El {
            let t = PigcodeTheme::build_with_appearance(false, s.accent, &s.appearance);
            let single_trailing = make_tool(
                "cmd-single",
                "Bash",
                Some("\n  cargo test  \n\n"),
                None,
                None,
            );
            let crlf_multi = make_tool(
                "cmd-crlf",
                "Bash",
                Some("echo hi\r\n\r\necho bye"),
                None,
                None,
            );
            let unicode_sep = make_tool("cmd-ls", "Bash", Some("echo a\u{2028}echo b"), None, None);
            let already_elided =
                make_tool("cmd-elided", "Bash", Some("echo a …\necho b"), None, None);
            let long_first = format!(
                "python3 -c 'print(\"{}\")'\necho second_line",
                "x".repeat(160)
            );
            let long_tool = make_tool("cmd-long", "Bash", Some(&long_first), None, None);
            rune::col()
                .w_full()
                .child(super::render_shell_tool_row(
                    "th_test",
                    &single_trailing,
                    false,
                    s,
                    &t,
                ))
                .child(super::render_shell_tool_row(
                    "th_test",
                    &crlf_multi,
                    false,
                    s,
                    &t,
                ))
                .child(super::render_shell_tool_row(
                    "th_test",
                    &unicode_sep,
                    false,
                    s,
                    &t,
                ))
                .child(super::render_shell_tool_row(
                    "th_test",
                    &already_elided,
                    false,
                    s,
                    &t,
                ))
                .child(super::render_shell_tool_row(
                    "th_test", &long_tool, false, s, &t,
                ))
        }

        let mut rt = rune::Runtime::new(
            DesktopState::default(),
            view,
            (420.0, 480.0),
            rune::Env::new(false, 2.0),
        );
        rt.frame(0.0);

        let elems = rt.elements();
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("$ cargo test"))
        );
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("$ echo hi …"))
        );
        assert!(
            elems
                .iter()
                .any(|e| e.text.as_deref() == Some("$ echo a …"))
        );
        assert!(
            !elems
                .iter()
                .any(|e| e.text.as_deref().is_some_and(|txt| txt.contains("… …"))),
            "must not double-append ellipsis when first line already ends with ellipsis"
        );
        for key in [
            "live-tool-row-cmd-single",
            "live-tool-row-cmd-crlf",
            "live-tool-row-cmd-ls",
            "live-tool-row-cmd-elided",
            "live-tool-row-cmd-long",
        ] {
            let row = elems
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing row `{key}`"));
            assert!(
                row.rect[3] <= 28.0,
                "row `{key}` must stay single-line, got height {}",
                row.rect[3]
            );
        }
        let long_text = elems
            .iter()
            .find(|e| {
                e.text
                    .as_deref()
                    .is_some_and(|txt| txt.starts_with("$ python3 -c 'print(\""))
            })
            .expect("long first line text must render");
        assert!(
            long_text.text_cut,
            "overlong first line must be ellipsized by Rune truncate"
        );
    }

    #[test]
    fn live_tail_snapshot_and_sibling_tool_rows_normalize_multiline_summaries() {
        use crate::state::DesktopState;
        use crate::ui::theme::{
            BUNDLED_FACE_WEIGHTS, BUNDLED_FONT_FAMILIES, BUNDLED_FONTS, PigcodeTheme,
        };
        use pigcode_client::TurnWorkItem;

        rune::text::set_face_weights(BUNDLED_FACE_WEIGHTS);
        let _fonts = rune::text::with_fonts(BUNDLED_FONTS, BUNDLED_FONT_FAMILIES);

        let shell_with_multiline_summary = make_tool(
            "t-sum",
            "Bash",
            Some("python3 - <<'EOF'\nprint(1)\nEOF"),
            Some("python3 - <<'EOF'\nprint(1)\nEOF"),
            None,
        );
        let snap1 = super::build_live_tail_snapshot(&[TurnWorkItem::Tool {
            key: "tool-t-sum".into(),
            tool: shell_with_multiline_summary,
        }]);
        assert_eq!(snap1.detail, "python3 - <<'EOF' …");

        let shell_without_summary =
            make_tool("t-cmd", "Bash", Some("echo line1\necho line2"), None, None);
        let snap2 = super::build_live_tail_snapshot(&[TurnWorkItem::Tool {
            key: "tool-t-cmd".into(),
            tool: shell_without_summary,
        }]);
        assert_eq!(snap2.detail, "echo line1 …");

        let auto_tool = make_tool("t-auto", "browser_run", None, Some("open\nclick"), None);
        assert_eq!(
            super::clean_automation_summary(&auto_tool, "browser_run").as_deref(),
            Some("open …")
        );

        fn view(s: &DesktopState, _: &mut rune::Cx<DesktopState>) -> rune::El {
            let t = PigcodeTheme::build_with_appearance(false, s.accent, &s.appearance);
            let search_tool = make_tool("t-grep", "Grep", None, Some("foo\nbar"), None);
            let other_tool = make_tool("t-mcp", "mcp__demo__run", None, Some("step1\nstep2"), None);
            rune::col()
                .w_full()
                .child(super::render_search_tool_row(
                    "th_test",
                    &search_tool,
                    false,
                    s,
                    &t,
                ))
                .child(super::render_other_tool_row(
                    "th_test",
                    &other_tool,
                    false,
                    &icons::PLUG,
                    s,
                    &t,
                ))
        }

        let mut rt = rune::Runtime::new(
            DesktopState::default(),
            view,
            (560.0, 240.0),
            rune::Env::new(false, 2.0),
        );
        rt.frame(0.0);

        let elems = rt.elements();
        for (key, expected) in [
            ("live-tool-row-t-grep", "foo …"),
            ("live-tool-row-t-mcp", "step1 …"),
        ] {
            let row = elems
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing row `{key}`"));
            assert!(
                row.rect[3] <= 28.0,
                "row `{key}` must stay single-line, got {}",
                row.rect[3]
            );
            assert!(
                elems.iter().any(|e| e.text.as_deref() == Some(expected)),
                "row `{key}` must display normalized single-line summary `{expected}`"
            );
        }
    }
}
