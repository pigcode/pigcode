//! Keep the public starter library usable in a standalone checkout.

use std::{fs, path::Path};

use chrono::NaiveDate;
use pigcode_kb::{
    KbEngine, SearchQuery, TaskEdit, TaskQuery, TemplateVars, ViewLayout, ViewQueryOptions,
};

fn copy_library(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let item = entry.unwrap();
        let target = destination.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_library(&item.path(), &target);
        } else {
            fs::copy(item.path(), target).unwrap();
        }
    }
}

#[test]
fn starter_library_links_search_board_templates_and_daily_note_work_together() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/knowledge-base");
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().join("library");
    copy_library(&source, &root);
    let mut kb = KbEngine::open(&root, profile.path().join("index"), "example").unwrap();
    assert_eq!(kb.manifest().unwrap().name, "小团队发布手册");
    let report = kb.reindex_all(true).unwrap();
    assert_eq!(report.indexed_notes, 6);
    assert_eq!(report.ghost_links, 0);
    let all = kb.tasks(&TaskQuery::default()).unwrap();
    assert_eq!((all.total, all.remaining), (6, 5));
    let target = TaskQuery {
        query: "验收条件".into(),
        ..Default::default()
    };
    let matches = kb.tasks(&target).unwrap();
    assert_eq!(matches.total, 1);
    let item = &matches.items[0];
    let file = root.join(&item.rel_path);
    let before = fs::read(&file).unwrap();
    kb.set_task_checked(TaskEdit::for_item(item, true, "desktop"))
        .unwrap();
    let modified = kb.tasks(&target).unwrap();
    assert_eq!(modified.remaining, 0);
    kb.set_task_checked(TaskEdit::for_item(&modified.items[0], false, "desktop"))
        .unwrap();
    assert_eq!(fs::read(file).unwrap(), before);

    for note in kb.index().list_notes(None).unwrap() {
        let detail = kb.read_note(&note.rel_path).unwrap();
        assert!(
            detail.diagnostics.is_empty(),
            "{}: {:?}",
            note.rel_path,
            detail.diagnostics
        );
        for link in kb.outlinks(&note.rel_path).unwrap() {
            let target = link.target_rel_path.unwrap();
            if let Some(anchor) = link.subpath {
                kb.read_note_section(&target, &anchor).unwrap();
            }
        }
    }
    let hits = kb
        .search(&SearchQuery {
            text: "草稿 #发布".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(hits.iter().any(|h| h.title == "验证离线恢复"));
    assert!(hits.iter().any(|h| h.title == "草稿为什么消失了"));
    let board = kb
        .query_saved_view("release-board", &ViewQueryOptions::default())
        .unwrap();
    assert_eq!(board.layout, ViewLayout::Board);
    assert_eq!(board.total_count, 3);
    assert_eq!(board.groups.len(), 3);
    assert!(board.groups.iter().all(|g| g.items.len() == 1));
    for offset in 0..3 {
        let page = kb
            .query_saved_view(
                "release-board",
                &ViewQueryOptions {
                    offset,
                    limit: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page.total_count, 3);
        assert_eq!(page.groups.iter().map(|g| g.total_count).sum::<usize>(), 3);
        assert_eq!(page.rows.len(), 1);
        assert_eq!(
            page.groups
                .iter()
                .flat_map(|g| g.items.iter())
                .collect::<Vec<_>>(),
            vec![&page.rows[0]]
        );
    }
    let date = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
    let daily = kb
        .open_daily_note(Some(date), None, "user_desktop")
        .unwrap();
    assert!(daily.created);
    assert_eq!(daily.note.rel_path, "日记/2026/2026-12-14.md");
    assert!(daily.note.body.contains("今天是 2026-12-14"));
    assert!(
        !kb.open_daily_note(Some(date), None, "user_mobile")
            .unwrap()
            .created
    );
    let task = kb
        .apply_template(
            "task",
            "任务/验证搜索.md",
            &TemplateVars::default(),
            "user_desktop",
        )
        .unwrap();
    assert_eq!(task.note_type.as_deref(), Some("task"));
    assert!(task.diagnostics.is_empty());
    assert_eq!(
        kb.query_saved_view("release-board", &ViewQueryOptions::default())
            .unwrap()
            .total_count,
        4
    );
}
