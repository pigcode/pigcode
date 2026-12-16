//! Conversation ↔ note contracts exercised through the same host as both clients.
use super::*;
use pigcode_host::kb::prepare_run_kb_context;
use pigcode_host::storage::{AgentSessionStatus, NewProject};
use pigcode_protocol::kb::KbId;

#[path = "ask.rs"]
mod ask;
#[path = "manual.rs"]
mod manual;
#[path = "review.rs"]
mod review;
#[path = "search.rs"]
mod search;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../fixtures/kb_conversations/turn.json"
    ))
    .unwrap()
}

#[derive(Default)]
pub(super) struct CaptureControl {
    prompts: Arc<Mutex<Vec<String>>>,
    endpoint: Mutex<Option<McpBridgeEndpoint>>,
    sent: tokio::sync::Notify,
    release: tokio::sync::Notify,
    pub(super) reject_steer: std::sync::atomic::AtomicBool,
}

impl CaptureControl {
    pub(super) async fn on_send(&self, endpoint: McpBridgeEndpoint) {
        *self.endpoint.lock().unwrap() = Some(endpoint);
        self.sent.notify_one();
        timeout(Duration::from_secs(12), self.release.notified())
            .await
            .unwrap();
    }

    async fn endpoint(&self) -> McpBridgeEndpoint {
        timeout(Duration::from_secs(10), self.sent.notified())
            .await
            .unwrap();
        self.endpoint.lock().unwrap().clone().unwrap()
    }
}

struct Scenario {
    control: Arc<CaptureControl>,
    host: HostRuntime,
    thread: ThreadId,
    libraries: Vec<KbId>,
    dir: TempDir,
}

impl Scenario {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let control = Arc::new(CaptureControl::default());
        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = dir.path().to_path_buf();
        cfg.db_path = Some(dir.path().join("pigcode.db"));
        cfg.lan_port = None;
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.shutdown_grace = Duration::from_millis(200);
        opts.extra_adapters.push(Arc::new(CapturingPromptAdapter {
            captured_prompts: control.prompts.clone(),
            captured_mcp_urls: Default::default(),
            control: Some(control.clone()),
        }));
        let host = HostRuntime::start_with_options(opts).await.unwrap();
        host.mobile_rpc().unwrap().set_instances(
            vec![pigcode_host::rpc::mobile::AgentInstanceConfig::new(
                "kb-capture-mock",
                "kb-capture-mock",
            )],
            None,
        );
        let store = host.storage().unwrap();
        let project = store
            .create_project(NewProject {
                id: None,
                root_path: dir.path().display().to_string(),
                name: "发布手册".into(),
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
                title: "发布决定".into(),
                default_agent_id: "kb-capture-mock".into(),
                default_instance_id: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .unwrap()
            .id;
        let f = fixture();
        let mut libraries = Vec::new();
        for (i, name) in f["libraries"].as_array().unwrap().iter().enumerate() {
            let root = dir.path().join(name.as_str().unwrap());
            fs::create_dir_all(root.join("手册")).unwrap();
            fs::write(
                root.join(f["path"].as_str().unwrap()),
                format!("{}的正文", name.as_str().unwrap()),
            )
            .unwrap();
            let record: KbRegisterResult = desktop_call(
                &host,
                desktop_only::KB_REGISTER,
                &json!({
                    "rootPath":root, "globalEnabled":i<2,
                }),
            )
            .await
            .unwrap();
            libraries.push(record.kb.id);
        }
        Self {
            host,
            thread,
            libraries,
            dir,
            control,
        }
    }

    async fn run(&self, n: usize, last: &str) -> (RunId, u64, u64) {
        let storage = self.host.storage().unwrap();
        let session = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: self.thread.clone(),
                agent_id: "claude".into(),
                instance_id: None,
                native_session_id: None,
                cwd: self.dir.path().display().to_string(),
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .unwrap();
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: self.thread.clone(),
                agent_session_id: session.id,
                status: RunStatus::Completed,
                started_at: None,
            })
            .await
            .unwrap();
        let f = fixture();
        let mut seqs = vec![];
        for i in 1..=n {
            let event = match i {
                1 => ThreadEventPayload::MessageUser {
                    text: f["prompt"].as_str().unwrap().into(),
                    attachments: vec![],
                    skill_refs: vec![],
                },
                2 => ThreadEventPayload::MessageAssistant {
                    text: f["initial"].as_str().unwrap().into(),
                    parent_tool_use_id: None,
                },
                _ if i == n => ThreadEventPayload::MessageAssistant {
                    text: last.into(),
                    parent_tool_use_id: None,
                },
                _ => ThreadEventPayload::ToolCompleted {
                    tool_id: format!("{}_read_{i}", run.id.0),
                    tool_name: "read".into(),
                    is_error: false,
                    output: Some("读取日志".into()),
                    parent_tool_use_id: None,
                },
            };
            let event = storage
                .append_event(NewThreadEvent::new(
                    self.thread.clone(),
                    Some(run.id.clone()),
                    event,
                ))
                .await
                .unwrap();
            seqs.push(event.seq);
        }
        (run.id, seqs[1], seqs[n - 1])
    }

    async fn preview(&self, run: &RunId, options: Value) -> Result<Value, RpcError> {
        let mut params = json!({"threadId":self.thread,"kbId":self.libraries[0],"runId":run});
        params
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let result: Value = desktop_call(&self.host, shared::KB_DISTILL_PREVIEW, &params).await?;
        Ok(result["draft"].clone())
    }
}

