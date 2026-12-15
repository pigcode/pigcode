//! The ordinary IME benchmark measures a single commit. Native keyboard
//! bursts route several text events before a single display update.
use super::*;

#[test]
#[ignore = "同帧多次按键，单独用 Release 运行"]
fn kb_keyboard_burst_benchmark() {
    let source = (1..=5000)
        .map(|i| format!("## 章节 {i:04}\n核对第 {i} 组的发布内容，记录验证结果。"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut rt, id) = panels(&source);
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    let doc = &rt.state.kb.focused_tab().unwrap().editor.doc;
    let index = 5001;
    let block = &doc.blocks()[index];
    let bid = block.id;
    let start = block.raw.clone();
    let mut expected = start.clone();
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("核对");
    settle(&mut rt);
    rt.update(|s, tx| {
        s.kb_editor_focus_block_from_doc(0, &id, bid, start.len(), start.len(), tx);
        tx.scroll_key_to(block_row_key(0, &id, bid), 60.);
    });
    settle(&mut rt);
    assert!(rt.find("kb-outline-filter").is_some() && rt.find("kb-section-tags").is_some());
    assert!(rt.find("kb-find-counter-0").is_some());
    let mut times = Vec::with_capacity(120);
    let mut commits = Vec::with_capacity(120);
    let mut cpu = Vec::with_capacity(120);
    let mut nodes = Vec::with_capacity(120);
    for n in 0..120 {
        let batch = format!("w{n:03}stuv");
        let previous = rt.stats.commits;
        let mark = rune::thread_cpu_mark();
        let now = Instant::now();
        for ch in batch.chars() {
            rt.key(KeyEvent {
                key: Key::Text(ch.into()),
                mods: Mods::default(),
            });
        }
        rt.frame(0.);
        times.push(now.elapsed().as_micros());
        cpu.push(super::super::input_bench::cpu_micros(mark));
        commits.push(rt.stats.commits - previous);
        nodes.push(rt.stats.layout_nodes);
        expected.push_str(&batch);
    }
    let editor = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(editor.active_edit.text, expected);
    assert_eq!(editor.doc.undo_len(), 960);
    assert_eq!(editor.find.query.text, "核对");
    assert_eq!(
        editor.current_raw_markdown(),
        source.replacen(&start, &expected, 1)
    );
    println!(
        "[KB-RUNE] {}",
        serde_json::json!({
            "phase":"连续按键","block":index,"n":times.len(),"keysPerFrame":8,
            "frameUs":times,"commits":commits,"layoutNodes":nodes,"cpuUs":cpu,
        })
    );
}
