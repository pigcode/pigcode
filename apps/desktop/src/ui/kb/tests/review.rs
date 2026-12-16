//! Native Rune actions against the embedded host. Only temporary fixtures are used.
use super::*;
use pigcode_host::storage::{NewProject, StorageHandle};
use std::fs;

type Desk = Runtime<DesktopState>;
const NOTE: &str = "手册/离线同步.md";
const SOURCE: &str = "# 离线同步\n\n双方修改都保留，断网重连后核对。\n";
fn settle(rt: &mut Desk) {
    rt.update(|s, tx| {
        s.poll_runtime();
        s.kb_poll_write_deadlines(tx);
    });
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}
fn until(rt: &mut Desk, key: &str) {
    let deadline = Instant::now() + Duration::from_secs(14);
    loop {
        settle(rt);
        if rt.find(key).is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing {key} {:?}",
            rt.state.toast_message
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn click(rt: &mut Desk, key: &str) {
    until(rt, key);
    rt.click(key);
    settle(rt);
}
fn enter(rt: &mut Desk, key: &str, input: &str) {
    click(rt, key);
    rt.paste(input);
    settle(rt);
}
fn live() -> (tempfile::TempDir, Desk) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("资料");
    fs::create_dir_all(root.join("手册")).unwrap();
    fs::write(root.join(NOTE), SOURCE).unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/sync.rs"), "a").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = StorageHandle::open(tmp.path().join("pigcode.db")).unwrap();
        store
            .create_project(NewProject {
                id: None,
                root_path: tmp.path().display().to_string(),
                name: "同步客户端".into(),
                created_at: None,
            })
            .await
            .unwrap();
    });
    let mut rt = live_kb_runtime_at(tmp.path());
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
    (tmp, rt)
}
fn a11y(rt: &mut Desk) -> String {
    serde_json::to_string(&rt.accessibility_json()).unwrap()
}

fn bind(rt: &mut Desk) {
    click(rt, "kb-home-review-0");
    click(rt, "kb-review-add");
    enter(rt, "kb-review-note-query", "离线同步");
    click(rt, "kb-review-notes");
    click(rt, "kb-review-note-0");
    enter(rt, "kb-review-version", "v2.4");
    enter(rt, "kb-review-evidence", "两端断网复测");
    enter(rt, "kb-review-paths", "src/sync.rs");
    click(rt, "kb-review-verify");
    until(rt, "kb-review-link-0");
}

#[test]
fn bind_then_inspect_and_unlink_without_changing_a_byte() {
    let (tmp, mut rt) = live();
    bind(&mut rt);
    assert!(a11y(&mut rt).contains("v2.4"));
    click(&mut rt, "kb-review-link-0");
    until(&mut rt, "kb-review-open");
    assert!(a11y(&mut rt).contains("两端断网复测"));
    click(&mut rt, "kb-review-open");
    until(&mut rt, "kb-review-return");
    assert!(rt.state.kb.tabs.iter().any(|t| t.rel_path == NOTE));
    click(&mut rt, "kb-review-return");
    click(&mut rt, "kb-review-remove");
    click(&mut rt, "kb-review-confirm");
    until(&mut rt, "kb-review-empty");
    assert_eq!(
        fs::read_to_string(tmp.path().join("资料").join(NOTE)).unwrap(),
        SOURCE
    );
}
#[test]
fn no_result_is_reported_only_after_confirm_then_resolved_reopened_and_cleared() {
    let (_tmp, mut rt) = live();
    rt.update(|s, tx| s.kb_open_quick_switcher(tx));
    settle(&mut rt);
    rt.paste("不可保存的私密搜索词");
    click(&mut rt, "kb-review-no-result");
    assert!(!a11y(&mut rt).contains("不可保存的私密搜索词"));
    click(&mut rt, "kb-review-submit-case");
    until(&mut rt, "kb-review-resolve-0");
    // Start a live list refresh and click before its reply is consumed.
    rt.update(|s, _| {
        let kb = s.kb.active_kb().unwrap().clone();
        s.kb_refresh_review_queue(&kb.host_id, &kb.id);
    });
    rt.click("kb-review-resolve-0");
    settle(&mut rt);
    click(&mut rt, "kb-review-reopen-0");
    until(&mut rt, "kb-review-resolve-0");
    click(&mut rt, "kb-review-clear");
    click(&mut rt, "kb-review-confirm");
    until(&mut rt, "kb-review-no-cases");
}

