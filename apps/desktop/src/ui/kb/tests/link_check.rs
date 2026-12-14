use super::*;

fn render(rt: &mut Runtime<DesktopState>) {
    rt.frame(0.);
    rt.frame(0.08);
    rt.settle_all();
    rt.frame(0.);
}

#[test]
fn link_check_is_read_only_groups_repeats_and_leads_back_to_the_source() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for folder in ["课程", "研讨"] {
        std::fs::create_dir(dir.join(folder)).unwrap();
        std::fs::write(dir.join(folder).join("记录.md"), "稍后整理。").unwrap();
    }
    std::fs::write(dir.join("起点.md"), "[[原文]]").unwrap();
    let body = format!(
        "{}最后请看 [[缺少的附录]]，也可以查阅 [[缺少的附录|附录]]。\n",
        "这是引言。\n\n".repeat(100)
    );
    let (_profile, mut rt, id) = writing::live_note(dir, "原文.md", &body);
    let wait = Duration::from_secs(10);
    assert!(poll_until(&mut rt, wait, |s| s
        .kb
        .active_kb_id
        .as_ref()
        .is_some_and(|id| s.kb.caches[id].note_summaries.len() == 4)));
    render(&mut rt);
    assert!(rt.find("kb-section-link-check").is_some());
    rt.click("kb-section-link-check");
    let start = Instant::now();
    while rt.find("kb-check-item-p0-0").is_none() && start.elapsed() < wait {
        rt.update(|s, _| {
            s.poll_runtime();
        });
        rt.frame(0.);
        std::thread::sleep(Duration::from_millis(20));
    }
    render(&mut rt);
    assert!(rt.find("kb-check-item-p0-0").is_some());
    assert!(rt.find("kb-check-item-p0-1").is_none());
    for key in ["unlinked", "names"] {
        rt.click(&format!("kb-check-{key}-p0"));
        render(&mut rt);
        assert!(rt.find("kb-check-item-p0-1").is_some());
        assert!(rt.find("kb-check-item-p0-2").is_none());
    }
    rt.click("kb-check-missing-p0");
    render(&mut rt);
    rt.click("kb-check-item-p0-0");
    render(&mut rt);
    let t = rt.state.kb.focused_tab().unwrap();
    assert_eq!(t.id, id);
    assert!(!t.dirty);
    assert!(
        t.editor.scroll_y_cell.get() > 1300.,
        "should reveal the link, not just the file"
    );
    assert_eq!(std::fs::read_to_string(dir.join("原文.md")).unwrap(), body);
    assert!(!dir.join("缺少的附录.md").exists());
    rt.click("kb-nav-back-p0");
    render(&mut rt);
    assert!(rt.find("kb-check-item-p0-0").is_some());
    rt.click("kb-check-beside-p0-0");
    assert!(poll_until(&mut rt, wait, |s| s
        .kb
        .pane_active_tab(1)
        .is_some_and(|t| t.rel_path == "原文.md")));
    render(&mut rt);
    assert!(rt.find("kb-check-item-p0-0").is_some());
    assert!(!dir.join("缺少的附录.md").exists());
}
