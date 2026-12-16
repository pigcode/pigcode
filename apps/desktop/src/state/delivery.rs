//! Keep in-flight work attached to the conversation that started it.

use std::collections::{HashMap, VecDeque};

use super::{DesktopState, HomeView, OptimisticUserMessage};
use crate::composer::{ComposerDraftSnapshot, ComposerState};

/// Drafts are session-local. A project selection *inside* a new draft is
/// deliberate and can carry its text. Navigating to a different chat cannot.
#[derive(Clone, PartialEq, Eq, Hash)]
enum DraftKey {
    New(String, Option<String>, Option<String>),
    Pending(u64),
    Thread(String),
}

#[derive(Clone)]
struct DraftModel {
    instance: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    needs_choice: bool,
    explicit: bool,
}

struct Draft {
    body: ComposerDraftSnapshot,
    model: Option<DraftModel>,
}

#[derive(Default)]
pub(crate) struct DeliveryState {
    saved: HashMap<DraftKey, VecDeque<Draft>>,
    creating: HashMap<u64, (DraftKey, DraftModel)>,
}

impl DesktopState {
    pub(crate) fn clear_home_drafts(&mut self) {
        self.delivery = DeliveryState::default();
    }

    fn new_draft_key(&self) -> DraftKey {
        DraftKey::New(
            self.selected_host_id.clone(),
            self.selected_project_id.clone(),
            self.selected_worktree_id.clone(),
        )
    }

    fn draft_key(&self) -> Option<DraftKey> {
        match &self.home_view {
            HomeView::NewThread => Some(self.new_draft_key()),
            HomeView::PendingThread(id) => Some(DraftKey::Pending(*id)),
            HomeView::Thread(id) => Some(DraftKey::Thread(id.clone())),
            HomeView::Schedules => None,
        }
    }

    fn draft_model(&self) -> DraftModel {
        DraftModel {
            instance: self.selected_instance_id.clone(),
            model: self.selected_model_id.clone(),
            effort: self.selected_effort.clone(),
            needs_choice: self.project_agents.needs_choice,
            explicit: self.draft_model_explicitly_chosen,
        }
    }

    pub(crate) fn track_new_conversation(&mut self, local_id: u64) {
        self.delivery
            .creating
            .insert(local_id, (self.new_draft_key(), self.draft_model()));
    }

    pub(crate) fn bind_created_conversation(&mut self, local_id: u64, thread_id: &str) {
        self.delivery.creating.remove(&local_id);
        if let Some(mut drafts) = self.delivery.saved.remove(&DraftKey::Pending(local_id)) {
            self.delivery
                .saved
                .entry(DraftKey::Thread(thread_id.to_owned()))
                .or_default()
                .append(&mut drafts);
        }
    }

    fn insert_draft(&mut self, key: DraftKey, draft: Draft, first: bool) {
        let queue = self.delivery.saved.entry(key).or_default();
        if first {
            queue.push_front(draft);
        } else {
            queue.push_back(draft);
        }
    }

    /// Switch the editor's undo history as well as its visible content. Pending
    /// capability prompts become drafts and must be revalidated on submission.
    pub(super) fn switch_home_editor(&mut self, next: HomeView) {
        if !self.live_mode || next == self.home_view {
            self.home_view = next;
            return;
        }
        if let Some(key) = self.draft_key() {
            let model = matches!(key, DraftKey::New(..)).then(|| self.draft_model());
            if let Some(prompt) = self.pending_capability_enable.take() {
                self.insert_draft(
                    key.clone(),
                    Draft {
                        body: prompt.draft_snapshot,
                        model: model.clone(),
                    },
                    true,
                );
            }
            if self.composer.has_content() || self.composer.is_composing() {
                self.insert_draft(
                    key,
                    Draft {
                        body: self.composer.snapshot_draft(),
                        model,
                    },
                    true,
                );
            }
        }
        let focused = self.composer.edit.focused;
        self.composer.clear_draft();
        self.composer.edit = rune::TextEdit::new("").rich();
        self.composer.edit.focused = focused;
        self.home_view = next;
        self.restore_available_draft();
        self.kb_rebuild_composer_kb_mentions();
    }

    pub(crate) fn saved_draft_count(&self) -> usize {
        if self.delivery.saved.is_empty() || self.pending_capability_enable.is_some() {
            return 0;
        }
        self.draft_key()
            .and_then(|key| self.delivery.saved.get(&key))
            .map_or(0, VecDeque::len)
    }

