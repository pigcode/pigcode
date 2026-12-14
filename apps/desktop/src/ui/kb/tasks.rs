//! Cross-note Markdown tasks. A task belongs to a note revision, never to
//! the row number on screen. Only the host can change a source checkbox.
mod view;
pub(super) use view::{ICON_TASK, build};

use crate::host_bridge::{BridgeCommand, KbReveal};
use crate::state::{DesktopState, PrimaryNav};
use pigcode_protocol::kb::{
    KbId, KbTaskItem, KbTaskListParams, KbTaskListResult, KbTaskSetCheckedParams,
    KbTaskSetCheckedResult,
};
use rune::{TextEdit, Tx};
use std::time::{Duration, Instant};

const PAGE: u32 = 40;

#[derive(Default)]
pub(super) struct TaskList {
    query: TextEdit,
    filter: Filter,
    generation: u64,
    offsets: Vec<u32>,
    page: Option<KbTaskListResult>,
    due: Option<Instant>,
    loading: bool,
    error: Option<String>,
    read_error: Option<String>,
    pub(super) pending: Option<KbTaskSetCheckedParams>,
    undo: Option<KbTaskSetCheckedParams>,
}

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
enum Filter {
    #[default]
    Open,
    Done,
    All,
}

impl Filter {
    fn checked(self) -> Option<bool> {
        match self {
            Self::Open => Some(false),
            Self::Done => Some(true),
            Self::All => None,
        }
    }
    fn total(self, page: &KbTaskListResult) -> u64 {
        match self {
            Self::Open => page.remaining,
            Self::Done => page.total.saturating_sub(page.remaining),
            Self::All => page.total,
        }
    }
}

impl TaskList {
    pub(super) fn invalidate_undo(
        &mut self,
        path: &str,
        previous: Option<&str>,
        rev: u64,
        deleted: bool,
    ) {
        if self.pending.is_none()
            && self.undo.as_ref().is_some_and(|last| {
                previous == Some(&last.rel_path)
                    || (last.rel_path == path && (deleted || last.base_revision < rev))
            })
        {
            self.undo = None;
        }
    }
    fn offset(&self) -> u32 {
        self.offsets.last().copied().unwrap_or(0)
    }
}

