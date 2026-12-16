use super::*;

type Desk = Runtime<DesktopState>;
fn scene(body: &str) -> (Desk, String) {
    let (mut s, id) = dirty_note_scene();
    s.kb.active_pane = 0;
    let tab = s.kb.tab_by_id_mut(&id).unwrap();
    tab.editor.reload_markdown(body);
    tab.dirty = false;
    let first = tab.editor.doc.blocks()[0].id;
    let mut rt = Runtime::new(s, view, (1300., 800.), Env::new(false, 1.));
    rt.frame(0.);
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, first, 0, 0, tx));
    settle(&mut rt);
    (rt, id)
}
fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.08);
    rt.settle_all();
    rt.frame(0.);
}
fn press(rt: &mut Desk, key: Key) {
    let mods = Mods {
        cmd: matches!(key, Key::Command(_)) && cfg!(target_os = "macos"),
        ctrl: matches!(key, Key::Command(_)) && !cfg!(target_os = "macos"),
        ..Default::default()
    };
    rt.key(KeyEvent { key, mods });
    settle(rt);
}
fn click(rt: &mut Desk, key: &str) {
    assert!(rt.find(key).is_some(), "missing {key}");
    rt.click(key);
    settle(rt);
}
fn fill(rt: &mut Desk, value: &str) {
    press(rt, Key::Command('a'));
    rt.paste(value);
    settle(rt);
}

