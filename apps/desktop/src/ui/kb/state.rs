//! Complete UI & cache state for the Desktop first-class 「知识库」 (`PrimaryNav::KnowledgeBase`)
//! workspace: multi-host KB registry, multi-tab + split panes, Live Preview editors, optimistic
//! concurrency & conflict resolution, frontmatter properties, right inspector, flat hairline KB
//! settings, and `⌘O` Quick Switcher.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use pigcode_kb::{
    BlockId, BlockKind, BlockProjection, CalloutFold, DocPos, DocSelection, DocumentBuffer,
    ViewMode, clamp_to_char_boundary,
};
use pigcode_protocol::kb::{
    KbAgentPolicy, KbAssetStrategy, KbBacklinkItem, KbBookmarkItem, KbConflictDetail, KbDataView,
    KbDistillDraft, KbFieldKind, KbGraphResult, KbHistoryDiffResult, KbId, KbImportReport,
    KbImportSourceKind, KbNoteDetail, KbNoteSummary, KbNoteType, KbOutlinkItem,
    KbPropertyDiagnostic, KbSearchHit, KbSnapshotId, KbSnapshotSummary, KbSummary,
    KbTemplateSummary, KbTrashItem, KbTreeNode, KbViewLayout, KbViewQueryResult,
};
use pigcode_protocol::{HostId, RunId, ThreadId};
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

/// Active tab inside the right collapsible KB inspector (5 quiet monochrome icon tabs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum KbInspectorTab {
    #[default]
    Backlinks,
    Outlinks,
    Outline,
    History,
    Graph,
}

impl KbInspectorTab {
    pub const ALL: &'static [Self] = &[
        Self::Backlinks,
        Self::Outlinks,
        Self::Outline,
        Self::History,
        Self::Graph,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Backlinks => "反向链接",
            Self::Outlinks => "正向出链",
            Self::Outline => "大纲",
            Self::History => "版本历史",
            Self::Graph => "局部图谱",
        }
    }
}

/// Center workspace pane split layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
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
    ImportExternal,
    UnregisterConfirm { kb_id: KbId, kb_name: String },
    NewFolder { parent_prefix: String },
    CreateView,
    ManageTypes,
    ApplyTemplate,
    RestoreHistory(Box<HistoryRestore>),
    ResolveConflict(Box<super::conflict::Review>),
}

/// Keep both versions in the prompt. Another device may change this tab
/// between reading a snapshot and choosing to restore it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRestore {
    pub kb_id: KbId,
    pub tab_id: String,
    pub revision: u64,
    pub path: String,
    pub snapshot: KbSnapshotSummary,
    pub batch: bool,
}

/// Content kind hosted inside a center workspace tab (Obsidian multi-tab parity: Notes,
/// Interactive Global Graph, and 3-Layout Data Views coexist seamlessly in split panes!).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum KbTabKind {
    #[default]
    Note,
    GlobalGraph,
    LinkCheck,
    Tasks,
    DataView {
        /// Saved `.pigcode-kb/views/<slug>.json` slug, or `None` for ad-hoc all-notes view.
        slug: Option<String>,
    },
}

/// Interactive force-directed graph canvas state (shared by Right Inspector Local Graph & Center Global Graph).
#[derive(Debug, Clone)]
pub struct KbGraphCanvasState {
    pub result: Option<KbGraphResult>,
    /// World coordinates `(x, y)` centered around `(0.0, 0.0)` for each node in `result.nodes`.
    pub positions: Vec<[f32; 2]>,
    pub zoom: f32,
    pub pan: [f32; 2],
    pub canvas_size: [f32; 2],
    pub hovered_idx: Option<usize>,
    pub dragged_idx: Option<usize>,
    pub pan_anchor: Option<[f32; 2]>,
    pub pan_origin: [f32; 2],
    pub drag_moved: bool,
    pub depth: u8,
    pub include_ghosts: bool,
    pub filter_type: Option<String>,
    pub filter_tag: Option<String>,
    pub filter_folder: Option<String>,
    pub filter_popover_open: bool,
    pub search_query: TextEdit,
    pub(super) matches: Vec<usize>,
    pub(super) match_position: usize,
    pub(super) search_origin: Option<(f32, [f32; 2])>,
    pub(super) refresh_after: Option<Instant>,
    pub loading: bool,
}

impl Default for KbGraphCanvasState {
    fn default() -> Self {
        Self {
            result: None,
            positions: Vec::new(),
            zoom: 1.0,
            pan: [0.0, 0.0],
            canvas_size: [640.0, 480.0],
            hovered_idx: None,
            dragged_idx: None,
            pan_anchor: None,
            pan_origin: [0.0, 0.0],
            drag_moved: false,
            depth: 1,
            include_ghosts: true,
            filter_type: None,
            filter_tag: None,
            filter_folder: None,
            filter_popover_open: false,
            search_query: TextEdit::default(),
            matches: Vec::new(),
            match_position: 0,
            search_origin: None,
            refresh_after: None,
            loading: false,
        }
    }
}

/// Active inline text/number/date cell edit inside Table Data View.
#[derive(Debug, Clone)]
pub struct KbDataViewCellEdit {
    pub original: Option<Value>,
    pub field: Option<pigcode_protocol::kb::KbFieldDef>,
    pub rel_path: String,
    pub revision: u64,
    pub col_key: String,
    pub edit: TextEdit,
}

/// Active select-option popover inside Table Data View.
#[derive(Debug, Clone)]
pub struct KbDataViewSelectPopover {
    pub rel_path: String,
    pub revision: u64,
    pub col_key: String,
    pub anchor_key: String,
    pub options: Vec<(String, String)>,
}

