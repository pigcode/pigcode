//! One-way external Knowledge Base importer (`ObsidianVault` / `MarkdownFolder`).
//!
//! Strictly enforces:
//! - **100% read-only source directory**: NEVER creates, modifies, renames, or updates metadata
//!   inside `source_root`.
//! - **Zero symlink following**: inspects every walked entry with `fs::symlink_metadata` and
//!   skips all symlinks (recording warnings) to prevent path traversal or directory cycles.
//! - **Target non-overlap & non-overwrite**: rejects importing into `source_root`, any ancestor
//!   or descendant of `source_root`, or any non-empty target directory.
//! - **Zero-intrusion preservation**: preserves folder layout and filename titles without
//!   injecting YAML `title:` or empty frontmatter; copies notes verbatim unless external relative
//!   Markdown links, percent-encoded local asset paths, or Obsidian sized embeds require
//!   normalization.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::EngineError;
use crate::index::{resolve_relative_posix, stem_of_rel_path, strip_md_ext};
use crate::meta::{KbManifest, MetaStore};
use crate::model::{BlockKind, ByteRange, InlineNode};
use crate::parser::{extract_frontmatter, parse_body_blocks};
use crate::refactor::shortest_unique_target;
use crate::ulid::folder_of_rel_path;

/// Maximum individual binary/media asset size imported into a Knowledge Base (50 MiB).
pub const MAX_IMPORT_ASSET_BYTES: u64 = 50 * 1024 * 1024;

/// External source kind for one-way import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportSourceKind {
    ObsidianVault,
    MarkdownFolder,
}

/// Request parameters for [`import_external_vault`].
#[derive(Debug, Clone)]
pub struct ImportExternalRequest {
    pub source_root: PathBuf,
    pub source_kind: ImportSourceKind,
    pub target_root: PathBuf,
    pub target_name: String,
    pub description: String,
}

/// Summary outcome returned by [`import_external_vault`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportExternalOutcome {
    pub manifest: KbManifest,
    pub notes_imported: u64,
    pub assets_imported: u64,
    pub links_rewritten: u64,
    pub warnings: Vec<String>,
}

/// Parsed Obsidian `attachmentFolderPath` strategy from `.obsidian/app.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ObsidianAttachmentFolder {
    /// `"."` or `"./"`: same directory as the referencing note.
    SameAsNote,
    /// `"./sub/dir"`: subfolder relative to the referencing note's directory.
    NoteSubfolder(String),
    /// `"attachments"` or `"/assets/img"`: vault-root-relative directory.
    VaultFolder(String),
}

#[derive(Debug, Default)]
struct ScanStats {
    skipped_obsidian: bool,
    skipped_trash: bool,
    skipped_git: bool,
    skipped_pigcode_meta: bool,
    skipped_hidden_dirs: Vec<String>,
    skipped_symlinks: Vec<String>,
    skipped_canvas: Vec<String>,
    skipped_base: Vec<String>,
    skipped_oversized_assets: Vec<(String, u64)>,
    skipped_non_utf8_names: usize,
    skipped_non_utf8_notes: Vec<String>,
    extra_warnings: Vec<String>,
}

struct VaultInventory {
    all_note_paths: Vec<String>,
    note_by_rel_exact: HashMap<String, String>,
    note_by_rel_lower: HashMap<String, String>,
    note_by_no_ext_lower: HashMap<String, String>,
    stem_counts_lower: HashMap<String, usize>,
    asset_by_rel_exact: HashMap<String, String>,
    asset_by_rel_lower: HashMap<String, String>,
    assets_by_filename_lower: HashMap<String, Vec<String>>,
    obsidian_attachment_folder: Option<ObsidianAttachmentFolder>,
}

impl VaultInventory {
    fn build(
        md_entries: &[(String, PathBuf)],
        asset_entries: &[(String, PathBuf)],
        obsidian_attachment_folder: Option<ObsidianAttachmentFolder>,
    ) -> Self {
        let mut all_note_paths: Vec<String> = md_entries.iter().map(|(r, _)| r.clone()).collect();
        all_note_paths.sort();

        let mut note_by_rel_exact = HashMap::with_capacity(all_note_paths.len());
        let mut note_by_rel_lower = HashMap::with_capacity(all_note_paths.len());
        let mut note_by_no_ext_lower = HashMap::with_capacity(all_note_paths.len());
        let mut stem_counts_lower: HashMap<String, usize> =
            HashMap::with_capacity(all_note_paths.len());

        for rel in &all_note_paths {
            note_by_rel_exact.insert(rel.clone(), rel.clone());
            note_by_rel_lower.insert(rel.to_lowercase(), rel.clone());
            note_by_no_ext_lower.insert(strip_md_ext(rel).to_lowercase(), rel.clone());
            *stem_counts_lower
                .entry(stem_of_rel_path(rel).to_lowercase())
                .or_insert(0) += 1;
        }

        let mut asset_by_rel_exact = HashMap::with_capacity(asset_entries.len());
        let mut asset_by_rel_lower = HashMap::with_capacity(asset_entries.len());
        let mut assets_by_filename_lower: HashMap<String, Vec<String>> =
            HashMap::with_capacity(asset_entries.len());

        for (rel, _) in asset_entries {
            asset_by_rel_exact.insert(rel.clone(), rel.clone());
            asset_by_rel_lower.insert(rel.to_lowercase(), rel.clone());
            let file_name = rel.rsplit('/').next().unwrap_or(rel).to_lowercase();
            assets_by_filename_lower
                .entry(file_name)
                .or_default()
                .push(rel.clone());
        }

        Self {
            all_note_paths,
            note_by_rel_exact,
            note_by_rel_lower,
            note_by_no_ext_lower,
            stem_counts_lower,
            asset_by_rel_exact,
            asset_by_rel_lower,
            assets_by_filename_lower,
            obsidian_attachment_folder,
        }
    }

    fn shortest_unique_note_target(&self, rel_path: &str) -> String {
        let stem = stem_of_rel_path(rel_path);
        if self
            .stem_counts_lower
            .get(&stem.to_lowercase())
            .copied()
            .unwrap_or(0)
            <= 1
        {
            stem.to_string()
        } else {
            shortest_unique_target(rel_path, &self.all_note_paths)
        }
    }

