//! Keyboard workflows, visible composition and bounded side-panel work.
mod reference;
mod typing;
use super::*;
use crate::ui::kb::editor::{active_input_key, block_row_key};

type Desk = Runtime<DesktopState>;

fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.08);
    rt.settle_all();
    rt.frame(0.);
}
fn press(rt: &mut Desk, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn open_outline(rt: &mut Desk) {
    rt.update(|s, tx| assert!(s.kb_open_outline_search(tx)));
    settle(rt);
}

fn panels(raw: &str) -> (Desk, String) {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.active_pane = 0;
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::Outline;
    s.kb.sidebar_tags_open = true;
    let kb = s.kb.active_kb_id.clone().unwrap();
    let cache = s.kb.caches.get_mut(&kb).unwrap();
    let sample = cache.note_summaries[0].clone();
    cache.note_summaries = (0..1000)
        .map(|i| {
            let mut note = sample.clone();
            note.rel_path = format!("验收/记录{i:04}.md");
            note.tags = vec![format!("项目/{i:04}"), format!("校对/{}", i % 2)];
            note
        })
        .collect();
    cache.tag_counts = crate::ui::kb::left_pane::count_tags(&cache.note_summaries);
    let id = s.kb.focused_tab().unwrap().id.clone();
    s.kb.tab_by_id_mut(&id).unwrap().editor.reload_markdown(raw);
    let mut rt = Runtime::new(s, view, (1472., 854.), Env::new(false, 1.));
    settle(&mut rt);
    (rt, id)
}

#[test]
fn steady_writing_does_not_mount_move_buttons_for_every_inactive_heading() {
    let raw = (1..=5000)
        .map(|i| format!("## 章节 {i:04}\n核对版本记录和文字。"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut rt, id) = panels(&raw);
    let doc = &rt.state.kb.focused_tab().unwrap().editor.doc;
    let (bid, end) = (doc.blocks()[5001].id, doc.blocks()[5001].raw.len());
    rt.update(|s, tx| {
        s.kb_editor_focus_block_from_doc(0, &id, bid, end, end, tx);
        tx.scroll_key_to(block_row_key(0, &id, bid), 60.);
    });
    settle(&mut rt);
    for _ in 0..8 {
        rt.ime(rune::Ime::Commit("字".into()));
        rt.frame(0.);
    }
    let elements = rt.elements();
    let n = |prefix: &str| {
        elements
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(prefix)))
            .count()
    };
    let buttons = n("kb-outline-up-") + n("kb-outline-down-");
    assert!(n("kb-tag-item-") >= 5 && n("kb-outline-jump-") >= 20);
    assert_eq!(
        n("kb-outline-item-"),
        0,
        "flat headings should be direct actions"
    );
    assert!(
        buttons <= 6,
        "{buttons} move controls on an idle outline, {} layout nodes",
        rt.stats.layout_nodes
    );
    assert_eq!(
        rt.presented_focus_key(),
        Some(active_input_key(0, &id, bid).as_str())
    );
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replacen(
            "2501\n核对版本记录和文字。",
            "2501\n核对版本记录和文字。字字字字字字字字",
            1
        )
    );
}

const MANUAL: &str = "---\ntitle: 试用\n---\n# 白班\n## 设备准备\n### 验收清单\n正文一\n# 夜班\n## 地铁续写\n### 验收清单\n正文二\n## 现场签收\n### 验收清单\n正文三";

#[test]
fn ambiguous_heading_hits_identify_their_parents_and_actual_source_lines() {
    let (mut rt, id) = panels(MANUAL);
    open_outline(&mut rt);
    rt.paste("验收清单");
    settle(&mut rt);
    assert!(rt.find("kb-outline-shortcuts").is_some());
    let ax = rt.accessibility_json().to_string();
    for (title, line) in [
        ("白班 / 设备准备", 6),
        ("夜班 / 地铁续写", 10),
        ("夜班 / 现场签收", 13),
    ] {
        assert!(
            ax.contains(title) && ax.contains(&format!("第 {line} 行")),
            "missing {title} at {line}"
        );
    }
    rt.click("kb-outline-clear");
    settle(&mut rt);
    rt.paste("地铁 验收");
    settle(&mut rt);
    assert!(rt.find("kb-outline-jump-5").is_some());
    assert!(rt.find("kb-outline-jump-2").is_none());
    press(&mut rt, Key::Enter);
    assert!(rt.find("kb-outline-shortcuts").is_none());
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.editor.active_block, Some(tab.editor.doc.blocks()[6].id));
    assert_eq!(tab.editor.current_raw_markdown(), MANUAL);
    assert!(!tab.dirty);
}