    pub(crate) fn restore_available_draft(&mut self) {
        if !self.composer.has_content()
            && !self.composer.is_composing()
            && self.pending_capability_enable.is_none()
        {
            self.cycle_home_drafts();
        }
    }

    pub(crate) fn cycle_home_drafts(&mut self) {
        if self.delivery.saved.is_empty()
            || self.pending_capability_enable.is_some()
            || self.composer.is_composing()
        {
            return;
        }
        let Some(key) = self.draft_key() else { return };
        let Some(queue) = self.delivery.saved.get_mut(&key) else {
            return;
        };
        let Some(next) = queue.pop_front() else {
            return;
        };
        if queue.is_empty() {
            self.delivery.saved.remove(&key);
        }
        if self.composer.has_content() {
            let model = matches!(key, DraftKey::New(..)).then(|| self.draft_model());
            self.insert_draft(
                key,
                Draft {
                    body: self.composer.snapshot_draft(),
                    model,
                },
                false,
            );
        }
        for image in &next.body.pending_images {
            let _ = self.cache_composer_image_handle(image);
        }
        self.composer.restore_draft(next.body);
        if let Some(choice) = next.model {
            self.selected_instance_id = choice.instance;
            self.selected_model_id = choice.model;
            self.selected_effort = choice.effort;
            self.draft_model_explicitly_chosen = choice.explicit;
            self.project_agents.needs_choice = choice.needs_choice;
            self.ensure_selected_agent_valid();
        }
    }

