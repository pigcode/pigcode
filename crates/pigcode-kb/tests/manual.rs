//! Public behavior of the guarded manual editor on ordinary Markdown.
use pigcode_kb::KbEngine;
use std::fs;

const PATH: &str = "手册.md";
const GUIDE: &str = "---\r\n# 注释保留\r\nversion: v2\r\n---\r\n# 手册\r\n## 手机\r\n### 验收\r\n安卓保持原样。\r\n## 桌面\r\n~~~md\r\n### 验收\r\n~~~\r\n### 验收 ^steps\r\n\r\n离线重连。\r\n\r\n#### 例外\r\n保留自定义说明。\r\n### 验收\r\n末段不能改。";

fn open() -> (tempfile::TempDir, KbEngine) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("manual");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(PATH), GUIDE).unwrap();
    let mut kb = KbEngine::open(&root, dir.path().join("private"), "测试").unwrap();
    kb.reindex_all(true).unwrap();
    (dir, kb)
}

#[test]
fn identical_headings_have_distinct_positions_and_context_without_changing_the_file() {
    let (_dir, mut kb) = open();
    let original = kb.read_note(PATH).unwrap();
    let sections = original.manual_sections();
    let matching: Vec<_> = sections
        .iter()
        .filter(|s| s.headings.last().unwrap() == "验收")
        .collect();
    assert_eq!(matching.len(), 3);
    assert_eq!(matching[0].headings, ["手册", "手机", "验收"]);
    assert_eq!(matching[1].headings, ["手册", "桌面", "验收"]);
    assert_eq!(matching[1].headings, matching[2].headings);
    assert_eq!(matching[1].line, 13);
    assert_eq!(matching[1].context, "离线重连。");
    assert_eq!(matching[2].context, "末段不能改。");
    assert_ne!(matching[1].id, matching[2].id);
    assert_eq!(fs::read_to_string(kb.kb_root().join(PATH)).unwrap(), GUIDE);
    assert!(kb.list_history(PATH, 10).unwrap().is_empty());
}

#[test]
fn preview_only_changes_selected_direct_prose_preserving_bytes_and_descendants() {
    use pigcode_kb::manual::ManualEdit;
    let (_dir, mut kb) = open();
    let note = kb.read_note(PATH).unwrap();
    let id = note
        .manual_sections()
        .into_iter()
        .find(|s| s.line == 13)
        .unwrap()
        .id;
    let patch = note
        .review_section(ManualEdit::Replace(&id), "修正。\n再次验证。")
        .unwrap();
    assert_eq!(
        patch.content(),
        GUIDE.replace("离线重连。", "修正。\r\n再次验证。")
    );
    let (diff, added, removed) = patch.diff(&note).unwrap();
    assert!(
        diff.contains("-离线重连。") && diff.contains("+修正。") && diff.contains("+再次验证。")
    );
    assert_eq!((added, removed), (2, 1));
    let append = note
        .review_section(ManualEdit::Append(&id), "适用版本 v3")
        .unwrap();
    assert_eq!(
        append.content(),
        GUIDE.replace("离线重连。", "离线重连。\r\n\r\n适用版本 v3")
    );
    for input in [
        "",
        " \n",
        "## 意外新章节",
        "~~~rust\n吞没后文",
        "$$\nx + 1",
        "离线重连。",
    ] {
        assert!(
            note.review_section(ManualEdit::Replace(&id), input)
                .is_err(),
            "{input}"
        );
    }
    for fake in ["", "验收", "missing"] {
        assert!(
            note.review_section(ManualEdit::Append(fake), "不能落盘")
                .is_err()
        );
    }
    assert!(
        note.review_section(ManualEdit::Append(&id), "~~~\n## 代码\n~~~")
            .is_ok()
    );
    let end = note.review_section(ManualEdit::End, "补充").unwrap();
    assert_eq!(end.content(), format!("{GUIDE}\r\n\r\n补充"));
    assert_eq!(kb.read_note(PATH).unwrap().content, GUIDE);
    assert!(kb.list_history(PATH, 10).unwrap().is_empty());
}

