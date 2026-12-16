//! Automated replay of ten public fixes. This checks a fresh thread's
//! evidence path, not the time a human reader needs to reach a conclusion.
use super::*;

#[tokio::test]
async fn fresh_thread_can_recover_the_conclusion_fix_evidence_and_retest_steps() {
    replay(false).await;
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
#[ignore = "requires the verified local reader"]
async fn fresh_thread_answers_from_the_updated_manual() {
    replay(true).await;
}

async fn replay(model: bool) {
    let data = include_str!("../../../../fixtures/kb_manual/reuse.json");
    assert_eq!(
        sha256_hex(data.as_bytes()),
        "074a6b661c50fcd522a4776e2061570fe95f496f9d968d8e6f9b297e0db4154d"
    );
    let cases: Vec<Value> = serde_json::from_str(data).unwrap();
    assert_eq!(cases.len(), 10);
    let mut s = Scenario::new().await;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if model {
        use_reader(&s)
    }
    let kb = &s.libraries[0];
    let root = s.dir.path().join("甲库");
    for case in &cases {
        let title = case["title"].as_str().unwrap();
        fs::write(
            root.join(format!("手册/{title}.md")),
            format!("# {title}\n\n## 处理结论\n\n尚待复核。\n\n## 关联事项\n\n无\n"),
        )
        .unwrap();
    }
    call(
        &s,
        desktop_only::KB_REINDEX,
        json!({"kbId":kb,"fullRebuild":true}),
    )
    .await;
    for case in &cases {
        let path = format!("手册/{}.md", case["title"].as_str().unwrap());
        let (run, _, _) = s.run(4, case["conclusion"].as_str().unwrap()).await;
        let draft = s.preview(&run, json!({})).await.unwrap();
        let source = &draft["source"];
        let pin = s.pin(0, &path).await;
        let outline = call(
            &s,
            "kb.manual.outline",
            json!({"source":source,"kbId":kb,"noteKey":pin["noteKey"]}),
        )
        .await;
        let edit = json!({"source":source,"target":outline["target"],"action":"replace","sectionId":outline["sections"][1]["id"],
            "body":case["conclusion"],"evidence":format!("{} · {}",case["path"].as_str().unwrap(),case["test"].as_str().unwrap()),
            "version":format!("修复提交 {}",case["fix"].as_str().unwrap()),"verification":case["steps"]});
        let preview = call(&s, "kb.manual.review", edit).await;
        let saved = call(
            &s,
            "kb.manual.commit",
            json!({"key":preview["key"],"confirm":true}),
        )
        .await;
        assert!(saved["receipt"]["current"].as_bool().unwrap());
    }
    let mut passes = 0;
    let project = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let before = snapshot_dir_sha256_tree(&root);
    for case in &cases {
        let fresh = another_thread(&s).await;
        let start = std::time::Instant::now();
        let query = json!({"question":case["problem"],"scope":{"hostId":s.host.host_id(),"kbIds":[kb],"projectId":project,"threadId":fresh}});
        let p = call(&s, shared::KB_ASK_PREPARE, query).await;
        let sources = p["sources"].as_array().unwrap();
        let mut selected = sources.first();
        let mut grounded = true;
        let mut decision = Value::Null;
        if model {
            let answer=call(&s,shared::KB_ASK_ANSWER,json!({"askId":p["askId"],"sourceIds":sources.iter().map(|src| &src["sourceId"]).collect::<Vec<_>>() })).await;
            let claim = &answer["claims"][0];
            grounded = answer["modelUsed"] == true
                && answer["status"] == "answered"
                && claim["text"] == case["conclusion"];
            selected = sources
                .iter()
                .find(|src| src["sourceId"] == claim["sourceId"]);
            decision =
                json!({"status":answer["status"],"notice":answer["notice"],"quote":claim["text"]});
        }
        let mut located = false;
        if let Some(selected) = selected {
            let opened = call(
                &s,
                shared::KB_ASK_OPEN,
                json!({"askId":p["askId"],"sourceId":selected["sourceId"]}),
            )
            .await;
            let note = &opened["note"];
            let body = note["body"].as_str().unwrap();
            located = opened["state"] == "current"
                && selected["excerpt"] == case["conclusion"]
                && note["summary"]["relPath"]
                    == format!("手册/{}.md", case["title"].as_str().unwrap())
                && ["conclusion", "fix", "test", "steps"]
                    .iter()
                    .all(|f| body.contains(case[*f].as_str().unwrap()))
                && !body.contains("尚待复核");
        }
        let elapsed = start.elapsed();
        let passed = grounded && located && elapsed < Duration::from_secs(120);
        if !passed {
            println!(
                "REUSE_MISS {}",
                json!({"question":case["problem"],"decision":decision,"sources":sources.iter().map(|s|json!([s["excerpt"],s["hit"]["score"]])).collect::<Vec<_>>() })
            );
        }
        println!(
            "REUSE_ROW {}",
            json!({"title":case["title"],"model":model,"original":located,"pass":passed,"elapsedMs":elapsed.as_millis(),"first":sources.first().map(|s|&s["hit"]["note"]["relPath"])})
        );
        passes += usize::from(passed);
        call(&s, shared::KB_ASK_RELEASE, json!({"askId":p["askId"]})).await;
    }
    assert_eq!(before, snapshot_dir_sha256_tree(&root));
    assert!(s.control.prompts.lock().unwrap().is_empty());
    s.host.shutdown().await;
    println!("REUSE_SCORE {passes}/10 model={model}");
    assert!(passes >= 8);
}
