//! Fixed arrival times keep queueing visible instead of postponing all
//! subsequent inputs after a slow frame. The 16 s run spans the startup
//! quota warm-up's CPU-only timeout. Keep the unpaced benchmark separate.
mod clock;
use super::*;

#[test]
#[ignore = "持续写作压力测试，单独用 Release 运行"]
fn kb_sustained_input_benchmark() {
    measure(120);
}

#[test]
#[ignore = "持续一分钟以上的万行输入，单独用 Release 运行"]
fn kb_endurance_input_benchmark() {
    measure(480);
}

fn measure(count: usize) {
    const HZ: u64 = 15;
    let root = tempfile::tempdir().unwrap();
    let source = note();
    let name = "持续写作.md";
    let (_profile, mut rt, id) = super::super::writing::live_note(root.path(), name, &source);
    rt.set_viewport((1240., 792.), 1.);
    rt.update(|s, _| s.kb.inspector.open = false);
    let doc = &rt.state.kb.focused_tab().unwrap().editor.doc;
    let index = doc
        .blocks()
        .iter()
        .position(|b| b.raw.starts_with("记录 100-12"))
        .unwrap();
    let bid = doc.blocks()[index].id;
    let raw = doc.blocks()[index].raw.clone();
    let mut next = raw.clone();
    let timer = clock::InputClock::new();
    let mut measurements = Vec::new();
    for phase in ["先写", "续写"] {
        if phase == "续写" {
            rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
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
        let mut frame = Vec::with_capacity(count);
        let mut cpu = Vec::with_capacity(count);
        let mut ready = Vec::with_capacity(count);
        let mut response = Vec::with_capacity(count);
        let epoch = Instant::now();
        for i in 0..count as u64 {
            let due = epoch + Duration::from_nanos(i * 1_000_000_000 / HZ);
            timer.wait(due);
            let mark = rune::thread_cpu_mark();
            let start = Instant::now();
            rt.ime(rune::Ime::Commit("字".into()));
            rt.frame(0.);
            let end = Instant::now();
            cpu.push(cpu_micros(mark));
            ready.push(start.saturating_duration_since(due).as_micros());
            frame.push((end - start).as_micros());
            response.push((end - due).as_micros());
            next.push('字');
        }
        let tab = rt.state.kb.focused_tab().unwrap();
        assert_eq!(tab.editor.doc.block(bid).unwrap().raw, next);
        assert_eq!(
            tab.editor.current_raw_markdown(),
            source.replacen(&raw, &next, 1)
        );
        measurements.push(serde_json::json!({
            "phase":phase,"block":index,"rate":HZ,"n":frame.len(),"pacing":timer.name(),
            "frameUs":frame,"readyUs":ready,"responseUs":response,"cpuUs":cpu,
        }));
    }
    for row in measurements {
        println!("[KB-RUNE] {row}");
    }
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(12), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| !t.dirty)));
    assert!(
        std::fs::read_to_string(root.path().join(name)).unwrap() == source.replacen(&raw, &next, 1)
    );
}
