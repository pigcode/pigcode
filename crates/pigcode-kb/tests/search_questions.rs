use pigcode_kb::{KbEngine, SearchQuery};
use std::{fs, path::Path};

fn starter() -> (tempfile::TempDir, KbEngine) {
    let tmp = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
    let mut engine = KbEngine::open(&root, tmp.path().join("index"), "starter").unwrap();
    engine.reindex_all(true).unwrap();
    (tmp, engine)
}

#[test]
fn starter_exact_terms_still_rank_first_and_chinese_questions_reach_the_top_three() {
    let (_tmp, engine) = starter();
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../fixtures/kb_search/starter.json")).unwrap();
    let mut failures = Vec::new();
    for match_all in [true, false] {
        for case in &cases {
            let target = case["note"].as_str().unwrap();
            for (name, cutoff) in [("keywords", 1), ("question", 3)] {
                let text = case[name].as_str().unwrap();
                let hits = engine
                    .search(&SearchQuery {
                        text: text.into(),
                        match_all,
                        expand_graph_hops: 1,
                        ..Default::default()
                    })
                    .unwrap();
                let position = hits
                    .iter()
                    .position(|h| !h.matched_via_graph && h.title == target)
                    .map(|i| i + 1);
                println!(
                    "{match_all} | {text} | {target} | {position:?} | {:?}",
                    hits.iter().map(|h| h.title.as_str()).collect::<Vec<_>>()
                );
                if position.is_none_or(|rank| rank > cutoff) {
                    failures.push((text, target));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn exact_lookup_and_structured_limits_survive_question_recall() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("notes");
    fs::create_dir_all(root.join("guide")).unwrap();
    fs::write(root.join("guide/api_v2.md"), "---\naliases: [旧接口]\nowner: 周雨\ntags: [后端/接口]\n---\n调用 fetchUserV2 时返回 ERR_503A。\n\n## 处理流程\n\n配置重试间隔，提高服务稳定性。").unwrap();
    fs::write(
        root.join("ERR.md"),
        "fetchUser fetchUser fetchUser V2 503A 错误。",
    )
    .unwrap();
    fs::write(
        root.join("扩展.md"),
        "重试次数 提高服务稳定性 配置 [[guide/api_v2]]",
    )
    .unwrap();
    let mut kb = KbEngine::open(&root, tmp.path().join("index"), "local").unwrap();
    kb.reindex_all(true).unwrap();
    for q in [
        "guide/api_v2.md",
        "旧接口",
        "fetchUserV2",
        "ERR_503A",
        "怎么配置重试间隔？",
        "ERR_503A 怎么办",
    ] {
        let hits = kb
            .search(&SearchQuery {
                text: q.into(),
                match_all: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            hits.first().map(|h| h.rel_path.as_str()),
            Some("guide/api_v2.md"),
            "{q}"
        );
    }
    for q in ["ERR_503B", "为什么火星轨道会漂移", "\"怎么配置重试间隔？\""] {
        assert!(
            kb.search(&SearchQuery {
                text: q.into(),
                match_all: true,
                ..Default::default()
            })
            .unwrap()
            .is_empty(),
            "{q}"
        );
    }
    let scope = SearchQuery {
        text: "如何配置重试间隔".into(),
        tags: vec!["后端".into()],
        properties: vec![("owner".into(), "周雨".into())],
        folder_prefix: Some("guide".into()),
        expand_graph_hops: 2,
        ..Default::default()
    };
    let hits = kb.search(&scope).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rel_path, "guide/api_v2.md");
    assert!(
        kb.search(&SearchQuery {
            properties: vec![("owner".into(), "吕平".into())],
            ..scope
        })
        .unwrap()
        .is_empty()
    );
}
#[test]
fn every_example_returns_an_actual_paragraph_containing_the_evidence() {
    let (_tmp, engine) = starter();
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../fixtures/kb_search/starter.json")).unwrap();
    for case in cases {
        let query = SearchQuery {
            text: case["question"].as_str().unwrap().into(),
            match_all: true,
            limit: 3,
            ..Default::default()
        };
        let hits = engine.search(&query).unwrap();
        let found = hits.iter().find(|h| h.title == case["note"]).unwrap();
        let mut evidence = engine.index().explain_search_page(&query, &hits).unwrap();
        let result = evidence.remove(&found.note_key).unwrap();
        let pos = result.passage.unwrap();
        println!(
            "{} | {:?} | {:?} | {}",
            found.title, result.terms, pos.headings, pos.snippet
        );
        assert!(
            result.fields.contains(&"question".to_owned())
                && result.fields.contains(&"body".to_owned())
        );
        assert!(
            pos.snippet.contains(case["evidence"].as_str().unwrap()),
            "{}",
            pos.snippet
        );
    }
}

#[test]
fn quotes_keep_literal_spacing_and_hashes_and_graph_only_hits_come_last() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("manual");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("字段名.md"), "精确  #含空格\n\n[[背景]]").unwrap();
    fs::write(root.join("背景.md"), "精确 #含空格").unwrap();
    fs::write(root.join("附录.md"), "这里只提到字段名。").unwrap();
    let mut kb = KbEngine::open(&root, tmp.path().join("index"), "local").unwrap();
    kb.reindex_all(true).unwrap();
    let raw = kb
        .search(&SearchQuery {
            text: "\"精确  #含空格\"".into(),
            expand_graph_hops: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].title, "字段名");
    let mixed = kb
        .search(&SearchQuery {
            text: "字段名".into(),
            expand_graph_hops: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        mixed
            .iter()
            .map(|h| (&*h.title, h.matched_via_graph))
            .collect::<Vec<_>>(),
        [("字段名", false), ("附录", false), ("背景", true)]
    );
}

#[test]
fn repeated_headings_anchors_and_changes_never_read_another_block() {
    use pigcode_kb::passage::excerpt;
    let body = "# 甲\n\n## 复查\n\n第一处 ^summary\n\n# 乙\n\n## 复查\n\n第二处 ^summary\n\n# 归档\n\n不相关\n";
    assert!(excerpt(body, "a", "#复查").is_err());
    assert!(excerpt(body, "a", "^summary").is_err());
    assert!(excerpt(body, "a", "block:8@old").is_err());
    assert_eq!(excerpt(body, "a", "block:10@a").unwrap(), "第二处 ^summary");
    assert!(!excerpt(body, "a", "#乙").unwrap().contains("不相关"));
    assert!(excerpt(body, "a", "block:999@a").is_err());
    assert_eq!(
        excerpt("真实段落 ^ok\n\n别的段落", "a", "#^ok").unwrap(),
        "真实段落 ^ok"
    );
    assert!(excerpt("~~~\n只是一段代码 ^ok\n~~~", "a", "^ok").is_err());
}

#[test]
#[ignore = "release-mode local search and first-page evidence measurement"]
fn search_cost_with_ten_thousand_notes() {
    use std::time::Instant;
    let docs = tempfile::tempdir().unwrap();
    let index = tempfile::tempdir().unwrap();
    let mut kb = KbEngine::open(docs.path(), index.path(), "work").unwrap();
    for i in 0..10000 {
        let topic = if i == 42 {
            "云杉验收"
        } else if i % 10 == 0 {
            "离线恢复"
        } else {
            ""
        };
        let owner = if i % 20 == 0 { "小林" } else { "阿宁" };
        fs::write(docs.path().join(format!("task-{i:05}.md")),
            format!("---\ntype: task\npriority: {}\nowner: {owner}\n---\n\n## 发布计划\n\n核对第{i}条项目记录，完成同步后对照结果。{topic}\n",i%9)).unwrap();
    }
    let start = Instant::now();
    kb.reindex_all(true).unwrap();
    println!("indexing {:?}", start.elapsed());
    for (text, owner, expected) in [
        ("云杉验收", false, 1),
        ("离线恢复", false, 1000),
        ("发布计划", false, 10000),
        ("发布", false, 10000),
        ("如何验证离线恢复？", false, 1000),
        ("离线恢复", true, 500),
        ("ERR_PHANTOM_405 怎么处理", false, 0),
    ] {
        let q = SearchQuery {
            text: text.into(),
            match_all: true,
            properties: if owner {
                vec![("owner".into(), "小林".into())]
            } else {
                vec![]
            },
            limit: usize::MAX,
            ..Default::default()
        };
        let mut search = Vec::new();
        let mut page = Vec::new();
        for _ in 0..11 {
            let now = Instant::now();
            let hits = kb.search(&q).unwrap();
            search.push(now.elapsed());
            assert_eq!(hits.len(), expected, "{text}");
            let first = &hits[..hits.len().min(30)];
            let details = kb.index().explain_search_page(&q, first).unwrap();
            assert_eq!(details.len(), first.len());
            page.push(now.elapsed());
        }
        search.sort_unstable();
        page.sort_unstable();
        println!(
            "query={text} owner={owner} count={expected} median={:?} median_with_locations={:?}",
            search[5], page[5]
        );
        if !owner {
            let mut evidence = Vec::new();
            for _ in 0..11 {
                let now = Instant::now();
                let ranked = kb.index().answer_passages(text, None, None).unwrap();
                evidence.push(now.elapsed());
                assert_eq!(ranked.is_empty(), expected == 0, "{text}");
                assert!(ranked.len() <= 8);
            }
            evidence.sort_unstable();
            println!("ask={text} median={:?}", evidence[5]);
        }
    }
}
