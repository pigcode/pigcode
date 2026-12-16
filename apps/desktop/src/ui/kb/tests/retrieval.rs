use super::*;
use crate::host_bridge::{BridgeEvent, KbSearchPurpose};
use std::fs;

fn settle(rt: &mut Runtime<DesktopState>) {
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}

fn open_search(rt: &mut Runtime<DesktopState>, query: &str) {
    rt.update(|s, tx| s.kb_open_quick_switcher(tx));
    settle(rt);
    rt.paste(query);
    settle(rt);
    assert!(poll_until(rt, Duration::from_secs(8), |s| {
        let qs = &s.kb.quick_switcher;
        qs.due.is_none() && qs.pending_hosts.is_empty() && !qs.totals.is_empty()
    }));
}

#[test]
fn property_pin_is_distinct_from_body_mentions_and_reopens_the_filter() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("原文.md"), "正文提到了小林。").unwrap();
    let (_profile, mut rt, _) = writing::live_note(
        root.path(),
        "任务.md",
        "---\nowner: 小林\n---\n核对离线恢复",
    );
    open_search(&mut rt, "小林");
    assert_eq!(rt.state.kb.quick_switcher.results[0].1.note.title, "原文");
    rt.click("kb-qs-field");
    settle(&mut rt);
    rt.click("kb-qs-field-owner");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .quick_switcher
        .results
        .len()
        == 1));
    let q = &rt.state.kb.quick_switcher;
    assert_eq!(q.results[0].1.note.title, "任务");
    assert_eq!(q.filter.value.text, "小林");
    assert!(q.query.text.is_empty());
    rt.click("kb-qs-pin");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .local
        .durable()));
    rt.click("kb-qs-field-remove");
    settle(&mut rt);
    assert!(rt.state.kb.quick_switcher.filter.field.is_none());
    rt.click("kb-qs-esc");
    settle(&mut rt);
    rt.click("kb-search-open-0");
    settle(&mut rt);
    assert_eq!(rt.state.kb.quick_switcher.filter.value.text, "小林");
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .quick_switcher
        .results
        .first()
        .is_some_and(|(_, h)| h.note.title == "任务")));
}

#[test]
fn a_question_reveals_the_indexed_block_in_the_other_pane() {
    let root = tempfile::tempdir().unwrap();
    let source = "---\ntags: [发布]\n---\n\n# 复核\n\n开头只是说明。\n\n## 外观\n\n在手机上切换到深色模式，再把系统文字调大一档。 ^font\n\n## 其他\n\n不能跳到这段。";
    fs::write(root.path().join("操作说明.md"), source).unwrap();
    let (_profile, mut rt, writer) =
        writing::live_note(root.path(), "编辑中的文件.md", "保留当前编辑页");
    open_search(&mut rt, "夜间模式把字放大后应该看什么");
    let hit = &rt.state.kb.quick_switcher.results[0].1;
    assert_eq!(hit.matched_anchor.as_deref(), Some("^font"));
    assert_eq!(hit.passage.as_ref().unwrap().headings, ["复核", "外观"]);
    rt.click("kb-qs-beside-0");
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some_and(|tab| tab.editor.reveal_mark.is_some())));
    let target = rt.state.kb.pane_active_tab(1).unwrap();
    let mark = target.editor.reveal_mark.unwrap().0;
    let block = target
        .editor
        .doc
        .blocks()
        .iter()
        .find(|b| b.id == mark)
        .unwrap();
    assert!(block.raw.contains("调大一档"));
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, writer);
    assert_eq!(
        fs::read_to_string(root.path().join("操作说明.md")).unwrap(),
        source
    );
}

