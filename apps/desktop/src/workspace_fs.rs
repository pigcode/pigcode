//! Real local workspace filesystem browser & multi-format file viewer state for the right workbench.
//!
//! Supports:
//! - Live directory explorer with search index & file-kind detection.
//! - Precomputed per-line syntax highlighting (`rune_kit::syntax::lang_for_path` + `highlight`)
//!   up to `512 KiB` / `2000` display lines with tab expansion and stable horizontal width estimates.
//! - Rich Markdown metadata (YAML frontmatter key/value parsing + body split).
//! - RFC-4180 CSV / TSV table parsing (quoted fields, escaped quotes, capped at `500` rows).
//! - Raster image & SVG decoding via `rune::ImageCache` + interactive `rune_kit::StageZoom`.
//! - 1-based line selection (`L12` / `L12–L28`), word-wrap toggle, and Unicode-safe in-file find.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rune::{Image, ImageCache, TextEdit, Tx};
use rune_kit::StageZoom;
use rune_kit::syntax::{Highlight, highlight as syntax_highlight, lang_for_path};

const IGNORED_NAMES: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".DS_Store",
    ".idea",
    ".vscode",
    "dist",
    "build",
    ".next",
    ".turbo",
];

pub const MAX_FILE_BYTES: u64 = 512 * 1024;
pub const MAX_DISPLAY_LINES: usize = 2000;
pub const MAX_CSV_ROWS: usize = 500;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INDEX_FILES: usize = 800;
const MAX_INDEX_DEPTH: usize = 6;
const MAX_GIT_DIFF_BYTES: usize = 160 * 1024;

pub const FILE_EXPLORER_DEFAULT_W: f32 = 220.0;
pub const FILE_EXPLORER_MIN_W: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Code,
    Markdown,
    Image,
    Svg,
    Csv,
    Tsv,
    Binary,
}

impl FileKind {
    /// Whether this file kind supports toggling between a rich preview and raw/highlighted source.
    #[must_use]
    pub const fn supports_preview_toggle(self) -> bool {
        matches!(self, Self::Markdown | Self::Svg | Self::Csv | Self::Tsv)
    }

    #[must_use]
    pub const fn is_image_like(self) -> bool {
        matches!(self, Self::Image | Self::Svg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    pub line_idx: usize,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Debug, Clone)]
pub struct LoadedFile {
    pub byte_size: u64,
    pub content: String,
    pub lines: Vec<String>,
    pub expanded_lines: Vec<String>,
    pub line_highlights: Vec<Vec<Highlight>>,
    pub max_line_chars: usize,
    pub total_lines: usize,
    pub kind: FileKind,
    pub language: Option<String>,
    pub language_label: String,
    pub frontmatter: Vec<(String, String)>,
    pub markdown_body: String,
    pub csv_rows: Vec<Vec<String>>,
    pub csv_total_rows: usize,
    pub is_binary: bool,
    pub truncated: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FileDraft {
    pub edit: TextEdit,
    pub original: String,
    pub dirty: bool,
}

/// Lives only while a local file tree is visible. Dropping the sender stops
/// the metadata worker, so parked assistants never keep polling their folders.
pub(crate) struct VisibleTreeWatch {
    root: PathBuf,
    expanded: HashSet<String>,
    changed: Arc<std::sync::atomic::AtomicBool>,
    _stop: std::sync::mpsc::Sender<()>,
}

impl VisibleTreeWatch {
    pub fn matches(&self, files: &WorkspaceFilesState) -> bool {
        self.root == files.root && self.expanded == files.expanded_dirs
    }

    pub fn take_change(&self) -> bool {
        self.changed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    pub fn start(files: &WorkspaceFilesState, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        use std::sync::mpsc;
        let mut dirs = vec![files.root.clone()];
        dirs.extend(
            files
                .expanded_dirs
                .iter()
                .filter(|dir| files.stays_in_assistant_root(dir))
                .map(|dir| files.root.join(dir)),
        );
        let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dirty = changed.clone();
        let (stop, stopped) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("pigcode-file-tree".into())
            .spawn(move || {
                let timestamps = || {
                    dirs.iter()
                        .map(|dir| fs::metadata(dir).and_then(|m| m.modified()).ok())
                        .collect::<Vec<_>>()
                };
                let mut last = timestamps();
                // Pair the first sample with a refresh so changes made while hidden
                // or while the watch was being attached are also observed.
                dirty.store(true, std::sync::atomic::Ordering::Release);
                wake();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(std::time::Duration::from_millis(600))
                {
                    let next = timestamps();
                    if next != last {
                        last = next;
                        dirty.store(true, std::sync::atomic::Ordering::Release);
                        wake();
                    }
                }
            });
        if worker.is_err() {
            // Still refresh once on entry if the OS cannot start another worker.
            changed.store(true, std::sync::atomic::Ordering::Release);
        }
        Self {
            root: files.root.clone(),
            expanded: files.expanded_dirs.clone(),
            changed,
            _stop: stop,
        }
    }
}

pub struct WorkspaceFilesState {
    pub root: PathBuf,
    pub root_name: String,
    pub assistant_root: bool,
    pub dir_cache: HashMap<String, Vec<DirEntryInfo>>,
    pub expanded_dirs: HashSet<String>,
    pub search_edit: TextEdit,
    pub all_files_index: Vec<String>,
    pub explorer_open: bool,
    pub explorer_width: f32,
    pub explorer_drag_origin_w: Option<f32>,
    pub selected_path: Option<String>,
    pub markdown_preview: bool,
    pub wrap_lines: Option<bool>,
    pub selected_lines: Option<(usize, usize)>,
    pub find_open: bool,
    pub find_query: TextEdit,
    pub find_active_idx: usize,
    pub drafts: HashMap<String, FileDraft>,
    pub editing_paths: HashSet<String>,
    pub pending_close_dirty_tab: Option<String>,
    pub file_cache: HashMap<String, LoadedFile>,
    pub image_cache: ImageCache,
    pub image_handles: HashMap<String, Image>,
    pub image_zoom: StageZoom,
    pub image_stage_size: [f32; 2],
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for WorkspaceFilesState {
    fn default() -> Self {
        Self::from_root(detect_workspace_root())
    }
}

impl WorkspaceFilesState {
    fn new_image_cache(wake: Option<&Arc<dyn Fn() + Send + Sync>>) -> ImageCache {
        match wake {
            Some(cb) => ImageCache::new(Arc::clone(cb)),
            None => ImageCache::new(Arc::new(|| {})),
        }
    }