#[test]
fn jumping_to_an_exact_markdown_line_is_checked_and_does_not_edit() {
    let raw = format!(
        "---\ncreator: 林\n---\n# 第一章\n~~~rs\n内容\n~~~\n{}末行标记",
        "普通段落\n".repeat(9992)
    );
    let (mut rt, id) = scene(&raw);
    press(&mut rt, Key::Command('l'));
    assert!(rt.find("kb-line-input-0").is_some());
    fill(&mut rt, "10001");
    press(&mut rt, Key::Enter);
    assert!(rt.find("kb-line-input-0").is_some());
    assert!(rt.accessibility_json().to_string().contains("10000"));
    fill(&mut rt, "2");
    assert!(rt.accessibility_json().to_string().contains("属性"));
    fill(&mut rt, "10000");
    assert!(rt.accessibility_json().to_string().contains("末行标记"));
    press(&mut rt, Key::Enter);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(ed.visible_block_range.contains(&(ed.doc.block_count() - 1)));
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
    assert_eq!(ed.current_raw_markdown(), raw);
    click(&mut rt, "kb-nav-back-p0");
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .start
            < 8
    );
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "段落");
    click(&mut rt, "kb-find-line-jump-0");
    assert!(rt.accessibility_json().to_string().contains("普通段落"));
    fill(&mut rt, "6");
    press(&mut rt, Key::Escape);
    assert!(rt.find("kb-find-bar-0").is_some());
    assert_eq!(
        rt.state.kb.tab_by_id(&id).unwrap().editor.find.query.text,
        "段落"
    );
    click(&mut rt, "kb-find-line-jump-0");
    fill(&mut rt, "6");
    click(&mut rt, "kb-line-submit-0");
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.doc.source_line(ed.selection.unwrap().focus), Some(6));
    assert_eq!(ed.current_raw_markdown(), raw);
}
#[test]
fn edits_in_find_are_scoped_confirmed_and_undoable() {
    let raw = "---\nowner: API\n---\n# API 指南 🌿\n\nAPI 小写 api。\n\n## API 发布\n\n文档";
    let (mut rt, id) = scene(raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "API");
    click(&mut rt, "kb-find-replace-0");
    rt.paste("接口");
    settle(&mut rt);
    click(&mut rt, "kb-find-heading-0");
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.find("kb-replace-confirm-0").is_some());
    let preview = rt.accessibility_json().to_string();
    assert!(preview.contains("第 4–8 行内"));
    assert!(preview.contains("章节链接"));
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
    click(&mut rt, "kb-replace-cancel-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
    click(&mut rt, "kb-replace-all-0");
    click(&mut rt, "kb-replace-confirm-0");
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(tab.dirty);
    assert_eq!(
        tab.editor.current_raw_markdown(),
        raw.replace("# API", "# 接口")
    );
    assert_eq!(tab.editor.doc.undo_len(), 1);
    click(&mut rt, "kb-replace-undo-0");
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.editor.current_raw_markdown(), raw);
    assert_eq!(tab.inline_title_edit.text, tab.title);
    click(&mut rt, "kb-find-heading-0");
    click(&mut rt, "kb-find-case-0");
    click(&mut rt, "kb-find-next-0");
    click(&mut rt, "kb-replace-one-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replace("API 小写", "接口 小写")
    );
    click(&mut rt, "kb-replace-undo-0");
    click(&mut rt, "kb-find-close-0");
    click(&mut rt, "kb-btn-mode-toggle-p0");
    press(&mut rt, Key::Command('f'));
    assert!(rt.find("kb-find-replace-0").is_none());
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
fn typing_immediately_after_a_far_jump_never_edits_the_note_title() {
    let raw = format!("前言\n{}文末 🌱", "一段正文便于查询\n".repeat(9998));
    let (mut rt, id) = scene(&raw);
    press(&mut rt, Key::Command('l'));
    fill(&mut rt, "10000");
    press(&mut rt, Key::Enter);
    let expected = {
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        crate::ui::kb::editor::active_input_key(0, &id, ed.doc.blocks().last().unwrap().id)
    };
    assert_eq!(rt.presented_focus_key(), Some(expected.as_str()));
    rt.ime(rune::Ime::Commit("就地补充 ".into()));
    settle(&mut rt);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.inline_title_edit.text, tab.title);
    assert!(
        tab.editor
            .current_raw_markdown()
            .ends_with("就地补充 文末 🌱")
    );
    press(&mut rt, Key::Command('z'));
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
fn filtering_or_reloading_dismisses_a_stale_confirmation_and_keeps_undo_local() {
    let raw = "# 资料\n\n请核实 🌱\n\n## 核实";
    let (mut rt, id) = scene(raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核实");
    click(&mut rt, "kb-find-replace-0");
    rt.paste("校对");
    settle(&mut rt);
    click(&mut rt, "kb-replace-all-0");
    click(&mut rt, "kb-find-heading-0");
    assert!(rt.find("kb-replace-confirm-0").is_none());
    click(&mut rt, "kb-replace-all-0");
    let newer = "另一篇\n\n## 核实新版本";
    rt.update(|s, _| {
        s.kb.tab_by_id_mut(&id)
            .unwrap()
            .editor
            .reload_markdown(newer)
    });
    settle(&mut rt);
    assert!(rt.find("kb-replace-confirm-0").is_none());
    assert!(rt.find("kb-replace-undo-0").is_none());
    click(&mut rt, "kb-replace-one-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        "另一篇\n\n## 校对新版本"
    );
    click(&mut rt, "kb-replace-undo-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        newer
    );
}

#[test]
fn same_replacement_and_empty_deletion_handle_unicode_and_do_not_loop() {
    let raw = "🚀 API、API 还有 api，API";
    let (mut rt, id) = scene(raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "API");
    click(&mut rt, "kb-find-replace-0");
    rt.paste("API");
    settle(&mut rt);
    click(&mut rt, "kb-replace-one-0");
    assert!(rt.accessibility_json().to_string().contains("2 / 4"));
    assert_eq!(rt.state.kb.tab_by_id(&id).unwrap().editor.doc.undo_len(), 0);
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.accessibility_json().to_string().contains("1 处"));
    click(&mut rt, "kb-replace-confirm-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replace("api", "API")
    );
    click(&mut rt, "kb-replace-undo-0");
    click(&mut rt, "kb-replace-input-0");
    press(&mut rt, Key::Command('a'));
    press(&mut rt, Key::Backspace);
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.accessibility_json().to_string().contains("4 处"));
    click(&mut rt, "kb-replace-confirm-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        "🚀 、 还有 ，"
    );
    click(&mut rt, "kb-replace-undo-0");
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
fn tag_search_opens_descendants_once_and_never_mounts_the_whole_vault() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.active_pane = 0;
    s.kb.inspector.open = false;
    s.kb.sidebar_tags_open = true;
    let library = s.kb.active_kb_id.clone().unwrap();
    let cache = s.kb.caches.get_mut(&library).unwrap();
    let note = cache.note_summaries[0].clone();
    cache.note_summaries = (0..1000)
        .map(|i| {
            let mut n = note.clone();
            n.rel_path = format!("笔记/{i:04}.md");
            n.tags = vec![
                format!("项目/{i:04}"),
                "项目".into(),
                format!("项目/{i:04}"),
            ];
            n
        })
        .collect();
    cache.tag_counts = crate::ui::kb::left_pane::count_tags(&cache.note_summaries);
    let mut rt = Runtime::new(s, view, (1380., 890.), Env::new(false, 1.));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_into_view_in("kb-sections-scroll", "kb-tag-search"));
    settle(&mut rt);
    assert!(
        rt.stats.layout_nodes < 900,
        "mounted {} nodes",
        rt.stats.layout_nodes
    );
    assert!(!rt.accessibility_json().to_string().contains("#项目/0999"));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("按标签 #项目 筛选，1000 篇")
    );
    click(&mut rt, "kb-tag-query");
    rt.paste("#项目 0999");
    settle(&mut rt);
    assert!(rt.find("kb-tag-item-项目/0999").is_some());
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.kb.selected_tag.as_deref(), Some("项目/0999"));
    assert!(rt.find("kb-tag-hit-笔记/0999.md").is_some());
    click(&mut rt, "kb-tag-back");
    assert_eq!(rt.state.kb.tag_query.text, "#项目 0999");
    click(&mut rt, "kb-tag-clear");
    click(&mut rt, "kb-tag-item-项目");
    assert_eq!(rt.state.kb.selected_tag.as_deref(), Some("项目"));
    assert!(rt.find("kb-tag-hit-笔记/0000.md").is_some());
    assert!(rt.stats.layout_nodes < 900);
    click(&mut rt, "kb-tag-search-notes");
    assert!(rt.state.kb.quick_switcher.open);
    assert_eq!(rt.state.kb.quick_switcher.query.text, "#项目");
}

