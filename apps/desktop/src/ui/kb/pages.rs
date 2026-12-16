//! Background retrieval for sidebar summaries and data views. One page is
//! requested per turn so a long query never holds up the editor's save queue.
use crate::host_bridge::{BridgeCommand, KbSearchPurpose};
use crate::state::DesktopState;
use pigcode_protocol::{
    HostId,
    kb::{
        KbId, KbSearchParams, KbSearchQuery, KbSearchResult, KbViewQueryParams, KbViewQueryResult,
        KbViewRow,
    },
};
use std::collections::HashSet;

fn merge_rows(current: &mut Vec<KbViewRow>, next: Vec<KbViewRow>) {
    let mut paths: HashSet<_> = current.iter().map(|r| r.note.rel_path.clone()).collect();
    current.extend(
        next.into_iter()
            .filter(|r| paths.insert(r.note.rel_path.clone())),
    );
}

fn merge_page(current: &mut KbViewQueryResult, page: KbViewQueryResult) {
    let previous_len = current.rows.len();
    merge_rows(&mut current.rows, page.rows);
    for group in page.groups {
        if let Some(old) = current.groups.iter_mut().find(|old| old.key == group.key) {
            old.total_count = group.total_count;
            merge_rows(&mut old.rows, group.rows);
        } else {
            current.groups.push(group);
        }
    }
    current.total_count = page.total_count;
    current.next_cursor = page.next_cursor.filter(|cursor| {
        current.rows.len() > previous_len && Some(cursor) != current.next_cursor.as_ref()
    });
}

impl DesktopState {
    /// Watchers can emit hundreds of events from one rename. Preserve the
    /// individual revision checks, but share list requests per library.
    pub(super) fn kb_note_index_changed(&mut self, kb: &KbId, files: bool) {
        if !self.live_mode {
            return;
        }
        let Some(cache) = self.kb.caches.get_mut(kb) else {
            return;
        };
        cache.refresh_files |= files;
        cache.pending_refresh.get_or_insert_with(|| {
            std::time::Instant::now() + std::time::Duration::from_millis(140)
        });
    }

    pub(super) fn kb_wake_library_refresh(&self, tx: &mut rune::Tx) {
        if let Some(time) = self
            .kb
            .caches
            .values()
            .filter_map(|c| c.pending_refresh)
            .chain(self.kb.quick_switcher.due)
            .chain(
                self.kb
                    .tabs
                    .iter()
                    .filter_map(|t| t.data_view.as_ref()?.board.due),
            )
            .min()
        {
            tx.wake_after(time.saturating_duration_since(std::time::Instant::now()));
        }
    }