    /// Lightweight empty state with zero filesystem I/O (used before the first live frame).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            root: PathBuf::new(),
            root_name: "未选择项目".into(),
            assistant_root: false,
            dir_cache: HashMap::new(),
            expanded_dirs: HashSet::new(),
            search_edit: TextEdit::new(""),
            all_files_index: Vec::new(),
            explorer_open: true,
            explorer_width: FILE_EXPLORER_DEFAULT_W,
            explorer_drag_origin_w: None,
            selected_path: None,
            markdown_preview: true,
            wrap_lines: None,
            selected_lines: None,
            find_open: false,
            find_query: TextEdit::new(""),
            find_active_idx: 0,
            drafts: HashMap::new(),
            editing_paths: HashSet::new(),
            pending_close_dirty_tab: None,
            file_cache: HashMap::new(),
            image_cache: Self::new_image_cache(None),
            image_handles: HashMap::new(),
            image_zoom: StageZoom::default(),
            image_stage_size: [520.0, 420.0],
            wake_cb: None,
        }
    }

    pub fn with_entries(root: PathBuf, entries: Vec<DirEntryInfo>) -> Self {
        let root_name = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("workspace")
            .to_owned();
        let mut state = Self::empty();
        state.root = root;
        state.assistant_root = true;
        state.root_name = root_name;
        state.dir_cache.insert(String::new(), entries);
        state
    }

    pub fn from_root(root: PathBuf) -> Self {
        let root_name = root
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace")
            .to_owned();

        let mut state = Self {
            root,
            root_name,
            assistant_root: false,
            dir_cache: HashMap::new(),
            expanded_dirs: HashSet::new(),
            search_edit: TextEdit::new(""),
            all_files_index: Vec::new(),
            explorer_open: true,
            explorer_width: FILE_EXPLORER_DEFAULT_W,
            explorer_drag_origin_w: None,
            selected_path: None,
            markdown_preview: true,
            wrap_lines: None,
            selected_lines: None,
            find_open: false,
            find_query: TextEdit::new(""),
            find_active_idx: 0,
            drafts: HashMap::new(),
            editing_paths: HashSet::new(),
            pending_close_dirty_tab: None,
            file_cache: HashMap::new(),
            image_cache: Self::new_image_cache(None),
            image_handles: HashMap::new(),
            image_zoom: StageZoom::default(),
            image_stage_size: [520.0, 420.0],
            wake_cb: None,
        };

        let root_entries = state.load_dir("");
        // Pick README.md, Cargo.toml, or the first file in root as the initial selection.
        let initial = root_entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case("README.md"))
            .or_else(|| {
                root_entries
                    .iter()
                    .find(|e| !e.is_dir && e.name == "Cargo.toml")
            })
            .or_else(|| root_entries.iter().find(|e| !e.is_dir))
            .map(|e| e.rel_path.clone());

        if let Some(path) = initial {
            state.select_file(&path);
        }

        state
    }

    /// Attaches the Rune window wake callback so asynchronous image decodes repaint immediately.
    pub fn attach_wake_cb(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.image_cache = ImageCache::new(Arc::clone(&wake));
        self.wake_cb = Some(wake);
        self.image_handles.clear();
        if let Some(path) = self.selected_path.clone()
            && self
                .file_cache
                .get(&path)
                .is_some_and(|f| f.kind.is_image_like())
        {
            let _ = self.ensure_image_loaded(&path);
        }
    }

    #[must_use]
    pub fn wake_cb(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.wake_cb.clone()
    }

    /// Re-read directory membership without replacing editor buffers or the visible preview.
    pub fn refresh_tree(&mut self) {
        if self.root.as_os_str().is_empty() {
            return;
        }
        self.dir_cache.clear();
        self.all_files_index.clear();
        let _ = self.load_dir("");
        let expanded: Vec<String> = self.expanded_dirs.iter().cloned().collect();
        for dir in expanded {
            let _ = self.load_dir(&dir);
        }
        if !self.search_edit.text.trim().is_empty() {
            self.ensure_search_index();
        }
    }

    pub fn refresh(&mut self) {
        self.refresh_tree();
        self.file_cache.clear();
        self.image_handles.clear();
        if let Some(path) = self.selected_path.clone() {
            self.ensure_loaded(&path);
        }
    }

    pub fn set_explorer_width(&mut self, width: f32, container_w: f32) {
        let max_w = (container_w * 0.5).clamp(180.0, 420.0);
        self.explorer_width = width.clamp(FILE_EXPLORER_MIN_W, max_w);
    }

    #[must_use]
    pub fn clamped_explorer_width(&self, container_w: f32) -> f32 {
        let max_w = (container_w * 0.5).clamp(180.0, 420.0);
        self.explorer_width.clamp(FILE_EXPLORER_MIN_W, max_w)
    }

    pub fn toggle_dir(&mut self, rel_path: &str) {
        if self.expanded_dirs.contains(rel_path) {
            self.expanded_dirs.remove(rel_path);
        } else {
            self.expanded_dirs.insert(rel_path.to_owned());
            if !self.dir_cache.contains_key(rel_path) {
                let _ = self.load_dir(rel_path);
            }
        }
    }

    pub fn reveal_dir(&mut self, rel_path: &str) {
        self.explorer_open = true;
        if rel_path.is_empty() {
            return;
        }
        let mut accum = String::new();
        for seg in rel_path.split('/').filter(|s| !s.is_empty()) {
            if !accum.is_empty() {
                accum.push('/');
            }
            accum.push_str(seg);
            self.expanded_dirs.insert(accum.clone());
            if !self.dir_cache.contains_key(&accum) {
                let _ = self.load_dir(&accum);
            }
        }
    }

    /// Ensures the flat relative-path search index is populated and returns it (used by `@` mentions).
    pub fn file_index_paths(&mut self) -> &[String] {
        self.ensure_search_index();
        &self.all_files_index
    }

    pub fn select_file(&mut self, rel_path: &str) {
        if self.selected_path.as_deref() != Some(rel_path) {
            self.selected_lines = None;
            self.find_active_idx = 0;
            self.image_zoom = StageZoom::default();
        }
        self.selected_path = Some(rel_path.to_owned());
        self.ensure_loaded(rel_path);
    }