#[test]
fn outline_follows_the_visible_match_instead_of_the_first_line_on_screen() {
    let (mut rt, id) = scene("# 约定\n第一段\n## 检查\n需要验证长文\n## 发布\n交接后验证");
    rt.update(|s, _| {
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
    });
    settle(&mut rt);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "验证");
    assert!(rt.find(&format!("kb-outline-current-{id}-1")).is_some());
    click(&mut rt, "kb-find-next-0");
    assert!(rt.find(&format!("kb-outline-current-{id}-2")).is_some());
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.outline_position(), 5);
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}

#[test]
fn an_inactive_pane_conceals_markers_but_exposes_a_searched_alias_target() {
    let (mut rt, id) = scene("## 小节\n[[手册/检查|查看清单]]");
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let heading = &ed.doc.blocks()[0];
    assert_ne!(
        ed.projection_for_row(heading, false).concealed,
        ed.effective_projection(heading).concealed
    );
    let alias = &ed.doc.blocks()[1];
    assert!(
        !ed.projection_for_row(alias, false).replacements.is_empty()
            || !ed.projection_for_row(alias, false).concealed.is_empty()
    );
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "手册");
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let display = ed.projection_for_row(&ed.doc.blocks()[1], false);
    assert!(display.concealed.is_empty() && display.replacements.is_empty());
}

fn jump_input(rt: &mut Desk, id: &str, line: usize, after: &str) -> String {
    let doc = &rt.state.kb.tab_by_id(id).unwrap().editor.doc;
    let pos = doc.source_line_start(line).unwrap();
    let offset = pos.utf8_offset + after.len();
    let bid = pos.block_id;
    rt.update(|s, tx| {
        s.kb_editor_focus_block_from_doc(0, id, bid, offset, offset, tx);
        tx.scroll_key_to(crate::ui::kb::editor::block_row_key(0, id, bid), 84.);
    });
    settle(rt);
    let key = crate::ui::kb::editor::active_input_key(0, id, bid);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    key
}
fn mac_enter(rt: &mut Desk) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    settle(rt);
}

