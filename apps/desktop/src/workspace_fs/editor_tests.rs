use super::*;

fn draft() -> (tempfile::TempDir, WorkspaceFilesState) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("a.txt"), "original\r\n").unwrap();
    let mut files = WorkspaceFilesState::from_root(root.path().to_owned());
    assert!(files.start_editing("a.txt"));
    files
        .drafts
        .get_mut("a.txt")
        .unwrap()
        .edit
        .replace_text("draft\r\n");
    files.sync_draft_dirty("a.txt");
    (root, files)
}

#[test]
fn simultaneous_agent_edit_is_not_overwritten_and_the_unsaved_text_can_be_copied() {
    let (root, mut files) = draft();
    let file = root.path().join("a.txt");
    fs::write(&file, "external\r\n").unwrap();
    files.refresh();
    files.pending_close_dirty_tab = Some("tab:file:a.txt".into());
    assert!(files.save_draft("a.txt").is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "external\r\n");
    assert!(files.is_dirty("a.txt"));
    assert!(files.pending_close_dirty_tab.is_some());
    assert_eq!(files.copy_text_for_file("a.txt").unwrap(), "draft\r\n");
    files.discard_draft("a.txt");
    assert_eq!(files.loaded_file("a.txt").unwrap().content, "external\r\n");
}

#[test]
fn a_deleted_or_replaced_target_does_not_silently_reappear() {
    let (root, mut files) = draft();
    let path = root.path().join("a.txt");
    fs::remove_file(&path).unwrap();
    assert!(files.save_draft("a.txt").is_err());
    assert!(!path.exists());
    fs::create_dir(&path).unwrap();
    assert!(files.save_draft("a.txt").is_err());
    assert!(files.is_dirty("a.txt"));
}

#[test]
fn invalid_or_partial_utf8_and_late_nul_bytes_never_become_editable() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("invalid.txt"), b"one\xfftwo").unwrap();
    fs::write(root.path().join("valid.txt"), "one\u{fffd}two").unwrap();
    let mut late_nul = vec![b'a'; 8192];
    late_nul.push(0);
    fs::write(root.path().join("binary.txt"), late_nul).unwrap();
    let prefix = "a".repeat(MAX_FILE_BYTES as usize - 1);
    fs::write(root.path().join("large.txt"), format!("{prefix}中")).unwrap();
    let mut files = WorkspaceFilesState::from_root(root.path().to_owned());
    assert!(!files.start_editing("invalid.txt"));
    assert!(files.start_editing("valid.txt"));
    assert!(!files.start_editing("binary.txt"));
    assert!(!files.start_editing("large.txt"));
    let preview = files.loaded_file("large.txt").unwrap();
    assert_eq!(preview.content.len(), prefix.len());
    assert!(!preview.content.ends_with('\u{fffd}'));
}

#[test]
fn ragged_csv_never_multiplies_a_wide_row_by_the_height_of_the_table() {
    let csv = format!("{}x\n{}", ",".repeat(4096), "one\n".repeat(499));
    let (rows, total) = parse_delimited_table(&csv, ',', MAX_CSV_ROWS);
    assert_eq!(total, 500);
    assert!(rows.iter().map(Vec::len).sum::<usize>() < 5_000);
    assert_eq!(rows[1][0], "one");
}

#[cfg(unix)]
#[test]
fn saving_a_hard_link_needs_a_decision_before_detaching_from_its_sibling() {
    use std::os::unix::fs::MetadataExt;
    let (root, mut files) = draft();
    let source = root.path().join("a.txt");
    let sibling = root.path().join("b.txt");
    fs::hard_link(&source, &sibling).unwrap();
    assert!(files.save_draft("a.txt").is_err());
    assert_eq!(fs::metadata(&source).unwrap().nlink(), 2);
    assert_eq!(fs::read_to_string(&source).unwrap(), "original\r\n");
    assert!(files.is_dirty("a.txt"));
    assert_eq!(files.copy_text_for_file("a.txt").unwrap(), "draft\r\n");
    let mut state = crate::state::DesktopState::default();
    state.workbench.files = files;
    state.workbench.open_file_preview("a.txt", true);
    let mut rt = rune::Runtime::new(state, crate::view, (960., 620.), rune::Env::default());
    rt.frame(0.);
    rt.settle_all();
    assert!(rt.find("wb-file-save-independent").is_some());
    rt.click("wb-file-save-independent");
    rt.settle_all();
    assert!(rt.find("wb-file-save-error").is_none());
    assert!(!rt.state.workbench.files.is_dirty("a.txt"));
    assert_eq!(fs::read_to_string(&source).unwrap(), "draft\r\n");
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "original\r\n");
    assert_eq!(fs::metadata(&source).unwrap().nlink(), 1);
}

