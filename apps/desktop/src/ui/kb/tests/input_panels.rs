//! Repeatable CPU stress case for editing with both sidebars expanded.
//! The normal input benchmark separately covers persistence through a live host.
use super::*;

#[test]
#[ignore = "千标签、五千章节的万行输入压力测试，单独运行"]
fn kb_expanded_sidebar_input_benchmark() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb.active_pane = 0;
    state.kb.inspector.open = true;
    state.kb.inspector.tab = KbInspectorTab::Outline;
    state.kb.sidebar_tags_open = true;
    let library = state.kb.active_kb_id.clone().unwrap();
    let cache = state.kb.caches.get_mut(&library).unwrap();
    let template = cache.note_summaries[0].clone();
    cache.note_summaries = (0..1000)
        .map(|number| {
            let mut note = template.clone();
            note.rel_path = format!("notes/{number:04}.md");
            note.tags = vec![format!("检查/{number:04}")];
            note
        })
        .collect();
    cache.tag_counts = crate::ui::kb::left_pane::count_tags(&cache.note_summaries);

    let id = state.kb.focused_tab().unwrap().id.clone();
    let source = (1..=5000)
        .map(|section| format!("## 章节 {section:04}\n核对版本记录和文字。"))
        .collect::<Vec<_>>()
        .join("\n");
    let editor = &mut state.kb.tab_by_id_mut(&id).unwrap().editor;
    editor.reload_markdown(&source);
    let index = 5001;
    let block = &editor.doc.blocks()[index];
    let (bid, mut expected) = (block.id, block.raw.clone());
    let mut rt = Runtime::new(state, view, (1472., 854.), Env::new(false, 1.));
    rt.frame(0.);
    rt.update(|s, tx| {
        s.kb_editor_focus_block_from_doc(0, &id, bid, expected.len(), expected.len(), tx);
        tx.scroll_key_to(crate::ui::kb::editor::block_row_key(0, &id, bid), 60.);
    });
    rt.frame(0.);
    rt.settle_all();
    rt.frame(0.);
    assert!(rt.find("kb-outline-filter").is_some());
    assert!(rt.find("kb-section-tags").is_some());
    let mut frames = Vec::with_capacity(120);
    let mut cpu = Vec::with_capacity(120);
    let mut nodes = Vec::with_capacity(120);
    for _ in 0..120 {
        let mark = rune::thread_cpu_mark();
        let start = Instant::now();
        rt.ime(rune::Ime::Commit("字".into()));
        rt.frame(0.);
        frames.push(start.elapsed().as_micros());
        cpu.push(super::input_bench::cpu_micros(mark));
        nodes.push(rt.stats.layout_nodes);
        expected.push('字');
    }
    let editor = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(editor.doc.block(bid).unwrap().raw, expected);
    assert_eq!(
        editor.current_raw_markdown(),
        source.replacen(
            "## 章节 2501\n核对版本记录和文字。",
            &format!("## 章节 2501\n{expected}"),
            1
        )
    );
    println!(
        "[KB-RUNE] {}",
        serde_json::json!({
            "phase":"展开标签与大纲","block":index,"n":frames.len(),"frameUs":frames,"layoutNodes":nodes,"cpuUs":cpu
        })
    );
}
