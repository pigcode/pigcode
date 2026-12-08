//! Complete UI & cache state for the Desktop first-class 「知识库」 (`PrimaryNav::KnowledgeBase`)
//! workspace: multi-host KB registry, multi-tab + split panes, Live Preview editors, optimistic
//! concurrency & conflict resolution, frontmatter properties, right inspector, flat hairline KB
//! settings, and `⌘O` Quick Switcher.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use pigcode_kb::{
    BlockId, BlockKind, BlockProjection, CalloutFold, DocPos, DocSelection, DocumentBuffer,
    ViewMode, clamp_to_char_boundary,
};
use pigcode_protocol::HostId;
use pigcode_protocol::kb::{
    KbAgentPolicy, KbAnchor, KbAssetStrategy, KbBacklinkItem, KbBookmarkItem, KbConflictDetail,
    KbHistoryDiffResult, KbId, KbNoteDetail, KbNoteSummary, KbNoteType, KbOutlinkItem,
    KbPropertyDiagnostic, KbSearchHit, KbSnapshotSummary, KbSummary, KbTemplateSummary,
    KbTrashItem, KbTreeNode,
};
use rune::{Image, PointerPress, TextEdit};
use serde_json::Value;

/// Extracts the canonical note title from its relative path (Obsidian filename-as-title model),
/// sharing `pigcode_kb::stem_of_rel_path` as the single source of truth.
#[must_use]
pub fn filename_stem_from_rel_path(rel_path: &str) -> String {
    pigcode_kb::stem_of_rel_path(rel_path).to_owned()
}

/// Returns `true` for internal system YAML frontmatter keys that must NOT count toward user
/// properties or surface noise on plain notes.
#[must_use]
pub fn is_internal_kb_property(key: &str) -> bool {
    pigcode_kb::is_internal_frontmatter_key(key)
}

/// Autosave debounce interval after typing stops (500ms per RFC §5.3).
pub const KB_AUTOSAVE_DEBOUNCE_MS: u64 = 500;

/// Default left pane width inside the KB workspace.
pub const KB_LEFT_DEFAULT_W: f32 = 256.0;
pub const KB_LEFT_MIN_W: f32 = 200.0;
pub const KB_LEFT_MAX_W: f32 = 380.0;

/// Default right inspector width inside the KB workspace.
pub const KB_RIGHT_DEFAULT_W: f32 = 296.0;
pub const KB_RIGHT_MIN_W: f32 = 232.0;
pub const KB_RIGHT_MAX_W: f32 = 440.0;

/// Right-click context menu anchored at pointer position for the Obsidian-style file tree.
#[derive(Debug, Clone)]
pub enum KbTreeContextMenu {
    Folder {
        rel_path: String,
        point: PointerPress,
    },
    Note {
        kb_id: KbId,
        rel_path: String,
        title: String,
        point: PointerPress,
    },
}

/// Sub-tab inside the Desktop Knowledge Base Settings panel (`常规` | `Agent` | `写作`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KbSettingsTab {
    #[default]
    General,
    Agent,
    Writing,
}

impl KbSettingsTab {
    #[cfg(test)]
    pub const ALL: &'static [Self] = &[Self::General, Self::Agent, Self::Writing];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Agent => "Agent",
            Self::Writing => "写作",
        }
    }
}

/// Active tab inside the right collapsible KB inspector (4 quiet icon tabs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KbInspectorTab {
    #[default]
    Backlinks,
    Outlinks,
    Outline,
    History,
}

impl KbInspectorTab {
    pub const ALL: &'static [Self] = &[
        Self::Backlinks,
        Self::Outlinks,
        Self::Outline,
        Self::History,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Backlinks => "反向链接",
            Self::Outlinks => "正向出链",
            Self::Outline => "大纲",
            Self::History => "版本历史",
        }
    }
}

/// Center workspace pane split layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KbSplitMode {
    #[default]
    Single,
    /// Side-by-side left/right split.
    Horizontal,
    /// Top/bottom split.
    Vertical,
}

