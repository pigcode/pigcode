//! Comprehensive Slice 1 verification suite for `pigcode-kb`:
//! - ULID generation & path traversal / symlink escape defense
//! - Zero-intrusion lazy injection on existing `.md` directories vs `init_new`
//! - Lossless YAML frontmatter roundtrip (comments, order, unknown keys, nested maps)
//! - Strong-typed Schema soft validation across all 9 field kinds
//! - Per-KB WAL SQLite FTS5 + 1-2 char CJK + camelCase + structured + graph search
//! - Backlinks, outlinks, local N-hop & global graph with ghost nodes
//! - Declarative Data View AST (all 12 comparators, all 10 `$` meta fields, Table/Card/Board)
//! - Rename/move auto-refactor + stem-collision disambiguation + atomic batch rollback
//! - Optimistic concurrency conflicts, zstd snapshots, unified diff, soft-delete trash & purge
//! - Daily notes, template variable substitution, section/block reads, bookmarks, assets
//! - 1,000-note incremental reindex & query latency test

use std::fs;
use std::time::Instant;

use chrono::{Duration, NaiveDate, Utc};
use pigcode_kb::{
    CreateNoteRequest, DataViewDef, DiagnosticKind, EngineError, FieldDef, FieldKind, FilterCmp,
    FilterExpr, INTERNAL_FRONTMATTER_KEYS, KbEngine, KbManifest, MetaStore, NoteTypeSchema,
    SearchQuery, SelectOption, SnapshotReason, SortDir, SortRule, TemplateVars, UpdateNoteRequest,
    ViewLayout, ViewQueryOptions, ViewSource, YamlFrontmatter, generate_ulid,
    is_internal_frontmatter_key, is_valid_prefixed_id, is_valid_ulid, new_batch_group_id,
    new_kb_id, new_note_id, new_snapshot_id, new_trash_id, normalize_rel_path, render_template,
    resolve_path_within_root, stem_of_rel_path, user_property_count, validate_note_properties,
    validate_slug,
};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

#[test]
fn ulid_generation_and_path_traversal_defense() {
    // 1. ULID monotonicity & prefixed ID format
    let mut prev = String::new();
    for _ in 0..64 {
        let u = generate_ulid();
        assert!(is_valid_ulid(&u), "invalid ULID: {u}");
        assert!(u > prev, "ULIDs must be strictly monotonic: {prev} -> {u}");
        prev = u;
    }
    assert!(is_valid_prefixed_id(&new_kb_id(), "kb_"));
    assert!(is_valid_prefixed_id(&new_note_id(), "nt_"));
    assert!(is_valid_prefixed_id(&new_snapshot_id(), "snap_"));
    assert!(is_valid_prefixed_id(&new_trash_id(), "tr_"));
    assert!(is_valid_prefixed_id(&new_batch_group_id(), "bg_"));

    assert!(validate_slug("adr-0001_v2").is_ok());
    assert!(validate_slug("../bad").is_err());
    assert!(validate_slug(".hidden").is_err());

    // 2. Path traversal normalization rejects dangerous inputs
    assert_eq!(
        normalize_rel_path("adr/架构决策.md").unwrap(),
        "adr/架构决策.md"
    );
    for bad in [
        "",
        "/etc/passwd",
        "../secret.md",
        "adr/../../secret.md",
        "adr/./foo.md",
        "adr//foo.md",
        "adr\\foo.md",
        "C:foo.md",
        "adr/foo.md/",
        "bad\0name.md",
    ] {
        assert!(
            normalize_rel_path(bad).is_err(),
            "expected normalize_rel_path({bad:?}) to fail"
        );
    }

    // 3. Symlink escape defense (Unix)
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, "# Top Secret").unwrap();

        let kb_dir = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        fs::write(kb_dir.path().join("safe.md"), "# Safe Note").unwrap();
        symlink(&secret, kb_dir.path().join("escape.md")).unwrap();
        symlink(outside.path(), kb_dir.path().join("escape_dir")).unwrap();

        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "escape.md"),
            Err(EngineError::PathTraversal { .. })
        ));
        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "escape_dir/secret.md"),
            Err(EngineError::PathTraversal { .. })
        ));

        let mut engine = KbEngine::open(kb_dir.path(), data_dir.path(), "sec-kb").unwrap();
        let report = engine.reindex_all(true).unwrap();
        assert_eq!(report.indexed_notes, 1, "escaping symlinks must be skipped");
        assert!(matches!(
            engine.read_note("escape.md"),
            Err(EngineError::PathTraversal { .. })
        ));
    }
}

#[test]
fn zero_intrusion_lazy_injection_vs_init_new() {
    // 1. Existing plain Markdown directory (simulating code repo `docs/`):
    let existing_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let original_md = "# 既有架构文档\n\n无 Frontmatter，引用 [[子文档]]。\n";
    let child_md = "# 子文档\n\n纯正文内容。\n";
    fs::write(existing_dir.path().join("README.md"), original_md).unwrap();
    fs::write(existing_dir.path().join("子文档.md"), child_md).unwrap();

    let mut engine = KbEngine::open(existing_dir.path(), data_dir.path(), "repo-docs").unwrap();
    assert!(
        !engine.has_meta_dir(),
        "open() must not create .pigcode-kb/"
    );

    let report = engine.reindex_all(false).unwrap();
    assert_eq!(report.indexed_notes, 2);
    assert!(
        !engine.has_meta_dir(),
        "reindex_all() must not create .pigcode-kb/"
    );

    // Reading, searching, graphing, and plain body edits MUST NOT inject frontmatter or `.pigcode-kb/`
    let detail = engine.read_note("README.md").unwrap();
    assert_eq!(detail.note_key, "path:README.md");
    assert!(detail.note_id.is_none());
    assert_eq!(
        fs::read_to_string(existing_dir.path().join("README.md")).unwrap(),
        original_md
    );
    assert!(!existing_dir.path().join(".pigcode-kb").exists());

    // Plain content edit without properties keeps file free of frontmatter & `.pigcode-kb/`
    let updated = engine
        .update_note(UpdateNoteRequest {
            rel_path: "README.md".to_string(),
            base_revision: Some(detail.revision),
            content: Some("# 既有架构文档\n\n追加一行纯正文，引用 [[子文档]]。\n".to_string()),
            actor: "user_desktop".to_string(),
            ..Default::default()
        })
        .unwrap();
    assert!(updated.note_id.is_none());
    assert!(!existing_dir.path().join(".pigcode-kb").exists());

    // Structured property edit lazily injects `id: nt_<ulid>` into that note only!
    let mut patch = Map::new();
    patch.insert("status".to_string(), json!("accepted"));
    let structured = engine
        .update_note(UpdateNoteRequest {
            rel_path: "README.md".to_string(),
            base_revision: Some(updated.revision),
            properties_patch: Some(patch),
            actor: "user_desktop".to_string(),
            ..Default::default()
        })
        .unwrap();
    let injected_id = structured.note_id.expect("lazy nt_<ulid> injected");
    assert!(is_valid_prefixed_id(&injected_id, "nt_"));
    assert_eq!(structured.note_key, injected_id);
    // Sibling file remains completely untouched!
    assert_eq!(
        fs::read_to_string(existing_dir.path().join("子文档.md")).unwrap(),
        child_md
    );

    // Upserting a NoteTypeSchema lazily initializes `.pigcode-kb/manifest.json` + `types/adr.json`
    let adr_schema = sample_adr_schema();
    engine.upsert_type(&adr_schema).unwrap();
    assert!(
        existing_dir
            .path()
            .join(".pigcode-kb/manifest.json")
            .is_file()
    );
    assert!(
        existing_dir
            .path()
            .join(".pigcode-kb/types/adr.json")
            .is_file()
    );

    // 2. `init_new` creates `.pigcode-kb/manifest.json` immediately
    let fresh_root = TempDir::new().unwrap();
    let fresh_kb_path = fresh_root.path().join("my-kb");
    let fresh_data = TempDir::new().unwrap();
    let manifest = KbManifest::default_with_name("工程架构知识库", "测试描述");
    let fresh_engine = KbEngine::init_new(&fresh_kb_path, fresh_data.path(), &manifest).unwrap();
    assert!(fresh_engine.has_meta_dir());
    assert_eq!(
        MetaStore::read_manifest(&fresh_kb_path)
            .unwrap()
            .unwrap()
            .name,
        "工程架构知识库"
    );
}

