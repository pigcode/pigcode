//! Search the destination project's libraries as the composer changes.
//! Recent metadata remains a fast fallback for empty input and offline use.
use crate::{
    composer::{KbMentionKind, KbMentionRef, TriggerKind},
    host_bridge::{BridgeCommand, KbSearchPurpose},
    state::DesktopState,
};
use pigcode_protocol::{
    HostId, KbMentionScope, KbSearchParams, KbSearchQuery, KbSearchResult, ProjectId,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Lookup {
    generation: u64,
    current: Option<Request>,
    due: Option<Instant>,
    next: Option<String>,
    loading: bool,
    failed: bool,
}

#[derive(PartialEq)]
struct Request {
    input: String,
    host: HostId,
    params: KbSearchParams,
}

impl DesktopState {
    pub(crate) fn kb_open_mention(&mut self, reference: &KbMentionRef) {
        if !self.kb_feature_enabled() {
            return;
        }
        let Some(kb) = self.kb.kbs.iter().find(|kb| {
            kb.host_id.0 == reference.host_id
                && kb.id.0 == reference.kb_id
                && self.kb_visible_to_composer(kb)
        }) else {
            self.show_toast("当前项目已无法读取这份引用，请重新选择。");
            return;
        };
        let (host, kb) = (kb.host_id.clone(), kb.id.clone());
        self.open_kb_workspace();
        if reference.kind != KbMentionKind::Note {
            return;
        }
        let reveal =
            reference
                .anchor
                .as_ref()
                .map(|anchor| crate::host_bridge::KbReveal::Passage {
                    note_key: reference.note_key.clone().unwrap_or_default(),
                    content_sha256: reference.content_sha256.clone().unwrap_or_default(),
                    target: crate::host_bridge::KbPassageTarget::Anchor(anchor.clone()),
                });
        self.kb_open_at(
            host,
            kb,
            reference.target.clone(),
            self.kb.active_pane,
            false,
            reveal,
        );
    }

    fn kb_mention_request(&self) -> Option<Request> {
        if !self.live_mode || !self.kb_feature_enabled() || self.composer.edit.preedit().is_some() {
            return None;
        }
        let trigger = self.composer.active_trigger()?;
        if trigger.kind != TriggerKind::Mention || trigger.query.is_empty() {
            return None;
        }
        let input = trigger.query.to_lowercase();
        if ["tag:", "kb:", "folder:", "type:"]
            .iter()
            .any(|p| input.starts_with(p))
        {
            return None;
        }
        let text = input
            .strip_prefix("note:")
            .unwrap_or(&input)
            .trim()
            .trim_matches(['"', '\'', '“', '”', '‘', '’']);
        let text = if let Some((path, anchor)) = text.split_once('#') {
            format!("{path} {}", anchor.trim_start_matches('^'))
        } else {
            text.to_owned()
        };
        if text.is_empty() {
            return None;
        }
        let mut libraries = self
            .kb
            .kbs
            .iter()
            .filter(|k| self.kb_visible_to_composer(k));
        let first = libraries.next()?;
        let host = first.host_id.clone();
        let kb_ids = std::iter::once(first.id.clone())
            .chain(libraries.map(|k| k.id.clone()))
            .collect();
        let scope = KbMentionScope {
            host_id: host.clone(),
            project_id: self
                .active_composer_project_id()
                .filter(|p| !p.is_empty())
                .map(ProjectId),
        };
        let params = KbSearchParams {
            kb_ids,
            query: KbSearchQuery {
                text: Some(text),
                match_all: Some(true),
                mention_scope: Some(scope),
                limit: Some(18),
                ..Default::default()
            },
            ..Default::default()
        };
        Some(Request {
            input,
            host,
            params,
        })
    }

    pub(super) fn kb_invalidate_mentions(&mut self) {
        self.composer.queried_kb_mentions = None;
        let lookup = &mut self.kb.mention_lookup;
        lookup.generation = lookup.generation.wrapping_add(1);
        lookup.current = None;
        lookup.due = None;
        lookup.loading = false;
        lookup.failed = false;
        lookup.next = None;
    }

    pub(super) fn kb_recheck_mention_scope(&mut self) {
        if self.kb.mention_lookup.current.is_some()
            && self.kb.mention_lookup.current != self.kb_mention_request()
        {
            self.kb_invalidate_mentions();
        }
    }

    pub(super) fn kb_poll_mentions(&mut self, tx: &mut rune::Tx, now: Instant) -> bool {
        let request = self.kb_mention_request();
        if self.kb.mention_lookup.current != request {
            self.kb_invalidate_mentions();
            if let Some(request) = request {
                self.kb.mention_lookup.current = Some(request);
                self.kb.mention_lookup.due = Some(now + Duration::from_millis(130));
                tx.wake_after(Duration::from_millis(130));
            }
            return true;
        }
        let lookup = &mut self.kb.mention_lookup;
        if let Some(due) = lookup.due {
            if due > now {
                tx.wake_after(due - now);
            } else {
                lookup.due = None;
                self.kb_load_mention_page();
                return true;
            }
        }
        false
    }

    pub(crate) fn kb_mention_status(&self, query: &str) -> Option<(&'static str, bool)> {
        let lookup = &self.kb.mention_lookup;
        let request = lookup
            .current
            .as_ref()
            .filter(|r| r.input == query.to_lowercase())?;
        let explicit = request.input.starts_with("note:");
        if lookup.due.is_some() || lookup.loading {
            return explicit.then_some(("正在搜索项目可用的笔记…", false));
        }
        if lookup.failed {
            return explicit.then_some(("搜索未完成，点此重试", true));
        }
        if lookup.next.is_some() {
            return Some(("加载更多笔记", true));
        }
        if explicit
            && self
                .composer
                .queried_kb_mentions
                .as_ref()
                .is_some_and(|(_, list)| list.is_empty())
        {
            return Some(("没有匹配的可见笔记，请调整关键词或路径", false));
        }
        None
    }

    pub(crate) fn kb_load_mention_page(&mut self) {
        let lookup = &mut self.kb.mention_lookup;
        let Some(request) = &lookup.current else {
            return;
        };
        if lookup.loading {
            return;
        }
        lookup.loading = true;
        lookup.failed = false;
        lookup.generation = lookup.generation.wrapping_add(1);
        let mut params = request.params.clone();
        params.query.cursor = lookup.next.clone();
        let command = BridgeCommand::KbSearch {
            host_id: request.host.clone(),
            params,
            purpose: KbSearchPurpose::Mention {
                generation: lookup.generation,
            },
        };
        self.send_bridge(command);
    }

    pub(super) fn kb_receive_mentions(
        &mut self,
        host: HostId,
        generation: u64,
        result: Result<KbSearchResult, String>,
    ) {
        let lookup = &self.kb.mention_lookup;
        if lookup.generation != generation || lookup.current != self.kb_mention_request() {
            return;
        }
        let Some(request) = lookup.current.as_ref().filter(|r| r.host == host) else {
            return;
        };
        let input = request.input.clone();
        let Ok(page) = result else {
            self.kb.mention_lookup.loading = false;
            self.kb.mention_lookup.failed = true;
            return;
        };
        let host_name = self
            .host_meta(&host.0)
            .map_or(host.0.as_str(), |h| h.name.as_str());
        let mut hits = Vec::new();

        for hit in page.hits {
            let Some(kb) =
                self.kb.kbs.iter().find(|k| {
                    k.host_id == host && k.id == hit.kb_id && self.kb_visible_to_composer(k)
                })
            else {
                continue;
            };
            if hit.via_graph() {
                continue;
            }
            let note = &hit.note;
            let path = format!("{} · {} · {}", host_name, kb.name, note.rel_path);
            let base = KbMentionRef {
                host_id: host.0.clone(),
                kb_id: kb.id.0.clone(),
                kb_name: kb.name.clone(),
                kind: KbMentionKind::Note,
                id: format!("note:{}:{}", kb.id.0, note.rel_path),
                note_key: Some(note.note_key.clone()),
                content_sha256: note.content_sha256.clone(),
                anchor: None,
                target: note.rel_path.clone(),
                display_label: note.title.clone(),
                description: path.clone(),
            };
            let first = hits.len();
            hits.push(base.clone());
            if let Some(passage) = hit.passage
                && let Some(anchor) = hit.matched_anchor
            {
                let crumb = passage.headings.join(" / ");
                let label = if crumb.is_empty() {
                    "命中段落".to_owned()
                } else {
                    crumb
                };
                let detail = hit.snippet.as_deref().unwrap_or_default();
                let block = KbMentionRef {
                    anchor: Some(anchor),
                    id: format!("{}:block:{}", base.id, passage.block_index),
                    display_label: format!("{} · {label}", note.title),
                    description: format!("{path} · {detail}"),
                    ..base.clone()
                };
                if !hit
                    .matched_fields
                    .iter()
                    .any(|f| f == "title" || f == "path" || f == "aliases")
                {
                    hits.insert(first, block);
                } else {
                    hits.push(block);
                }
                if let Some(section) = passage.section_anchor {
                    hits.push(KbMentionRef {
                        id: format!("{}:section:{section}", base.id),
                        display_label: format!("{} · {label}", note.title),
                        anchor: Some(section),
                        ..base.clone()
                    });
                }
            }
        }
        let lookup = &mut self.kb.mention_lookup;
        lookup.loading = false;
        if lookup.next.is_some()
            && let Some((_, existing)) = &mut self.composer.queried_kb_mentions
        {
            let mut ids = existing
                .iter()
                .map(|r| r.id.clone())
                .collect::<std::collections::HashSet<_>>();
            existing.extend(hits.into_iter().filter(|r| ids.insert(r.id.clone())));
        } else {
            self.composer.queried_kb_mentions = Some((input, hits));
            self.composer.popup_active = 0;
        }
        lookup.next = page.next_cursor.filter(|c| Some(c) != lookup.next.as_ref());
    }
}