    fn stays_in_assistant_root(&self, rel_path: &str) -> bool {
        if !self.assistant_root {
            return true;
        }
        let rel = Path::new(rel_path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return false;
        }
        let Ok(root) = fs::canonicalize(&self.root) else {
            return false;
        };
        fs::canonicalize(root.join(rel)).is_ok_and(|target| target.starts_with(&root))
    }

    pub fn ensure_loaded(&mut self, rel_path: &str) {
        if !self.file_cache.contains_key(rel_path) {
            let loaded = if self.stays_in_assistant_root(rel_path) {
                read_workspace_file(&self.root, rel_path)
            } else {
                empty_loaded_error(rel_path, 0, "文件位于助手工作区之外".into())
            };
            self.file_cache.insert(rel_path.to_owned(), loaded);
        }
        if self
            .file_cache
            .get(rel_path)
            .is_some_and(|f| f.kind.is_image_like() && f.error.is_none())
        {
            let _ = self.ensure_image_loaded(rel_path);
        }
    }

    pub fn ensure_image_loaded(&mut self, rel_path: &str) -> Option<Image> {
        if !self.stays_in_assistant_root(rel_path) {
            return None;
        }
        if let Some(existing) = self.image_handles.get(rel_path) {
            return Some(existing.clone());
        }
        let full = self.root.join(rel_path);
        let meta = fs::metadata(&full).ok()?;
        if meta.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let bytes = fs::read(&full).ok()?;
        let img = if is_svg_path(rel_path) {
            self.image_cache.svg(bytes, 1024.0, 2.0)
        } else {
            self.image_cache.load(bytes)
        };
        self.image_handles.insert(rel_path.to_owned(), img.clone());
        Some(img)
    }

    /// Synchronously waits for an image or SVG file to finish decoding (for headless tests/snaps).
    #[allow(dead_code)]
    pub fn wait_image_loaded(&mut self, rel_path: &str) -> Option<[u32; 2]> {
        let img = self.ensure_image_loaded(rel_path)?;
        img.wait().ok()
    }

    #[must_use]
    pub fn image_handle(&self, rel_path: &str) -> Option<&Image> {
        self.image_handles.get(rel_path)
    }

    pub fn loaded_file(&self, rel_path: &str) -> Option<&LoadedFile> {
        self.file_cache.get(rel_path)
    }

    /// Whether `rel_path` is a loaded, non-truncated, text-backed file eligible for inline editing.
    #[must_use]
    pub fn is_editable_file(&self, rel_path: &str) -> bool {
        let Some(f) = self.loaded_file(rel_path) else {
            return false;
        };
        f.error.is_none()
            && !f.truncated
            && matches!(
                f.kind,
                FileKind::Code | FileKind::Markdown | FileKind::Svg | FileKind::Csv | FileKind::Tsv
            )
            && (!f.is_binary || f.kind == FileKind::Svg)
    }

    #[must_use]
    pub fn is_editing(&self, rel_path: &str) -> bool {
        self.editing_paths.contains(rel_path)
    }

    #[must_use]
    pub fn is_dirty(&self, rel_path: &str) -> bool {
        self.drafts.get(rel_path).is_some_and(|d| d.dirty)
    }

    /// Enters inline edit mode for `rel_path`, seeding a `FileDraft` if none exists yet.
    pub fn start_editing(&mut self, rel_path: &str) -> bool {
        self.ensure_loaded(rel_path);
        if !self.is_editable_file(rel_path) {
            return false;
        }
        if !self.drafts.contains_key(rel_path)
            && let Some(content) = self.loaded_file(rel_path).map(|f| f.content.clone())
        {
            let mut edit = TextEdit::new(&content);
            edit.focused = true;
            self.drafts.insert(
                rel_path.to_owned(),
                FileDraft {
                    edit,
                    original: content,
                    dirty: false,
                },
            );
        }
        self.editing_paths.insert(rel_path.to_owned());
        self.find_open = false;
        true
    }

    /// Exits inline edit mode for `rel_path` (cleaning up unmodified drafts while keeping dirty ones).
    pub fn stop_editing(&mut self, rel_path: &str) {
        self.editing_paths.remove(rel_path);
        if self.drafts.get(rel_path).is_some_and(|d| !d.dirty) {
            self.drafts.remove(rel_path);
        }
    }

    fn clear_pending_close_if_clean(&mut self, rel_path: &str) {
        if self.is_dirty(rel_path) {
            return;
        }
        let matches_pending = match self.pending_close_dirty_tab.as_deref() {
            Some("tab:files") => self.selected_path.as_deref() == Some(rel_path),
            Some(id) => id.strip_prefix("tab:file:") == Some(rel_path),
            None => false,
        };
        if matches_pending {
            self.pending_close_dirty_tab = None;
        }
    }

    /// Recomputes `dirty` after edits to `draft.edit.text`.
    pub fn sync_draft_dirty(&mut self, rel_path: &str) {
        if let Some(draft) = self.drafts.get_mut(rel_path) {
            draft.dirty = draft.edit.text != draft.original;
        }
        self.clear_pending_close_if_clean(rel_path);
    }

    /// Discards unsaved edits for `rel_path` and exits edit mode.
    pub fn discard_draft(&mut self, rel_path: &str) {
        self.drafts.remove(rel_path);
        self.editing_paths.remove(rel_path);
        self.clear_pending_close_if_clean(rel_path);
    }

    /// Validates that `rel_path` resolves strictly inside `self.root` (blocking path traversal
    /// and live or dangling symlink escapes) and writes the active draft to disk, reloading cached
    /// syntax spans.
    pub fn save_draft(&mut self, rel_path: &str) -> Result<String, String> {
        let Some(new_content) = self.drafts.get(rel_path).map(|d| d.edit.text.clone()) else {
            return Err("没有可保存的草稿".into());
        };
        let rel = Path::new(rel_path);
        if rel_path.is_empty()
            || rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err("拒绝写入工作区目录之外的路径".into());
        }
        let canon_root =
            fs::canonicalize(&self.root).map_err(|e| format!("无法解析工作区根目录：{e}"))?;
        let target = self.root.join(rel);
        let parent = target
            .parent()
            .ok_or_else(|| "无效的目标文件路径".to_owned())?;
        let canon_parent =
            fs::canonicalize(parent).map_err(|e| format!("目标目录不存在或无权访问：{e}"))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err("拒绝写入工作区目录之外的路径".into());
        }
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                let canon_target = fs::canonicalize(&target).map_err(|e| {
                    if meta.file_type().is_symlink() {
                        "拒绝通过悬空符号链接写入文件".to_owned()
                    } else {
                        format!("无法校验目标路径：{e}")
                    }
                })?;
                if !canon_target.starts_with(&canon_root) {
                    return Err("拒绝通过符号链接写入工作区目录之外".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("无法校验目标路径：{e}")),
        }

