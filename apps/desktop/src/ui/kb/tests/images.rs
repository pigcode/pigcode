use super::*;
use rune::{ClipboardContent, ClipboardImage, FileHandle};
type Desk = Runtime<DesktopState>;
fn poll(rt: &mut Desk, pred: impl Fn(&DesktopState) -> bool) {
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.);
        if pred(&rt.state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "image operation timed out, toast={:?}",
        rt.state.toast_message
    );
}

fn png() -> Arc<[u8]> {
    crate::make_demo_ui_png(322, 202, 1)
}
fn paste(rt: &mut Desk) {
    let bytes = png();
    let image = ClipboardImage::from_png(bytes).unwrap();
    rt.paste_content(ClipboardContent::new("").with_image(image));
    rt.frame(0.);
    assert!(rt.state.kb.focused_tab().unwrap().upload.is_some());
}

#[test]
fn paste_saves_a_real_image_keeps_frontmatter_and_can_be_undone() {
    let root = tempfile::tempdir().unwrap();
    let body = "---\nowner: 小张 # 保留注释\n---\n先检查这里";
    let (_profile, mut rt, id) = writing::live_note(root.path(), "粘贴.md", body);
    paste(&mut rt);
    rt.update(|s, _| s.kb_close_tab(0, &id));
    assert!(rt.state.kb.tab_by_id(&id).is_some());
    poll(&mut rt, |s| s.kb.tab_by_id(&id).unwrap().upload.is_none());
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    let raw = tab.editor.doc.body_markdown();
    assert!(
        raw.starts_with("先检查这里\n![[assets/粘贴图片 "),
        "{}",
        raw
    );
    let path = raw.split_once("![[").unwrap().1.split_once("]]").unwrap().0;
    assert_eq!(
        std::fs::read(root.path().join(path)).unwrap(),
        png().as_ref()
    );
    assert!(
        rt.state
            .kb
            .asset_cache
            .contains_key(&(tab.kb_id.clone(), path.to_owned()))
    );
    rt.update(|s, _| s.kb_save_tab_now(&id));
    poll(&mut rt, |s| {
        !s.kb.tab_by_id(&id).unwrap().has_pending_changes()
    });
    let disk = || std::fs::read_to_string(root.path().join("粘贴.md")).unwrap();
    assert!(disk().starts_with(body) && disk().contains(path));
    rt.update(|s, tx| s.kb_editor_undo(0, &id, tx));
    rt.update(|s, _| s.kb_save_tab_now(&id));
    poll(&mut rt, |s| {
        !s.kb.tab_by_id(&id).unwrap().has_pending_changes()
    });
    assert_eq!(disk(), body);
    assert!(root.path().join(path).exists());
}

#[test]
fn switched_tabs_keep_images_on_the_original_note_and_collisions_retain_both_files() {
    let root = tempfile::tempdir().unwrap();
    let assets = root.path().join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    let original = crate::make_demo_ui_png(50, 60, 2);
    std::fs::write(assets.join("插图.png"), &original).unwrap();
    let other = "![[assets/插图.png]]";
    std::fs::write(root.path().join("另一篇.md"), other).unwrap();
    let (_p, mut rt, id) = writing::live_note(root.path(), "当前.md", "示例");
    let kb = rt.state.kb.active_kb().unwrap().clone();
    rt.update(|s, _| s.kb_open_note(kb.host_id, kb.id, "另一篇.md".into(), 0, false, None));
    poll(&mut rt, |s| {
        s.kb.focused_tab()
            .is_some_and(|tab| tab.rel_path == "另一篇.md")
    });
    let second = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, tx| {
        s.kb_select_tab(0, &id);
        s.kb_insert_images(
            &id,
            vec![FileHandle::from_bytes("插图.png", png().to_vec())],
            tx,
        );
        s.kb_select_tab(0, &second);
    });
    poll(&mut rt, |s| {
        s.kb.tab_by_id(&id).is_some_and(|t| t.upload.is_none())
    });
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, second);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        other
    );
    rt.update(|s, _| s.kb_save_tab_now(&id));
    poll(&mut rt, |s| {
        !s.kb.tab_by_id(&id).unwrap().has_pending_changes()
    });
    assert!(
        std::fs::read_to_string(root.path().join("当前.md"))
            .unwrap()
            .contains("![[assets/插图 2.png]]")
    );
    assert_eq!(
        std::fs::read(assets.join("插图.png")).unwrap(),
        original.as_ref()
    );
    assert_eq!(
        std::fs::read(assets.join("插图 2.png")).unwrap(),
        png().as_ref()
    );
}

#[test]
fn an_edit_during_paste_leaves_a_choice_instead_of_clobbering_input() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) = writing::live_note(root.path(), "并行.md", "开始");
    paste(&mut rt);
    rt.paste("继续");
    rt.frame(0.);
    poll(&mut rt, |s| !s.kb.asset_cache.is_empty());
    for _ in 0..3 {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.1);
    }
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        "开始继续"
    );
    assert!(rt.find("kb-image-insert-p0").is_some());
    rt.click("kb-image-insert-p0");
    rt.frame(0.);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(tab.upload.is_none());
    assert!(
        tab.editor
            .doc
            .body_markdown()
            .starts_with("开始继续\n![[assets/")
    );
}

#[test]
fn missing_preview_can_retry_open_zoom_and_fit_a_narrow_split() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) =
        writing::live_note(root.path(), "验证.md", "说明\n\n![[assets/样图.png]]");
    let bid = rt
        .state
        .kb
        .tab_by_id(&id)
        .unwrap()
        .editor
        .doc
        .blocks()
        .last()
        .unwrap()
        .id;
    let key = format!("kb-image-p0-{id}-{}", bid.0);
    let asset = (
        rt.state.kb.active_kb_id.clone().unwrap(),
        "assets/样图.png".to_string(),
    );
    poll(&mut rt, |s| s.kb.failed_assets.contains_key(&asset));
    let folder = root.path().join("assets");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("样图.png"),
        crate::make_demo_ui_png(900, 480, 1),
    )
    .unwrap();
    let retry = format!("{key}-retry");
    assert!(rt.find(&retry).is_some());
    rt.click(&retry);
    poll(&mut rt, |s| {
        s.kb.asset_cache
            .get(&asset)
            .and_then(|a| a.image.as_ref())
            .is_some_and(|img| img.is_ready())
    });
    rt.set_viewport((1040., 650.), 1.);
    rt.update(|s, _| s.kb.split_mode = KbSplitMode::Horizontal);
    rt.frame(0.);
    rt.settle_all();
    rt.frame(0.);
    let image = element_rect(&rt, &key).expect("rendered image");
    let pane = element_rect(&rt, "kb-center-pane-0").unwrap();
    assert!(
        image[0] >= pane[0] && image[0] + image[2] <= pane[0] + pane[2],
        "image should fit: {image:?} in {pane:?}"
    );
    rt.click(&key);
    rt.frame(0.);
    assert!(rt.state.image_lightbox.is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.);
    assert!(rt.state.image_lightbox.is_none());
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}