#[test]
fn dense_search_starts_at_the_current_paragraph_instead_of_jumping_to_the_start() {
    let raw = format!(
        "{}核对点 · 林间渡口\n{}",
        "请核对版本\n".repeat(4967),
        "已核对\r\n".repeat(5032)
    );
    let (mut rt, id) = scene(&raw);
    let caret = jump_input(&mut rt, &id, 4968, "核对点 · 林间渡口");
    let before = rt
        .state
        .kb
        .tab_by_id(&id)
        .unwrap()
        .editor
        .scroll_y_cell
        .get();
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核对");
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.find.selected_block(), Some(4967));
    assert!((ed.scroll_y_cell.get() - before).abs() < 3.);
    assert!(rt.accessibility_json().to_string().contains("4968 / 10000"));
    click(&mut rt, "kb-find-list-0");
    assert!(rt.find("kb-find-hit-0-4967").is_some());
    press(&mut rt, Key::Escape);
    assert_eq!(rt.presented_focus_key(), Some(caret.as_str()));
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
fn escape_from_a_distant_search_returns_the_exact_live_caret_before_more_input() {
    let raw = format!(
        "# 原文\n正在写 🌿末句\n{}## 唯一目的地",
        "另一段\n".repeat(9997)
    );
    let (mut rt, id) = scene(&raw);
    let caret = jump_input(&mut rt, &id, 2, "正在写 🌿");
    rt.ime(rune::Ime::Commit("甲".into()));
    settle(&mut rt);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "唯一目的地");
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&9999)
    );
    assert!(rt.find("kb-find-resume-0").is_some());
    press(&mut rt, Key::Escape);
    assert_eq!(rt.presented_focus_key(), Some(caret.as_str()));
    rt.ime(rune::Ime::Commit("乙".into()));
    settle(&mut rt);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        tab.editor.current_raw_markdown(),
        raw.replacen("🌿", "🌿甲乙", 1)
    );
    assert_eq!(tab.inline_title_edit.text, tab.title);
}

#[test]
fn edit_at_hit_keeps_find_live_and_places_the_caret_after_the_match() {
    let raw = format!("起点\n{}🌿确认收件\n句末确认", "其他内容\n".repeat(128));
    let (mut rt, id) = scene(&raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "确认");
    mac_enter(&mut rt);
    assert!(rt.find("kb-find-bar-0").is_some());
    let doc = &rt.state.kb.tab_by_id(&id).unwrap().editor.doc;
    let key = crate::ui::kb::editor::active_input_key(0, &id, doc.blocks()[129].id);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    rt.ime(rune::Ime::Commit("已".into()));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replacen("确认", "确认已", 1)
    );
    press(&mut rt, Key::Command('g'));
    rt.ime(rune::Ime::Commit("好".into()));
    settle(&mut rt);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(
        ed.current_raw_markdown()
            .ends_with("确认已收件\n句末确认好")
    );
    assert_eq!(ed.find.query.text, "确认");
    press(&mut rt, Key::Escape);
    assert!(rt.find("kb-find-bar-0").is_none());
    assert_eq!(
        rt.presented_focus_key(),
        Some(
            crate::ui::kb::editor::active_input_key(
                0,
                &id,
                rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[130].id
            )
            .as_str()
        )
    );
}

#[test]
fn scoped_replace_includes_child_headings_but_skips_siblings_and_properties() {
    let raw = "---\nowner: 核对\n---\n# 核对\n## 本轮交接\n请核对 A\n### 设备\n请核对 B\n## 下次交接\n请核对 C";
    let (mut rt, id) = scene(raw);
    jump_input(&mut rt, &id, 6, "请核对");
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核对");
    click(&mut rt, "kb-find-section-0");
    assert!(rt.accessibility_json().to_string().contains("1 / 2"));
    click(&mut rt, "kb-find-replace-0");
    rt.paste("复核");
    settle(&mut rt);
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.accessibility_json().to_string().contains("本轮交接"));
    click(&mut rt, "kb-replace-confirm-0");
    let edited = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        edited.editor.current_raw_markdown(),
        raw.replace("核对 A", "复核 A").replace("核对 B", "复核 B")
    );
    assert_eq!(edited.editor.doc.undo_len(), 1);
    click(&mut rt, "kb-replace-undo-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
    click(&mut rt, "kb-find-section-0");
    assert!(rt.accessibility_json().to_string().contains("/ 4"));
}