    fn resolve_note_path(&self, source_folder: &str, decoded_path: &str) -> Option<&str> {
        let cleaned = decoded_path.trim().replace('\\', "/");
        if cleaned.is_empty() {
            return None;
        }
        let is_explicit_relative = cleaned.starts_with("./") || cleaned.starts_with("../");

        // 1. Relative to the referencing note's folder.
        if let Some(joined) = resolve_relative_posix(source_folder, &cleaned)
            && let Some(found) = self.lookup_note_candidate(&joined)
        {
            return Some(found);
        }

        // 2. Vault-root-relative path (only when not explicitly `./` or `../`).
        if !is_explicit_relative {
            let trimmed = cleaned.trim_start_matches('/');
            if let Some(found) = self.lookup_note_candidate(trimmed) {
                return Some(found);
            }
        }

        None
    }

    fn lookup_note_candidate(&self, candidate: &str) -> Option<&str> {
        if let Some(exact) = self.note_by_rel_exact.get(candidate) {
            return Some(exact.as_str());
        }
        let lower = candidate.to_lowercase();
        if let Some(found) = self.note_by_rel_lower.get(&lower) {
            return Some(found.as_str());
        }
        let no_ext_lower = strip_md_ext(&lower);
        self.note_by_no_ext_lower
            .get(no_ext_lower)
            .map(String::as_str)
    }

    fn resolve_asset_path(
        &self,
        source_folder: &str,
        decoded_path: &str,
        allow_bare_lookup: bool,
    ) -> Option<&str> {
        let cleaned = decoded_path.trim().replace('\\', "/");
        if cleaned.is_empty() {
            return None;
        }
        let is_explicit_relative = cleaned.starts_with("./") || cleaned.starts_with("../");

        // 1. Exact path relative to referencing note's folder.
        if let Some(joined) = resolve_relative_posix(source_folder, &cleaned)
            && let Some(found) = self.lookup_asset_candidate(&joined)
        {
            return Some(found);
        }

        // 2. Vault-root-relative path (for non-relative paths).
        if !is_explicit_relative {
            let trimmed = cleaned.trim_start_matches('/');
            if let Some(found) = self.lookup_asset_candidate(trimmed) {
                return Some(found);
            }
        }

        // 3. Obsidian attachmentFolderPath lookup (for bare filenames or subfolder refs).
        if allow_bare_lookup && !is_explicit_relative {
            let trimmed = cleaned.trim_start_matches('/');
            if let Some(ref attach) = self.obsidian_attachment_folder {
                let candidate = match attach {
                    ObsidianAttachmentFolder::SameAsNote => {
                        resolve_relative_posix(source_folder, trimmed)
                    }
                    ObsidianAttachmentFolder::NoteSubfolder(sub) => {
                        let base = if source_folder.is_empty() {
                            sub.clone()
                        } else {
                            format!("{source_folder}/{sub}")
                        };
                        resolve_relative_posix(&base, trimmed)
                    }
                    ObsidianAttachmentFolder::VaultFolder(dir) => {
                        resolve_relative_posix(dir, trimmed)
                    }
                };
                if let Some(cand) = candidate
                    && let Some(found) = self.lookup_asset_candidate(&cand)
                {
                    return Some(found);
                }
            }

            // 4. Unique basename match across imported vault assets.
            if !trimmed.contains('/') {
                let lower = trimmed.to_lowercase();
                if let Some(matches) = self.assets_by_filename_lower.get(&lower)
                    && matches.len() == 1
                {
                    return Some(matches[0].as_str());
                }
            }
        }

        None
    }

    fn lookup_asset_candidate(&self, candidate: &str) -> Option<&str> {
        if let Some(exact) = self.asset_by_rel_exact.get(candidate) {
            return Some(exact.as_str());
        }
        self.asset_by_rel_lower
            .get(&candidate.to_lowercase())
            .map(String::as_str)
    }
}