/// Active KB workspace modal dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbManageModal {
    CreateKb,
    RegisterFolder,
    UnregisterConfirm { kb_id: KbId, kb_name: String },
    NewFolder { parent_prefix: String },
}

/// Inline rename state inside the left file tree (or active note header).
#[derive(Debug, Clone)]
pub struct KbInlineRename {
    pub kb_id: KbId,
    pub from_rel_path: String,
    pub edit: TextEdit,
    pub tab_id: Option<String>,
}

/// Active inline cell editor inside a GFM table block in a live KB note tab.
#[derive(Debug, Clone)]
pub struct KbActiveTableCell {
    pub block_id: BlockId,
    /// `None` = header row, `Some(r)` = body row `r`.
    pub row_index: Option<usize>,
    pub col_index: usize,
    pub edit: TextEdit,
}

/// Per-note Strategy D-1 Live Preview editor state (cleanly isolated per tab & pane).
pub struct KbNoteEditorState {
    pub doc: DocumentBuffer,
    pub view_mode: ViewMode,
    pub frontmatter_expanded: bool,

    // Strategy D-1 active single-block editor state
    pub active_block: Option<BlockId>,
    pub active_edit: TextEdit,
    pub selection: Option<DocSelection>,

    // LP-1 Preedit-freeze guard
    pub frozen_block: Option<BlockId>,
    pub frozen_projection: Option<BlockProjection>,
    pub preedit_blocked_keys: usize,

    // Rich block state
    pub collapsed_callouts: HashSet<BlockId>,
    pub source_override_blocks: HashSet<BlockId>,
    pub active_table_cell: Option<KbActiveTableCell>,

    // Cross-block navigation & drag selection state
    pub preferred_visual_x: Option<f32>,
    pub preferred_visual_col: Option<usize>,
    pub drag_anchor: Option<DocPos>,
    pub drag_active: bool,
    pub block_rects: HashMap<BlockId, [f32; 4]>,
    pub last_copied_markdown: Option<String>,

    // `[[` / `/` completion popup & hover preview state
    pub popup_armed: bool,
    pub popup_active_idx: usize,
    pub popup_dismissed_at: Option<(BlockId, usize)>,
    pub completion_popup_rect: Option<[f32; 4]>,
    pub hovered_link: Option<(String, [f32; 4])>,
    /// Live search hits from host `kb.search` for the current `[[` query.
    pub live_wiki_hits: Vec<KbSearchHit>,
    pub last_wiki_query: String,
    pub wiki_search_gen: u64,

    // Viewport & virtual_rows geometry
    pub visible_block_range: Range<usize>,
    pub viewport_rect: [f32; 4],
    pub scroll_y_cell: Rc<Cell<f32>>,
    pub structure_version: u64,
    pub row_heights_cache: Vec<f32>,
    pub row_heights_width: f32,
}

impl KbNoteEditorState {
    /// Builds a fresh editor state from a full Markdown string (with optional frontmatter).
    #[must_use]
    pub fn from_markdown(markdown: &str) -> Self {
        let doc = DocumentBuffer::from_markdown(markdown);
        let mut collapsed_callouts = HashSet::new();
        for b in doc.blocks() {
            if let BlockKind::Callout {
                fold: CalloutFold::Collapsed,
                ..
            } = &b.kind
            {
                collapsed_callouts.insert(b.id);
            }
        }
        let initial_w = 680.0_f32;
        let row_heights_cache = doc
            .blocks()
            .iter()
            .map(|b| {
                if collapsed_callouts.contains(&b.id) {
                    40.0
                } else {
                    DocumentBuffer::estimate_block_height_px(b, initial_w)
                }
            })
            .collect();
        Self {
            doc,
            view_mode: ViewMode::LivePreview,
            frontmatter_expanded: false,
            active_block: None,
            active_edit: TextEdit::default(),
            selection: None,
            frozen_block: None,
            frozen_projection: None,
            preedit_blocked_keys: 0,
            collapsed_callouts,
            source_override_blocks: HashSet::new(),
            active_table_cell: None,
            preferred_visual_x: None,
            preferred_visual_col: None,
            drag_anchor: None,
            drag_active: false,
            block_rects: HashMap::new(),
            last_copied_markdown: None,
            popup_armed: false,
            popup_active_idx: 0,
            popup_dismissed_at: None,
            completion_popup_rect: None,
            hovered_link: None,
            live_wiki_hits: Vec::new(),
            last_wiki_query: String::new(),
            wiki_search_gen: 0,
            visible_block_range: 0..0,
            viewport_rect: [0.0, 80.0, 800.0, 720.0],
            scroll_y_cell: Rc::new(Cell::new(0.0)),
            structure_version: 1,
            row_heights_cache,
            row_heights_width: initial_w,
        }
    }

