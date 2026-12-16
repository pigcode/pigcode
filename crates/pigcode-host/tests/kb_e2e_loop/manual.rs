//! User-confirmed manual changes are independent of agent tools and permissions.
use super::*;
const PATH: &str = "手册/部署 说明.md";
const TEXT: &str = "---\n# 不改属性\nversion: v1\n---\n# 终端\n## 复测\n旧流程。\n# 客户端\n## 复测\n断网重连。\n### 子章节\n保留。\n## 复测\n同名第二段。";
const LAST: &str = "必须保留两台设备的修改。";

async fn seed(s: &Scenario) -> Value {
    for (i, name) in ["甲库", "乙库"].iter().enumerate() {
        fs::write(s.dir.path().join(name).join(PATH), TEXT).unwrap();
        let _: Value = desktop_call(
            &s.host,
            desktop_only::KB_REINDEX,
            &json!({"kbId":s.libraries[i],"fullRebuild":true}),
        )
        .await
        .unwrap();
    }
    let (run, chosen, _) = s.run(4, LAST).await;
    let draft = s
        .preview(&run, json!({"selectedSeq":chosen}))
        .await
        .unwrap();
    draft["source"].clone()
}

async fn call(s: &Scenario, method: &str, params: Value) -> Value {
    desktop_call(&s.host, method, &params).await.unwrap()
}

#[tokio::test]
async fn user_finds_the_right_manual_and_chooses_between_same_name_sections() {
    let mut s = Scenario::new().await;
    let source = seed(&s).await;
    let req = json!({"kbId":s.libraries[0],"source":source,"query":"断网重连"});
    let page = call(&s, "kb.manual.targets", req.clone()).await;
    let hits = page["page"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["kbId"], s.libraries[0].0);
    assert_eq!(page["excerpts"][0]["text"], LAST);
    assert_eq!(page["excerpts"][1]["seq"], source["selectedSeq"]);
    let outline = call(
        &s,
        "kb.manual.outline",
        json!({"kbId":s.libraries[0],"source":source,"noteKey":hits[0]["note"]["noteKey"]}),
    )
    .await;
    assert_eq!(outline["target"]["relPath"], PATH);
    assert_eq!(outline["target"]["kbId"], s.libraries[0].0);
    let rep = &outline["sections"][3];
    assert_eq!(rep["headings"], json!(["客户端", "复测"]));
    assert_eq!(rep["line"], 9);
    assert_eq!(rep["context"], "断网重连。");
    assert_ne!(rep["id"], outline["sections"][5]["id"]);
    for mut wrong in [req.clone(), req.clone(), req.clone(), req.clone()]
        .into_iter()
        .enumerate()
    {
        match wrong.0 {
            0 => wrong.1["kbId"] = json!(s.libraries[2]),
            1 => wrong.1["source"]["hostId"] = json!("wrong"),
            2 => wrong.1["source"]["threadId"] = json!("wrong"),
            _ => wrong.1["source"]["finalSeq"] = source["selectedSeq"].clone(),
        }
        assert!(
            desktop_call::<_, Value>(&s.host, "kb.manual.targets", &wrong.1)
                .await
                .is_err()
        );
    }
    assert!(s.control.prompts.lock().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(s.dir.path().join("甲库").join(PATH)).unwrap(),
        TEXT
    );
    s.host.shutdown().await;
}

async fn change(s: &Scenario, source: &Value) -> Value {
    let pin = s.pin(0, PATH).await;
    let outline = call(
        s,
        "kb.manual.outline",
        json!({"kbId":s.libraries[0],"source":source,"noteKey":pin["noteKey"]}),
    )
    .await;
    json!({"source":source,"target":outline["target"],"action":"append","sectionId":outline["sections"][3]["id"],"body":LAST,
        "version":"v2.4","evidence":"同步日志 27","verification":"两端各修改一次，再重连"})
}

