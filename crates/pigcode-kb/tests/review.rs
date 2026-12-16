//! The private review index must not touch a user's Markdown or snapshots.
use pigcode_kb::{KbEngine, review::Verification};
use std::fs;

const NOTE: &str = "手册.md";
const ORIGINAL: &str =
    "---\r\n# 保留注释\r\nversion: v1\r\n---\r\n## 重连\r\n\r\n两个版本都能找回。";

fn setup() -> (tempfile::TempDir, KbEngine) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("book");
    fs::create_dir(&root).unwrap();
    fs::write(root.join(NOTE), ORIGINAL).unwrap();
    let mut kb = KbEngine::open(&root, dir.path().join("private"), "手册").unwrap();
    kb.reindex_all(true).unwrap();
    (dir, kb)
}
fn link() -> Verification {
    Verification {
        version: "v2.4".into(),
        evidence: "复测记录 27".into(),
        paths: vec![
            "src/sync.rs".into(),
            "src/同步 文件.rs".into(),
            "src/sync.rs".into(),
        ],
    }
}

#[test]
fn verification_belongs_to_an_explicit_project_and_file_and_survives_reopen() {
    let (dir, mut kb) = setup();
    let note = kb.read_note(NOTE).unwrap();
    let r = kb.verify_note("project-a", &note, None, link()).unwrap();
    assert_eq!(r.verification.paths, ["src/sync.rs", "src/同步 文件.rs"]);
    assert_eq!(r.verification.version, "v2.4");
    assert_eq!(r.verified_sha256, note.content_sha256);
    assert!(!r.verified_at.is_empty() && !r.token.is_empty());
    assert!(r.changed_paths.is_empty());
    assert!(kb.review_links("project-b").unwrap().is_empty());
    assert!(kb.verify_note("project-a", &note, None, link()).is_err());
    drop(kb);
    let mut kb =
        KbEngine::open(dir.path().join("book"), dir.path().join("private"), "手册").unwrap();
    kb.reindex_all(true).unwrap();
    assert_eq!(kb.review_links("project-a").unwrap(), [r]);
    assert!(kb.list_history(NOTE, 5).unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(kb.kb_root().join(NOTE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(fs::read_dir(kb.kb_root()).unwrap().count(), 1);
}

#[test]
fn one_reminder_per_note_merges_changes_but_never_accepts_a_stale_check() {
    let (dir, mut kb) = setup();
    let note = kb.read_note(NOTE).unwrap();
    let a = kb.verify_note("p", &note, None, link()).unwrap();
    let b = kb.verify_note("other", &note, None, link()).unwrap();
    for similar in [
        "src/Sync.rs",
        "other/sync.rs",
        "src/sync.rs.bak",
        "sync.rs",
        "src/sync.rs/child",
    ] {
        assert_eq!(
            kb.record_run_changes("p", similar, &[similar.into()])
                .unwrap(),
            0
        );
    }
    assert_eq!(kb.review_link("p", &note.note_key).unwrap().unwrap(), a);
    let edits = [
        "src/sync.rs".to_owned(),
        "unrelated.rs".into(),
        "src/sync.rs".into(),
    ];
    assert_eq!(kb.record_run_changes("p", "run1", &edits).unwrap(), 1);
    let once = kb.review_links("p").unwrap().remove(0);
    assert_eq!(once.changed_paths, ["src/sync.rs"]);
    assert_eq!(once.change_count, 1);
    assert_ne!(once.token, a.token);
    assert_eq!(kb.record_run_changes("p", "run1", &edits).unwrap(), 0);
    assert_eq!(
        kb.review_links("p").unwrap().as_slice(),
        std::slice::from_ref(&once)
    );
    let second = ["src/同步 文件.rs".into(), "src/sync.rs".into()];
    assert_eq!(kb.record_run_changes("p", "run2", &second).unwrap(), 1);
    let both = kb.review_links("p").unwrap().remove(0);
    assert_eq!(both.changed_paths, ["src/sync.rs", "src/同步 文件.rs"]);
    assert_eq!(both.change_count, 2);
    assert_eq!(kb.pending_reviews("p").unwrap(), 1);
    assert_eq!(kb.review_links("other").unwrap(), [b]);
    assert!(
        kb.verify_note("p", &note, Some(&once.token), link())
            .is_err()
    );
    assert!(kb.remove_review("p", &a.note_key, &once.token).is_err());
    let ok = kb
        .verify_note("p", &note, Some(&both.token), link())
        .unwrap();
    assert!(ok.changed_paths.is_empty());
    drop(kb);
    let mut kb =
        KbEngine::open(dir.path().join("book"), dir.path().join("private"), "手册").unwrap();
    kb.reindex_all(true).unwrap();
    assert_eq!(kb.record_run_changes("p", "run2", &second).unwrap(), 0);
    assert_eq!(kb.record_run_changes("p", "run1", &edits).unwrap(), 0);
    assert_eq!(kb.pending_reviews("p").unwrap(), 0);
    assert_eq!(kb.record_run_changes("p", "new-run", &edits).unwrap(), 1);
    let r = kb.review_links("p").unwrap().remove(0);
    kb.remove_review("p", &note.note_key, &r.token).unwrap();
    assert_eq!(kb.record_run_changes("p", "unbound", &edits).unwrap(), 0);
    assert!(kb.review_links("p").unwrap().is_empty());
    assert!(kb.list_history(NOTE, 5).unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(kb.kb_root().join(NOTE)).unwrap(),
        ORIGINAL
    );
}

#[test]
fn only_explicit_feedback_is_stored_and_clear_is_scoped_to_seen_cases() {
    use pigcode_kb::review::{CaseInput, CaseKind};
    let (dir, mut kb) = setup();
    let empty = kb.review_cases("p").unwrap();
    assert!(empty.items.is_empty());
    let new = |id: &str| CaseInput {
        id: id.into(),
        kind: CaseKind::NoResult,
        label: "".into(),
        note: None,
    };
    let a = kb.add_review_case("p", new("one")).unwrap();
    assert_eq!(kb.add_review_case("p", new("one")).unwrap(), a);
    let mut bad = new("one");
    bad.kind = CaseKind::WrongCitation;
    assert!(kb.add_review_case("p", bad).is_err());
    let before = kb.review_cases("p").unwrap();
    assert_eq!(before.items.len(), 1);
    assert!(
        !serde_json::to_string(&before.items)
            .unwrap()
            .contains("重连")
    );
    let b = kb
        .add_review_case(
            "p",
            CaseInput {
                kind: CaseKind::Outdated,
                label: "核对离线窗口".into(),
                ..new("two")
            },
        )
        .unwrap();
    kb.add_review_case("", new("one")).unwrap();
    assert!(kb.clear_review_cases("p", &before.token).is_err());
    kb.set_case_resolved("p", "one", &a.token, true).unwrap();
    assert!(kb.set_case_resolved("p", "one", &a.token, false).is_err());
    drop(kb);
    let mut kb =
        KbEngine::open(dir.path().join("book"), dir.path().join("private"), "手册").unwrap();
    let list = kb.review_cases("p").unwrap();
    assert_eq!(list.items[0], b);
    assert!(list.items[1].resolved_at.is_some());
    kb.set_case_resolved("p", "one", &list.items[1].token, false)
        .unwrap();
    kb.delete_review_case("p", "two", &b.token).unwrap();
    let list = kb.review_cases("p").unwrap();
    assert!(list.items[0].resolved_at.is_none());
    kb.clear_review_cases("p", &list.token).unwrap();
    assert_eq!(kb.review_cases("p").unwrap().items, vec![]);
    assert_eq!(kb.review_cases("").unwrap().items.len(), 1);
    assert_eq!(
        fs::read_to_string(kb.kb_root().join(NOTE)).unwrap(),
        ORIGINAL
    );
}

#[test]
fn reassigning_the_file_retires_the_previous_path_and_preserves_other_notes() {
    let (_dir, mut kb) = setup();
    fs::write(kb.kb_root().join("另一篇.md"), "独立记录").unwrap();
    kb.reindex_all(false).unwrap();
    let a = kb.read_note(NOTE).unwrap();
    let b = kb.read_note("另一篇.md").unwrap();
    for note in [&a, &b] {
        kb.verify_note("p", note, None, link()).unwrap();
    }
    assert_eq!(
        kb.record_run_changes(
            "p",
            "both",
            &["src/sync.rs".into(), "src/同步 文件.rs".into()]
        )
        .unwrap(),
        2
    );
    let previous = kb.review_link("p", &a.note_key).unwrap().unwrap();
    let next = Verification {
        paths: vec!["src/next.rs".into()],
        ..link()
    };
    kb.verify_note("p", &a, Some(&previous.token), next.clone())
        .unwrap();
    assert!(
        kb.verify_note("p", &a, Some(&previous.token), link())
            .is_err()
    );
    assert_eq!(
        kb.record_run_changes("p", "old", &["src/sync.rs".into()])
            .unwrap(),
        1
    );
    assert_eq!(kb.pending_reviews("p").unwrap(), 1);
    assert_eq!(
        kb.record_run_changes("p", "new", &["src/next.rs".into()])
            .unwrap(),
        1
    );
    let after = kb.review_link("p", &a.note_key).unwrap().unwrap();
    assert_eq!(after.verification, next);
    assert_eq!(after.change_count, 1);
    assert_eq!(
        kb.review_link("p", &b.note_key)
            .unwrap()
            .unwrap()
            .change_count,
        2
    );
    assert_eq!(kb.pending_reviews("p").unwrap(), 2);
}

#[test]
#[ignore = "creates 5000 linked notes to measure end-of-run matching in a release build"]
fn cost_of_matching_one_file_among_five_thousand_notes() {
    let (_dir, mut kb) = setup();
    for i in 0..5000 {
        fs::write(
            kb.kb_root().join(format!("item-{i}.md")),
            format!("手册 {i}"),
        )
        .unwrap();
    }
    kb.reindex_all(false).unwrap();
    for i in 0..5000 {
        let n = kb.read_note(&format!("item-{i}.md")).unwrap();
        kb.verify_note(
            "p",
            &n,
            None,
            Verification {
                paths: vec![format!("src/queue-{i}.rs"), format!("src/test-{i}.rs")],
                ..link()
            },
        )
        .unwrap();
    }
    let mut micros = Vec::new();
    for i in 0..100 {
        let names = vec![format!("src/queue-{i}.rs"), format!("other/test-{i}.rs")];
        let run = format!("r{i}");
        let start = std::time::Instant::now();
        let matched = kb.record_run_changes("p", &run, &names).unwrap();
        micros.push(start.elapsed().as_micros());
        assert_eq!(matched, 1);
    }
    micros.sort_unstable();
    assert_eq!(kb.pending_reviews("p").unwrap(), 100);
    eprintln!(
        "REVIEW_MATCH links=5000 runs=100 p50={}us p95={}us",
        micros[49], micros[94]
    );
}