        fs::write(&target, new_content.as_bytes()).map_err(|e| format!("保存文件失败：{e}"))?;

        if let Some(draft) = self.drafts.get_mut(rel_path) {
            draft.original = new_content;
            draft.dirty = false;
        }
        self.clear_pending_close_if_clean(rel_path);
        self.file_cache.remove(rel_path);
        self.image_handles.remove(rel_path);
        self.ensure_loaded(rel_path);
        let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path).to_owned();
        Ok(file_name)
    }

    /// Effective word-wrap mode: user override if set, else wrapped for prose/Markdown/plain text
    /// and unwrapped (with sticky gutter + horizontal scroll) for structured code/SVG/CSV.
    #[must_use]
    pub fn effective_wrap(&self, file: &LoadedFile) -> bool {
        self.wrap_lines.unwrap_or_else(|| {
            matches!(file.kind, FileKind::Markdown)
                || (matches!(file.kind, FileKind::Code) && file.language.is_none())
        })
    }

    pub fn toggle_wrap(&mut self, file: &LoadedFile) {
        self.wrap_lines = Some(!self.effective_wrap(file));
    }

    /// Click on a 1-based line number: single-click selects (or toggles off if already the sole
    /// selected line); Shift-click extends a range from the anchor line.
    pub fn click_line_number(&mut self, line_no: usize, shift: bool) {
        if line_no == 0 {
            return;
        }
        if shift {
            if let Some((anchor, _)) = self.selected_lines {
                self.selected_lines = Some((anchor, line_no));
            } else {
                self.selected_lines = Some((line_no, line_no));
            }
            return;
        }
        if self.selected_lines == Some((line_no, line_no)) {
            self.selected_lines = None;
        } else {
            self.selected_lines = Some((line_no, line_no));
        }
    }

    pub fn clear_line_selection(&mut self) {
        self.selected_lines = None;
    }

    #[must_use]
    pub fn selected_line_range(&self) -> Option<(usize, usize)> {
        self.selected_lines.map(|(a, b)| (a.min(b), a.max(b)))
    }

    #[must_use]
    pub fn selected_line_badge(&self) -> Option<String> {
        let (start, end) = self.selected_line_range()?;
        if start == end {
            Some(format!("L{start}"))
        } else {
            Some(format!("L{start}–L{end}"))
        }
    }

    /// Returns selected lines joined by `\n` when a line selection is active, otherwise full file content.
    #[must_use]
    pub fn copy_text_for_file(&self, rel_path: &str) -> Option<String> {
        let file = self.loaded_file(rel_path)?;
        if file.is_binary && file.kind != FileKind::Svg {
            return None;
        }
        if let Some((start, end)) = self.selected_line_range()
            && !file.lines.is_empty()
        {
            let lo = start.saturating_sub(1).min(file.lines.len());
            let hi = end.min(file.lines.len());
            if lo < hi {
                return Some(file.lines[lo..hi].join("\n"));
            }
        }
        Some(file.content.clone())
    }

    pub fn open_find(&mut self, tx: &mut Tx) {
        self.find_open = true;
        self.find_query.focused = true;
        tx.focus_when_shown("wb_files_find_input", false);
    }

    pub fn close_find(&mut self) {
        self.find_open = false;
        self.find_query.focused = false;
    }

    #[must_use]
    pub fn find_matches(&self, rel_path: &str) -> Vec<FindMatch> {
        let query = self.find_query.text.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let Some(file) = self.loaded_file(rel_path) else {
            return Vec::new();
        };
        let query_lower = query.to_lowercase();
        if query_lower.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (line_idx, line) in file.expanded_lines.iter().enumerate() {
            for (byte_start, byte_end) in find_matches_in_line(line, &query_lower) {
                out.push(FindMatch {
                    line_idx,
                    byte_start,
                    byte_end,
                });
            }
        }
        out
    }

    pub fn step_find(&mut self, rel_path: &str, delta: isize, tx: &mut Tx) {
        let matches = self.find_matches(rel_path);
        if matches.is_empty() {
            self.find_active_idx = 0;
            return;
        }
        let len = matches.len() as isize;
        let cur = (self.find_active_idx.min(matches.len() - 1)) as isize;
        let next = ((cur + delta).rem_euclid(len)) as usize;
        self.find_active_idx = next;
        let line_no = matches[next].line_idx + 1;
        tx.scroll_key_to(format!("wb-code-line-{line_no}"), 0.35);
    }

    pub fn jump_to_active_find(&mut self, rel_path: &str, tx: &mut Tx) {
        let matches = self.find_matches(rel_path);
        if matches.is_empty() {
            self.find_active_idx = 0;
            return;
        }
        if self.find_active_idx >= matches.len() {
            self.find_active_idx = 0;
        }
        let line_no = matches[self.find_active_idx].line_idx + 1;
        tx.scroll_key_to(format!("wb-code-line-{line_no}"), 0.35);
    }

    pub fn ensure_search_index(&mut self) {
        if self.root.as_os_str().is_empty() || !self.all_files_index.is_empty() {
            return;
        }
        let mut out = Vec::new();
        collect_files_recursive(&self.root, "", 0, &mut out);
        self.all_files_index = out;
    }

    /// Flattened visible rows `(entry, depth)` for either the search filter or the expanded tree.
    #[must_use]
    pub fn visible_tree_rows(&self) -> Vec<(DirEntryInfo, usize)> {
        let query = self.search_edit.text.trim().to_lowercase();
        if !query.is_empty() {
            let mut results = Vec::new();
            for rel in &self.all_files_index {
                if rel.to_lowercase().contains(&query) {
                    let name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
                    results.push((
                        DirEntryInfo {
                            name,
                            rel_path: rel.clone(),
                            is_dir: false,
                        },
                        0,
                    ));
                    if results.len() >= 80 {
                        break;
                    }
                }
            }
            // Fall back to already-cached tree entries if the index hasn't been populated yet.
            if results.is_empty() && self.all_files_index.is_empty() {
                for entries in self.dir_cache.values() {
                    for e in entries {
                        if !e.is_dir && e.rel_path.to_lowercase().contains(&query) {
                            results.push((e.clone(), 0));
                        }
                    }
                }
            }
            return results;
        }

        let mut rows = Vec::new();
        self.push_dir_rows("", 0, &mut rows);
        rows
    }

    fn push_dir_rows(&self, dir_rel: &str, depth: usize, out: &mut Vec<(DirEntryInfo, usize)>) {
        let Some(entries) = self.dir_cache.get(dir_rel) else {
            return;
        };
        for entry in entries {
            out.push((entry.clone(), depth));
            if entry.is_dir && self.expanded_dirs.contains(&entry.rel_path) {
                self.push_dir_rows(&entry.rel_path, depth + 1, out);
            }
        }
    }

    fn load_dir(&mut self, dir_rel: &str) -> Vec<DirEntryInfo> {
        if !self.stays_in_assistant_root(dir_rel) {
            return Vec::new();
        }
        let entries = read_directory_entries(&self.root, dir_rel);
        self.dir_cache.insert(dir_rel.to_owned(), entries.clone());
        entries
    }
}