#[test]
fn lossless_yaml_frontmatter_roundtrip_and_schema_soft_validation() {
    let raw_md = "\
---
# 用户顶部注释（必须保留）
id: nt_01JXYZ9A8B7C6D5E4F3G2H1J0K
type: adr
title: 知识库采用 Pigcode 自有结构化格式
# 未知字段与顺序必须保留
custom_owner: 架构组 # 行内注释
aliases:
  - KB 格式决策
tags:
  - architecture/kb
  - storage
status: proposed
priority: 42
published: true
decided_on: 2026-12-07
reviewed_at: 2026-12-07T10:00:00Z
homepage: https://pigcode.dev/adr/0003
labels: [core, storage]
related:
  - nt_01JXYZ00000000000000000001
source:
  host_id: host_local
  project_id: proj_01J
  thread_id: thr_01J
  run_id: run_01J
---

# 正文标题
";

    let (fm_opt, sep, body) = YamlFrontmatter::split_markdown(raw_md);
    let mut fm = fm_opt.expect("frontmatter parsed");

    // 1. Unmodified roundtrip is 100% byte-exact!
    assert_eq!(
        YamlFrontmatter::compose_markdown(Some(&fm), &sep, body),
        raw_md
    );
    assert_eq!(fm.id(), Some("nt_01JXYZ9A8B7C6D5E4F3G2H1J0K"));
    assert_eq!(fm.note_type(), Some("adr"));
    assert_eq!(fm.aliases(), vec!["KB 格式决策"]);
    assert_eq!(fm.tags(), vec!["architecture/kb", "storage"]);
    assert_eq!(fm.get("custom_owner"), Some(&json!("架构组")));
    assert_eq!(fm.get("priority"), Some(&json!(42)));
    assert_eq!(fm.get("published"), Some(&json!(true)));
    assert_eq!(fm.source().unwrap().host_id.as_deref(), Some("host_local"));

    // 2. Modifying ONLY `status` preserves comments, key order, and unknown fields verbatim!
    let keys_before: Vec<String> = fm.keys().into_iter().map(str::to_string).collect();
    fm.set("status", json!("accepted"));
    let updated_md = YamlFrontmatter::compose_markdown(Some(&fm), &sep, body);
    assert!(updated_md.contains("# 用户顶部注释（必须保留）"));
    assert!(updated_md.contains("custom_owner: 架构组 # 行内注释"));
    assert!(updated_md.contains("status: accepted"));
    assert!(updated_md.contains("  host_id: host_local"));
    let (reparsed, _, _) = YamlFrontmatter::split_markdown(&updated_md);
    let keys_after: Vec<String> = reparsed
        .unwrap()
        .keys()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(keys_before, keys_after);

    // 3. Schema soft validation covering ALL 9 field kinds & all 4 diagnostic kinds
    let full_schema = NoteTypeSchema {
        schema_version: 1,
        slug: "full".to_string(),
        name: "Full Schema".to_string(),
        icon: None,
        color: None,
        default_folder: None,
        default_template: None,
        fields: vec![
            FieldDef {
                description: None,
                key: "summary".into(),
                label: "摘要".into(),
                kind: FieldKind::Text,
                required: true,
                default: Some(json!("TBD")),
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "score".into(),
                label: "评分".into(),
                kind: FieldKind::Number,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "active".into(),
                label: "启用".into(),
                kind: FieldKind::Boolean,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "due".into(),
                label: "截止日期".into(),
                kind: FieldKind::Date,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "synced_at".into(),
                label: "同步时间".into(),
                kind: FieldKind::Datetime,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "status".into(),
                label: "状态".into(),
                kind: FieldKind::Select,
                required: true,
                default: Some(json!("draft")),
                options: vec![
                    SelectOption {
                        value: "draft".into(),
                        label: "草稿".into(),
                        color: None,
                    },
                    SelectOption {
                        value: "done".into(),
                        label: "完成".into(),
                        color: None,
                    },
                ],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "areas".into(),
                label: "领域".into(),
                kind: FieldKind::MultiSelect,
                required: false,
                default: None,
                options: vec![
                    SelectOption {
                        value: "rust".into(),
                        label: "Rust".into(),
                        color: None,
                    },
                    SelectOption {
                        value: "dart".into(),
                        label: "Dart".into(),
                        color: None,
                    },
                ],
                multiple: true,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "related".into(),
                label: "关联".into(),
                kind: FieldKind::Relation,
                required: false,
                default: None,
                options: vec![],
                multiple: true,
                target_types: vec!["adr".into()],
            },
            FieldDef {
                description: None,
                key: "link".into(),
                label: "外链".into(),
                kind: FieldKind::Url,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
        ],
    };

    let mut bad_fm = YamlFrontmatter::new();
    // summary missing (MissingRequired)
    bad_fm.set("score", json!("95")); // TypeMismatch with numeric hint
    bad_fm.set("active", json!("yes")); // TypeMismatch
    bad_fm.set("due", json!("2026/12/07")); // TypeMismatch
    bad_fm.set("synced_at", json!("not-a-datetime")); // TypeMismatch
    bad_fm.set("status", json!("archived")); // UnknownOption
    bad_fm.set("areas", json!(["rust", "python"])); // UnknownOption ("python")
    bad_fm.set("related", json!(["nt_existing", "nt_missing"])); // BrokenRelation
    bad_fm.set("link", json!("not a url")); // TypeMismatch
    bad_fm.set("unknown_extra", json!("preserved"));

    let diags = validate_note_properties(Some(&bad_fm), &full_schema, |t| t == "nt_existing");
    assert!(
        diags
            .iter()
            .any(|d| d.field == "summary" && d.kind == DiagnosticKind::MissingRequired)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "score" && d.kind == DiagnosticKind::TypeMismatch)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "active" && d.kind == DiagnosticKind::TypeMismatch)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "due" && d.kind == DiagnosticKind::TypeMismatch)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "synced_at" && d.kind == DiagnosticKind::TypeMismatch)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "status" && d.kind == DiagnosticKind::UnknownOption)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "areas" && d.kind == DiagnosticKind::UnknownOption)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "related" && d.kind == DiagnosticKind::BrokenRelation)
    );
    assert!(
        diags
            .iter()
            .any(|d| d.field == "link" && d.kind == DiagnosticKind::TypeMismatch)
    );
    // Unknown extra field stays completely intact!
    assert_eq!(bad_fm.get("unknown_extra"), Some(&json!("preserved")));
}

