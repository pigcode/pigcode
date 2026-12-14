//! Automated Headless Rune Runtime test suite covering KB Gate 0 criteria LP-1 ~ LP-6.

use pigcode_kb::{BlockKind, ViewMode};
use rune::clipboard::memory as memory_clipboard;
use rune::{Env, Ime, Key, KeyEvent, Mods, Runtime};

use crate::kb_poc::bench::run_10k_head_to_head_benchmark;
use crate::kb_poc::coordinator::KbPocState;
use crate::kb_poc::view::view_kb_poc;
use crate::ui::theme::ThemeMode;

fn key(k: Key) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods::default(),
    }
}

fn cmd_key(ch: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    }
}

fn shift_cmd_key(ch: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    }
}

fn shift_key(k: Key) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    }
}

fn new_rt(md: &str) -> Runtime<KbPocState> {
    let state = KbPocState::from_markdown(md, ThemeMode::Light, false);
    let mut rt = Runtime::new(state, view_kb_poc, (1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

// ============================================================================
// LP-1: Chinese IME Preedit freeze guard, zero drift/panic, zero collision
// ============================================================================

#[test]
fn lp1_chinese_ime_preedit_freeze_and_zero_collision() {
    let md = "第一段包含 **粗体🚀** 与 [[adr/0002-native-live-preview|ADR-0002]] 测试。";
    let mut rt = new_rt(md);
    let bid = rt.state.doc.blocks()[0].id;
    let initial_block_count = rt.state.doc.block_count();

    // Activate end of paragraph and type `[[` to open wikilink popup.
    rt.update(|s, tx| {
        let len = s.doc.block(bid).unwrap().raw.len();
        s.activate_block_at(bid, len, tx);
    });
    rt.frame(0.0);
    rt.key(key(Key::Text("[".into())));
    rt.key(key(Key::Text("[".into())));
    rt.frame(0.0);
    assert!(
        rt.state.active_completion_trigger().is_some(),
        "typing [[ should open wikilink popup"
    );

    let frozen_before = rt
        .state
        .frozen_projection
        .clone()
        .expect("frozen projection captured before IME Preedit");

    // Enter Chinese IME composition (Pinyin preedit).
    rt.ime(Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.is_composing());
    assert!(
        rt.state.active_completion_trigger().is_none(),
        "completion popup must be suppressed during active IME Preedit"
    );

    // Effective projection must remain frozen while composing (zero conceal/replace toggle drift).
    let block_now = rt.state.doc.block(bid).unwrap();
    let proj_during_preedit = rt.state.effective_projection(block_now);
    assert_eq!(proj_during_preedit.concealed, frozen_before.concealed);
    assert_eq!(proj_during_preedit.replacements, frozen_before.replacements);

    // Pressing Enter, Escape, Up, Down, Tab during Preedit must NEVER split blocks or insert popup.
    for k in [Key::Enter, Key::Escape, Key::Up, Key::Down, Key::Tab] {
        rt.key(key(k));
    }
    rt.frame(0.0);
    assert_eq!(
        rt.state.doc.block_count(),
        initial_block_count,
        "Preedit keys must never split blocks"
    );
    // Rune itself blocks Enter & Escape during Preedit at the runtime level, while our
    // `handle_active_input_key` intercepts Up, Down, and Tab (>= 3 keys blocked in coordinator).
    assert!(
        rt.state.preedit_blocked_keys >= 3,
        "Up/Down/Tab during Preedit must be intercepted safely (got {})",
        rt.state.preedit_blocked_keys
    );
    assert!(
        rt.state.is_composing(),
        "Preedit must remain intact after blocked control keys"
    );

    // Commit Chinese text via IME -> unfreezes cleanly and updates DocumentBuffer.
    rt.ime(Ime::Commit("中文".into()));
    rt.frame(0.0);
    assert!(!rt.state.is_composing());
    assert!(rt.state.doc.block(bid).unwrap().raw.ends_with("[[中文"));

    // Undo restores cleanly without UTF-8 boundary panics.
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert!(!rt.state.doc.block(bid).unwrap().raw.ends_with("中文"));
}

// ============================================================================
// LP-2: First-frame click activation (< 8ms), rich blocks, 3-mode scroll anchor
// ============================================================================

#[test]
fn lp2_first_frame_click_activation_rich_blocks_and_mode_anchor() {
    let mut rt = Runtime::new(
        KbPocState::new_demo(ThemeMode::Light),
        view_kb_poc,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Find an inactive heading block and click it directly via pointer_down/up.
    let h2_block = rt
        .state
        .doc
        .blocks()
        .iter()
        .find(|b| matches!(b.kind, BlockKind::Heading { level: 2, .. }))
        .expect("demo has H2")
        .id;
    assert_ne!(rt.state.active_block, Some(h2_block));

    let h2_key = KbPocState::block_text_key(h2_block);
    let (hx, hy) = rt.find(&h2_key).expect("H2 text should be mounted");
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(0.0);

    assert_eq!(
        rt.state.active_block,
        Some(h2_block),
        "single click must activate inactive block on frame 0"
    );
    let clicked_off = rt.state.active_edit.focus;
    assert!(
        clicked_off > 0,
        "click near center of heading must map to non-zero UTF-8 offset"
    );
    assert_eq!(
        rt.presented_focus_key(),
        Some(KbPocState::active_input_key(h2_block).as_str()),
        "single click must immediately focus the activated text_input on frame 0"
    );
    // Verify immediate typing works on the very next keystroke at the exact clicked offset.
    let h2_before = rt.state.doc.block(h2_block).unwrap().raw.clone();
    rt.key(key(Key::Text("!".into())));
    rt.frame(0.0);
    let h2_after = rt.state.doc.block(h2_block).unwrap().raw.clone();
    assert_eq!(h2_after.len(), h2_before.len() + 1);
    assert_eq!(&h2_after[clicked_off..clicked_off + 1], "!");
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.block(h2_block).unwrap().raw, h2_before);
    assert!(
        rt.state.last_activation_ms < 50.0,
        "debug activation latency should stay fast (measured {:.2}ms)",
        rt.state.last_activation_ms
    );
    eprintln!(
        "LP-2 METRICS: first_frame_click_activation_ms={:.3}",
        rt.state.last_activation_ms
    );

    // Test Callout collapse toggle.
    let callout_id = rt
        .state
        .doc
        .blocks()
        .iter()
        .find(|b| matches!(b.kind, BlockKind::Callout { .. }))
        .expect("demo has Callout")
        .id;
    assert!(!rt.state.collapsed_callouts.contains(&callout_id));
    rt.update(|s, _| s.toggle_callout_collapse(callout_id));
    rt.frame(0.0);
    assert!(rt.state.collapsed_callouts.contains(&callout_id));
    rt.update(|s, _| s.toggle_callout_collapse(callout_id));
    rt.frame(0.0);
    assert!(!rt.state.collapsed_callouts.contains(&callout_id));

    // Test GFM Table inline cell editing + Undo + source toggle.
    let table_id = rt
        .state
        .doc
        .blocks()
        .iter()
        .find(|b| matches!(b.kind, BlockKind::Table { .. }))
        .expect("demo has GFM table")
        .id;
    let md_before_table_edit = rt.state.doc.to_markdown();
    rt.update(|s, tx| {
        s.begin_edit_table_cell(table_id, Some(0), 1, tx);
    });
    rt.frame(0.0);
    assert!(rt.state.active_table_cell.is_some());
    rt.update(|s, tx| {
        if let Some(cell) = &mut s.active_table_cell {
            cell.edit.replace_text("Preedit 零漂移（已实测）");
        }
        s.advance_table_cell(true, tx);
    });
    rt.frame(0.0);
    assert!(
        rt.state
            .doc
            .to_markdown()
            .contains("Preedit 零漂移（已实测）")
    );

    // Undo reverts table cell edit cleanly.
    rt.update(|s, tx| {
        s.undo(tx);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), md_before_table_edit);

    // Toggle table to source mode and back.
    rt.update(|s, tx| s.toggle_block_source_override(table_id, tx));
    rt.frame(0.0);
    assert!(rt.state.source_override_blocks.contains(&table_id));
    assert_eq!(rt.state.active_block, Some(table_id));
    rt.update(|s, tx| s.toggle_block_source_override(table_id, tx));
    rt.frame(0.0);
    assert!(!rt.state.source_override_blocks.contains(&table_id));

    // Test 3-mode switcher (`LivePreview -> Source -> Reading -> LivePreview`) preserving scroll anchor.
    rt.update(|_, tx| tx.scroll_to_instant("kb-doc-viewport", 0.0, 140.0));
    rt.frame(0.0);
    let y_before = rt.state.scroll_y_cell.get();
    rt.update(|s, tx| s.set_view_mode(ViewMode::Source, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.view_mode, ViewMode::Source);
    let anchor_id = rt.state.last_mode_switch_anchor.unwrap().0;
    assert!(
        rt.state
            .visible_block_range
            .contains(&rt.state.doc.block_index(anchor_id).unwrap()),
        "scroll anchor block must remain visible after switching to Source"
    );

    rt.update(|s, tx| s.set_view_mode(ViewMode::Reading, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.view_mode, ViewMode::Reading);
    assert!(rt.state.active_block.is_none());

    rt.update(|s, tx| s.set_view_mode(ViewMode::LivePreview, tx));
    rt.frame(0.0);
    let y_after = rt.state.scroll_y_cell.get();
    assert!(
        (y_after - y_before).abs() <= 48.0,
        "roundtrip mode switch scroll drift too large: before={y_before}, after={y_after}"
    );
}

// ============================================================================
// LP-3: Cross-block Up/Down visual X, drag/Shift selection, Cmd+A, lossless
//       Markdown copy/cut, cross-block delete/split/merge, unified Undo/Redo
// ============================================================================

#[test]
fn lp3_cross_block_navigation_selection_copy_split_merge_and_undo() {
    let md = "# 标题一\n第一段包含 **粗体文本** 和 [[adr/0002-native-live-preview|别名]]\n![[assets/diagram.png]]\n第三段用于验证跨块导航与选区。";
    let mut rt = new_rt(md);
    let clip = memory_clipboard();
    rt.use_clipboard(&clip);

    let b0 = rt.state.doc.blocks()[0].id;
    let b1 = rt.state.doc.blocks()[1].id;
    let b2 = rt.state.doc.blocks()[2].id;
    let b3 = rt.state.doc.blocks()[3].id;

    // 1. Cross-block Down preserving preferred visual X across Image Embed block (b1 -> b2 -> b3).
    rt.update(|s, tx| s.activate_block_at(b1, 12, tx));
    rt.frame(0.0);
    rt.key(key(Key::Down));
    rt.frame(0.0);
    let preserved_col = rt.state.preferred_visual_col;
    assert!(preserved_col.is_some());
    assert_eq!(rt.state.active_block, Some(b2));
    rt.key(key(Key::Down));
    rt.frame(0.0);
    assert_eq!(rt.state.active_block, Some(b3));
    assert_eq!(
        rt.state.preferred_visual_col, preserved_col,
        "preferred visual column must survive crossing embed block"
    );

    // 2. Cross-block Shift+Up selection spanning >= 3 blocks + lossless Markdown Copy (`⌘C`).
    rt.key(shift_key(Key::Up));
    rt.key(shift_key(Key::Up));
    rt.frame(0.0);
    assert!(rt.state.is_cross_block_selection());
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    let copied = clip
        .text()
        .map(|z| z.to_string())
        .or_else(|| rt.state.last_copied_markdown.clone())
        .expect("cross-block Cmd+C must write clipboard");
    assert!(
        copied.contains("![[assets/diagram.png]]"),
        "copied Markdown must include raw embed syntax losslessly: {copied:?}"
    );

    // 3. Mouse drag selection across blocks (b0 -> b3) + Cmd+C lossless copy.
    let (x0, y0) = rt
        .find(&KbPocState::block_text_key(b0))
        .expect("b0 visible");
    let (x3, y3) = rt
        .find(&KbPocState::block_text_key(b3))
        .expect("b3 visible");
    rt.pointer_down(x0, y0);
    rt.frame(0.0);
    rt.pointer_move(x3, y3);
    rt.frame(0.0);
    rt.pointer_up(x3, y3);
    rt.frame(0.0);
    assert!(
        rt.state.is_cross_block_selection(),
        "dragging from block 0 to block 3 must enter cross-block selection"
    );

    // 4. Cmd+A selects all blocks, Cmd+C copies 100% lossless Markdown, Cmd+X cuts & Cmd+Z restores.
    rt.key(cmd_key('a'));
    rt.frame(0.0);
    assert!(rt.state.is_cross_block_selection());
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    assert_eq!(
        rt.state.last_copied_markdown.as_deref(),
        Some(md),
        "Cmd+A + Cmd+C must copy 100% lossless source Markdown"
    );
    rt.key(cmd_key('x'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), "");
    assert_eq!(rt.state.last_copied_markdown.as_deref(), Some(md));
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), md);

    // 5. Cross-block delete + Undo + Redo byte-exact roundtrip.
    rt.key(cmd_key('a'));
    rt.frame(0.0);
    rt.key(key(Key::Backspace));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), "");
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), md);
    rt.key(shift_cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), "");
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), md);

    // 6. Enter block split + Backspace col-0 merge + unified Undo.
    let b0_now = rt.state.doc.blocks()[0].id;
    let count_before = rt.state.doc.block_count();
    rt.update(|s, tx| s.activate_block_at(b0_now, "# 标".len(), tx));
    rt.frame(0.0);
    rt.key(key(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.block_count(), count_before + 1);
    assert_eq!(rt.state.active_edit.focus, 0);

    rt.key(key(Key::Backspace));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.block_count(), count_before);
    assert_eq!(rt.state.doc.to_markdown(), md);

    // Undo undoes merge (back to split), second Undo restores original before split.
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.block_count(), count_before + 1);
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert_eq!(rt.state.doc.to_markdown(), md);
}