#[tokio::test]
async fn ambiguous_or_fuzzy_note_is_never_silently_bound() {
    let mut s = Scenario::new().await;
    let mgr = s.host.kb_manager().unwrap();
    let err = prepare_run_kb_context(mgr, &s.thread, r#"@note:"手册/部署 说明.md""#)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("甲库") && err.contains("乙库") && !err.contains("不可见库"),
        "{err}"
    );
    assert!(
        prepare_run_kb_context(mgr, &s.thread, "@note:部署")
            .await
            .is_err()
    );
    assert!(
        prepare_run_kb_context(mgr, &s.thread, "@note:不存在.md")
            .await
            .is_err()
    );
    assert!(!s.dir.path().join("甲库/.pigcode-kb").exists());
    s.host.shutdown().await;
}

#[tokio::test]
async fn long_turn_keeps_the_selected_and_final_main_answers() {
    let mut s = Scenario::new().await;
    let f = fixture();
    for n in f["lengths"].as_array().unwrap() {
        let last = f["correction"].as_str().unwrap();
        let (run, early, final_seq) = s.run(n.as_u64().unwrap() as usize, last).await;
        let draft = s.preview(&run, json!({"selectedSeq":early})).await.unwrap();
        let body = draft["body"].as_str().unwrap();
        assert!(body.contains(last), "{n}: {body}");
        assert!(body.find(last).unwrap() < body.find(f["initial"].as_str().unwrap()).unwrap());
        assert_eq!(body.matches(f["initial"].as_str().unwrap()).count(), 1);
        assert_eq!(draft["source"]["selectedSeq"], early);
        assert_eq!(draft["source"]["finalSeq"], final_seq);
        assert!(!body.contains("读取日志"));
    }
    s.host.shutdown().await;
}

#[tokio::test]
async fn template_is_applied_once_and_notes_are_not_instructions() {
    let mut s = Scenario::new().await;
    let path = s.dir.path().join("甲库/.pigcode-kb/templates");
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("check.md"),
        fixture()["template"].as_str().unwrap(),
    )
    .unwrap();
    let (run, _, _) = s.run(3, "最终答复").await;
    let draft = s
        .preview(
            &run,
            json!({"templateSlug":"check","instructions":"我的备注"}),
        )
        .await
        .unwrap();
    let body = draft["body"].as_str().unwrap();
    assert!(
        body.contains("## 复测步骤") && body.contains("## 记录日期"),
        "{body}"
    );
    assert!(!body.contains("{{") && body.contains("我的备注") && !body.contains("Focus"));
    assert_eq!(body.matches("最终答复").count(), 1);
    assert!(
        s.preview(&run, json!({"templateSlug":"missing"}))
            .await
            .is_err()
    );
    s.host.shutdown().await;
}

fn commit_for(d: &Value, path: &str) -> Value {
    json!({"kbId":d["kbId"],"relPath":path,"title":d["title"],"body":d["body"],"noteType":d["noteType"],"properties":d["properties"],"tags":d["tags"],"source":d["source"]})
}