#[test]
fn folded_branches_are_searchable_and_reveal_only_the_destination_branch() {
    let (mut rt, id) = panels(MANUAL);
    assert!(rt.find("kb-outline-collapse-all").is_some());
    rt.click("kb-outline-collapse-all");
    settle(&mut rt);
    assert!(rt.find("kb-outline-jump-0").is_some() && rt.find("kb-outline-jump-3").is_some());
    assert!(rt.find("kb-outline-jump-2").is_none() && rt.find("kb-outline-jump-5").is_none());
    open_outline(&mut rt);
    rt.paste("夜班 地铁 清单");
    settle(&mut rt);
    press(&mut rt, Key::Enter);
    assert!(rt.find("kb-outline-jump-5").is_some());
    assert!(rt.find("kb-outline-jump-2").is_none());
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        MANUAL
    );
}

#[test]
fn escaping_outline_search_returns_to_the_body_selection() {
    let (mut rt, id) = panels(MANUAL);
    let bid = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[3].id;
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, bid, 6, 0, tx));
    settle(&mut rt);
    open_outline(&mut rt);
    rt.paste("设备");
    settle(&mut rt);
    press(&mut rt, Key::Escape);
    assert!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .outline_query
            .focused
    );
    press(&mut rt, Key::Escape);
    assert_eq!(
        rt.presented_focus_key(),
        Some(active_input_key(0, &id, bid).as_str())
    );
    rt.ime(rune::Ime::Commit("修改".into()));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        MANUAL.replace("正文一", "修改一")
    );
}

#[test]
fn keyboard_selects_a_tag_filters_its_notes_and_goes_back_without_losing_the_query() {
    let (mut rt, _) = panels(MANUAL);
    rt.update(|_, tx| tx.scroll_into_view_in("kb-sections-scroll", "kb-tag-search"));
    settle(&mut rt);
    rt.click("kb-tag-query");
    rt.paste("校对");
    settle(&mut rt);
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.kb.selected_tag.as_deref(), Some("校对/0"));
    assert!(rt.state.kb.tag_nav.note_query.focused);
    rt.paste("验收 0998");
    settle(&mut rt);
    assert!(rt.find("kb-tag-hit-验收/记录0998.md").is_some());
    assert!(rt.find("kb-tag-hit-验收/记录0000.md").is_none());
    press(&mut rt, Key::Escape);
    assert!(rt.find("kb-tag-hit-验收/记录0000.md").is_some());
    press(&mut rt, Key::Escape);
    assert!(rt.state.kb.selected_tag.is_none());
    assert!(rt.state.kb.tag_query.focused);
    assert_eq!(rt.state.kb.tag_query.text, "校对");
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.kb.selected_tag.as_deref(), Some("校对/0"));
}

#[test]
fn file_tree_and_library_tools_can_share_space_without_clipping_the_search() {
    let (mut rt, id) = panels(MANUAL);
    let grip = "kb-splitter-tools";
    let before = element_rect(&rt, "kb-sections-scroll").unwrap();
    let content = element_rect(&rt, "kb-center-pane-0").unwrap();
    let tree = element_rect(&rt, "kb-tree-scroll").unwrap();
    let caption = element_rect(&rt, grip).expect("visible horizontal resize target");
    assert!((caption[3] - 9.).abs() < 0.01);
    assert!((element_rect(&rt, "kb-divider-tools").unwrap()[3] - 1.).abs() < 0.01);
    let (x, y) = rt.find(grip).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y - 86.);
    rt.frame(0.016);
    rt.pointer_up(x, y - 86.);
    settle(&mut rt);
    let moved = element_rect(&rt, "kb-sections-scroll").unwrap();
    let smaller = element_rect(&rt, "kb-tree-scroll").unwrap();
    assert!(
        (moved[3] - before[3] - 86.).abs() < 2.,
        "{before:?} -> {moved:?}"
    );
    assert!((tree[3] - smaller[3] - 86.).abs() < 2.);
    assert_eq!(element_rect(&rt, "kb-center-pane-0"), Some(content));
    rt.update(|_, tx| tx.focus(grip, false));
    settle(&mut rt);
    press(&mut rt, Key::Down);
    assert!((element_rect(&rt, "kb-sections-scroll").unwrap()[3] - moved[3] + 16.).abs() < 2.);
    let (x, y) = rt.find(grip).unwrap();
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
    }
    settle(&mut rt);
    assert!((element_rect(&rt, "kb-sections-scroll").unwrap()[3] - before[3]).abs() < 1.);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        MANUAL
    );
}

