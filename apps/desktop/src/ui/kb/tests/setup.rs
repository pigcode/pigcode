use super::*;
use std::fs;
type Desk = Runtime<DesktopState>;
fn tick(rt: &mut Desk) {
    rt.update(|s, tx| {
        s.poll_runtime();
        s.kb_poll_write_deadlines(tx);
    });
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}
fn click(rt: &mut Desk, key: &str) {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        tick(rt);
        if rt.find(key).is_some() {
            break;
        }
        assert!(
            Instant::now() < until,
            "missing {key}: {:?}",
            rt.state.toast_message
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    rt.click(key);
    tick(rt);
}

#[test]
fn sample_first_run_can_be_cancelled_then_opens_the_guide_and_board() {
    let (tmp, mut rt) = start_live_kb_runtime();
    rt.update(|s, _| s.open_kb_workspace());
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s
        .kb
        .registry_loaded));
    click(&mut rt, "kb-try-example");
    click(&mut rt, "kb-setup-cancel");
    assert!(rt.state.kb.kbs.is_empty());
    assert!(!tmp.path().join("knowledge-bases/小团队发布手册").exists());
    click(&mut rt, "kb-try-example");
    click(&mut rt, "kb-setup-confirm");
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tabs
        .iter()
        .any(|n| n.rel_path == "从这里开始.md")));
    let kb = rt.state.kb.active_kb().unwrap();
    assert!(kb.global_enabled);
    assert_eq!(kb.note_count, 6);
    let root = std::path::Path::new(kb.root_path.as_ref().unwrap());
    assert!(root.join(".pigcode-kb/views/release-board.json").is_file());
}

#[test]
fn opening_a_project_docs_folder_is_explicit_and_does_not_create_a_manifest() {
    use pigcode_host::storage::{NewProject, StorageHandle};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("project");
    let docs = dir.join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("README.md"), "# 接入手册\n\n联调方式").unwrap();
    let project = tokio::runtime::Runtime::new().unwrap().block_on(async {
        StorageHandle::open(tmp.path().join("pigcode.db"))
            .unwrap()
            .create_project(NewProject {
                id: None,
                name: "通讯录".into(),
                root_path: dir.display().to_string(),
                created_at: None,
            })
            .await
            .unwrap()
    });
    let mut rt = live_kb_runtime_at(tmp.path());
    rt.update(|s, _| s.open_kb_workspace());
    click(&mut rt, "kb-try-docs");
    click(&mut rt, "kb-setup-confirm");
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tabs
        .iter()
        .any(|n| n.rel_path == "README.md")));
    let k = rt.state.kb.active_kb().unwrap();
    assert_eq!(k.mounted_projects[0].project_id, project.id);
    assert!(!k.global_enabled);
    assert!(!docs.join(".pigcode-kb").exists());
    assert_eq!(
        fs::read_to_string(docs.join("README.md")).unwrap(),
        "# 接入手册\n\n联调方式"
    );
}

#[test]
fn removal_explains_what_will_not_travel_with_a_folder() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb_open_unregister_modal(s.kb.active_kb_id.clone().unwrap());
    let mut rt = Runtime::new(s, view, (960., 620.), Env::new(true, 1.));
    tick(&mut rt);
    let tree = rt.accessibility_json().to_string();
    for label in [
        "复核记录",
        "问题案例",
        "版本历史",
        "书签",
        "回收站",
        ".pigcode-kb",
        "手机草稿",
    ] {
        assert!(tree.contains(label), "missing {label}");
    }
}