#[tokio::test]
async fn long_reply_requires_a_review_and_reopens_with_its_source() {
    let mut s = Scenario::new().await;
    let answer = format!(
        "开头 {} 中部锚点 {} 最后修正：拒绝发布",
        "中文🙂".repeat(520),
        "x".repeat(1600)
    );
    let (run, _, seq) = s.run(3, &answer).await;
    let partial = s.preview(&run, json!({"selectedSeq":seq})).await.unwrap();
    assert_eq!(partial["extraction"]["truncatedItems"], 1);
    let preview = partial["body"].as_str().unwrap();
    assert!(
        preview.contains("最后修正") && preview.contains("开头") && !preview.contains("中部锚点")
    );
    let mut commit = commit_for(&partial, "片段.md");
    let peer = make_mobile_peer("reader");
    let err = mobile_call::<_, Value>(&s.host, &peer, shared::KB_DISTILL_COMMIT, &commit)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(!s.dir.path().join("甲库/片段.md").exists());
    commit["confirmPartial"] = json!(true);
    let res: Value = mobile_call(&s.host, &peer, shared::KB_DISTILL_COMMIT, &commit)
        .await
        .unwrap();
    assert_eq!(res["note"]["source"], partial["source"]);
    let full = s
        .preview(&run, json!({"fullText":true,"selectedSeq":seq}))
        .await
        .unwrap();
    assert_eq!(full["extraction"]["truncatedItems"], 0);
    assert_eq!(full["body"].as_str().unwrap().matches(&answer).count(), 1);
    let req = commit_for(&full, "结论.md");
    let _: Value = desktop_call(&s.host, shared::KB_DISTILL_COMMIT, &req)
        .await
        .unwrap();
    let disk = fs::read(s.dir.path().join("甲库/结论.md")).unwrap();
    let again = desktop_call::<_, Value>(&s.host, shared::KB_DISTILL_COMMIT, &req)
        .await
        .unwrap_err();
    assert_eq!(again.code, ErrorCode::Conflict);
    assert_eq!(fs::read(s.dir.path().join("甲库/结论.md")).unwrap(), disk);
    let reopened: Value = mobile_call(&s.host, &peer, shared::KB_NOTE_READ, &req)
        .await
        .unwrap();
    assert_eq!(reopened["note"]["source"], full["source"]);
    assert_eq!(reopened["note"]["body"], full["body"]);
    s.host.shutdown().await;
}

#[tokio::test]
async fn source_cannot_drift_to_another_run_or_a_child_tool() {
    let mut s = Scenario::new().await;
    let (a, mid, last) = s.run(5, "第一轮终稿").await;
    let (b, _, wrong) = s.run(3, "只在第二轮").await;
    let store = s.host.storage().unwrap();
    let child = store
        .append_event(NewThreadEvent::new(
            s.thread.clone(),
            Some(a.clone()),
            ThreadEventPayload::MessageAssistant {
                text: "子代理内部信息".into(),
                parent_tool_use_id: Some("t1".into()),
            },
        ))
        .await
        .unwrap();
    for selected in [wrong, child.seq, mid + 1, 999999] {
        assert!(
            s.preview(&a, json!({"selectedSeq":selected}))
                .await
                .is_err()
        );
    }
    let d = s.preview(&a, json!({"selectedSeq":mid})).await.unwrap();
    let body = d["body"].as_str().unwrap();
    assert!(
        body.contains("第一轮终稿")
            && !body.contains("只在第二轮")
            && !body.contains("子代理内部信息")
    );
    assert_eq!(d["source"]["finalSeq"], last);
    assert_eq!(d["source"]["runId"], a.0);
    let all: Value = desktop_call(
        &s.host,
        shared::KB_DISTILL_PREVIEW,
        &json!({"threadId":s.thread,"kbId":s.libraries[0]}),
    )
    .await
    .unwrap();
    assert!(all["draft"]["source"]["runId"].is_null());
    assert!(
        all["draft"]["source"]["itemSeqs"]
            .as_array()
            .unwrap()
            .contains(&json!(wrong))
    );
    let mut req = commit_for(&d, "拒绝.md");
    for (key, invalid) in [
        ("projectId", json!("other")),
        ("hostId", json!("other")),
        ("threadId", json!("other")),
        ("runId", json!(b)),
        ("selectedSeq", json!(wrong)),
    ] {
        req["source"] = d["source"].clone();
        req["source"][key] = invalid;
        assert!(
            desktop_call::<_, Value>(&s.host, shared::KB_DISTILL_COMMIT, &req)
                .await
                .is_err()
        );
    }
    assert!(!s.dir.path().join("甲库/拒绝.md").exists());
    // A thread-wide preview has no single run ID, but it can still become stale.
    s.run(3, "第三轮补充").await;
    let stale = commit_for(&all["draft"], "整段过时.md");
    assert!(
        desktop_call::<_, Value>(&s.host, shared::KB_DISTILL_COMMIT, &stale)
            .await
            .is_err()
    );
    assert!(!s.dir.path().join("甲库/整段过时.md").exists());
    s.host.shutdown().await;
}