#[test]
fn tag_filter_does_not_point_at_the_next_file_after_a_deletion() {
    use crate::host_bridge::BridgeEvent;
    let (mut rt, _) = panels(MANUAL);
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    let entry = rt.state.kb.caches[&kb].trash[0].clone();
    rt.update(|s, _| s.kb.selected_tag = Some("项目/0000".into()));
    settle(&mut rt);
    assert!(rt.find("kb-tag-hit-验收/记录0000.md").is_some());
    rt.update(|s, _| {
        s.apply_bridge_event(BridgeEvent::KbNoteDeleted {
            kb_id: kb.clone(),
            rel_path: "验收/记录0000.md".into(),
            trash_item: entry.clone(),
        })
    });
    settle(&mut rt);
    assert!(rt.find("kb-tag-hit-验收/记录0001.md").is_none());
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("该标签下暂无笔记")
    );
}

#[test]
fn a_hovered_move_swaps_whole_sibling_sections_and_keeps_its_destination_in_view() {
    let raw = format!(
        "# 项目\n\n## 先写\n{}\n## 后写\n\n我的原文\n\n### 子项\n完结。\n\n# 不得越过\n\n保留。",
        "说明。\n".repeat(900)
    );
    let (mut rt, id) = panels(&raw);
    let end = rt
        .state
        .kb
        .tab_by_id(&id)
        .unwrap()
        .editor
        .doc
        .blocks()
        .last()
        .unwrap()
        .id;
    let (x, y) = rt.find("kb-outline-jump-1").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    let action = "kb-outline-down-1";
    let (x, y) = rt.find(action).expect("move available on hover");
    rt.pointer_move(x, y);
    settle(&mut rt);
    rt.click(action);
    settle(&mut rt);
    let editor = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let moved = editor.current_raw_markdown();
    assert!(
        moved.starts_with("# 项目\n\n## 后写\n\n我的原文\n\n### 子项\n完结。\n\n## 先写\n"),
        "{}",
        moved.chars().take(55).collect::<String>()
    );
    assert!(moved.ends_with("# 不得越过\n\n保留。"));
    assert_eq!(
        editor.doc.blocks().last().unwrap().id,
        end,
        "unrelated blocks lost identity"
    );
    assert!(rt.find(&format!("kb-outline-current-{id}-3")).is_some());
    rt.update(|s, tx| s.kb_editor_undo(0, &id, tx));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
}

#[test]
fn typing_after_a_jump_updates_title_text_not_the_markdown_marker_or_anchor() {
    for (title, expected) in [
        ("### 🚇 离线写作", "### 🚇 离线写作补记"),
        ("### 交接 ^handoff", "### 交接补记 ^handoff"),
        ("  ## 两个字  ##", "  ## 两个字补记  ##"),
        ("## 函数 C#", "## 函数 C#补记"),
        ("## 标题  \r", "## 标题补记  \r"),
    ] {
        let raw = format!("# 工作\n\n{title}\n正文");
        let (mut rt, id) = panels(&raw);
        rt.click("kb-outline-jump-1");
        settle(&mut rt);
        assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
        rt.ime(rune::Ime::Commit("补记".into()));
        settle(&mut rt);
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        assert_eq!(
            ed.current_raw_markdown(),
            format!("# 工作\n\n{expected}\n正文")
        );
        assert_eq!(ed.doc.heading_indices().len(), 2);
    }
}