#[test]
fn search_cjk_camelcase_graph_and_declarative_views() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let manifest = KbManifest::default_with_name("测试库", "");
    let mut engine = KbEngine::init_new(kb_dir.path(), data_dir.path(), &manifest).unwrap();
    engine.upsert_type(&sample_adr_schema()).unwrap();

    let now = Utc::now();
    let recent_ts = (now - Duration::days(3)).to_rfc3339();
    let old_ts = (now - Duration::days(120)).to_rfc3339();

    let n1 = engine
        .create_note(CreateNoteRequest {
            rel_path: "adr/0001-live-preview.md".into(),
            content: "# 行内 Live Preview 引擎\n\n使用 DocumentBuffer 实现双链解析与图谱索引，引用 [[adr/0002-storage|存储层]] 与 [[未创建幽灵概念]]。\n\n关键结论段落 ^key-blk\n\n#architecture/editor".into(),
            note_type: Some("adr".into()),
            properties: Some(json_map(json!({
                "aliases": ["实时预览"],
                "status": "accepted",
                "priority": 10,
                "decided_on": "2026-12-01",
                "updated_at": recent_ts,
            }))),
            actor: "user_desktop".into(),
        })
        .unwrap();

    let n2 = engine
        .create_note(CreateNoteRequest {
            rel_path: "adr/0002-storage.md".into(),
            content: "# 分库存储隔离\n\n独立 SQLite WAL 索引，关联 [[notes/helper]]。\n\n## 索引设计\n\nFTS5 trigram + 混合检索。\n\n#architecture/storage".into(),
            note_type: Some("adr".into()),
            properties: Some(json_map(json!({
                "status": "proposed",
                "priority": 5,
                "decided_on": "2026-11-15",
                "related": [n1.note_id.clone().unwrap()],
                "updated_at": recent_ts,
            }))),
            actor: "user_desktop".into(),
        })
        .unwrap();

    let _n3 = engine
        .create_note(CreateNoteRequest {
            rel_path: "adr/0003-legacy.md".into(),
            content: "# 废弃方案\n\n早期旧提案。".into(),
            note_type: Some("adr".into()),
            properties: Some(json_map(json!({
                "status": "deprecated",
                "priority": 1,
                "updated_at": old_ts,
            }))),
            actor: "user_desktop".into(),
        })
        .unwrap();

    let _n4 = engine
        .create_note(CreateNoteRequest {
            rel_path: "notes/helper.md".into(),
            content: "# 辅助参考\n\n纯辅助笔记（两跳图谱可达）。".into(),
            actor: "user_desktop".into(),
            ..Default::default()
        })
        .unwrap();

    // 1. Short 2-char CJK query ("双链") & single-char CJK query ("图")
    let hits_2c = engine
        .search(&SearchQuery {
            text: "双链".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits_2c.len(), 1);
    assert_eq!(hits_2c[0].rel_path, "adr/0001-live-preview.md");

    // 2. CamelCase code identifier recall ("DocumentBuffer" & sub-token "buffer")
    let hits_camel = engine
        .search(&SearchQuery {
            text: "DocumentBuffer".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits_camel.len(), 1);
    assert_eq!(hits_camel[0].rel_path, "adr/0001-live-preview.md");

    // 3. Alias boost + nested parent tag filter (`architecture` matches `architecture/editor` & `architecture/storage`)
    let hits_tag = engine
        .search(&SearchQuery {
            tags: vec!["architecture".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits_tag.len(), 2);

    // 4. Graph-expanded search (1-hop from `0001-live-preview` pulls `0002-storage`)
    let hits_graph = engine
        .search(&SearchQuery {
            text: "实时预览".into(),
            expand_graph_hops: 1,
            ..Default::default()
        })
        .unwrap();
    assert!(
        hits_graph
            .iter()
            .any(|h| h.rel_path == "adr/0001-live-preview.md" && !h.matched_via_graph)
    );
    assert!(
        hits_graph
            .iter()
            .any(|h| h.rel_path == "adr/0002-storage.md" && h.matched_via_graph)
    );

    // 5. Section `#heading` and block `^block-id` reads
    let sec = engine
        .read_note_section("adr/0002-storage.md", "#索引设计")
        .unwrap();
    assert!(sec.contains("FTS5 trigram"));
    let blk = engine
        .read_note_section("adr/0001-live-preview.md", "^key-blk")
        .unwrap();
    assert!(blk.contains("关键结论段落"));

    // 6. Backlinks, Outlinks, Local Graph, Global Graph (with ghost nodes)
    let bl = engine.backlinks("adr/0002-storage.md").unwrap();
    assert_eq!(bl.len(), 1);
    assert_eq!(bl[0].source_rel_path, "adr/0001-live-preview.md");
    assert!(bl[0].context_snippet.contains("存储层"));

    let ol = engine.outlinks("adr/0001-live-preview.md").unwrap();
    assert!(
        ol.iter()
            .any(|o| !o.is_ghost && o.target_rel_path.as_deref() == Some("adr/0002-storage.md"))
    );
    assert!(
        ol.iter()
            .any(|o| o.is_ghost && o.raw_target == "未创建幽灵概念")
    );

    let local_2hop = engine
        .local_graph("adr/0001-live-preview.md", 2, true)
        .unwrap();
    assert!(
        local_2hop
            .nodes
            .iter()
            .any(|n| n.is_ghost && n.label == "未创建幽灵概念")
    );
    assert!(
        local_2hop
            .nodes
            .iter()
            .any(|n| n.rel_path.as_deref() == Some("notes/helper.md"))
    );

    let global = engine.global_graph(true, None, None).unwrap();
    assert_eq!(global.nodes.len(), 5); // 4 notes + 1 ghost

    // 7. Declarative Data View AST (Board layout + `and`/`not`/`within_days`/`gte`/`in` + `$` meta fields)
    let view = DataViewDef {
        schema_version: 1,
        slug: "adr-board".into(),
        name: "ADR 状态看板".into(),
        layout: ViewLayout::Board,
        source: ViewSource {
            note_types: vec!["adr".into()],
            folder_prefix: Some("adr".into()),
            tags: vec![],
        },
        filter: Some(FilterExpr::and(vec![
            FilterExpr::condition("status", FilterCmp::Neq, Some(json!("deprecated"))),
            FilterExpr::condition("$updated_at", FilterCmp::WithinDays, Some(json!(30))),
            FilterExpr::condition("$word_count", FilterCmp::Gt, Some(json!(0))),
            FilterExpr::condition("$path", FilterCmp::StartsWith, Some(json!("adr/"))),
            FilterExpr::condition("priority", FilterCmp::Gte, Some(json!(5))),
            FilterExpr::negate(FilterExpr::condition("status", FilterCmp::IsEmpty, None)),
        ])),
        sort: vec![SortRule {
            field: "priority".into(),
            dir: SortDir::Desc,
        }],
        group_by: Some("status".into()),
        columns: vec![
            "$title".into(),
            "status".into(),
            "$backlink_count".into(),
            "$outlink_count".into(),
            "$updated_at".into(),
        ],
    };
    engine.upsert_view(&view).unwrap();
    let res = engine
        .query_saved_view(
            "adr-board",
            &ViewQueryOptions {
                now_override: Some(now),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res.total_count, 2);
    assert_eq!(res.rows[0].rel_path, "adr/0001-live-preview.md");
    assert_eq!(res.rows[1].rel_path, "adr/0002-storage.md");
    // Board layout preserves schema select option order (`proposed`, `accepted`, `deprecated`)!
    let group_keys: Vec<&str> = res.groups.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(group_keys, vec!["proposed", "accepted", "deprecated"]);
    assert_eq!(res.groups[0].items.len(), 1);
    assert_eq!(res.groups[1].items.len(), 1);
    assert_eq!(res.groups[2].items.len(), 0);
    // Verify computed `$backlink_count` on n2
    assert_eq!(res.rows[1].fields.get("$backlink_count"), Some(&json!(1)));
    assert_eq!(n2.note_key, res.rows[1].note_key);
}

#[test]
fn rename_auto_refactor_collision_disambiguation_and_atomic_batch_rollback() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let manifest = KbManifest::default_with_name("重构测试", "");
    let mut engine = KbEngine::init_new(kb_dir.path(), data_dir.path(), &manifest).unwrap();

    // Create target note with `nt_<ulid>`, a sibling note `notes/design.md`, and a referencing note.
    let target = engine
        .create_note(CreateNoteRequest {
            rel_path: "adr/old-name.md".into(),
            content: "# 原标题\n\n## 核心节\n\n正文。\n".into(),
            note_type: Some("adr".into()),
            properties: Some(json_map(json!({ "status": "accepted" }))),
            actor: "user_desktop".into(),
        })
        .unwrap();
    let target_id = target.note_id.clone().unwrap();

    // Sibling note with stem `design` (initially unique!)
    let _sibling = engine
        .create_note(CreateNoteRequest {
            rel_path: "notes/design.md".into(),
            content: "# 现有设计文档\n".into(),
            actor: "user_desktop".into(),
            ..Default::default()
        })
        .unwrap();

    let ref_initial_body = "\
# 引用方

- 裸双链：[[old-name]]
- 带锚点与别名：[[old-name#核心节|架构节]]
- 嵌入：![[old-name]]
- 标准相对链接：[查看](../adr/old-name.md#核心节)
- 原本唯一的同名兄弟：[[design]]
";
    let ref_note = engine
        .create_note(CreateNoteRequest {
            rel_path: "guides/index.md".into(),
            content: ref_initial_body.into(),
            note_type: Some("adr".into()),
            properties: Some(json_map(json!({
                "status": "proposed",
                "related": [target_id.clone()],
            }))),
            actor: "user_desktop".into(),
        })
        .unwrap();
    let ref_before_full = ref_note.content.clone();
    let target_before_full = target.content.clone();

    let before = engine
        .set_bookmarks(&["adr/old-name.md".into(), "notes/design.md".into()])
        .unwrap();

    // Rename `adr/old-name.md` -> `adr/design.md` (COLLIDES with `notes/design.md`!)
    let rename = engine
        .rename_note("adr/old-name.md", "adr/design.md", None, "user_desktop")
        .unwrap();
    assert_eq!(rename.old_rel_path, "adr/old-name.md");
    assert_eq!(rename.new_rel_path, "adr/design.md");
    assert_eq!(rename.updated_files.len(), 1);
    assert!(rename.updated_link_count >= 5);
    assert!(!kb_dir.path().join("adr/old-name.md").exists());
    assert!(kb_dir.path().join("adr/design.md").is_file());

    let ref_after = engine.read_note("guides/index.md").unwrap();
    // Target links disambiguated to `adr/design` (shortest unique path!)
    assert!(ref_after.content.contains("[[adr/design]]"));
    assert!(ref_after.content.contains("[[adr/design#核心节|架构节]]"));
    assert!(ref_after.content.contains("![[adr/design]]"));
    assert!(
        ref_after
            .content
            .contains("[查看](../adr/design.md#核心节)")
    );
    // Colliding sibling link `[[design]]` automatically disambiguated to `[[notes/design]]`!
    assert!(ref_after.content.contains("[[notes/design]]"));
    // `relation` property anchored by `nt_<ulid>` stays 100% intact!
    assert_eq!(
        ref_after.frontmatter.as_ref().unwrap().get("related"),
        Some(&json!([target_id]))
    );

    // Backlinks to BOTH `adr/design.md` and `notes/design.md` resolve cleanly with 0 ghosts!
    assert_eq!(engine.backlinks("adr/design.md").unwrap().len(), 5); // 4 body links + 1 relation
    assert_eq!(engine.backlinks("notes/design.md").unwrap().len(), 1);

    assert_eq!(
        engine.list_bookmarks().unwrap(),
        ["adr/design.md", "notes/design.md"]
    );
    // Atomic batch rollback restores EVERYTHING back to pre-rename byte-exact state!
    let rb = engine
        .rollback_batch(&rename.batch_group_id, "user_desktop")
        .unwrap();
    assert!(rb.removed_paths.contains(&"adr/design.md".to_string()));
    assert_eq!(engine.list_bookmarks().unwrap(), before);
    assert!(!kb_dir.path().join("adr/design.md").exists());
    assert_eq!(
        fs::read_to_string(kb_dir.path().join("adr/old-name.md")).unwrap(),
        target_before_full
    );
    assert_eq!(
        fs::read_to_string(kb_dir.path().join("guides/index.md")).unwrap(),
        ref_before_full
    );

    // Also verify batch rollback works for a zero-intrusion plain ID-less note!
    let _plain = engine
        .create_note(CreateNoteRequest {
            rel_path: "plain-a.md".into(),
            content: "# Plain A\n".into(),
            actor: "user_desktop".into(),
            ..Default::default()
        })
        .unwrap();
    let plain_rename = engine
        .rename_note("plain-a.md", "plain-b.md", None, "user_desktop")
        .unwrap();
    assert!(kb_dir.path().join("plain-b.md").is_file());
    engine
        .rollback_batch(&plain_rename.batch_group_id, "user_desktop")
        .unwrap();
    assert!(kb_dir.path().join("plain-a.md").is_file());
    assert!(!kb_dir.path().join("plain-b.md").exists());
}

#[test]
fn rollback_backup_recovers_post_rename_edits_and_links_even_without_ids() {
    for stable_id in [false, true] {
        let root = TempDir::new().unwrap();
        let data = TempDir::new().unwrap();
        let mut engine = KbEngine::init_new(
            root.path(),
            data.path(),
            &KbManifest::default_with_name("回滚备份", ""),
        )
        .unwrap();
        let original = engine
            .create_note(CreateNoteRequest {
                rel_path: "old.md".into(),
                content: "原始内容".into(),
                note_type: stable_id.then(|| "adr".to_owned()),
                ..Default::default()
            })
            .unwrap();
        engine
            .create_note(CreateNoteRequest {
                rel_path: "related.md".into(),
                content: "参见 [[old]]".into(),
                ..Default::default()
            })
            .unwrap();
        engine.set_bookmarks(&["old.md".into()]).unwrap();
        let rename = engine
            .rename_note("old.md", "new.md", None, "user_desktop")
            .unwrap();
        let renamed = engine.read_note("new.md").unwrap();
        assert!(
            engine
                .list_history("new.md", 10)
                .unwrap()
                .iter()
                .any(|snap| snap.batch_group_id.as_ref() == Some(&rename.batch_group_id))
        );
        let later = format!("{}\n新写的段落", renamed.content);
        fs::write(root.path().join("new.md"), &later).unwrap();
        let rollback = engine
            .rollback_batch(&rename.batch_group_id, "user_desktop")
            .unwrap();
        let backup = rollback.backup_batch_group_id.expect("backup");
        assert_ne!(backup, rename.batch_group_id);
        assert!(
            engine
                .list_history("old.md", 10)
                .unwrap()
                .iter()
                .any(|snap| snap.batch_group_id.as_ref() == Some(&backup))
        );
        assert_eq!(
            engine.read_note("old.md").unwrap().content,
            original.content
        );
        assert_eq!(engine.list_bookmarks().unwrap(), ["old.md"]);
        assert_eq!(
            engine.read_note("related.md").unwrap().content,
            "参见 [[old]]"
        );
        let before_redo = engine.read_note("old.md").unwrap().revision;
        assert!(before_redo > renamed.revision);

        engine.rollback_batch(&backup, "user_desktop").unwrap();
        let recovered = engine.read_note("new.md").unwrap();
        assert_eq!(recovered.content, later);
        assert!(recovered.revision > before_redo);
        assert!(!root.path().join("old.md").exists());
        assert_eq!(
            engine.read_note("related.md").unwrap().content,
            "参见 [[new]]"
        );
        assert_eq!(engine.list_bookmarks().unwrap(), ["new.md"]);
    }
}

#[cfg(unix)]
#[test]
fn move_and_restore_preserve_private_note_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("权限", ""),
    )
    .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "related.md".into(),
            content: "参考".into(),
            ..Default::default()
        })
        .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "private.md".into(),
            content: "[参考](related.md)".into(),
            ..Default::default()
        })
        .unwrap();
    let old_path = root.path().join("private.md");
    let new_path = root.path().join("folder/private.md");
    fs::set_permissions(&old_path, fs::Permissions::from_mode(0o600)).unwrap();
    let renamed = engine
        .rename_note(
            "private.md",
            "folder/private.md",
            Some(true),
            "user_desktop",
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(&new_path).unwrap(),
        "[参考](../related.md)"
    );
    assert_eq!(
        fs::metadata(&new_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    engine
        .rollback_batch(&renamed.batch_group_id, "user_desktop")
        .unwrap();
    assert_eq!(
        fs::metadata(&old_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn first_property_edit_keeps_plain_markdown_history_available_for_undo_and_redo() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("历史", ""),
    )
    .unwrap();
    let first = engine
        .create_note(CreateNoteRequest {
            rel_path: "plain.md".into(),
            content: "普通文本".into(),
            ..Default::default()
        })
        .unwrap();
    let structured = engine
        .update_note(UpdateNoteRequest {
            rel_path: first.rel_path.clone(),
            properties_patch: Some(json_map(json!({"owner": "张三"}))),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(structured.note_key, first.note_key);
    let history = engine.list_history(&structured.note_key, 10).unwrap();
    assert_eq!(history.len(), 1);
    let plain = engine
        .restore_snapshot(&history[0].id, "user_desktop")
        .unwrap();
    assert_eq!(plain.content, first.content);
    let redo = engine.list_history(&plain.note_key, 10).unwrap();
    assert_eq!(redo.len(), 2);
    assert_eq!(
        engine
            .restore_snapshot(&redo[0].id, "user_desktop")
            .unwrap()
            .content,
        structured.content
    );
}

#[test]
fn rollback_never_overwrites_a_reused_path_or_removes_the_moved_note() {
    for stable_id in [false, true] {
        for entire_batch in [false, true] {
            let root = TempDir::new().unwrap();
            let data = TempDir::new().unwrap();
            let mut engine = KbEngine::init_new(
                root.path(),
                data.path(),
                &KbManifest::default_with_name("重名保护", ""),
            )
            .unwrap();
            let note = engine
                .create_note(CreateNoteRequest {
                    rel_path: "old.md".into(),
                    content: "原始内容".into(),
                    note_type: stable_id.then(|| "adr".to_owned()),
                    ..Default::default()
                })
                .unwrap();
            let rename = engine
                .rename_note("old.md", "new.md", None, "user_desktop")
                .unwrap();
            let snapshots = engine.list_batch_history(&rename.batch_group_id).unwrap();
            // An external editor can reuse the path before the filesystem watcher runs.
            fs::write(root.path().join("old.md"), "另外一篇笔记").unwrap();
            let result = if entire_batch {
                engine
                    .rollback_batch(&rename.batch_group_id, "user_desktop")
                    .map(|_| ())
            } else {
                engine
                    .restore_snapshot(&snapshots[0].id, "user_desktop")
                    .map(|_| ())
            };
            assert!(
                matches!(result, Err(EngineError::AlreadyExists(_))),
                "occupied destination, stable_id={stable_id}, entire_batch={entire_batch}: {result:?}"
            );
            assert_eq!(
                fs::read_to_string(root.path().join("old.md")).unwrap(),
                "另外一篇笔记"
            );
            assert_eq!(
                fs::read_to_string(root.path().join("new.md")).unwrap(),
                note.content
            );
        }
    }
}

#[test]
fn optimistic_concurrency_snapshots_diff_trash_daily_templates_and_assets() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let manifest = KbManifest::default_with_name("日常写作库", "");
    let mut engine = KbEngine::init_new(kb_dir.path(), data_dir.path(), &manifest).unwrap();

    // 1. Create note, update, verify optimistic concurrency conflict payload
    let created = engine
        .create_note(CreateNoteRequest {
            rel_path: "inbox/note.md".into(),
            content: "# 初版\n\n第一行\n".into(),
            actor: "user_desktop".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(created.revision, 1);

    let v2 = engine
        .update_note(UpdateNoteRequest {
            rel_path: "inbox/note.md".into(),
            base_revision: Some(1),
            content: Some("# 第二版\n\n第一行\n新增第二行\n".into()),
            reason: Some(SnapshotReason::AgentWrite),
            actor: "agent:run_01".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(v2.revision, 2);

    // Stale `base_revision: 1` returns structured `EngineError::Conflict` with latest snapshot!
    let err = engine
        .update_note(UpdateNoteRequest {
            rel_path: "inbox/note.md".into(),
            base_revision: Some(1),
            content: Some("# 冲突覆盖尝试".into()),
            actor: "user_mobile".into(),
            ..Default::default()
        })
        .unwrap_err();
    match err {
        EngineError::Conflict(detail) => {
            assert_eq!(detail.expected_revision, 1);
            assert_eq!(detail.current_revision, 2);
            assert!(detail.current_content.contains("新增第二行"));
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // 2. Zstd snapshot history, unified diff, and restore
    let history = engine.list_history("inbox/note.md", 10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].reason, SnapshotReason::AgentWrite);
    let diff = engine.diff_snapshot(&history[0].id, None).unwrap();
    assert!(diff.unified_diff.contains("-# 初版"));
    assert!(diff.unified_diff.contains("+# 第二版"));
    assert!(diff.added_lines >= 2);
    assert!(diff.removed_lines >= 1);

    let restored = engine
        .restore_snapshot(&history[0].id, "user_desktop")
        .unwrap();
    assert_eq!(restored.content, "# 初版\n\n第一行\n");

    // 3. Soft-delete to trash -> list -> restore -> delete again -> retention purge
    let trash_item = engine
        .delete_note("inbox/note.md", Some(restored.revision), "user_desktop", 30)
        .unwrap();
    assert!(!kb_dir.path().join("inbox/note.md").exists());
    assert_eq!(engine.list_trash().unwrap().len(), 1);

    let back = engine.restore_trash(&trash_item.id, None).unwrap();
    assert_eq!(back.content, "# 初版\n\n第一行\n");
    assert!(engine.list_trash().unwrap().is_empty());

    let trash2 = engine
        .delete_note("inbox/note.md", None, "user_desktop", 7)
        .unwrap();
    // Not expired yet -> purge expired_only removes 0
    assert_eq!(engine.purge_trash(None, true, Some(Utc::now())).unwrap(), 0);
    // 10 days later -> purge expired_only removes 1
    assert_eq!(
        engine
            .purge_trash(None, true, Some(Utc::now() + Duration::days(10)))
            .unwrap(),
        1
    );
    assert!(engine.list_trash().unwrap().is_empty());
    assert!(is_valid_prefixed_id(&trash2.id, "tr_"));

    // 4. Templates & Daily Notes (`{{YYYY}}`, `{{MM}}`, `{{DD}}`, `{{date}}`, `{{time}}`, `{{title}}`, `{{project}}`)
    let tpl_text =
        "# {{title}} ({{date}} {{time}})\n\n项目：{{project}} · 年月日 {{YYYY}}/{{MM}}/{{DD}}\n";
    engine.upsert_template("daily", tpl_text).unwrap();
    let rendered = render_template(
        tpl_text,
        &TemplateVars {
            title: Some("研发日报".into()),
            project: Some("pigcode".into()),
            date: NaiveDate::from_ymd_opt(2026, 12, 7),
            time: Some("09:30".into()),
        },
    );
    assert_eq!(
        rendered,
        "# 研发日报 (2026-12-07 09:30)\n\n项目：pigcode · 年月日 2026/12/07\n"
    );

    let d1 = engine
        .open_daily_note(
            NaiveDate::from_ymd_opt(2026, 12, 7),
            Some("pigcode"),
            "user_desktop",
        )
        .unwrap();
    assert!(d1.created);
    assert_eq!(d1.note.rel_path, "daily/2026/2026-12-07.md");
    assert!(d1.note.content.contains("项目：pigcode"));

    let d2 = engine
        .open_daily_note(
            NaiveDate::from_ymd_opt(2026, 12, 7),
            Some("pigcode"),
            "user_desktop",
        )
        .unwrap();
    assert!(
        !d2.created,
        "reopening existing daily note must be idempotent"
    );

    // 5. Bookmarks, Assets & Tree
    let bms = engine
        .set_bookmarks(&["daily/2026/2026-12-07.md".to_string()])
        .unwrap();
    assert_eq!(bms, vec!["daily/2026/2026-12-07.md"]);

    let asset = engine
        .write_asset_bytes("assets/diagram.png", b"\x89PNG\r\n\x1a\nfake")
        .unwrap();
    assert_eq!(asset.mime_type, "image/png");
    let (bytes, rec) = engine.read_asset_bytes("assets/diagram.png").unwrap();
    assert_eq!(bytes, b"\x89PNG\r\n\x1a\nfake");
    assert_eq!(rec.sha256, asset.sha256);

    let tree = engine.tree().unwrap();
    assert!(tree.iter().any(|n| n.is_dir && n.name == "assets"));
    assert!(tree.iter().any(|n| n.is_dir && n.name == "daily"));
}

#[test]
fn scale_1000_notes_incremental_reindex_and_view_speed() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let manifest = KbManifest::default_with_name("千篇压测库", "");
    let mut engine = KbEngine::init_new(kb_dir.path(), data_dir.path(), &manifest).unwrap();

    // Generate 1,000 small notes on disk across 10 folders.
    for i in 0..1000usize {
        let folder = kb_dir.path().join(format!("sec-{:02}", i % 10));
        fs::create_dir_all(&folder).unwrap();
        let next = (i + 1) % 1000;
        let status = match i % 3 {
            0 => "accepted",
            1 => "proposed",
            _ => "deprecated",
        };
        let md = format!(
            "---\nid: nt_{:026}\ntype: adr\nstatus: {status}\npriority: {}\ntags:\n  - bench/s{}\n---\n\n# 笔记 {i:04}\n\n关联 [[note-{next:04}]]，测试中文双链与增量索引速度。\n",
            i + 1,
            i % 100,
            i % 5
        );
        fs::write(folder.join(format!("note-{i:04}.md")), md).unwrap();
    }

    let full_start = Instant::now();
    let report = engine.reindex_all(false).unwrap();
    let full_ms = full_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(report.indexed_notes, 1000);
    assert_eq!(report.ghost_links, 0);

    // Measure incremental single-file reindex latency inside a 1,000-note KB!
    let target_rel = "sec-05/note-0505.md";
    let target_abs = kb_dir.path().join(target_rel);
    let mut edited = fs::read_to_string(&target_abs).unwrap();
    edited.push_str("\n新增增量更新段落：IncrementalReindexProbe。\n");
    fs::write(&target_abs, edited).unwrap();

    let inc_start = Instant::now();
    let updated = engine
        .reindex_file(target_rel)
        .unwrap()
        .expect("note reindexed");
    let inc_ms = inc_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(updated.revision, 2);

    // Measure search & 1,000-note declarative Data View query latency.
    let search_start = Instant::now();
    let hits = engine
        .search(&SearchQuery {
            text: "IncrementalReindexProbe".into(),
            ..Default::default()
        })
        .unwrap();
    let search_ms = search_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rel_path, target_rel);

    let view_start = Instant::now();
    let vres = engine
        .query_ad_hoc_view(
            &DataViewDef {
                schema_version: 1,
                slug: "bench".into(),
                name: "Bench".into(),
                layout: ViewLayout::Table,
                source: ViewSource {
                    note_types: vec!["adr".into()],
                    ..Default::default()
                },
                filter: Some(FilterExpr::condition(
                    "status",
                    FilterCmp::Eq,
                    Some(json!("accepted")),
                )),
                sort: vec![SortRule {
                    field: "priority".into(),
                    dir: SortDir::Desc,
                }],
                group_by: None,
                columns: vec!["$title".into(), "status".into(), "$backlink_count".into()],
            },
            &ViewQueryOptions::default(),
        )
        .unwrap();
    let view_ms = view_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(vres.total_count, 334);

    eprintln!(
        "[slice1-1000-notes] full_reindex={full_ms:.2}ms single_inc_reindex={inc_ms:.2}ms search={search_ms:.2}ms view_1k={view_ms:.2}ms"
    );
    // Strict budget in release (< 50ms); generous guard in unoptimized debug mode.
    #[cfg(not(debug_assertions))]
    assert!(
        inc_ms < 50.0,
        "1,000-note single-file incremental reindex exceeded 50ms budget: {inc_ms:.2}ms"
    );
    #[cfg(debug_assertions)]
    assert!(
        inc_ms < 250.0,
        "1,000-note single-file incremental reindex unexpectedly slow in debug: {inc_ms:.2}ms"
    );
}

#[test]
fn security_regression_trash_id_traversal_and_reserved_internal_dirs() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let victim_dir = TempDir::new().unwrap();
    let victim_file = victim_dir.path().join("must-survive.txt");
    fs::write(&victim_file, "untouched").unwrap();

    // Seed real `.git/config` and `.pigcode-kb/manifest.json` inside kb_root.
    let manifest = KbManifest::default_with_name("安全回归库", "");
    let mut engine = KbEngine::init_new(kb_dir.path(), data_dir.path(), &manifest).unwrap();
    fs::create_dir_all(kb_dir.path().join(".git/hooks")).unwrap();
    fs::write(
        kb_dir.path().join(".git/config"),
        "[core]\n\tbare = false\n",
    )
    .unwrap();

    // Create and soft-delete a real note so we have a valid trash item & snapshot dir on disk.
    let note = engine
        .create_note(CreateNoteRequest {
            rel_path: "normal.md".into(),
            content: "# Normal Note\n".into(),
            actor: "user_desktop".into(),
            ..Default::default()
        })
        .unwrap();
    let trash_item = engine
        .delete_note("normal.md", Some(note.revision), "user_desktop", 30)
        .unwrap();

    // 1. Defect 1 regression: `purge_trash` / `restore_trash` MUST reject non-`tr_<ulid>` IDs
    //    and NEVER touch `<data_dir>` or arbitrary absolute/parent paths!
    let victim_abs = victim_dir.path().to_string_lossy().into_owned();
    for malicious_id in [
        "..",
        "../..",
        "../snapshots",
        "tr_../../../etc",
        &victim_abs,
        "",
        "not-a-trash-id",
    ] {
        assert!(
            matches!(
                engine.purge_trash(Some(malicious_id), false, None),
                Err(EngineError::PathTraversal { .. })
            ),
            "purge_trash must reject malicious trash_id={malicious_id:?}"
        );
        assert!(
            matches!(
                engine.restore_trash(malicious_id, None),
                Err(EngineError::PathTraversal { .. })
            ),
            "restore_trash must reject malicious trash_id={malicious_id:?}"
        );
    }
    assert!(data_dir.path().join("index.sqlite").is_file());
    assert!(data_dir.path().join("snapshots").is_dir());
    assert!(victim_file.is_file());

    // Valid format but nonexistent `tr_<ulid>` returns Ok(0) cleanly without error or side effects.
    let ghost_tr = new_trash_id();
    assert_eq!(engine.purge_trash(Some(&ghost_tr), false, None).unwrap(), 0);
    assert_eq!(engine.list_trash().unwrap().len(), 1);

    // 2. Defect 2 regression: `.git/**` and `.pigcode-kb/**` (any casing) MUST be blocked on
    //    all user-facing note, asset, rename, bookmark, and trash-restore operations!
    for reserved in [
        ".git",
        ".git/config",
        ".git/hooks/pre-commit",
        ".GIT/HEAD",
        "nested/.git/config",
        ".pigcode-kb",
        ".pigcode-kb/manifest.json",
        ".pigcode-kb/types/adr.json",
        ".PIGCODE-KB/manifest.json",
    ] {
        assert!(
            matches!(
                engine.read_note(reserved),
                Err(EngineError::PathTraversal { .. })
            ),
            "read_note must reject {reserved}"
        );
        assert!(
            matches!(
                engine.create_note(CreateNoteRequest {
                    rel_path: reserved.into(),
                    content: "pwn".into(),
                    actor: "user_mobile".into(),
                    ..Default::default()
                }),
                Err(EngineError::PathTraversal { .. })
            ),
            "create_note must reject {reserved}"
        );
        assert!(
            matches!(
                engine.update_note(UpdateNoteRequest {
                    rel_path: reserved.into(),
                    content: Some("pwn".into()),
                    actor: "user_mobile".into(),
                    ..Default::default()
                }),
                Err(EngineError::PathTraversal { .. })
            ),
            "update_note must reject {reserved}"
        );
        assert!(
            matches!(
                engine.delete_note(reserved, None, "user_mobile", 30),
                Err(EngineError::PathTraversal { .. })
            ),
            "delete_note must reject {reserved}"
        );
        assert!(
            matches!(
                engine.write_asset_bytes(reserved, b"pwn"),
                Err(EngineError::PathTraversal { .. })
            ),
            "write_asset_bytes must reject {reserved}"
        );
        assert!(
            matches!(
                engine.read_asset_bytes(reserved),
                Err(EngineError::PathTraversal { .. })
            ),
            "read_asset_bytes must reject {reserved}"
        );
        assert!(
            matches!(
                engine.restore_trash(&trash_item.id, Some(reserved)),
                Err(EngineError::PathTraversal { .. })
            ),
            "restore_trash override_rel_path must reject {reserved}"
        );
        assert!(
            matches!(
                engine.set_bookmarks(&[reserved.to_string()]),
                Err(EngineError::PathTraversal { .. })
            ),
            "set_bookmarks must reject {reserved}"
        );
    }

    // Rename into or out of reserved internal dirs must also be rejected!
    let live = engine
        .create_note(CreateNoteRequest {
            rel_path: "live.md".into(),
            content: "# Live\n".into(),
            actor: "user_mobile".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        engine.rename_note(
            &live.rel_path,
            ".pigcode-kb/manifest.json",
            None,
            "user_mobile"
        ),
        Err(EngineError::PathTraversal { .. })
    ));
    assert!(matches!(
        engine.rename_note(
            &live.rel_path,
            ".git/hooks/post-checkout",
            None,
            "user_mobile"
        ),
        Err(EngineError::PathTraversal { .. })
    ));
    assert!(matches!(
        engine.rename_note(".git/config", "leaked.md", None, "user_mobile"),
        Err(EngineError::PathTraversal { .. })
    ));

    // Confirm `.pigcode-kb/manifest.json` and `.git/config` remained completely unmodified,
    // while `MetaStore` / `upsert_type` continues working normally.
    assert_eq!(engine.manifest().unwrap().name, "安全回归库");
    assert!(
        fs::read_to_string(kb_dir.path().join(".git/config"))
            .unwrap()
            .contains("bare = false")
    );
    engine.upsert_type(&sample_adr_schema()).unwrap();
    assert_eq!(engine.list_types().unwrap().len(), 1);
}

#[test]
fn canonical_filename_stem_title_legacy_yaml_search_and_user_property_count() {
    // 1. Canonical stem helper handles nested folders, CJK + spaces, and `.md`/`.MD` casing.
    assert_eq!(
        stem_of_rel_path("adr/ADR-0001 知识库架构总览.md"),
        "ADR-0001 知识库架构总览"
    );
    assert_eq!(stem_of_rel_path("README.MD"), "README");
    assert_eq!(stem_of_rel_path("notes/Mixed.Md"), "Mixed");

    // 2. Existing directory with legacy YAML `title:` AND body `# H1` that differ from filename:
    //    - `notes.title` MUST be the filename stem (Obsidian single-canonical-title rule)
    //    - On-disk file MUST remain byte-exact untouched (zero-intrusion)
    //    - Legacy YAML `title:` MUST still be searchable via `notes_fts.aliases` (both >=3 & 2-char CJK)
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    fs::create_dir_all(kb_dir.path().join("adr")).unwrap();

    let legacy_raw = "\
---
id: nt_01JXYZ9A8B7C6D5E4F3G2H1J0K
title: 遗留历史导入标题
aliases:
  - 既有别名
created_at: 2026-12-01T00:00:00Z
updated_at: 2026-12-07T00:00:00Z
source:
  host_id: host_local
---

# 正文一级标题不覆盖文件名

正文讨论同步策略。
";
    let legacy_rel = "adr/ADR-0001 知识库架构总览.md";
    fs::write(kb_dir.path().join(legacy_rel), legacy_raw).unwrap();

    let plain_h1_raw = "# 仅正文一级标题\n\n普通笔记无 YAML。\n";
    let plain_rel = "guides/并发与同步指南.md";
    fs::create_dir_all(kb_dir.path().join("guides")).unwrap();
    fs::write(kb_dir.path().join(plain_rel), plain_h1_raw).unwrap();

    let mut engine = KbEngine::open(kb_dir.path(), data_dir.path(), "obsidian-title-kb").unwrap();
    let report = engine.reindex_all(false).unwrap();
    assert_eq!(report.indexed_notes, 2);

    let legacy_note = engine.read_note(legacy_rel).unwrap();
    assert_eq!(legacy_note.title, "ADR-0001 知识库架构总览");
    assert_eq!(
        fs::read_to_string(kb_dir.path().join(legacy_rel)).unwrap(),
        legacy_raw,
        "legacy YAML `title:` on disk must stay byte-exact untouched"
    );

    let plain_note = engine.read_note(plain_rel).unwrap();
    assert_eq!(plain_note.title, "并发与同步指南");

    // Tree nodes and search results expose canonical filename stem as title.
    let by_canonical = engine
        .search(&SearchQuery {
            text: "知识库架构总览".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_canonical.len(), 1);
    assert_eq!(by_canonical[0].rel_path, legacy_rel);
    assert_eq!(by_canonical[0].title, "ADR-0001 知识库架构总览");

    // Searching by legacy YAML `title:` hits cleanly via `notes_fts.aliases` (FTS5 trigram + 2-char CJK).
    let by_legacy_full = engine
        .search(&SearchQuery {
            text: "遗留历史导入标题".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_legacy_full.len(), 1);
    assert_eq!(by_legacy_full[0].rel_path, legacy_rel);
    assert_eq!(by_legacy_full[0].title, "ADR-0001 知识库架构总览");

    let by_legacy_2c = engine
        .search(&SearchQuery {
            text: "遗留".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_legacy_2c.len(), 1);
    assert_eq!(by_legacy_2c[0].rel_path, legacy_rel);

    // Existing YAML `aliases` continue to hit cleanly alongside legacy `title:`.
    let by_existing_alias = engine
        .search(&SearchQuery {
            text: "既有别名".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_existing_alias.len(), 1);
    assert_eq!(by_existing_alias[0].rel_path, legacy_rel);

    // Renaming updates canonical `notes.title` to the new filename stem while preserving legacy YAML `title:`!
    let renamed_rel = "adr/ADR-0001 知识库极简规范.md";
    engine
        .rename_note(legacy_rel, renamed_rel, None, "user_desktop")
        .unwrap();
    let renamed_note = engine.read_note(renamed_rel).unwrap();
    assert_eq!(renamed_note.title, "ADR-0001 知识库极简规范");
    assert_eq!(
        fs::read_to_string(kb_dir.path().join(renamed_rel)).unwrap(),
        legacy_raw
    );
    let legacy_after_rename = engine
        .search(&SearchQuery {
            text: "遗留历史导入标题".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(legacy_after_rename.len(), 1);
    assert_eq!(legacy_after_rename[0].rel_path, renamed_rel);
    assert_eq!(legacy_after_rename[0].title, "ADR-0001 知识库极简规范");

    // 3. `user_property_count` & `is_internal_frontmatter_key` exclude internal system metadata
    //    (`id`, `created_at`, `updated_at`, `source`, `title`).
    assert_eq!(
        INTERNAL_FRONTMATTER_KEYS,
        &["id", "created_at", "updated_at", "source", "title"]
    );
    for k in INTERNAL_FRONTMATTER_KEYS {
        assert!(is_internal_frontmatter_key(k));
    }
    assert!(!is_internal_frontmatter_key("status"));
    assert!(!is_internal_frontmatter_key("tags"));
    assert!(!is_internal_frontmatter_key("aliases"));
    assert!(!is_internal_frontmatter_key("type"));

    let empty_map = Map::new();
    assert_eq!(user_property_count(&empty_map), 0);

    let internal_only = json_map(json!({
        "id": "nt_01JXYZ9A8B7C6D5E4F3G2H1J0K",
        "created_at": "2026-12-01T00:00:00Z",
        "updated_at": "2026-12-07T00:00:00Z",
        "source": { "host_id": "host_local" },
        "title": "遗留标题",
    }));
    assert_eq!(user_property_count(&internal_only), 0);

    let legacy_fm_map = legacy_note
        .frontmatter
        .expect("legacy note has frontmatter");
    // Only `aliases` is a user property; `id`, `title`, `created_at`, `updated_at`, `source` are internal.
    assert_eq!(user_property_count(&legacy_fm_map), 1);

    let (parsed_fm, _, _) = YamlFrontmatter::split_markdown(legacy_raw);
    assert_eq!(parsed_fm.unwrap().user_property_count(), 1);

    let with_user_props = json_map(json!({
        "id": "nt_01JXYZ9A8B7C6D5E4F3G2H1J0K",
        "title": "遗留标题",
        "status": "accepted",
        "owner": "架构组",
    }));
    assert_eq!(user_property_count(&with_user_props), 2);
}

fn json_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("expected JSON object"),
    }
}

fn sample_adr_schema() -> NoteTypeSchema {
    NoteTypeSchema {
        schema_version: 1,
        slug: "adr".into(),
        name: "架构决策 (ADR)".into(),
        icon: Some("scale".into()),
        color: Some("amber".into()),
        default_folder: Some("adr".into()),
        default_template: Some("adr".into()),
        fields: vec![
            FieldDef {
                description: None,
                key: "status".into(),
                label: "状态".into(),
                kind: FieldKind::Select,
                required: true,
                default: Some(json!("proposed")),
                options: vec![
                    SelectOption {
                        value: "proposed".into(),
                        label: "提议中".into(),
                        color: Some("zinc".into()),
                    },
                    SelectOption {
                        value: "accepted".into(),
                        label: "已采纳".into(),
                        color: Some("emerald".into()),
                    },
                    SelectOption {
                        value: "deprecated".into(),
                        label: "已废弃".into(),
                        color: Some("rose".into()),
                    },
                ],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "decided_on".into(),
                label: "决策日期".into(),
                kind: FieldKind::Date,
                required: false,
                default: None,
                options: vec![],
                multiple: false,
                target_types: vec![],
            },
            FieldDef {
                description: None,
                key: "related".into(),
                label: "关联笔记".into(),
                kind: FieldKind::Relation,
                required: false,
                default: None,
                options: vec![],
                multiple: true,
                target_types: vec!["adr".into()],
            },
        ],
    }
}

#[test]
fn premerge_p0_p1_security_sql_like_rename_and_daily_title_regressions() {
    let kb_dir = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        kb_dir.path(),
        data_dir.path(),
        &KbManifest::default_with_name("Audit KB", ""),
    )
    .unwrap();

    // 1. P0: Internal symlinks pointing to `.git` or `.pigcode-kb` MUST be rejected!
    fs::create_dir_all(kb_dir.path().join(".git/hooks")).unwrap();
    fs::write(kb_dir.path().join(".git/config"), "[core]\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(kb_dir.path().join(".git"), kb_dir.path().join("sneaky-git"))
            .unwrap();
        std::os::unix::fs::symlink(
            kb_dir.path().join(".pigcode-kb"),
            kb_dir.path().join("sneaky-meta"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            kb_dir.path().join(".git/config"),
            kb_dir.path().join("git-config.md"),
        )
        .unwrap();

        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "sneaky-git/config"),
            Err(EngineError::PathTraversal { .. })
        ));
        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "sneaky-git/hooks/pre-commit"),
            Err(EngineError::PathTraversal { .. })
        ));
        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "sneaky-meta/manifest.json"),
            Err(EngineError::PathTraversal { .. })
        ));
        assert!(matches!(
            resolve_path_within_root(kb_dir.path(), "git-config.md"),
            Err(EngineError::PathTraversal { .. })
        ));
        assert!(matches!(
            engine.read_note("git-config.md"),
            Err(EngineError::PathTraversal { .. })
        ));
    }

    // 2. P0: Missing KB root error MUST NOT expose host absolute path.
    let missing_root = kb_dir.path().join("does-not-exist-secret-segment");
    let open_err = KbEngine::open(&missing_root, data_dir.path(), "Missing")
        .err()
        .expect("opening missing root must fail");
    let err_msg = open_err.to_string();
    assert!(
        !err_msg.contains("does-not-exist-secret-segment")
            && !err_msg.contains(&missing_root.display().to_string()),
        "EngineError::NotFound leaked absolute path: {err_msg}"
    );

    // 3. P1: SQL LIKE folder prefix escaping (`2026_q1` MUST NOT match `2026Xq1`!).
    engine
        .create_note(CreateNoteRequest {
            rel_path: "2026_q1/sub/target.md".into(),
            content: "Quarterly plan marker ALPHA_LIKE_TOKEN.\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "2026Xq1/sub/decoy.md".into(),
            content: "Decoy plan marker ALPHA_LIKE_TOKEN.\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "100%done/sub/pct.md".into(),
            content: "Percent marker ALPHA_LIKE_TOKEN.\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "100XYZdone/sub/pct_decoy.md".into(),
            content: "Percent decoy marker ALPHA_LIKE_TOKEN.\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();

    let listed = engine.index().list_notes(Some("2026_q1")).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].rel_path, "2026_q1/sub/target.md");

    let searched = engine
        .search(&SearchQuery {
            text: "ALPHA_LIKE_TOKEN".into(),
            folder_prefix: Some("2026_q1".into()),
            expand_graph_hops: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].rel_path, "2026_q1/sub/target.md");

    let pct_view = engine
        .query_ad_hoc_view(
            &DataViewDef {
                schema_version: 1,
                slug: "pct-check".into(),
                name: "Pct Check".into(),
                layout: ViewLayout::Table,
                source: ViewSource {
                    note_types: vec![],
                    folder_prefix: Some("100%done".into()),
                    tags: vec![],
                },
                filter: None,
                sort: vec![],
                group_by: None,
                columns: vec!["$title".into()],
            },
            &ViewQueryOptions::default(),
        )
        .unwrap();
    assert_eq!(pct_view.rows.len(), 1);
    assert_eq!(pct_view.rows[0].rel_path, "100%done/sub/pct.md");

    // 4. P1: `rename_note` with `update_links = Some(false)` MUST NOT rewrite backlinks.
    engine
        .create_note(CreateNoteRequest {
            rel_path: "notes/origin.md".into(),
            content: "Origin body.\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();
    engine
        .create_note(CreateNoteRequest {
            rel_path: "notes/ref.md".into(),
            content: "Refers to [[origin]].\n".into(),
            note_type: None,
            properties: None,
            actor: "user_desktop".into(),
        })
        .unwrap();
    let res_no_update = engine
        .rename_note(
            "notes/origin.md",
            "notes/moved.md",
            Some(false),
            "user_desktop",
        )
        .unwrap();
    assert_eq!(res_no_update.updated_link_count, 0);
    assert!(res_no_update.updated_files.is_empty());
    let ref_body = fs::read_to_string(kb_dir.path().join("notes/ref.md")).unwrap();
    assert_eq!(ref_body, "Refers to [[origin]].\n");

    // 5. P1 Spec §3.2: Daily note fallback without template does NOT inject duplicate `# YYYY-MM-DD`.
    let daily = engine
        .open_daily_note(NaiveDate::from_ymd_opt(2026, 12, 8), None, "user_desktop")
        .unwrap();
    assert!(daily.created);
    assert_eq!(daily.note.title, "2026-12-08");
    assert_eq!(daily.note.body, "");
    assert!(!daily.note.content.contains("# 2026-12-08"));
}

#[test]
fn external_edit_before_watcher_keeps_revision_body_and_index_consistent() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("本地笔记", ""),
    )
    .unwrap();
    let path = "笔记.md";
    let original = engine
        .create_note(CreateNoteRequest {
            rel_path: path.into(),
            content: "# 昨天\n\n#计划\n".into(),
            ..Default::default()
        })
        .unwrap();
    // Same byte length. Neither timestamps nor the asynchronous watcher are
    // authoritative while another editor is writing in this directory.
    let external = "# 今天\n\n#完成\n";
    fs::write(root.path().join(path), external).unwrap();
    let fresh = engine.read_note(path).unwrap();
    assert_eq!(fresh.content, external);
    assert_ne!(fresh.content_sha256, original.content_sha256);
    assert_eq!(fresh.revision, original.revision + 1);
    assert!(fresh.tags.iter().any(|tag| tag == "完成"));
    assert_eq!(engine.read_note(path).unwrap().revision, fresh.revision);
    engine.reindex_file(path).unwrap();
    assert_eq!(engine.read_note(path).unwrap().revision, fresh.revision);
}

#[test]
fn external_edit_before_watcher_rejects_stale_update_and_delete() {
    for delete in [false, true] {
        let root = TempDir::new().unwrap();
        let data = TempDir::new().unwrap();
        let mut engine = KbEngine::init_new(
            root.path(),
            data.path(),
            &KbManifest::default_with_name("本地笔记", ""),
        )
        .unwrap();
        let path = "work.md";
        let original = engine
            .create_note(CreateNoteRequest {
                rel_path: path.into(),
                content: "原始版本".into(),
                ..Default::default()
            })
            .unwrap();
        fs::write(root.path().join(path), "外部编辑").unwrap();
        let result = if delete {
            engine
                .delete_note(path, Some(original.revision), "user_mobile", 30)
                .map(|_| ())
        } else {
            engine
                .update_note(UpdateNoteRequest {
                    rel_path: path.into(),
                    base_revision: Some(original.revision),
                    body: Some("内部编辑".into()),
                    ..Default::default()
                })
                .map(|_| ())
        };
        let Err(EngineError::Conflict(conflict)) = result else {
            panic!("stale operation must conflict: delete={delete}, result={result:?}");
        };
        assert_eq!(conflict.current_revision, original.revision + 1);
        assert_eq!(conflict.current_content, "外部编辑");
        assert_ne!(conflict.current_sha256, original.content_sha256);
        assert_eq!(
            fs::read_to_string(root.path().join(path)).unwrap(),
            "外部编辑"
        );
        assert!(engine.list_history(path, 8).unwrap().is_empty());
        assert!(engine.list_trash().unwrap().is_empty());
    }
}

#[test]
fn copying_a_structured_note_keeps_original_and_copy_independently_searchable() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("副本", ""),
    )
    .unwrap();
    let original = engine
        .create_note(CreateNoteRequest {
            rel_path: "计划.md".into(),
            content: "版本记录".into(),
            properties: Some(json_map(json!({"status":"active"}))),
            ..Default::default()
        })
        .unwrap();
    let copy = engine
        .create_note(CreateNoteRequest {
            rel_path: "计划 (冲突).md".into(),
            content: original.content.clone(),
            properties: original.frontmatter.clone(),
            ..Default::default()
        })
        .unwrap();
    assert!(copy.note_id.is_some());
    assert_ne!(original.note_id, copy.note_id);
    assert_eq!(
        engine.read_note(&original.note_key).unwrap().rel_path,
        "计划.md"
    );
    assert_eq!(copy.frontmatter.unwrap()["status"], "active");

    // An external file copy must be discoverable too. Index with a path key,
    // without rewriting the user's YAML or evicting the original.
    fs::write(root.path().join("外部副本.md"), &original.content).unwrap();
    engine.reindex_all(true).unwrap();
    let from_disk = engine.read_note("外部副本.md").unwrap();
    assert_eq!(from_disk.content, original.content);
    assert_ne!(from_disk.note_key, original.note_key);
    assert_eq!(
        engine.read_note(&original.note_key).unwrap().rel_path,
        "计划.md"
    );
    let hits = engine
        .search(&SearchQuery {
            text: "版本记录".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits.len(), 3);
}

