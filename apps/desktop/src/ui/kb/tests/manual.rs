//! Exercise the user-visible flow against a real embedded host.
use super::*;
use pigcode_host::storage::{
    AgentSessionStatus, NewAgentSession, NewProject, NewRun, NewThread, NewThreadEvent,
    StorageHandle,
};
use pigcode_protocol::{PermissionMode, ThreadEventPayload};
use std::fs;

type Desk = Runtime<DesktopState>;
const ORIGINAL: &str =
    "# 手机\n## 复测\n手机旧文。\n# 桌面\n## 复测\n桌面旧文。\n### 例外\n内部版本不发布。";
const ANSWER: &str = "两个版本都需要保留。";

fn start() -> (tempfile::TempDir, Desk) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("知识库");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("发布.md"), ORIGINAL).unwrap();
    let (thread, run) = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = StorageHandle::open(tmp.path().join("pigcode.db")).unwrap();
        let project = store
            .create_project(NewProject {
                id: None,
                root_path: tmp.path().display().to_string(),
                name: "客户端".into(),
                created_at: None,
            })
            .await
            .unwrap();
        let thread = store
            .create_thread(NewThread {
                id: None,
                project_id: project.id,
                parent_thread_id: None,
                worktree_id: None,
                title: "验证离线恢复".into(),
                default_agent_id: "example".into(),
                default_instance_id: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: true,
                pinned: false,
                created_at: None,
            })
            .await
            .unwrap();
        let session = store
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: thread.id.clone(),
                agent_id: "example".into(),
                instance_id: None,
                native_session_id: None,
                cwd: tmp.path().display().to_string(),
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .unwrap();
        let run = store
            .create_run(NewRun {
                id: None,
                thread_id: thread.id.clone(),
                agent_session_id: session.id,
                status: pigcode_protocol::RunStatus::Completed,
                started_at: None,
            })
            .await
            .unwrap();
        for event in [
            ThreadEventPayload::MessageUser {
                text: "离线重连后检查什么？".into(),
                attachments: vec![],
                skill_refs: vec![],
            },
            ThreadEventPayload::RunStarted {
                agent_id: Some("example".into()),
                instance_id: None,
                model_id: None,
            },
            ThreadEventPayload::MessageAssistant {
                text: ANSWER.into(),
                parent_tool_use_id: None,
            },
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ] {
            store
                .append_event(NewThreadEvent::new(
                    thread.id.clone(),
                    Some(run.id.clone()),
                    event,
                ))
                .await
                .unwrap();
        }
        (thread.id, run.id)
    });
    let mut rt = live_kb_runtime_at(tmp.path());
    rt.update(|s, _| {
        let host = s.local_host_id.clone().unwrap();
        s.selected_host_id = host.0.clone();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host,
            params: KbRegisterParams {
                name: Some("团队知识库".into()),
                description: None,
                root_path: root.display().to_string(),
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .kbs
        .iter()
        .any(|k| k.name == "团队知识库")));
    rt.update(|s, tx| s.open_thread_tx(&thread.0, tx));
    click(&mut rt, &format!("turn-answer-run:{}-distill-btn", run.0));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .distill
        .draft
        .is_some()));
    (tmp, rt)
}
fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.06);
    rt.settle_all();
    rt.frame(0.);
}
fn until(rt: &mut Desk, key: &str) {
    let end = Instant::now() + Duration::from_secs(9);
    loop {
        rt.update(|s, _| {
            s.poll_runtime();
        });
        settle(rt);
        if rt.find(key).is_some() {
            return;
        }
        assert!(
            Instant::now() < end,
            "missing {key}, {:?}",
            rt.state.kb.distill.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn click(rt: &mut Desk, key: &str) {
    until(rt, key);
    rt.click(key);
    settle(rt);
}
fn prepare(rt: &mut Desk) {
    click(rt, "kb-distill-update");
    click(rt, "kb-manual-note-0");
    until(rt, "kb-manual-section-3");
    assert!(rt.accessibility_json().to_string().contains("桌面 › 复测"));
    click(rt, "kb-manual-section-3");
    until(rt, "kb-manual-body");
}

#[test]
fn review_a_replacement_in_a_duplicate_heading_then_undo_with_a_second_diff() {
    let (tmp, mut rt) = start();
    let file = tmp.path().join("知识库/发布.md");
    prepare(&mut rt);
    click(&mut rt, "kb-manual-replace");
    click(&mut rt, "kb-manual-version");
    rt.paste("v3.1");
    settle(&mut rt);
    click(&mut rt, "kb-manual-review");
    until(&mut rt, "kb-manual-commit");
    let diff = rt.accessibility_json().to_string();
    for text in ["-桌面旧文。", "+两个版本都需要保留。", "v3.1"] {
        assert!(diff.contains(text), "missing {text}");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), ORIGINAL);
    click(&mut rt, "kb-manual-commit");
    until(&mut rt, "kb-manual-revert");
    let expected = ORIGINAL.replace("桌面旧文。", "两个版本都需要保留。\n\n- 适用版本　v3.1");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    click(&mut rt, "kb-manual-link-code");
    until(&mut rt, "kb-review-version");
    assert!(rt.accessibility_json().to_string().contains("v3.1"));
    click(&mut rt, "kb-review-close");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    click(&mut rt, "kb-manual-revert");
    until(&mut rt, "kb-manual-commit");
    assert!(rt.accessibility_json().to_string().contains("+桌面旧文。"));
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    click(&mut rt, "kb-manual-commit");
    until(&mut rt, "kb-manual-done");
    assert_eq!(fs::read_to_string(&file).unwrap(), ORIGINAL);
}

#[test]
fn cancelling_or_changing_the_manual_during_review_does_not_write_and_keeps_the_draft() {
    let (tmp, mut rt) = start();
    let file = tmp.path().join("知识库/发布.md");
    prepare(&mut rt);
    click(&mut rt, "kb-manual-evidence");
    rt.paste("复测记录 41");
    settle(&mut rt);
    click(&mut rt, "kb-manual-review");
    until(&mut rt, "kb-manual-commit");
    click(&mut rt, "kb-manual-back");
    until(&mut rt, "kb-manual-body");
    assert_eq!(fs::read_to_string(&file).unwrap(), ORIGINAL);
    click(&mut rt, "kb-manual-review");
    until(&mut rt, "kb-manual-commit");
    let other = ORIGINAL.replace("桌面旧文。", "同事修正。");
    fs::write(&file, &other).unwrap();
    click(&mut rt, "kb-manual-commit");
    until(&mut rt, "kb-manual-reload");
    assert_eq!(fs::read_to_string(&file).unwrap(), other);
    assert!(rt.accessibility_json().to_string().contains("草稿已保留"));
    click(&mut rt, "kb-manual-reload");
    click(&mut rt, "kb-manual-section-3");
    click(&mut rt, "kb-manual-review");
    until(&mut rt, "kb-manual-commit");
    let diff = rt.accessibility_json().to_string();
    for expected in ["同事修正。", "复测记录 41", ANSWER] {
        assert!(diff.contains(expected), "missing {expected}");
    }
    click(&mut rt, "kb-manual-commit");
    until(&mut rt, "kb-manual-done");
    let contents = fs::read_to_string(&file).unwrap();
    assert_eq!(contents.matches("复测记录 41").count(), 1);
    assert!(contents.contains("同事修正。"));
}

#[test]
fn desktop_can_open_the_saved_manual_and_show_the_committed_revision() {
    let (_tmp, mut rt) = start();
    prepare(&mut rt);
    click(&mut rt, "kb-manual-review");
    click(&mut rt, "kb-manual-commit");
    click(&mut rt, "kb-manual-open");
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| !s
        .kb
        .distill
        .open
        && s.kb.focused_tab().is_some_and(|t| t
            .editor
            .doc
            .to_markdown()
            .contains(ANSWER))));
}

#[test]
fn update_receipt_can_reopen_its_original_thread_without_writing_private_links() {
    let (tmp, mut rt) = start();
    let thread = rt.state.kb.distill.thread_id.clone().unwrap();
    prepare(&mut rt);
    click(&mut rt, "kb-manual-review");
    click(&mut rt, "kb-manual-commit");
    click(&mut rt, "kb-manual-origin");
    assert!(matches!(&rt.state.home_view,crate::state::HomeView::Thread(t) if t==&thread.0));
    assert!(!rt.state.kb.distill.open);
    assert!(
        !fs::read_to_string(tmp.path().join("知识库/发布.md"))
            .unwrap()
            .contains(&thread.0)
    );
}