pub(crate) fn read_directory_entries(root: &Path, dir_rel: &str) -> Vec<DirEntryInfo> {
    let full = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir_rel)
    };
    let mut entries = Vec::new();
    if let Ok(read_dir) = fs::read_dir(&full) {
        for item in read_dir.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if is_ignored(&name) {
                continue;
            }
            let is_dir = item.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            let rel_path = if dir_rel.is_empty() {
                name.clone()
            } else {
                format!("{dir_rel}/{name}")
            };
            entries.push(DirEntryInfo {
                name,
                rel_path,
                is_dir,
            });
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries
}

/// Detects the active Pigcode repository root cleanly whether launched from the aggregate
/// workspace (`pigcode-workspace/`), inside `pigcode/`, or via `cargo test`.
#[must_use]
pub fn detect_workspace_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("Cargo.toml").is_file() && cwd.join("apps/desktop").is_dir() {
            return cwd;
        }
        let nested = cwd.join("pigcode");
        if nested.join("Cargo.toml").is_file() && nested.join("apps/desktop").is_dir() {
            return nested;
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent().and_then(Path::parent)
        && repo_root.join("Cargo.toml").is_file()
    {
        return repo_root.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn is_ignored(name: &str) -> bool {
    IGNORED_NAMES.contains(&name)
}

fn collect_files_recursive(root: &Path, dir_rel: &str, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_INDEX_DEPTH || out.len() >= MAX_INDEX_FILES {
        return;
    }
    let full = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir_rel)
    };
    let Ok(read_dir) = fs::read_dir(&full) else {
        return;
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_ignored(&name) {
            continue;
        }
        let rel = if dir_rel.is_empty() {
            name
        } else {
            format!("{dir_rel}/{name}")
        };
        if item.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
            dirs.push(rel);
        } else {
            files.push(rel);
        }
    }
    files.sort();
    dirs.sort();
    for f in files {
        out.push(f);
        if out.len() >= MAX_INDEX_FILES {
            return;
        }
    }
    for d in dirs {
        collect_files_recursive(root, &d, depth + 1, out);
        if out.len() >= MAX_INDEX_FILES {
            return;
        }
    }
}

fn empty_loaded_error(rel_path: &str, byte_size: u64, error: String) -> LoadedFile {
    let kind = classify_path_kind(rel_path);
    let language = detect_language_for_path(rel_path, kind);
    let language_label = display_language_label(rel_path, kind, language.as_deref());
    LoadedFile {
        byte_size,
        content: String::new(),
        lines: Vec::new(),
        expanded_lines: Vec::new(),
        line_highlights: Vec::new(),
        max_line_chars: 0,
        total_lines: 0,
        kind,
        language,
        language_label,
        frontmatter: Vec::new(),
        markdown_body: String::new(),
        csv_rows: Vec::new(),
        csv_total_rows: 0,
        is_binary: false,
        truncated: false,
        error: Some(error),
    }
}

fn read_workspace_file(root: &Path, rel_path: &str) -> LoadedFile {
    let full = root.join(rel_path);
    let initial_kind = classify_path_kind(rel_path);
    let meta = match fs::metadata(&full) {
        Ok(m) => m,
        Err(err) => return empty_loaded_error(rel_path, 0, format!("无法读取文件：{err}")),
    };

    let byte_size = meta.len();

    // Raster image files bypass text/NUL decoding and load directly into `ImageCache`.
    if initial_kind == FileKind::Image {
        let error = (byte_size > MAX_IMAGE_BYTES).then(|| {
            format!(
                "图片体积过大（{}），超过预览上限 {}",
                format_byte_size(byte_size),
                format_byte_size(MAX_IMAGE_BYTES)
            )
        });
        return LoadedFile {
            byte_size,
            content: String::new(),
            lines: Vec::new(),
            expanded_lines: Vec::new(),
            line_highlights: Vec::new(),
            max_line_chars: 0,
            total_lines: 0,
            kind: FileKind::Image,
            language: None,
            language_label: display_language_label(rel_path, FileKind::Image, None),
            frontmatter: Vec::new(),
            markdown_body: String::new(),
            csv_rows: Vec::new(),
            csv_total_rows: 0,
            is_binary: true,
            truncated: false,
            error,
        };
    }

    let bytes = match fs::read(&full) {
        Ok(b) => b,
        Err(err) => return empty_loaded_error(rel_path, byte_size, format!("无法读取文件：{err}")),
    };

    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return LoadedFile {
            byte_size,
            content: String::new(),
            lines: Vec::new(),
            expanded_lines: Vec::new(),
            line_highlights: Vec::new(),
            max_line_chars: 0,
            total_lines: 0,
            kind: FileKind::Binary,
            language: None,
            language_label: "二进制".into(),
            frontmatter: Vec::new(),
            markdown_body: String::new(),
            csv_rows: Vec::new(),
            csv_total_rows: 0,
            is_binary: true,
            truncated: false,
            error: None,
        };
    }

    let mut truncated = false;
    let slice = if bytes.len() as u64 > MAX_FILE_BYTES {
        truncated = true;
        let mut end = MAX_FILE_BYTES as usize;
        // Avoid splitting multi-byte UTF-8 when truncating raw bytes.
        while end > 0 && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
            end -= 1;
        }
        &bytes[..end]
    } else {
        &bytes[..]
    };

    let content = String::from_utf8_lossy(slice).into_owned();
    let all_lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
    let total_lines = all_lines.len();
    let lines: Vec<String> = if total_lines > MAX_DISPLAY_LINES {
        truncated = true;
        all_lines.into_iter().take(MAX_DISPLAY_LINES).collect()
    } else {
        all_lines
    };

    let expanded_lines: Vec<String> = lines.iter().map(|l| tab_expand_line(l)).collect();
    let max_line_chars = expanded_lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0);

    let language = detect_language_for_path(rel_path, initial_kind);
    let language_label = display_language_label(rel_path, initial_kind, language.as_deref());
    let line_highlights = compute_line_highlights(language.as_deref(), &expanded_lines);

    let (frontmatter, markdown_body) = if initial_kind == FileKind::Markdown {
        parse_markdown_frontmatter(&content)
    } else {
        (Vec::new(), String::new())
    };

    let (csv_rows, csv_total_rows) = match initial_kind {
        FileKind::Csv => parse_delimited_table(&content, ',', MAX_CSV_ROWS),
        FileKind::Tsv => parse_delimited_table(&content, '\t', MAX_CSV_ROWS),
        _ => (Vec::new(), 0),
    };

    LoadedFile {
        byte_size,
        content,
        lines,
        expanded_lines,
        line_highlights,
        max_line_chars,
        total_lines,
        kind: initial_kind,
        language,
        language_label,
        frontmatter,
        markdown_body,
        csv_rows,
        csv_total_rows,
        is_binary: false,
        truncated,
        error: None,
    }
}