#[test]
fn rebuilding_the_index_does_not_create_new_revisions_for_unchanged_files() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("重建", ""),
    )
    .unwrap();
    let note = engine
        .create_note(CreateNoteRequest {
            rel_path: "笔记.md".into(),
            content: "正文".into(),
            ..Default::default()
        })
        .unwrap();
    engine.reindex_all(true).unwrap();
    assert_eq!(engine.read_note("笔记.md").unwrap().revision, note.revision);
    assert!(matches!(
        engine.update_note_if_match(
            UpdateNoteRequest {
                rel_path: note.rel_path.clone(),
                base_revision: Some(note.revision),
                body: Some("覆盖".into()),
                ..Default::default()
            },
            Some("different")
        ),
        Err(EngineError::Conflict(_))
    ));
    assert_eq!(
        fs::read_to_string(root.path().join("笔记.md")).unwrap(),
        note.content
    );
}

#[test]
fn search_respects_paths_and_tag_filters_across_lexical_and_graph_hits() {
    let dir = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut kb = KbEngine::init_new(
        dir.path(),
        data.path(),
        &KbManifest::default_with_name("检索", ""),
    )
    .unwrap();
    for (path, body, tags, status) in [
        (
            "技术资料/部署_100%/手册.md",
            "部署脚本 [[其他/记录]]",
            "运维/生产",
            "done",
        ),
        (
            "技术资料/部署_100%/备忘.md",
            "部署脚本",
            "运维/测试",
            "pending",
        ),
        ("其他/记录.md", "操作历史", "运维/生产", "pending"),
        ("技术资料/部署A1000/手册.md", "说明", "说明", "done"),
    ] {
        kb.create_note(CreateNoteRequest {
            rel_path: path.into(),
            content: body.into(),
            properties: Some(json_map(json!({"tags":[tags], "status":status}))),
            ..Default::default()
        })
        .unwrap();
    }
    let search = |query: SearchQuery| kb.search(&query).unwrap();
    let by_path = search(SearchQuery {
        text: "技术资料/部署_100%/手册.md".to_owned(),
        ..Default::default()
    });
    assert_eq!(by_path[0].rel_path, "技术资料/部署_100%/手册.md");
    assert!(by_path[0].tags.iter().any(|tag| tag == "运维"));
    let by_folder = search(SearchQuery {
        text: "技术资料".into(),
        ..Default::default()
    });
    assert_eq!(by_folder.len(), 3);
    let by_tag = search(SearchQuery {
        text: "部署脚本 #运维/生产".into(),
        ..Default::default()
    });
    assert_eq!(by_tag.len(), 1);
    assert_eq!(by_tag[0].rel_path, "技术资料/部署_100%/手册.md");
    let scope = search(SearchQuery {
        text: "部署脚本".into(),
        folder_prefix: Some("技术资料/部署_100%".into()),
        properties: vec![("status".into(), "done".into())],
        expand_graph_hops: 2,
        ..Default::default()
    });
    assert_eq!(
        scope.len(),
        1,
        "graph hits must obey the same filters as text hits"
    );
}