    pub(crate) fn kb_flush_library_refresh(&mut self) {
        let now = std::time::Instant::now();
        self.kb_flush_board_search(now);
        if self.kb.quick_switcher.due.is_some_and(|time| time <= now) {
            self.kb_trigger_quick_switcher_search();
        }
        let due = self
            .kb
            .caches
            .iter_mut()
            .filter_map(|(id, c)| {
                if c.pending_refresh.is_none_or(|at| at > now) {
                    return None;
                }
                c.pending_refresh = None;
                Some((id.clone(), std::mem::take(&mut c.refresh_files)))
            })
            .collect::<Vec<_>>();
        for (kb_id, files) in due {
            let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
                continue;
            };
            if self.kb.active_kb_id.as_ref() == Some(&kb_id) {
                self.kb_refresh_index(host_id.clone(), kb_id.clone());
                self.kb_load_task_overview(&kb_id);
                if files {
                    self.send_bridge(BridgeCommand::KbTree {
                        host_id: host_id.clone(),
                        params: pigcode_protocol::kb::KbTreeParams {
                            kb_id: kb_id.clone(),
                            folder_prefix: None,
                            include_assets: Some(true),
                        },
                    });
                    self.send_bridge(BridgeCommand::KbBookmarksList {
                        host_id: host_id.clone(),
                        kb_id: kb_id.clone(),
                    });
                    self.send_bridge(BridgeCommand::KbTrashList {
                        host_id,
                        kb_id: kb_id.clone(),
                    });
                }
            }
            self.kb_refresh_visible_views(&kb_id);
        }
    }

    pub(super) fn kb_refresh_index(&mut self, host_id: HostId, kb_id: KbId) {
        let cache = self.kb.caches.entry(kb_id.clone()).or_default();
        cache.index_generation = cache.index_generation.wrapping_add(1);
        cache.index_pages.clear();
        let generation = cache.index_generation;
        self.kb_request_index_page(host_id, kb_id, generation, None);
    }

    fn kb_request_index_page(
        &self,
        host_id: HostId,
        kb_id: KbId,
        generation: u64,
        cursor: Option<String>,
    ) {
        self.send_bridge(BridgeCommand::KbSearch {
            host_id,
            params: KbSearchParams {
                kb_id: Some(kb_id.clone()),
                kb_ids: Vec::new(),
                query: KbSearchQuery {
                    limit: Some(500),
                    include_snippets: Some(false),
                    cursor: cursor.clone(),
                    ..Default::default()
                },
            },
            purpose: KbSearchPurpose::KbIndexHydrate {
                kb_id,
                generation,
                cursor,
            },
        });
    }

    pub(super) fn kb_receive_index_page(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        generation: u64,
        cursor: Option<String>,
        result: Result<KbSearchResult, String>,
    ) {
        let Some(cache) = self
            .kb
            .caches
            .get_mut(&kb_id)
            .filter(|c| c.index_generation == generation)
        else {
            return;
        };
        let Ok(page) = result else {
            cache.index_pages.clear();
            return;
        };
        let before = cache.index_pages.len();
        for hit in page.hits {
            if hit.kb_id == kb_id {
                cache
                    .index_pages
                    .insert(hit.note.rel_path.clone(), hit.note);
            }
        }
        if let Some(next) = page.next_cursor
            && Some(&next) != cursor.as_ref()
            && cache.index_pages.len() > before
        {
            self.kb_request_index_page(host_id, kb_id, generation, Some(next));
        } else {
            // Publish the complete index in one step. Never flash an empty
            // tag list or a half-resolved link while background pages load.
            cache.note_summaries = std::mem::take(&mut cache.index_pages)
                .into_values()
                .collect();
            cache.tag_counts = super::left_pane::count_tags(&cache.note_summaries);
            self.kb_rebuild_composer_kb_mentions();
        }
    }

    pub(super) fn kb_request_view_page(&self, id: &str, cursor: Option<String>) {
        let Some(tab) = self.kb.tab_by_id(id) else {
            return;
        };
        let Some(dv) = &tab.data_view else { return };
        self.send_bridge(BridgeCommand::KbViewQuery {
            host_id: tab.host_id.clone(),
            params: KbViewQueryParams {
                kb_id: tab.kb_id.clone(),
                slug: None,
                // The search field is a local filter across titles, paths,
                // tags and values. It is never part of the saved definition.
                inline_view: Some(dv.view.clone()),
                limit: Some(500),
                cursor,
            },
            generation: dv.query_generation,
            tab_id: id.to_owned(),
        });
    }

    pub(super) fn kb_receive_view_page(
        &mut self,
        id: &str,
        generation: u64,
        cursor: Option<String>,
        result: Result<Box<KbViewQueryResult>, String>,
    ) {
        let Some(dv) = self
            .kb
            .tab_by_id_mut(id)
            .and_then(|t| t.data_view.as_mut())
            .filter(|dv| dv.query_generation == generation && dv.loading)
        else {
            return;
        };
        let page = match result {
            Ok(page) => *page,
            Err(error) => {
                dv.loading = false;
                dv.query_error = Some(error);
                return;
            }
        };
        if let Some(requested) = cursor {
            let Some(acc) = dv
                .result
                .as_mut()
                .filter(|r| r.next_cursor.as_ref() == Some(&requested))
            else {
                return;
            };
            merge_page(acc, page);
        } else {
            dv.result = Some(page);
        }
        let next = dv.result.as_ref().and_then(|r| r.next_cursor.clone());
        dv.loading = next.is_some();
        if next.is_some() {
            self.kb_request_view_page(id, next);
        }
    }
}