#[test]
fn distant_undo_and_redo_reveal_the_editor_without_focusing_the_filename() {
    let body = format!("正在写 甲🌿乙\n{}再核对末行", "普通正文\n".repeat(9998));
    let (mut rt, id) = scene(&body);
    let original = jump_input(&mut rt, &id, 1, "正在写 甲🌿");
    let insert = |rt: &mut Desk, s: &str| {
        rt.ime(rune::Ime::Commit(s.into()));
        settle(rt)
    };
    insert(&mut rt, "原处");
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核对");
    mac_enter(&mut rt);
    let last = rt.presented_focus_key().unwrap().to_owned();
    insert(&mut rt, "远处");
    press(&mut rt, Key::Escape);
    press(&mut rt, Key::Command('z'));
    assert_eq!(rt.presented_focus_key(), Some(last.as_str()));
    press(&mut rt, Key::Command('z'));
    assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        body
    );
    let redo = |rt: &mut Desk| {
        rt.key(KeyEvent {
            key: Key::Command('z'),
            mods: Mods {
                cmd: cfg!(target_os = "macos"),
                ctrl: !cfg!(target_os = "macos"),
                shift: true,
                ..Default::default()
            },
        });
        settle(rt)
    };
    redo(&mut rt);
    redo(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some(last.as_str()));
    insert(&mut rt, "！");
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        tab.editor.current_raw_markdown(),
        body.replace("🌿", "🌿原处").replace("核对", "核对远处！")
    );
    assert_eq!(tab.inline_title_edit.text, tab.title);
}

#[test]
fn back_after_line_jump_returns_to_the_writing_caret_and_forward_is_safe() {
    let body = format!("甲🌿乙\n{}末尾", "正文\n".repeat(9998));
    let (mut rt, id) = scene(&body);
    let original = jump_input(&mut rt, &id, 1, "甲🌿");
    press(&mut rt, Key::Command('l'));
    fill(&mut rt, "10000");
    press(&mut rt, Key::Enter);
    let last = rt.presented_focus_key().unwrap().to_owned();
    click(&mut rt, "kb-nav-back-p0");
    assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
    click(&mut rt, "kb-nav-forward-p0");
    assert_eq!(rt.presented_focus_key(), Some(last.as_str()));
    click(&mut rt, "kb-nav-back-p0");
    rt.ime(rune::Ime::Commit("回来了".into()));
    settle(&mut rt);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        tab.editor.current_raw_markdown(),
        body.replace("🌿", "🌿回来了")
    );
    assert_eq!(tab.inline_title_edit.text, tab.title);
}

#[test]
fn expired_section_never_expands_to_the_whole_note_after_external_reload() {
    let mut raw = "# 一季度\n账目\n# 二季度\n账目";
    let (mut rt, id) = scene(raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "账目");
    click(&mut rt, "kb-find-section-0");
    click(&mut rt, "kb-find-replace-0");
    rt.paste("已核对");
    settle(&mut rt);
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.find("kb-replace-confirm-0").is_some());
    raw = "# 完全不同的笔记\n账目与账目\n# 同样的行号\n账目";
    rt.update(|s, _| s.kb.tab_by_id_mut(&id).unwrap().editor.reload_markdown(raw));
    settle(&mut rt);
    assert!(rt.find("kb-replace-confirm-0").is_none());
    assert!(rt.accessibility_json().to_string().contains("范围失效"));
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .find
            .selected_block()
            .is_none()
    );
    rt.click("kb-replace-all-0");
    settle(&mut rt);
    assert!(rt.find("kb-replace-confirm-0").is_none());
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
    click(&mut rt, "kb-find-section-0");
    assert!(rt.accessibility_json().to_string().contains("1 / 3"));
    press(&mut rt, Key::Escape);
    assert_ne!(rt.presented_focus_key(), Some("kb-inline-title-p0"));
}