#[test]
fn rename_refreshes_external_backlink_edits_before_splicing_text() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("引用", ""),
    )
    .unwrap();
    for (rel, body) in [
        ("old.md", "原笔记"),
        ("link.md", "[[old]]"),
        ("no-longer.md", "[[old]]"),
    ] {
        engine
            .create_note(CreateNoteRequest {
                rel_path: rel.into(),
                content: body.into(),
                ..Default::default()
            })
            .unwrap();
    }
    fs::write(root.path().join("link.md"), "prefix: [[old|保留别名]]").unwrap();
    fs::write(root.path().join("no-longer.md"), "1234567").unwrap();
    engine
        .rename_note("old.md", "new.md", Some(true), "user_desktop")
        .unwrap();
    assert_eq!(
        engine.read_note("link.md").unwrap().content,
        "prefix: [[new|保留别名]]"
    );
    assert_eq!(engine.read_note("no-longer.md").unwrap().content, "1234567");
}

#[test]
fn rename_splices_relative_links_and_self_links_in_one_pass() {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let mut engine = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("引用", ""),
    )
    .unwrap();
    for (rel, body) in [
        ("other.md", "另一篇"),
        ("old.md", "[外链](other.md) + [[old]] + [本页](old.md)"),
    ] {
        engine
            .create_note(CreateNoteRequest {
                rel_path: rel.into(),
                content: body.into(),
                ..Default::default()
            })
            .unwrap();
    }
    engine
        .rename_note("old.md", "folder/new.md", Some(true), "user_desktop")
        .unwrap();
    assert_eq!(
        engine.read_note("folder/new.md").unwrap().content,
        "[外链](../other.md) + [[new]] + [本页](new.md)"
    );
}