#[test]
fn resizing_around_a_tag_match_reveals_the_last_result_and_keeps_the_document_still() {
    let (mut rt, id) = panels(MANUAL);
    rt.update(|_, tx| tx.focus("kb-tag-query", false));
    settle(&mut rt);
    rt.paste("项目");
    settle(&mut rt);
    press(&mut rt, Key::Up);
    let key = "kb-tag-item-项目/0999";
    assert!(rt.find(key).is_some());
    let note = element_rect(&rt, "kb-center-pane-0").unwrap();
    rt.update(|_, tx| tx.focus("kb-splitter-tools", false));
    settle(&mut rt);
    for _ in 0..6 {
        press(&mut rt, Key::Down);
    }
    assert_eq!(element_rect(&rt, "kb-center-pane-0"), Some(note));
    rt.click("kb-tag-query");
    settle(&mut rt);
    let (row, _) = rt.presented(key).expect("keyboard result remains in view");
    for container in ["kb-sections-scroll", "kb-tag-list"] {
        let (outer, _) = rt.presented(container).unwrap();
        assert!(
            row[1] >= outer[1] - 1. && row[1] + row[3] <= outer[1] + outer[3] + 1.,
            "{row:?} not in {container}:{outer:?}"
        );
    }
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.kb.selected_tag.as_deref(), Some("项目/0999"));
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        MANUAL
    );
}

#[test]
fn open_the_exact_duplicate_heading_beside_preserves_the_writer_and_reuses_the_reader() {
    let root = tempfile::tempdir().unwrap();
    let src = format!(
        "开场。\n\n# 设备\n## 检查\n{}# 交接\n## 检查\n目标说明\n{}",
        "准备工作。\n".repeat(300),
        "收尾工作。\n".repeat(90)
    );
    let (_profile, mut rt, id) = writing::live_note(root.path(), "对照.md", &src);
    let writer = rt.presented_focus_key().unwrap().to_owned();
    rt.ime(rune::Ime::Commit("先写。".into()));
    settle(&mut rt);
    open_outline(&mut rt);
    rt.paste("交接 检查");
    settle(&mut rt);
    assert!(rt.find("kb-outline-beside").is_some());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Mods::default()
        },
    });
    let waiting = |s: &DesktopState| {
        s.kb.pane_active_tab(1)
            .is_some_and(|t| t.rel_path == "对照.md")
    };
    assert!(poll_until(&mut rt, Duration::from_secs(9), waiting));
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 0);
    assert_eq!(rt.presented_focus_key(), Some(writer.as_str()));
    let other = rt.state.kb.pane_active_tab(1).unwrap();
    assert_eq!(other.editor.view_mode, ViewMode::Reading);
    assert!(
        other
            .editor
            .visible_block_range
            .contains(&other.editor.doc.heading_indices()[3])
    );
    assert!(
        !other
            .editor
            .visible_block_range
            .contains(&other.editor.doc.heading_indices()[1])
    );
    let peer = other.id.clone();
    assert!(other.reference_heading(other.editor.doc.heading_indices()[3]));
    assert!(!other.reference_heading(other.editor.doc.heading_indices()[1]));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("第 306 行，交接 / 检查")
    );
    assert_ne!(peer, id);
    rt.ime(rune::Ime::Commit("再写。".into()));
    settle(&mut rt);
    let expected = src.replacen("开场。", "开场。先写。再写。", 1);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected
    );
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.dirty)));
    open_outline(&mut rt);
    rt.paste("设备 检查");
    settle(&mut rt);
    rt.click("kb-outline-beside");
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .tab_by_id(&peer)
        .is_some_and(|t| t
            .editor
            .visible_block_range
            .contains(&t.editor.doc.heading_indices()[1]))));
    assert_eq!(rt.state.kb.panes[1].tab_ids.len(), 1);
    settle(&mut rt);
    // End the comparison via the visible split action. A read-only copy
    // must not become an indistinguishable second tab in the writer.
    rt.click("kb-btn-close-split-pane");
    settle(&mut rt);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    assert_eq!(rt.state.kb.panes[0].tab_ids, [id]);
    assert_eq!(rt.presented_focus_key(), Some(writer.as_str()));
    assert_eq!(
        std::fs::read_to_string(root.path().join("对照.md")).unwrap(),
        expected
    );
    rt.ime(rune::Ime::Commit("继续。".into()));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected.replacen("再写。", "再写。继续。", 1)
    );
}