    /// Replaces editor document content cleanly (used for external hot-reload / conflict resolution).
    pub fn reload_markdown(&mut self, markdown: &str) {
        let prev_mode = self.view_mode;
        let prev_fm_expanded = self.frontmatter_expanded;
        let prev_w = self.row_heights_width;
        let doc = DocumentBuffer::from_markdown(markdown);
        self.collapsed_callouts.clear();
        for b in doc.blocks() {
            if let BlockKind::Callout {
                fold: CalloutFold::Collapsed,
                ..
            } = &b.kind
            {
                self.collapsed_callouts.insert(b.id);
            }
        }
        self.doc = doc;
        self.view_mode = prev_mode;
        self.frontmatter_expanded = prev_fm_expanded;
        self.active_block = None;
        self.active_edit = TextEdit::default();
        self.selection = None;
        self.frozen_block = None;
        self.frozen_projection = None;
        self.active_table_cell = None;
        self.popup_armed = false;
        self.hovered_link = None;
        self.structure_version = self.structure_version.saturating_add(1);
        self.rebuild_row_heights_cache(prev_w);
    }

    /// Recomputes cached height estimates when block structure or viewport width changes.
    pub fn rebuild_row_heights_cache(&mut self, content_w: f32) {
        let w = content_w.clamp(320.0, 900.0);
        self.row_heights_width = w;
        self.row_heights_cache.clear();
        self.row_heights_cache.reserve(self.doc.block_count());
        for b in self.doc.blocks() {
            let h = if self.collapsed_callouts.contains(&b.id) {
                40.0
            } else {
                DocumentBuffer::estimate_block_height_px(b, w)
            };
            self.row_heights_cache.push(h);
        }
    }

    /// Updates a single block's cached height estimate in O(1).
    pub fn update_row_height_for_block(&mut self, block_id: BlockId) {
        if self.row_heights_cache.len() != self.doc.block_count() {
            self.rebuild_row_heights_cache(self.row_heights_width);
            return;
        }
        if let Some(idx) = self.doc.block_index(block_id) {
            let b = &self.doc.blocks()[idx];
            let h = if self.collapsed_callouts.contains(&b.id) {
                40.0
            } else {
                DocumentBuffer::estimate_block_height_px(b, self.row_heights_width)
            };
            self.row_heights_cache[idx] = h;
        }
    }

    /// Marks structural block-list changes and refreshes row heights.
    pub fn bump_structure(&mut self) {
        self.structure_version = self.structure_version.saturating_add(1);
        self.rebuild_row_heights_cache(self.row_heights_width);
    }

    /// Loads `block_id` into `active_edit` without requesting focus yet.
    pub fn load_active_block_internal(&mut self, block_id: BlockId, anchor: usize, focus: usize) {
        let Some(block) = self.doc.block(block_id) else {
            return;
        };
        let a = clamp_to_char_boundary(&block.raw, anchor);
        let f = clamp_to_char_boundary(&block.raw, focus);
        self.active_block = Some(block_id);
        self.active_edit.replace_text(block.raw.clone());
        self.active_edit.anchor = a;
        self.active_edit.focus = f;
        self.active_edit.focused = self.view_mode != ViewMode::Reading;
        self.selection = Some(DocSelection::new(
            DocPos::new(block_id, a),
            DocPos::new(block_id, f),
        ));
        self.active_table_cell = None;
        self.popup_armed = false;
        self.refresh_frozen_projection();
    }

