//! Read acknowledgements are a UI decision, independent of background
//! subscriptions, attachment loading and checkpoint refreshes.

use super::{
    DesktopState, FloatingChatMode, FullViewSurface, HomeView, HostId, PrimaryNav, ThreadId,
};
use crate::host_bridge::BridgeCommand;

impl DesktopState {
    fn selected_home_thread(&self) -> Option<(HostId, ThreadId)> {
        let HomeView::Thread(id) = &self.home_view else {
            return None;
        };
        let thread = self.store.thread(&ThreadId(id.clone()))?;
        Some((thread.host_id.clone(), thread.id.clone()))
    }

    pub(crate) fn resume_visible_host_threads(&self, host_id: &HostId) {
        let home = self.selected_home_thread();
        let bot = self
            .active_bot_thread_id()
            .filter(|pair| Some(pair) != home.as_ref());
        for (owner, thread_id) in home.into_iter().chain(bot) {
            if owner == *host_id {
                self.send_bridge(BridgeCommand::ThreadOpen {
                    host_id: owner,
                    thread_id,
                    after_seq: None,
                });
            }
        }
    }

    pub(crate) fn queue_read_receipt(&mut self, host: HostId, thread: ThreadId, seq: u64) {
        if seq == 0 || !self.live_mode {
            return;
        }
        let key = (host, thread);
        // A subscribe may return after navigating away. Background subagent
        // subscriptions must never acknowledge a conversation on their own.
        if self.selected_home_thread().as_ref() == Some(&key)
            || self.active_bot_thread_id().as_ref() == Some(&key)
        {
            self.pending_read_receipts
                .entry(key)
                .and_modify(|current| *current = (*current).max(seq))
                .or_insert(seq);
        }
    }