#[test]
fn a_rejected_comparison_keeps_the_outline_query_in_place() {
    let root = tempfile::tempdir().unwrap();
    let src = "正文\n## 交接\n清点";
    let (_profile, mut rt, id) = writing::live_note(root.path(), "交接.md", src);
    open_outline(&mut rt);
    rt.paste("交接");
    settle(&mut rt);
    rt.update(|s, _| s.kb.tab_by_id_mut(&id).unwrap().source_missing = true);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Mods::default()
        },
    });
    settle(&mut rt);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.editor.outline_query.text, "交接");
    assert!(tab.editor.outline_query.focused);
    rt.ime(rune::Ime::Commit("班".into()));
    settle(&mut rt);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.editor.outline_query.text, "交接班");
    assert_eq!(tab.editor.current_raw_markdown(), src);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
}

#[test]
fn chapter_reads_do_not_interrupt_a_new_capture_or_hide_a_peer_draft() {
    let root = tempfile::tempdir().unwrap();
    let src = "正文\n## 交接\n清点";
    let (_profile, mut rt, id) = writing::live_note(root.path(), "交接.md", src);
    rt.update(|s, _| {
        assert!(s.kb_compare_chapter(0));
        // Simulate another command before the host read is delivered.
        s.kb.capture.open = true;
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| !s
        .kb
        .session
        .comparing()));
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    assert!(rt.state.kb.capture.open);
    rt.update(|s, _| {
        s.kb.capture.open = false;
        assert!(s.kb_compare_chapter(0));
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    rt.update(|s, _| {
        let peer = s.kb.pane_active_tab_mut(1).unwrap();
        peer.editor.reload_markdown("## 暂存\n不要覆盖");
        peer.dirty = true;
        assert!(!s.kb_compare_chapter(0));
        assert_eq!(s.kb.focused_tab().unwrap().id, id);
        assert_eq!(
            s.kb.pane_active_tab(1)
                .unwrap()
                .editor
                .current_raw_markdown(),
            "## 暂存\n不要覆盖"
        );
    });
}

#[test]
fn comparison_is_symmetric_but_a_pinned_reader_stays_open() {
    let root = tempfile::tempdir().unwrap();
    let (_profile, mut rt, src) =
        writing::live_note(root.path(), "正文.md", "开场。\n## 小节\n内容");
    for pin in [false, true] {
        rt.update(|s, _| assert!(s.kb_compare_chapter(0)));
        assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
            .kb
            .pane_active_tab(1)
            .is_some()));
        settle(&mut rt);
        let peer = rt.state.kb.pane_active_tab(1).unwrap().id.clone();
        assert!(rt.find(&format!("kb-preview-label-{peer}")).is_some());
        rt.update(|s, _| {
            s.kb_swap_panes();
            s.kb_focus_pane(0);
            if pin {
                s.kb_toggle_pin_tab(0, &peer);
                assert!(s.kb.tab_by_id(&peer).unwrap().reference.is_none());
                s.kb_set_split_mode(KbSplitMode::Single);
            } else {
                s.kb_close_tab(0, &peer);
            }
        });
        settle(&mut rt);
        assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
        assert!(rt.state.kb.panes[0].tab_ids.contains(&src));
        assert_eq!(rt.state.kb.panes[0].tab_ids.contains(&peer), pin);
        if !pin {
            assert_eq!(rt.state.kb.focused_tab().unwrap().id, src);
        }
    }
}

#[test]
fn steady_panels_refresh_after_a_title_edit_and_a_same_size_index_replacement() {
    let (mut rt, _) = panels(MANUAL);
    let old = "kb-tag-item-项目/0000";
    assert!(rt.find(old).is_some());
    rt.click("kb-outline-jump-1");
    settle(&mut rt);
    rt.ime(rune::Ime::Commit("明细".into()));
    settle(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("跳转到标题 设备准备明细")
    );
    rt.update(|s, _| {
        let kb = s.kb.active_kb_id.clone().unwrap();
        let c = s.kb.caches.get_mut(&kb).unwrap();
        c.note_summaries[0].tags[0] = "项目/0000-已更新".into();
        c.tag_counts = crate::ui::kb::left_pane::count_tags(&c.note_summaries);
    });
    settle(&mut rt);
    assert!(rt.find(old).is_none());
    assert!(rt.find("kb-tag-item-项目/0000-已更新").is_some());
}

#[test]
fn opening_tags_at_desktop_size_keeps_the_other_tools_visible() {
    let (rt, _) = panels(MANUAL);
    let (outer, _) = rt.presented("kb-sections-scroll").unwrap();
    for key in [
        "kb-section-bookmarks",
        "kb-section-review",
        "kb-tag-search",
        "kb-tag-list",
        "kb-section-trash",
    ] {
        let (row, _) = rt.presented(key).unwrap();
        assert!(
            row[1] >= outer[1] - 1. && row[1] + row[3] <= outer[1] + outer[3] + 1.,
            "{key} at {row:?} clipped by {outer:?}"
        );
    }
}