    /// Returns effective `BlockProjection`, honoring LP-1 Preedit freeze.
    #[must_use]
    pub fn effective_projection(&self, block: &pigcode_kb::BlockNode) -> BlockProjection {
        if self.active_block == Some(block.id)
            && self.active_edit.preedit().is_some()
            && self.frozen_block == Some(block.id)
            && let Some(frozen) = &self.frozen_projection
        {
            return frozen.clone();
        }
        let active_sel = if self.view_mode == ViewMode::Reading {
            None
        } else {
            self.doc.selection_in_block(block.id, self.selection)
        };
        pigcode_kb::project_block(block, active_sel, self.view_mode)
    }

    /// Updates preedit-freeze snapshot whenever not composing.
    pub fn refresh_frozen_projection(&mut self) {
        if self.active_edit.preedit().is_some() {
            return;
        }
        if let Some(bid) = self.active_block
            && let Some(block) = self.doc.block(bid)
        {
            let active_sel = self.doc.selection_in_block(bid, self.selection);
            self.frozen_block = Some(bid);
            self.frozen_projection =
                Some(pigcode_kb::project_block(block, active_sel, self.view_mode));
        } else {
            self.frozen_block = None;
            self.frozen_projection = None;
        }
    }

    /// Returns true if selection spans multiple blocks.
    #[must_use]
    pub fn is_cross_block_selection(&self) -> bool {
        self.selection
            .is_some_and(|sel| sel.anchor.block_id != sel.focus.block_id)
    }

    /// Serializes the body-only Markdown (excluding frontmatter block) for `kb.note.update`.
    #[must_use]
    pub fn current_body_markdown(&self) -> String {
        let full = self.doc.to_markdown();
        match pigcode_kb::extract_frontmatter(&full) {
            Some(ef) => full[ef.body_start..].to_owned(),
            None => full,
        }
    }

    /// Serializes complete raw Markdown (including frontmatter if present).
    #[must_use]
    pub fn current_raw_markdown(&self) -> String {
        self.doc.to_markdown()
    }
}

/// Optimistic concurrency conflict state presented inline (NEVER silently overwrites!).
#[derive(Debug, Clone)]
pub struct KbConflictState {
    pub detail: KbConflictDetail,
    pub local_raw: String,
    pub local_body: String,
    pub unified_diff: String,
}

/// One open note tab (can belong to any KB on any connected Host).
pub struct KbTabState {
    pub id: String,
    pub host_id: HostId,
    pub kb_id: KbId,
    pub note_key: String,
    pub rel_path: String,
    pub title: String,
    /// Editable Obsidian-style inline document title (canonical filename stem without `.md`).
    pub inline_title_edit: TextEdit,
    pub inline_title_focused: bool,
    /// Guards against duplicate `kb.note.rename` dispatch when `Enter` immediately blurs the title.
    pub pending_rename_stem: Option<String>,
    pub pinned: bool,
    pub revision: u64,
    pub content_sha256: String,
    pub note_type: Option<String>,
    pub properties: BTreeMap<String, Value>,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    pub anchors: Vec<KbAnchor>,
    pub dirty: bool,
    pub dirty_since: Option<Instant>,
    pub save_in_flight_seq: Option<u64>,
    pub next_save_seq: u64,
    pub last_saved_at: Option<String>,
    pub save_error: Option<String>,
    pub conflict: Option<KbConflictState>,
    pub editor: KbNoteEditorState,
}

