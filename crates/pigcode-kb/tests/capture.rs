//! Simulate process death on both sides of the Markdown rename. A request
//! with no payload must only reconcile existing bytes, never publish text.
use pigcode_kb::{KbEngine, KbManifest};
use rusqlite::Connection;
use std::fs;

const TOKEN: &str = "47ec053d-a019-49c7-ac60-7436ab13d68c";
const INPUT: (&str, &str) = ("复核会议", "第一行\n\n原始内容 👀");

#[test]
fn interrupted_publication_reconciles_only_the_expected_bytes() {
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut kb = KbEngine::init_new(
        root.path(),
        data.path(),
        &KbManifest::default_with_name("会议", ""),
    )
    .unwrap();
    let result = kb.capture(TOKEN, Some(INPUT), "desktop").unwrap();
    let path = result.path.unwrap();
    let note = root.path().join(&path);
    let crash_before_ack = || {
        let repo = Connection::open(data.path().join("index.sqlite")).unwrap();
        assert_eq!(
            repo.execute(
                "UPDATE capture_receipts SET confirmed=0 WHERE capture_id=?1",
                [TOKEN]
            )
            .unwrap(),
            1
        );
    };
    drop(kb);
    crash_before_ack();
    let open = || KbEngine::open(root.path(), data.path(), "会议").unwrap();
    let mut kb = open();
    let reconciled = kb.capture(TOKEN, None, "mobile").unwrap();
    assert_eq!(reconciled.path.as_deref(), Some(path.as_str()));
    assert!(reconciled.created.is_none());
    assert_eq!(kb.read_note(&path).unwrap().content, INPUT.1);
    drop(kb);
    // A user or external editor may have used the reserved path in the meantime.
    crash_before_ack();
    fs::write(&note, "后来编辑的文本").unwrap();
    let mut kb = open();
    assert!(kb.capture(TOKEN, None, "mobile").is_err());
    assert!(kb.capture(TOKEN, Some(INPUT), "desktop").is_err());
    assert_eq!(fs::read_to_string(&note).unwrap(), "后来编辑的文本");
    drop(kb);
    // A reservation may also outlive a crash before the file was created.
    fs::remove_file(&note).unwrap();
    let mut kb = open();
    assert!(kb.capture(TOKEN, None, "mobile").unwrap().path.is_none());
    assert!(!note.exists());
    assert!(
        kb.capture(TOKEN, Some(INPUT), "desktop")
            .unwrap()
            .created
            .is_some()
    );
    assert_eq!(fs::read_to_string(&note).unwrap(), INPUT.1);
    assert_eq!(fs::read_dir(note.parent().unwrap()).unwrap().count(), 1);
    assert!(
        kb.capture(TOKEN, Some(INPUT), "desktop")
            .unwrap()
            .created
            .is_none()
    );
}

#[test]
fn capture_preserves_plain_markdown_when_the_inbox_is_off() {
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut manifest = KbManifest::default_with_name("根目录", "");
    manifest.inbox.enabled = false;
    let mut kb = KbEngine::init_new(root.path(), data.path(), &manifest).unwrap();
    let plain = "---\r\nowner: 林\r\n---\r\n- [ ] 升级检查 📅 2027-01-02 ^q2\r\n";
    let result = kb.capture(TOKEN, Some(("验收", plain)), "desktop").unwrap();
    assert_eq!(result.path.as_deref(), Some("验收.md"));
    assert_eq!(
        fs::read(root.path().join("验收.md")).unwrap(),
        plain.as_bytes()
    );
    assert!(!root.path().join("inbox").exists());
    assert!(
        kb.capture("blank", Some(("空白记录", "  \n ")), "desktop")
            .is_err()
    );
    assert!(!root.path().join("空白记录.md").exists());
}
