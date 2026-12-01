//! Real local workspace filesystem browser & file viewer state for the right workbench.
//!
//! Backs the Files tab (explorer + file viewer + Markdown preview/source toggle) and dedicated
//! file preview tabs with real directory listings and file reads from disk, matching the legacy
//! Pigcode Electron workbench UX (`files-surface.tsx` + `file-explorer.tsx` + `file-viewer.tsx`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rune::TextEdit;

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

const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_DISPLAY_LINES: usize = 500;
const MAX_INDEX_FILES: usize = 800;
const MAX_INDEX_DEPTH: usize = 6;
const MAX_GIT_DIFF_BYTES: usize = 160 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone)]
pub struct LoadedFile {
    pub byte_size: u64,
    pub content: String,
    pub lines: Vec<String>,
    pub total_lines: usize,
    pub is_markdown: bool,
    pub is_binary: bool,
    pub truncated: bool,
    pub error: Option<String>,
}

pub struct WorkspaceFilesState {
    pub root: PathBuf,
    pub root_name: String,
    pub dir_cache: HashMap<String, Vec<DirEntryInfo>>,
    pub expanded_dirs: HashSet<String>,
    pub search_edit: TextEdit,
    pub all_files_index: Vec<String>,
    pub explorer_open: bool,
    pub selected_path: Option<String>,
    pub markdown_preview: bool,
    pub file_cache: HashMap<String, LoadedFile>,
}

impl Default for WorkspaceFilesState {
    fn default() -> Self {
        Self::from_root(detect_workspace_root())
    }
}

impl WorkspaceFilesState {
    /// Lightweight empty state with zero filesystem I/O (used before the first live frame).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            root: PathBuf::new(),
            root_name: "未选择项目".into(),
            dir_cache: HashMap::new(),
            expanded_dirs: HashSet::new(),
            search_edit: TextEdit::new(""),
            all_files_index: Vec::new(),
            explorer_open: true,
            selected_path: None,
            markdown_preview: true,
            file_cache: HashMap::new(),
        }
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
            dir_cache: HashMap::new(),
            expanded_dirs: HashSet::new(),
            search_edit: TextEdit::new(""),
            all_files_index: Vec::new(),
            explorer_open: true,
            selected_path: None,
            markdown_preview: true,
            file_cache: HashMap::new(),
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

    /// Re-reads the workspace directory cache and currently open file from disk.
    pub fn refresh(&mut self) {
        self.dir_cache.clear();
        self.all_files_index.clear();
        self.file_cache.clear();

        let _ = self.load_dir("");
        let expanded: Vec<String> = self.expanded_dirs.iter().cloned().collect();
        for dir in expanded {
            let _ = self.load_dir(&dir);
        }
        if let Some(path) = self.selected_path.clone() {
            self.ensure_loaded(&path);
        }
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
        self.selected_path = Some(rel_path.to_owned());
        self.ensure_loaded(rel_path);
    }

    pub fn ensure_loaded(&mut self, rel_path: &str) {
        if self.file_cache.contains_key(rel_path) {
            return;
        }
        let loaded = read_workspace_file(&self.root, rel_path);
        self.file_cache.insert(rel_path.to_owned(), loaded);
    }

    pub fn loaded_file(&self, rel_path: &str) -> Option<&LoadedFile> {
        self.file_cache.get(rel_path)
    }

    pub fn ensure_search_index(&mut self) {
        if !self.all_files_index.is_empty() {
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
        let full = if dir_rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(dir_rel)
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
        self.dir_cache.insert(dir_rel.to_owned(), entries.clone());
        entries
    }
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

fn read_workspace_file(root: &Path, rel_path: &str) -> LoadedFile {
    let full = root.join(rel_path);
    let is_markdown = is_markdown_path(rel_path);
    let meta = match fs::metadata(&full) {
        Ok(m) => m,
        Err(err) => {
            return LoadedFile {
                byte_size: 0,
                content: String::new(),
                lines: Vec::new(),
                total_lines: 0,
                is_markdown,
                is_binary: false,
                truncated: false,
                error: Some(format!("无法读取文件：{err}")),
            };
        }
    };

    let byte_size = meta.len();
    let bytes = match fs::read(&full) {
        Ok(b) => b,
        Err(err) => {
            return LoadedFile {
                byte_size,
                content: String::new(),
                lines: Vec::new(),
                total_lines: 0,
                is_markdown,
                is_binary: false,
                truncated: false,
                error: Some(format!("无法读取文件：{err}")),
            };
        }
    };

    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return LoadedFile {
            byte_size,
            content: String::new(),
            lines: Vec::new(),
            total_lines: 0,
            is_markdown: false,
            is_binary: true,
            truncated: false,
            error: None,
        };
    }

    let mut truncated = false;
    let slice = if bytes.len() as u64 > MAX_FILE_BYTES {
        truncated = true;
        &bytes[..MAX_FILE_BYTES as usize]
    } else {
        &bytes[..]
    };

    let content = String::from_utf8_lossy(slice).into_owned();
    let all_lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
    let total_lines = all_lines.len();
    let lines = if total_lines > MAX_DISPLAY_LINES {
        truncated = true;
        all_lines.into_iter().take(MAX_DISPLAY_LINES).collect()
    } else {
        all_lines
    };

    LoadedFile {
        byte_size,
        content,
        lines,
        total_lines,
        is_markdown,
        is_binary: false,
        truncated,
        error: None,
    }
}

#[must_use]
pub fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".mdx")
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

/// Runs `git diff --no-color` in `root`, returning `Some(patch)` when non-empty and within budget.
#[must_use]
pub fn load_workspace_git_diff(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "diff", "--no-color"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        return None;
    }
    if text.len() > MAX_GIT_DIFF_BYTES {
        let mut end = MAX_GIT_DIFF_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return Some(text[..end].to_owned());
    }
    Some(text)
}

/// Computes `(changed_files, added_lines, removed_lines)` for a unified diff patch.
#[must_use]
pub fn diff_stats(patch: &str) -> (usize, usize, usize) {
    let mut files = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            files += 1;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (files, added, removed)
}
