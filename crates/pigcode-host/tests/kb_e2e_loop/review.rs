//! Desktop and phone share one host-private verification queue per project and KB.
use super::*;
const NOTE: &str = "手册/部署 说明.md";
const CODE: &str = "src/同步 文件.rs";
const LIST: &str = "kb.review.list";
const VERIFY: &str = "kb.review.verify";
const REMOVE: &str = "kb.review.remove";

async fn call(s: &Scenario, method: &str, p: Value) -> Value {
    desktop_call(&s.host, method, &p).await.unwrap()
}
async fn scope(s: &Scenario) -> Value {
    let p = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    json!({"hostId":s.host.host_id(),"kbId":s.libraries[0],"projectId":p})
}
async fn verification(s: &Scenario) -> Value {
    fs::create_dir_all(s.dir.path().join("src")).unwrap();
    fs::write(s.dir.path().join(CODE), "a").unwrap();
    let v = call(
        s,
        shared::KB_NOTE_READ,
        json!({"kbId":s.libraries[0],"relPath":NOTE}),
    )
    .await;
    let n = &v["note"];
    let target = json!({"kbId":s.libraries[0],"noteKey":n["summary"]["noteKey"],"relPath":NOTE,
        "revision":n["summary"]["revision"],"contentSha256":n["contentSha256"]});
    json!({"scope":scope(s).await,"target":target,"version":"v2.4","evidence":"两端复测通过",
        "paths":[CODE],"confirm":true})
}