#[test]
fn reopening_find_with_a_remembered_query_waits_until_enter() {
    let raw = format!("正在写\n{}唯一目的地\n再去目的地", "正文\n".repeat(9996));
    let (mut rt, id) = scene(&raw);
    let origin = rt.presented_focus_key().unwrap().to_owned();
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "目的地");
    click(&mut rt, "kb-find-resume-0");
    assert_eq!(rt.presented_focus_key(), Some(origin.as_str()));
    press(&mut rt, Key::Command('f'));
    assert!(rt.find("kb-find-resume-0").is_none());
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&0)
    );
    press(&mut rt, Key::Enter);
    assert!(rt.accessibility_json().to_string().contains("1 / 2"));
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&9997)
    );
    click(&mut rt, "kb-find-clear-0");
    assert!(rt.find("kb-find-resume-0").is_some());
    click(&mut rt, "kb-find-resume-0");
    assert_eq!(rt.presented_focus_key(), Some(origin.as_str()));
}

#[test]
fn nearest_hit_respects_unicode_selection_and_reading_cannot_edit() {
    let raw = "核对甲，🌿请核对乙，核对丙";
    let (mut rt, id) = scene(raw);
    let block = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[0].id;
    let start = "核对甲，🌿请".len();
    rt.update(|s, tx| {
        s.kb_editor_focus_block_from_doc(0, &id, block, start + "核对".len(), start, tx)
    });
    settle(&mut rt);
    press(&mut rt, Key::Command('f'));
    assert!(rt.accessibility_json().to_string().contains("2 / 3"));
    press(&mut rt, Key::Escape);
    let edit = &rt.state.kb.tab_by_id(&id).unwrap().editor.active_edit;
    assert_eq!(edit.selected(), "核对");
    assert!(edit.anchor > edit.focus);
    click(&mut rt, "kb-btn-mode-toggle-p0");
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核对");
    assert!(rt.find("kb-find-edit-0").is_none());
    assert!(rt.find("kb-find-replace-0").is_none());
    mac_enter(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}

#[test]
fn a_long_unbroken_identifier_wraps_without_inserting_line_breaks() {
    let code = (0..24)
        .map(|n| format!("k{n:02}xy"))
        .collect::<String>()
        .repeat(2);
    let raw = format!("核对点 · 林间渡口。{code}\n尾段");
    let (mut rt, id) = scene(&raw);
    let bid = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[0].id;
    let inspect = |rt: &Desk, key: String| {
        let r = element_rect(rt, &key).unwrap();
        let pane = element_rect(rt, "kb-center-pane-0").unwrap();
        assert!(
            r[3] > 70. && r[0] + r[2] <= pane[0] + pane[2],
            "{key} {r:?} in {pane:?}"
        );
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        assert_eq!(ed.doc.source_line_count(), 2);
        assert_eq!(ed.current_raw_markdown(), raw);
    };
    let active = crate::ui::kb::editor::active_input_key(0, &id, bid);
    inspect(&rt, active.clone());
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "k23xy");
    mac_enter(&mut rt);
    inspect(&rt, active.clone());
    assert_eq!(rt.presented_focus_key(), Some(active.as_str()));
    press(&mut rt, Key::Escape);
    click(&mut rt, "kb-btn-mode-toggle-p0");
    inspect(&rt, crate::ui::kb::editor::block_text_key(0, &id, bid));
}