#[test]
fn a_preview_keeps_the_visible_heading_on_reflow_but_never_undoes_manual_scrolling() {
    let root = tempfile::tempdir().unwrap();
    let src = (0..60)
        .map(|i| format!("## 交接 {i}\n\n这一轮应核对离线时的草稿。\n\n"))
        .collect::<String>();
    let (_profile, mut rt, _) = writing::live_note(root.path(), "交接.md", &src);
    rt.set_viewport((1360., 860.), 1.);
    rt.update(|s, _| {
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
        assert!(s.kb_compare_chapter(30));
    });
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    let other = rt.state.kb.pane_active_tab(1).unwrap();
    let peer = other.id.clone();
    let bid = other.editor.doc.blocks()[other.editor.doc.heading_indices()[30]].id;
    let viewport = format!("kb-p1-{peer}-viewport");
    let visible = |rt: &Desk| {
        let (v, _) = rt.presented(&viewport).unwrap();
        rt.presented(&block_row_key(1, &peer, bid))
            .is_some_and(|(r, _)| r[1] >= v[1] - 1. && r[1] + r[3] <= v[1] + v[3] + 1.)
    };
    assert!(visible(&rt), "first reveal");
    // Expiration of the temporary highlight must not cancel the reading anchor.
    rt.update(|s, _| s.kb.tab_by_id_mut(&peer).unwrap().editor.reveal_mark = None);
    settle(&mut rt);
    rt.set_viewport((1040., 680.), 1.);
    settle(&mut rt);
    assert!(rt.find("kb-split-vertical").is_some());
    assert!(visible(&rt), "narrow split lost the comparison");
    rt.update(|_, tx| tx.scroll_to_instant(viewport.clone(), 0., 0.));
    settle(&mut rt);
    assert!(!visible(&rt));
    rt.set_viewport((1360., 860.), 1.);
    settle(&mut rt);
    assert!(!visible(&rt), "manual scroll must win");
    assert!(
        rt.state
            .kb
            .tab_by_id(&peer)
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
            < 2.
    );
    let writer = rt.state.kb.pane_active_tab(0).unwrap();
    let key = active_input_key(0, &writer.id, writer.editor.active_block.unwrap());
    rt.click(&format!("kb-preview-label-{peer}"));
    settle(&mut rt);
    assert!(visible(&rt), "explicit jump must restore the reference");
    assert_eq!(rt.state.kb.active_pane, 0);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
}

#[test]
fn comparison_after_refresh_must_not_label_an_unrelated_heading() {
    use crate::ui::kb::inspector::comparison_caption;
    let (mut rt, id) = panels("---\ntags: [交接]\n---\n# 归档\n## 核验 ^id\n正文");
    let tab = rt.state.kb.tab_by_id_mut(&id).unwrap();
    tab.editor.view_mode = ViewMode::Reading;
    tab.mark_chapter(1, None);
    let saved = tab.chapter_preview().unwrap();
    assert_eq!(comparison_caption(tab), Some((5, "归档 / 核验".into())));
    tab.editor
        .reload_markdown("新增一段\n# 归档\n## 核验 ^id\n正文");
    tab.mark_chapter(1, Some(saved.signature));
    assert_eq!(comparison_caption(tab), Some((3, "归档 / 核验".into())));
    tab.editor.reload_markdown("# 发布\n## 核验 ^id\n正文");
    tab.mark_chapter(1, Some(saved.signature));
    assert!(comparison_caption(tab).is_none());
    assert!(!tab.reference_heading(1));
    assert!(tab.reference.is_some(), "still a dismissible reader");
}

#[test]
fn a_local_section_move_and_undo_preserve_other_folded_branches() {
    let (mut rt, id) = panels(MANUAL);
    rt.click("kb-outline-fold-0");
    settle(&mut rt);
    assert!(rt.find("kb-outline-jump-1").is_none());
    rt.update(|s, tx| s.kb_reorder_heading(4, false, tx));
    settle(&mut rt);
    assert!(
        !rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown()
            .contains("正文一\n# 夜班\n## 地铁续写")
    );
    assert!(rt.find("kb-outline-jump-1").is_none());
    rt.update(|s, tx| s.kb_editor_undo(0, &id, tx));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        MANUAL
    );
    assert!(rt.find("kb-outline-jump-1").is_none());
}

