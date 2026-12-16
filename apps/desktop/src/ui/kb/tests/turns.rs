use super::*;
use crate::host_bridge::BridgeEvent;
use crate::state::{HomeView, QueuedFollowUp};
use pigcode_protocol::ThreadId;

fn sample() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/kb_conversations/turn.json"
    )))
    .unwrap()
}

#[test]
fn switching_target_keeps_manual_fields_and_ignores_out_of_order_previews() {
    let mut s = DesktopState::default();
    let (bridge, mut rx) = HostBridge::mock_channel();
    s.attach_host_bridge(bridge);
    s.live_mode = false;
    crate::scene_kb_distill(&mut s);
    let mut fresh = s.kb.distill.draft.clone().unwrap();
    let mut old = fresh.clone();
    old.body = "过期预览".into();
    let manual = sample()["manualEdit"].as_str().unwrap().to_owned();
    s.kb.distill.body_edit.replace_text(manual.clone());
    s.kb.distill.rel_path_edit.replace_text("我的/笔记.md");
    s.kb.distill.title_edit.replace_text("保留标题");
    s.kb.distill.tags_edit.replace_text("原始标签");
    s.live_mode = true;
    s.kb_refresh_distill_preview();
    let old_id = s.kb.distill.request_id.unwrap();
    s.kb.distill.template_slug = Some("task".into());
    s.kb_refresh_distill_preview();
    let current = s.kb.distill.request_id.unwrap();
    assert_ne!(current, old_id);
    fresh.body = "新模板正文".into();
    fresh.suggested_rel_path = "任务/发布.md".into();
    fresh.source.partial = Some(true);
    let _ = s.kb_apply_bridge_event(BridgeEvent::KbDistillPreviewLoaded {
        request_id: current,
        draft: Ok(Box::new(fresh.clone())),
    });
    let _ = s.kb_apply_bridge_event(BridgeEvent::KbDistillPreviewLoaded {
        request_id: old_id,
        draft: Ok(Box::new(old)),
    });
    let d = &s.kb.distill;
    assert_eq!(d.draft.as_ref(), Some(&fresh));
    assert!(d.needs_review());
    assert_eq!(d.title_edit.text, "保留标题");
    assert_eq!(d.rel_path_edit.text, "我的/笔记.md");
    assert_eq!(d.tags_edit.text, "原始标签");
    assert_eq!(d.body_edit.text, manual);
    s.kb_submit_distill_commit();
    assert!(!s.kb.distill.committing);
    s.kb.distill.confirmed = true;
    s.kb_submit_distill_commit();
    let mut saved = false;
    while let Ok(cmd) = rx.try_recv() {
        if let BridgeCommand::KbDistillCommit { params, .. } = cmd {
            assert_eq!(params.body, manual);
            assert!(params.confirm_partial);
            assert_eq!(params.source.selected_seq, Some(2));
            assert_eq!(params.source.final_seq, Some(33));
            saved = true;
        }
    }
    assert!(saved);
}

#[test]
fn review_controls_stay_above_footer_and_only_explicit_replace_changes_text() {
    for (width, height) in [(960., 620.), (1360., 860.), (1600., 900.)] {
        let mut s = DesktopState::default();
        crate::scene_kb_distill_review(&mut s);
        s.window_size = [width, height];
        let mut rt = Runtime::new(s, view, (width, height), Env::new(true, 1.));
        rt.frame(0.);
        let original = rt.state.kb.distill.body_edit.text.clone();
        let review = element_rect(&rt, "kb-distill-confirm").unwrap();
        let save = element_rect(&rt, "kb-distill-commit-btn").unwrap();
        assert!(
            review[1] + review[3] <= save[1] && save[1] + save[3] <= height,
            "{width}×{height}: {review:?}, {save:?}"
        );
        rt.click("kb-distill-review");
        rt.frame(0.1);
        assert!(rt.state.kb.distill.reviewing);
        rt.click("kb-distill-keep");
        rt.frame(0.2);
        assert_eq!(rt.state.kb.distill.body_edit.text, original);
        rt.click("kb-distill-review");
        rt.frame(0.3);
        rt.click("kb-distill-replace");
        rt.frame(0.4);
        assert!(rt.state.kb.distill.body_edit.text.contains("暂停发布"));
        assert!(!rt.state.kb.distill.kept_body);
        rt.click("kb-distill-answer-picker");
        rt.frame(0.5);
        rt.click("kb-distill-answer-33");
        rt.frame(0.6);
        assert_eq!(rt.state.kb.distill.selected_seq, Some(33));
        rt.click("kb-distill-template-picker");
        rt.frame(0.7);
        rt.click("kb-distill-template-plain");
        rt.frame(0.8);
        assert!(rt.state.kb.distill.plain);
    }
}

#[test]
fn preedit_is_neither_replaced_by_a_preview_nor_sent_to_the_host() {
    let mut s = DesktopState::default();
    crate::scene_kb_distill(&mut s);
    let mut new = s.kb.distill.draft.clone().unwrap();
    new.body = "不应替换".into();
    s.kb.distill.body_edit.focused = true;
    s.kb.distill
        .body_edit
        .ime(&rune::Ime::Preedit("zhong".into(), Some((0, 5)), vec![]));
    s.kb.distill.apply_preview(new);
    assert!(s.kb.distill.has_preedit());
    assert_ne!(s.kb.distill.body_edit.text, "不应替换");
    s.kb_submit_distill_commit();
    assert!(s.kb.distill.open && !s.kb.distill.committing);
}

#[test]
fn unsupported_steer_restores_bound_chips_and_never_interrupts_the_current_turn() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let tab = s.kb.focused_tab().unwrap();
    let id = tab.id.clone();
    s.selected_host_id = tab.host_id.0.clone();
    let kb = s.kb.active_kb_id.clone().unwrap();
    s.kb.kbs
        .iter_mut()
        .find(|k| k.id == kb)
        .unwrap()
        .global_enabled = true;
    s.home_view = HomeView::NewThread;
    s.kb_send_tab_to_thread(&id, &mut rune::Tx::default());
    assert_eq!(s.composer.pending_kb_mentions.len(), 1);
    let choice = s.composer.pending_kb_mentions[0].clone();
    let prompt = sample()["prompt"].as_str().unwrap().to_string();
    s.composer.edit.replace_text(prompt.clone());
    assert!(s.composer.submit());
    let sent = s.composer.messages.last().unwrap();
    let item = QueuedFollowUp {
        id: 7,
        text: sent.text.clone(),
        kb_mentions: sent.kb_mentions.clone(),
        attachments: vec![],
        skill_refs: vec![],
        instance_id: None,
        model_id: None,
        effort: None,
        permission_mode: Default::default(),
        plan_mode: false,
    };
    s.home_view = HomeView::Thread("thread".into());
    s.live_mode = true;
    s.pending_steer_inflight.insert(7, ("thread".into(), item));
    s.handle_run_steer_outcome(7, ThreadId("thread".into()), false, None);
    assert_eq!(s.composer.edit.text, prompt);
    assert_eq!(s.composer.pending_kb_mentions, [choice]);
    assert!(s.pending_steer_after_interrupt.is_empty());
    assert!(s.queued_follow_ups("thread").is_empty());
}