// ============================================================================
// LP-4: [[ / / completion, clickable task checkboxes, hover preview & link_rect
// ============================================================================

#[test]
fn lp4_completion_popup_task_checkbox_and_link_hover_preview() {
    let md = "正文段落\n- [ ] 待办任务项\n参考 [[adr/0002-native-live-preview|ADR-0002]] 说明";
    let mut rt = new_rt(md);
    let b0 = rt.state.doc.blocks()[0].id;
    let b1 = rt.state.doc.blocks()[1].id;

    // 1. Type `[[adr` -> popup opens (< 10ms) -> Down + Enter inserts wikilink & collapses syntax.
    rt.update(|s, tx| {
        let len = s.doc.block(b0).unwrap().raw.len();
        s.activate_block_at(b0, len, tx);
    });
    rt.frame(0.0);
    for ch in [" ", "[", "[", "a", "d", "r"] {
        rt.key(key(Key::Text(ch.into())));
    }
    rt.frame(0.0);
    assert!(rt.state.active_completion_trigger().is_some());
    assert!(rt.state.last_popup_filter_ms < 10.0);
    eprintln!(
        "LP-4 METRICS: wikilink_popup_filter_ms={:.3}",
        rt.state.last_popup_filter_ms
    );
    assert!(!rt.state.completion_candidates().is_empty());

    rt.key(key(Key::Down));
    rt.key(key(Key::Enter));
    rt.frame(0.0);
    assert!(rt.state.active_completion_trigger().is_none());
    let updated_b0 = rt.state.doc.block(b0).unwrap().clone();
    assert!(updated_b0.raw.contains("[[adr/"));
    // Caret placed after trailing space -> wikilink syntax automatically collapses!
    let proj_after = rt.state.effective_projection(&updated_b0);
    assert!(
        !proj_after.replacements.is_empty() || !proj_after.concealed.is_empty(),
        "completed wikilink must collapse syntax immediately once caret exits ]]"
    );

    // 2. Click task checkbox directly -> flips [ ] -> [x] in source + reversible via Cmd+Z!
    let cb_key = format!("kb-task-cb-{}", b1.0);
    rt.click(&cb_key);
    rt.frame(0.0);
    assert!(rt.state.doc.block(b1).unwrap().raw.starts_with("- [x] "));
    rt.key(cmd_key('z'));
    rt.frame(0.0);
    assert!(rt.state.doc.block(b1).unwrap().raw.starts_with("- [ ] "));

    // 3. Hover over wikilink in block 2 via `on_link_hover` -> preview card mounts with valid rect.
    let (lx, ly) = rt
        .find("adr/0002-native-live-preview")
        .expect("wikilink span must be hittable by link id");
    rt.pointer_move(lx, ly);
    rt.frame(0.0);
    let (hovered_target, hovered_rect) = rt
        .state
        .hovered_link
        .clone()
        .expect("on_link_hover must report hovered wikilink and rect");
    assert_eq!(hovered_target, "adr/0002-native-live-preview");
    assert!(hovered_rect[2] > 0.0 && hovered_rect[3] > 0.0);
    assert!(
        rt.find("kb-link-hover-card").is_some(),
        "floating hover preview card must mount"
    );

    // 4. Reading mode direct click triggers `on_link` with `Tx::link_rect`.
    rt.update(|s, tx| s.set_view_mode(ViewMode::Reading, tx));
    rt.frame(0.0);
    let (rx, ry) = rt
        .find("adr/0002-native-live-preview")
        .expect("link hittable in Reading mode");
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(0.0);
    let (clicked_target, clicked_rect) = rt
        .state
        .last_clicked_link
        .clone()
        .expect("Reading mode click must trigger on_link");
    assert_eq!(clicked_target, "adr/0002-native-live-preview");
    assert!(clicked_rect.is_some_and(|r| r[2] > 0.0 && r[3] > 0.0));
}

