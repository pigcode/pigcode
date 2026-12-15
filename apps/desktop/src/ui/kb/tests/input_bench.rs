//! Run in isolation with --release --ignored --nocapture. No disk I/O,
//! extra worker threads or hard-coded machine speed in the timed section.
use super::*;

// Read the thread clock outside the wall-time interval, keeping elapsed
// time (and any scheduling delays) as the primary measurement. Unsupported
// clocks give a null for this input, never an artificial zero.
pub(super) fn cpu_micros(mark: Option<rune::ThreadCpuMark>) -> Option<u64> {
    mark.and_then(rune::thread_cpu_since)
        .map(|ns| (ns / 1000.) as u64)
}

fn note() -> String {
    let mut lines = Vec::with_capacity(10_000);
    for section in 1..=200 {
        lines.push(format!("## 第 {section:03} 节 · 发布前的最后核对"));
        lines.push(String::new());
        for n in 1..=24 {
            lines.push(match n {
                1 => format!("- [ ] 确认版本 {section} 的上线日期和负责人"),
                2 => format!("在 [[第 {section} 次发布]] 中查看 **离线验证** 与多设备同步记录 🚀"),
                _ => format!(
                    "记录 {section:03}-{n:02}　打开一篇最近访问的笔记，再次核对正文、标题和时间。"
                ),
            });
            lines.push(String::new());
        }
    }
    assert_eq!(lines.len(), 10_000);
    lines.join("\n")
}

/// Includes input dispatch, live preview, document update and one Rune
/// frame. Verify all text both in the live block and after host persistence.
#[test]
#[ignore = "万行笔记输入性能基准，单独执行"]
fn kb_long_input_release_benchmark() {
    let root = tempfile::tempdir().unwrap();
    let source = note();
    let name = "协作记录.md";
    let (_profile, mut rt, id) = super::writing::live_note(root.path(), name, &source);
    rt.set_viewport((1240., 792.), 1.);
    rt.update(|s, _| s.kb.inspector.open = false);
    let doc = &rt.state.kb.focused_tab().unwrap().editor.doc;
    let index = doc
        .blocks()
        .iter()
        .position(|b| b.raw.starts_with("记录 100-12"))
        .unwrap();
    let block = doc.block_by_index(index).unwrap();
    let bid = block.id;
    let raw = block.raw.clone();
    let mut next = raw.clone();
    for phase in ["正文", "同时查找"] {
        if phase == "同时查找" {
            rt.update(|s, tx| {
                assert!(s.kb_open_find(0, tx));
            });
            rt.frame(0.);
            rt.settle_all();
            rt.paste("核对");
            rt.frame(0.);
            rt.settle_all();
            assert_eq!(
                rt.state.kb.focused_tab().unwrap().editor.find.query.text,
                "核对"
            );
        }
        rt.update(|s, tx| {
            s.kb_editor_focus_block_from_doc(0, &id, bid, next.len(), next.len(), tx);
            tx.scroll_key_to(format!("kb-p0-{id}-row-{}", bid.0), 60.);
        });
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.);
        assert!(
            rt.state
                .kb
                .focused_tab()
                .unwrap()
                .editor
                .visible_block_range
                .contains(&index)
        );
        let mut cpu_us = Vec::with_capacity(120);
        let mut input_us = Vec::new();
        let mut frame_us = Vec::new();
        for _ in 0..120 {
            let mark = rune::thread_cpu_mark();
            let start = Instant::now();
            rt.ime(rune::Ime::Commit("字".into()));
            let input = start.elapsed().as_micros();
            rt.frame(0.);
            frame_us.push(start.elapsed().as_micros());
            cpu_us.push(cpu_micros(mark));
            input_us.push(input);
            next.push('字');
        }
        let tab = rt.state.kb.focused_tab().unwrap();
        assert_eq!(tab.editor.doc.block(bid).unwrap().raw, next);
        assert_eq!(
            tab.editor.current_raw_markdown(),
            source.replacen(&raw, &next, 1)
        );
        println!(
            "[KB-RUNE] {}",
            serde_json::json!({"phase":phase,"block":index,"n":frame_us.len(),
            "inputUs":input_us,"frameUs":frame_us,"cpuUs":cpu_us})
        );
    }
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(12), |s| s
        .kb
        .focused_tab()
        .is_some_and(|tab| !tab.dirty)));
    assert!(
        std::fs::read_to_string(root.path().join(name)).unwrap() == source.replacen(&raw, &next, 1)
    );
}

mod sustained;