#[cfg(unix)]
#[test]
fn confirming_a_hard_link_does_not_replace_a_different_inode_or_a_later_edit() {
    let (root, mut files) = draft();
    let source = root.path().join("a.txt");
    let old = root.path().join("old.txt");
    let new = root.path().join("new.txt");
    fs::hard_link(&source, &old).unwrap();
    assert!(files.save_draft("a.txt").is_err());
    let confirmation = |files: &WorkspaceFilesState| {
        files.drafts["a.txt"]
            .save_error
            .as_ref()
            .unwrap()
            .linked_file
            .unwrap()
    };
    let first = confirmation(&files);
    fs::remove_file(&source).unwrap();
    fs::write(&new, "original\r\n").unwrap();
    fs::hard_link(&new, &source).unwrap();
    assert!(files.write_draft("a.txt", Some(first)).is_err());
    let second = confirmation(&files);
    assert_ne!(first, second);
    fs::write(&new, "external\r\n").unwrap();
    assert!(files.write_draft("a.txt", Some(second)).is_err());
    assert_eq!(fs::read_to_string(&source).unwrap(), "external\r\n");
    assert_eq!(fs::read_to_string(&old).unwrap(), "original\r\n");
    assert!(files.is_dirty("a.txt"));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn atomic_save_keeps_user_metadata_on_the_new_file() {
    let (root, mut files) = draft();
    let path = root.path().join("a.txt");
    #[cfg(target_os = "macos")]
    let name = "com.apple.metadata:_kMDItemUserTags";
    #[cfg(target_os = "linux")]
    let name = "user.pigcode-test";
    let value = br#"<plist version="1.0"><array><string>Review</string></array></plist>"#;
    if let Err(error) = xattr::set(&path, name, value) {
        if error.kind() == std::io::ErrorKind::Unsupported {
            return;
        }
        panic!("cannot set test attribute: {error}");
    }
    files.save_draft("a.txt").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "draft\r\n");
    assert_eq!(
        xattr::get(&path, name).unwrap().as_deref(),
        Some(&value[..])
    );
}

#[cfg(unix)]
#[test]
fn atomic_save_keeps_the_target_mode_and_an_internal_symlink_intact() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("script.sh");
    fs::write(&path, "old\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    let link = root.path().join("shortcut.sh");
    symlink(&path, &link).unwrap();
    let mut files = WorkspaceFilesState::from_root(root.path().to_owned());
    assert!(files.start_editing("shortcut.sh"));
    files
        .drafts
        .get_mut("shortcut.sh")
        .unwrap()
        .edit
        .replace_text("new\n");
    files.sync_draft_dirty("shortcut.sh");
    let mut before = fs::File::open(&path).unwrap();
    assert!(files.save_draft("shortcut.sh").is_ok());
    assert!(link.is_symlink());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o751
    );
    let mut previous = String::new();
    std::io::Read::read_to_string(&mut before, &mut previous).unwrap();
    assert_eq!(previous, "old\n");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn opening_a_second_preview_never_replaces_a_dirty_tab() {
    let (root, files) = draft();
    fs::write(root.path().join("b.txt"), "next").unwrap();
    let mut wb = crate::state::WorkbenchState::empty_live();
    wb.files = files;
    wb.open_file_preview("a.txt", false);
    wb.open_file_preview("b.txt", false);
    assert!(
        wb.tabs
            .iter()
            .any(|tab| tab.id == "tab:file:a.txt" && !tab.preview)
    );
    assert!(wb.files.is_dirty("a.txt"));
}

