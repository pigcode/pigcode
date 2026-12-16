//! Per-profile workspace memory. Reopen and restart share the same read-only
//! path. No Markdown, draft, query text or unsaved cell is serialized here.
mod compare;
mod page;

use self::page::SavedTab;
use super::state::{
    KB_LEFT_MAX_W, KB_LEFT_MIN_W, KB_RIGHT_MAX_W, KB_RIGHT_MIN_W, KbDataCache, KbInspectorTab,
    KbSplitMode, KbTabKind, KbTabState, KbWorkspaceState,
};
use crate::host_bridge::{BridgeCommand, KbPageContent, KbPageRead};
use crate::state::{DesktopState, PrimaryNav};
use pigcode_protocol::{HostId, kb::KbId};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_CLOSED: usize = 20;
const CHECKPOINT_SECONDS: f64 = 1.25;
const LAYOUT_WAKE: rune::WakeKey = rune::WakeKey::new(u64::from_be_bytes(*b"kbLayout"));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WorkspacePrefs {
    Disabled,
    V1(Box<Workspace>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Workspace {
    library: Option<(HostId, KbId)>,
    left: bool,
    left_width: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tools_height: Option<u16>,
    inspector: bool,
    right_width: u16,
    inspector_tab: KbInspectorTab,
    // Keep the original field for older clients. Absence of an inactive
    // tree means "use defaults", not "collapse every root".
    expanded: Arc<[String]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    other_trees: Vec<LibraryTree>,
    bookmarks: bool,
    views: bool,
    tags: bool,
    split: KbSplitMode,
    focused: usize,
    active: [Option<usize>; 2],
    tabs: [Vec<SavedTab>; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LibraryTree {
    host: HostId,
    library: KbId,
    expanded: Arc<[String]>,
}

fn folder_paths(cache: &KbDataCache) -> Arc<[String]> {
    Arc::clone(cache.folder_snapshot.get_or_init(|| {
        let mut paths = Vec::from_iter(cache.expanded_folders.iter().cloned());
        paths.sort_unstable();
        paths.into()
    }))
}

impl Workspace {
    fn capture(kb: &KbWorkspaceState) -> Self {
        let expanded = kb
            .active_kb_id
            .as_ref()
            .and_then(|id| kb.caches.get(id))
            .map(folder_paths)
            .unwrap_or_default();
        // A library can have a populated index without ever having shown
        // its tree. Only carry choices the user actually made or restored.
        let other_trees = kb
            .kbs
            .iter()
            .filter(|lib| Some(&lib.id) != kb.active_kb_id.as_ref())
            .filter_map(|lib| {
                let cache = kb.caches.get(&lib.id)?;
                cache.explicit_folders.then(|| LibraryTree {
                    host: lib.host_id.clone(),
                    library: lib.id.clone(),
                    expanded: folder_paths(cache),
                })
            })
            .collect();
        Self {
            library: kb.active_kb().map(|k| (k.host_id.clone(), k.id.clone())),
            left: kb.left_open,
            left_width: kb.left_width.round() as u16,
            tools_height: kb.library_split.preferred,
            inspector: kb.inspector.open,
            right_width: kb.inspector.width.round() as u16,
            inspector_tab: kb.inspector.tab,
            bookmarks: kb.sidebar_bookmarks_open,
            views: kb.sidebar_views_open,
            tags: kb.sidebar_tags_open,
            expanded,
            other_trees,
            split: kb.split_mode,
            focused: kb.active_pane,
            active: kb.panes.each_ref().map(|group| {
                group
                    .tab_ids
                    .iter()
                    .position(|id| Some(id) == group.active_tab_id.as_ref())
            }),
            tabs: kb.panes.each_ref().map(|group| {
                group
                    .tab_ids
                    .iter()
                    .filter_map(|id| kb.tab_by_id(id).map(SavedTab::capture))
                    .collect()
            }),
        }
    }

    fn apply_panels(&self, kb: &mut KbWorkspaceState) {
        kb.left_open = self.left;
        kb.library_split.preferred = self.tools_height;
        kb.left_width = f32::from(self.left_width).clamp(KB_LEFT_MIN_W, KB_LEFT_MAX_W);
        kb.inspector.open = self.inspector;
        kb.inspector.width = f32::from(self.right_width).clamp(KB_RIGHT_MIN_W, KB_RIGHT_MAX_W);
        kb.inspector.tab = self.inspector_tab;
        kb.sidebar_bookmarks_open = self.bookmarks;
        kb.sidebar_views_open = self.views;
        kb.sidebar_tags_open = self.tags;
        let active = self
            .library
            .iter()
            .map(|(host, id)| (host, id, &self.expanded));
        let others = self
            .other_trees
            .iter()
            .map(|tree| (&tree.host, &tree.library, &tree.expanded));
        for (host, id, expanded) in others.chain(active) {
            if kb.kb_by_id(id).is_none_or(|k| &k.host_id != host) {
                continue;
            }
            let cache = kb.caches.entry(id.clone()).or_default();
            cache.explicit_folders = true;
            cache.expanded_folders = expanded.iter().cloned().collect();
            cache.expansion_changed();
        }
    }
}

struct Location {
    pane: usize,
    index: usize,
    tab: SavedTab,
}
struct Closed {
    location: Location,
    split: KbSplitMode,
}

#[derive(Default)]
pub(super) struct Session {
    disabled: bool,
    started: bool,
    last: Option<Workspace>,
    checkpoint: Option<f64>,
    write_seq: u64,
    pending_write: Option<Instant>,
    closed: VecDeque<Closed>,
    next_ticket: u64,
    comparison: Option<compare::Comparison>,
    load: Option<Load>,
}

// Loading is transactional. Only attach complete, still relevant tabs. In
// particular a delayed reply cannot replace a note the user just opened.
struct Load {
    boot: bool,
    split: KbSplitMode,
    queued: VecDeque<Location>,
    waiting: HashMap<u64, Location>,
    ready: Vec<(Location, Option<KbPageContent>)>,
    missing: usize,
}

impl Session {
    #[cfg(test)]
    pub(super) fn comparing(&self) -> bool {
        self.comparison.is_some()
    }
    fn ticket(&mut self) -> u64 {
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.next_ticket
    }

    pub(super) fn load(&mut self, prefs: WorkspacePrefs) {
        if self.started {
            return;
        }
        match prefs {
            WorkspacePrefs::Disabled => self.disabled = true,
            WorkspacePrefs::V1(layout) => self.last = Some(*layout),
        }
    }
    pub(super) fn restoring(&self) -> bool {
        self.load.as_ref().is_some_and(|load| load.boot)
    }

    pub(super) fn cancel_restore(&mut self) {
        if self.restoring() {
            self.load = None;
        }
    }

    pub(super) fn enabled(&self) -> bool {
        !self.disabled
    }
    pub(super) fn can_reopen(&self) -> bool {
        !self.closed.is_empty() && self.load.is_none()
    }
    pub(super) fn forget_library(&mut self, kb: &KbId) {
        self.closed.retain(|c| &c.location.tab.library != kb);
    }
    pub(super) fn forget_view(&mut self, kb: &KbId, slug: &str) {
        self.closed
            .retain(|c| !c.location.tab.matches_view(kb, slug));
    }
    pub(super) fn forget_note(&mut self, kb: &KbId, path: &str) {
        self.closed
            .retain(|c| !c.location.tab.matches_note(kb, path));
    }
}

impl KbWorkspaceState {
    pub(super) fn remember_closed(&mut self, pane: usize, id: &str) {
        let Some(index) = self.panes[pane].tab_ids.iter().position(|tid| tid == id) else {
            return;
        };
        let Some(tab) = self.tab_by_id(id).map(SavedTab::capture) else {
            return;
        };
        self.session.closed.push_front(Closed {
            location: Location { pane, index, tab },
            split: self.split_mode,
        });
        self.session.closed.truncate(MAX_CLOSED);
    }
}

impl DesktopState {
    pub(super) fn kb_toggle_remember(&mut self) {
        self.kb.left_more_menu_open = false;
        let session = &mut self.kb.session;
        session.disabled = !session.disabled;
        if session.disabled {
            session.last = None;
            session.cancel_restore();
            self.kb_write_layout(WorkspacePrefs::Disabled);
            self.show_toast("已关闭工作区记忆，下次从知识库首页开始");
        } else {
            session.started = true;
            self.kb_save_workspace();
            self.show_toast("下次打开知识库时将恢复标签页和布局");
        }
    }

    pub(super) fn kb_save_workspace(&mut self) {
        if !self.live_mode
            || !self.kb.session.started
            || self.kb.session.disabled
            || self.kb.session.load.is_some()
            || self.kb.registry_error.is_some()
            || self.kb.active_splitter.is_some()
            || self.kb.library_split.drag_start.is_some()
            || self.kb.split.tab_drag.is_some()
        {
            return;
        }
        let workspace = Workspace::capture(&self.kb);
        if self.kb.session.last.as_ref() == Some(&workspace) {
            return;
        }
        self.kb.session.last = Some(workspace.clone());
        self.kb_write_layout(WorkspacePrefs::V1(Box::new(workspace)));
    }

    fn kb_write_layout(&mut self, prefs: WorkspacePrefs) {
        if !self.live_mode {
            return;
        }
        self.kb.session.write_seq += 1;
        self.kb.session.pending_write = Some(Instant::now());
        self.send_bridge(BridgeCommand::SaveKbWorkspace {
            seq: self.kb.session.write_seq,
            prefs: Box::new(prefs),
        });
    }

    pub(super) fn kb_workspace_saved(&mut self, seq: u64, saved: bool) {
        if seq != self.kb.session.write_seq {
            return;
        }
        self.kb.session.pending_write = None;
        if !saved {
            self.show_toast("未能保存知识库工作区布局，笔记保存状态可在标签栏查看");
        }
    }

    /// A native macOS Quit can terminate the process before Drop runs.
    /// Wait only for the last layout write, with a short fail-open timeout.
    /// Note saves are protected by their own, stricter exit checks.
    pub(super) fn kb_await_layout(&mut self, tx: &mut rune::Tx) -> bool {
        self.kb_save_workspace();
        if self
            .kb
            .session
            .pending_write
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            tx.wake_after(Duration::from_millis(60));
            return true;
        }
        false
    }

    /// A host reply or an accessibility action can change the layout without
    /// a keyboard or pointer event. Sample it on one trailing poll. Keeping
    /// the original deadline also bounds the delay during continuous edits.
    pub(super) fn kb_schedule_workspace(&mut self, tx: &mut rune::Tx) {
        let session = &mut self.kb.session;
        if !self.live_mode || !session.started || session.disabled {
            if session.checkpoint.take().is_some() {
                tx.cancel_wake(LAYOUT_WAKE);
            }
            return;
        }
        match session.checkpoint {
            Some(due) if tx.clock() >= due => {
                session.checkpoint = None;
                self.kb_save_workspace();
            }
            Some(due) => tx.wake_at_key(LAYOUT_WAKE, due),
            None if self.nav == PrimaryNav::KnowledgeBase => {
                let due = tx.clock() + CHECKPOINT_SECONDS;
                session.checkpoint = Some(due);
                tx.wake_at_key(LAYOUT_WAKE, due);
            }
            None => {}
        }
    }

    pub(crate) fn kb_poll_workspace(&mut self) -> bool {
        if !self.live_mode
            || self.nav != PrimaryNav::KnowledgeBase
            || !self.kb_feature_enabled()
            || self.kb.session.disabled
            || !self.kb.registry_loaded
            || self.kb.registry_error.is_some()
        {
            return false;
        }
        if !self.kb.session.started {
            self.kb.session.started = true;
            if self.kb.tabs.is_empty()
                && let Some(workspace) = self.kb.session.last.clone()
            {
                workspace.apply_panels(&mut self.kb);
                if let Some((host, id)) = &workspace.library
                    && self.kb.kb_by_id(id).is_some_and(|kb| &kb.host_id == host)
                    && self.kb.active_kb_id.as_ref() != Some(id)
                {
                    self.kb_select_active(id.clone());
                }
                let locations = workspace
                    .tabs
                    .into_iter()
                    .enumerate()
                    .flat_map(|(pane, group)| {
                        group
                            .into_iter()
                            .enumerate()
                            .map(move |(index, tab)| Location { pane, index, tab })
                    });
                self.kb_read_locations(true, workspace.split, locations);
                return true;
            }
        }
        false
    }

    pub(crate) fn kb_reopen_closed(&mut self) {
        self.kb.pane_more_menu_open = None;
        if self.kb.session.load.is_some() {
            return;
        }
        let Some(last) = self.kb.session.closed.pop_front() else {
            self.show_toast("没有可重开的标签页");
            return;
        };
        self.kb_read_locations(false, last.split, [last.location]);
    }

    fn kb_read_locations(
        &mut self,
        boot: bool,
        split: KbSplitMode,
        locations: impl IntoIterator<Item = Location>,
    ) {
        self.kb_continue_load(Load {
            boot,
            split,
            queued: locations.into_iter().collect(),
            waiting: HashMap::new(),
            ready: Vec::new(),
            missing: 0,
        });
    }

    fn kb_continue_load(&mut self, mut load: Load) {
        // Give edits, saves and user navigation an opportunity to run
        // between reads, including when reopening many large notes.
        while load.waiting.len() < 2
            && let Some(location) = load.queued.pop_front()
        {
            if !location.tab.available(&self.kb) {
                load.missing += 1;
                continue;
            }
            if let Some(target) = location.tab.read() {
                if !self.live_mode {
                    load.missing += 1;
                    continue;
                }
                let ticket = self.kb.session.ticket();
                self.send_bridge(BridgeCommand::KbReadPage {
                    ticket,
                    host_id: location.tab.host.clone(),
                    kb_id: location.tab.library.clone(),
                    target,
                });
                load.waiting.insert(ticket, location);
            } else {
                load.ready.push((location, None));
            }
        }
        if load.waiting.is_empty() {
            self.kb_finish_load(load);
        } else {
            self.kb.session.load = Some(load);
        }
    }

    pub(super) fn kb_page_loaded(&mut self, ticket: u64, content: Option<KbPageContent>) {
        if self
            .kb
            .session
            .comparison
            .as_ref()
            .is_some_and(|r| r.receives(ticket))
        {
            self.kb_comparison_loaded(content);
            return;
        }
        let Some(load) = self.kb.session.load.as_mut() else {
            return;
        };
        let Some(location) = load.waiting.remove(&ticket) else {
            return;
        };
        if content.is_some() {
            load.ready.push((location, content));
        } else {
            load.missing += 1;
        }
        if let Some(load) = self.kb.session.load.take() {
            self.kb_continue_load(load);
        }
    }

    fn kb_finish_load(&mut self, mut load: Load) {
        if load.boot && !self.kb.tabs.is_empty() {
            return;
        }
        let mut start = Vec::new();
        let mut libraries = HashSet::new();
        let mut reopen = None;
        load.ready.sort_by_key(|(loc, _)| (loc.pane, loc.index));
        for (location, content) in load.ready {
            let Location { pane, index, tab } = location;
            let Some(tab) = tab.build(self, content) else {
                load.missing += 1;
                continue;
            };
            let id = tab.id.clone();
            if !load.boot
                && let Some(existing) = self.kb.panes[pane]
                    .tab_ids
                    .iter()
                    .find(|tid| {
                        self.kb.tab_by_id(tid).is_some_and(|other| {
                            other.host_id == tab.host_id
                                && other.kb_id == tab.kb_id
                                && other.kind == tab.kind
                                && other.note_key == tab.note_key
                        })
                    })
                    .cloned()
            {
                // A user may already have the same file open with newer edits.
                self.kb_select_tab(pane, &existing);
                return;
            }
            let group = &mut self.kb.panes[pane];
            if load.boot {
                group.tab_ids.push(id.clone());
                if self
                    .kb
                    .session
                    .last
                    .as_ref()
                    .is_some_and(|w| w.active[pane] == Some(index))
                {
                    group.active_tab_id = Some(id.clone());
                }
            } else {
                group
                    .tab_ids
                    .insert(index.min(group.tab_ids.len()), id.clone());
                reopen = Some((pane, id.clone()));
            }
            libraries.insert(tab.kb_id.clone());
            start.push((id, tab.kind.clone()));
            self.kb.tabs.push(tab);
        }

        if load.boot {
            self.kb_restore_groups(load.split);
        } else if let Some((pane, id)) = reopen {
            if pane == 1 && self.kb.split_mode == KbSplitMode::Single {
                self.kb.split_mode = load.split;
            }
            self.kb.split.zoomed = false;
            self.kb_sort_pinned(pane);
            self.kb_select_tab(pane, &id);
            if let Some(note) = self.kb.tab_by_id_mut(&id)
                && note.kind == KbTabKind::Note
            {
                note.editor.resume_typing = true;
            }
        }
        for library in libraries {
            if self.kb.active_kb_id.as_ref() != Some(&library) {
                self.kb_refresh_kb_contents(&library);
            }
        }
        for (id, kind) in start {
            match kind {
                KbTabKind::Note => self.kb_ensure_tab_embeds_loaded(&id),
                KbTabKind::GlobalGraph | KbTabKind::LinkCheck => self.kb_reload_global_graph(&id),
                KbTabKind::Tasks if load.boot => self.kb_load_tasks(&id),
                KbTabKind::DataView { .. } if load.boot => self.kb_data_view_requery(&id),
                _ => {}
            }
        }
        if load.missing != 0 {
            self.show_toast(if load.boot {
                format!("有 {} 个标签页暂时无法读取，已跳过", load.missing)
            } else {
                "无法重开，文件或知识库已不可用".into()
            });
        }
    }

    fn kb_restore_groups(&mut self, split: KbSplitMode) {
        let Some(layout) = &self.kb.session.last else {
            return;
        };
        for (pane, group) in self.kb.panes.iter_mut().enumerate() {
            if layout.active[pane].is_some() && group.active_tab_id.is_none() {
                group.active_tab_id = group.tab_ids.first().cloned();
            }
        }
        let mut focus = layout.focused.min(1);
        if self.kb.panes[focus].tab_ids.is_empty() && !self.kb.panes[1 - focus].tab_ids.is_empty() {
            focus = 1 - focus;
        }
        if self.kb.panes[0].tab_ids.is_empty() && !self.kb.panes[1].tab_ids.is_empty() {
            self.kb.panes.swap(0, 1);
            focus = 0;
        }
        self.kb.active_pane = focus;
        self.kb.split_mode = if self.kb.panes[1].tab_ids.is_empty() {
            KbSplitMode::Single
        } else if split == KbSplitMode::Single {
            KbSplitMode::Horizontal
        } else {
            split
        };
        for pane in 0..2 {
            self.kb.merge_duplicate_tabs(pane);
            self.kb_sort_pinned(pane);
        }
        self.kb_sync_focused_library();
        self.kb_refresh_inspector_for_focused();
    }
}

#[test]
fn repeated_checkpoints_share_sorted_folder_paths_until_expansion_changes() {
    let mut cache = KbDataCache::default();
    cache
        .expanded_folders
        .extend((0..10_000).map(|i| format!("项目/{i}")));
    let first = folder_paths(&cache);
    cache.invalidate_tree_rows();
    let again = folder_paths(&cache);
    assert_eq!(first.as_ptr(), again.as_ptr());
    cache.expanded_folders.remove("项目/100");
    cache.expansion_changed();
    let next = folder_paths(&cache);
    assert_ne!(first.as_ptr(), next.as_ptr());
    assert!(first.len() == 10000 && next.len() == 9999);
    assert!(next.windows(2).all(|a| a[0] < a[1]));
}