/// Performs a strict one-way copy-and-normalize import from an external Obsidian Vault or plain
/// Markdown folder into a clean new Pigcode Knowledge Base directory.
///
/// The source directory is accessed strictly read-only; symlinks are never followed; `.pigcode-kb/`
/// metadata is written ONLY inside `req.target_root`.
pub fn import_external_vault(
    req: &ImportExternalRequest,
) -> Result<ImportExternalOutcome, EngineError> {
    let target_name = req.target_name.trim();
    if target_name.is_empty() {
        return Err(EngineError::InvalidPath {
            path: req.target_root.display().to_string(),
            reason: "target knowledge base name must not be empty".to_string(),
        });
    }

    // 1. Validate source directory exists and is readable.
    let source_meta = fs::metadata(&req.source_root).map_err(|err| {
        EngineError::NotFound(format!(
            "source directory `{}` is not accessible: {err}",
            req.source_root.display()
        ))
    })?;
    if !source_meta.is_dir() {
        return Err(EngineError::InvalidPath {
            path: req.source_root.display().to_string(),
            reason: "sourcePath must be a readable directory".to_string(),
        });
    }
    // Verify readability up front.
    let _ = fs::read_dir(&req.source_root).map_err(|err| EngineError::InvalidPath {
        path: req.source_root.display().to_string(),
        reason: format!("source directory is not readable: {err}"),
    })?;
    let source_canon = fs::canonicalize(&req.source_root)?;

    // 2. Validate target path does not overlap with source (neither equal, parent, nor child).
    let target_resolved = resolve_normalized_path(&req.target_root)?;
    if target_resolved == source_canon
        || target_resolved.starts_with(&source_canon)
        || source_canon.starts_with(&target_resolved)
    {
        return Err(EngineError::InvalidPath {
            path: req.target_root.display().to_string(),
            reason: format!(
                "target directory `{}` must not overlap with or be nested inside/above source directory `{}`",
                target_resolved.display(),
                source_canon.display()
            ),
        });
    }

    // 3. Reject non-empty target directory (never overwrite existing files).
    let existed_before = req.target_root.exists();
    if existed_before {
        let target_meta = fs::symlink_metadata(&req.target_root)?;
        if target_meta.file_type().is_symlink() || !target_meta.is_dir() {
            return Err(EngineError::InvalidPath {
                path: req.target_root.display().to_string(),
                reason: "targetRootPath exists and is not a regular directory".to_string(),
            });
        }
        let mut entries = fs::read_dir(&req.target_root)?;
        if entries.next().is_some() {
            return Err(EngineError::AlreadyExists(format!(
                "target directory `{}` is not empty; choose a fresh empty directory for import",
                req.target_root.display()
            )));
        }
    }

    // 4. Pass 1: strictly read-only recursive scan of source directory (zero symlink following).
    let mut stats = ScanStats::default();
    let mut md_entries: Vec<(String, PathBuf)> = Vec::new();
    let mut asset_entries: Vec<(String, PathBuf)> = Vec::new();

    walk_source_readonly(
        &source_canon,
        "",
        &mut md_entries,
        &mut asset_entries,
        &mut stats,
    )?;

    md_entries.sort_by(|a, b| a.0.cmp(&b.0));
    asset_entries.sort_by(|a, b| a.0.cmp(&b.0));

    // Read-only parse `.obsidian/app.json` for Obsidian vaults (never following symlinks).
    let obsidian_attachment_folder = if req.source_kind == ImportSourceKind::ObsidianVault {
        read_obsidian_attachment_folder(&source_canon, &mut stats)
    } else {
        None
    };

    let inventory = VaultInventory::build(&md_entries, &asset_entries, obsidian_attachment_folder);

    // 5. Pass 2: materialize the target directory cleanly. Roll back newly created target dir on I/O failure.
    if !existed_before {
        fs::create_dir_all(&req.target_root)?;
    }

    let copy_result = (|| -> Result<(u64, u64, u64, KbManifest), EngineError> {
        let mut assets_imported = 0u64;
        for (rel_path, src_abs) in &asset_entries {
            let dst_abs = join_rel_path(&req.target_root, rel_path);
            if let Some(parent) = dst_abs.parent() {
                fs::create_dir_all(parent)?;
            }
            copy_file_contents(src_abs, &dst_abs)?;
            assets_imported += 1;
        }

        let mut notes_imported = 0u64;
        let mut links_rewritten = 0u64;
        for (rel_path, src_abs) in &md_entries {
            let raw = match fs::read_to_string(src_abs) {
                Ok(text) => text,
                Err(_) => {
                    stats.skipped_non_utf8_notes.push(rel_path.clone());
                    continue;
                }
            };

            let (final_text, rewritten_count) =
                normalize_note_links_if_needed(rel_path, &raw, &inventory);

            let dst_abs = join_rel_path(&req.target_root, rel_path);
            if let Some(parent) = dst_abs.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dst_abs, final_text.as_bytes())?;

            notes_imported += 1;
            links_rewritten += rewritten_count;
        }

        let mut manifest = KbManifest::default_with_name(target_name, &req.description);
        if let Some(ObsidianAttachmentFolder::VaultFolder(ref dir)) =
            inventory.obsidian_attachment_folder
            && !dir.is_empty()
        {
            manifest.assets.dir = dir.clone();
        }
        MetaStore::write_manifest(&req.target_root, &manifest)?;

        Ok((notes_imported, assets_imported, links_rewritten, manifest))
    })();

    let (notes_imported, assets_imported, links_rewritten, manifest) = match copy_result {
        Ok(ok) => ok,
        Err(err) => {
            if !existed_before {
                let _cleanup = fs::remove_dir_all(&req.target_root);
            }
            return Err(err);
        }
    };

    let warnings = build_import_warnings(&stats);
    Ok(ImportExternalOutcome {
        manifest,
        notes_imported,
        assets_imported,
        links_rewritten,
        warnings,
    })
}

fn copy_file_contents(src: &Path, dst: &Path) -> io::Result<u64> {
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    io::copy(&mut reader, &mut writer)
}

fn join_rel_path(root: &Path, rel_posix: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in rel_posix.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

/// Resolves a path (which may not exist yet) to a normalized absolute path with its deepest
/// existing ancestor canonicalized, ensuring reliable overlap checks across symlinks (e.g. macOS
/// `/var` -> `/private/var`).
fn resolve_normalized_path(path: &Path) -> Result<PathBuf, EngineError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let lexical = lexically_clean_path(&abs);

    let mut tail_segments = Vec::new();
    let mut cur = lexical.as_path();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            break;
        };
        tail_segments.push(name.to_os_string());
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }

    let mut resolved = if cur.exists() {
        fs::canonicalize(cur)?
    } else {
        cur.to_path_buf()
    };
    for seg in tail_segments.into_iter().rev() {
        resolved.push(seg);
    }
    Ok(resolved)
}

fn lexically_clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn walk_source_readonly(
    dir: &Path,
    rel_prefix: &str,
    md_out: &mut Vec<(String, PathBuf)>,
    assets_out: &mut Vec<(String, PathBuf)>,
    stats: &mut ScanStats,
) -> Result<(), EngineError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };

        let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
            stats.skipped_non_utf8_names += 1;
            continue;
        };
        let rel_path = if rel_prefix.is_empty() {
            name_str.clone()
        } else {
            format!("{rel_prefix}/{name_str}")
        };

        // Never follow symlinks (neither file nor directory symlinks).
        if meta.file_type().is_symlink() {
            stats.skipped_symlinks.push(rel_path);
            continue;
        }

        if meta.is_dir() {
            if name_str == ".obsidian" {
                stats.skipped_obsidian = true;
                continue;
            }
            if name_str == ".trash" {
                stats.skipped_trash = true;
                continue;
            }
            if name_str == ".git" {
                stats.skipped_git = true;
                continue;
            }
            if name_str == ".pigcode-kb" {
                stats.skipped_pigcode_meta = true;
                continue;
            }
            if name_str.starts_with('.') {
                stats.skipped_hidden_dirs.push(rel_path);
                continue;
            }
            walk_source_readonly(&path, &rel_path, md_out, assets_out, stats)?;
            continue;
        }

        if !meta.is_file() {
            continue;
        }

        // Skip OS junk and hidden dot-files.
        if name_str == ".DS_Store"
            || name_str.eq_ignore_ascii_case("Thumbs.db")
            || name_str.eq_ignore_ascii_case("desktop.ini")
            || name_str.starts_with('.')
        {
            continue;
        }

        let lower = name_str.to_ascii_lowercase();
        if lower.ends_with(".canvas") {
            stats.skipped_canvas.push(rel_path);
            continue;
        }
        if lower.ends_with(".base") {
            stats.skipped_base.push(rel_path);
            continue;
        }
        if lower.ends_with(".md") {
            md_out.push((rel_path, path));
            continue;
        }

        // Asset file: enforce 50 MiB limit.
        let len = meta.len();
        if len > MAX_IMPORT_ASSET_BYTES {
            stats.skipped_oversized_assets.push((rel_path, len));
            continue;
        }
        assets_out.push((rel_path, path));
    }

    Ok(())
}