/// Expands `\t` to 4-column tab stops so monospace columns and highlight offsets match 1:1.
#[must_use]
pub fn tab_expand_line(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + 8);
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

/// Computes per-line `rune_kit::syntax::Highlight` spans in a single forward pass over `lines`.
#[must_use]
pub fn compute_line_highlights(
    lang: Option<&str>,
    expanded_lines: &[String],
) -> Vec<Vec<Highlight>> {
    let mut per_line: Vec<Vec<Highlight>> = vec![Vec::new(); expanded_lines.len()];
    let Some(lang) = lang else {
        return per_line;
    };
    if expanded_lines.is_empty() {
        return per_line;
    }

    let total_bytes: usize = expanded_lines.iter().map(|l| l.len() + 1).sum();
    let mut joined = String::with_capacity(total_bytes);
    let mut line_bounds: Vec<(usize, usize)> = Vec::with_capacity(expanded_lines.len());
    for (idx, line) in expanded_lines.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
        }
        let start = joined.len();
        joined.push_str(line);
        let end = joined.len();
        line_bounds.push((start, end));
    }

    let highlights = syntax_highlight(Some(lang), &joined);
    if highlights.is_empty() {
        return per_line;
    }

    let mut line_idx = 0usize;
    for (range, paint) in highlights.iter() {
        while line_idx < line_bounds.len() && line_bounds[line_idx].1 <= range.start {
            line_idx += 1;
        }
        let mut cursor = line_idx;
        while cursor < line_bounds.len() {
            let (l_start, l_end) = line_bounds[cursor];
            if l_start >= range.end {
                break;
            }
            let s = range.start.max(l_start);
            let e = range.end.min(l_end);
            if s < e {
                let rel_s = s - l_start;
                let rel_e = e - l_start;
                let target = &expanded_lines[cursor];
                if rel_e <= target.len()
                    && target.is_char_boundary(rel_s)
                    && target.is_char_boundary(rel_e)
                {
                    per_line[cursor].push((rel_s..rel_e, *paint));
                }
            }
            if range.end <= l_end {
                break;
            }
            cursor += 1;
        }
    }
    per_line
}

/// Parses optional leading YAML frontmatter (`---` ... `---`) from a Markdown document.
#[must_use]
pub fn parse_markdown_frontmatter(content: &str) -> (Vec<(String, String)>, String) {
    let normalized = content.strip_prefix('\u{feff}').unwrap_or(content);
    let rest = if let Some(r) = normalized.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = normalized.strip_prefix("---\n") {
        r
    } else {
        return (Vec::new(), content.to_owned());
    };

    let mut offset = 0usize;
    let mut pairs = Vec::new();
    let mut closed_at = None;
    for (idx, segment) in rest.split_inclusive('\n').enumerate() {
        if idx >= 48 {
            break;
        }
        let trimmed = segment.trim_end_matches(['\r', '\n']).trim();
        offset += segment.len();
        if trimmed == "---" || trimmed == "..." {
            closed_at = Some(offset);
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'').trim();
            if !key.is_empty() && !val.is_empty() {
                pairs.push((key.to_owned(), val.to_owned()));
            }
        }
    }

    if let Some(body_start) = closed_at
        && !pairs.is_empty()
    {
        let body = rest[body_start..]
            .trim_start_matches(['\r', '\n'])
            .to_owned();
        return (pairs, body);
    }

    (Vec::new(), content.to_owned())
}

/// RFC-4180 CSV/TSV parser supporting quoted fields, escaped `""`, and embedded newlines.
/// Returns `(rows_capped, total_rows)`.
#[must_use]
pub fn parse_delimited_table(
    content: &str,
    delimiter: char,
    max_rows: usize,
) -> (Vec<Vec<String>>, usize) {
    let src = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut total_rows = 0usize;
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = src.chars().peekable();

    let push_row = |row_cells: &mut Vec<String>, rows: &mut Vec<Vec<String>>, total: &mut usize| {
        if row_cells.is_empty() || (row_cells.len() == 1 && row_cells[0].is_empty()) {
            row_cells.clear();
            return;
        }
        *total += 1;
        if rows.len() < max_rows {
            rows.push(std::mem::take(row_cells));
        } else {
            row_cells.clear();
        }
    };

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }

        if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            current_row.push(std::mem::take(&mut field));
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            current_row.push(std::mem::take(&mut field));
            push_row(&mut current_row, &mut rows, &mut total_rows);
        } else if ch == '\n' {
            current_row.push(std::mem::take(&mut field));
            push_row(&mut current_row, &mut rows, &mut total_rows);
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        push_row(&mut current_row, &mut rows, &mut total_rows);
    }

    // Pad ragged rows to uniform column count so table columns align cleanly.
    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
    for r in &mut rows {
        if r.len() < col_count {
            r.resize_with(col_count, String::new);
        }
    }

    (rows, total_rows)
}

