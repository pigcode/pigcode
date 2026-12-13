//! Keep in-flight work attached to the conversation that started it.

#[cfg(test)]
mod tests {
    use super::super::{DesktopState, HomeView, OptimisticUserMessage};
    use crate::host_bridge::BridgeEvent;
    use rune::{Env, Runtime};

    fn pending(id: u64) -> OptimisticUserMessage {
        OptimisticUserMessage {
            id,
            thread_id: None,
            text: format!("首条消息 {id}"),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            baseline_seq: 0,
            matched_seq: None,
            created_at_ms: 0,
        }
    }

    #[test]
    fn unrelated_errors_do_not_drop_a_pending_conversation_or_legacy_auth() {
        let mut s = DesktopState::new_live();
        s.home_view = HomeView::PendingThread(7);
        s.pending_live_sends.push(pending(7));
        s.settings.pending_auto_auth_instance_id = Some("waiting".into());
        s.apply_bridge_event(BridgeEvent::Error("加载检查点失败".into()));
        assert_eq!(s.toast_message.as_deref(), Some("加载检查点失败"));
        assert_eq!(s.home_view, HomeView::PendingThread(7));
        assert_eq!(s.pending_live_sends.len(), 1);
        assert_eq!(
            s.settings.pending_auto_auth_instance_id.as_deref(),
            Some("waiting")
        );
    }

    #[test]
    fn submitting_a_follow_up_before_creation_does_not_consume_the_draft() {
        let mut s = DesktopState::new_live();
        s.home_view = HomeView::PendingThread(7);
        s.pending_live_sends.push(pending(7));
        s.composer.edit.replace_text("第二条消息");
        let mut rt = Runtime::new(s, crate::view, (960.0, 620.0), Env::new(false, 1.0));
        rt.update(|s, tx| s.submit_composer_live_tx(tx));
        assert_eq!(rt.state.composer.edit.text, "第二条消息");
        assert_eq!(rt.state.composer.submit_count, 0);
    }

    #[test]
    fn two_creations_show_only_the_foreground_optimistic_bubble() {
        let mut s = DesktopState::new_live();
        s.home_view = HomeView::PendingThread(8);
        s.pending_live_sends.extend([pending(7), pending(8)]);
        let mut rt = Runtime::new(s, crate::view, (960.0, 620.0), Env::new(false, 1.0));
        rt.frame(0.);
        assert!(rt.find("u-local-8").is_some());
        assert!(rt.find("u-local-7").is_none());
    }

    #[test]
    fn out_of_order_creation_only_binds_its_own_bubble_and_does_not_steal_focus() {
        use pigcode_protocol::{
            CommandId, RunId, ThreadId, domain::CommandReceipt, methods::ThreadCreateResult,
        };
        let mut s = DesktopState {
            live_mode: true,
            ..Default::default()
        };
        let original = s.store.threads().next().unwrap().clone();
        s.home_view = HomeView::PendingThread(8);
        s.pending_live_sends.extend([pending(7), pending(8)]);
        let created = |id: u64| {
            let mut thread = original.clone();
            thread.id = ThreadId(format!("thread-{id}"));
            BridgeEvent::ThreadCreated {
                local_send_id: id,
                host_id: thread.host_id.clone(),
                result: ThreadCreateResult {
                    thread,
                    run_id: RunId(format!("run-{id}")),
                    receipt: CommandReceipt {
                        command_id: CommandId(format!("cmd-{id}")),
                        created_at: "2026-12-01T12:01:00Z".into(),
                        result: serde_json::Value::Null,
                    },
                },
            }
        };
        s.apply_bridge_event(created(8));
        assert_eq!(s.home_view, HomeView::Thread("thread-8".into()));
        assert!(s.pending_live_sends[0].thread_id.is_none());
        assert_eq!(
            s.pending_live_sends[1].thread_id.as_deref(),
            Some("thread-8")
        );
        s.composer.edit.replace_text("第二个会话的草稿");
        s.apply_bridge_event(created(7));
        assert_eq!(s.home_view, HomeView::Thread("thread-8".into()));
        assert_eq!(
            s.pending_live_sends[0].thread_id.as_deref(),
            Some("thread-7")
        );
        assert_eq!(s.composer.edit.text, "第二个会话的草稿");
        assert!(s.store.thread(&ThreadId("thread-7".into())).is_some());
    }
}