/// Center-pane 3-Layout Data View (`表格` | `卡片` | `看板`) state.
#[derive(Debug, Clone)]
pub struct KbDataViewTabState {
    pub view: KbDataView,
    pub saved_definition: KbDataView,
    pub saving_definition: bool,
    pub definition_error: Option<String>,
    pub result: Option<KbViewQueryResult>,
    pub query_generation: u64,
    pub(super) board: super::board_pages::Window,
    pub query_error: Option<String>,
    pub loading: bool,
    pub filter_popover_open: bool,
    pub confirming_deletion: bool,
    pub sort_popover_open: bool,
    pub filter_text: TextEdit,
    pub editing_cell: Option<KbDataViewCellEdit>,
    pub(super) patches: VecDeque<super::view_edits::CellPatch>,
    pub(super) refresh_after_edit: bool,
    pub select_popover: Option<KbDataViewSelectPopover>,
    /// Active Board column move menu: `(rel_path, revision, current_group_key, anchor_key)`.
    pub board_move_menu: Option<(String, u64, Option<String>, String)>,
    pub(super) board_drag: Option<super::board_drag::CardDrag>,
}

impl KbDataViewTabState {
    /// Keep pagination and drag targets aligned on older boards with no explicit field.
    pub(super) fn board_group_field(&self) -> &str {
        self.view
            .group_by
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("status")
    }

    pub(crate) fn dismiss_menus(&mut self) -> bool {
        let was_open = self.filter_popover_open
            || self.confirming_deletion
            || self.sort_popover_open
            || self.select_popover.is_some()
            || self.board_move_menu.is_some();
        self.filter_popover_open = false;
        self.confirming_deletion = false;
        self.sort_popover_open = false;
        self.select_popover = None;
        self.board_move_menu = None;
        was_open
    }
}

/// Form draft for creating a saved `KbDataView`.
#[derive(Debug, Clone)]
pub struct KbViewCreateDraft {
    pub name: TextEdit,
    pub layout: KbViewLayout,
    pub note_type: Option<String>,
    pub group_by: TextEdit,
}

impl Default for KbViewCreateDraft {
    fn default() -> Self {
        let mut group_by = TextEdit::default();
        group_by.replace_text("status");
        Self {
            name: TextEdit::default(),
            layout: KbViewLayout::Table,
            note_type: None,
            group_by,
        }
    }
}

/// Form draft for creating/editing `KbNoteType` schemas (`kb.type.{upsert,delete}`).
#[derive(Debug, Clone)]
pub struct KbTypeEditorDraft {
    pub editing_slug: Option<String>,
    pub slug: TextEdit,
    pub name: TextEdit,
    pub default_folder: TextEdit,
    pub fields: Vec<pigcode_protocol::kb::KbFieldDef>,
    pub default_template: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub new_field_key: TextEdit,
    pub new_field_label: TextEdit,
    pub new_field_kind: KbFieldKind,
    pub new_field_options: TextEdit,
}

impl Default for KbTypeEditorDraft {
    fn default() -> Self {
        Self {
            editing_slug: None,
            slug: TextEdit::default(),
            name: TextEdit::default(),
            default_folder: TextEdit::default(),
            fields: Vec::new(),
            default_template: None,
            icon: None,
            color: None,
            new_field_key: TextEdit::default(),
            new_field_label: TextEdit::default(),
            new_field_kind: KbFieldKind::Text,
            new_field_options: TextEdit::default(),
        }
    }
}

/// Form draft for `套用模板` modal (`kb.template.apply`).
#[derive(Debug, Clone, Default)]
pub struct KbTemplateApplyDraft {
    pub(super) suggested: String,
    pub(super) pending: Option<(KbId, String)>,
    pub(super) error: Option<String>,
    pub selected_slug: Option<String>,
    pub target_rel_path: TextEdit,
    pub title: TextEdit,
    pub extra_vars: BTreeMap<String, TextEdit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistillPicker {
    Library,
    NoteType,
    Template,
    Answer,
}

/// Modal state for Thread -> Knowledge Base one-click Distill (`kb.distill.{preview,commit}`).
#[derive(Debug, Clone, Default)]
pub struct KbDistillModalState {
    pub(crate) manual: Box<super::manual::Panel>,
    pub request_id: Option<uuid::Uuid>,
    pub preview_baseline: Option<Box<KbDistillInputs>>,
    pub open: bool,
    pub loading: bool,
    pub committing: bool,
    pub thread_id: Option<ThreadId>,
    pub run_id: Option<RunId>,
    pub host_id: Option<HostId>,
    pub kb_id: Option<KbId>,
    pub note_type: Option<String>,
    pub template_slug: Option<String>,
    pub title_edit: TextEdit,
    pub rel_path_edit: TextEdit,
    pub tags_edit: TextEdit,
    pub body_edit: TextEdit,
    pub draft: Option<KbDistillDraft>,
    pub picker: Option<DistillPicker>,
    pub selected_seq: Option<u64>,
    pub replies: Vec<(u64, String)>,
    pub plain: bool,
    pub full_text: bool,
    pub kept_body: bool,
    pub kept_path: bool,
    pub reviewing: bool,
    pub confirmed: bool,
    pub error: Option<String>,
}

impl KbDistillModalState {
    pub fn has_preedit(&self) -> bool {
        [
            &self.title_edit,
            &self.rel_path_edit,
            &self.tags_edit,
            &self.body_edit,
        ]
        .iter()
        .any(|edit| edit.preedit().is_some())
    }

    pub fn needs_review(&self) -> bool {
        self.kept_body
            || self.kept_path
            || self
                .draft
                .as_ref()
                .is_some_and(|d| d.source.partial == Some(true))
    }

