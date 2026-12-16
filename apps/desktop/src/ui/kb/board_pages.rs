//! First paint and independent column continuations. Only live boards opt in.
//! Older hosts and the existing table/card loaders keep their previous semantics.
use crate::{
    host_bridge::{
        BridgeCommand,
        kb_board::{Request, Response},
    },
    state::DesktopState,
};
use pigcode_protocol::{kb::*, rpc::ErrorCode};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

#[derive(Debug, Default, Clone)]
pub(super) struct Window {
    pub legacy: bool,
    pub due: Option<Instant>,
    pub source_count: Option<u64>,
    pub columns: HashMap<Option<String>, More>,
    keyword: String,
}
#[derive(Debug, Clone)]
pub(super) struct More {
    cursor: String,
    pub loading: bool,
    pub error: Option<String>,
    pub stale: bool,
}
impl Window {
    pub fn reset(&mut self, word: &str) {
        *self = Self {
            legacy: self.legacy,
            keyword: word.into(),
            ..Default::default()
        };
    }
    fn set_next(&mut self, key: Option<String>, cursor: Option<String>) {
        if let Some(cursor) = cursor {
            self.columns.insert(
                key,
                More {
                    cursor,
                    loading: false,
                    error: None,
                    stale: false,
                },
            );
        } else {
            self.columns.remove(&key);
        }
    }
}
impl DesktopState {
    pub(super) fn kb_board_search_changed(&mut self, id: &str) {
        if !self.live_mode {
            return;
        }
        let Some(d) = self.kb.tab_by_id_mut(id).and_then(|t| t.data_view.as_mut()) else {
            return;
        };
        if d.view.layout != KbViewLayout::Board
            || d.board.legacy
            || d.filter_text.preedit().is_some()
            || d.board.keyword == d.filter_text.text.trim()
        {
            return;
        }
        // Retire both first-page and per-column responses immediately, before debounce.
        d.query_generation = d.query_generation.wrapping_add(1);
        d.board.reset(d.filter_text.text.trim());
        d.board.due = Some(Instant::now() + Duration::from_millis(180));
        d.loading = true;
        d.result = None;
        d.query_error = None;
    }
    pub(super) fn kb_flush_board_search(&mut self, now: Instant) {
        let ids = self
            .kb
            .tabs
            .iter_mut()
            .filter_map(|tab| {
                let d = tab.data_view.as_mut()?;
                if d.board.due.is_some_and(|t| t <= now) {
                    d.board.due = None;
                    return Some(tab.id.clone());
                }
                None
            })
            .collect::<Vec<_>>();
        for id in ids {
            self.kb_data_view_requery(&id)
        }
    }
    pub(super) fn kb_request_board(&self, id: &str, cursor: Option<String>) {
        let Some(t) = self.kb.tab_by_id(id) else {
            return;
        };
        let Some(d) = t.data_view.as_ref() else {
            return;
        };
        self.send_bridge(BridgeCommand::KbBoard(Box::new(Request {
            host_id: t.host_id.clone(),
            tab_id: id.into(),
            generation: d.query_generation,
            params: KbBoardPageParams {
                kb_id: t.kb_id.clone(),
                view: KbDataView {
                    group_by: Some(d.board_group_field().to_owned()),
                    ..d.view.clone()
                },
                text: d.board.keyword.clone(),
                limit: Some(if cursor.is_some() { 200 } else { 36 }),
                cursor,
            },
        })));
    }
    pub(super) fn kb_board_more(
        &mut self,
        id: &str,
        key: &Option<String>,
        generation: u64,
        manual: bool,
    ) -> bool {
        let Some(d) = self.kb.tab_by_id_mut(id).and_then(|t| t.data_view.as_mut()) else {
            return false;
        };
        if d.loading || d.query_generation != generation || d.view.layout != KbViewLayout::Board {
            return false;
        }
        let Some(m) = d.board.columns.get_mut(key) else {
            return false;
        };
        if m.loading || (!manual && m.error.is_some()) {
            return false;
        }
        if m.stale {
            self.kb_data_view_requery(id);
            return true;
        }
        m.loading = true;
        m.error = None;
        let cursor = m.cursor.clone();
        self.kb_request_board(id, Some(cursor));
        true
    }
    pub(super) fn kb_board_receive(&mut self, r: Response) {
        let Some(t) = self
            .kb
            .tab_by_id_mut(&r.tab_id)
            .filter(|t| t.host_id == r.host_id)
        else {
            return;
        };
        let Some(d) = t.data_view.as_mut().filter(|d| {
            d.query_generation == r.generation
                && !d.board.legacy
                && d.view.layout == KbViewLayout::Board
        }) else {
            return;
        };
        if let Some(cursor) = r.cursor {
            let Some((key, state)) = d
                .board
                .columns
                .iter_mut()
                .find(|(_, m)| m.loading && m.cursor == cursor)
            else {
                return;
            };
            let key = key.clone();
            state.loading = false;
            let page = match r.result {
                Ok(p) => p,
                Err((code, message)) => {
                    state.stale = code == Some(ErrorCode::Conflict);
                    state.error = Some(message);
                    return;
                }
            };
            let Some(data) = d.result.as_mut() else {
                return;
            };
            let Some(group) = data.groups.iter_mut().find(|g| g.key == key) else {
                return;
            };
            let mut batch = page.columns;
            if page.kb_id != t.kb_id || page.total_count != data.total_count || batch.len() != 1 {
                state.error = Some("看板范围已变化，请刷新。".into());
                state.stale = true;
                return;
            }
            let next = batch.remove(0);
            let mut seen = data
                .rows
                .iter()
                .map(|r| r.note.note_key.as_str())
                .collect::<HashSet<_>>();
            let count = (group.rows.len() + next.group.rows.len()) as u64;
            if next.group.key != key
                || next.group.total_count != group.total_count
                || next.group.rows.is_empty()
                || next.next_cursor.as_ref() == Some(&cursor)
                || count > group.total_count
                || (count < group.total_count) != next.next_cursor.is_some()
                || next
                    .group
                    .rows
                    .iter()
                    .any(|r| !seen.insert(&r.note.note_key))
            {
                state.error = Some("本列有变动，请刷新。".into());
                state.stale = true;
                return;
            }
            data.rows.extend(next.group.rows.iter().cloned());
            group.rows.extend(next.group.rows);
            d.board.set_next(key, next.next_cursor);
            return;
        }
        if !d.loading {
            return;
        }
        let first = match r.result {
            Ok(p) => p,
            Err((Some(ErrorCode::MethodNotFound), _)) => {
                d.board.legacy = true;
                self.kb_request_view_page(&r.tab_id, None);
                return;
            }
            Err((_, msg)) => {
                d.loading = false;
                d.query_error = Some(msg);
                return;
            }
        };
        d.loading = false;
        let mut seen = HashSet::new();
        let mut names = HashSet::new();
        if first.kb_id != t.kb_id
            || first.total_count > first.source_count
            || first
                .columns
                .iter()
                .map(|c| c.group.total_count)
                .sum::<u64>()
                != first.total_count
            || first.columns.iter().any(|c| {
                !names.insert(&c.group.key)
                    || c.group.total_count < c.group.rows.len() as u64
                    || (c.group.total_count > c.group.rows.len() as u64) != c.next_cursor.is_some()
                    || c.group
                        .rows
                        .iter()
                        .any(|row| !seen.insert(&row.note.note_key))
            })
        {
            d.query_error = Some("看板范围或分组不完整，请重新加载。".into());
            return;
        }
        d.board.source_count = Some(first.source_count);
        let mut groups = vec![];
        let mut rows = vec![];
        for c in first.columns {
            d.board.set_next(c.group.key.clone(), c.next_cursor);
            rows.extend(c.group.rows.iter().cloned());
            groups.push(c.group);
        }
        d.result = Some(KbViewQueryResult {
            view: Some(d.view.clone()),
            columns: d.view.columns.clone(),
            total_count: first.total_count,
            groups,
            rows,
            next_cursor: None,
        });
    }
}
