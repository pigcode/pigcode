use super::*;
use std::{fs, path::Path};

type Desk = Runtime<DesktopState>;
fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}
fn until(rt: &mut Desk, key: &str) {
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        settle(rt);
        if rt.find(key).is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing {key}: {:?}",
            rt.state.toast_message
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn live(profile: &Path) -> Desk {
    let root = profile.join("资料");
    fs::create_dir_all(root.join("手册")).unwrap();
    fs::write(root.join("手册/离线恢复.md"),"---\nversion: v3\n---\n\n# 同步\n\n## 离线编辑\n\n离线草稿会在重连原主机后自动同步。 ^sync\n\n## 其他\n\n无关段落").unwrap();
    let mut rt = live_kb_runtime_at(profile);
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: s.local_host_id.clone().unwrap(),
            params: KbRegisterParams {
                root_path: root.display().to_string(),
                name: Some("资料".into()),
                description: None,
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        });
    });
    until(&mut rt, "kb-home-ask-0");
    rt
}

#[test]
fn ask_opens_from_home_and_search_and_requires_opt_in_before_downloading() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = live(tmp.path());
    rt.click("kb-home-ask-0");
    settle(&mut rt);
    assert!(rt.find("kb-ask-input").is_some());
    rt.click("kb-ask-close");
    settle(&mut rt);
    rt.update(|s, tx| s.kb_open_quick_switcher(tx));
    settle(&mut rt);
    rt.paste("离线草稿何时同步？");
    settle(&mut rt);
    rt.click("kb-qs-ask");
    settle(&mut rt);
    rt.click("kb-ask-find");
    until(&mut rt, "kb-ask-open-1");
    assert!(rt.find("kb-ask-generate").is_none());
    assert!(
        serde_json::to_string(&rt.accessibility_json())
            .unwrap()
            .contains("离线草稿何时同步")
    );
    if rt.find("kb-ask-install").is_some() {
        rt.click("kb-ask-install");
        settle(&mut rt);
        assert!(rt.find("kb-ask-install-cancel").is_some());
        rt.click("kb-ask-install-cancel");
        settle(&mut rt);
    }
    assert!(!tmp.path().join("kb-ask").exists());
    rt.click("kb-ask-open-1");
    until(&mut rt, "kb-ask-return");
    let target = rt.state.kb.pane_active_tab(1).expect("right pane");
    let bid = target.editor.reveal_mark.unwrap().0;
    assert!(
        target
            .editor
            .doc
            .block(bid)
            .unwrap()
            .raw
            .contains("重连原主机")
    );
    rt.click("kb-ask-return");
    settle(&mut rt);
    assert!(rt.find("kb-ask-source-1").is_some());
    rt.click("kb-ask-close");
    settle(&mut rt);
    assert!(!rt.state.kb.ask.open);
}

#[test]
fn folder_scope_survives_an_empty_summary_cache() {
    let mut s = DesktopState::default();
    crate::scene_kb_ask(&mut s);
    let cache =
        s.kb.caches
            .get_mut(s.kb.active_kb_id.as_ref().unwrap())
            .unwrap();
    cache.tree_loaded = true;
    cache.note_summaries.clear();
    cache.expanded_folders.clear();
    let mut rt = Desk::new(s, view, (960., 620.), Env::new(true, 1.));
    settle(&mut rt);
    rt.click("kb-ask-range");
    settle(&mut rt);
    let tree = serde_json::to_string(&rt.accessibility_json()).unwrap();
    assert!(tree.contains("目录 · adr") && tree.contains("目录 · guides"));
}

#[test]
fn selection_changes_drop_the_answer_and_narrow_windows_allow_cancellation() {
    for (w, h) in [(960., 620.), (1360., 860.), (1600., 900.)] {
        let mut s = DesktopState::default();
        crate::scene_kb_ask(&mut s);
        let mut rt = Desk::new(s, view, (w, h), Env::new(true, 1.));
        settle(&mut rt);
        assert!(rt.find("kb-ask-cite-1").is_some());
        rt.click("kb-ask-check-1");
        settle(&mut rt);
        assert!(rt.find("kb-ask-answer").is_none());
        rt.click("kb-ask-check-2");
        settle(&mut rt);
        assert!(rt.find("kb-ask-generate").is_none());
        rt.click("kb-ask-range");
        settle(&mut rt);
        assert!(rt.find("kb-ask-range-0").is_some());
        rt.click("kb-ask-range-0");
        settle(&mut rt);
        rt.click("kb-ask-close");
        settle(&mut rt);
        assert!(rt.find("kb-ask-panel").is_none());
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "requires an explicitly prepared, isolated local model profile"]
fn desktop_question_to_verified_citation_with_real_model() {
    let tmp = tempfile::tempdir().unwrap();
    let package = "kb-ask/qwen3-4b-2507-b13369";
    let origin = std::path::PathBuf::from(std::env::var_os("PIGCODE_ASK_TEST_PROFILE").unwrap())
        .join(package);
    let root = tmp.path().join(package);
    fs::create_dir_all(root.join("bin")).unwrap();
    for f in fs::read_dir(origin.join("bin")).unwrap() {
        let f = f.unwrap();
        fs::copy(f.path(), root.join("bin").join(f.file_name())).unwrap();
    }
    fs::hard_link(origin.join("model.gguf"), root.join("model.gguf")).unwrap();
    let mut rt = live(tmp.path());
    rt.click("kb-home-ask-0");
    settle(&mut rt);
    rt.paste("离线草稿何时同步？");
    settle(&mut rt);
    rt.click("kb-ask-find");
    until(&mut rt, "kb-ask-generate");
    rt.click("kb-ask-generate");
    until(&mut rt, "kb-ask-cite-1");
    assert!(
        serde_json::to_string(&rt.accessibility_json())
            .unwrap()
            .contains("重连原主机")
    );
    rt.click("kb-ask-cite-1");
    until(&mut rt, "kb-ask-return");
    assert!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .reveal_mark
            .is_some()
    );
    rt.click("kb-ask-return");
    settle(&mut rt);
    assert!(rt.find("kb-ask-answer").is_some());
}