    pub fn apply_preview(&mut self, dr: KbDistillDraft) {
        if self.kb_id.as_ref() != Some(&dr.kb_id)
            || dr.source.host_id != self.host_id
            || dr.source.thread_id != self.thread_id
            || (self.run_id.is_some() && dr.source.run_id != self.run_id)
        {
            self.error = Some("来源已变化，请回到原会话重新选择。".into());
            return;
        }
        if (dr.extraction.is_none()
            && (self.selected_seq.is_some()
                || self.template_slug.is_some()
                || self.plain
                || self.full_text))
            || (self.selected_seq.is_some() && self.selected_seq != dr.source.selected_seq)
        {
            self.error = Some("当前主机无法核对选中的回复或模板，请升级主机。".into());
            return;
        }
        let next = KbDistillInputs {
            title: dr.title.clone(),
            path: dr.suggested_rel_path.clone(),
            tags: dr.tags.join(", "),
            body: dr.body.clone(),
        };
        if let Some(old) = self.preview_baseline.as_ref() {
            // Compare against the last host suggestion, not a snapshot taken
            // when switching the picker (which may already include edits).
            for (edit, before, after) in [
                (&mut self.title_edit, &old.title, &next.title),
                (&mut self.rel_path_edit, &old.path, &next.path),
                (&mut self.tags_edit, &old.tags, &next.tags),
                (&mut self.body_edit, &old.body, &next.body),
            ] {
                if &edit.text == before && edit.preedit().is_none() && before != after {
                    edit.replace_text(after.clone());
                }
            }
            self.kept_body = (self.body_edit.text != next.body
                || self.body_edit.preedit().is_some())
                && (self.kept_body || old.body != next.body);
            self.kept_path = (self.rel_path_edit.text != next.path
                || self.rel_path_edit.preedit().is_some())
                && (self.kept_path || old.path != next.path);
        }
        self.preview_baseline = Some(Box::new(next));
        self.draft = Some(dr);
    }
}

/// Last suggested values. A late preview may only update untouched fields.
#[derive(Debug, Clone)]
pub struct KbDistillInputs {
    pub title: String,
    pub path: String,
    pub tags: String,
    pub body: String,
}

/// UI state for the Slice 7 one-way 「导入外部知识库」 modal (`kb.importExternal`).
#[derive(Debug, Clone)]
pub struct KbImportModalState {
    pub target_host_id: Option<HostId>,
    pub source_kind: KbImportSourceKind,
    pub source_path: TextEdit,
    pub target_name: TextEdit,
    /// Tracks whether the user explicitly customized `target_name` (when `false`, changing
    /// `source_path` automatically derives the leaf folder name).
    pub target_name_dirty: bool,
    pub target_root_path: TextEdit,
    pub default_agent_policy: KbAgentPolicy,
    pub importing: bool,
    pub error: Option<String>,
    pub report: Option<KbImportReport>,
    pub imported_host_id: Option<HostId>,
}

impl Default for KbImportModalState {
    fn default() -> Self {
        Self {
            target_host_id: None,
            source_kind: KbImportSourceKind::ObsidianVault,
            source_path: TextEdit::default(),
            target_name: TextEdit::default(),
            target_name_dirty: false,
            target_root_path: TextEdit::default(),
            default_agent_policy: KbAgentPolicy::ReadOnly,
            importing: false,
            error: None,
            report: None,
            imported_host_id: None,
        }
    }
}

/// UI selection state for the Slice 6 Batch KB Diff Approval Card (per-item exclude checkboxes & diff folding).
#[derive(Debug, Clone, Default)]
pub struct KbApprovalUiState {
    pub request_id: Option<String>,
    pub excluded_indices: HashSet<usize>,
    pub expanded_indices: HashSet<usize>,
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
    pub pending_anchor: Option<BlockId>,
    pub(super) reveal_mark: Option<(BlockId, Instant)>,
    // A block and its distance from the viewport top survive line wrapping.
    pub(super) resume_row: Option<(BlockId, f32)>,
    pub(super) resume_typing: bool,
    pub(crate) find: super::find::NoteFind,
    pub(super) derived_version: u64,
    pub(super) outline_query: TextEdit,
    pub(super) outline_cache: super::inspector::OutlineCache,
    pub(super) outline_choice: Option<usize>,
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
    pub hovered_link: Option<(pigcode_kb::LinkRange, [f32; 4])>,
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
    heights_version: u64,
    typical_height: f32,
    pub row_heights_width: f32,
}

impl KbNoteEditorState {
    /// Capture a row on the current screen before the width or split
    /// hierarchy changes. The old pixel offset is unreliable after wrapping.
    pub(super) fn reading_anchor(&self) -> Option<(BlockId, f32)> {
        if self.scroll_y_cell.get() <= 0. || self.pending_anchor.is_some() {
            return None;
        }
        let mut clipped = None;
        for index in self.visible_block_range.clone() {
            let block = self.doc.block_by_index(index)?;
            if block.raw.is_empty() {
                continue;
            }
            let Some(rect) = self.block_rects.get(&block.id) else {
                continue;
            };
            let top = rect[1] - self.viewport_rect[1];
            if top + rect[3] <= 0. || top >= self.viewport_rect[3] {
                continue;
            }
            if top >= -0.5 {
                return Some((block.id, top));
            }
            clipped = Some((block.id, top));
        }
        clipped
    }

    /// Overscan includes offscreen blocks. Only follow a navigation
    /// target on resize if its ink was actually inside the old viewport.
    pub(super) fn visible_row(&self, index: usize) -> Option<BlockId> {
        if !self.visible_block_range.contains(&index) {
            return None;
        }
        let id = self.doc.block_by_index(index)?.id;
        let rect = self.block_rects.get(&id)?;
        let y = rect[1] - self.viewport_rect[1];
        (y + rect[3] > 0. && y < self.viewport_rect[3]).then_some(id)
    }

    pub(super) fn outline_position(&self) -> usize {
        // Find centers its match, so the first row on screen can belong to
        // the preceding chapter. Keep the outline tied to the visible hit.
        if let Some(index) = self.find.selected_block()
            && self.visible_block_range.contains(&index)
        {
            return index;
        }
        // Near the end of a document the target cannot scroll to the top.
        // Prefer the active visible destination over a preceding heading.
        self.active_block
            .and_then(|id| self.doc.block_index(id))
            .filter(|i| self.visible_block_range.contains(i))
            .unwrap_or_else(|| self.first_visible_content())
    }