fn read_obsidian_attachment_folder(
    source_canon: &Path,
    stats: &mut ScanStats,
) -> Option<ObsidianAttachmentFolder> {
    let obs_dir = source_canon.join(".obsidian");
    let obs_meta = fs::symlink_metadata(&obs_dir).ok()?;
    if obs_meta.file_type().is_symlink() || !obs_meta.is_dir() {
        return None;
    }

    let app_json_path = obs_dir.join("app.json");
    let app_meta = fs::symlink_metadata(&app_json_path).ok()?;
    if app_meta.file_type().is_symlink() || !app_meta.is_file() {
        return None;
    }

    let raw = match fs::read_to_string(&app_json_path) {
        Ok(s) => s,
        Err(_) => {
            stats
                .extra_warnings
                .push("无法读取 .obsidian/app.json，已按默认资源路径继续导入".to_string());
            return None;
        }
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => {
            stats
                .extra_warnings
                .push(".obsidian/app.json 格式无效，已忽略并继续导入".to_string());
            return None;
        }
    };
    let raw_folder = parsed.get("attachmentFolderPath")?.as_str()?.trim();
    if raw_folder.is_empty() {
        return None;
    }

    let norm = raw_folder.replace('\\', "/");
    if norm == "." || norm == "./" {
        return Some(ObsidianAttachmentFolder::SameAsNote);
    }
    if let Some(sub) = norm.strip_prefix("./") {
        let clean = sub.trim_matches('/');
        if !clean.is_empty() && !clean.split('/').any(|s| s == ".." || s == ".") {
            return Some(ObsidianAttachmentFolder::NoteSubfolder(clean.to_string()));
        }
        return Some(ObsidianAttachmentFolder::SameAsNote);
    }

    let clean = norm.trim_matches('/');
    if !clean.is_empty() && !clean.split('/').any(|s| s == ".." || s == ".") {
        Some(ObsidianAttachmentFolder::VaultFolder(clean.to_string()))
    } else {
        None
    }
}

fn build_import_warnings(stats: &ScanStats) -> Vec<String> {
    let mut warnings = Vec::new();
    if stats.skipped_obsidian {
        warnings.push("已跳过 Obsidian 内部配置目录 `.obsidian/`".to_string());
    }
    if stats.skipped_trash {
        warnings.push("已跳过回收站目录 `.trash/`".to_string());
    }
    if stats.skipped_git {
        warnings.push("已跳过版本控制目录 `.git/`".to_string());
    }
    if stats.skipped_pigcode_meta {
        warnings.push("已跳过源目录中已有的 `.pigcode-kb/` 元数据目录".to_string());
    }
    if !stats.skipped_hidden_dirs.is_empty() {
        warnings.push(format!(
            "已跳过 {} 个隐藏目录（如 {}）",
            stats.skipped_hidden_dirs.len(),
            summarize_samples(&stats.skipped_hidden_dirs, 3)
        ));
    }
    if !stats.skipped_symlinks.is_empty() {
        warnings.push(format!(
            "已跳过 {} 个符号链接以防止越界或循环引用（如 {}）",
            stats.skipped_symlinks.len(),
            summarize_samples(&stats.skipped_symlinks, 3)
        ));
    }
    if !stats.skipped_canvas.is_empty() {
        warnings.push(format!(
            "已跳过 {} 个不支持的 Obsidian `.canvas` 文件（如 {}）",
            stats.skipped_canvas.len(),
            summarize_samples(&stats.skipped_canvas, 3)
        ));
    }
    if !stats.skipped_base.is_empty() {
        warnings.push(format!(
            "已跳过 {} 个不支持的 Obsidian `.base` 文件（如 {}）",
            stats.skipped_base.len(),
            summarize_samples(&stats.skipped_base, 3)
        ));
    }
    if !stats.skipped_non_utf8_notes.is_empty() {
        warnings.push(format!(
            "已跳过 {} 个非 UTF-8 编码的 Markdown 文件（如 {}）",
            stats.skipped_non_utf8_notes.len(),
            summarize_samples(&stats.skipped_non_utf8_notes, 3)
        ));
    }
    if !stats.skipped_oversized_assets.is_empty() {
        let samples: Vec<String> = stats
            .skipped_oversized_assets
            .iter()
            .take(3)
            .map(|(p, sz)| format!("{p} ({:.1} MiB)", *sz as f64 / (1024.0 * 1024.0)))
            .collect();
        warnings.push(format!(
            "已跳过 {} 个超过 50 MiB 限制的资源文件（如 {}）",
            stats.skipped_oversized_assets.len(),
            samples.join(", ")
        ));
    }
    if stats.skipped_non_utf8_names > 0 {
        warnings.push(format!(
            "已跳过 {} 个包含非 UTF-8 文件名的条目",
            stats.skipped_non_utf8_names
        ));
    }
    warnings.extend(stats.extra_warnings.iter().cloned());
    warnings
}

fn summarize_samples(items: &[String], max_items: usize) -> String {
    let mut parts: Vec<&str> = items.iter().take(max_items).map(String::as_str).collect();
    if items.len() > max_items {
        parts.push("...");
    }
    parts.join(", ")
}

// ---------------------------------------------------------------------------
// AST-Aware Link & Asset Normalization (Zero-Intrusion)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SpanEdit {
    start: usize,
    end: usize,
    replacement: String,
}