impl KbTabState {
    /// Builds a tab from a live `KbNoteDetail` returned by the Host.
    #[must_use]
    pub fn from_detail(id: String, host_id: HostId, kb_id: KbId, detail: KbNoteDetail) -> Self {
        let editor = KbNoteEditorState::from_markdown(&detail.raw_content);
        let stem = filename_stem_from_rel_path(&detail.summary.rel_path);
        let mut inline_title_edit = TextEdit::default();
        inline_title_edit.replace_text(stem.clone());
        Self {
            id,
            host_id,
            kb_id,
            note_key: detail.summary.note_key,
            rel_path: detail.summary.rel_path,
            title: stem,
            inline_title_edit,
            inline_title_focused: false,
            pending_rename_stem: None,
            pinned: false,
            revision: detail.summary.revision,
            content_sha256: detail.content_sha256,
            note_type: detail.summary.note_type,
            properties: detail.properties,
            tags: detail.summary.tags,
            aliases: detail.summary.aliases,
            diagnostics: detail.diagnostics,
            anchors: detail.anchors,
            dirty: false,
            dirty_since: None,
            save_in_flight_seq: None,
            next_save_seq: 1,
            last_saved_at: Some(detail.summary.updated_at),
            save_error: None,
            conflict: None,
            editor,
        }
    }

    /// Updates tab metadata from a fresh `KbNoteDetail` after save or hot-reload.
    pub fn apply_saved_detail(&mut self, detail: KbNoteDetail, reload_editor: bool) {
        self.note_key = detail.summary.note_key;
        self.rel_path = detail.summary.rel_path;
        let stem = filename_stem_from_rel_path(&self.rel_path);
        self.title = stem.clone();
        self.pending_rename_stem = None;
        if !self.inline_title_focused {
            self.inline_title_edit.replace_text(stem);
        }
        self.revision = detail.summary.revision;
        self.content_sha256 = detail.content_sha256;
        self.note_type = detail.summary.note_type;
        self.properties = detail.properties;
        self.tags = detail.summary.tags;
        self.aliases = detail.summary.aliases;
        self.diagnostics = detail.diagnostics;
        self.anchors = detail.anchors;
        self.last_saved_at = Some(detail.summary.updated_at);
        self.save_error = None;
        self.conflict = None;
        if reload_editor {
            self.editor.reload_markdown(&detail.raw_content);
            self.dirty = false;
            self.dirty_since = None;
        }
    }
}

/// One editor pane in the split-pane center workspace (0 = primary, 1 = secondary).
#[derive(Debug, Clone, Default)]
pub struct KbPaneState {
    pub tab_ids: Vec<String>,
    pub active_tab_id: Option<String>,
}

/// Per-KB cached tree, note index, bookmarks, templates, types, and trash.
#[derive(Debug, Clone, Default)]
pub struct KbDataCache {
    pub tree: Vec<KbTreeNode>,
    pub total_notes: u64,
    pub expanded_folders: HashSet<String>,
    pub note_summaries: Vec<KbNoteSummary>,
    pub bookmarks: Vec<KbBookmarkItem>,
    pub templates: Vec<KbTemplateSummary>,
    pub note_types: Vec<KbNoteType>,
    pub trash: Vec<KbTrashItem>,
    pub subscribed: bool,
}

/// Cached in-memory binary asset decoded into a Rune `Image`.
#[derive(Clone)]
pub struct KbCachedAsset {
    pub sha256: String,
    pub byte_size: u64,
    pub image: Option<Image>,
}

/// Cached excerpt of a note referenced via `![[note]]` embed or hover preview.
#[derive(Debug, Clone)]
pub struct KbEmbedPreview {
    pub rel_path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub excerpt: String,
}