    pub(super) fn first_visible_content(&self) -> usize {
        self.visible_block_range
            .clone()
            .find(|&idx| {
                self.doc
                    .block_by_index(idx)
                    .is_some_and(|block| !block.raw.trim().is_empty())
            })
            .unwrap_or(self.visible_block_range.start)
    }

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
        let row_heights_cache: Vec<_> = doc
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
            find: Default::default(),
            derived_version: doc.version(),
            heights_version: doc.version(),
            outline_query: TextEdit::default(),
            outline_cache: Default::default(),
            outline_choice: None,
            pending_anchor: None,
            reveal_mark: None,
            resume_row: None,
            resume_typing: false,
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
            typical_height: Self::typical(&row_heights_cache),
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
        self.outline_cache = Default::default();
        self.block_rects.clear();
        self.drag_active = false;
        self.drag_anchor = None;
        self.derived_version = self.doc.version();
        self.pending_anchor = None;
        self.reveal_mark = None;
        self.resume_row = None;
        self.resume_typing = false;
        self.find.reload(&self.doc);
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
        self.heights_version = self.doc.version();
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
        self.typical_height = Self::typical(&self.row_heights_cache);
    }

    fn typical(heights: &[f32]) -> f32 {
        if heights.is_empty() {
            return 34.;
        }
        // A few tall embeds should not determine an entire page's scroll
        // geometry. Mounted rows always use actual measured heights.
        (heights.iter().map(|h| h.min(240.)).sum::<f32>() / heights.len() as f32)
            .round()
            .max(12.)
    }

    pub(super) fn typical_height(&self) -> f32 {
        self.typical_height
    }

    // Above this size Rune measures visible rows directly and consumes
    // one steady document estimate instead of individual height hints.
    pub(super) const HEIGHT_HINT_LIMIT: usize = 512;

    fn sync_row_heights(&mut self) -> bool {
        let Some((old, new)) = self.doc.changed_blocks_since(self.heights_version) else {
            return false;
        };
        if old.end > self.row_heights_cache.len()
            || self.row_heights_cache.len() - old.len() + new.len() != self.doc.block_count()
        {
            return false;
        }
        let count = self.doc.block_count();
        if self.row_heights_cache.len() > Self::HEIGHT_HINT_LIMIT {
            if count <= Self::HEIGHT_HINT_LIMIT || old.len().max(new.len()) > count / 4 {
                // Re-enable exact hints or refresh the document estimate.
                return false;
            }
            if self
                .doc
                .single_block_edit_since(self.heights_version)
                .is_some()
            {
                self.heights_version = self.doc.version();
                return true;
            }
        }
        self.heights_version = self.doc.version();
        let width = self.row_heights_width;
        let collapsed = &self.collapsed_callouts;
        let mut heights = self.doc.blocks()[new.clone()].iter().map(|block| {
            if collapsed.contains(&block.id) {
                40.
            } else {
                DocumentBuffer::estimate_block_height_px(block, width)
            }
        });
        if old.len() == 1 && new.len() == 1 {
            self.row_heights_cache[old.start] = heights.next().expect("one updated block");
        } else {
            let large_change = old.len().max(new.len()) > self.row_heights_cache.len() / 4;
            self.row_heights_cache.splice(old, heights);
            if large_change {
                self.typical_height = Self::typical(&self.row_heights_cache);
            }
        }
        true
    }

    /// A collapsed callout can change height without changing the document.
    pub fn update_row_height_for_block(&mut self, block_id: BlockId) {
        if self.doc.version() != self.heights_version {
            if !self.sync_row_heights() {
                self.rebuild_row_heights_cache(self.row_heights_width);
            }
            return;
        }
        if let Some(idx) = self.doc.block_index(block_id) {
            let b = &self.doc.blocks()[idx];
            self.row_heights_cache[idx] = if self.collapsed_callouts.contains(&b.id) {
                40.
            } else {
                DocumentBuffer::estimate_block_height_px(b, self.row_heights_width)
            };
        }
    }

    /// Keep the measured neighbourhood when Enter, Backspace or Undo
    /// affects only a small part of a long note.
    pub fn bump_structure(&mut self) {
        self.structure_version = self.structure_version.saturating_add(1);
        if !self.sync_row_heights() {
            self.rebuild_row_heights_cache(self.row_heights_width);
        }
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
        self.projection_for_row(block, true)
    }

    /// Painting and pointer mapping must use identical concealment, including
    /// search hits inside aliases. Inactive panes do not expose caret syntax.
    pub(super) fn projection_for_row(
        &self,
        block: &pigcode_kb::BlockNode,
        editing: bool,
    ) -> BlockProjection {
        if editing
            && self.active_block == Some(block.id)
            && self.active_edit.preedit().is_some()
            && self.frozen_block == Some(block.id)
            && let Some(frozen) = &self.frozen_projection
        {
            return frozen.clone();
        }
        let active_sel = if self.view_mode == ViewMode::Reading
            || (!editing && !self.is_cross_block_selection())
        {
            None
        } else {
            self.doc.selection_in_block(block.id, self.selection)
        };
        let projection = pigcode_kb::project_block(block, active_sel, self.view_mode);
        if (self.find.open || self.find.line_mark.is_some())
            && self.view_mode != ViewMode::Source
            && let Some(index) = self.doc.block_index(block.id)
            && self.find.hit_is_hidden(index, &projection)
        {
            return pigcode_kb::project_block(block, active_sel, ViewMode::Source);
        }
        projection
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
        // DocumentBuffer already separates the original header. Re-parsing a
        // user's new body here would discard a freshly pasted YAML block.
        self.doc.body_markdown()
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
    pub(super) notified_revision: u64,
}

/// Only a temporary reader can be dismissed when the split is closed.
/// A find reader persists its reading position, never its query.
#[derive(Clone, Copy)]
pub(super) enum Reference {
    Chapter(ChapterPreview),
    Search,
}

/// A heading ordinal alone can point to a different section after a file
/// refresh. Keep the temporary reader dismissible even if its target is lost.
#[derive(Clone, Copy)]
pub(super) struct ChapterPreview {
    pub ordinal: usize,
    pub signature: u64,
    matched: bool,
}

impl ChapterPreview {
    // Only visit heading text when opening or reloading a reference. A
    // paragraph edit may change the line number, but not the destination.
    fn signature(doc: &DocumentBuffer, ordinal: usize) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        for &i in doc.heading_indices().get(..=ordinal)? {
            doc.blocks()[i].raw.hash(&mut hash);
        }
        Some(hash.finish())
    }
}