#[test]
fn search_preview_has_one_back_stop_and_allows_editing_both_destinations() {
    let raw = format!("开头⚓续写\n{}远方标记", "正文\n".repeat(9998));
    let (mut rt, id) = scene(&raw);
    let here = jump_input(&mut rt, &id, 1, "开头⚓");
    let had_back = rt.state.kb.can_navigate(0, false);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "远方");
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.kb.can_navigate(0, false), had_back);
    assert!(rt.state.kb.can_navigate(0, true));
    assert_eq!(rt.presented_focus_key(), Some(here.as_str()));
    press(&mut rt, Key::Command('f'));
    mac_enter(&mut rt);
    let end = rt.presented_focus_key().unwrap().to_owned();
    rt.ime(rune::Ime::Commit("已查".into()));
    settle(&mut rt);
    press(&mut rt, Key::Escape);
    click(&mut rt, "kb-nav-back-p0");
    assert_eq!(rt.presented_focus_key(), Some(here.as_str()));
    rt.ime(rune::Ime::Commit("回来".into()));
    settle(&mut rt);
    click(&mut rt, "kb-nav-forward-p0");
    assert_eq!(rt.presented_focus_key(), Some(end.as_str()));
    rt.ime(rune::Ime::Commit("验".into()));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replace("⚓", "⚓回来").replace("远方", "远方已查验")
    );
}

#[test]
fn undoing_a_scoped_batch_preserves_the_origin_even_when_rows_are_reparsed() {
    let raw = format!(
        "开头检查\n{}\n## 当前章节\n检查甲\n检查乙\n🌿正在检查丙\n检查丁\n## 最后章节\n检查戊",
        "段落\n".repeat(900)
    );
    let (mut rt, id) = scene(&raw);
    let original = jump_input(&mut rt, &id, 906, "🌿正在");
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "检查");
    click(&mut rt, "kb-find-section-0");
    assert!(rt.accessibility_json().to_string().contains("3 / 4"));
    click(&mut rt, "kb-find-replace-0");
    rt.paste("核实");
    settle(&mut rt);
    click(&mut rt, "kb-replace-all-0");
    click(&mut rt, "kb-replace-confirm-0");
    click(&mut rt, "kb-replace-undo-0");
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
    assert_ne!(rt.presented_focus_key(), Some(original.as_str()));
    assert!(
        !rt.presented_focus_key().unwrap_or("").starts_with("kb-p0-"),
        "undo must leave typing in replacement"
    );
    click(&mut rt, "kb-find-section-0");
    assert!(rt.accessibility_json().to_string().contains("4 / 6"));
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&905)
    );
    press(&mut rt, Key::Escape);
    rt.ime(rune::Ime::Commit("继续".into()));
    settle(&mut rt);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        tab.editor.current_raw_markdown(),
        raw.replace("🌿正在", "🌿正在继续")
    );
    assert_eq!(tab.inline_title_edit.text, tab.title);
}

#[test]
fn narrowing_a_window_keeps_the_live_result_on_screen_without_chasing_it_after_manual_scrolling() {
    let raw = (0..10_000)
        .map(|i| match i {
            4967 => "核对位置：林间渡口".into(),
            _ if i % 50 == 0 => format!("## 第 {} 节", i / 50 + 1),
            _ => "核对文档更新和发布时间，按下回车继续到下一处。".to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (mut rt, id) = scene(&raw);
    rt.update(|s, _| {
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
    });
    settle(&mut rt);
    jump_input(&mut rt, &id, 4968, "核对位置");
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "核对");
    click(&mut rt, "kb-find-list-0");
    let bid = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[4967].id;
    let key = crate::ui::kb::editor::block_row_key(0, &id, bid);
    rt.update(|_, tx| tx.scroll_key_to(key.clone(), 322.));
    settle(&mut rt);
    let visible = |rt: &Desk| {
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        assert_eq!(ed.find.selected_block(), Some(4967));
        assert!(
            ed.visible_block_range.contains(&4967),
            "lost hit, now showing {:?}",
            ed.visible_block_range
        );
        let row = ed.block_rects[&bid];
        let v = ed.viewport_rect;
        assert!(
            row[1] >= v[1] - 1. && row[1] + row[3] <= v[1] + v[3] + 1.,
            "{row:?} outside {v:?}"
        );
    };
    visible(&rt);
    rt.set_viewport((926., 555.), 1.);
    settle(&mut rt);
    visible(&rt);
    let toc = element_rect(&rt, "kb-inspector-outline").unwrap();
    let item = element_rect(&rt, "kb-outline-jump-99")
        .expect("outline should keep the selected chapter mounted");
    assert!(
        item[1] >= toc[1] - 1. && item[1] + item[3] <= toc[1] + toc[3] + 1.,
        "{item:?} outside {toc:?}"
    );
    let first = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[14].id;
    rt.update(|_, tx| tx.scroll_key_to(crate::ui::kb::editor::block_row_key(0, &id, first), 40.));
    settle(&mut rt);
    rt.set_viewport((1090., 585.), 1.);
    settle(&mut rt);
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&14)
    );
}

