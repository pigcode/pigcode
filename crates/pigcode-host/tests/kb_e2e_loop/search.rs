//! Exercise the same RPC and tool paths as the desktop and mobile clients.
use super::*;

async fn fixture_library(s: &Scenario) -> KbId {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
    let record: KbRegisterResult = desktop_call(
        &s.host,
        desktop_only::KB_REGISTER,
        &json!({"rootPath":source,"globalEnabled":true,"defaultAgentPolicy":"read_only"}),
    )
    .await
    .unwrap();
    record.kb.id
}

#[tokio::test]
async fn questions_and_property_filters_agree_across_clients() {
    let mut s = Scenario::new().await;
    let kb = fixture_library(&s).await;
    let peer = make_mobile_peer("reader");
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../../fixtures/kb_search/starter.json")).unwrap();
    for case in &cases {
        for (key, limit) in [("keywords", 1), ("question", 3)] {
            let req = json!({"kbId":kb,"query":{"text":case[key],"matchAll":true,"limit":limit}});
            let desktop: KbSearchResult = desktop_call(&s.host, shared::KB_SEARCH, &req)
                .await
                .unwrap();
            let phone: KbSearchResult = mobile_call(&s.host, &peer, shared::KB_SEARCH, &req)
                .await
                .unwrap();
            assert_eq!(desktop, phone);
            let hit = phone
                .hits
                .iter()
                .find(|h| h.note.title == case["note"])
                .unwrap();
            assert!(!hit.via_graph() && !hit.matched_terms.is_empty());
            if key == "question" {
                let location = hit.passage.as_ref().expect("position");
                let anchor = hit.matched_anchor.as_ref().expect("anchor");
                let excerpt: KbNoteReadResult = mobile_call(
                    &s.host,
                    &peer,
                    shared::KB_NOTE_READ,
                    &json!({"kbId":kb,"noteKey":hit.note.note_key,"anchor":anchor}),
                )
                .await
                .unwrap();
                assert_eq!(excerpt.note.raw_content, excerpt.note.body);
                assert!(
                    excerpt
                        .note
                        .body
                        .contains(case["evidence"].as_str().unwrap())
                );
                assert_eq!(
                    sha256_hex(excerpt.note.body.as_bytes()),
                    location.block_sha256
                );
                assert_eq!(
                    hit.note.content_sha256.as_ref(),
                    Some(&excerpt.note.content_sha256)
                );
                println!(
                    "{} -> {} · {} · {:?}",
                    case[key], hit.note.title, location.block_index, hit.matched_terms
                );
            }
        }
    }
    for (owner, title) in [
        ("小林", "验证离线恢复"),
        ("阿宁", "复查深色模式"),
        ("小陶", "核对更新说明"),
    ] {
        let filter = json!({"kind":"condition","field":"owner","cmp":"eq","value":owner});
        let req = json!({"kbId":kb,"query":{"filter":filter,"tags":["发布"],"noteTypes":["task"],"matchAll":true}});
        let page: KbSearchResult = mobile_call(&s.host, &peer, shared::KB_SEARCH, &req)
            .await
            .unwrap();
        assert_eq!(page.total_count, 1, "{owner}");
        assert_eq!(page.hits[0].note.title, title);
        assert!(
            page.hits[0]
                .matched_fields
                .iter()
                .any(|f| f == "properties")
        );
        let excluded: KbSearchResult = desktop_call(
            &s.host,
            shared::KB_SEARCH,
            &json!({"kbId":kb,"query":{"text":"地铁","filter":filter,"matchAll":false}}),
        )
        .await
        .unwrap();
        assert_eq!(
            excluded.total_count, 0,
            "non-matching sources must not seed related results"
        );
    }
    let mention: KbSearchResult = desktop_call(
        &s.host,
        shared::KB_SEARCH,
        &json!({"kbId":kb,"query":{"text":"小林","matchAll":true}}),
    )
    .await
    .unwrap();
    assert_eq!(mention.hits[0].note.title, "草稿为什么消失了");
    assert_eq!(mention.total_count, 1);
    s.host.shutdown().await;
}