/// One open tab in the KB workspace (Note editor, Global Graph, or 3-Layout Data View).
pub struct KbTabState {
    pub id: String,
    pub kind: KbTabKind,
    pub host_id: HostId,
    pub kb_id: KbId,
    pub note_key: String,
    pub rel_path: String,
    pub title: String,
    /// Editable Obsidian-style inline document title (canonical filename stem without `.md`).
    pub inline_title_edit: TextEdit,
    pub inline_title_focused: bool,
    /// Guards against duplicate `kb.note.rename` dispatch when `Enter` immediately blurs the title.
    pub(super) pending_rename: Option<super::writes::PendingRename>,
    pub pinned: bool,
    /// Only a temporary comparison can be dismissed on pane merge.
    /// Explicit pinning or editing promotes it to an ordinary tab.
    pub(super) reference: Option<Reference>,
    pub revision: u64,
    pub content_sha256: String,
    pub note_type: Option<String>,
    pub properties: BTreeMap<String, Value>,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    pub dirty: bool,
    pub(super) autosave: Option<super::writes::AutosaveWindow>,
    pub save_in_flight_seq: Option<u64>,
    /// Retain patches until the host acknowledges the exact values sent.
    pub prop_draft: KbPropertyBarDraft,
    pub pending_properties: BTreeMap<String, Value>,
    pub save_after_ack: bool,
    pub close_after_ack: Option<usize>,
    pub next_save_seq: u64,
    /// Preserve both the proposed file name and the operation identity
    /// through a connection failure, including across a minute boundary.
    pub(super) pending_copy: Option<(String, String)>,
    pub last_saved_at: Option<String>,
    pub save_error: Option<String>,
    pub(super) source_missing: bool,
    pub conflict: Option<KbConflictState>,
    pub editor: KbNoteEditorState,
    /// Interactive global graph state when `kind == KbTabKind::GlobalGraph`.
    pub graph: Option<KbGraphCanvasState>,
    /// Interactive 3-layout data view state when `kind == KbTabKind::DataView { .. }`.
    pub data_view: Option<KbDataViewTabState>,
    pub(super) link_check: Option<Box<super::link_check::LinkCheck>>,
    pub(super) tasks: Option<Box<super::tasks::TaskList>>,
    pub(super) upload: Option<Box<super::images::ImageInsert>>,
}

impl KbTabState {
    pub(super) fn mark_chapter(&mut self, ordinal: usize, saved: Option<u64>) {
        let now = ChapterPreview::signature(&self.editor.doc, ordinal);
        let signature = saved.or(now).unwrap_or_default();
        self.reference = Some(Reference::Chapter(ChapterPreview {
            ordinal,
            signature,
            matched: now == Some(signature),
        }));
    }

    pub(super) fn chapter_preview(&self) -> Option<ChapterPreview> {
        match self.reference? {
            Reference::Chapter(chapter) => Some(chapter),
            Reference::Search => None,
        }
    }

    pub(super) fn preview_ordinal(&self) -> Option<usize> {
        self.chapter_preview()
            .filter(|p| p.matched)
            .map(|p| p.ordinal)
    }

    pub(super) fn reference_heading(&self, index: usize) -> bool {
        let ed = &self.editor;
        ed.view_mode == ViewMode::Reading
            && !ed.find.open
            && self
                .preview_ordinal()
                .is_some_and(|ord| ed.doc.heading_indices().get(ord) == Some(&index))
    }

    pub(super) fn preview_target(&self) -> Option<BlockId> {
        let ed = &self.editor;
        if ed.find.open || ed.pending_anchor.is_some() || ed.view_mode != ViewMode::Reading {
            return None;
        }
        ed.visible_row(*ed.doc.heading_indices().get(self.preview_ordinal()?)?)
    }

    /// Builds a note tab from a live `KbNoteDetail` returned by the Host.
    #[must_use]
    pub fn from_detail(id: String, host_id: HostId, kb_id: KbId, detail: KbNoteDetail) -> Self {
        let editor = KbNoteEditorState::from_markdown(&detail.raw_content);
        let stem = filename_stem_from_rel_path(&detail.summary.rel_path);
        let mut inline_title_edit = TextEdit::default();
        inline_title_edit.replace_text(stem.clone());
        Self {
            id,
            kind: KbTabKind::Note,
            host_id,
            kb_id,
            note_key: detail.summary.note_key,
            rel_path: detail.summary.rel_path,
            title: stem,
            inline_title_edit,
            inline_title_focused: false,
            pending_rename: None,
            pinned: false,
            reference: None,
            revision: detail.summary.revision,
            content_sha256: detail.content_sha256,
            note_type: detail.summary.note_type,
            properties: detail.properties,
            tags: detail.summary.tags,
            aliases: detail.summary.aliases,
            diagnostics: detail.diagnostics,
            dirty: false,
            autosave: None,
            save_in_flight_seq: None,
            prop_draft: KbPropertyBarDraft::default(),
            pending_properties: BTreeMap::new(),
            save_after_ack: false,
            close_after_ack: None,
            next_save_seq: 1,
            pending_copy: None,
            last_saved_at: Some(detail.summary.updated_at),
            save_error: None,
            source_missing: false,
            conflict: None,
            editor,
            graph: None,
            data_view: None,
            link_check: None,
            tasks: None,
            upload: None,
        }
    }

    fn tool(
        id: String,
        host_id: HostId,
        kb_id: KbId,
        kind: KbTabKind,
        key: String,
        title: String,
    ) -> Self {
        Self {
            id,
            kind,
            host_id,
            kb_id,
            note_key: key.clone(),
            rel_path: key,
            title,
            inline_title_edit: TextEdit::default(),
            inline_title_focused: false,
            pending_rename: None,
            pinned: false,
            reference: None,
            revision: 0,
            content_sha256: String::new(),
            note_type: None,
            properties: BTreeMap::new(),
            tags: Vec::new(),
            aliases: Vec::new(),
            diagnostics: Vec::new(),
            dirty: false,
            autosave: None,
            save_in_flight_seq: None,
            prop_draft: KbPropertyBarDraft::default(),
            pending_properties: BTreeMap::new(),
            save_after_ack: false,
            close_after_ack: None,
            next_save_seq: 1,
            pending_copy: None,
            last_saved_at: None,
            save_error: None,
            source_missing: false,
            conflict: None,
            editor: KbNoteEditorState::from_markdown(""),
            graph: None,
            data_view: None,
            link_check: None,
            tasks: None,
            upload: None,
        }
    }