/// Unicode-safe case-insensitive non-overlapping search returning exact UTF-8 byte ranges in `line`.
#[must_use]
pub fn find_matches_in_line(line: &str, query_lower: &str) -> Vec<(usize, usize)> {
    if line.is_empty() || query_lower.is_empty() {
        return Vec::new();
    }
    if line.is_ascii() && query_lower.is_ascii() {
        let lower = line.to_ascii_lowercase();
        let mut out = Vec::new();
        let mut pos = 0usize;
        let qlen = query_lower.len();
        while pos + qlen <= lower.len() {
            if let Some(found) = lower[pos..].find(query_lower) {
                let start = pos + found;
                let end = start + qlen;
                out.push((start, end));
                pos = end;
            } else {
                break;
            }
        }
        return out;
    }

    // Build lowercased string alongside byte-boundary map back to `line`.
    let mut lowered = String::with_capacity(line.len());
    let mut byte_map: Vec<usize> = Vec::with_capacity(line.len() + 1);
    for (orig_idx, ch) in line.char_indices() {
        for lc in ch.to_lowercase() {
            let len = lc.len_utf8();
            for _ in 0..len {
                byte_map.push(orig_idx);
            }
            lowered.push(lc);
        }
    }
    byte_map.push(line.len());

    let mut out = Vec::new();
    let mut pos = 0usize;
    let qlen = query_lower.len();
    while pos + qlen <= lowered.len() {
        if let Some(found) = lowered[pos..].find(query_lower) {
            let l_start = pos + found;
            let l_end = l_start + qlen;
            let orig_start = byte_map[l_start];
            let orig_end = byte_map[l_end];
            if orig_start < orig_end
                && orig_end <= line.len()
                && line.is_char_boundary(orig_start)
                && line.is_char_boundary(orig_end)
            {
                out.push((orig_start, orig_end));
            }
            pos = l_end;
        } else {
            break;
        }
    }
    out
}

#[must_use]
pub fn classify_path_kind(path: &str) -> FileKind {
    if is_markdown_path(path) {
        FileKind::Markdown
    } else if is_svg_path(path) {
        FileKind::Svg
    } else if is_raster_image_path(path) {
        FileKind::Image
    } else if is_csv_path(path) {
        FileKind::Csv
    } else if is_tsv_path(path) {
        FileKind::Tsv
    } else {
        FileKind::Code
    }
}

#[must_use]
pub fn detect_language_for_path(path: &str, kind: FileKind) -> Option<String> {
    if let Some(lang) = lang_for_path(path) {
        return Some(lang.to_owned());
    }
    match kind {
        FileKind::Svg => Some("xml".into()),
        FileKind::Markdown => Some("markdown".into()),
        _ => None,
    }
}

#[must_use]
pub fn display_language_label(path: &str, kind: FileKind, lang: Option<&str>) -> String {
    match kind {
        FileKind::Image => {
            let ext = Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("IMG")
                .to_ascii_uppercase();
            return ext;
        }
        FileKind::Svg => return "SVG".into(),
        FileKind::Csv => return "CSV".into(),
        FileKind::Tsv => return "TSV".into(),
        FileKind::Markdown => return "Markdown".into(),
        FileKind::Binary => return "二进制".into(),
        FileKind::Code => {}
    }

    match lang.map(str::to_ascii_lowercase).as_deref() {
        Some("rust" | "rs") => "Rust".into(),
        Some("typescript" | "ts") => "TypeScript".into(),
        Some("tsx") => "TSX".into(),
        Some("javascript" | "js") => "JavaScript".into(),
        Some("jsx") => "JSX".into(),
        Some("json" | "jsonc") => "JSON".into(),
        Some("toml") => "TOML".into(),
        Some("yaml" | "yml") => "YAML".into(),
        Some("python" | "py") => "Python".into(),
        Some("go") => "Go".into(),
        Some("dart") => "Dart".into(),
        Some("swift") => "Swift".into(),
        Some("bash" | "sh" | "zsh" | "shell") => "Shell".into(),
        Some("html") => "HTML".into(),
        Some("css") => "CSS".into(),
        Some("scss") => "SCSS".into(),
        Some("sql") => "SQL".into(),
        Some("xml") => "XML".into(),
        Some("dockerfile") => "Dockerfile".into(),
        Some("makefile") => "Makefile".into(),
        Some("c") => "C".into(),
        Some("cpp" | "c++") => "C++".into(),
        Some("java") => "Java".into(),
        Some("kotlin" | "kt") => "Kotlin".into(),
        Some(other) => other.to_ascii_uppercase(),
        None => "纯文本".into(),
    }
}

#[must_use]
pub fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdx")
}

#[must_use]
pub fn is_svg_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".svg")
}

#[must_use]
pub fn is_raster_image_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".bmp")
        || lower.ends_with(".ico")
        || lower.ends_with(".avif")
}

#[must_use]
pub fn is_image_path(path: &str) -> bool {
    is_raster_image_path(path) || is_svg_path(path)
}

#[must_use]
pub fn is_csv_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".csv")
}

#[must_use]
pub fn is_tsv_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".tsv")
}

#[must_use]
pub fn is_text_doc_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    is_markdown_path(path)
        || is_csv_path(path)
        || is_tsv_path(path)
        || lower.ends_with(".txt")
        || lower.ends_with(".log")
        || lower.ends_with(".rst")
        || matches!(
            name,
            "license" | "readme" | "changelog" | "authors" | "notice"
        )
}

#[must_use]
pub fn is_code_path(path: &str) -> bool {
    !is_markdown_path(path) && !is_image_path(path) && lang_for_path(path).is_some()
}

#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// First page of the same worktree diff used by Host checkpoint RPCs.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceGitDiff {
    pub patch: String,
    pub truncated: bool,
}

pub async fn load_workspace_git_diff(root: &Path) -> Result<WorkspaceGitDiff, String> {
    use pigcode_host::git::{DiffPageRequest, GitCli, diff_working_tree};

    let page = DiffPageRequest {
        limit_bytes: Some(MAX_GIT_DIFF_BYTES),
        ..Default::default()
    };
    let diff = diff_working_tree(&GitCli::new(), root, None, &page)
        .await
        .map_err(|_| "无法读取工作区改动，请检查项目目录和 Git 状态后重试。".to_owned())?;
    Ok(WorkspaceGitDiff {
        patch: diff.patch,
        truncated: diff.has_more || diff.untracked_truncated,
    })
}

