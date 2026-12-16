//! Keep the real write, but model an interrupted transport at the bridge
//! boundary. The late success for the previous sequence cannot settle a retry.
use super::*;
use crate::host_bridge::BridgeEvent;
use std::fs;

#[test]
fn retry_after_a_lost_confirmation_accepts_identical_bytes_but_never_newer_remote_edits() {
    for external in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("验证.md");
        let (_profile, mut rt, id) = writing::live_note(dir.path(), "验证.md", "原文");
        rt.paste("，本机新增");
        rt.frame(0.);
        rt.update(|s, _| s.kb_save_tab_now(&id));
        let until = Instant::now() + Duration::from_secs(8);
        while !fs::read_to_string(&file).unwrap().contains("本机新增") {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        // The host has published, but the desktop has not consumed the success.
        rt.update(|s, _| {
            let seq = s.kb.tab_by_id(&id).unwrap().save_in_flight_seq.unwrap();
            s.apply_bridge_event(BridgeEvent::KbNoteSaveFailed {
                tab_id: id.clone(),
                request_seq: seq,
                error: "回执传输中断".into(),
            });
        });
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.);
        let retry = format!("kb-retry-save-{id}");
        assert!(rt.find(&retry).is_some());
        if external {
            fs::write(&file, "另一台设备修改").unwrap();
        }
        rt.click(&retry);
        rt.frame(0.);
        assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
            .kb
            .tab_by_id(&id)
            .is_some_and(|t| t.save_in_flight_seq.is_none())));
        let tab = rt.state.kb.tab_by_id(&id).unwrap();
        assert!(tab.editor.current_body_markdown().contains("本机新增"));
        if external {
            assert!(tab.dirty && (tab.conflict.is_some() || tab.save_error.is_some()));
            assert_eq!(fs::read_to_string(&file).unwrap(), "另一台设备修改");
        } else {
            assert!(tab.conflict.is_none() && !tab.dirty && tab.save_error.is_none());
            assert_eq!(tab.revision, 2);
            assert_eq!(
                fs::read_to_string(&file)
                    .unwrap()
                    .matches("本机新增")
                    .count(),
                1
            );
        }
    }
}

#[test]
fn a_lost_save_as_copy_response_cannot_duplicate_the_rescued_draft() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) = writing::live_note(dir.path(), "评审.md", "原稿");
    rt.paste("本机补充");
    rt.frame(0.);
    fs::write(dir.path().join("评审.md"), "主机修订").unwrap();
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tab_by_id(&id)
        .unwrap()
        .conflict
        .is_some()));
    rt.update(|s, _| s.kb_save_copy(&id));
    let end = Instant::now() + Duration::from_secs(8);
    let files = || {
        fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|f| f.extension().is_some_and(|x| x == "md"))
            .collect::<Vec<_>>()
    };
    while files().len() < 2 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    rt.update(|s, _| {
        let seq = s.kb.tab_by_id(&id).unwrap().save_in_flight_seq.unwrap();
        s.apply_bridge_event(BridgeEvent::KbNoteSaveFailed {
            tab_id: id.clone(),
            request_seq: seq,
            error: "已写入，响应丢失".into(),
        });
        s.kb_save_copy(&id);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .tab_by_id(&id)
        .unwrap()
        .save_in_flight_seq
        .is_none()));
    let all = files();
    assert_eq!(all.len(), 2);
    assert!(
        all.iter()
            .any(|f| fs::read_to_string(f).unwrap().contains("本机补充"))
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("评审.md")).unwrap(),
        "主机修订"
    );
}
