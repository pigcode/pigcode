use super::*;
use pigcode_protocol::kb::{KbSortDirection, KbSortRule, KbViewLayout};
use std::fs;

#[test]
fn saved_board_without_group_field_pages_by_the_same_status_used_for_moves() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) =
        writing::live_note(dir.path(), "引言.md", "---\nstatus: doing\n---\n说明");
    rt.update(|s, _| {
        s.kb_open_data_view(None, 0);
        let id = s.kb.focused_tab().unwrap().id.clone();
        let dv = s.kb.tab_by_id_mut(&id).unwrap().data_view.as_mut().unwrap();
        dv.view.group_by = None;
        dv.view.layout = KbViewLayout::Board;
        dv.saved_definition = dv.view.clone();
        s.kb_data_view_requery(&id);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .focused_tab()
        .and_then(|t| t.data_view.as_ref())
        .is_some_and(|d| !d.loading && d.result.is_some())));
    let dv = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap();
    assert_eq!(
        dv.result.as_ref().unwrap().groups[0].key.as_deref(),
        Some("doing")
    );
    assert_eq!(dv.view, dv.saved_definition);
    assert!(dv.view.group_by.is_none());
}

#[test]
fn live_board_paints_a_bounded_window_and_finds_a_keyword_outside_it() {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..126 {
        let who = if n == 125 {
            "末页伙伴"
        } else {
            "其他人"
        };
        fs::write(
            dir.path().join(format!("发布-{n:03}.md")),
            format!("---\nowner: {who}\n---\n正文。"),
        )
        .unwrap();
    }
    let (_profile, mut rt, _) = writing::live_note(dir.path(), "引言.md", "说明");
    rt.update(|s, _| {
        s.kb_open_data_view(None, 0);
        let id = s.kb.focused_tab().unwrap().id.clone();
        let dv = s.kb.tab_by_id_mut(&id).unwrap().data_view.as_mut().unwrap();
        dv.view.group_by = Some("$folder".into());
        dv.view.sort = vec![KbSortRule {
            field: "$title".into(),
            dir: KbSortDirection::Asc,
        }];
        s.kb_data_view_set_layout(&id, KbViewLayout::Board);
    });
    let loaded = |s: &DesktopState| {
        s.kb.focused_tab()?
            .data_view
            .as_ref()?
            .result
            .as_ref()
            .map(|r| (r.total_count, r.groups[0].rows.len()))
    };
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| loaded(s)
        .is_some_and(|v| v.0 == 127)));
    rt.settle_all();
    rt.frame(0.);
    assert_eq!(loaded(&rt.state), Some((127, 36)));
    assert!(rt.find("kb-dv-board-open-p0-发布-000.md").is_some());
    assert!(rt.find("kb-dv-board-open-p0-发布-125.md").is_none());
    rt.update(|_, tx| tx.scroll_to_instant("kb-dv-board-list-p0-0", 0., 100_000.));
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| loaded(s)
        .is_some_and(|v| v.1 > 36)));
    rt.click("kb-dv-filter-btn-p0");
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
    rt.click("kb-dv-filter-text-input");
    rt.paste("末页伙伴");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| loaded(s)
        == Some((1, 1))));
    rt.settle_all();
    rt.frame(0.);
    assert!(rt.find("kb-dv-board-open-p0-发布-125.md").is_some());
    let tree = rt.accessibility_json().to_string();
    assert!(tree.contains("1 / 127"));
    assert!(!tree.contains("发布-000.md") || rt.find("kb-dv-board-open-p0-发布-000.md").is_none());
    rt.click("kb-dv-filter-clear");
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| loaded(s)
        == Some((127, 36))));
}

#[test]
#[ignore = "10,000 real notes and a live embedded host. Run separately from UI latency tests."]
fn timed_ten_thousand_card_board_in_the_native_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let example =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
    for rel in [
        ".pigcode-kb/manifest.json",
        ".pigcode-kb/views/release-board.json",
        ".pigcode-kb/types/task.json",
    ] {
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        fs::copy(example.join(rel), root.join(rel)).unwrap();
    }
    fs::create_dir(root.join("任务")).unwrap();
    for i in 0..10000 {
        let stage = ["todo", "doing", "done"][i % 3];
        let owner = if i == 9999 {
            "末页伙伴"
        } else {
            "发布组"
        };
        fs::write(
            root.join(format!("任务/发布-{i:05}.md")),
            format!(
                "---\ntype: task\nstatus: {stage}\nowner: {owner}\npriority: {i}\n---\n发布事项 {i}"
            ),
        )
        .unwrap();
    }
    let (_profile, mut rt) = start_live_kb_runtime();
    let register = Instant::now();
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: s.local_host_id.clone().unwrap(),
            params: KbRegisterParams {
                root_path: root.display().to_string(),
                name: Some("发布计划".into()),
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                description: None,
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(150), |s| s
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| s.kb.caches.get(id))
        .is_some_and(|c| c.note_summaries.len() == 10000
            && c.tree_loaded
            && !c.views.is_empty())));
    let bootstrap = register.elapsed();
    let started = Instant::now();
    rt.update(|s, _| s.kb_open_data_view(Some("release-board".into()), 0));
    let loaded = |s: &DesktopState| {
        s.kb.focused_tab()?
            .data_view
            .as_ref()?
            .result
            .as_ref()
            .map(|r| r.rows.len())
    };
    assert!(poll_until(&mut rt, Duration::from_secs(20), |s| loaded(s) == Some(36)));
    rt.settle_all();
    rt.frame(0.);
    assert!(rt.find("kb-dv-board-open-p0-任务/发布-00000.md").is_some());
    let initial = started.elapsed();
    let mut count = 36;
    while count < 10000 {
        rt.update(|_, tx| {
            for i in 0..3 {
                tx.scroll_to_instant(format!("kb-dv-board-list-p0-{i}"), 0., 1_000_000.);
            }
        });
        assert!(
            poll_until(&mut rt, Duration::from_secs(12), |s| loaded(s)
                .is_some_and(|n| n > count)),
            "loaded {count} rows"
        );
        count = loaded(&rt.state).unwrap();
    }
    let all = started.elapsed();
    assert_eq!(count, 10000);
    rt.click("kb-dv-filter-btn-p0");
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
    rt.click("kb-dv-filter-text-input");
    let changed = Instant::now();
    rt.paste("末页伙伴");
    assert!(poll_until(&mut rt, Duration::from_secs(20), |s| loaded(s) == Some(1)));
    rt.frame(0.);
    rt.settle_all();
    rt.frame(0.);
    assert!(rt.find("kb-dv-board-open-p0-任务/发布-09999.md").is_some());
    println!(
        "NATIVE_BOARD rows={count} bootstrap_ms={} first_ms={} full_ms={} filter_ms={}",
        bootstrap.as_millis(),
        initial.as_millis(),
        all.as_millis(),
        changed.elapsed().as_millis()
    );
}