    #[must_use]
    pub fn new_global_graph(id: String, host_id: HostId, kb_id: KbId, kb_name: &str) -> Self {
        Self {
            graph: Some(KbGraphCanvasState {
                loading: true,
                ..Default::default()
            }),
            ..Self::tool(
                id,
                host_id,
                kb_id,
                KbTabKind::GlobalGraph,
                "__kb_global_graph__".into(),
                format!("{kb_name} · 关系图谱"),
            )
        }
    }

    pub(super) fn new_tasks(id: String, host_id: HostId, kb_id: KbId) -> Self {
        Self {
            tasks: Some(Box::default()),
            ..Self::tool(
                id,
                host_id,
                kb_id,
                KbTabKind::Tasks,
                "__kb_tasks__".into(),
                "待办事项".into(),
            )
        }
    }

    pub(super) fn new_link_check(id: String, host_id: HostId, kb_id: KbId) -> Self {
        Self {
            link_check: Some(Box::default()),
            ..Self::tool(
                id,
                host_id,
                kb_id,
                KbTabKind::LinkCheck,
                "__kb_link_check__".into(),
                "链接检查".into(),
            )
        }
    }

    /// Builds a center-pane 3-Layout Data View tab for `view`.
    #[must_use]
    pub fn new_data_view(
        id: String,
        host_id: HostId,
        kb_id: KbId,
        slug: Option<String>,
        view: KbDataView,
    ) -> Self {
        let title = view.name.clone();
        let key = format!("__kb_view_{}__", slug.as_deref().unwrap_or("all"));
        Self {
            data_view: Some(KbDataViewTabState {
                board: Default::default(),
                query_generation: 0,
                query_error: None,
                saved_definition: view.clone(),
                saving_definition: false,
                definition_error: None,
                view,
                result: None,
                loading: true,
                filter_popover_open: false,
                confirming_deletion: false,
                sort_popover_open: false,
                filter_text: TextEdit::default(),
                editing_cell: None,
                patches: VecDeque::new(),
                refresh_after_edit: false,
                select_popover: None,
                board_move_menu: None,
                board_drag: None,
            }),
            ..Self::tool(id, host_id, kb_id, KbTabKind::DataView { slug }, key, title)
        }
    }

    // Only a temporary, unedited reference follows the saved paragraph
    // incrementally. A structural change always takes the normal reload
    // path, which also invalidates sections that may no longer exist.
    fn refresh_reference(&mut self, markdown: &str) -> bool {
        if self.reference.is_none()
            || self.pinned
            || self.editor.view_mode != ViewMode::Reading
            || self.has_pending_changes()
            || self.editor.active_block.is_some()
            || self.editor.is_cross_block_selection()
            || self.editor.active_table_cell.is_some()
        {
            return false;
        }
        let ed = &mut self.editor;
        let previous = ed.doc.version();
        let Some(id) = ed.doc.try_reload_paragraph(markdown) else {
            return false;
        };
        ed.derived_version = ed.doc.version();
        ed.update_row_height_for_block(id);
        if let Some(row) = ed.doc.single_block_edit_since(previous) {
            ed.outline_cache.edited_block(&ed.doc, previous, row);
        }
        ed.find.update(&ed.doc, previous);
        ed.hovered_link = None;
        true
    }

    /// Updates tab metadata from a fresh `KbNoteDetail` after save or hot-reload.
    pub fn apply_saved_detail(&mut self, detail: KbNoteDetail, reload_editor: bool) {
        self.pending_copy = None;
        let refresh = reload_editor
            && self.note_key == detail.summary.note_key
            && self.refresh_reference(&detail.raw_content);
        self.note_key = detail.summary.note_key;
        self.rel_path = detail.summary.rel_path;
        let stem = filename_stem_from_rel_path(&self.rel_path);
        self.title = stem.clone();
        if !self.inline_title_focused && self.pending_rename.is_none() {
            self.inline_title_edit.replace_text(stem);
        }
        self.revision = detail.summary.revision;
        self.content_sha256 = detail.content_sha256;
        self.note_type = detail.summary.note_type;
        self.properties = detail.properties;
        self.tags = detail.summary.tags;
        self.aliases = detail.summary.aliases;
        self.diagnostics = detail.diagnostics;
        self.last_saved_at = Some(detail.summary.updated_at);
        self.save_error = None;
        self.source_missing = false;
        self.conflict = None;
        if reload_editor && !refresh {
            self.editor.reload_markdown(&detail.raw_content);
            if let Some(marker) = self.chapter_preview() {
                self.mark_chapter(marker.ordinal, Some(marker.signature));
            }
            self.dirty = false;
            self.autosave = None;
        }
    }
}

/// One editor pane in the split-pane center workspace (0 = primary, 1 = secondary).
#[derive(Debug, Clone, Default)]
pub struct KbPaneState {
    pub tab_ids: Vec<String>,
    pub active_tab_id: Option<String>,
    pub(super) trail: super::navigation::Trail,
    pub(super) tab_widths: super::tab_strip::TabWidths,
}