#[test]
fn compact_dark_and_wide_reviews_are_named_and_destructive_actions_require_confirmation() {
    for (w, h, dark) in [(960., 620., true), (1360., 860., false)] {
        let mut s = DesktopState::default();
        if dark {
            crate::ui::kb::review::scene::dark(&mut s)
        } else {
            crate::ui::kb::review::scene::detail(&mut s)
        }
        let mut rt = Desk::new(s, view, (w, h), Env::new(true, 1.));
        settle(&mut rt);
        let tree = rt.accessibility_json();
        let mut blank = Vec::new();
        collect_nameless_controls(&tree, &mut blank);
        assert!(blank.is_empty(), "{blank:?}");
        let a = tree.to_string();
        assert!(
            a.contains("确认仍有效")
                && a.contains("crates/sync/src/reconnect.rs")
                && a.contains("v2.4")
        );
        click(&mut rt, "kb-review-remove");
        assert!(rt.find("kb-review-confirm").is_some() && rt.find("kb-review-verify").is_none());
        click(&mut rt, "kb-review-cancel");
        assert!(rt.find("kb-review-verify").is_some());
        click(&mut rt, "kb-review-back");
        assert!(rt.find("kb-review-panel").is_some());
    }
}
#[test]
fn an_ask_case_never_prefills_user_text_and_cancel_returns_to_the_question() {
    let (_tmp, mut rt) = live();
    click(&mut rt, "kb-home-ask-0");
    enter(&mut rt, "kb-ask-input", "断网重连后需要核对什么？");
    click(&mut rt, "kb-ask-find");
    click(&mut rt, "kb-ask-report");
    until(&mut rt, "kb-review-label");
    click(&mut rt, "kb-review-close");
    assert!(rt.find("kb-ask-open-1").is_some());
    assert!(a11y(&mut rt).contains("断网重连后需要核对什么"));
}

#[test]
fn choosing_a_note_does_not_infer_its_project_from_an_unrelated_badge() {
    let mut s = DesktopState::default();
    crate::ui::kb::review::scene::queue(&mut s);
    let kb = s.kb.active_kb().unwrap().clone();
    s.projects.push(crate::state::ProjectUiItem {
        id: "other".into(),
        host_id: kb.host_id.0.clone(),
        name: "另一个项目".into(),
        root_path: None,
        is_git: true,
        default_branch: None,
    });
    s.kb_review_start(kb.id, None, Some("other-note".into()));
    let mut rt = Desk::new(s, view, (960., 620.), Env::new(true, 1.));
    settle(&mut rt);
    assert!(a11y(&mut rt).contains("请先选择要关联的项目"));
    click(&mut rt, "kb-review-project");
    let labels = a11y(&mut rt);
    assert!(labels.contains("另一个项目") && labels.contains("2 待复核"));
}

#[test]
fn visible_queue_reflects_another_clients_feedback_without_reopening() {
    use crate::host_bridge::kb_review::ReviewCommand;
    use pigcode_protocol::kb::{
        KbReviewCaseAction, KbReviewCaseParams, KbReviewCategory, KbReviewScope,
    };
    let (_tmp, mut rt) = live();
    click(&mut rt, "kb-home-review-0");
    until(&mut rt, "kb-review-empty");
    click(&mut rt, "kb-review-cases");
    until(&mut rt, "kb-review-no-cases");
    rt.update(|s, _| {
        let kb = s.kb.active_kb().unwrap();
        let scope = KbReviewScope {
            kb_id: kb.id.clone(),
            host_id: kb.host_id.clone(),
            project_id: s
                .projects
                .iter()
                .find(|p| p.name == "同步客户端")
                .map(|p| pigcode_protocol::ProjectId(p.id.clone())),
        };
        assert!(scope.project_id.is_some());
        let request = ReviewCommand::Case(KbReviewCaseParams {
            scope,
            action: KbReviewCaseAction::Create,
            id: Some(uuid::Uuid::new_v4().to_string()),
            token: None,
            kind: Some(KbReviewCategory::Outdated),
            label: Some("另一端提交的案例".into()),
            target: None,
            confirm: true,
        });
        s.send_bridge(BridgeCommand::KbReview {
            host_id: kb.host_id.clone(),
            ticket: uuid::Uuid::new_v4(),
            request: Box::new(request),
        });
    });
    until(&mut rt, "kb-review-resolve-0");
    assert!(a11y(&mut rt).contains("另一端提交的案例"));
}

#[test]
fn a_new_change_while_reviewing_requires_a_fresh_confirmation_and_preserves_the_form() {
    let (tmp, mut rt) = live();
    bind(&mut rt);
    click(&mut rt, "kb-review-link-0");
    until(&mut rt, "kb-review-open");
    enter(&mut rt, "kb-review-evidence", "，再查离线记录");
    let kb = rt.state.kb.active_kb().unwrap();
    let id = kb.id.clone();
    let project = rt
        .state
        .projects
        .iter()
        .find(|p| p.name == "同步客户端")
        .unwrap()
        .id
        .clone();
    // A second writer advances the token before the first device is notified.
    let mut index = pigcode_kb::KbEngine::open(
        tmp.path().join("资料"),
        tmp.path().join("kb").join(id.0),
        "资料",
    )
    .unwrap();
    assert_eq!(
        index
            .record_run_changes(&project, "next", &["src/sync.rs".into()])
            .unwrap(),
        1
    );
    click(&mut rt, "kb-review-verify");
    until(&mut rt, "kb-review-refresh-stale");
    assert_eq!(index.pending_reviews(&project).unwrap(), 1);
    click(&mut rt, "kb-review-refresh-stale");
    until(&mut rt, "kb-review-verify");
    let tree = a11y(&mut rt);
    assert!(tree.contains("确认仍有效") && tree.contains("再查离线记录"));
    click(&mut rt, "kb-review-verify");
    until(&mut rt, "kb-review-link-0");
    assert_eq!(index.pending_reviews(&project).unwrap(), 0);
    assert!(
        index.review_links(&project).unwrap()[0]
            .verification
            .evidence
            .contains("再查离线记录")
    );
    assert_eq!(
        fs::read_to_string(tmp.path().join("资料").join(NOTE)).unwrap(),
        SOURCE
    );
}
