//! A plan can be inspected and abandoned without touching the destination.
use super::*;
const PREVIEW: &str = "kb.setup.preview";
const CONFIRM: &str = "kb.setup.confirm";

async fn call(host: &HostRuntime, method: &str, args: Value) -> Value {
    desktop_call(host, method, &args).await.unwrap()
}

#[tokio::test]
async fn sample_is_embedded_previewed_and_copied_once_only_after_desktop_confirmation() {
    let dir = TempDir::new().unwrap();
    let mut h = boot_test_host(dir.path()).await;
    let phone = make_mobile_peer("phone");
    let request = json!({"hostId":h.host_id(),"kind":"example"});
    let preview = call(&h, PREVIEW, request.clone()).await;
    let path = Path::new(preview["rootPath"].as_str().unwrap());
    assert!(!path.exists());
    assert_eq!(preview["globalEnabled"], true);
    assert_eq!(preview["notes"].as_array().unwrap().len(), 6);
    assert!(
        preview["excerpt"]
            .as_str()
            .unwrap()
            .contains("发布检查清单")
    );
    assert_eq!(call(&h, shared::KB_LIST, json!({})).await["kbs"], json!([]));
    let mut req = json!({"hostId":h.host_id(),"ticket":preview["ticket"],"confirm":false});
    assert!(desktop_call::<_, Value>(&h, CONFIRM, &req).await.is_err());
    req["confirm"] = json!(true);
    assert!(
        mobile_call::<_, Value>(&h, &phone, PREVIEW, &request)
            .await
            .is_err()
    );
    assert!(
        mobile_call::<_, Value>(&h, &phone, CONFIRM, &req)
            .await
            .is_err()
    );
    assert!(!path.exists());
    let result = call(&h, CONFIRM, req.clone()).await;
    let kb = &result["kb"];
    assert_eq!(kb["rootPath"], preview["rootPath"]);
    assert_eq!(kb["noteCount"], 6);
    assert_eq!(kb["defaultAgentPolicy"], "read_only");
    assert_eq!(result["entry"], "从这里开始.md");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
    assert_eq!(
        snapshot_dir_sha256_tree(path),
        snapshot_dir_sha256_tree(&source)
    );
    let again = call(&h, CONFIRM, req).await;
    assert_eq!(again["kb"]["id"], kb["id"]);
    assert_eq!(
        call(&h, shared::KB_LIST, json!({})).await["kbs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    fs::write(path.join("从这里开始.md"), "保留我自己的改动").unwrap();
    let next = call(&h, PREVIEW, request).await;
    assert_ne!(next["rootPath"], preview["rootPath"]);
    let collision = Path::new(next["rootPath"].as_str().unwrap());
    fs::create_dir(collision).unwrap();
    fs::write(collision.join("旧稿.md"), "不要覆盖").unwrap();
    let blocked = json!({"hostId":h.host_id(),"ticket":next["ticket"],"confirm":true});
    assert!(
        desktop_call::<_, Value>(&h, CONFIRM, &blocked)
            .await
            .is_err()
    );
    assert_eq!(fs::read_dir(collision).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(path.join("从这里开始.md")).unwrap(),
        "保留我自己的改动"
    );
    h.shutdown().await;
}

#[tokio::test]
async fn project_docs_are_previewed_and_mounted_in_place_only_for_the_right_project() {
    use pigcode_host::storage::NewProject;
    let dir = TempDir::new().unwrap();
    let mut h = boot_test_host(dir.path()).await;
    let mut ids = Vec::new();
    for name in ["应用", "别的项目"] {
        let path = dir.path().join(name);
        fs::create_dir(&path).unwrap();
        ids.push(
            h.storage()
                .unwrap()
                .create_project(NewProject {
                    id: None,
                    root_path: path.display().to_string(),
                    name: name.into(),
                    created_at: None,
                })
                .await
                .unwrap()
                .id,
        );
    }
    let docs = dir.path().join("应用/docs");
    let query = json!({"hostId":h.host_id(),"projectId":ids[0],"kind":"project_docs"});
    assert!(desktop_call::<_, Value>(&h, PREVIEW, &query).await.is_err());
    assert!(!docs.exists());
    fs::create_dir_all(docs.join("指南")).unwrap();
    fs::write(docs.join("README.md"), "# 开发流程\n\n保留空行。\r\n").unwrap();
    fs::write(docs.join("指南/发布.md"), "另一篇文档").unwrap();
    let before = snapshot_dir_sha256_tree(&docs);
    let preview = call(&h, PREVIEW, query.clone()).await;
    assert_eq!(preview["notes"], json!(["README.md", "指南/发布.md"]));
    assert_eq!(preview["globalEnabled"], false);
    assert!(preview["excerpt"].as_str().unwrap().contains("开发流程"));
    assert_eq!(snapshot_dir_sha256_tree(&docs), before);
    let confirm = |p: &Value| json!({"hostId":h.host_id(),"ticket":p["ticket"],"confirm":true});
    fs::write(docs.join("README.md"), "# 新的内容").unwrap();
    assert!(
        desktop_call::<_, Value>(&h, CONFIRM, &confirm(&preview))
            .await
            .is_err()
    );
    let current = call(&h, PREVIEW, query.clone()).await;
    let expected = snapshot_dir_sha256_tree(&docs);
    let res = call(&h, CONFIRM, confirm(&current)).await;
    assert_eq!(res["kb"]["globalEnabled"], false);
    assert_eq!(res["kb"]["mountedProjects"][0]["projectId"], ids[0].0);
    assert_eq!(res["entry"], "README.md");
    assert_eq!(res["kb"]["noteCount"], 2);
    assert_eq!(
        call(&h, shared::KB_LIST, json!({"projectId":ids[1]})).await["kbs"],
        json!([])
    );
    assert_eq!(
        call(&h, shared::KB_LIST, json!({"projectId":ids[0]})).await["kbs"][0]["id"],
        res["kb"]["id"]
    );
    assert_eq!(snapshot_dir_sha256_tree(&docs), expected);
    assert!(!docs.join(".pigcode-kb").exists());
    assert!(desktop_call::<_, Value>(&h, PREVIEW, &query).await.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&docs, dir.path().join("别的项目/docs")).unwrap();
        assert!(
            desktop_call::<_, Value>(
                &h,
                PREVIEW,
                &json!({"hostId":h.host_id(),"projectId":ids[1],"kind":"project_docs"})
            )
            .await
            .is_err()
        );
    }
    h.shutdown().await;
}

#[tokio::test]
async fn each_device_can_open_a_board_before_its_own_last_page_and_filter_the_entire_scope() {
    let dir = TempDir::new().unwrap();
    let mut h = boot_test_host(dir.path()).await;
    let phone = make_mobile_peer("reader");
    let p = call(&h, PREVIEW, json!({"hostId":h.host_id(),"kind":"example"})).await;
    let kb = call(
        &h,
        CONFIRM,
        json!({"hostId":h.host_id(),"ticket":p["ticket"],"confirm":true}),
    )
    .await["kb"]
        .clone();
    let folder = Path::new(kb["rootPath"].as_str().unwrap()).join("任务");
    for n in 0..105 {
        let owner = if n == 104 { "联调末页" } else { "本地" };
        fs::write(
            folder.join(format!("任务{n:03}.md")),
            format!(
                "---\ntype: task\nstatus: todo\nowner: {owner}\npriority: {}\n---\n",
                n + 50
            ),
        )
        .unwrap();
    }
    call(
        &h,
        desktop_only::KB_REINDEX,
        json!({"kbId":kb["id"],"fullRebuild":true}),
    )
    .await;
    let view = call(&h, shared::KB_VIEW_LIST, json!({"kbId":kb["id"]})).await["views"][0].clone();
    let mut req = json!({"kbId":kb["id"],"view":view,"text":"","limit":10});
    let op = "kb.board.page";
    let first: Value = mobile_call(&h, &phone, op, &req).await.unwrap();
    assert_eq!(first["totalCount"], 108);
    assert_eq!(first["sourceCount"], 108);
    assert_eq!(first["columns"][0]["group"]["key"], "todo");
    assert_eq!(
        first["columns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["group"]["rows"].as_array().map_or(0, Vec::len))
            .sum::<usize>(),
        10
    );
    assert!(!first.to_string().contains("联调末页"));
    let cursor = &first["columns"][0]["nextCursor"];
    assert!(cursor.is_string());
    req["cursor"] = cursor.clone();
    let second: Value = mobile_call(&h, &phone, op, &req).await.unwrap();
    assert_eq!(second["columns"].as_array().unwrap().len(), 1);
    assert_eq!(
        second["columns"][0]["group"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    req["text"] = json!("联调末页");
    assert!(desktop_call::<_, Value>(&h, op, &req).await.is_err());
    req["cursor"] = Value::Null;
    let filtered = call(&h, op, req).await;
    assert_eq!(filtered["totalCount"], 1);
    assert_eq!(filtered["sourceCount"], 108);
    assert_eq!(
        filtered["columns"][0]["group"]["rows"][0]["note"]["relPath"],
        "任务/任务104.md"
    );
    assert_eq!(
        call(&h, shared::KB_VIEW_LIST, json!({"kbId":kb["id"]})).await["views"][0],
        view
    );
    h.shutdown().await;
}