#[test]
fn lost_ack_reopens_exactly_once_across_restart_and_reindex() {
    use pigcode_kb::manual::{ManualEdit, ManualWrite};
    let (dir, mut kb) = open();
    let base = kb.read_note(PATH).unwrap();
    let section = &base.manual_sections()[4];
    let edit = base
        .review_section(ManualEdit::Append(&section.id), "复测两次。")
        .unwrap();
    let req = ManualWrite {
        id: "request-1",
        owner: "desktop",
        project: "project",
        metadata: "private-thread-id",
        actor: "user_desktop",
    };
    let first = kb.apply_manual(&edit, req).unwrap();
    assert!(!first.replayed && first.current);
    assert_eq!(first.receipt.revision, base.revision + 1);
    drop(kb);
    let mut kb = KbEngine::open(
        dir.path().join("manual"),
        dir.path().join("private"),
        "测试",
    )
    .unwrap();
    kb.reindex_all(true).unwrap();
    let replay = kb.apply_manual(&edit, req).unwrap();
    assert!(replay.replayed && replay.current);
    assert_eq!(replay.receipt, first.receipt);
    assert_eq!(
        kb.manual_receipt(req.id, req.owner, req.project)
            .unwrap()
            .unwrap()
            .receipt,
        first.receipt
    );
    assert!(kb.manual_receipt(req.id, "another", req.project).is_err());
    assert!(kb.manual_receipt(req.id, req.owner, "elsewhere").is_err());
    let different = base
        .review_section(ManualEdit::Append(&section.id), "别的内容")
        .unwrap();
    assert!(kb.apply_manual(&different, req).is_err());
    let file = fs::read_to_string(kb.kb_root().join(PATH)).unwrap();
    assert_eq!(file, edit.content());
    assert!(!file.contains("private-thread-id"));
    assert_eq!(file.matches("复测两次。").count(), 1);
    let history = kb.list_history(PATH, 10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(first.receipt.snapshot_id, history[0].id);
    assert_eq!(history[0].actor, "user_desktop");
}

#[test]
fn undo_has_a_separate_preview_and_receipt_and_never_overwrites_a_later_edit() {
    use pigcode_kb::manual::{ManualEdit, ManualWrite};
    let (_d, mut kb) = open();
    let first = kb.read_note(PATH).unwrap();
    let insert = first.review_section(ManualEdit::End, "复测结论").unwrap();
    let req = ManualWrite {
        id: "change",
        owner: "desktop",
        project: "p1",
        metadata: "run",
        actor: "user_desktop",
    };
    let saved = kb.apply_manual(&insert, req).unwrap();
    let (undo, record) = kb.review_manual_undo("change", "desktop", "p1").unwrap();
    assert_eq!(record, saved.receipt);
    assert_eq!(undo.content(), GUIDE);
    assert!(
        kb.manual_recent("desktop", "unrelated", 6)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        kb.manual_recent("desktop", "p1", 6).unwrap()[0].receipt,
        record
    );
    assert_eq!(kb.read_note(PATH).unwrap().content, insert.content());
    let undo_request = ManualWrite { id: "undo", ..req };
    kb.apply_manual(&undo, undo_request).unwrap();
    assert!(kb.apply_manual(&undo, undo_request).unwrap().replayed);
    assert_eq!(kb.read_note(PATH).unwrap().content, GUIDE);
    assert!(!kb.apply_manual(&insert, req).unwrap().current);
    assert_eq!(kb.list_history(PATH, 10).unwrap().len(), 2);
    assert!(kb.review_manual_undo("change", "desktop", "p1").is_err());
    let (redo, _) = kb.review_manual_undo("undo", "desktop", "p1").unwrap();
    let file = kb.kb_root().join(PATH);
    fs::write(&file, "外部编辑").unwrap();
    assert!(
        kb.apply_manual(&redo, ManualWrite { id: "third", ..req })
            .is_err()
    );
    assert!(kb.review_manual_undo("undo", "desktop", "p1").is_err());
    assert_eq!(fs::read_to_string(file).unwrap(), "外部编辑");
    assert_eq!(kb.list_history(PATH, 10).unwrap().len(), 2);
}

#[test]
fn explicit_end_append_handles_a_header_only_file_without_rewriting_its_yaml() {
    use pigcode_kb::manual::ManualEdit;
    let (_dir, mut kb) = open();
    let file = kb.kb_root().join(PATH);
    for source in [
        "---\n# local\ntitle: A\n---",
        "---\r\n# local\r\ntitle: A\r\n---",
        "",
    ] {
        fs::write(&file, source).unwrap();
        let note = kb.read_note(PATH).unwrap();
        assert!(note.manual_sections().is_empty());
        let update = note.review_section(ManualEdit::End, "首次记录").unwrap();
        let separator = if source.is_empty() {
            ""
        } else if source.contains('\r') {
            "\r\n\r\n"
        } else {
            "\n\n"
        };
        assert_eq!(update.content(), format!("{source}{separator}首次记录"));
        assert_eq!(fs::read_to_string(&file).unwrap(), source);
    }
}