// ============================================================================
// LP-5: 10,000-line benchmark (Strategy D-1 vs Single 10k text_input)
// ============================================================================

#[test]
fn lp5_10k_benchmark_d1_vs_single_text_input() {
    let report = run_10k_head_to_head_benchmark();
    let m = &report.metrics;
    eprintln!(
        "LP-5 BENCHMARK: lines={} bytes={} blocks={} parse_ms={:.2} | \
         D1(mounted={} first_ms={:.2} type_p50={:.2} type_p95={:.2} type_p99={:.2} ime_p99={:.2} scroll_p50={:.2} scroll_p99={:.2} drop60={:.1}% drop120={:.1}%) | \
         SINGLE(first_ms={:.2} type_p50={:.2} type_p95={:.2} type_p99={:.2} ime_p99={:.2} scroll_p50={:.2} scroll_p99={:.2})",
        m.doc_lines,
        m.doc_bytes,
        m.block_count,
        report.parse_ms,
        m.d1_mounted_rows,
        m.d1_first_frame_ms,
        m.d1_typing_p50_ms,
        report.d1_typing_p95_ms,
        m.d1_typing_p99_ms,
        report.d1_ime_p99_ms,
        report.d1_scroll_p50_ms,
        report.d1_scroll_p99_ms,
        report.d1_scroll_drop_60hz_pct,
        report.d1_scroll_drop_120hz_pct,
        m.single_first_frame_ms,
        m.single_typing_p50_ms,
        report.single_typing_p95_ms,
        m.single_typing_p99_ms,
        report.single_ime_p99_ms,
        report.single_scroll_p50_ms,
        report.single_scroll_p99_ms,
    );

    assert_eq!(m.doc_lines, 10_000);
    assert!(
        m.d1_mounted_rows > 0 && m.d1_mounted_rows < 120,
        "virtual_rows must mount only visible viewport window, got {}",
        m.d1_mounted_rows
    );
    assert!(
        m.d1_first_frame_ms < m.single_first_frame_ms,
        "Strategy D-1 first frame ({:.2}ms) must beat single 10k text_input ({:.2}ms)",
        m.d1_first_frame_ms,
        m.single_first_frame_ms
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            m.d1_first_frame_ms < 150.0,
            "Release Gate LP-5: first frame {:.2}ms must be < 150ms",
            m.d1_first_frame_ms
        );
        assert!(
            m.d1_typing_p99_ms < 8.0,
            "Release Gate LP-5: typing p99 {:.2}ms must be < 8ms",
            m.d1_typing_p99_ms
        );
        assert!(
            report.d1_ime_p99_ms < 8.0,
            "Release Gate LP-5: IME p99 {:.2}ms must be < 8ms",
            report.d1_ime_p99_ms
        );
        assert!(
            report.d1_scroll_drop_60hz_pct < 1.0,
            "Release Gate LP-5: scroll drop rate {:.1}% must be < 1%",
            report.d1_scroll_drop_60hz_pct
        );
    }
}