async fn history(s: &Scenario) -> Vec<Value> {
    call(
        s,
        shared::KB_HISTORY_LIST,
        json!({"kbId":s.libraries[0],"relPath":PATH}),
    )
    .await["snapshots"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_phone_can_only_confirm_its_reviewed_bytes_and_retry_lost_receipts() {
    let mut s = Scenario::new().await;
    let source = seed(&s).await;
    let req = change(&s, &source).await;
    let phone = make_mobile_peer("owner");
    let op = "kb.manual.commit";
    let review: Value = mobile_call(&s.host, &phone, "kb.manual.review", &req)
        .await
        .unwrap();
    assert_eq!(review["line"], 9);
    assert_eq!(review["action"], "append");
    let diff = review["unifiedDiff"].as_str().unwrap();
    for part in [LAST, "v2.4", "同步日志 27", "两端各修改一次，再重连"] {
        assert!(diff.contains(part), "{diff}");
    }
    assert_eq!(review["removedLines"], 0);
    assert!(history(&s).await.is_empty());
    let save = json!({"key":review["key"],"confirm":true});
    let mut forged = save.clone();
    forged["body"] = json!("临时替换");
    assert!(
        mobile_call::<_, Value>(&s.host, &phone, op, &forged)
            .await
            .is_err()
    );
    let mut redirected = save.clone();
    redirected["key"]["relPath"] = json!("别的手册.md");
    assert!(
        mobile_call::<_, Value>(&s.host, &phone, op, &redirected)
            .await
            .is_err()
    );
    assert!(
        mobile_call::<_, Value>(
            &s.host,
            &phone,
            op,
            &json!({"key":review["key"],"confirm":false})
        )
        .await
        .is_err()
    );
    assert!(desktop_call::<_, Value>(&s.host, op, &save).await.is_err());
    assert!(
        mobile_call::<_, Value>(&s.host, &make_mobile_peer("other"), op, &save)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(s.dir.path().join("甲库").join(PATH)).unwrap(),
        TEXT
    );
    let (a, b) = tokio::join!(
        mobile_call::<_, Value>(&s.host, &phone, op, &save),
        mobile_call::<_, Value>(&s.host, &phone, op, &save)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a["receipt"], b["receipt"]);
    assert_ne!(a["replayed"], b["replayed"]);
    let text = fs::read_to_string(s.dir.path().join("甲库").join(PATH)).unwrap();
    assert_eq!(text,TEXT.replace("断网重连。",&format!("断网重连。\n\n{LAST}\n\n- 适用版本　v2.4\n- 依据　同步日志 27\n- 复测步骤　两端各修改一次，再重连")));
    assert!(!text.contains(&s.thread.0));
    assert_eq!(
        fs::read_to_string(s.dir.path().join("乙库").join(PATH)).unwrap(),
        TEXT
    );
    assert_eq!(history(&s).await.len(), 1);
    assert_eq!(history(&s).await[0]["id"], a["receipt"]["snapshotId"]);
    assert_eq!(a["receipt"]["source"], source);
    s.host.shutdown().await;
    let mut host = boot_test_host(s.dir.path()).await;
    let mut extended = save;
    extended["clientTrace"] = json!("a future client");
    extended["key"]["futureContext"] = json!(1);
    let retry: Value = mobile_call(&host, &make_mobile_peer("owner"), op, &extended)
        .await
        .unwrap();
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["receipt"], a["receipt"]);
    let note: Value = mobile_call(
        &host,
        &phone,
        shared::KB_NOTE_READ,
        &json!({"kbId":s.libraries[0],"relPath":PATH}),
    )
    .await
    .unwrap();
    assert_eq!(note["note"]["rawContent"], text);
    host.shutdown().await;
}

#[tokio::test]
async fn cancel_and_a_stale_target_or_revoked_source_never_publish_the_draft() {
    let mut s = Scenario::new().await;
    let source = seed(&s).await;
    let req = change(&s, &source).await;
    let commit = |r: &Value| json!({"key":r["key"],"confirm":true});
    let file = s.dir.path().join("甲库").join(PATH);
    let review = call(&s, "kb.manual.review", req.clone()).await;
    let released = call(&s, "kb.manual.release", review["key"].clone()).await;
    assert_eq!(released["released"], true);
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.manual.commit", &commit(&review))
            .await
            .is_err()
    );
    for wrong in [json!(""), json!("复测"), Value::Null] {
        let mut bad = req.clone();
        bad["sectionId"] = wrong;
        assert!(
            desktop_call::<_, Value>(&s.host, "kb.manual.review", &bad)
                .await
                .is_err()
        );
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
    let preview = call(&s, "kb.manual.review", req.clone()).await;
    let other = TEXT.replace("断网重连。", "外部修改。");
    fs::write(&file, &other).unwrap();
    let err = desktop_call::<_, Value>(&s.host, "kb.manual.commit", &commit(&preview))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.manual.review", &req)
            .await
            .is_err()
    );
    let updated = change(&s, &source).await;
    assert_ne!(updated["sectionId"], req["sectionId"]);
    let fresh = call(&s, "kb.manual.review", updated).await;
    assert!(
        fresh["unifiedDiff"]
            .as_str()
            .unwrap()
            .contains("外部修改。")
    );
    call(
        &s,
        desktop_only::KB_CONFIGURE,
        json!({"kbId":s.libraries[0],"globalEnabled":false}),
    )
    .await;
    let err = desktop_call::<_, Value>(&s.host, "kb.manual.commit", &commit(&fresh))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    assert_eq!(fs::read_to_string(&file).unwrap(), other);
    assert!(history(&s).await.is_empty());
    s.host.shutdown().await;
}