    /// A late failure must not fill the input of an unrelated conversation
    /// or overwrite text the user started while the request was in flight.
    pub(crate) fn restore_unsent(&mut self, sent: OptimisticUserMessage) {
        let (key, model) = if let Some(id) = sent.thread_id {
            (DraftKey::Thread(id), None)
        } else {
            let current = self.home_view == HomeView::PendingThread(sent.id);
            let origin = self.delivery.creating.remove(&sent.id);
            let Some((key, model)) =
                origin.or_else(|| current.then(|| (self.new_draft_key(), self.draft_model())))
            else {
                return;
            };
            if let Some(mut edits) = self.delivery.saved.remove(&DraftKey::Pending(sent.id)) {
                self.delivery
                    .saved
                    .entry(key.clone())
                    .or_default()
                    .append(&mut edits);
            }
            if current {
                self.home_view = HomeView::NewThread;
            }
            (key, Some(model))
        };
        let mut editor = ComposerState::default();
        editor.restore_turn(&sent.text, &sent.skill_refs, sent.kb_mentions);
        editor.pending_images = sent.attachments;
        let active = self.draft_key().as_ref() == Some(&key);
        self.insert_draft(
            key,
            Draft {
                body: editor.snapshot_draft(),
                model,
            },
            false,
        );
        if active {
            self.restore_available_draft();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DesktopState, HomeView, OptimisticUserMessage};
    use crate::host_bridge::BridgeEvent;
    use rune::{Env, Runtime};

    fn pending(id: u64) -> OptimisticUserMessage {
        OptimisticUserMessage {
            kb_mentions: Vec::new(),
            id,
            thread_id: None,
            text: format!("首条消息 {id}"),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            baseline_seq: 0,
            matched_seq: None,
            run_id: None,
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

    #[test]
    fn switching_threads_isolates_text_and_failed_messages_return_to_their_owner() {
        let mut state = DesktopState {
            live_mode: true,
            ..Default::default()
        };
        let ids = state
            .store
            .threads()
            .map(|t| t.id.0.clone())
            .take(2)
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 2);
        state.open_thread(&ids[0]);
        state.composer.edit.replace_text("第一份草稿");
        state.open_thread(&ids[1]);
        assert!(!state.composer.has_content());
        state.composer.edit.replace_text("第二份草稿");
        state.open_thread(&ids[0]);
        assert_eq!(state.composer.edit.text, "第一份草稿");
        state.composer.clear_draft();
        let mut sent = pending(9);
        sent.thread_id = Some(ids[1].clone());
        state.pending_live_sends.push(sent);
        state.apply_bridge_event(BridgeEvent::SendFailed {
            local_id: 9,
            error: "连接超时".into(),
        });
        assert!(
            !state.composer.has_content(),
            "must not put the failed send into an unrelated chat"
        );
        state.open_thread(&ids[1]);
        assert_eq!(state.composer.edit.text, "第二份草稿");
        let mut rt = Runtime::new(state, crate::view, (1100.0, 730.0), Env::new(false, 1.0));
        rt.frame(0.0);
        let (x, y) = rt
            .find("composer-recover-draft")
            .expect("preserved failure accessible beside newer draft");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(rt.state.composer.edit.text, "首条消息 9");
        let (x, y) = rt.find("composer-recover-draft").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.2);
        assert_eq!(rt.state.composer.edit.text, "第二份草稿");
    }

    #[test]
    fn pending_edits_follow_creation_and_a_failed_new_chat_preserves_newer_text() {
        let mut s = DesktopState::new_live();
        s.selected_host_id = "host".into();
        s.selected_project_id = Some("project".into());
        s.selected_instance_id = Some("instance-a".into());
        s.track_new_conversation(8);
        s.home_view = HomeView::PendingThread(8);
        s.composer.edit.replace_text("先写第二条");
        s.switch_home_editor(HomeView::NewThread);
        s.composer.edit.replace_text("新的任务");
        s.bind_created_conversation(8, "created");
        assert_eq!(s.composer.edit.text, "新的任务");
        s.switch_home_editor(HomeView::Thread("created".into()));
        assert_eq!(s.composer.edit.text, "先写第二条");
        s.switch_home_editor(HomeView::NewThread);
        assert_eq!(s.composer.edit.text, "新的任务");
        s.track_new_conversation(9);
        s.home_view = HomeView::PendingThread(9);
        s.composer.edit.replace_text("不能覆盖这份输入");
        s.restore_unsent(pending(9));
        assert_eq!(s.home_view, HomeView::NewThread);
        assert_eq!(s.composer.edit.text, "不能覆盖这份输入");
        assert_eq!(s.saved_draft_count(), 1);
        s.cycle_home_drafts();
        assert_eq!(s.composer.edit.text, "首条消息 9");
        s.cycle_home_drafts();
        assert_eq!(s.composer.edit.text, "不能覆盖这份输入");
    }

    #[test]
    fn a_failed_new_chat_stays_with_its_host_project_and_worktree() {
        let mut s = DesktopState::new_live();
        s.selected_host_id = "source".into();
        s.selected_project_id = Some("project".into());
        s.selected_worktree_id = Some("worktree".into());
        s.selected_instance_id = Some("account-a".into());
        s.track_new_conversation(11);
        s.selected_host_id = "other".into();
        s.selected_instance_id = Some("account-b".into());
        s.restore_unsent(pending(11));
        assert_eq!(s.saved_draft_count(), 0);
        assert!(!s.composer.has_content());
        s.selected_host_id = "source".into();
        s.selected_worktree_id = None;
        assert_eq!(s.saved_draft_count(), 0);
        s.selected_worktree_id = Some("worktree".into());
        assert_eq!(s.saved_draft_count(), 1);
        s.cycle_home_drafts();
        assert_eq!(s.composer.edit.text, "首条消息 11");
        assert_eq!(s.selected_instance_id.as_deref(), Some("account-a"));
    }

    #[test]
    fn another_devices_message_does_not_consume_the_local_echo() {
        use pigcode_protocol::{HostEvent, ThreadEvent, ThreadEventPayload};
        let mut s = DesktopState {
            live_mode: true,
            ..Default::default()
        };
        let th = s.store.threads().next().unwrap().clone();
        let mut sent = pending(10);
        sent.thread_id = Some(th.id.0.clone());
        sent.baseline_seq = th.latest_seq;
        s.pending_live_sends.push(sent);
        for (offset, text) in [(1, "来自手机"), (2, "首条消息 10")] {
            s.apply_bridge_event(BridgeEvent::HostEvent {
                host_id: th.host_id.clone(),
                event: HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        thread_id: th.id.clone(),
                        seq: th.latest_seq + offset,
                        run_id: None,
                        created_at: "2026-12-01T10:02:00Z".into(),
                        payload: ThreadEventPayload::MessageUser {
                            text: text.into(),
                            attachments: Vec::new(),
                            skill_refs: Vec::new(),
                        },
                    },
                },
            });
            assert_eq!(
                s.pending_live_sends[0].matched_seq,
                (offset == 2).then_some(th.latest_seq + 2)
            );
        }
    }
}
