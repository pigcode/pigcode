//! Automated replay of ten public fixes. This checks a fresh thread's
//! evidence path, not the time a human reader needs to reach a conclusion.
use super::*;

#[tokio::test]
async fn fresh_thread_can_recover_the_conclusion_fix_evidence_and_retest_steps() {
    replay(REUSE, false).await;
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
#[ignore = "requires the verified local reader"]
async fn fresh_thread_answers_from_the_updated_manual() {
    replay(REUSE, true).await;
}

#[derive(Clone, Copy)]
struct Sample {
    name: &'static str,
    data: &'static str,
    digest: &'static str,
}
const REUSE: Sample = Sample {
    name: "reuse",
    data: include_str!("../../../../fixtures/kb_manual/reuse.json"),
    digest: "074a6b661c50fcd522a4776e2061570fe95f496f9d968d8e6f9b297e0db4154d",
};
const PILOT: Sample = Sample {
    name: "pilot",
    data: include_str!("../../../../fixtures/kb_manual/pilot.json"),
    digest: "8460c307a278fb417a0bef7403cdfa5f4d8ec11542563b7eaa0d876eb7604be3",
};

#[tokio::test]
async fn pilot_finds_evidence_in_an_independent_set_of_fixes() {
    replay(PILOT, false).await;
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
#[ignore = "requires the verified local reader"]
async fn pilot_answers_from_a_new_conversation() {
    replay(PILOT, true).await;
}

async fn updated_manuals(s: &Scenario, sample: Sample) -> Vec<Value> {
    let data = sample.data;
    assert_eq!(sha256_hex(data.as_bytes()), sample.digest);
    let cases: Vec<Value> = serde_json::from_str(data).unwrap();
    assert_eq!(cases.len(), 10);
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
        s,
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
            s,
            "kb.manual.outline",
            json!({"source":source,"kbId":kb,"noteKey":pin["noteKey"]}),
        )
        .await;
        let edit = json!({"source":source,"target":outline["target"],"action":"replace","sectionId":outline["sections"][1]["id"],
            "body":case["conclusion"],"evidence":format!("{} · {}",case["path"].as_str().unwrap(),case["test"].as_str().unwrap()),
            "version":format!("修复提交 {}",case["fix"].as_str().unwrap()),"verification":case["steps"]});
        let preview = call(s, "kb.manual.review", edit).await;
        let saved = call(
            s,
            "kb.manual.commit",
            json!({"key":preview["key"],"confirm":true}),
        )
        .await;
        assert!(saved["receipt"]["current"].as_bool().unwrap());
    }
    cases
}

async fn replay(sample: Sample, model: bool) {
    let mut s = Scenario::new().await;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if model {
        use_reader(&s)
    }
    let cases = updated_manuals(&s, sample).await;
    let kb = &s.libraries[0];
    let root = s.dir.path().join("甲库");
    let mut passes = 0;
    println!("REUSE_SET {}", sample.name);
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

/// Re-use the same ten reviewed manuals. Three share one test file. First
/// edit only that file, then edit the remaining files together in a second run.
#[tokio::test]
async fn project_changes_warn_only_the_linked_manuals_in_the_next_conversation() {
    use super::super::review::{change_files, init_git};
    use std::collections::BTreeSet;
    let mut s = Scenario::new().await;
    let cases = updated_manuals(&s, REUSE).await;
    let kb = &s.libraries[0];
    let dir = s.dir.path();
    let root = dir.join("甲库");
    let before = snapshot_dir_sha256_tree(&root);
    let mut files = cases
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    for name in &files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "before").unwrap();
    }
    init_git(&s);
    let project = s
        .host
        .storage()
        .unwrap()
        .get_thread(s.thread.clone())
        .await
        .unwrap()
        .unwrap()
        .project_id;
    let scope = json!({"hostId":s.host.host_id(),"kbId":kb,"projectId":project});
    for c in &cases {
        let path = format!("手册/{}.md", c["title"].as_str().unwrap());
        let pin = s.pin(0, &path).await;
        let plan = call(
            &s,
            shared::KB_REVIEW_LIST,
            json!({"scope":scope,"noteKey":pin["noteKey"]}),
        )
        .await;
        let p=call(&s,shared::KB_REVIEW_VERIFY,json!({"scope":scope,"target":plan["target"],"version":c["fix"],"evidence":c["test"],"paths":[c["path"]],"confirm":true})).await;
        assert_eq!(p["pending"], 0);
    }
    let common = cases[0]["path"].as_str().unwrap();
    assert!(files.remove(common));
    let rest = files.into_iter().collect::<Vec<_>>();
    let peer = make_mobile_peer("replay");
    for (paths, expected) in [(&[common][..], 3), (rest.as_slice(), 10)] {
        change_files(&s, paths, "after").await;
        let page: Value = mobile_call(
            &s.host,
            &peer,
            shared::KB_REVIEW_LIST,
            &json!({"scope":scope}),
        )
        .await
        .unwrap();
        assert_eq!(page["pending"], expected);
        assert!(
            page["links"]
                .as_array()
                .unwrap()
                .iter()
                .all(|l| l["changeCount"].as_u64().unwrap() <= 1)
        );
        let thread = another_thread(&s).await;
        let mut warned = 0;
        for case in &cases {
            let affected = expected == 10 || case["path"] == common;
            let preview=call(&s,shared::KB_ASK_PREPARE,json!({"scope":{"hostId":s.host.host_id(),"kbIds":[kb],"projectId":project,"threadId":thread},"question":case["problem"]})).await;
            let source = &preview["sources"][0];
            assert_eq!(source["excerpt"], case["conclusion"]);
            assert_eq!(source["review"]["version"], case["fix"]);
            assert_eq!(source["review"]["pending"], affected);
            if affected {
                let decision = call(
                    &s,
                    shared::KB_ASK_ANSWER,
                    json!({"askId":preview["askId"],"sourceIds":[source["sourceId"]]}),
                )
                .await;
                assert_eq!(decision["status"], "sources_only");
                assert_eq!(decision["modelUsed"], false);
                assert!(
                    decision["notice"]
                        .as_str()
                        .unwrap()
                        .contains(case["fix"].as_str().unwrap())
                );
                warned += 1;
            }
            let r = call(
                &s,
                shared::KB_ASK_OPEN,
                json!({"askId":preview["askId"],"sourceId":source["sourceId"]}),
            )
            .await;
            assert!(
                r["note"]["body"]
                    .as_str()
                    .unwrap()
                    .contains(case["test"].as_str().unwrap())
            );
            call(
                &s,
                shared::KB_ASK_RELEASE,
                json!({"askId":preview["askId"]}),
            )
            .await;
        }
        assert_eq!(warned, expected);
        println!(
            "REVIEW_REPLAY changed_files={} expected={expected} warned={warned} versions=10/10 original=10/10",
            paths.len()
        );
    }
    assert_eq!(before, snapshot_dir_sha256_tree(&root));
    s.host.shutdown().await;
}
