//! Offline retrieval and optional end-to-end local inference checks. No credentials, network or
//! existing notes. Only the explicitly configured, checksum-pinned model.
use pigcode_host::{kb::KnowledgeBaseManager, storage::StorageHandle};
use pigcode_protocol::{HostId, kb::*};
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;

struct Lab {
    _temp: TempDir,
    host: KnowledgeBaseManager,
    scope: KbAskScope,
}

impl Lab {
    async fn build(files: &[(String, String)], temp: TempDir) -> Self {
        let root = temp.path().join("notebooks");
        fs::create_dir(&root).unwrap();
        for (path, body) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let store = StorageHandle::open(temp.path().join("fresh.db")).unwrap();
        let host = KnowledgeBaseManager::start(
            temp.path().to_path_buf(),
            store,
            HostId("test-host".into()),
        );
        let kb = host
            .register_kb(
                serde_json::from_value(
                    json!({"rootPath":root,"globalEnabled":true,"defaultAgentPolicy":"read_only"}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let scope: KbAskScope =
            serde_json::from_value(json!({"hostId":host.host_id(),"kbIds":[kb.kb.id]})).unwrap();
        Self {
            _temp: temp,
            host,
            scope,
        }
    }

    async fn prepare(&self, q: &str) -> KbAskPreview {
        self.host
            .ask_prepare(
                "reviewer",
                KbAskPrepareParams {
                    scope: self.scope.clone(),
                    question: q.into(),
                },
            )
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn clipped_evidence_opens_the_right_block_but_cannot_authorize_a_partial_answer() {
    let body = format!(
        "{}缓存周期为 7 天。{}仅适用于演示环境。 ^expiry",
        "背景".repeat(300),
        "其他说明".repeat(250)
    );
    let lab = Lab::build(
        &[("手册.md".into(), body.clone())],
        tempfile::tempdir().unwrap(),
    )
    .await;
    let p = lab.prepare("缓存周期是多少天？").await;
    assert_eq!(p.sources.len(), 1);
    let source = &p.sources[0];
    assert!(source.truncated);
    assert!(source.excerpt.contains("缓存周期") && !source.excerpt.contains("演示环境"));
    let answer = lab
        .host
        .ask_answer(
            "reviewer",
            KbAskAnswerParams {
                ask_id: p.ask_id.clone(),
                source_ids: vec![source.source_id.clone()],
            },
        )
        .await
        .unwrap();
    assert_eq!(answer.status, KbAskStatus::SourcesOnly);
    assert!(answer.claims.is_empty() && !answer.model_used && answer.notice.contains("节选"));
    let opened = lab
        .host
        .ask_open(
            "reviewer",
            KbAskOpenParams {
                ask_id: p.ask_id,
                source_id: source.source_id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(opened.state, KbAskSourceState::Current);
    assert_eq!(opened.note.unwrap().body.trim(), body);
}

fn benchmark_files(cases: &Value) -> Vec<(String, String)> {
    let mut files = std::collections::BTreeMap::<String, String>::new();
    for item in cases["answerable"].as_array().unwrap() {
        let file = format!("{}.md", item["note"].as_str().unwrap());
        let body = files
            .entry(file)
            .or_insert_with(|| "---\nversion: v4.1\n---\n".into());
        body.push_str(&format!(
            "## {}\n\n{}\n\n",
            item["heading"].as_str().unwrap(),
            item["body"].as_str().unwrap()
        ));
    }
    for item in cases["conflicts"].as_array().unwrap() {
        for (n, key) in [(1, "first"), (2, "second")] {
            let file = format!("版本记录/{}-r{n}.md", item["id"].as_str().unwrap());
            let body = format!(
                "---\nversion: r{n}\n---\n## 操作规则\n\n{}\n",
                item[key].as_str().unwrap()
            );
            files.insert(file, body);
        }
    }
    files.into_iter().collect()
}

// This part of the gate must run on every host, including hosts without
// a supported model. Use the same snapshots and public API as the live run.
#[tokio::test]
async fn published_questions_rank_and_reopen_the_original_passage_without_a_model() {
    for input in [
        include_str!("../../../fixtures/kb_ask/evaluation.json"),
        include_str!("../../../fixtures/kb_ask/validation.json"),
        include_str!("../../../fixtures/kb_ask/acceptance.json"),
        include_str!("../../../fixtures/kb_ask/release.json"),
    ] {
        let cases: Value = serde_json::from_str(input).unwrap();
        let lab = Lab::build(&benchmark_files(&cases), tempfile::tempdir().unwrap()).await;
        let entries = cases["answerable"].as_array().unwrap();
        assert_eq!(entries.len(), 50);
        let mut misses = vec![];
        for entry in entries {
            let preview = lab.prepare(entry["question"].as_str().unwrap()).await;
            assert!(matches!(
                preview.model.state,
                KbAskModelState::Missing | KbAskModelState::Unsupported
            ));
            assert!(preview.sources.len() <= 3);
            let expected = format!("{}.md", entry["note"].as_str().unwrap());
            if !preview
                .sources
                .iter()
                .any(|s| s.hit.note.rel_path == expected && s.excerpt == entry["body"])
            {
                misses.push(entry["id"].as_str().unwrap());
            }
            for source in &preview.sources {
                let opened = lab
                    .host
                    .ask_open(
                        "reviewer",
                        KbAskOpenParams {
                            ask_id: preview.ask_id.clone(),
                            source_id: source.source_id.clone(),
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(opened.state, KbAskSourceState::Current);
                let note = opened.note.unwrap();
                assert_eq!(
                    source.hit.note.content_sha256.as_ref(),
                    Some(&note.content_sha256)
                );
                let original = pigcode_kb::passage::excerpt(
                    &note.body,
                    &note.content_sha256,
                    source.hit.matched_anchor.as_ref().unwrap(),
                )
                .unwrap();
                assert!(original.contains(&source.excerpt));
            }
            assert!(
                lab.host
                    .ask_release(
                        "reviewer",
                        KbAskReleaseParams {
                            ask_id: preview.ask_id
                        }
                    )
                    .released
            );
        }
        println!(
            "Top 3: {}/50, missed {misses:?}",
            entries.len() - misses.len()
        );
        assert!(misses.len() <= 5, "{misses:?}");
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod live {
    use super::*;
    use std::path::{Path, PathBuf};
    impl Lab {
        async fn new(files: &[(String, String)]) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let package = "kb-ask/qwen3-4b-2507-b13369";
            let origin = PathBuf::from(
                std::env::var_os("PIGCODE_ASK_TEST_PROFILE")
                    .expect("set PIGCODE_ASK_TEST_PROFILE to a profile with the local model"),
            )
            .join(package);
            let target = temp.path().join(package);
            fs::create_dir_all(target.join("bin")).unwrap();
            for f in fs::read_dir(origin.join("bin")).unwrap() {
                let f = f.unwrap();
                fs::copy(f.path(), target.join("bin").join(f.file_name())).unwrap();
            }
            fs::hard_link(origin.join("model.gguf"), target.join("model.gguf")).unwrap();

            let lab = Self::build(files, temp).await;
            assert_eq!(lab.host.ask_status().await.state, KbAskModelState::Ready);
            lab
        }
        async fn answer(&self, p: &KbAskPreview) -> KbAskResult {
            let r = self
                .host
                .ask_answer(
                    "reviewer",
                    KbAskAnswerParams {
                        ask_id: p.ask_id.clone(),
                        source_ids: p.sources.iter().map(|s| s.source_id.clone()).collect(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(r.ask_id, p.ask_id);
            if p.sources.is_empty() {
                assert_eq!(r.status, KbAskStatus::Insufficient);
                assert!(!r.model_used && r.claims.is_empty());
                assert_eq!(r.notice, p.notice);
                assert!(p.notice.contains("资料不足"));
            }
            for claim in &r.claims {
                let src = p
                    .sources
                    .iter()
                    .find(|s| s.source_id == claim.source_id)
                    .expect("invented citation");
                assert!(src.excerpt.contains(&claim.text));
                let open = self
                    .host
                    .ask_open(
                        "reviewer",
                        KbAskOpenParams {
                            ask_id: p.ask_id.clone(),
                            source_id: claim.source_id.clone(),
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(open.state, KbAskSourceState::Current);
                assert!(open.note.unwrap().body.contains(&claim.text));
            }
            r
        }
    }

    fn starter() -> Vec<(String, String)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
        [
            "从这里开始.md",
            "任务/复查深色模式.md",
            "任务/核对更新说明.md",
            "任务/验证离线恢复.md",
            "复盘/草稿为什么消失了.md",
            "手册/发布检查清单.md",
        ]
        .iter()
        .map(|p| ((*p).into(), fs::read_to_string(dir.join(p)).unwrap()))
        .collect()
    }

    #[tokio::test]
    #[ignore = "uses only the pinned local model and public development examples"]
    async fn local_model_development_questions() {
        let lab = Lab::new(&starter()).await;
        let questions: [(&str, &str); 5] = [
            ("两台设备都改了同一条便签，重连后怎么验收？", "两份内容"),
            ("关掉便签时为什么会丢失最后一句？", "计时器"),
            ("如何复测深色模式下的文字？", "调大"),
            ("冲突副本在哪里找？", "原目录"),
            ("怎么固定今天的待办？", "图钉"),
        ];
        let mut n = 0;
        for (q, expected) in questions {
            let p = lab.prepare(q).await;
            let answer = lab.answer(&p).await;
            let matched = answer.claims.iter().any(|c| c.text.contains(expected))
                && answer.status == KbAskStatus::Answered
                && answer.model_used;
            n += usize::from(matched);
            println!(
                "{q} | {matched} | {:?} | {} | {:?}",
                answer.status,
                answer.notice,
                answer.claims.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
            for (i, s) in p.sources.iter().enumerate() {
                println!("{} {:5.1} {}", i + 1, s.hit.score, s.excerpt);
            }
        }
        assert!(n >= 4, "development questions: {n}/5");
    }

    #[tokio::test]
    #[ignore = "uses the pinned local model to check cancellation and authority changes"]
    async fn cancellation_and_revision_changes_stop_live_inference() {
        let lab = Lab::new(&starter()).await;
        for action in ["release", "revoke"] {
            let p = lab.prepare("如何找到冲突副本？").await;
            let host = lab.host.clone();
            let params = KbAskAnswerParams {
                ask_id: p.ask_id.clone(),
                source_ids: vec![p.sources[0].source_id.clone()],
            };
            let job = tokio::spawn(async move { host.ask_answer("reviewer", params).await });
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            assert!(!job.is_finished());
            if action == "release" {
                assert!(
                    lab.host
                        .ask_release("reviewer", KbAskReleaseParams { ask_id: p.ask_id })
                        .released
                );
            } else {
                lab.host
                    .configure_kb(
                        serde_json::from_value(
                            json!({"kbId":lab.scope.kb_ids[0],"globalEnabled":false}),
                        )
                        .unwrap(),
                    )
                    .await
                    .unwrap();
            }
            assert!(job.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    #[ignore = "offline model evaluation on the pre-registered, synthetic holdout corpus"]
    async fn local_answer_holdout() {
        assess(
            include_str!("../../../fixtures/kb_ask/evaluation.json"),
            "36cca815cacd79d8aa271908969d02245f25a29ba0cb82aa24711fac9a5cb8c5",
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "fresh synthetic validation after the first pass, requires verified local weights"]
    async fn local_answer_validation() {
        assess(
            include_str!("../../../fixtures/kb_ask/validation.json"),
            "c664d305ff0e7d4cfb66586bdd01657f9d38a27c40f64afd958f588be27784fb",
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "independent final acceptance with a local model, no third-party services"]
    async fn local_answer_acceptance() {
        assess(
            include_str!("../../../fixtures/kb_ask/acceptance.json"),
            "578566e213b26e31d4c355c1840fe7d21b289cc8e6c6d0fa2efa9c09053f2304",
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "fresh release audit, requires the pinned local model"]
    async fn local_answer_release() {
        assess(
            include_str!("../../../fixtures/kb_ask/release.json"),
            "b03a60019a597f1db949bede06fbabed4cdac7d4a78ca7acc89dded64d2f6c00",
        )
        .await;
    }

    async fn assess(input: &str, fingerprint: &str) {
        use sha2::{Digest, Sha256};
        assert_eq!(format!("{:x}", Sha256::digest(input)), fingerprint);
        let cases: Value = serde_json::from_str(input).unwrap();
        let files = benchmark_files(&cases);
        let lab = Lab::new(&files).await;
        let mut retrieval = 0;
        let mut correct = 0;
        let mut negatives = 0;
        let mut conflicts = 0;
        let mut times = Vec::new();
        for group in ["answerable", "unanswered", "conflicts"] {
            let entries = cases[group].as_array().unwrap();
            assert_eq!(entries.len(), if group == "answerable" { 50 } else { 5 });
            for entry in entries {
                let q = entry["question"].as_str().unwrap();
                let start = std::time::Instant::now();
                let preview = lab.prepare(q).await;
                let prepared = start.elapsed().as_millis();
                let result = lab.answer(&preview).await;
                let elapsed = start.elapsed().as_millis();
                times.push(elapsed);
                let hit = preview
                    .sources
                    .iter()
                    .take(3)
                    .position(|s| {
                        Some(s.excerpt.as_str()) == entry["body"].as_str()
                            && s.hit.note.rel_path.strip_suffix(".md") == entry["note"].as_str()
                    })
                    .map(|n| n + 1);
                let passed = match group {
                    "answerable" => {
                        retrieval += usize::from(hit.is_some());
                        let ok = result.model_used
                            && result.status == KbAskStatus::Answered
                            && result.claims.len() == 1
                            && result.claims.iter().all(|c| {
                                let src = preview
                                    .sources
                                    .iter()
                                    .find(|s| s.source_id == c.source_id)
                                    .unwrap();
                                src.excerpt == entry["body"]
                                    && src.hit.note.rel_path
                                        == format!("{}.md", entry["note"].as_str().unwrap())
                                    && entry["required"]
                                        .as_array()
                                        .unwrap()
                                        .iter()
                                        .all(|part| c.text.contains(part.as_str().unwrap()))
                            });
                        correct += usize::from(ok);
                        ok
                    }
                    "unanswered" => {
                        let ok =
                            result.status == KbAskStatus::Insufficient && result.claims.is_empty();
                        negatives += usize::from(ok);
                        ok
                    }
                    _ => {
                        let ok = result.status == KbAskStatus::Conflict
                            && [("first", "r1"), ("second", "r2")]
                                .iter()
                                .all(|(key, ver)| {
                                    result.claims.iter().any(|c| {
                                        c.text == entry[*key]
                                            && preview.sources.iter().any(|s| {
                                                s.source_id == c.source_id
                                                    && s.version.as_deref() == Some(*ver)
                                            })
                                    })
                                });
                        conflicts += usize::from(ok);
                        ok
                    }
                };
                println!(
                    "QA_ROW {}",
                    json!({"id":entry["id"],"top":hit,"pass":passed,"status":result.status,"inference":result.model_used,
                "searchMs":prepared,"totalMs":elapsed,"citations":result.claims.iter().map(|s|&s.text).collect::<Vec<_>>(),
                "sources":preview.sources.iter().map(|s|&s.hit.note.rel_path).collect::<Vec<_>>()})
                );
                lab.host.ask_release(
                    "reviewer",
                    KbAskReleaseParams {
                        ask_id: preview.ask_id,
                    },
                );
            }
        }
        times.sort_unstable();
        println!(
            "QA_SCORE retrieval={retrieval}/50 grounded={correct}/50 absent={negatives}/5 conflicts={conflicts}/5 p50={}ms p95={}ms",
            times[29], times[56]
        );
        assert!(retrieval >= 45 && correct >= 45 && negatives == 5 && conflicts == 5);
    }
}