    pub(crate) fn flush_visible_read_receipts(&mut self) -> bool {
        if self.pending_read_receipts.is_empty() {
            return false;
        }
        let home = self.selected_home_thread();
        let bot = self.active_bot_thread_id();
        self.pending_read_receipts
            .retain(|key, _| Some(key) == home.as_ref() || Some(key) == bot.as_ref());
        if !self.window_focused
            || self.palette.open
            || self.image_lightbox.is_some()
            || self.onboarding.open
            || self.workbench_uses_overlay()
        {
            return false;
        }
        let panel = self.current_workbench();
        if self.show_workbench()
            && panel.maximized
            && (self.nav == PrimaryNav::Bots
                || (panel.full_view_chat.surface == FullViewSurface::SidePane
                    && panel.full_view_chat.floating_mode != FloatingChatMode::Expanded))
        {
            return false;
        }
        let visible = match self.nav {
            PrimaryNav::Home => home,
            PrimaryNav::Bots
                if self.bots.selected_channel.is_none() && !self.bots.create_draft.open =>
            {
                bot
            }
            _ => None,
        };
        let Some(key) = visible else { return false };
        let Some(seq) = self.pending_read_receipts.remove(&key) else {
            return false;
        };
        let (host_id, thread_id) = key;
        if self.store.thread(&thread_id).is_some_and(|thread| {
            thread.host_id != host_id || (thread.read_seq >= seq && !thread.unread)
        }) {
            return false;
        }
        self.store.mark_thread_read(&thread_id, seq);
        if let Some(row) = self
            .threads
            .iter_mut()
            .find(|row| row.id == thread_id.0 && row.host_id == host_id.0)
        {
            row.unread = self
                .store
                .thread(&thread_id)
                .is_some_and(|t| t.latest_seq > t.read_seq);
        }
        self.send_bridge(BridgeCommand::ThreadUpdate {
            host_id,
            thread_id,
            pinned: None,
            archived: None,
            read_seq: Some(seq),
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::{BridgeEvent, HostBridge};
    use pigcode_protocol::{
        DeltaKind, HostEvent, RunId, ThreadContextUsage, ThreadEvent, ThreadEventPayload,
    };

    #[test]
    fn background_replies_are_acknowledged_once_when_the_chat_becomes_visible() {
        let mut s = DesktopState::default();
        let thread = s.store.threads().next().unwrap().clone();
        let (bridge, mut rx) = HostBridge::mock_channel();
        s.host_bridge = Some(bridge);
        s.live_mode = true;
        s.nav = PrimaryNav::Settings;
        s.home_view = HomeView::Thread(thread.id.0.clone());
        s.workbench.open = false;
        for seq in [thread.latest_seq + 1, thread.latest_seq + 2] {
            s.apply_bridge_event(BridgeEvent::HostEvent {
                host_id: thread.host_id.clone(),
                event: HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        thread_id: thread.id.clone(),
                        run_id: None,
                        created_at: "2026-12-01T12:01:00Z".into(),
                        seq,
                        payload: ThreadEventPayload::MessageAssistant {
                            text: "reply".into(),
                            parent_tool_use_id: None,
                        },
                    },
                },
            });
        }
        assert!(!s.flush_visible_read_receipts());
        s.nav = PrimaryNav::Home;
        s.window_focused = false;
        assert!(!s.flush_visible_read_receipts());
        s.window_focused = true;
        s.workbench.open = true;
        s.workbench.maximized = true;
        s.workbench.full_view_chat.surface = FullViewSurface::SidePane;
        assert!(!s.flush_visible_read_receipts());
        assert!(rx.try_recv().is_err());
        s.workbench.open = false;
        assert!(s.flush_visible_read_receipts());
        assert!(!s.flush_visible_read_receipts());
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::ThreadUpdate {thread_id, read_seq: Some(seq), ..})
            if thread_id == thread.id && seq == thread.latest_seq + 2)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stream_updates_only_touch_the_matching_timeline() {
        let mut s = DesktopState::default();
        let thread = s.store.threads().next().unwrap().clone();
        s.live_mode = true;
        s.sync_from_store();
        let run_id = RunId("stream".into());
        let delta = |revision| HostEvent::ThreadDelta {
            thread_id: thread.id.clone(),
            run_id: run_id.clone(),
            revision,
            kind: DeltaKind::Text,
            delta: "中".into(),
            tool_id: None,
        };
        s.apply_bridge_event(BridgeEvent::HostEvent {
            host_id: thread.host_id.clone(),
            event: HostEvent::ThreadEvent {
                event: ThreadEvent {
                    thread_id: thread.id.clone(),
                    run_id: Some(run_id.clone()),
                    created_at: "2026-12-01T12:00:00Z".into(),
                    seq: thread.latest_seq + 1,
                    payload: ThreadEventPayload::RunStarted {
                        agent_id: None,
                        instance_id: None,
                        model_id: None,
                    },
                },
            },
        });
        let rows = s.threads.as_ptr();
        for revision in 1..=100 {
            s.apply_bridge_event(BridgeEvent::HostEvent {
                host_id: thread.host_id.clone(),
                event: delta(revision),
            });
            assert_eq!(s.threads.as_ptr(), rows);
        }
        s.apply_bridge_event(BridgeEvent::HostEvent {
            host_id: HostId("different".into()),
            event: delta(101),
        });
        s.apply_bridge_event(BridgeEvent::HostEvent {
            host_id: thread.host_id.clone(),
            event: HostEvent::ThreadContextUsageUpdated {
                thread_id: thread.id.clone(),
                usage: ThreadContextUsage {
                    context_used_tokens: 1234,
                    ..Default::default()
                },
            },
        });
        let timeline = s.store.timeline(&thread.id).unwrap();
        assert_eq!(timeline.streaming_text, "中".repeat(100));
        assert_eq!(
            timeline.context_usage.as_ref().unwrap().context_used_tokens,
            1234
        );
        assert_eq!(s.threads.as_ptr(), rows);
    }
}