#[tokio::test]
async fn template_defaults_plain_override_and_conflict_are_explicit() {
    let mut s = Scenario::new().await;
    let root = s.dir.path().join("甲库/.pigcode-kb");
    fs::create_dir_all(root.join("types")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();
    fs::write(
        root.join("types/task.json"),
        include_str!("../../../../examples/knowledge-base/.pigcode-kb/types/task.json"),
    )
    .unwrap();
    fs::write(
        root.join("templates/task.md"),
        include_str!("../../../../examples/knowledge-base/.pigcode-kb/templates/task.md"),
    )
    .unwrap();
    fs::write(
        root.join("templates/daily.md"),
        include_str!("../../../../examples/knowledge-base/.pigcode-kb/templates/daily.md"),
    )
    .unwrap();
    fs::write(
        root.join("templates/wrong.md"),
        "---\ntype: other\n---\n## 其他",
    )
    .unwrap();
    fs::write(root.join("templates/unresolved.md"), "负责人 {{owner}}").unwrap();
    let (run, _, _) = s.run(3, "保留原文 {{date}}").await;
    let auto = s.preview(&run, json!({"noteType":"task"})).await.unwrap();
    assert!(auto["body"].as_str().unwrap().contains("## 验收步骤"));
    assert_eq!(auto["properties"]["priority"], 2);
    assert!(
        auto["suggestedRelPath"]
            .as_str()
            .unwrap()
            .starts_with("任务/")
    );
    assert_eq!(auto["extraction"]["appliedTemplate"], "task");
    let plain = s
        .preview(&run, json!({"noteType":"task","plain":true}))
        .await
        .unwrap();
    assert!(!plain["body"].as_str().unwrap().contains("## 验收步骤"));
    let diary = s
        .preview(&run, json!({"noteType":"task","templateSlug":"daily"}))
        .await
        .unwrap();
    assert!(diary["body"].as_str().unwrap().contains("## 今天要做"));
    for draft in [auto, plain, diary] {
        assert_eq!(
            draft["body"]
                .as_str()
                .unwrap()
                .matches("保留原文 {{date}}")
                .count(),
            1
        );
    }
    for slug in ["wrong", "unresolved", "missing"] {
        assert!(
            s.preview(&run, json!({"noteType":"task","templateSlug":slug}))
                .await
                .is_err()
        );
    }
    s.host.shutdown().await;
}

impl Scenario {
    async fn pin(&self, i: usize, path: &str) -> Value {
        let note: KbNoteReadResult = desktop_call(
            &self.host,
            shared::KB_NOTE_READ,
            &json!({"kbId":self.libraries[i],"relPath":path}),
        )
        .await
        .unwrap();
        json!({"kind":"note","hostId":self.host.host_id(),"kbId":self.libraries[i],
            "noteKey":note.note.summary.note_key,"value":path,"contentSha256":note.note.content_sha256})
    }
    fn request(&self, refs: Vec<Value>) -> Value {
        json!({"threadId":self.thread,"text":"帮我核对","kbRefs":refs,"commandId":Uuid::new_v4().to_string()})
    }
    async fn wait(&self, run: &RunId) -> RunStatus {
        timeout(
            Duration::from_secs(10),
            self.host.scheduler().unwrap().wait_for_run(run),
        )
        .await
        .unwrap()
        .unwrap()
        .status
    }
}

#[tokio::test]
async fn selected_libraries_reach_the_adapter_and_live_mcp_reads_are_pinned() {
    let mut s = Scenario::new().await;
    let f = fixture();
    let path = f["path"].as_str().unwrap();
    let a = s.pin(0, path).await;
    let b = s.pin(1, path).await;
    let other = s.pin(2, path).await;
    let opts = s.request(vec![b.clone(), a.clone()]);
    let started: pigcode_protocol::methods::RunStartResult =
        desktop_call(&s.host, shared::RUN_START, &opts)
            .await
            .unwrap();
    let ep = s.control.endpoint().await;
    let prompt = s.control.prompts.lock().unwrap()[0].clone();
    let hints = prompt.split_once("<kb_mentions>").unwrap().1;
    assert!(hints.find(&s.libraries[1].0).unwrap() < hints.find(&s.libraries[0].0).unwrap());
    assert!(!prompt.contains(&s.libraries[2].0) && !prompt.contains("的正文"));
    for (idx, name) in [(1, "乙库"), (0, "甲库")] {
        let res = mcp_call_tool(
            &ep,
            10,
            "kb_read_note",
            json!({"kbId":s.libraries[idx],"noteKey":a["noteKey"]}),
        )
        .await;
        assert_eq!(
            parse_mcp_ok_json(&res)["note"]["body"],
            format!("{name}的正文")
        );
    }
    let peer = make_mobile_peer("reader");
    let steer =
        |r: Value| json!({"threadId":s.thread,"runId":started.run_id,"text":"插话","kbRefs":[r]});
    let result: Value = mobile_call(&s.host, &peer, shared::RUN_STEER, &steer(b.clone()))
        .await
        .unwrap();
    assert_eq!(result["steered"], true);
    let steer_prompt = s.control.prompts.lock().unwrap()[1].clone();
    let hints = steer_prompt.split_once("<kb_mentions>").unwrap().1;
    assert!(hints.contains(&s.libraries[1].0) && !hints.contains(&s.libraries[0].0));
    assert!(
        desktop_call::<_, Value>(&s.host, shared::RUN_STEER, &steer(other))
            .await
            .is_err()
    );
    let mut wrong_host = a.clone();
    wrong_host["hostId"] = json!("different-host");
    assert!(
        desktop_call::<_, Value>(&s.host, shared::RUN_START, &s.request(vec![wrong_host]))
            .await
            .is_err()
    );
    fs::write(s.dir.path().join("甲库").join(path), "替代文件").unwrap();
    let res = mcp_call_tool(
        &ep,
        11,
        "kb_read_note",
        json!({"kbId":s.libraries[0],"relPath":path}),
    )
    .await;
    assert_ne!(res["result"]["isError"], false, "{res}");
    assert!(!res.to_string().contains("替代文件"));
    assert!(
        desktop_call::<_, Value>(&s.host, shared::RUN_START, &s.request(vec![a]))
            .await
            .is_err()
    );
    let _: Value = desktop_call(
        &s.host,
        desktop_only::KB_CONFIGURE,
        &json!({"kbId":s.libraries[1],"globalEnabled":false}),
    )
    .await
    .unwrap();
    let denied = mcp_call_tool(
        &ep,
        12,
        "kb_read_note",
        json!({"kbId":s.libraries[1],"relPath":path}),
    )
    .await;
    assert_ne!(denied["result"]["isError"], false);
    assert!(!denied.to_string().contains("乙库的正文"));
    s.control.release.notify_one();
    assert_eq!(s.wait(&started.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}

#[tokio::test]
async fn queued_choice_is_rechecked_after_revocation_and_mobile_replays_bind_the_ref() {
    let mut s = Scenario::new().await;
    let f = fixture();
    let path = f["path"].as_str().unwrap();
    let b = s.pin(1, path).await;
    let start: pigcode_protocol::methods::RunStartResult =
        desktop_call(&s.host, shared::RUN_START, &s.request(vec![]))
            .await
            .unwrap();
    let _ = s.control.endpoint().await;
    let peer = make_mobile_peer("queue");
    let mut ask = s.request(vec![b.clone()]);
    let queued: pigcode_protocol::methods::RunStartResult =
        mobile_call(&s.host, &peer, shared::RUN_START, &ask)
            .await
            .unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    ask["kbRefs"] = json!([s.pin(0, path).await]);
    let err = mobile_call::<_, Value>(&s.host, &peer, shared::RUN_START, &ask)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::CommandIdConflict);
    let _: Value = desktop_call(
        &s.host,
        desktop_only::KB_CONFIGURE,
        &json!({"kbId":s.libraries[1],"globalEnabled":false}),
    )
    .await
    .unwrap();
    s.control.release.notify_one();
    assert_eq!(s.wait(&start.run_id).await, RunStatus::Completed);
    assert_eq!(s.wait(&queued.run_id).await, RunStatus::Failed);
    assert_eq!(s.control.prompts.lock().unwrap().len(), 1);
    assert!(
        s.host
            .storage()
            .unwrap()
            .list_thread_items(s.thread.clone())
            .await
            .unwrap()
            .iter()
            .any(|i| i.run_id.as_ref() == Some(&queued.run_id) && i.text == "帮我核对")
    );
    s.host.shutdown().await;
}

#[tokio::test]
async fn queue_respects_project_mounts_even_after_reindex_and_global_disable() {
    let mut s = Scenario::new().await;
    let project = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let f = fixture();
    let path = f["path"].as_str().unwrap();
    let a = s.pin(0, path).await;
    let b = s.pin(1, path).await;
    for kb in &s.libraries[..2] {
        let _: Value = desktop_call(
            &s.host,
            desktop_only::KB_MOUNT_PROJECT,
            &json!({"kbId":kb, "projectId":project}),
        )
        .await
        .unwrap();
    }
    let start = async |reference| {
        desktop_call::<_, pigcode_protocol::methods::RunStartResult>(
            &s.host,
            shared::RUN_START,
            &s.request(vec![reference]),
        )
        .await
        .unwrap()
    };
    let active = start(a.clone()).await;
    let ep = s.control.endpoint().await;
    let first = mcp_call_tool(
        &ep,
        21,
        "kb_read_note",
        json!({"kbId":s.libraries[0],"relPath":path}),
    )
    .await;
    assert_eq!(parse_mcp_ok_json(&first)["note"]["body"], "甲库的正文");
    let revoked = start(a).await;
    let allowed = start(b).await;
    for kb in s.libraries[..2].iter().rev() {
        let _: Value = desktop_call(
            &s.host,
            desktop_only::KB_CONFIGURE,
            &json!({"kbId":kb,"globalEnabled":false}),
        )
        .await
        .unwrap();
        let _: Value = desktop_call(
            &s.host,
            desktop_only::KB_REINDEX,
            &json!({"kbId":kb,"fullRebuild":true}),
        )
        .await
        .unwrap();
    }
    let _: Value = desktop_call(
        &s.host,
        desktop_only::KB_UNMOUNT_PROJECT,
        &json!({"kbId":s.libraries[0],"projectId":project}),
    )
    .await
    .unwrap();
    s.control.release.notify_one();
    assert_eq!(s.wait(&active.run_id).await, RunStatus::Completed);
    assert_eq!(s.wait(&revoked.run_id).await, RunStatus::Failed);
    let ep = s.control.endpoint().await;
    let second = mcp_call_tool(
        &ep,
        22,
        "kb_read_note",
        json!({"kbId":s.libraries[1],"relPath":path}),
    )
    .await;
    assert_eq!(parse_mcp_ok_json(&second)["note"]["body"], "乙库的正文");
    assert_eq!(s.control.prompts.lock().unwrap().len(), 2);
    s.control.release.notify_one();
    assert_eq!(s.wait(&allowed.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}

#[tokio::test]
async fn new_thread_uses_stable_id_after_rename_and_rejects_reused_path() {
    let mut s = Scenario::new().await;
    let kb = &s.libraries[0];
    let note: Value = desktop_call(
        &s.host,
        shared::KB_NOTE_CREATE,
        &json!({
            "kbId":kb,"relPath":"原来.md","body":"原正文","properties":{"owner":"A"}
        }),
    )
    .await
    .unwrap();
    let pin = s.pin(0, "原来.md").await;
    assert!(pin["noteKey"].as_str().unwrap().starts_with("nt_"));
    let _:Value=desktop_call(&s.host,shared::KB_NOTE_RENAME,&json!({"kbId":kb,"fromRelPath":"原来.md","toRelPath":"后来.md","baseRevision":note["note"]["summary"]["revision"]})).await.unwrap();
    let _: Value = desktop_call(
        &s.host,
        shared::KB_NOTE_CREATE,
        &json!({"kbId":kb,"relPath":"原来.md","body":"另一篇"}),
    )
    .await
    .unwrap();
    let project = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let created:pigcode_protocol::methods::ThreadCreateResult=desktop_call(&s.host,shared::THREAD_CREATE,&json!({
        "commandId":Uuid::new_v4().to_string(),"projectId":project,"instanceId":"kb-capture-mock","permissionMode":PermissionMode::ApprovalRequired,
        "text":"比较原稿","kbRefs":[pin]
    })).await.unwrap();
    let ep = s.control.endpoint().await;
    assert!(s.control.prompts.lock().unwrap()[0].contains("后来.md"));
    let read = mcp_call_tool(
        &ep,
        13,
        "kb_read_note",
        json!({"kbId":kb,"noteKey":pin["noteKey"]}),
    )
    .await;
    assert_eq!(parse_mcp_ok_json(&read)["note"]["body"], "原正文");
    s.control.release.notify_one();
    assert_eq!(s.wait(&created.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}

#[tokio::test]
async fn unfinished_turns_never_claim_a_verified_answer_and_stale_previews_stop_at_save() {
    let mut s = Scenario::new().await;
    let storage = s.host.storage().unwrap();
    let session = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: s.thread.clone(),
            agent_id: "kb-capture-mock".into(),
            instance_id: None,
            native_session_id: None,
            cwd: s.dir.path().display().to_string(),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .unwrap();
    for (status, label) in [
        (RunStatus::Failed, "运行失败"),
        (RunStatus::Interrupted, "运行中断"),
        (RunStatus::Running, "运行尚未结束"),
    ] {
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: s.thread.clone(),
                agent_session_id: session.id.clone(),
                status,
                started_at: None,
            })
            .await
            .unwrap();
        storage
            .append_event(NewThreadEvent::new(
                s.thread.clone(),
                Some(run.id.clone()),
                ThreadEventPayload::ToolCompleted {
                    tool_id: format!("{}_only", run.id.0),
                    tool_name: "read".into(),
                    is_error: false,
                    output: Some("这段工具输出不能成为主回答".into()),
                    parent_tool_use_id: None,
                },
            ))
            .await
            .unwrap();
        let d = s.preview(&run.id, json!({})).await.unwrap();
        let body = d["body"].as_str().unwrap();
        assert!(body.contains(label) && body.contains("暂无主回答") && !body.contains("这段工具"));
        assert_eq!(d["extraction"]["runStatus"], json!(status));
        assert!(d["source"]["finalSeq"].is_null());
        if status == RunStatus::Running {
            let mut first = None;
            for i in 0..42 {
                let e = storage
                    .append_event(NewThreadEvent::new(
                        s.thread.clone(),
                        Some(run.id.clone()),
                        ThreadEventPayload::MessageAssistant {
                            text: format!("第 {i} 段"),
                            parent_tool_use_id: None,
                        },
                    ))
                    .await
                    .unwrap();
                first.get_or_insert(e.seq);
            }
            // The first answer arrived after the tool-only preview. Do not
            // let its empty list of excerpt IDs bypass the final-answer check.
            let stale = commit_for(&d, "暂无回复.md");
            assert!(
                desktop_call::<_, Value>(&s.host, shared::KB_DISTILL_COMMIT, &stale)
                    .await
                    .is_err()
            );
            assert!(!s.dir.path().join("甲库/暂无回复.md").exists());
            let compact = s
                .preview(&run.id, json!({"selectedSeq":first}))
                .await
                .unwrap();
            assert_eq!(compact["extraction"]["omittedItems"], 10);
            assert!(compact["body"].as_str().unwrap().contains("第 0 段"));
            assert!(compact["body"].as_str().unwrap().contains("第 41 段"));
            let all = s
                .preview(&run.id, json!({"selectedSeq":first,"fullText":true}))
                .await
                .unwrap();
            assert_eq!(all["source"]["itemSeqs"].as_array().unwrap().len(), 42);
            storage
                .append_event(NewThreadEvent::new(
                    s.thread.clone(),
                    Some(run.id),
                    ThreadEventPayload::MessageAssistant {
                        text: "更正上一条".into(),
                        parent_tool_use_id: None,
                    },
                ))
                .await
                .unwrap();
            let err = desktop_call::<_, Value>(
                &s.host,
                shared::KB_DISTILL_COMMIT,
                &commit_for(&all, "过时.md"),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);
            assert!(!s.dir.path().join("甲库/过时.md").exists());
        }
    }
    s.host.shutdown().await;
}

#[tokio::test]
async fn typed_mentions_accept_exact_quoted_paths_and_legacy_library_qualifiers() {
    let mut s = Scenario::new().await;
    let mgr = s.host.kb_manager().unwrap();
    let target = fixture()["path"].as_str().unwrap().to_owned();
    let qualified = |i: usize| {
        format!(
            r#"@note:"{}" (kbId={}, relPath={})"#,
            target, s.libraries[i], target
        )
    };
    let prompt = format!("{} 与 {}", qualified(0), qualified(1));
    let conflict = qualified(0).replace(&format!("relPath={target}"), "relPath=其他笔记.md");
    assert!(
        prepare_run_kb_context(mgr, &s.thread, &conflict)
            .await
            .is_err()
    );
    assert!(
        prepare_run_kb_context(mgr, &s.thread, r#"@note:"部署"#)
            .await
            .is_err()
    );
    let (_, hits) = prepare_run_kb_context(mgr, &s.thread, &prompt)
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    for (hit, id) in hits.iter().zip(&s.libraries) {
        assert_eq!(hit.kb_id.as_deref(), Some(id.0.as_str()));
        assert_eq!(hit.rel_path.as_deref(), Some(target.as_str()));
    }
    assert!(
        prepare_run_kb_context(mgr, &s.thread, &qualified(2))
            .await
            .is_err()
    );
    let _: Value = desktop_call(
        &s.host,
        desktop_only::KB_CONFIGURE,
        &json!({"kbId":s.libraries[1],"globalEnabled":false}),
    )
    .await
    .unwrap();
    let (_, hits) =
        prepare_run_kb_context(mgr, &s.thread, &format!("请看@note:“{target}”，帮我核对"))
            .await
            .unwrap();
    assert_eq!(hits[0].kb_id.as_deref(), Some(s.libraries[0].0.as_str()));
    s.host.shutdown().await;
}

#[tokio::test]
async fn fresh_plan_turn_uses_visible_metadata_without_the_previous_thread_and_cannot_write() {
    let mut s = Scenario::new().await;
    let (_, _, old_seq) = s.run(3, "之前会话的独有信息").await;
    let project = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    // Even if the library would normally allow writes, this new plan may only read.
    let _: Value = desktop_call(
        &s.host,
        desktop_only::KB_CONFIGURE,
        &json!({"kbId":s.libraries[0],"defaultAgentPolicy":"auto_write"}),
    )
    .await
    .unwrap();
    let pin = s.pin(0, fixture()["path"].as_str().unwrap()).await;
    let created:pigcode_protocol::methods::ThreadCreateResult=desktop_call(&s.host,shared::THREAD_CREATE,&json!({
        "commandId":Uuid::new_v4().to_string(),"projectId":project,"instanceId":"kb-capture-mock",
        "permissionMode":PermissionMode::FullAccess,"planMode":true,
        "text":"[知识库引用: 甲库 · 手册/部署 说明.md] 请使用内置知识库工具按需读取上述引用内容。\n只核对资料",
        "kbRefs":[pin]
    })).await.unwrap();
    let ep = s.control.endpoint().await;
    let prompt = s.control.prompts.lock().unwrap()[0].clone();
    assert!(prompt.contains("只核对资料") && prompt.contains("kb_read_note"));
    assert!(!prompt.contains("之前会话的独有信息") && !prompt.contains("甲库的正文"));
    assert!(!prompt.contains("不可见库") && !prompt.contains("[知识库引用:"));
    let write = mcp_call_tool(
        &ep,
        52,
        "kb_write_note",
        json!({"kbId":s.libraries[0],"relPath":"不应创建.md","body":"测试"}),
    )
    .await;
    assert_ne!(write["result"]["isError"], false, "{write}");
    assert!(!s.dir.path().join("甲库/不应创建.md").exists());
    let preview=desktop_call::<_,Value>(&s.host,shared::KB_DISTILL_PREVIEW,&json!({
        "kbId":s.libraries[0], "threadId":created.thread.id,"runId":created.run_id, "selectedSeq":old_seq
    })).await.unwrap_err();
    assert_eq!(preview.code, ErrorCode::InvalidParams);
    s.control.release.notify_one();
    assert_eq!(s.wait(&created.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}

#[tokio::test]
async fn declined_steer_does_not_rebind_the_original_read() {
    let mut s = Scenario::new().await;
    let f = fixture();
    let path = f["path"].as_str().unwrap();
    let first = s.pin(0, path).await;
    let run: pigcode_protocol::methods::RunStartResult =
        desktop_call(&s.host, shared::RUN_START, &s.request(vec![first]))
            .await
            .unwrap();
    let ep = s.control.endpoint().await;
    let original = s.dir.path().join("甲库").join(path);
    fs::write(&original, "不同的文档").unwrap();
    let new = s.pin(0, path).await;
    s.control
        .reject_steer
        .store(true, std::sync::atomic::Ordering::Release);
    let declined: Value = desktop_call(
        &s.host,
        shared::RUN_STEER,
        &json!({"threadId":s.thread,"runId":run.run_id,"text":"更新引用","kbRefs":[new]}),
    )
    .await
    .unwrap();
    assert_eq!(declined["steered"], false);
    let read = mcp_call_tool(
        &ep,
        53,
        "kb_read_note",
        json!({"kbId":s.libraries[0],"relPath":path}),
    )
    .await;
    assert_ne!(read["result"]["isError"], false, "{read}");
    assert!(!read.to_string().contains("不同的文档"));
    s.control.release.notify_one();
    assert_eq!(s.wait(&run.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}