#[test]
fn private_formats_are_not_indexed_even_with_custom_ignore_globs() {
    let root = tempfile::tempdir().unwrap();
    let private = tempfile::tempdir().unwrap();
    let mut manifest = KbManifest::default_with_name("本地目录", "");
    manifest.ignore_globs = vec!["temporary/**".into()];
    let mut engine = KbEngine::init_new(root.path(), private.path(), &manifest).unwrap();
    std::fs::create_dir_all(root.path().join("nested/.Obsidian")).unwrap();
    std::fs::write(root.path().join("nested/.Obsidian/history.md"), "hidden").unwrap();
    std::fs::write(root.path().join("nested/work.BASE"), "not an asset").unwrap();
    let bytes = vec![7u8; 256 * 1024 + 137];
    std::fs::write(root.path().join("nested/media.bin"), &bytes).unwrap();
    engine.reindex_all(true).unwrap();
    assert!(engine.list_notes(None).unwrap().is_empty());
    let assets = engine.list_assets().unwrap();
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].rel_path, "nested/media.bin");
    assert_eq!(assets[0].byte_size, bytes.len() as i64);
    assert!(engine.read_asset_bytes("nested/work.BASE").is_err());
    assert!(engine.read_note("nested/.Obsidian/history.md").is_err());
    assert!(engine.reindex_file("nested/work.BASE").is_err());
    assert!(engine.list_notes(None).unwrap().is_empty());
}