#[tokio::test]
async fn verification_requires_explicit_files_current_bytes_and_active_project_access() {
    let mut s = Scenario::new().await;
    let phone = make_mobile_peer("phone");
    let req = verification(&s).await;
    let init = snapshot_dir_sha256_tree(&s.dir.path().join("甲库"));
    let q = json!({"scope":req["scope"],"noteKey":req["target"]["noteKey"]});
    let blank = call(&s, LIST, q.clone()).await;
    assert_eq!(blank["target"], req["target"]);
    assert_eq!(blank["links"], json!([]));
    for paths in [
        json!([]),
        json!(["src"]),
        json!(["/tmp/a"]),
        json!(["src/*.rs"]),
        json!(["src/missing"]),
        json!(["../a"]),
        json!([".git/index"]),
        json!(["src\\sync.rs"]),
    ] {
        let mut bad = req.clone();
        bad["paths"] = paths;
        assert!(
            desktop_call::<_, Value>(&s.host, VERIFY, &bad)
                .await
                .is_err(),
            "{bad}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(s.dir.path().join("src"), s.dir.path().join("link")).unwrap();
        let mut bad = req.clone();
        bad["paths"] = json!(["link/同步 文件.rs"]);
        assert!(
            desktop_call::<_, Value>(&s.host, VERIFY, &bad)
                .await
                .is_err()
        );
    }
    for (path, change) in [
        ("/scope/kbId", json!(s.libraries[2])),
        ("/scope/hostId", json!("foreign")),
        ("/scope/projectId", json!("foreign")),
        ("/scope/projectId", Value::Null),
        ("/target/kbId", json!(s.libraries[1])),
        ("/target/contentSha256", json!("stale")),
        ("/target/revision", json!(91)),
        ("/target/relPath", json!("other.md")),
        ("/version", json!("  ")),
        ("/confirm", json!(false)),
    ] {
        let mut bad = req.clone();
        *bad.pointer_mut(path).unwrap() = change;
        assert!(
            mobile_call::<_, Value>(&s.host, &phone, VERIFY, &bad)
                .await
                .is_err(),
            "{path}"
        );
    }
    let r = call(&s, VERIFY, req.clone()).await;
    let link = &r["links"][0];
    assert_eq!(link["version"], "v2.4");
    assert_eq!(link["evidence"], "两端复测通过");
    assert_eq!(link["paths"], json!([CODE]));
    assert_eq!(link["target"], req["target"]);
    assert_eq!(r["pending"], 0);
    assert!(
        !r.to_string()
            .contains(&s.dir.path().to_string_lossy().to_string())
    );
    let on_phone: Value = mobile_call(&s.host, &phone, LIST, &q).await.unwrap();
    assert_eq!(on_phone["links"], r["links"]);
    assert_eq!(
        mobile_call::<_, Value>(&s.host, &phone, VERIFY, &req)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(snapshot_dir_sha256_tree(&s.dir.path().join("甲库")), init);
    let mut next = req.clone();
    next["expectedToken"] = link["token"].clone();
    fs::write(s.dir.path().join("甲库").join(NOTE), "更新过的原文").unwrap();
    assert!(
        desktop_call::<_, Value>(&s.host, VERIFY, &next)
            .await
            .is_err()
    );
    let page = call(&s, LIST, q.clone()).await;
    assert_eq!(page["links"][0]["sourceChanged"], true);
    let mut remove = json!({"scope":req["scope"],"noteKey":req["target"]["noteKey"],"token":link["token"],"confirm":false});
    assert!(
        desktop_call::<_, Value>(&s.host, REMOVE, &remove)
            .await
            .is_err()
    );
    remove["confirm"] = json!(true);
    let r: Value = mobile_call(&s.host, &phone, REMOVE, &remove).await.unwrap();
    assert_eq!(r["links"], json!([]));
    call(
        &s,
        desktop_only::KB_CONFIGURE,
        json!({"kbId":s.libraries[0],"globalEnabled":false}),
    )
    .await;
    assert!(
        mobile_call::<_, Value>(&s.host, &phone, LIST, &q)
            .await
            .is_err()
    );
    assert!(
        desktop_call::<_, Value>(&s.host, VERIFY, &req)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(s.dir.path().join("甲库").join(NOTE)).unwrap(),
        "更新过的原文"
    );
    s.host.shutdown().await;
}

pub(super) fn init_git(s: &Scenario) {
    let root = s.dir.path();
    // Only fixture source files belong to HEAD. Host profiles and the
    // registered Markdown folders must stay outside both checkpoints.
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join(".gitignore"),
        "*\n!src/\n!src/**\n!apps/\n!apps/**\n!crates/\n!crates/**\n!.gitignore\n",
    )
    .unwrap();
    fs::write(root.join("src/other.rs"), "initial").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "--all", "."],
        &["commit", "-qm", "fixture"],
    ] {
        let run = std::process::Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
    }
}
async fn change(s: &Scenario, path: &str, bytes: &str) {
    change_files(s, &[path], bytes).await;
}
pub(super) async fn change_files(s: &Scenario, paths: &[&str], bytes: &str) {
    let started: pigcode_protocol::methods::RunStartResult =
        desktop_call(&s.host, shared::RUN_START, &s.request(vec![]))
            .await
            .unwrap();
    s.control.endpoint().await;
    for path in paths {
        fs::write(s.dir.path().join(path), bytes).unwrap();
    }
    s.control.release.notify_one();
    let report = timeout(
        Duration::from_secs(15),
        s.host.scheduler().unwrap().wait_for_run(&started.run_id),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(report.status, RunStatus::Completed);
    assert!(!report.shared_worktree);
    assert_eq!(report.changed_paths.unwrap(), paths);
}
async fn badge(s: &Scenario) -> Value {
    let r = call(s, shared::KB_LIST, json!({})).await;
    r["kbs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["id"] == s.libraries[0].0)
        .unwrap()["reviewCounts"]
        .clone()
}
#[tokio::test]
async fn actual_checkpoint_diff_updates_one_badge_and_rejects_a_late_phone() {
    let mut s = Scenario::new().await;
    let phone = make_mobile_peer("phone");
    let mut req = verification(&s).await;
    init_git(&s);
    let init = snapshot_dir_sha256_tree(&s.dir.path().join("甲库"));
    let q = json!({"scope":req["scope"]});
    let first = call(&s, VERIFY, req.clone()).await;
    req["expectedToken"] = first["links"][0]["token"].clone();
    fs::write(s.dir.path().join(CODE), "external-before-run").unwrap();
    change(&s, "src/other.rs", "b").await;
    assert_eq!(call(&s, LIST, q.clone()).await["pending"], 0);
    assert!(badge(&s).await.is_null());
    change(&s, CODE, "c").await;
    let page: Value = mobile_call(&s.host, &phone, LIST, &q).await.unwrap();
    assert_eq!(page["pending"], 1);
    assert_eq!(page["links"][0]["changedPaths"], json!([CODE]));
    assert_eq!(page["links"][0]["changeCount"], 1);
    assert_eq!(
        badge(&s).await,
        json!([{"projectId":req["scope"]["projectId"],"pending":1,"openCases":0}])
    );
    assert_eq!(
        mobile_call::<_, Value>(&s.host, &phone, VERIFY, &req)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    req["expectedToken"] = page["links"][0]["token"].clone();
    req["version"] = json!("v2.5");
    let done: Value = mobile_call(&s.host, &phone, VERIFY, &req).await.unwrap();
    assert_eq!(done["pending"], 0);
    assert!(badge(&s).await.is_null());
    change(&s, CODE, "d").await;
    let new = call(&s, LIST, q).await;
    assert_eq!(new["pending"], 1);
    assert_eq!(new["links"][0]["version"], "v2.5");
    assert_ne!(new["links"][0]["token"], req["expectedToken"]);
    assert_eq!(snapshot_dir_sha256_tree(&s.dir.path().join("甲库")), init);
    assert_eq!(
        call(
            &s,
            shared::KB_HISTORY_LIST,
            json!({"kbId":s.libraries[0],"relPath":NOTE})
        )
        .await["snapshots"],
        json!([])
    );
    s.host.shutdown().await;
}

#[tokio::test]
async fn case_log_is_opt_in_and_does_not_copy_a_question_body_or_host_path() {
    const CASE: &str = "kb.review.case";
    let mut s = Scenario::new().await;
    let phone = make_mobile_peer("phone");
    let req = verification(&s).await;
    let q = json!({"scope":req["scope"]});
    let original = snapshot_dir_sha256_tree(&s.dir.path().join("甲库"));
    let secret = "不应被保存的查询 44444444";
    let ask=call(&s,shared::KB_ASK_PREPARE,json!({"scope":{"hostId":s.host.host_id(),"projectId":req["scope"]["projectId"],"kbIds":[s.libraries[0]]},"question":secret})).await;
    assert!(ask["sources"].as_array().unwrap().is_empty());
    assert_eq!(call(&s, LIST, q.clone()).await["cases"], json!([]));
    let mut p = json!({"scope":req["scope"],"action":"create","id":Uuid::new_v4(),"kind":"no_result","confirm":false,"question":secret,"body":"自动复制正文"});
    assert!(desktop_call::<_, Value>(&s.host, CASE, &p).await.is_err());
    p["confirm"] = json!(true);
    let page: Value = mobile_call(&s.host, &phone, CASE, &p).await.unwrap();
    assert_eq!(page["cases"][0]["label"], "");
    assert_eq!(page["openCases"], 1);
    assert_eq!(call(&s, CASE, p.clone()).await, page);
    for hidden in [
        secret,
        "自动复制正文",
        "甲库的正文",
        s.dir.path().to_str().unwrap(),
    ] {
        assert!(!page.to_string().contains(hidden));
    }
    let item = &page["cases"][0];
    let mut change = json!({"scope":req["scope"],"id":item["id"],"token":item["token"],"confirm":true,"action":"resolve"});
    let done = call(&s, CASE, change.clone()).await;
    assert_eq!(done["openCases"], 0);
    change["action"] = json!("reopen");
    assert!(
        mobile_call::<_, Value>(&s.host, &phone, CASE, &change)
            .await
            .is_err()
    );
    change["token"] = done["cases"][0]["token"].clone();
    let again: Value = mobile_call(&s.host, &phone, CASE, &change).await.unwrap();
    assert_eq!(again["openCases"], 1);
    for kind in ["wrong_citation", "incorrect", "outdated", "write_failure"] {
        p["kind"] = json!(kind);
        p["id"] = json!(Uuid::new_v4());
        p["target"] = req["target"].clone();
        p["label"] = json!("核对最新版本");
        call(&s, CASE, p.clone()).await;
    }
    let all = call(&s, LIST, q.clone()).await;
    assert_eq!(all["totalCases"], 5);
    assert_eq!(all["cases"][0]["relPath"], NOTE);
    assert_eq!(badge(&s).await[0]["openCases"], 5);
    let mut global = q.clone();
    global["scope"]["projectId"] = Value::Null;
    assert_eq!(call(&s, LIST, global).await["cases"], json!([]));
    let mut clear =
        json!({"scope":req["scope"],"action":"clear","token":page["caseToken"],"confirm":true});
    assert_eq!(
        desktop_call::<_, Value>(&s.host, CASE, &clear)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    clear["token"] = all["caseToken"].clone();
    assert_eq!(call(&s, CASE, clear).await["cases"], json!([]));
    assert!(badge(&s).await.is_null());
    assert_eq!(
        snapshot_dir_sha256_tree(&s.dir.path().join("甲库")),
        original
    );
    s.host.shutdown().await;
}

#[tokio::test]
async fn a_new_change_invalidates_a_prepared_answer_and_only_exposes_the_scoped_warning() {
    let mut s = Scenario::new().await;
    fs::write(
        s.dir.path().join("甲库").join(NOTE),
        "# 窗口\n\n离线窗口固定为 48 小时。 ^hours\n",
    )
    .unwrap();
    call(
        &s,
        desktop_only::KB_REINDEX,
        json!({"kbId":s.libraries[0],"fullRebuild":true}),
    )
    .await;
    let mut req = verification(&s).await;
    init_git(&s);
    let ask = json!({"scope":{"hostId":s.host.host_id(),"projectId":req["scope"]["projectId"],"kbIds":[s.libraries[0]]},"question":"离线窗口是多少小时？"});
    let answer = |p: &Value| json!({"askId":p["askId"],"sourceIds":[p["sources"][0]["sourceId"]]});
    call(&s, VERIFY, req.clone()).await;
    let first = call(&s, shared::KB_ASK_PREPARE, ask.clone()).await;
    assert_eq!(first["sources"][0]["review"]["version"], "v2.4");
    assert_eq!(first["sources"][0]["review"]["pending"], false);
    change(&s, CODE, "b").await;
    assert!(
        desktop_call::<_, Value>(&s.host, shared::KB_ASK_ANSWER, &answer(&first))
            .await
            .is_err()
    );
    let changed = call(&s, shared::KB_ASK_PREPARE, ask.clone()).await;
    let source = &changed["sources"][0];
    assert_eq!(source["review"]["pending"], true);
    assert!(changed["notice"].as_str().unwrap().contains("待复核"));
    assert!(!changed.to_string().contains(CODE) && !changed.to_string().contains("两端复测通过"));
    let result = call(&s, shared::KB_ASK_ANSWER, answer(&changed)).await;
    assert_eq!(result["modelUsed"], false);
    assert_eq!(result["status"], "sources_only");
    assert!(result["notice"].as_str().unwrap().contains("v2.4"));
    assert_eq!(result["claims"], json!([]));
    let open = call(
        &s,
        shared::KB_ASK_OPEN,
        json!({"askId":changed["askId"],"sourceId":source["sourceId"]}),
    )
    .await;
    assert_eq!(open["note"]["summary"]["noteKey"], req["target"]["noteKey"]);
    let mut other = ask.clone();
    other["scope"]["projectId"] = Value::Null;
    let unscoped = call(&s, shared::KB_ASK_PREPARE, other.clone()).await;
    assert_eq!(unscoped["sources"][0]["review"]["pending"], true);
    assert!(!unscoped.to_string().contains("v2.4"));
    let p = s
        .host
        .storage()
        .unwrap()
        .create_project(NewProject {
            id: None,
            root_path: s.dir.path().join("src").display().to_string(),
            name: "另一个项目".into(),
            created_at: None,
        })
        .await
        .unwrap();
    other["scope"]["projectId"] = json!(p.id);
    assert!(call(&s, shared::KB_ASK_PREPARE, other).await["sources"][0]["review"].is_null());
    let list = call(&s, LIST, json!({"scope":req["scope"]})).await;
    req["expectedToken"] = list["links"][0]["token"].clone();
    req["version"] = json!("v2.5");
    call(&s, VERIFY, req.clone()).await;
    let now = call(&s, shared::KB_ASK_PREPARE, ask).await;
    assert_eq!(now["sources"][0]["review"]["version"], "v2.5");
    assert_eq!(now["sources"][0]["review"]["pending"], false);
    assert!(
        s.control
            .prompts
            .lock()
            .unwrap()
            .iter()
            .all(|p| !p.contains(CODE) && !p.contains("两端复测通过"))
    );
    s.host.shutdown().await;
}

#[tokio::test]
async fn search_for_project_files_only_returns_explicit_relative_name_matches() {
    let mut s = Scenario::new().await;
    let req = verification(&s).await;
    init_git(&s);
    fs::write(s.dir.path().join("src/同步 未纳入.rs"), "private marker").unwrap();
    let mut p = json!({"scope":req["scope"],"query":"同步"});
    let r = call(&s, "kb.review.files", p.clone()).await;
    assert_eq!(r["paths"], json!([CODE]));
    assert_eq!(r["scope"], req["scope"]);
    assert_eq!(
        call(&s, LIST, json!({"scope":req["scope"]})).await["links"],
        json!([])
    );
    p["query"] = json!(" ");
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.review.files", &p)
            .await
            .is_err()
    );
    p["query"] = json!("src");
    p["scope"]["projectId"] = Value::Null;
    assert!(
        desktop_call::<_, Value>(&s.host, "kb.review.files", &p)
            .await
            .is_err()
    );
    s.host.shutdown().await;
}

#[tokio::test]
async fn overlapping_runs_on_one_working_tree_cannot_trigger_a_review() {
    let mut s = Scenario::new().await;
    let req = verification(&s).await;
    init_git(&s);
    let original = call(&s, VERIFY, req.clone()).await;
    let second = s
        .host
        .storage()
        .unwrap()
        .create_thread(NewThread {
            id: None,
            project_id: serde_json::from_value(req["scope"]["projectId"].clone()).unwrap(),
            parent_thread_id: None,
            worktree_id: None,
            title: "并行核对".into(),
            default_agent_id: "kb-capture-mock".into(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap();
    let mut runs = Vec::new();
    for t in [s.thread.clone(), second.id] {
        let mut p = s.request(vec![]);
        p["threadId"] = json!(t);
        let started: pigcode_protocol::methods::RunStartResult =
            desktop_call(&s.host, shared::RUN_START, &p).await.unwrap();
        s.control.endpoint().await;
        runs.push(started.run_id);
    }
    fs::write(s.dir.path().join(CODE), "overlap").unwrap();
    s.control.release.notify_waiters();
    for id in runs {
        let r = timeout(
            Duration::from_secs(15),
            s.host.scheduler().unwrap().wait_for_run(&id),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(r.shared_worktree && r.changed_paths.is_none());
    }
    assert_eq!(
        call(&s, LIST, json!({"scope":req["scope"]})).await,
        original
    );
    assert!(badge(&s).await.is_null());
    s.host.shutdown().await;
}

#[tokio::test]
async fn independent_pages_keep_their_scope_and_never_silently_drop_a_case() {
    let mut s = Scenario::new().await;
    let phone = make_mobile_peer("phone");
    let mut req = verification(&s).await;
    let mut expected = std::collections::BTreeSet::new();
    for i in 0..31 {
        let file = format!("手册/联调 {i}.md");
        fs::write(
            s.dir.path().join("甲库").join(&file),
            format!("第 {i} 篇独立手册"),
        )
        .unwrap();
        expected.insert(file);
    }
    call(
        &s,
        desktop_only::KB_REINDEX,
        json!({"kbId":s.libraries[0],"fullRebuild":true}),
    )
    .await;
    for file in &expected {
        let pin = s.pin(0, file).await;
        let p = call(
            &s,
            LIST,
            json!({"scope":req["scope"],"noteKey":pin["noteKey"]}),
        )
        .await;
        req["target"] = p["target"].clone();
        req["evidence"] = json!("明".repeat(500));
        call(&s, VERIFY, req.clone()).await;
        call(&s,"kb.review.case",json!({"scope":req["scope"],"action":"create","id":Uuid::new_v4(),"kind":"incorrect","label":file,"confirm":true})).await;
    }
    for (items, key, offset, next) in [
        ("cases", "label", "caseOffset", "nextCaseOffset"),
        ("links", "relPath", "offset", "nextOffset"),
    ] {
        let mut q = json!({"scope":req["scope"]});
        let mut seen = std::collections::BTreeSet::new();
        loop {
            let page: Value = mobile_call(&s.host, &phone, LIST, &q).await.unwrap();
            assert_eq!(page["totalCases"], 31);
            assert_eq!(page["totalLinks"], 31);
            assert_eq!(page["openCases"], 31);
            assert_eq!(page["pending"], 0);
            assert!(page.to_string().len() < 48_000);
            for item in page[items].as_array().unwrap() {
                assert!(seen.insert(item[key].as_str().unwrap().to_owned()));
            }
            if page[next].is_null() {
                break;
            }
            q[offset] = page[next].clone();
        }
        assert_eq!(seen, expected);
    }
    let pin = s.pin(0, expected.last().unwrap()).await;
    let focused = call(
        &s,
        LIST,
        json!({"scope":req["scope"],"noteKey":pin["noteKey"]}),
    )
    .await;
    assert_eq!(focused["links"][0]["target"], focused["target"]);
    assert_eq!(focused["links"].as_array().unwrap().len(), 1);
    assert!(focused["nextOffset"].is_null());
    s.host.shutdown().await;
}

#[tokio::test]
async fn a_manual_correction_needs_a_new_check_and_is_the_only_markdown_write() {
    let mut s = Scenario::new().await;
    let mut req = verification(&s).await;
    init_git(&s);
    call(&s, VERIFY, req.clone()).await;
    change(&s, CODE, "new").await;
    let key = json!({"scope":req["scope"],"noteKey":req["target"]["noteKey"]});
    let pending = call(&s, LIST, key.clone()).await;
    req["expectedToken"] = pending["links"][0]["token"].clone();
    let edited = "# 部署说明\n\n重连需要保留两个版本。";
    let file = s.dir.path().join("甲库").join(NOTE);
    let v=call(&s,shared::KB_NOTE_UPDATE,json!({"kbId":s.libraries[0],"relPath":NOTE,
        "baseRevision":req["target"]["revision"],"expectedSha256":req["target"]["contentSha256"],"rawContent":edited})).await;
    assert_eq!(v["note"]["rawContent"], edited);
    assert_eq!(
        desktop_call::<_, Value>(&s.host, VERIFY, &req)
            .await
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    let after_edit = call(&s, LIST, key).await;
    assert_eq!(after_edit["pending"], 1);
    assert_eq!(after_edit["links"][0]["sourceChanged"], true);
    req["target"] = after_edit["target"].clone();
    req["version"] = json!("v2.5");
    let after_check = call(&s, VERIFY, req).await;
    assert_eq!(after_check["pending"], 0);
    assert_eq!(after_check["links"][0]["sourceChanged"], false);
    assert_eq!(after_check["links"][0]["version"], "v2.5");
    assert_eq!(fs::read_to_string(file).unwrap(), edited);
    let history = call(
        &s,
        shared::KB_HISTORY_LIST,
        json!({"kbId":s.libraries[0],"relPath":NOTE}),
    )
    .await;
    assert_eq!(history["snapshots"].as_array().unwrap().len(), 1);
    s.host.shutdown().await;
}
