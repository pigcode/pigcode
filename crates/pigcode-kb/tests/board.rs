//! The screen reads a bounded window, but filtering, sorting and counts apply
//! to the complete view. Each column advances independently.
use pigcode_kb::{DataViewDef, KbEngine, NoteTypeSchema};
use std::fs;
const VIEW: &str =
    include_str!("../../../examples/knowledge-base/.pigcode-kb/views/release-board.json");
const TYPE: &str = include_str!("../../../examples/knowledge-base/.pigcode-kb/types/task.json");

fn library(count: usize) -> (tempfile::TempDir, KbEngine, DataViewDef) {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("书");
    fs::create_dir_all(dir.join("任务")).unwrap();
    fs::create_dir_all(dir.join(".pigcode-kb/types")).unwrap();
    let task: NoteTypeSchema = serde_json::from_str(TYPE).unwrap();
    fs::write(
        dir.join(".pigcode-kb/types/task.json"),
        serde_json::to_vec(&task).unwrap(),
    )
    .unwrap();
    for n in 0..count {
        let status = if n + 2 >= count { "done" } else { "todo" };
        let owner = if n + 3 == count {
            "最后一页-Alpha"
        } else {
            "同事"
        };
        fs::write(dir.join(format!("任务/{n:05}.md")),format!("---\ntype: task\nstatus: {status}\npriority: {n}\nowner: {owner}\ntags: [迭代/{n}]\n---\n正文不参与临时筛选。")).unwrap();
    }
    let mut kb = KbEngine::open(&dir, d.path().join("index"), "发布").unwrap();
    kb.reindex_all(true).unwrap();
    (d, kb, serde_json::from_str(VIEW).unwrap())
}

#[test]
fn independent_columns_global_counts_and_last_page_filter_survive_interleaving() {
    let (_dir, mut kb, mut view) = library(63);
    let first = kb.board_page(&view, "", 8, None).unwrap();
    assert_eq!(first.source_count, 63);
    assert_eq!(first.result.total_count, 63);
    let groups = &first.result.groups;
    assert_eq!(
        groups
            .iter()
            .map(|g| (g.key.as_str(), g.total_count, g.items.len()))
            .collect::<Vec<_>>(),
        [("todo", 61, 6), ("doing", 0, 0), ("done", 2, 2)]
    );
    assert_eq!(groups[0].items[0].rel_path, "任务/00000.md");
    let cursor = first.cursors[0].as_deref().unwrap();
    assert!(first.cursors[2].is_none());
    let found = kb.board_page(&view, " ALPHA ", 8, None).unwrap();
    assert_eq!(found.source_count, 63);
    assert_eq!(found.result.total_count, 1);
    assert_eq!(found.result.groups[0].items[0].rel_path, "任务/00060.md");
    assert_eq!(found.result.groups[2].total_count, 0);
    assert!(kb.board_page(&view, "Alpha", 8, Some(cursor)).is_err());
    let next = kb.board_page(&view, "", 8, Some(cursor)).unwrap();
    assert_eq!(next.result.groups.len(), 1);
    assert_eq!(next.result.groups[0].items[0].rel_path, "任务/00006.md");
    assert_eq!(next.result.rows.len(), 8);
    assert_eq!(
        kb.board_page(&view, "迭代/60", 8, None)
            .unwrap()
            .result
            .total_count,
        1
    );
    assert_eq!(
        kb.board_page(&view, "正文不参与", 8, None)
            .unwrap()
            .result
            .total_count,
        0
    );
    view.sort[0].dir = pigcode_kb::SortDir::Desc;
    assert!(kb.board_page(&view, "", 8, Some(cursor)).is_err());
    let desc = kb.board_page(&view, "", 8, None).unwrap();
    assert_eq!(desc.result.groups[0].items[0].rel_path, "任务/00060.md");
    fs::remove_file(kb.kb_root().join("任务/00001.md")).unwrap();
    kb.reindex_all(false).unwrap();
    assert!(
        kb.board_page(&view, "", 8, desc.cursors[0].as_deref())
            .is_err()
    );
    assert_eq!(
        kb.board_page(&view, "", 8, None)
            .unwrap()
            .result
            .total_count,
        62
    );
}

#[test]
#[ignore = "Release benchmark. Real files, one highly skewed board and a last-page keyword."]
fn first_window_and_complete_ten_thousand_card_board() {
    let (_dir, mut kb, view) = library(10_000);
    let mut times = Vec::new();
    for i in 0..5 {
        let start = std::time::Instant::now();
        let first = kb.board_page(&view, "", 36, None).unwrap();
        let initial = start.elapsed();
        assert_eq!(first.result.rows.len(), 36);
        assert_eq!(first.result.groups[0].total_count, 9998);
        assert_eq!(first.result.groups[2].items.len(), 2);
        let mut seen = std::collections::BTreeSet::new();
        let mut pages = 1;
        for row in first.result.rows {
            assert!(seen.insert(row.note_key));
        }
        for mut next in first.cursors.into_iter().flatten() {
            loop {
                let cursor = next;
                let page = kb.board_page(&view, "", 200, Some(&cursor)).unwrap();
                pages += 1;
                for row in page.result.rows {
                    assert!(seen.insert(row.note_key));
                }
                if let Some(more) = page.cursors.into_iter().next().flatten() {
                    next = more
                } else {
                    break;
                }
            }
        }
        let all = start.elapsed();
        assert_eq!(seen.len(), 10_000);
        let search = std::time::Instant::now();
        let result = kb.board_page(&view, "alpha", 36, None).unwrap();
        let keyword = search.elapsed();
        assert_eq!(result.result.rows[0].rel_path, "任务/09997.md");
        println!(
            "BOARD_SAMPLE trial={i} initial={}us complete={}us last={}us pages={pages}",
            initial.as_micros(),
            all.as_micros(),
            keyword.as_micros()
        );
        times.push((initial, all, keyword));
    }
    let mut medians = [0; 3];
    for i in 0..3 {
        let mut values = times
            .iter()
            .map(|&(a, b, c)| [a, b, c][i].as_micros())
            .collect::<Vec<_>>();
        values.sort_unstable();
        medians[i] = values[2];
    }
    println!(
        "BOARD_MEDIAN notes=10000 first={}us complete={}us last={}us",
        medians[0], medians[1], medians[2]
    );
}