#[tokio::test]
async fn composer_reaches_beyond_recents_with_project_and_host_isolation() {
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
    let a = &s.libraries[0];
    let hidden = &s.libraries[2];
    for (dir, id) in [("甲库", a), ("不可见库", hidden)] {
        let root = s.dir.path().join(dir);
        fs::write(root.join("zz-旧笔记.md"),"---\naliases: [路由手册]\n---\n# 网关\n\n## 重试策略\n\n退避时长由 RETRY_BACKOFF 设置。 ^retry").unwrap();
        for i in 0..70 {
            fs::write(root.join(format!("a-{i:02}.md")), "近期新增").unwrap();
        }
        let _: Value = desktop_call(
            &s.host,
            desktop_only::KB_REINDEX,
            &json!({"kbId":id,"fullRebuild":true}),
        )
        .await
        .unwrap();
    }
    let first: KbSearchResult = desktop_call(
        &s.host,
        shared::KB_SEARCH,
        &json!({"kbId":a,"query":{"includeSnippets":false,"limit":48}}),
    )
    .await
    .unwrap();
    assert!(
        first
            .hits
            .iter()
            .all(|h| h.note.rel_path != "zz-旧笔记.md" && h.passage.is_none())
    );
    let peer = make_mobile_peer("target");
    let mut query = json!({"kbIds":[a,hidden],"query":{"mentionScope":{"hostId":s.host.host_id(),"projectId":project},"text":"重试策略","matchAll":true}});
    for text in ["重试策略", "路由手册", "RETRY_BACKOFF", "zz-旧笔记.md"] {
        query["query"]["text"] = json!(text);
        let result: KbSearchResult = mobile_call(&s.host, &peer, shared::KB_SEARCH, &query)
            .await
            .unwrap();
        assert_eq!(result.total_count, 1);
        assert_eq!(result.hits[0].kb_id, *a);
        if text == "RETRY_BACKOFF" {
            assert_eq!(result.hits[0].matched_anchor.as_deref(), Some("^retry"));
            assert_eq!(
                result.hits[0].passage.as_ref().unwrap().headings,
                ["网关", "重试策略"]
            );
        }
    }
    let params = json!({"kbId":hidden,"projectId":project});
    let _: Value = desktop_call(&s.host, desktop_only::KB_MOUNT_PROJECT, &params)
        .await
        .unwrap();
    let result: KbSearchResult = desktop_call(&s.host, shared::KB_SEARCH, &query)
        .await
        .unwrap();
    assert_eq!(result.total_count, 2);
    let _: Value = desktop_call(&s.host, desktop_only::KB_UNMOUNT_PROJECT, &params)
        .await
        .unwrap();
    let result: KbSearchResult = desktop_call(&s.host, shared::KB_SEARCH, &query)
        .await
        .unwrap();
    assert_eq!(result.total_count, 1);
    query["query"]["mentionScope"]["hostId"] = json!("other");
    assert!(
        desktop_call::<_, Value>(&s.host, shared::KB_SEARCH, &query)
            .await
            .is_err()
    );
    s.host.shutdown().await;
}
#[tokio::test]
async fn agent_reads_only_the_bound_excerpt_and_rejects_an_updated_source() {
    let mut s = Scenario::new().await;
    let kb = fixture_library(&s).await;
    let path = "手册/发布检查清单.md";
    let pin = s.pin_from_search(&kb, path, "两份内容").await;
    assert_eq!(pin["anchor"], "^both-versions");
    let started: pigcode_protocol::methods::RunStartResult =
        desktop_call(&s.host, shared::RUN_START, &s.request(vec![pin.clone()]))
            .await
            .unwrap();
    let ep = s.control.endpoint().await;
    let prompt = s.control.prompts.lock().unwrap()[0].clone();
    assert!(prompt.contains("excerpt") && prompt.contains("^both-versions"));
    assert!(!prompt.contains("两份内容都应该"));
    let mut request = json!({"kbId":kb,"noteKey":pin["noteKey"],"anchor":pin["anchor"],"mode":"excerpt","contentSha256":pin["contentSha256"]});
    let result = mcp_call_tool(&ep, 31, "kb_read_note", request.clone()).await;
    let excerpt = parse_mcp_ok_json(&result);
    let note = &excerpt["note"];
    assert_eq!(note["hostId"], json!(s.host.host_id()));
    assert_eq!(note["kbId"], kb.0);
    assert_eq!(note["noteKey"], pin["noteKey"]);
    assert_eq!(note["contentSha256"], pin["contentSha256"]);
    assert!(note["revision"].is_number());
    assert!(note["body"].as_str().unwrap().contains("两份内容都应该"));
    assert!(note.get("rawContent").is_none());
    assert!(!result.to_string().contains("对比度"));
    request.as_object_mut().unwrap().remove("mode");
    let compatible = mcp_call_tool(&ep, 32, "kb_read_note", request.clone()).await;
    assert!(!compatible.to_string().contains("对比度"));
    let implicit = mcp_call_tool(
        &ep,
        38,
        "kb_read_note",
        json!({"kbId":kb,"noteKey":pin["noteKey"]}),
    )
    .await;
    assert_eq!(parse_mcp_ok_json(&implicit)["note"]["body"], note["body"]);
    assert!(!implicit.to_string().contains("对比度"));
    let full = mcp_call_tool(
        &ep,
        33,
        "kb_read_note",
        json!({"kbId":kb,"relPath":path,"mode":"full"}),
    )
    .await;
    assert!(
        parse_mcp_ok_json(&full)["note"]["rawContent"]
            .as_str()
            .unwrap()
            .contains("对比度")
    );
    request["contentSha256"] = json!("old");
    let denied = mcp_call_tool(&ep, 34, "kb_read_note", request).await;
    assert!(!denied.to_string().contains("两份内容都应该"));
    let denied = mcp_call_tool(
        &ep,
        35,
        "kb_read_note",
        json!({"kbId":kb,"relPath":path,"mode":"excerpt"}),
    )
    .await;
    assert!(!denied.to_string().contains("对比度"));
    let query = mcp_call_tool(
        &ep,
        36,
        "kb_search",
        json!({"kbId":kb,"text":"两份内容","matchAll":false}),
    )
    .await;
    let list: KbSearchResult = serde_json::from_value(parse_mcp_ok_json(&query)).unwrap();
    assert_eq!(
        list.hits[0].matched_anchor.as_deref(),
        Some("^both-versions")
    );
    assert!(
        list.hits
            .iter()
            .skip(1)
            .any(|h| h.via_graph() && h.passage.is_none() && h.matched_terms.is_empty())
    );
    s.control.release.notify_one();
    assert_eq!(s.wait(&started.run_id).await, RunStatus::Completed);
    s.host.shutdown().await;
}

