use pigcode_kb::{CreateNoteRequest, KbEngine, KbManifest};
use std::fs;
use tempfile::TempDir;

fn library() -> (TempDir, TempDir, KbEngine) {
    let root = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let kb = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("写作", ""),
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
fn renaming_preserves_the_original_markdown_title_fragment_and_link_style() {
    let (_r, _d, mut kb) = library();
    write(&mut kb, "归档.md", "## 标 题");
    write(
        &mut kb,
        "随笔/入口.md",
        r#"[资料](../归档.md#标%20题 "显示说明")，另见 [另一份](<../归档.md> '标题')。"#,
    );
    kb.rename_note("归档.md", "发布 计划.md", Some(true), "desktop")
        .unwrap();
    let content = kb.read_note("随笔/入口.md").unwrap().content;
    assert_eq!(
        content,
        r#"[资料](../发布%20计划.md#标%20题 "显示说明")，另见 [另一份](<../发布 计划.md> '标题')。"#
    );
    assert_eq!(
        kb.outlinks("随笔/入口.md")
            .unwrap()
            .iter()
            .filter(|l| !l.is_ghost)
            .count(),
        2
    );
    kb.rename_note("随笔/入口.md", "新入口.md", Some(true), "desktop")
        .unwrap();
    assert_eq!(
        kb.read_note("新入口.md").unwrap().content,
        r#"[资料](发布%20计划.md#标%20题 "显示说明")，另见 [另一份](<发布 计划.md> '标题')。"#
    );
}
#[test]
fn markdown_paths_distinguish_relative_root_and_percent_escaped_names() {
    let (_r, _d, mut kb) = library();
    for path in ["资料.md", "文档/资料.md", "文档/含 空格.md", "旧档/备忘.md"] {
        write(&mut kb, path, "正文");
    }
    write(
        &mut kb,
        "文档/入口.md",
        "[本地](资料.md) [根](/资料.md) [编码](含%20空格.md) [限定](<含 空格.md>) [未创建](备忘.md) [不越界](../../资料.md)",
    );
    let links = kb.outlinks("文档/入口.md").unwrap();
    let paths: Vec<_> = links.iter().map(|l| l.target_rel_path.as_deref()).collect();
    assert_eq!(
        paths,
        [
            Some("文档/资料.md"),
            Some("资料.md"),
            Some("文档/含 空格.md"),
            Some("文档/含 空格.md"),
            None,
            None
        ]
    );
    kb.rename_note("资料.md", "产品 说明.md", Some(true), "desktop")
        .unwrap();
    assert!(
        kb.read_note("文档/入口.md")
            .unwrap()
            .content
            .contains("[根](/产品%20说明.md)")
    );
}

#[test]
fn local_assets_are_not_ghost_notes_but_missing_resources_still_surface() {
    let (r, _d, mut kb) = library();
    fs::create_dir(r.path().join("assets")).unwrap();
    fs::write(r.path().join("assets/图.png"), b"small image").unwrap();
    fs::write(r.path().join("assets/a b.pdf"), b"file").unwrap();
    write(
        &mut kb,
        "目录/清单.md",
        "![[assets/图.png]]\n\n[说明](../assets/a%20b.pdf) [[待整理]]",
    );
    kb.reindex_all(true).unwrap();
    let count = |kb: &KbEngine| {
        let global = kb
            .global_graph(true, None, None)
            .unwrap()
            .nodes
            .into_iter()
            .filter(|n| n.is_ghost)
            .count();
        let local = kb
            .local_graph("目录/清单.md", 1, true)
            .unwrap()
            .nodes
            .into_iter()
            .filter(|n| n.is_ghost)
            .count();
        let outgoing = kb
            .outlinks("目录/清单.md")
            .unwrap()
            .iter()
            .filter(|n| n.is_ghost)
            .count();
        (global, local, outgoing)
    };
    assert_eq!(count(&kb), (1, 1, 1));
    fs::remove_file(r.path().join("assets/图.png")).unwrap();
    kb.reindex_all(false).unwrap();
    assert_eq!(count(&kb), (2, 2, 2));
}

#[test]
fn note_create_and_trash_restore_only_use_markdown_targets() {
    let (r, _d, mut kb) = library();
    write(&mut kb, "清单.md", "不丢失");
    let item = kb.delete_note("清单.md", None, "desktop", 30).unwrap();
    assert!(kb.restore_trash(&item.id, Some("文件.txt")).is_err());
    assert!(!r.path().join("文件.txt").exists());
    assert_eq!(kb.list_trash().unwrap().len(), 1);
    assert_eq!(kb.restore_trash(&item.id, None).unwrap().content, "不丢失");
    assert!(
        kb.create_note(CreateNoteRequest {
            rel_path: "文档.pdf".into(),
            ..Default::default()
        })
        .is_err()
    );
    assert!(!r.path().join("文档.pdf").exists());
}

#[test]
fn the_note_editor_cannot_import_or_edit_an_attachment_by_mistake() {
    use pigcode_kb::{MetaStore, UpdateNoteRequest};
    let (r, _d, mut kb) = library();
    let path = r.path().join("报价.csv");
    let content = "项目,预算\n书籍,100\n";
    fs::write(&path, content).unwrap();
    assert!(kb.read_note("报价.csv").is_err());
    assert!(
        kb.update_note(UpdateNoteRequest {
            rel_path: "报价.csv".into(),
            content: Some("不应写入".into()),
            ..Default::default()
        })
        .is_err()
    );
    assert!(kb.delete_note("报价.csv", None, "desktop", 30).is_err());
    assert!(
        kb.rename_note("报价.csv", "笔记.md", None, "desktop")
            .is_err()
    );
    write(&mut kb, "草稿.md", "原稿");
    assert!(
        kb.rename_note("草稿.md", "正文.txt", None, "desktop")
            .is_err()
    );
    assert!(kb.write_asset_bytes("草稿.md", b"asset").is_err());
    let mut m = kb.manifest().unwrap();
    m.daily_notes.dir = String::new();
    m.daily_notes.filename_pattern = "报价.csv".into();
    MetaStore::write_manifest(r.path(), &m).unwrap();
    assert!(kb.open_daily_note(None, None, "desktop").is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), content);
    assert_eq!(kb.read_note("草稿.md").unwrap().content, "原稿");
    assert_eq!(kb.index().note_count().unwrap(), 1);
}