#[test]
fn switching_projects_preserves_separate_drafts_without_cross_writes() {
    let (a, files) = draft();
    let b = tempfile::tempdir().unwrap();
    fs::write(b.path().join("a.txt"), "other").unwrap();
    let mut wb = crate::state::WorkbenchState::empty_live();
    wb.files = files;
    wb.open_file_preview("a.txt", true);
    wb.switch_workspace_root_deferred_diff(b.path().into());
    assert!(!wb.files.is_dirty("a.txt"));
    assert_eq!(wb.files.copy_text_for_file("a.txt").unwrap(), "other");
    assert!(wb.files.start_editing("a.txt"));
    wb.files
        .drafts
        .get_mut("a.txt")
        .unwrap()
        .edit
        .replace_text("other draft");
    wb.files.sync_draft_dirty("a.txt");
    wb.switch_workspace_root_deferred_diff(PathBuf::new());
    assert!(wb.files.root.as_os_str().is_empty());
    assert!(wb.files.dir_cache.is_empty());
    assert!(wb.files.drafts.is_empty());
    wb.switch_workspace_root_deferred_diff(a.path().into());
    assert!(
        wb.tabs
            .iter()
            .any(|t| t.id == "tab:file:a.txt" && !t.preview)
    );
    assert!(wb.files.is_dirty("a.txt"));
    assert_eq!(wb.files.copy_text_for_file("a.txt").unwrap(), "draft\r\n");
    wb.files.save_draft("a.txt").unwrap();
    wb.switch_workspace_root_deferred_diff(b.path().into());
    assert_eq!(wb.files.copy_text_for_file("a.txt").unwrap(), "other draft");
    assert_eq!(fs::read_to_string(b.path().join("a.txt")).unwrap(), "other");
    assert_eq!(
        fs::read_to_string(a.path().join("a.txt")).unwrap(),
        "draft\r\n"
    );
}

#[test]
fn selection_change_dismisses_an_old_explorer_close_confirmation() {
    let (root, mut files) = draft();
    fs::write(root.path().join("b.txt"), "next").unwrap();
    files.pending_close_dirty_tab = Some("tab:files".into());
    files.select_file("b.txt");
    assert!(files.pending_close_dirty_tab.is_none());
    assert!(files.is_dirty("a.txt"));
}

#[test]
fn preview_uses_one_lookahead_byte_for_a_large_sparse_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("sparse");
    let file = fs::File::create(&path).unwrap();
    file.set_len(128 * 1024 * 1024).unwrap();
    assert_eq!(
        io::preview(&path, MAX_FILE_BYTES).unwrap().len() as u64,
        MAX_FILE_BYTES + 1
    );
    assert!(io::preview(root.path(), MAX_FILE_BYTES).is_err());
}

#[test]
fn file_table_renders_visible_rows_or_columns_and_keeps_the_source_toggle() {
    let dir = tempfile::tempdir().unwrap();
    for (name, content, first, far) in [
        (
            "wide.csv",
            format!("id\n{}last\n", ",".repeat(500)),
            "wb-csv-col-0",
            "wb-csv-col-410",
        ),
        (
            "tall.csv",
            format!("row\n{}", "value,1\n".repeat(495)),
            "wb-csv-row-0",
            "wb-csv-row-410",
        ),
    ] {
        fs::write(dir.path().join(name), content).unwrap();
        let mut s = crate::state::DesktopState::default();
        s.workbench.files = WorkspaceFilesState::from_root(dir.path().into());
        s.workbench.open_file_preview(name, true);
        let mut rt = rune::Runtime::new(s, crate::view, (1280., 800.), rune::Env::default());
        rt.frame(0.);
        rt.settle_all();
        assert!(rt.find(first).is_some(), "missing {first}");
        assert!(rt.find(far).is_none(), "built offscreen {far}");
        assert!(rt.find("wb-files-md-mode").is_some());
    }
}