/// Form draft state for KB creation, registration, settings editing, and unregister confirmation.
#[derive(Debug, Clone)]
pub struct KbManageDraft {
    pub target_host_id: Option<HostId>,
    // Create / Register dialog fields
    pub create_name: TextEdit,
    pub create_path: TextEdit,
    pub create_desc: TextEdit,
    pub create_global_enabled: bool,
    pub create_policy: KbAgentPolicy,
    // Unregister confirmation
    pub unregister_delete_files: bool,
    pub unregister_confirm_name: TextEdit,
    // New folder modal
    pub new_folder_name: TextEdit,
    // Active KB Settings draft
    pub loaded_kb_id: Option<KbId>,
    pub settings_name: TextEdit,
    pub settings_desc: TextEdit,
    pub settings_global_enabled: bool,
    pub settings_policy: KbAgentPolicy,
    pub settings_trash_days: u32,
    // Manifest section draft (committed lazily only when user actually changes a value!)
    pub manifest_daily_enabled: bool,
    pub manifest_daily_dir: TextEdit,
    pub manifest_daily_pattern: TextEdit,
    pub manifest_daily_template: TextEdit,
    pub manifest_inbox_enabled: bool,
    pub manifest_inbox_dir: TextEdit,
    pub manifest_asset_strategy: KbAssetStrategy,
    pub manifest_asset_dir: TextEdit,
    pub manifest_asset_dedup: bool,
    pub manifest_auto_update_links: bool,
    // Last committed manifest text snapshots so untouched blur never triggers disk writes.
    pub committed_daily_dir: String,
    pub committed_daily_pattern: String,
    pub committed_inbox_dir: String,
    pub committed_asset_dir: String,
}

impl Default for KbManageDraft {
    fn default() -> Self {
        let mut manifest_daily_dir = TextEdit::default();
        manifest_daily_dir.replace_text("daily");
        let mut manifest_daily_pattern = TextEdit::default();
        manifest_daily_pattern.replace_text("{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md");
        let mut manifest_inbox_dir = TextEdit::default();
        manifest_inbox_dir.replace_text("inbox");
        let mut manifest_asset_dir = TextEdit::default();
        manifest_asset_dir.replace_text("assets");
        Self {
            target_host_id: None,
            create_name: TextEdit::default(),
            create_path: TextEdit::default(),
            create_desc: TextEdit::default(),
            create_global_enabled: false,
            create_policy: KbAgentPolicy::ReadOnly,
            unregister_delete_files: false,
            unregister_confirm_name: TextEdit::default(),
            new_folder_name: TextEdit::default(),
            loaded_kb_id: None,
            settings_name: TextEdit::default(),
            settings_desc: TextEdit::default(),
            settings_global_enabled: false,
            settings_policy: KbAgentPolicy::ReadOnly,
            settings_trash_days: 30,
            manifest_daily_enabled: true,
            manifest_daily_dir,
            manifest_daily_pattern,
            manifest_daily_template: TextEdit::default(),
            manifest_inbox_enabled: true,
            manifest_inbox_dir,
            manifest_asset_strategy: KbAssetStrategy::CentralFolder,
            manifest_asset_dir,
            manifest_asset_dedup: false,
            manifest_auto_update_links: true,
            committed_daily_dir: "daily".into(),
            committed_daily_pattern: "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".into(),
            committed_inbox_dir: "inbox".into(),
            committed_asset_dir: "assets".into(),
        }
    }
}

/// State for the `⌘O` Quick Switcher modal.
#[derive(Debug, Clone, Default)]
pub struct KbQuickSwitcherState {
    pub open: bool,
    pub query: TextEdit,
    pub scope_all_kbs: bool,
    pub selected_idx: usize,
    pub generation: u64,
    pub results: Vec<(HostId, KbSearchHit)>,
    /// Recently opened notes: `(host_id, kb_id, rel_path, title)`.
    pub recent: Vec<(HostId, KbId, String, String)>,
}

/// Property bar inline editing draft state.
#[derive(Debug, Clone, Default)]
pub struct KbPropertyBarDraft {
    pub editing_key: Option<String>,
    pub editing_val: TextEdit,
    pub adding_open: bool,
    pub adding_key: TextEdit,
    pub adding_val: TextEdit,
    pub type_menu_open: bool,
}