#[test]
fn live_composer_can_select_an_older_paragraph_or_section_beyond_the_48_cached_notes() {
    let root = tempfile::tempdir().unwrap();
    for n in 0..66 {
        fs::write(root.path().join(format!("{n:03}.md")), "占位").unwrap();
    }
    fs::write(
        root.path().join("z-old.md"),
        "# 发布流程\n\n## 校验步骤\n\n查找 DEPLOY_CODE_V3 并确认。 ^deploy",
    )
    .unwrap();
    let (_profile, mut rt) = start_live_kb_runtime();
    let host = rt.state.local_host_id.clone().unwrap();
    rt.update(|s, _| {
        s.selected_host_id = host.0.clone();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host.clone(),
            params: KbRegisterParams {
                name: Some("旧资料".into()),
                description: None,
                root_path: root.path().display().to_string(),
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .kbs
        .iter()
        .any(|k| k.name == "旧资料")));
    rt.update(|s, tx| {
        s.selected_host_id = host.0.clone();
        s.selected_project_id = None;
        s.composer.edit.replace_text("请看@note:DEPLOY_CODE_V3");
        let now = Instant::now();
        assert!(s.kb_poll_mentions(tx, now));
        s.kb_poll_mentions(tx, now + Duration::from_millis(200));
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .composer
        .queried_kb_mentions
        .is_some()));
    let choices = rt.state.composer.filtered_candidates();
    for label in ["笔记", "段落", "章节"] {
        assert!(
            choices
                .iter()
                .any(|c| c.badge.as_deref() == Some(label) && c.description.contains("z-old.md")),
            "{choices:?}"
        );
    }
    let selected = choices
        .into_iter()
        .find(|c| c.badge.as_deref() == Some("段落"))
        .unwrap();
    rt.update(|s, _| {
        assert!(s.composer.apply_candidate(&selected.id));
        let pin = s.composer.pending_kb_mentions[0].wire();
        assert_eq!(pin.anchor.as_deref(), Some("^deploy"));
        assert_eq!(pin.value, "z-old.md");
        assert_eq!(pin.host_id, host);
        assert_eq!(s.composer.edit.text, "请看");
    });
    rt.update(|s, tx| {
        s.composer.edit.replace_text("@note:占位");
        let now = Instant::now();
        s.kb_poll_mentions(tx, now);
        s.kb_poll_mentions(tx, now + Duration::from_millis(200));
    });
    for size in [18, 36, 54, 66] {
        assert!(
            poll_until(&mut rt, Duration::from_secs(8), |s| {
                s.composer
                    .filtered_candidates()
                    .iter()
                    .filter(|c| c.badge.as_deref() == Some("笔记"))
                    .count()
                    == size
            }),
            "missing page ending at {size}"
        );
        if size < 66 {
            rt.update(|s, _| s.kb_load_mention_page());
        }
    }
    assert!(rt.state.kb_mention_status("note:占位").is_none());
    rt.update(|s, _| {
        let selected = s.composer.pending_kb_mentions[0].clone();
        s.kb_open_mention(&selected);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| {
        s.kb.focused_tab().is_some_and(|tab| {
            tab.rel_path == "z-old.md"
                && tab.editor.reveal_mark.is_some_and(|(id, _)| {
                    tab.editor
                        .doc
                        .block(id)
                        .is_some_and(|b| b.raw.ends_with("^deploy"))
                })
        })
    }));
}

#[test]
fn an_old_composer_page_cannot_replace_the_query_or_cross_a_scope_change() {
    let mut state = DesktopState::default();
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.attach_host_bridge(bridge);
    state.load_kb_workspace_scene_fixture(false);
    let library = state.kb.kbs[0].clone();
    state.kb.kbs[0].global_enabled = true;
    state.selected_host_id = library.host_id.0.clone();
    state.home_view = crate::state::HomeView::NewThread;
    state.selected_project_id = None;
    let mut tx = rune::Tx::default();
    let mut tickets = Vec::new();
    for text in ["@note:a", "@note:b"] {
        state.composer.edit.replace_text(text);
        let now = Instant::now();
        state.kb_poll_mentions(&mut tx, now);
        state.kb_poll_mentions(&mut tx, now + Duration::from_millis(200));
        while let Ok(cmd) = rx.try_recv() {
            if let BridgeCommand::KbSearch {
                purpose: KbSearchPurpose::Mention { generation },
                ..
            } = cmd
            {
                tickets.push(generation);
            }
        }
    }
    assert_eq!(tickets.len(), 2);
    for (i, generation) in tickets.into_iter().enumerate() {
        if i == 1 {
            state.kb.kbs[0].global_enabled = false;
            state.kb.kbs[0].mounted_projects.clear();
        }
        let _ = state.kb_apply_bridge_event(BridgeEvent::KbSearchLoaded {
            host_id: library.host_id.clone(),
            purpose: KbSearchPurpose::Mention { generation },
            result: Ok(pigcode_protocol::KbSearchResult {
                hits: vec![],
                total_count: 0,
                next_cursor: None,
            }),
        });
        assert!(state.composer.queried_kb_mentions.is_none());
    }
}