async fn another_thread(s: &Scenario) -> ThreadId {
    let store = s.host.storage().unwrap();
    let project = store
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    store
        .create_thread(NewThread {
            id: None,
            project_id: project,
            parent_thread_id: None,
            worktree_id: None,
            title: "另一个会话".into(),
            default_agent_id: "kb-capture-mock".into(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: true,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn a_new_conversation_can_review_and_reverse_a_change_without_granting_agent_write_access() {
    let mut s = Scenario::new().await;
    let source = seed(&s).await;
    let mut req = change(&s, &source).await;
    req["action"] = json!("replace");
    let preview = call(&s, "kb.manual.review", req).await;
    assert!(
        preview["unifiedDiff"]
            .as_str()
            .unwrap()
            .contains("-断网重连。")
    );
    let commit = |r: &Value| json!({"key":r["key"],"confirm":true});
    let saved = call(&s, "kb.manual.commit", commit(&preview)).await;
    let file = s.dir.path().join("甲库").join(PATH);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("### 子章节\n保留。")
    );
    let thread = another_thread(&s).await;
    let id = &s.libraries[0];
    let next = call(
        &s,
        shared::KB_DISTILL_PREVIEW,
        json!({"kbId":id,"threadId":thread}),
    )
    .await;
    let new_source = &next["draft"]["source"];
    let recent = call(
        &s,
        "kb.manual.targets",
        json!({"kbId":id,"source":new_source}),
    )
    .await;
    assert_eq!(recent["recent"][0], saved["receipt"]);
    let revert = json!({"kbId":id,"source":new_source,"reviewId":saved["receipt"]["reviewId"]});
    let undo = call(&s, "kb.manual.revert", revert.clone()).await;
    assert_eq!(undo["action"], "revert");
    assert_eq!(undo["key"]["threadId"], json!(thread));
    assert!(
        undo["unifiedDiff"]
            .as_str()
            .unwrap()
            .contains("+断网重连。")
    );
    assert_ne!(undo["key"], preview["key"]);
    assert_eq!(history(&s).await.len(), 1);
    let restored = call(&s, "kb.manual.commit", commit(&undo)).await;
    assert!(restored["receipt"]["current"].as_bool().unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
    let ack = call(&s, "kb.manual.commit", commit(&preview)).await;
    assert_eq!(ack["replayed"], true);
    assert_eq!(ack["receipt"]["current"], false);
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.manual.revert", &revert)
            .await
            .is_err()
    );
    assert_eq!(history(&s).await.len(), 2);
    let snapshot = call(
        &s,
        shared::KB_HISTORY_DIFF,
        json!({"kbId":id,"snapshotId":restored["receipt"]["snapshotId"]}),
    )
    .await;
    assert!(snapshot["snapshotContent"].as_str().unwrap().contains(LAST));
    assert_eq!(fs::read_to_string(&file).unwrap(), TEXT);
    assert!(s.control.prompts.lock().unwrap().is_empty());
    assert!(
        s.host
            .storage()
            .unwrap()
            .get_thread(thread)
            .await
            .unwrap()
            .unwrap()
            .plan_mode
    );
    s.host.shutdown().await;
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn use_reader(s: &Scenario) {
    let package = "kb-ask/qwen3-4b-2507-b13369";
    let origin = std::path::PathBuf::from(std::env::var_os("PIGCODE_ASK_TEST_PROFILE").unwrap())
        .join(package);
    let target = s.dir.path().join(package);
    fs::create_dir_all(target.join("bin")).unwrap();
    for f in fs::read_dir(origin.join("bin")).unwrap() {
        let f = f.unwrap();
        fs::copy(f.path(), target.join("bin").join(f.file_name())).unwrap();
    }
    fs::hard_link(origin.join("model.gguf"), target.join("model.gguf")).unwrap();
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
#[ignore = "requires the explicitly prepared isolated reader"]
async fn local_refinement_proposes_a_verbatim_conclusion_without_writing() {
    let mut s = Scenario::new().await;
    use_reader(&s);
    let source = seed(&s).await;
    let draft =
        "今天重新测试了同步。最初猜测与网络有关。\n最终结论：离线重连时必须保留两台设备的修改。";
    let body = call(
        &s,
        "kb.manual.refine",
        json!({"source":source,"kbId":s.libraries[0],"body":draft}),
    )
    .await;
    let excerpt = body["excerpt"].as_str().unwrap();
    println!("REFINED {excerpt}");
    assert!(
        draft.contains(excerpt)
            && excerpt.contains("必须保留两台设备的修改")
            && !excerpt.contains("猜测")
    );
    assert!(history(&s).await.is_empty());
    assert!(s.control.prompts.lock().unwrap().is_empty());
    s.host.shutdown().await;
}

#[path = "reuse.rs"]
mod reuse;

#[tokio::test]
async fn updated_conclusions_use_their_scoped_version_not_the_file_default() {
    let mut s = Scenario::new().await;
    let source = seed(&s).await;
    let mut req = change(&s, &source).await;
    req["body"] = json!("离线重连应该同时保留双方的草稿。");
    let rev = call(&s, "kb.manual.review", req.clone()).await;
    call(
        &s,
        "kb.manual.commit",
        json!({"key":rev["key"],"confirm":true}),
    )
    .await;
    let scope = json!({"hostId":s.host.host_id(),"kbIds":[s.libraries[0]]});
    let question = call(
        &s,
        shared::KB_ASK_PREPARE,
        json!({"scope":scope,"question":"离线重连时草稿如何保留？"}),
    )
    .await;
    let answer = &question["sources"][0];
    assert_eq!(answer["excerpt"], req["body"]);
    assert_eq!(answer["version"], "v2.4");
    assert!(!answer["excerpt"].as_str().unwrap().contains("同步日志"));
    let other = call(
        &s,
        shared::KB_ASK_PREPARE,
        json!({"scope":scope,"question":"旧流程"}),
    )
    .await;
    assert_eq!(other["sources"][0]["version"], "v1");
    s.host.shutdown().await;
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
#[ignore = "requires the pinned local reader, checks both support and abstention"]
async fn manual_questions_require_the_actual_subject_and_referenced_detail() {
    let mut s = Scenario::new().await;
    use_reader(&s);
    let source = seed(&s).await;
    let mut req = change(&s, &source).await;
    let conclusion = "修改备注时应锁定开始编辑的表单，切换窗口后仍然写回原表单。";
    req["body"] = json!(conclusion);
    let review = call(&s, "kb.manual.review", req).await;
    call(
        &s,
        "kb.manual.commit",
        json!({"key":review["key"],"confirm":true}),
    )
    .await;
    for (question, expected) in [
        ("切换窗口会不会把备注写到其他表单？", true),
        ("表单备注默认显示什么颜色？", false),
        ("表单备注最多允许多少字？", false),
    ] {
        let q=call(&s,shared::KB_ASK_PREPARE,json!({"scope":{"hostId":s.host.host_id(),"kbIds":[s.libraries[0]]},"question":question})).await;
        let detail = q["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["excerpt"] == conclusion)
            .unwrap();
        let r = call(
            &s,
            shared::KB_ASK_ANSWER,
            json!({"askId":q["askId"],"sourceIds":[detail["sourceId"]]}),
        )
        .await;
        println!("SUPPORT_CHECK {question} {}", r["status"]);
        if expected {
            assert_eq!(r["claims"][0]["text"], conclusion);
            assert_eq!(r["modelUsed"], true);
        } else {
            assert_ne!(r["status"], "answered");
            assert!(r["claims"].as_array().unwrap().is_empty());
        }
    }
    s.host.shutdown().await;
}

#[tokio::test]
async fn new_final_reply_invalidates_the_plan_and_partial_excerpts_require_consent() {
    let mut s = Scenario::new().await;
    let origin = seed(&s).await;
    let review = call(&s, "kb.manual.review", change(&s, &origin).await).await;
    let new = NewThreadEvent::new(
        s.thread.clone(),
        Some(RunId(origin["runId"].as_str().unwrap().into())),
        ThreadEventPayload::MessageAssistant {
            text: "最新复测未通过，不可发布。".into(),
            parent_tool_use_id: None,
        },
    );
    s.host.storage().unwrap().append_event(new).await.unwrap();
    assert!(
        desktop_call::<_, Value>(
            &s.host,
            "kb.manual.commit",
            &json!({"key":review["key"],"confirm":true})
        )
        .await
        .is_err()
    );
    let (run, _, _) = s.run(7, &"复测".repeat(1500)).await;
    let excerpt = s.preview(&run, json!({})).await.unwrap();
    let source = &excerpt["source"];
    assert_eq!(source["partial"], true);
    let mut req = change(&s, source).await;
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.manual.review", &req)
            .await
            .is_err()
    );
    req["confirmPartial"] = json!(true);
    let verified = call(&s, "kb.manual.review", req).await;
    assert_ne!(verified["key"], review["key"]);
    assert!(history(&s).await.is_empty());
    assert_eq!(
        fs::read_to_string(s.dir.path().join("甲库").join(PATH)).unwrap(),
        TEXT
    );
    s.host.shutdown().await;
}