/// Normalizes external relative Markdown note links, percent-encoded local asset links, and
/// Obsidian sized embeds inside a note's Markdown body while keeping YAML frontmatter, code
/// fences, inline code, math blocks, and ordinary Pigcode links untouched.
///
/// Returns `(output_markdown, links_rewritten)`. When `links_rewritten == 0`, returns `raw`
/// verbatim.
fn normalize_note_links_if_needed(
    note_rel_path: &str,
    raw: &str,
    inventory: &VaultInventory,
) -> (String, u64) {
    let body_start = extract_frontmatter(raw).map_or(0, |ef| ef.body_start);
    let body = &raw[body_start..];
    if body.is_empty() {
        return (raw.to_string(), 0);
    }

    // Fast pre-check: if the body contains neither `](` nor `![[` nor `[[`, zero rewrites apply.
    if !body.contains("](") && !body.contains("[[") {
        return (raw.to_string(), 0);
    }

    let source_folder = folder_of_rel_path(note_rel_path);
    let blocks = parse_body_blocks(body);
    let mut edits: Vec<SpanEdit> = Vec::new();

    let mut cur_byte = body_start;
    for (b_idx, block) in blocks.iter().enumerate() {
        if b_idx > 0 {
            cur_byte += 1; // '\n' separator
        }

        match &block.kind {
            BlockKind::CodeFence { .. }
            | BlockKind::MermaidBlock { .. }
            | BlockKind::MathBlock { .. } => {}
            BlockKind::EmbedBlock {
                note_path,
                heading,
                block_ref,
                alias,
                raw_range,
                ..
            } => {
                if let Some(rep) = normalize_embed_syntax(
                    &source_folder,
                    note_path,
                    heading.as_deref(),
                    block_ref.as_deref(),
                    alias.as_deref(),
                    false,
                    inventory,
                ) {
                    let abs_start = cur_byte + raw_range.start;
                    let abs_end = cur_byte + raw_range.end;
                    if raw.get(abs_start..abs_end) != Some(rep.as_str()) {
                        edits.push(SpanEdit {
                            start: abs_start,
                            end: abs_end,
                            replacement: rep,
                        });
                    }
                }
            }
            BlockKind::Table { table } => {
                for cell in &table.header {
                    collect_inline_edits(
                        &block.raw,
                        cur_byte,
                        &cell.inline,
                        &source_folder,
                        true,
                        inventory,
                        &mut edits,
                    );
                }
                for row in &table.rows {
                    for cell in row {
                        collect_inline_edits(
                            &block.raw,
                            cur_byte,
                            &cell.inline,
                            &source_folder,
                            true,
                            inventory,
                            &mut edits,
                        );
                    }
                }
            }
            _ => {
                collect_inline_edits(
                    &block.raw,
                    cur_byte,
                    &block.inline,
                    &source_folder,
                    false,
                    inventory,
                    &mut edits,
                );
                collect_empty_alt_image_edits(
                    &block.raw,
                    cur_byte,
                    &block.inline,
                    &source_folder,
                    inventory,
                    &mut edits,
                );
            }
        }

        cur_byte += block.raw.len();
    }

    if edits.is_empty() {
        return (raw.to_string(), 0);
    }

    // Sort ascending and drop any overlapping edits defensively.
    edits.sort_by_key(|e| (e.start, e.end));
    let mut non_overlapping: Vec<SpanEdit> = Vec::with_capacity(edits.len());
    let mut last_end = 0usize;
    for edit in edits {
        if edit.start >= last_end && edit.end <= raw.len() && edit.start < edit.end {
            last_end = edit.end;
            non_overlapping.push(edit);
        }
    }

    if non_overlapping.is_empty() {
        return (raw.to_string(), 0);
    }

    let rewritten_count = non_overlapping.len() as u64;
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    for edit in non_overlapping {
        out.push_str(&raw[cursor..edit.start]);
        out.push_str(&edit.replacement);
        cursor = edit.end;
    }
    out.push_str(&raw[cursor..]);
    (out, rewritten_count)
}

fn collect_inline_edits(
    block_raw: &str,
    block_offset: usize,
    nodes: &[InlineNode],
    source_folder: &str,
    in_table: bool,
    inventory: &VaultInventory,
    edits: &mut Vec<SpanEdit>,
) {
    for node in nodes {
        match node {
            InlineNode::Embed {
                range,
                note_path,
                heading,
                block_ref,
                alias,
                ..
            } => {
                if let Some(rep) = normalize_embed_syntax(
                    source_folder,
                    note_path,
                    heading.as_deref(),
                    block_ref.as_deref(),
                    alias.as_deref(),
                    in_table,
                    inventory,
                ) {
                    let orig = &block_raw[range.start..range.end];
                    if orig != rep {
                        edits.push(SpanEdit {
                            start: block_offset + range.start,
                            end: block_offset + range.end,
                            replacement: rep,
                        });
                    }
                }
            }
            InlineNode::Wikilink {
                range,
                note_path,
                heading,
                block_ref,
                alias,
                ..
            } => {
                // Only touch wikilinks if the target is percent-encoded (e.g. `[[a%20b]]`).
                if note_path.contains('%') {
                    let decoded = percent_decode(note_path);
                    if decoded != *note_path
                        && let Some(resolved_rel) =
                            inventory.resolve_note_path(source_folder, &decoded)
                    {
                        let target = inventory.shortest_unique_note_target(resolved_rel);
                        let rep = format_wikilink(
                            &target,
                            heading.as_deref(),
                            block_ref.as_deref(),
                            alias.as_deref(),
                            in_table,
                        );
                        let orig = &block_raw[range.start..range.end];
                        if orig != rep {
                            edits.push(SpanEdit {
                                start: block_offset + range.start,
                                end: block_offset + range.end,
                                replacement: rep,
                            });
                        }
                    }
                }
            }
            InlineNode::Link {
                range,
                label_range,
                url,
                children,
                ..
            } => {
                let is_image = range.start > 0 && block_raw.as_bytes()[range.start - 1] == b'!';
                let full_start = if is_image {
                    range.start - 1
                } else {
                    range.start
                };
                let label = &block_raw[label_range.start..label_range.end];

                if let Some(rep) = normalize_markdown_link(
                    source_folder,
                    label,
                    url,
                    is_image,
                    in_table,
                    inventory,
                ) {
                    let orig = &block_raw[full_start..range.end];
                    if orig != rep {
                        edits.push(SpanEdit {
                            start: block_offset + full_start,
                            end: block_offset + range.end,
                            replacement: rep,
                        });
                        continue;
                    }
                }
                collect_inline_edits(
                    block_raw,
                    block_offset,
                    children,
                    source_folder,
                    in_table,
                    inventory,
                    edits,
                );
            }
            InlineNode::Bold { children, .. }
            | InlineNode::Italic { children, .. }
            | InlineNode::Strikethrough { children, .. }
            | InlineNode::Highlight { children, .. } => {
                collect_inline_edits(
                    block_raw,
                    block_offset,
                    children,
                    source_folder,
                    in_table,
                    inventory,
                    edits,
                );
            }
            InlineNode::InlineCode { .. }
            | InlineNode::InlineMath { .. }
            | InlineNode::AutoLink { .. }
            | InlineNode::Tag { .. }
            | InlineNode::EscapedChar { .. } => {}
        }
    }
}