impl Scenario {
    async fn pin_from_search(&self, kb: &KbId, path: &str, text: &str) -> Value {
        let page: KbSearchResult = desktop_call(
            &self.host,
            shared::KB_SEARCH,
            &json!({"kbId":kb,"query":{"text":text,"matchAll":true}}),
        )
        .await
        .unwrap();
        let h = page.hits.iter().find(|h| h.note.rel_path == path).unwrap();
        json!({"kind":"note","hostId":self.host.host_id(),"kbId":kb,"noteKey":h.note.note_key,"value":path,"anchor":h.matched_anchor,"contentSha256":h.note.content_sha256})
    }
}

#[tokio::test]
async fn generated_paragraph_anchors_never_retarget_an_edited_note() {
    let mut s = Scenario::new().await;
    let kb = &s.libraries[0];
    let path = "说明.md";
    let _:Value=desktop_call(&s.host,shared::KB_NOTE_CREATE,&json!({"kbId":kb,"relPath":path,"properties":{"owner":"阿宁"},"body":"# 部署\n\n## 复核\n\n旧结论\n\n# 回滚\n\n## 复核\n\n核对状态码\n\n## 其他\n\n无关段落"})).await.unwrap();
    let pin = s.pin_from_search(kb, path, "状态码").await;
    assert!(pin["anchor"].as_str().unwrap().starts_with("block:"));
    let ask = json!({"kbId":kb,"relPath":path,"anchor":pin["anchor"]});
    let res: KbNoteReadResult = desktop_call(&s.host, shared::KB_NOTE_READ, &ask)
        .await
        .unwrap();
    assert_eq!(res.note.body, "核对状态码");
    assert!(res.note.properties.is_empty());
    assert!(
        desktop_call::<_, Value>(
            &s.host,
            shared::KB_NOTE_READ,
            &json!({"kbId":kb,"relPath":path,"anchor":"#复核"})
        )
        .await
        .is_err()
    );
    let target = s.dir.path().join("甲库").join(path);
    let raw = fs::read_to_string(&target).unwrap();
    fs::write(&target, raw.replace("核对状态码", "替代段落")).unwrap();
    assert!(
        desktop_call::<_, Value>(&s.host, shared::KB_NOTE_READ, &ask)
            .await
            .is_err()
    );
    assert!(
        desktop_call::<_, Value>(&s.host, shared::RUN_START, &s.request(vec![pin]))
            .await
            .is_err()
    );
    assert!(s.control.prompts.lock().unwrap().is_empty());
    s.host.shutdown().await;
}