/// Right inspector cached state for the currently focused note.
#[derive(Debug, Clone, Default)]
pub struct KbInspectorState {
    pub open: bool,
    pub width: f32,
    pub tab: KbInspectorTab,
    pub loaded_for_note_key: Option<String>,
    pub backlinks: Vec<KbBacklinkItem>,
    pub outlinks: Vec<KbOutlinkItem>,
    pub history: Vec<KbSnapshotSummary>,
    pub selected_snapshot_diff: Option<KbHistoryDiffResult>,
    pub history_loading: bool,
}

/// Which internal KB pane splitter is currently being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbSplitterId {
    LeftPane,
    RightInspector,
}

/// Root state for the entire Desktop Knowledge Base (`PrimaryNav::KnowledgeBase`) workspace.
pub struct KbWorkspaceState {
    /// All known Knowledge Bases across local + connected remote hosts.
    pub kbs: Vec<KbSummary>,
    pub active_kb_id: Option<KbId>,
    pub active_host_id: Option<HostId>,
    pub caches: HashMap<KbId, KbDataCache>,

    // Left pane state
    pub left_open: bool,
    pub left_width: f32,
    pub kb_switcher_open: bool,
    pub left_more_menu_open: bool,
    /// Quiet collapsible sections below the file tree (all collapsed by default).
    pub sidebar_bookmarks_open: bool,
    pub sidebar_tags_open: bool,
    pub sidebar_trash_open: bool,
    pub tree_context_menu: Option<KbTreeContextMenu>,
    pub selected_tag: Option<String>,
    pub tag_filter_hits: Vec<KbSearchHit>,
    pub inline_rename: Option<KbInlineRename>,

    // Instant blank-note creation -> auto-focus inline title handoff
    pub pending_new_blank_note_rel: Option<(KbId, String)>,
    pub pending_focus_inline_title: Option<(usize, String)>,

    // Center workspace: multi-tab + split panes
    pub tabs: Vec<KbTabState>,
    pub panes: [KbPaneState; 2],
    pub active_pane: usize,
    pub split_mode: KbSplitMode,
    pub pane_more_menu_open: Option<usize>,
    pub next_tab_seq: u64,

    // Property bar inline editor
    pub prop_draft: KbPropertyBarDraft,

    // Right collapsible inspector
    pub inspector: KbInspectorState,

    // Settings panel & management modals
    pub settings_open: bool,
    pub settings_tab: KbSettingsTab,
    pub manage_modal: Option<KbManageModal>,
    pub draft: KbManageDraft,

    // `⌘O` Quick Switcher
    pub quick_switcher: KbQuickSwitcherState,

    // Local in-memory asset & embed caches
    pub asset_cache: HashMap<(KbId, String), KbCachedAsset>,
    pub loading_assets: HashSet<(KbId, String)>,
    pub failed_assets: HashMap<(KbId, String), String>,
    pub embed_previews: HashMap<(KbId, String), KbEmbedPreview>,
    pub loading_embeds: HashSet<(KbId, String)>,

    // Internal splitters
    pub active_splitter: Option<KbSplitterId>,
    pub splitter_drag_origin: f32,

    /// Safe fallback `TextEdit` for panic-free `edit_access` if a tab/cell closes mid-event.
    pub fallback_edit: TextEdit,
}