/// Handles empty-alt Markdown images `![](url)` (e.g. `![](./assets/foo%20bar.png)`) outside
/// inline code/math spans, because `parser::try_parse_md_link` skips empty `[]` labels.
fn collect_empty_alt_image_edits(
    block_raw: &str,
    block_offset: usize,
    nodes: &[InlineNode],
    source_folder: &str,
    inventory: &VaultInventory,
    edits: &mut Vec<SpanEdit>,
) {
    if !block_raw.contains("![](") {
        return;
    }
    let mut protected: Vec<ByteRange> = Vec::new();
    collect_protected_ranges(nodes, &mut protected);

    let bytes = block_raw.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel_pos) = block_raw[search_from..].find("![](") {
        let start = search_from + rel_pos;
        if protected.iter().any(|r| start >= r.start && start < r.end) {
            search_from = start + 4;
            continue;
        }
        let url_start = start + 4;
        let mut j = url_start;
        let mut paren_depth = 1usize;
        while j < bytes.len() && paren_depth > 0 {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if bytes[j] == b'\n' {
                break;
            }
            if bytes[j] == b'(' {
                paren_depth += 1;
            } else if bytes[j] == b')' {
                paren_depth -= 1;
                if paren_depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        if paren_depth != 0 {
            break;
        }
        let raw_url = block_raw[url_start..j]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['<', '>']);
        if let Some(rep) =
            normalize_markdown_link(source_folder, "", raw_url, true, false, inventory)
        {
            let full_end = j + 1;
            if block_raw[start..full_end] != rep {
                edits.push(SpanEdit {
                    start: block_offset + start,
                    end: block_offset + full_end,
                    replacement: rep,
                });
            }
        }
        search_from = j + 1;
    }
}

fn collect_protected_ranges(nodes: &[InlineNode], out: &mut Vec<ByteRange>) {
    for node in nodes {
        match node {
            InlineNode::InlineCode { range, .. } | InlineNode::InlineMath { range, .. } => {
                out.push(*range);
            }
            InlineNode::Bold { children, .. }
            | InlineNode::Italic { children, .. }
            | InlineNode::Strikethrough { children, .. }
            | InlineNode::Highlight { children, .. }
            | InlineNode::Link { children, .. } => collect_protected_ranges(children, out),
            _ => {}
        }
    }
}

fn normalize_embed_syntax(
    source_folder: &str,
    raw_target: &str,
    heading: Option<&str>,
    block_ref: Option<&str>,
    alias: Option<&str>,
    in_table: bool,
    inventory: &VaultInventory,
) -> Option<String> {
    let decoded_target = percent_decode(raw_target.trim());
    let has_size_alias = alias.is_some_and(is_obsidian_size_spec);

    // Check if the embed targets an imported asset (image/PDF/etc.).
    if let Some(resolved_asset) = inventory.resolve_asset_path(source_folder, &decoded_target, true)
    {
        let clean_alias = if has_size_alias { None } else { alias };
        let target_changed = resolved_asset != raw_target.trim();
        if has_size_alias || target_changed || raw_target.contains('%') {
            return Some(format_embed(
                resolved_asset,
                heading,
                block_ref,
                clean_alias,
                in_table,
            ));
        }
        return None;
    }

    // Even if asset isn't found locally (e.g. ghost image embed), still normalize Obsidian
    // width/height sizing pipe `![[missing.png|400]]` -> `![[missing.png]]`.
    if has_size_alias {
        return Some(format_embed(
            &decoded_target,
            heading,
            block_ref,
            None,
            in_table,
        ));
    }

    // Note embed with percent-encoding: `![[dir/my%20note#Sec]]`.
    if raw_target.contains('%')
        && let Some(resolved_note) = inventory.resolve_note_path(source_folder, &decoded_target)
    {
        let target = inventory.shortest_unique_note_target(resolved_note);
        return Some(format_embed(&target, heading, block_ref, alias, in_table));
    }

    None
}

fn normalize_markdown_link(
    source_folder: &str,
    label: &str,
    raw_url: &str,
    is_image: bool,
    in_table: bool,
    inventory: &VaultInventory,
) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_external_scheme(trimmed) {
        return None;
    }

    let (raw_path, raw_frag) = match trimmed.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (trimmed, None),
    };
    if raw_path.is_empty() {
        return None;
    }

    let decoded_path = percent_decode(raw_path);
    let decoded_frag = raw_frag.map(percent_decode);

    // 1. In-vault Markdown note link -> Pigcode wikilink (`[[target#heading|label]]`).
    if !is_image
        && let Some(resolved_note) = inventory.resolve_note_path(source_folder, &decoded_path)
    {
        let target = inventory.shortest_unique_note_target(resolved_note);
        let target_stem = stem_of_rel_path(resolved_note);
        let (heading, block_ref) = split_fragment(decoded_frag.as_deref());

        let trimmed_label = label.trim();
        let alias = if trimmed_label.is_empty()
            || (heading.is_none()
                && block_ref.is_none()
                && (trimmed_label == target_stem || trimmed_label == target))
        {
            None
        } else {
            Some(label)
        };
        return Some(format_wikilink(
            &target, heading, block_ref, alias, in_table,
        ));
    }

    // 2. Local vault asset link or image -> normalize percent-encoding / relative paths.
    if let Some(resolved_asset) =
        inventory.resolve_asset_path(source_folder, &decoded_path, is_image)
    {
        let needs_norm = raw_path.contains('%')
            || raw_path.starts_with("./")
            || raw_path.starts_with("../")
            || raw_path != resolved_asset;
        if !needs_norm {
            return None;
        }

        if is_image {
            let trimmed_alt = label.trim();
            let file_name = resolved_asset.rsplit('/').next().unwrap_or(resolved_asset);
            let alias = if trimmed_alt.is_empty()
                || trimmed_alt == file_name
                || is_obsidian_size_spec(trimmed_alt)
            {
                None
            } else {
                Some(trimmed_alt)
            };
            return Some(format_embed(resolved_asset, None, None, alias, in_table));
        }

        // Non-image local asset link (e.g. PDF/zip): rewrite to clean vault-relative link.
        if resolved_asset.contains(char::is_whitespace) {
            let alias = if label.trim().is_empty() {
                None
            } else {
                Some(label)
            };
            return Some(format_wikilink(resolved_asset, None, None, alias, in_table));
        }
        return Some(match decoded_frag {
            Some(ref f) if !f.is_empty() => format!("[{label}]({resolved_asset}#{f})"),
            _ => format!("[{label}]({resolved_asset})"),
        });
    }

    None
}