#[test]
fn flat_heading_actions_stay_clickable_and_move_without_jumping() {
    let (mut rt, id) = panels("## 甲\n出发。\n## 乙\n天气。\n## 丙\n结束。");
    let key = "kb-outline-jump-1";
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    let rect = element_rect(&rt, key).unwrap();
    let up = element_rect(&rt, "kb-outline-up-1").expect("move up");
    let down = element_rect(&rt, "kb-outline-down-1").expect("move down");
    assert!(up[0] + up[2] <= down[0] + 0.1, "{up:?} {down:?}");
    assert!(down[0] + down[2] <= rect[0] + rect[2] + 0.5 && up[1] >= rect[1] - 0.5);
    assert!(rt.accessibility_json().to_string().contains("下移章节 乙"));
    let (x, y) = rt.find("kb-outline-down-1").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    rt.click("kb-outline-down-1");
    settle(&mut rt);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(
        ed.current_raw_markdown(),
        "## 甲\n出发。\n## 丙\n结束。\n## 乙\n天气。"
    );
    assert_eq!(
        ed.doc.heading_indices()[2],
        ed.doc.block_index(ed.active_block.unwrap()).unwrap()
    );
    rt.update(|_, tx| tx.focus("kb-outline-jump-0", true));
    settle(&mut rt);
    assert!(rt.find("kb-outline-down-0").is_some());
    assert_eq!(rt.presented_focus_key(), Some("kb-outline-jump-0"));
    press(&mut rt, Key::Enter);
    assert!(
        rt.presented_focus_key()
            .is_some_and(|f| f.contains("-input-"))
    );
}

#[test]
fn overflowing_sidebar_tools_scroll_instead_of_squeezing_adjacent_controls() {
    use crate::ui::kb::saved_search::{SavedSearch, View};
    let (mut rt, _) = panels(MANUAL);
    rt.update(|s, _| {
        let kb = s.kb.active_kb().unwrap().clone();
        s.kb.local.toggle_search(SavedSearch {
            property: None,
            host: kb.host_id,
            kb: kb.id,
            query: "交接 #夜班".into(),
            view: View::Notes {
                related: false,
                all: false,
            },
        });
        s.kb.sidebar_bookmarks_open = true;
        s.kb.sidebar_views_open = true;
        s.kb.sidebar_tags_open = true;
        s.kb.sidebar_trash_open = true;
    });
    for (dark, width, height) in [
        (false, 1360., 860.),
        (true, 970., 570.),
        (false, 1280., 740.),
    ] {
        rt.set_viewport((width, height), 1.);
        rt.update(|s, _| {
            s.theme_mode = if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        });
        settle(&mut rt);
        for id in [
            "kb-section-searches",
            "kb-section-bookmarks",
            "kb-section-views",
            "kb-section-graph",
            "kb-section-link-check",
            "kb-section-review",
            "kb-section-tags",
            "kb-section-trash",
        ] {
            rt.update(|_, tx| tx.scroll_into_view_in("kb-sections-scroll", id));
            settle(&mut rt);
            let area = element_rect(&rt, "kb-sections-scroll").unwrap();
            let rect = element_rect(&rt, id).unwrap_or_else(|| panic!("missing {id}"));
            assert!(
                rect[3] >= 29.5
                    && rect[1] >= area[1] - 1.
                    && rect[1] + rect[3] <= area[1] + area[3] + 1.,
                "{id} at {rect:?}, viewport {area:?}"
            );
        }
        rt.update(|_, tx| tx.scroll_into_view_in("kb-sections-scroll", "kb-section-link-check"));
        settle(&mut rt);
        let g = element_rect(&rt, "kb-section-graph").unwrap();
        let l = element_rect(&rt, "kb-section-link-check").unwrap();
        let r = element_rect(&rt, "kb-section-review").unwrap();
        let t = element_rect(&rt, "kb-section-tags").unwrap();
        assert!(
            g[1] + g[3] <= l[1] + 0.5 && l[1] + l[3] <= r[1] + 0.5 && r[1] + r[3] <= t[1] + 0.5,
            "{g:?} {l:?} {r:?} {t:?}"
        );
    }
}