#[test]
fn reordering_siblings_cancels_an_armed_section_replacement() {
    let raw = "# 一季度\n账目一\n# 二季度\n账目二";
    let (mut rt, id) = scene(raw);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "账目");
    click(&mut rt, "kb-find-section-0");
    click(&mut rt, "kb-find-replace-0");
    rt.paste("已核对");
    settle(&mut rt);
    click(&mut rt, "kb-replace-all-0");
    assert!(rt.find("kb-replace-confirm-0").is_some());
    rt.update(|s, tx| s.kb_reorder_heading(0, false, tx));
    settle(&mut rt);
    let moved = "# 二季度\n账目二\n# 一季度\n账目一";
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        moved
    );
    assert!(rt.find("kb-replace-confirm-0").is_none());
    assert!(rt.accessibility_json().to_string().contains("范围失效"));
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .find
            .selected_block()
            .is_none()
    );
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
    assert!(rt.find("kb-replace-confirm-0").is_none());
}

#[test]
fn short_tags_wrap_together_without_changing_their_markdown() {
    let prefix = "地".repeat(36) + " ";
    let tag = "#线路/回归";
    let body = format!("开头。\n{prefix}{tag}\n");
    let (rt, id) = scene(&body);
    let doc = &rt.state.kb.tab_by_id(&id).unwrap().editor.doc;
    let key = crate::ui::kb::editor::block_text_key(0, &id, doc.blocks()[1].id);
    let [x, y, w, h] = element_rect(&rt, &key).unwrap();
    let end_of_first = rt.text_offset_at(&key, x + w - 1., y + 5.).unwrap();
    let second = rt.text_offset_at(&key, x + 1., y + h - 6.).unwrap();
    assert!(h > 36., "row: {x} {y} {w} {h}");
    assert!(
        end_of_first <= prefix.len(),
        "tag split at {end_of_first}, after {} on width={w}",
        prefix.len()
    );
    assert!(second <= prefix.len(), "tag starts inside word: {second}");
    assert_eq!(doc.body_markdown(), body);
}

#[test]
fn same_title_matches_show_their_own_parent_even_in_a_narrow_pane() {
    let raw = "草稿\n# 离线回归\n## **出门前**\n### 验收清单\n## 地铁里 🚇 ^station\n#### 验收清单\n# 验收清单\n";
    let (mut rt, id) = scene(raw);
    rt.update(|s, _| {
        s.kb.inspector.open = false;
        s.kb.left_open = false;
    });
    settle(&mut rt);
    press(&mut rt, Key::Command('f'));
    fill(&mut rt, "验收清单");
    click(&mut rt, "kb-find-list-0");
    let rows = rt.accessibility_json().to_string();
    assert!(rows.contains("验收清单 · 离线回归 / 出门前"));
    assert!(rows.contains("验收清单 · 离线回归 / 地铁里 🚇"));
    assert!(!rows.contains("第 7 行 验收清单 ·"));
    // Keep a laptop-sized window and narrow the editor with both sidebars.
    rt.update(|s, _| {
        s.kb.inspector.open = true;
        s.kb.left_open = true;
    });
    rt.set_viewport((968., 720.), 1.);
    settle(&mut rt);
    let rows = rt.accessibility_json().to_string();
    assert!(rows.contains("验收清单 · 出门前"));
    assert!(rows.contains("验收清单 · 地铁里 🚇"));
    assert!(rt.find("kb-find-beside-0-1").is_some());
    click(&mut rt, "kb-find-hit-0-1");
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.find.selected_block(), Some(5));
    assert_eq!(ed.current_raw_markdown(), raw);
}