fn split_fragment(frag: Option<&str>) -> (Option<&str>, Option<&str>) {
    let Some(f) = frag.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if let Some(blk) = f.strip_prefix('^') {
        if blk.is_empty() {
            (None, None)
        } else {
            (None, Some(blk))
        }
    } else if let Some((h, b)) = f.split_once("#^") {
        let h_opt = (!h.is_empty()).then_some(h);
        let b_opt = (!b.is_empty()).then_some(b);
        (h_opt, b_opt)
    } else {
        (Some(f), None)
    }
}

fn format_wikilink(
    target: &str,
    heading: Option<&str>,
    block_ref: Option<&str>,
    alias: Option<&str>,
    in_table: bool,
) -> String {
    let mut inner = String::from(target);
    if let Some(h) = heading.filter(|s| !s.is_empty()) {
        inner.push('#');
        inner.push_str(h);
    }
    if let Some(b) = block_ref.filter(|s| !s.is_empty()) {
        inner.push_str("#^");
        inner.push_str(b);
    }
    if let Some(a) = alias.filter(|s| !s.is_empty()) {
        inner.push_str(if in_table { "\\|" } else { "|" });
        inner.push_str(a);
    }
    format!("[[{inner}]]")
}

fn format_embed(
    target: &str,
    heading: Option<&str>,
    block_ref: Option<&str>,
    alias: Option<&str>,
    in_table: bool,
) -> String {
    format!(
        "!{}",
        format_wikilink(target, heading, block_ref, alias, in_table)
    )
}

/// Returns `true` for Obsidian image size specs such as `400` or `400x300`.
fn is_obsidian_size_spec(alias: &str) -> bool {
    let s = alias.trim();
    if s.is_empty() {
        return false;
    }
    if let Some((w, h)) = s.split_once(['x', 'X']) {
        !w.is_empty()
            && !h.is_empty()
            && w.bytes().all(|b| b.is_ascii_digit())
            && h.bytes().all(|b| b.is_ascii_digit())
    } else {
        s.bytes().all(|b| b.is_ascii_digit())
    }
}

fn is_external_scheme(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
        || lower.starts_with("ftp://")
        || lower.starts_with("obsidian://")
        || lower.starts_with("file://")
}