/// Per-KB cached tree, note index, bookmarks, templates, types, and trash.
#[derive(Debug, Clone, Default)]
pub struct KbDataCache {
    pub tree: Vec<KbTreeNode>,
    pub(super) tree_rows: std::cell::OnceCell<Vec<super::left_pane::TreeRow>>,
    pub(super) tree_version: u64,
    pub(super) settings_pending: usize,
    pub(super) settings_error: Option<String>,
    pub tree_loaded: bool,
    pub tree_error: Option<String>,
    pub reindexing: bool,
    pub total_notes: u64,
    pub expanded_folders: HashSet<String>,
    /// Sorted once per tree revision. Layout checkpoints share the same
    /// immutable paths even when just the caret or scroll offset changes.
    pub(super) folder_snapshot: std::cell::OnceCell<std::sync::Arc<[String]>>,
    pub(super) explicit_folders: bool,
    pub(super) task_overview: Option<pigcode_protocol::kb::KbTaskListResult>,
    pub(super) overview_generation: u64,
    pub(super) pending_refresh: Option<Instant>,
    pub(super) refresh_files: bool,
    pub(super) tag_counts: super::left_pane::TagCatalog,
    pub note_summaries: Vec<KbNoteSummary>,
    pub index_generation: u64,
    pub index_pages: BTreeMap<String, KbNoteSummary>,
    pub bookmarks: Vec<KbBookmarkItem>,
    pub templates: Vec<KbTemplateSummary>,
    pub note_types: Vec<KbNoteType>,
    pub views: Vec<KbDataView>,
    pub trash: Vec<KbTrashItem>,
    pub subscribed: bool,
    pub resubscribe: bool,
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
    pub(super) committed_name: String,
    pub(super) committed_desc: String,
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
    pub committed_daily_template: String,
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
            committed_name: String::new(),
            committed_desc: String::new(),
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
            committed_daily_template: String::new(),
            committed_daily_pattern: "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".into(),
            committed_inbox_dir: "inbox".into(),
            committed_asset_dir: "assets".into(),
        }
    }
}

/// State for the `⌘O` Quick Switcher modal.
#[derive(Debug, Clone, Default)]
pub struct KbQuickSwitcherState {
    pub(super) filter: super::search_filter::Filter,
    pub(super) trigger: Option<String>,
    pub(super) due: Option<Instant>,
    pub(super) queued_open: Option<bool>,
    pub(super) related: bool,
    pub open: bool,
    pub query: TextEdit,
    pub scope_all_kbs: bool,
    pub selected_idx: usize,
    pub generation: u64,
    pub results: Vec<(HostId, KbSearchHit)>,
    pub next_pages: BTreeMap<HostId, pigcode_protocol::kb::KbSearchParams>,
    pub pending_hosts: HashSet<HostId>,
    pub failed_hosts: HashSet<HostId>,
    pub totals: HashMap<HostId, u64>,
    /// Recently opened notes: `(host_id, kb_id, rel_path, title)`.
    pub recent: Vec<(HostId, KbId, String, String)>,
}

/// Property bar inline editing draft state.
#[derive(Debug, Clone, Default)]
pub struct KbPropertyBarDraft {
    pub open_choice: Option<String>,
    pub editing_key: Option<String>,
    pub editing_val: TextEdit,
    pub adding_open: bool,
    pub adding_key: TextEdit,
    pub adding_val: TextEdit,
}

/// Right inspector cached state for the currently focused note.
#[derive(Debug, Clone, Default)]
pub struct KbInspectorState {
    pub open: bool,
    pub width: f32,
    pub tab: KbInspectorTab,
    pub loaded_for_note_key: Option<String>,
    pub loaded_for_kb_id: Option<KbId>,
    pub backlinks: Vec<KbBacklinkItem>,
    pub(super) expanded_backlinks: HashSet<String>,
    pub outlinks: Vec<KbOutlinkItem>,
    pub history: Vec<KbSnapshotSummary>,
    pub selected_snapshot_diff: Option<KbHistoryDiffResult>,
    pub history_loading: bool,
    pub(super) history_failed: bool,
    pub(super) history_revision: Option<u64>,
    pub(super) pending_diff: Option<KbSnapshotId>,
    pub local_graph: KbGraphCanvasState,
}

/// Which internal KB pane splitter is currently being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbSplitterId {
    LeftPane,
    RightInspector,
}

/// Maximum number of decoded image/asset entries kept in memory in `KbWorkspaceState::asset_cache`.
pub const KB_ASSET_CACHE_MAX_ENTRIES: usize = 64;
/// Maximum cumulative byte footprint (64 MiB) kept in `KbWorkspaceState::asset_cache`.
pub const KB_ASSET_CACHE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Root state for the entire Desktop Knowledge Base (`PrimaryNav::KnowledgeBase`) workspace.
pub struct KbWorkspaceState {
    /// All known Knowledge Bases across local + connected remote hosts.
    pub kbs: Vec<KbSummary>,
    /// Do not offer to create a library until the first local response arrives.
    pub registry_loaded: bool,
    pub registry_error: Option<String>,
    pub active_kb_id: Option<KbId>,
    pub active_host_id: Option<HostId>,
    pub caches: HashMap<KbId, KbDataCache>,

    // Left pane state
    pub left_open: bool,
    pub left_width: f32,
    pub(super) library_split: super::left_pane::LibrarySplit,
    pub(super) text_frame: super::editor::TextFrame,
    pub kb_switcher_open: bool,
    pub left_more_menu_open: bool,
    /// Quiet collapsible sections below the file tree (all collapsed by default).
    pub sidebar_bookmarks_open: bool,
    pub sidebar_views_open: bool,
    pub sidebar_tags_open: bool,
    pub sidebar_trash_open: bool,
    pub(super) trash_undo: Option<super::trash::TrashUndo>,
    pub tree_context_menu: Option<KbTreeContextMenu>,
    pub(super) link_menu: Option<super::links::LinkMenu>,
    pub selected_tag: Option<String>,
    pub(super) tag_query: TextEdit,
    pub(super) tag_nav: super::left_pane::TagNavigation,
    pub inline_rename: Option<KbInlineRename>,

    // Instant blank-note creation -> auto-focus inline title handoff
    pub pending_new_blank_note_rel: Option<(KbId, String)>,
    pub pending_focus_inline_title: Option<(usize, String)>,

    // Center workspace: multi-tab + split panes
    pub(super) session: super::session::Session,
    pub(super) pending_exit: Option<(super::writes::ExitIntent, Instant)>,
    pub tabs: Vec<KbTabState>,
    pub panes: [KbPaneState; 2],
    pub(super) last_tab_by_library: HashMap<KbId, String>,
    pub active_pane: usize,
    pub split_mode: KbSplitMode,
    pub(super) split: super::split::SplitState,
    pub pane_more_menu_open: Option<usize>,
    pub(crate) tab_picker: Option<usize>,
    pub next_tab_seq: u64,