/// Count parsed hunk lines so source text starting with ++ or -- is not
/// mistaken for a file header.
pub fn diff_stats(diff: &rune_kit::diff::DiffState) -> (usize, usize, usize) {
    let files = diff.files();
    (
        files.len(),
        files.iter().map(|file| file.additions()).sum(),
        files.iter().map(|file| file.deletions()).sum(),
    )
}

#[cfg(test)]
mod workspace_diff_tests {
    use super::*;
    use crate::state::WorkbenchState;

    #[tokio::test]
    async fn draft_diff_includes_staged_and_new_files_only_under_project_without_touching_index() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        let project = repo.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(repo.join("outside.txt"), "original\n").unwrap();
        fs::write(project.join("draft.txt"), "before\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "baseline"]);
        fs::write(project.join("draft.txt"), "after\n").unwrap();
        fs::write(project.join("staged.txt"), "staged\n").unwrap();
        git(&["add", "project/staged.txt"]);
        fs::write(project.join("示例记录.csv"), "分类,金额\n交通,12\n").unwrap();
        fs::write(project.join("ignored.txt"), "ignored\n").unwrap();
        fs::write(repo.join("outside.txt"), "outside\n").unwrap();
        let index = fs::read(repo.join(".git/index")).unwrap();
        let patch = load_workspace_git_diff(&project).await.unwrap().patch;
        assert!(patch.contains("staged.txt"));
        assert!(patch.contains("示例记录.csv"));
        assert!(patch.contains("+after"));
        assert!(!patch.contains("outside.txt") && !patch.contains("ignored.txt"));
        assert!(!patch.contains("a/project/"));
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn stale_draft_git_responses_never_replace_newer_or_checkpoint_results() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use crate::state::DesktopState;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (bridge, mut rx) = HostBridge::mock_channel();
        let mut state = DesktopState::new_live();
        state.workbench.files.root = root.clone();
        state.attach_host_bridge(bridge);
        let mut start = |s: &mut DesktopState| {
            s.refresh_active_diff();
            let BridgeCommand::RefreshWorkspaceGit { request_id, .. } = rx.try_recv().unwrap()
            else {
                panic!("expected a background Git refresh")
            };
            request_id
        };
        let respond = |request_id, diff| BridgeEvent::WorkspaceGitLoaded {
            root: root.clone(),
            request_id,
            is_git_repo: true,
            branch: Some("main".into()),
            branches: vec!["main".into()],
            diff,
            checkout_notice: None,
        };
        let old = uuid::Uuid::new_v4();
        let current = start(&mut state);
        state.apply_bridge_event(respond(old, Err("late".into())));
        assert_eq!(state.workbench.workspace_git_request, Some(current));
        assert!(state.workbench.diff_notice.is_none());
        state.apply_bridge_event(respond(
            current,
            Ok(WorkspaceGitDiff {
                patch: "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -0,0 +1 @@\n+new\n".into(),
                truncated: true,
            }),
        ));
        assert_eq!(state.workbench.diff_file_count, 1);
        assert!(state.workbench.diff_notice.is_some());
        let failed = start(&mut state);
        state.apply_bridge_event(respond(failed, Err("retry".into())));
        assert_eq!(state.workbench.diff_file_count, 1);
        assert_eq!(state.workbench.diff_notice.as_deref(), Some("retry"));
        let stale = start(&mut state);
        state.workbench.diff_base_checkpoint_id = Some("explicit".into());
        state.workbench.apply_patch_text("", true);
        state.apply_bridge_event(respond(stale, Err("old project".into())));
        assert!(state.workbench.diff_notice.is_none());
        let pending = start(&mut state);
        state.apply_bridge_event(BridgeEvent::WorkspaceGitFailed {
            request_id: pending,
            error: "unavailable".into(),
        });
        assert_eq!(state.workbench.workspace_git_request, None);
    }

    #[test]
    fn refreshing_during_checkout_keeps_its_success_or_failure_attached_to_the_correct_request() {
        use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
        use crate::state::DesktopState;
        let dir = tempfile::tempdir().unwrap();
        let (bridge, mut rx) = HostBridge::mock_channel();
        let mut state = DesktopState::new_live();
        state.workbench.files.root = dir.path().to_owned();
        state.attach_host_bridge(bridge);
        state.refresh_draft_git();
        state.refresh_draft_git();
        let BridgeCommand::RefreshWorkspaceGit {
            request_id: old, ..
        } = rx.try_recv().unwrap()
        else {
            panic!("missing initial read")
        };
        assert!(rx.try_recv().is_err());
        state.switch_or_create_draft_branch("next", false);
        let BridgeCommand::GitSwitchBranch {
            request_id, root, ..
        } = rx.try_recv().unwrap()
        else {
            panic!("missing checkout")
        };
        state.refresh_draft_git();
        assert!(rx.try_recv().is_err());
        state.apply_bridge_event(BridgeEvent::WorkspaceGitFailed {
            request_id: old,
            error: "late".into(),
        });
        assert_ne!(state.toast_message.as_deref(), Some("late"));
        state.apply_bridge_event(BridgeEvent::WorkspaceGitLoaded {
            root,
            request_id,
            is_git_repo: true,
            branch: Some("next".into()),
            branches: vec!["next".into()],
            diff: Ok(WorkspaceGitDiff::default()),
            checkout_notice: Some("switched".into()),
        });
        assert_eq!(state.selected_branch, "next");
        assert_eq!(state.toast_message.as_deref(), Some("switched"));
        state.switch_or_create_draft_branch("missing", false);
        let BridgeCommand::GitSwitchBranch { request_id, .. } = rx.try_recv().unwrap() else {
            panic!("missing second checkout")
        };
        state.refresh_draft_git();
        assert!(rx.try_recv().is_err());
        state.apply_bridge_event(BridgeEvent::WorkspaceGitFailed {
            request_id,
            error: "failed".into(),
        });
        assert_eq!(state.toast_message.as_deref(), Some("failed"));
        assert_eq!(state.selected_branch, "next");
        assert!(state.workbench.workspace_git_request.is_none());
    }

    #[test]
    fn refreshing_preserves_wrap_and_counts_patch_like_user_text_in_hunks() {
        let mut panel = WorkbenchState::empty_live();
        panel.diff_state.set_wrap(true);
        panel.apply_patch_text(
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n--- old\n+++ new\n",
            true,
        );
        assert_eq!(
            (panel.diff_file_count, panel.diff_added, panel.diff_removed),
            (1, 1, 1)
        );
        assert!(panel.diff_state.wrap());
    }
}
