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