impl Default for KbWorkspaceState {
    fn default() -> Self {
        Self {
            kbs: Vec::new(),
            active_kb_id: None,
            active_host_id: None,
            caches: HashMap::new(),
            left_open: true,
            left_width: KB_LEFT_DEFAULT_W,
            kb_switcher_open: false,
            left_more_menu_open: false,
            sidebar_bookmarks_open: false,
            sidebar_tags_open: false,
            sidebar_trash_open: false,
            tree_context_menu: None,
            selected_tag: None,
            tag_filter_hits: Vec::new(),
            inline_rename: None,
            pending_new_blank_note_rel: None,
            pending_focus_inline_title: None,
            tabs: Vec::new(),
            panes: [KbPaneState::default(), KbPaneState::default()],
            active_pane: 0,
            split_mode: KbSplitMode::Single,
            pane_more_menu_open: None,
            next_tab_seq: 1,
            prop_draft: KbPropertyBarDraft::default(),
            inspector: KbInspectorState {
                open: false,
                width: KB_RIGHT_DEFAULT_W,
                tab: KbInspectorTab::Backlinks,
                ..KbInspectorState::default()
            },
            settings_open: false,
            settings_tab: KbSettingsTab::General,
            manage_modal: None,
            draft: KbManageDraft::default(),
            quick_switcher: KbQuickSwitcherState::default(),
            asset_cache: HashMap::new(),
            loading_assets: HashSet::new(),
            failed_assets: HashMap::new(),
            embed_previews: HashMap::new(),
            loading_embeds: HashSet::new(),
            active_splitter: None,
            splitter_drag_origin: 0.0,
            fallback_edit: TextEdit::default(),
        }
    }
}

impl KbWorkspaceState {
    /// Returns the currently selected `KbSummary`, if any.
    #[must_use]
    pub fn active_kb(&self) -> Option<&KbSummary> {
        let id = self.active_kb_id.as_ref()?;
        self.kbs.iter().find(|k| &k.id == id)
    }

    /// Looks up a `KbSummary` by ID.
    #[must_use]
    pub fn kb_by_id(&self, kb_id: &KbId) -> Option<&KbSummary> {
        self.kbs.iter().find(|k| &k.id == kb_id)
    }

    /// Returns a tab by its unique `tab_id`.
    #[must_use]
    pub fn tab_by_id(&self, tab_id: &str) -> Option<&KbTabState> {
        self.tabs.iter().find(|t| t.id == tab_id)
    }

    /// Returns a mutable tab by its unique `tab_id`.
    pub fn tab_by_id_mut(&mut self, tab_id: &str) -> Option<&mut KbTabState> {
        self.tabs.iter_mut().find(|t| t.id == tab_id)
    }

    /// Returns the active tab in pane `pane_idx` (0 or 1).
    #[must_use]
    pub fn pane_active_tab(&self, pane_idx: usize) -> Option<&KbTabState> {
        let pane = self.panes.get(pane_idx)?;
        let tid = pane.active_tab_id.as_deref()?;
        self.tab_by_id(tid)
    }

    /// Returns the mutable active tab in pane `pane_idx`.
    pub fn pane_active_tab_mut(&mut self, pane_idx: usize) -> Option<&mut KbTabState> {
        let tid = self.panes.get(pane_idx)?.active_tab_id.clone()?;
        self.tab_by_id_mut(&tid)
    }

    /// Returns the currently focused tab across the active split pane.
    #[must_use]
    pub fn focused_tab(&self) -> Option<&KbTabState> {
        self.pane_active_tab(self.active_pane)
            .or_else(|| self.pane_active_tab(0))
    }

    /// Finds an existing tab for `(kb_id, rel_path)` in any pane (returns `(pane_idx, tab_id)`).
    #[must_use]
    pub fn find_tab_for_note(&self, kb_id: &KbId, rel_path: &str) -> Option<(usize, String)> {
        for (p_idx, pane) in self.panes.iter().enumerate() {
            for tid in &pane.tab_ids {
                if let Some(tab) = self.tab_by_id(tid)
                    && tab.kb_id == *kb_id
                    && tab.rel_path == rel_path
                {
                    return Some((p_idx, tid.clone()));
                }
            }
        }
        None
    }

    /// Clears all showcase/stale state when attaching a real live `HostBridge`.
    pub fn clear_for_live_boot(&mut self) {
        *self = Self::default();
    }
}

/// Human-readable Chinese label for `KbAgentPolicy`.
#[must_use]
pub const fn agent_policy_label(policy: KbAgentPolicy) -> &'static str {
    match policy {
        KbAgentPolicy::ReadOnly => "只读",
        KbAgentPolicy::ApprovalWrite => "审批写入",
        KbAgentPolicy::AutoWrite => "自动写入",
    }
}