impl DesktopState {
    fn tasks_mut(&mut self, id: &str) -> Option<&mut TaskList> {
        self.kb.tab_by_id_mut(id)?.tasks.as_deref_mut()
    }
    pub(super) fn kb_load_task_overview(&mut self, kb_id: &KbId) {
        if !self.live_mode {
            return;
        }
        let Some(host_id) = self.kb.kb_by_id(kb_id).map(|lib| lib.host_id.clone()) else {
            return;
        };
        let c = self.kb.caches.entry(kb_id.clone()).or_default();
        c.overview_generation = c.overview_generation.wrapping_add(1);
        let generation = c.overview_generation;
        self.send_bridge(BridgeCommand::KbTaskList {
            host_id,
            tab_id: None,
            generation,
            params: KbTaskListParams {
                today: Some(chrono::Local::now().date_naive().to_string()),
                due: None,
                kb_id: kb_id.clone(),
                query: None,
                checked: Some(false),
                offset: None,
                limit: Some(16),
            },
        });
    }
    pub(super) fn kb_load_tasks(&mut self, id: &str) {
        if !self.live_mode {
            return;
        }
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(list) = tab.tasks.as_mut() else {
            return;
        };
        if list.pending.is_some() || list.query.preedit().is_some() {
            return;
        }
        list.generation = list.generation.wrapping_add(1);
        list.due = None;
        list.loading = true;
        let query = list.query.text.trim();
        let cmd = BridgeCommand::KbTaskList {
            host_id: tab.host_id.clone(),
            tab_id: Some(id.to_owned()),
            generation: list.generation,
            params: KbTaskListParams {
                today: Some(chrono::Local::now().date_naive().to_string()),
                due: None,
                kb_id: tab.kb_id.clone(),
                checked: list.filter.checked(),
                offset: Some(list.offset()),
                limit: Some(PAGE),
                query: (!query.is_empty()).then(|| query.to_owned()),
            },
        };
        self.send_bridge(cmd);
    }
    pub(super) fn kb_refresh_visible_tasks(&mut self, kb: &KbId) {
        for pane in 0..2 {
            if let Some(tab) = self.kb.pane_active_tab(pane)
                && &tab.kb_id == kb
                && tab.tasks.as_ref().is_some_and(|list| list.due.is_none())
            {
                let id = tab.id.clone();
                self.kb_load_tasks(&id);
            }
        }
    }
    pub(super) fn kb_poll_tasks(&mut self, tx: &mut Tx) {
        if self.nav != PrimaryNav::KnowledgeBase {
            return;
        }
        for pane in 0..2 {
            let Some(tab) = self.kb.pane_active_tab(pane) else {
                continue;
            };
            let Some(list) = tab.tasks.as_deref() else {
                continue;
            };
            if let Some(due) = list.due
                && list.pending.is_none()
                && list.query.preedit().is_none()
            {
                let delay = due.saturating_duration_since(Instant::now());
                if delay.is_zero() {
                    let id = tab.id.clone();
                    self.kb_load_tasks(&id);
                } else {
                    tx.wake_after(delay);
                }
            }
        }
    }
    pub(super) fn kb_tasks_loaded(
        &mut self,
        tab_id: Option<&str>,
        kb_id: &KbId,
        generation: u64,
        result: Result<Box<KbTaskListResult>, String>,
    ) {
        let Some(id) = tab_id else {
            if let Some(cache) = self.kb.caches.get_mut(kb_id)
                && cache.overview_generation == generation
            {
                cache.task_overview = result
                    .ok()
                    .filter(|page| &page.kb_id == kb_id)
                    .map(|page| *page);
            }
            return;
        };
        let Some(tab) = self.kb.tab_by_id_mut(id).filter(|t| &t.kb_id == kb_id) else {
            return;
        };
        let Some(list) = tab.tasks.as_mut().filter(|l| l.generation == generation) else {
            return;
        };
        list.loading = false;
        list.read_error = None;
        match result {
            Ok(page) if &page.kb_id == kb_id => {
                if page.items.is_empty() && list.offsets.pop().is_some() {
                    self.kb_load_tasks(id);
                } else {
                    list.page = Some(*page);
                }
            }
            Err(error) => {
                list.read_error = Some(format!("待办读取失败 · {error}"));
            }
            _ => list.read_error = Some("知识库已切换，请刷新".into()),
        }
    }
    fn kb_task_query_changed(&mut self, pane: usize, id: &str, tx: &mut Tx) {
        if let Some(list) = self.tasks_mut(id) {
            list.offsets.clear();
            list.error = None;
            list.generation = list.generation.wrapping_add(1);
            list.loading = true;
            let debounce = Duration::from_millis(145);
            list.due = Some(Instant::now() + debounce);
            tx.wake_after(debounce);
            tx.scroll_to_instant(view::scroll_key(pane, id), 0., 0.);
        }
    }
    fn kb_set_task_status(&mut self, id: &str, params: KbTaskSetCheckedParams) {
        let Some(tab) = self.kb.tab_by_id(id).filter(|t| t.kb_id == params.kb_id) else {
            return;
        };
        let host = tab.host_id.clone();
        let blocked = self.kb.tabs.iter().any(|t| {
            t.host_id == host
                && t.kb_id == params.kb_id
                && ((t.rel_path == params.rel_path
                    && (t.has_pending_changes() || t.source_missing || t.inline_title_focused))
                    || t.tasks
                        .as_ref()
                        .and_then(|l| l.pending.as_ref())
                        .is_some_and(|p| p.rel_path == params.rel_path))
        });
        let Some(list) = self.tasks_mut(id) else {
            return;
        };
        if list.pending.is_some() {
            return;
        }
        if blocked {
            list.error = Some("来源笔记有尚未保存的更改，请先保存再勾选。".into());
            return;
        }
        list.pending = Some(params.clone());
        list.error = None;
        self.send_bridge(BridgeCommand::KbTaskSet {
            host_id: host,
            tab_id: id.to_owned(),
            params,
        });
    }

    pub(super) fn kb_task_saved(
        &mut self,
        id: &str,
        params: KbTaskSetCheckedParams,
        result: Result<KbTaskSetCheckedResult, String>,
    ) {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(list) = tab
            .tasks
            .as_mut()
            .filter(|l| l.pending.as_ref() == Some(&params))
        else {
            return;
        };
        list.pending = None;
        let close = tab.close_after_ack.take();
        let kb = tab.kb_id.clone();
        let Ok(saved) = result else {
            list.error = Some(result.unwrap_err());
            list.undo = None;
            self.kb.pending_exit = None;
            self.kb_load_tasks(id);
            return;
        };
        let undoing = list.undo.as_ref() == Some(&params);
        list.undo = (!undoing).then_some(KbTaskSetCheckedParams {
            checked: !params.checked,
            base_revision: saved.revision,
            expected_sha256: saved.content_sha256,
            ..params
        });
        self.kb_load_task_overview(&kb);
        if let Some(p) = close {
            self.kb_close_tab(p, id);
        } else {
            self.kb_load_tasks(id);
        }
    }

    pub(super) fn kb_open_task_source(
        &mut self,
        kb_id: &KbId,
        entry: &KbTaskItem,
        pane: usize,
        beside: bool,
    ) {
        let Some(host) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let dest = self.kb_destination(pane, beside);
        self.kb_open_at(
            host,
            kb_id.clone(),
            entry.rel_path.clone(),
            dest,
            false,
            Some(KbReveal::Task {
                block_index: entry.block_index,
                content_sha256: entry.content_sha256.clone(),
            }),
        );
    }
}