    pub type_menu_for: Option<String>,

    // Right collapsible inspector
    pub inspector: KbInspectorState,

    // Settings panel & management modals
    pub settings_open: bool,
    pub settings_tab: KbSettingsTab,
    pub manage_modal: Option<KbManageModal>,
    pub draft: KbManageDraft,
    pub view_create_draft: KbViewCreateDraft,
    pub type_editor_draft: KbTypeEditorDraft,
    pub template_apply_draft: KbTemplateApplyDraft,
    pub import_modal: KbImportModalState,

    // Slice 6: Thread -> KB Distill modal & Batch KB Diff Approval state
    pub distill: KbDistillModalState,
    pub approval_ui: KbApprovalUiState,

    // `⌘O` Quick Switcher
    pub quick_switcher: KbQuickSwitcherState,
    pub(crate) ask: super::ask::Panel,
    pub(crate) review: Box<super::review::Panel>,
    pub(crate) setup: Option<Box<super::setup::Panel>>,
    pub(super) mention_lookup: super::mentions::Lookup,
    pub(crate) capture: super::capture::Capture,
    pub(crate) deadline: Option<super::deadline::Deadline>,
    pub(super) task_day: Option<chrono::NaiveDate>,
    pub(super) local: Box<super::local::LocalBook>,

    // Local in-memory asset & embed caches (bounded LRU/FIFO by entry count and total bytes)
    pub asset_cache: HashMap<(KbId, String), KbCachedAsset>,
    pub asset_cache_order: VecDeque<(KbId, String)>,
    pub asset_cache_bytes: u64,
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
            registry_loaded: false,
            registry_error: None,
            active_kb_id: None,
            active_host_id: None,
            caches: HashMap::new(),
            left_open: true,
            left_width: KB_LEFT_DEFAULT_W,
            library_split: Default::default(),
            text_frame: Default::default(),
            kb_switcher_open: false,
            left_more_menu_open: false,
            sidebar_bookmarks_open: false,
            sidebar_views_open: false,
            sidebar_tags_open: false,
            sidebar_trash_open: false,
            trash_undo: None,
            tree_context_menu: None,
            link_menu: None,
            selected_tag: None,
            tag_query: TextEdit::default(),
            tag_nav: Default::default(),
            inline_rename: None,
            pending_new_blank_note_rel: None,
            pending_focus_inline_title: None,
            session: Default::default(),
            pending_exit: None,
            tabs: Vec::new(),
            panes: [KbPaneState::default(), KbPaneState::default()],
            last_tab_by_library: HashMap::new(),
            active_pane: 0,
            split_mode: KbSplitMode::Single,
            split: Default::default(),
            pane_more_menu_open: None,
            tab_picker: None,
            next_tab_seq: 1,
            type_menu_for: None,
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
            view_create_draft: KbViewCreateDraft::default(),
            type_editor_draft: KbTypeEditorDraft::default(),
            template_apply_draft: KbTemplateApplyDraft::default(),
            import_modal: KbImportModalState::default(),
            distill: KbDistillModalState::default(),
            approval_ui: KbApprovalUiState::default(),
            quick_switcher: KbQuickSwitcherState::default(),
            ask: Default::default(),
            review: Default::default(),
            setup: None,
            mention_lookup: Default::default(),
            capture: Default::default(),
            deadline: None,
            task_day: None,
            local: Default::default(),
            asset_cache: HashMap::new(),
            asset_cache_order: VecDeque::new(),
            asset_cache_bytes: 0,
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
    pub(crate) fn modal_busy(&self) -> bool {
        match self.manage_modal {
            Some(KbManageModal::ImportExternal) => self.import_modal.importing,
            Some(KbManageModal::ApplyTemplate) => self.template_apply_draft.pending.is_some(),
            _ => false,
        }
    }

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
        let tid = self.panes.get(pane_idx)?.active_tab_id.as_deref()?;
        self.tabs.iter_mut().find(|tab| tab.id == tid)
    }

    /// Returns the currently focused tab across the active split pane.
    #[must_use]
    pub fn focused_tab(&self) -> Option<&KbTabState> {
        self.pane_active_tab(self.active_pane)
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

    /// Inserts or refreshes a cached asset entry, evicting oldest entries once
    /// `KB_ASSET_CACHE_MAX_ENTRIES` or `KB_ASSET_CACHE_MAX_BYTES` is exceeded.
    pub fn insert_cached_asset(&mut self, key: (KbId, String), entry: KbCachedAsset) {
        if let Some(prev) = self.asset_cache.remove(&key) {
            self.asset_cache_bytes = self.asset_cache_bytes.saturating_sub(prev.byte_size);
            self.asset_cache_order.retain(|k| k != &key);
        }
        self.asset_cache_bytes = self.asset_cache_bytes.saturating_add(entry.byte_size);
        self.asset_cache.insert(key.clone(), entry);
        self.asset_cache_order.push_back(key);

        while self.asset_cache.len() > KB_ASSET_CACHE_MAX_ENTRIES
            || (self.asset_cache_bytes > KB_ASSET_CACHE_MAX_BYTES && self.asset_cache.len() > 1)
        {
            let Some(oldest) = self.asset_cache_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.asset_cache.remove(&oldest) {
                self.asset_cache_bytes = self.asset_cache_bytes.saturating_sub(removed.byte_size);
            }
        }
    }

    /// Drops all cached assets belonging to an unregistered Knowledge Base.
    pub fn evict_cached_assets_for_kb(&mut self, kb_id: &KbId) {
        self.asset_cache.retain(|(kid, _), entry| {
            if kid == kb_id {
                self.asset_cache_bytes = self.asset_cache_bytes.saturating_sub(entry.byte_size);
                false
            } else {
                true
            }
        });
        self.asset_cache_order.retain(|(kid, _)| kid != kb_id);
        self.loading_assets.retain(|(kid, _)| kid != kb_id);
        self.failed_assets.retain(|(kid, _), _| kid != kb_id);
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