#[test]
fn disabled_daily_notes_do_not_create_files() {
    let root = tempfile::tempdir().unwrap();
    let private = tempfile::tempdir().unwrap();
    let mut manifest = KbManifest::default_with_name("本地目录", "");
    manifest.daily_notes.enabled = false;
    let mut engine = KbEngine::init_new(root.path(), private.path(), &manifest).unwrap();
    assert!(engine.open_daily_note(None, None, "user_desktop").is_err());
    assert!(!root.path().join("daily").exists());
}

#[test]
fn edited_yaml_keeps_inline_comments_without_mistaking_quoted_hashes() {
    let raw = "---\nstatus: todo   # 排期\nowner: \"甲 # 乙\" # 备注\ntags: [one, two] # 分类\ncode: \"001\"\n---\n这是正文";
    let (orig, sep, body) = YamlFrontmatter::split_markdown(raw);
    let mut fm = orig.unwrap();
    fm.set("status", json!("done"));
    fm.set("owner", json!("丙 # 丁"));
    fm.set("tags", json!(["one", "three"]));
    let changed = YamlFrontmatter::compose_markdown(Some(&fm), &sep, body);
    assert!(changed.contains("status: done   # 排期"), "{changed}");
    assert!(changed.contains("\"丙 # 丁\" # 备注"), "{changed}");
    assert!(changed.contains("tags: # 分类"), "{changed}");
    let (next, _, new_body) = YamlFrontmatter::split_markdown(&changed);
    let next = next.unwrap();
    assert_eq!(next.get("code"), Some(&json!("001")));
    assert_eq!(next.get("tags"), Some(&json!(["one", "three"])));
    assert_eq!(new_body, body);
}

#[test]
fn isolated_edits_keep_both_hunk_line_numbers_after_insertions_and_deletions() {
    let (patch, added, removed) = pigcode_kb::snapshots::unified_diff(
        "原文",
        "一\n二\n三\n四\n五\n六\n七\n八",
        "改后",
        "一\n甲\n乙\n二\n三\n五\n六\n丁\n八",
        0,
    );
    assert_eq!((added, removed), (3, 2));
    assert_eq!(
        patch
            .lines()
            .filter(|s| s.starts_with("@@"))
            .collect::<Vec<_>>(),
        vec!["@@ -2,0 +2,2 @@", "@@ -4,1 +6,0 @@", "@@ -7,1 +8,1 @@",]
    );
}