/// Decodes `%XX` UTF-8 percent-encoded sequences (leaving `+` untouched).
/// Falls back to the original string if the decoded bytes are not valid UTF-8.
fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::KbEngine;
    use crate::index::sha256_hex;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pigcode-kb-import-{label}-{}",
            crate::ulid::generate_ulid()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn snapshot_tree_hashes(root: &Path) -> Vec<(String, String)> {
        fn visit(root: &Path, cur: &Path, out: &mut Vec<(String, String)>) {
            let mut entries: Vec<_> = fs::read_dir(cur).unwrap().map(|e| e.unwrap()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let p = entry.path();
                let meta = fs::symlink_metadata(&p).unwrap();
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if meta.file_type().is_symlink() {
                    let target = fs::read_link(&p).unwrap().to_string_lossy().into_owned();
                    out.push((rel, format!("symlink:{target}")));
                } else if meta.is_dir() {
                    out.push((rel, "dir".to_string()));
                    visit(root, &p, out);
                } else if meta.is_file() {
                    let bytes = fs::read(&p).unwrap();
                    out.push((rel, sha256_hex(&bytes)));
                }
            }
        }
        let mut out = Vec::new();
        visit(root, root, &mut out);
        out
    }

    #[test]
    fn import_obsidian_vault_is_strictly_readonly_and_normalizes_links_without_intrusion() {
        let base = make_temp_dir("obsidian");
        let src = base.join("source-vault");
        let dst = base.join("target-kb");
        let outside = base.join("outside-secret.md");

        fs::create_dir_all(src.join(".obsidian")).unwrap();
        fs::create_dir_all(src.join(".trash")).unwrap();
        fs::create_dir_all(src.join("docs/sub")).unwrap();
        fs::create_dir_all(src.join("attachments")).unwrap();

        fs::write(
            src.join(".obsidian/app.json"),
            r#"{"attachmentFolderPath": "attachments"}"#,
        )
        .unwrap();
        fs::write(src.join(".trash/deleted.md"), "# Deleted").unwrap();
        fs::write(src.join("board.canvas"), r#"{"nodes":[]}"#).unwrap();
        fs::write(src.join("tasks.base"), "views: []").unwrap();
        fs::write(src.join(".DS_Store"), b"junk").unwrap();
        fs::write(&outside, "# Secret Outside File").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, src.join("escape-link.md")).unwrap();

        // Plain untouched note (must be copied byte-for-byte verbatim with zero YAML injection).
        let plain_note = "# Plain Note\n\nJust normal text and [[Already Native]].\n";
        fs::write(src.join("Plain.md"), plain_note).unwrap();

        // Target note with spaces in filename.
        fs::write(
            src.join("docs/Architecture Guide.md"),
            "# Architecture Guide\n\n## Core Design\nDetails here.\n",
        )
        .unwrap();

        // Note with relative Markdown links, percent-encoded links, Obsidian sized embeds, and code fences.
        let rich_note = concat!(
            "---\n",
            "tags:\n",
            "  - engineering/kb\n",
            "---\n",
            "See [Guide](../Architecture%20Guide.md#Core%20Design) and [Plain](../../Plain.md).\n",
            "External stays: [Rust](https://www.rust-lang.org).\n",
            "Embed sized: ![[diagram.png|400x200]]\n",
            "Markdown encoded img: ![Arch Pic](../../attachments/arch%20v1.png)\n",
            "```markdown\n",
            "[DoNotRewrite](../Architecture%20Guide.md)\n",
            "![[diagram.png|400]]\n",
            "```\n",
            "Inline code `[Skip](../Architecture%20Guide.md)` untouched.\n",
        );
        fs::write(src.join("docs/sub/Overview.md"), rich_note).unwrap();

        // Non-UTF-8 .md file (must warn & skip without aborting).
        fs::write(src.join("broken-utf8.md"), [0xFF, 0xFE, 0x80, 0x81]).unwrap();

        // Assets.
        fs::write(
            src.join("attachments/diagram.png"),
            b"\x89PNG\r\n\x1a\ndiagram",
        )
        .unwrap();
        fs::write(
            src.join("attachments/arch v1.png"),
            b"\x89PNG\r\n\x1a\narchv1",
        )
        .unwrap();

        let before_snapshot = snapshot_tree_hashes(&src);

        let outcome = import_external_vault(&ImportExternalRequest {
            source_root: src.clone(),
            source_kind: ImportSourceKind::ObsidianVault,
            target_root: dst.clone(),
            target_name: "Imported Vault".to_string(),
            description: "One-way import".to_string(),
        })
        .expect("import_external_vault succeeds");

        // 1. Source directory 100% bit-exact untouched!
        let after_snapshot = snapshot_tree_hashes(&src);
        assert_eq!(
            before_snapshot, after_snapshot,
            "source vault MUST NOT be modified"
        );

        // 2. Counts & manifest.
        assert_eq!(outcome.notes_imported, 3);
        assert_eq!(outcome.assets_imported, 2);
        assert_eq!(outcome.links_rewritten, 4);
        assert_eq!(outcome.manifest.assets.dir, "attachments");
        assert!(dst.join(".pigcode-kb/manifest.json").is_file());
        assert!(!dst.join(".obsidian").exists());
        assert!(!dst.join(".trash").exists());
        assert!(!dst.join("board.canvas").exists());
        assert!(!dst.join("tasks.base").exists());
        assert!(!dst.join("escape-link.md").exists());

        // 3. Warnings include .obsidian, .trash, .canvas, .base, non-UTF-8, and symlink (on unix).
        let joined_warnings = outcome.warnings.join("\n");
        assert!(joined_warnings.contains(".obsidian/"), "{joined_warnings}");
        assert!(joined_warnings.contains(".trash/"), "{joined_warnings}");
        assert!(joined_warnings.contains(".canvas"), "{joined_warnings}");
        assert!(joined_warnings.contains(".base"), "{joined_warnings}");
        assert!(joined_warnings.contains("非 UTF-8"), "{joined_warnings}");
        #[cfg(unix)]
        assert!(joined_warnings.contains("符号链接"), "{joined_warnings}");

        // 4. Plain note is 100% byte-for-byte verbatim (zero YAML injection).
        let copied_plain = fs::read_to_string(dst.join("Plain.md")).unwrap();
        assert_eq!(copied_plain, plain_note);

        // 5. Rewritten links are normalized accurately while code fence & inline code stay untouched.
        let copied_rich = fs::read_to_string(dst.join("docs/sub/Overview.md")).unwrap();
        assert!(
            copied_rich.contains("[[Architecture Guide#Core Design|Guide]]"),
            "{copied_rich}"
        );
        assert!(copied_rich.contains("[[Plain]]"), "{copied_rich}");
        assert!(
            copied_rich.contains("[Rust](https://www.rust-lang.org)"),
            "{copied_rich}"
        );
        assert!(
            copied_rich.contains("![[attachments/diagram.png]]"),
            "{copied_rich}"
        );
        assert!(
            copied_rich.contains("![[attachments/arch v1.png|Arch Pic]]"),
            "{copied_rich}"
        );
        assert!(
            copied_rich.contains("[DoNotRewrite](../Architecture%20Guide.md)"),
            "code fence must remain untouched: {copied_rich}"
        );
        assert!(
            copied_rich.contains("`[Skip](../Architecture%20Guide.md)`"),
            "inline code must remain untouched: {copied_rich}"
        );

        // 6. Indexing the imported KB resolves all rewritten links cleanly.
        let data_dir = base.join("data");
        let mut engine = KbEngine::open(&dst, &data_dir, "Imported Vault").unwrap();
        let report = engine.reindex_all(false).unwrap();
        assert_eq!(report.indexed_notes, 3);
        assert_eq!(report.indexed_assets, 2);

        let _cleanup = fs::remove_dir_all(&base);
    }

    #[test]
    fn import_rejects_overlap_and_non_empty_target() {
        let base = make_temp_dir("reject");
        let src = base.join("src");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::write(src.join("a.md"), "# A").unwrap();

        // Same directory
        let err = import_external_vault(&ImportExternalRequest {
            source_root: src.clone(),
            source_kind: ImportSourceKind::MarkdownFolder,
            target_root: src.clone(),
            target_name: "Same".to_string(),
            description: String::new(),
        })
        .expect_err("same dir must fail");
        assert!(matches!(err, EngineError::InvalidPath { .. }));

        // Target inside source
        let err = import_external_vault(&ImportExternalRequest {
            source_root: src.clone(),
            source_kind: ImportSourceKind::MarkdownFolder,
            target_root: src.join("sub-target"),
            target_name: "Child".to_string(),
            description: String::new(),
        })
        .expect_err("child dir must fail");
        assert!(matches!(err, EngineError::InvalidPath { .. }));

        // Target is parent of source
        let err = import_external_vault(&ImportExternalRequest {
            source_root: src.join("nested"),
            source_kind: ImportSourceKind::MarkdownFolder,
            target_root: src.clone(),
            target_name: "Parent".to_string(),
            description: String::new(),
        })
        .expect_err("parent dir must fail");
        assert!(matches!(err, EngineError::InvalidPath { .. }));

        // Non-empty target directory
        let occupied = base.join("occupied");
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("existing.txt"), "keep").unwrap();
        let err = import_external_vault(&ImportExternalRequest {
            source_root: src.clone(),
            source_kind: ImportSourceKind::MarkdownFolder,
            target_root: occupied.clone(),
            target_name: "Occupied".to_string(),
            description: String::new(),
        })
        .expect_err("non-empty target must fail");
        assert!(matches!(err, EngineError::AlreadyExists(_)));

        let _cleanup = fs::remove_dir_all(&base);
    }
}
