use pigcode_kb::{CreateNoteRequest, EngineError, KbEngine, KbManifest, TaskEdit, TaskQuery};
use std::fs;
use tempfile::TempDir;

fn library() -> (TempDir, TempDir, KbEngine) {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let kb = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("任务", ""),
    )
    .unwrap();
    (root, data, kb)
}
fn write(kb: &mut KbEngine, path: &str, body: &str) {
    kb.create_note(CreateNoteRequest {
        rel_path: path.to_owned(),
        content: body.to_owned(),
        ..Default::default()
    })
    .unwrap();
}
#[test]
fn only_authored_checkboxes_appear_and_toggle_updates_one_byte() {
    let (r, _d, mut kb) = library();
    let raw = "---\r\nowner: 林 # 注释\r\n---\r\n# 复核\r\n\r\n- [ ] 同一段文字 ^item\r\n  * [X] 确认 [[手册|说明]]\r\n- [ ] 同一段文字 ^other\r\n~~~md\r\n- [ ] 代码示例\r\n~~~\r\n";
    write(&mut kb, "资料/核对.md", raw);
    let all = kb.tasks(&TaskQuery::default()).unwrap();
    assert_eq!((all.total, all.remaining, all.items.len()), (3, 2, 3));
    assert_eq!(all.items[0].label, "同一段文字");
    let last = &all.items[2];
    assert_eq!(last.line, 8);
    let saved = kb
        .set_task_checked(TaskEdit::for_item(last, true, "desktop"))
        .unwrap();
    let expected = raw.replace("- [ ] 同一段文字 ^other", "- [x] 同一段文字 ^other");
    assert_eq!(saved.content, expected);
    assert_eq!(
        fs::read(r.path().join("资料/核对.md")).unwrap(),
        expected.as_bytes()
    );
    assert!(!kb.list_history("资料/核对.md", 5).unwrap().is_empty());
    let filtered = kb
        .tasks(&TaskQuery {
            checked: Some(true),
            query: "资料 说明".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(filtered.items.len(), 1);
    assert!(filtered.items[0].checked);
    let after = kb.tasks(&TaskQuery::default()).unwrap();
    assert_eq!(after.remaining, 1);
    kb.set_task_checked(TaskEdit::for_item(&after.items[2], false, "desktop"))
        .unwrap();
    assert_eq!(kb.read_note("资料/核对.md").unwrap().content, raw);
}

#[test]
fn stale_or_invalid_task_selection_cannot_patch_other_content() {
    let (r, _d, mut kb) = library();
    write(&mut kb, "A.md", "- [ ] 原始内容\n\n其他文字");
    let page = kb.tasks(&TaskQuery::default()).unwrap();
    let mut edit = TaskEdit::for_item(&page.items[0], true, "desktop");
    edit.block_index = 2;
    assert!(kb.set_task_checked(edit).is_err());
    let updated = "- [ ] 前面新插入的\n- [ ] 原始内容\n\n其他文字";
    fs::write(r.path().join("A.md"), updated).unwrap();
    assert!(matches!(
        kb.set_task_checked(TaskEdit::for_item(&page.items[0], true, "desktop")),
        Err(EngineError::Conflict(_))
    ));
    assert_eq!(fs::read_to_string(r.path().join("A.md")).unwrap(), updated);
    assert_eq!(kb.tasks(&TaskQuery::default()).unwrap().remaining, 2);
}

#[test]
fn tasks_paginate_and_follow_moves_deletions_and_old_index_upgrades() {
    let (r, d, mut kb) = library();
    let text = (0..126)
        .map(|n| format!("- [ ] 待核对 {n}\n"))
        .collect::<String>();
    write(&mut kb, "旧标题.md", &text);
    let result = kb
        .tasks(&TaskQuery {
            checked: Some(false),
            offset: 120,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(result.items.len(), 6);
    assert_eq!(result.items[0].label, "待核对 120");
    assert_eq!(result.total, 126);
    kb.rename_note("旧标题.md", "目录/新标题.md", Some(true), "desktop")
        .unwrap();
    assert!(
        kb.tasks(&TaskQuery::default())
            .unwrap()
            .items
            .iter()
            .all(|t| t.rel_path == "目录/新标题.md")
    );
    kb.reindex_all(false).unwrap();
    drop(kb);
    let conn = rusqlite::Connection::open(d.path().join("index.sqlite")).unwrap();
    conn.execute_batch("DROP TABLE note_tasks; DROP TABLE projection_versions;")
        .unwrap();
    drop(conn);
    let mut kb = KbEngine::open(r.path(), d.path(), "任务").unwrap();
    kb.reindex_all(false).unwrap();
    assert_eq!(kb.tasks(&TaskQuery::default()).unwrap().total, 126);
    assert_eq!(kb.reindex_all(false).unwrap().indexed_notes, 0);
    let deleted = kb
        .delete_note("目录/新标题.md", None, "desktop", 30)
        .unwrap();
    assert_eq!(kb.tasks(&TaskQuery::default()).unwrap().total, 0);
    kb.restore_trash(&deleted.id, None).unwrap();
    assert_eq!(kb.tasks(&TaskQuery::default()).unwrap().total, 126);
}