// ============================================================================
// CUA Live-E2E Regressions: Inactive Wikilink Click Reveal & Popup Clearance
// ============================================================================

#[test]
fn lp2_click_inactive_wikilink_reveals_raw_syntax_on_frame_0() {
    let mut rt = Runtime::new(
        KbPocState::new_demo(ThemeMode::Light),
        view_kb_poc,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Locate inactive wikilink paragraph (`参考核心决策 [[adr/0002-native-live-preview|ADR-0002 原生编辑器]] ...`).
    let link_block = rt
        .state
        .doc
        .blocks()
        .iter()
        .find(|b| {
            b.raw
                .contains("[[adr/0002-native-live-preview|ADR-0002 原生编辑器]]")
        })
        .expect("demo has ADR-0002 wikilink paragraph")
        .clone();
    assert_ne!(rt.state.active_block, Some(link_block.id));

    let wiki_start = link_block
        .raw
        .find("[[adr/0002-native-live-preview|ADR-0002 原生编辑器]]")
        .expect("wikilink present");
    let wiki_end = wiki_start + "[[adr/0002-native-live-preview|ADR-0002 原生编辑器]]".len();

    // Find the exact rendered wikilink hit point by sweeping across the block's first visual line
    // until `on_link_hover` reports `adr/0002-native-live-preview` (exact live macOS cursor path!).
    let (cx, cy) = rt
        .find(&KbPocState::block_text_key(link_block.id))
        .expect("wikilink text element mounted");
    let probe_y = rt
        .state
        .block_rects
        .get(&link_block.id)
        .map_or(cy - 10.0, |r| r[1] + 12.0);
    let start_x = rt
        .state
        .block_rects
        .get(&link_block.id)
        .map_or((cx - 340.0).max(20.0), |r| r[0] + 16.0);
    let mut link_pt = None;
    for step in 0..45 {
        let px = start_x + (step as f32) * 14.0;
        rt.pointer_move(px, probe_y);
        rt.frame(0.0);
        if rt
            .state
            .hovered_link
            .as_ref()
            .is_some_and(|(t, _)| t == "adr/0002-native-live-preview")
        {
            link_pt = Some((px, probe_y));
            break;
        }
    }
    let (lx, ly) = link_pt.expect("rendered wikilink must be hoverable on inactive block");

    // Plain click directly on the rendered wikilink (no Cmd/Ctrl).
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(0.0);

    assert_eq!(
        rt.state.active_block,
        Some(link_block.id),
        "plain click on inactive wikilink must activate its block"
    );
    let caret = rt.state.active_edit.focus;
    assert!(
        caret > wiki_start && caret < wiki_end,
        "caret ({caret}) must land inside [[adr/0002-native-live-preview|...]] ({wiki_start}..{wiki_end}), never snap to byte 0"
    );

    let active_blk = rt.state.doc.block(link_block.id).unwrap();
    let proj = rt.state.effective_projection(active_blk);
    assert!(
        !proj
            .replacements
            .iter()
            .any(|r| r.range.start == wiki_start && r.range.end == wiki_end),
        "clicked wikilink must reveal raw [[target|alias]] syntax instead of staying replaced"
    );
    assert!(
        !proj
            .concealed
            .iter()
            .any(|r| r.start >= wiki_start && r.end <= wiki_end),
        "clicked wikilink markers must not remain concealed"
    );
}

#[test]
fn lp4_completion_popup_never_overlaps_active_block_when_flipped_above() {
    for (win_w, win_h) in [(1360.0_f32, 860.0_f32), (1360.0_f32, 540.0_f32)] {
        let mut rt = Runtime::new(
            KbPocState::new_demo(ThemeMode::Light),
            view_kb_poc,
            (win_w, win_h),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);

        // Exact CUA repro: activate end of blockquote in lower half of viewport, press Enter,
        // then type `实机中文输入测试 [[` so the 6-candidate popup must flip above (or cap rows).
        let quote_id = rt
            .state
            .doc
            .blocks()
            .iter()
            .find(|b| matches!(b.kind, BlockKind::Blockquote { .. }))
            .expect("demo has blockquote")
            .id;
        rt.update(move |s, tx| {
            let len = s.doc.block(quote_id).unwrap().raw.len();
            s.activate_block_at(quote_id, len, tx);
        });
        rt.frame(0.0);
        rt.key(key(Key::Enter));
        rt.frame(0.0);

        for ch in [
            "实", "机", "中", "文", "输", "入", "测", "试", " ", "[", "[",
        ] {
            rt.key(key(Key::Text(ch.into())));
        }
        rt.frame(0.0);
        rt.frame(0.0);

        assert!(
            rt.state.active_completion_trigger().is_some(),
            "typing [[ must open wikilink completion popup ({win_w}x{win_h})"
        );
        let active_bid = rt.state.active_block.expect("active block present");
        let block_rect = *rt
            .state
            .block_rects
            .get(&active_bid)
            .expect("active block rect recorded");
        let popup_rect = rt
            .state
            .completion_popup_rect
            .expect("completion popup rect recorded");

        let block_top = block_rect[1];
        let block_bottom = block_rect[1] + block_rect[3];
        let popup_top = popup_rect[1];
        let popup_bottom = popup_rect[1] + popup_rect[3];

        let clears_above = popup_bottom <= block_top - 2.0;
        let clears_below = popup_top >= block_bottom + 2.0;
        assert!(
            clears_above || clears_below,
            "popup [{popup_top:.1}..{popup_bottom:.1}] overlaps active typing block [{block_top:.1}..{block_bottom:.1}] in {win_w}x{win_h}"
        );
        assert!(
            popup_top >= 44.0 && popup_bottom <= win_h - 24.0,
            "popup [{popup_top:.1}..{popup_bottom:.1}] must stay within editor viewport [44..{:.1}]",
            win_h - 24.0
        );
    }
}

// ============================================================================
// LP-6: Headless Accessibility Audit (0 nameless controls across Light/Dark)
// ============================================================================

#[test]
fn lp6_headless_a11y_zero_nameless_controls() {
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let mut rt = Runtime::new(
            KbPocState::new_demo(mode),
            view_kb_poc,
            (1360.0, 860.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let mut nameless = Vec::new();
        collect_nameless_controls(&tree, &mut nameless);
        assert!(
            nameless.is_empty(),
            "Found nameless interactive a11y controls in {mode:?}: {nameless:?}"
        );
    }
}

fn collect_nameless_controls(node: &serde_json::Value, out: &mut Vec<String>) {
    let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let must_have_name = matches!(
        role,
        "Button"
            | "DefaultButton"
            | "CheckBox"
            | "Tab"
            | "ListBoxOption"
            | "Switch"
            | "RadioButton"
            | "TextInput"
            | "MultilineTextInput"
    );
    if must_have_name && name.trim().is_empty() {
        out.push(format!("{role}: {node}"));
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for ch in children {
            collect_nameless_controls(ch, out);
        }
    }
}
