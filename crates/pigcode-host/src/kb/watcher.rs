//! Real-time `notify` filesystem watcher for registered Knowledge Bases with content-hash-aware
//! self-write echo suppression and 150ms event coalescing debounce (`research/knowledge-base.md` §4.3).

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::sleep_until;
use tracing::{debug, warn};

/// Canonical filesystem debounce window per `research/knowledge-base.md` §4.3.
pub const DEFAULT_KB_FS_DEBOUNCE: Duration = Duration::from_millis(150);

/// Retention window for host self-write echo suppression entries.
const DEFAULT_ECHO_SUPPRESSION_TTL: Duration = Duration::from_millis(1_500);

/// Default glob patterns ignored across every Knowledge Base root.
pub const DEFAULT_KB_IGNORE_GLOBS: &[&str] =
    &[".git/**", "node_modules/**", "target/**", ".obsidian/**"];

/// Errors returned while starting or updating a [`KbFsWatcher`].
#[derive(Debug, Error)]
pub enum KbWatcherError {
    #[error("filesystem watcher error: {0}")]
    Notify(#[from] notify::Error),

    #[error("cannot watch knowledge base root `{path}`: {source}")]
    InvalidRoot {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Classification of a watched `.pigcode-kb/` schema file change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WatchedSchemaKind {
    Manifest,
    NoteType,
    DataView,
    Template,
}

/// A single classified, deduplicated filesystem change inside a watched Knowledge Base.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KbFsChange {
    Note {
        rel_path: String,
    },
    Schema {
        kind: WatchedSchemaKind,
        rel_path: String,
    },
    Asset {
        rel_path: String,
    },
}

/// Debounced batch of external filesystem changes for a single Knowledge Base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbFsBatch {
    pub kb_id: String,
    pub changes: Vec<KbFsChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExpectedDiskState {
    Sha256(String),
    Deleted,
}

#[derive(Debug, Clone)]
struct SuppressionEntry {
    expected: ExpectedDiskState,
    expires_at: Instant,
}

/// Content-hash-aware self-write echo suppressor.
///
/// Unlike blind time-window suppression, checking the on-disk SHA-256 ensures that:
/// 1. OS filesystem events caused by Pigcode Host's own writes are suppressed cleanly.
/// 2. Immediate subsequent external edits to the exact same file (different SHA-256) are NEVER
///    swallowed even if they occur milliseconds after a host write.
#[derive(Debug, Default, Clone)]
pub struct EchoSuppressor {
    inner: Arc<Mutex<HashMap<(String, String), SuppressionEntry>>>,
}

impl EchoSuppressor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a host-initiated file write with its expected SHA-256 hex digest.
    pub fn record_write(&self, kb_id: &str, rel_path: &str, content_sha256: impl Into<String>) {
        self.record(
            kb_id,
            rel_path,
            ExpectedDiskState::Sha256(content_sha256.into()),
        );
    }

    /// Records a host-initiated file write by hashing `bytes`.
    pub fn record_write_bytes(&self, kb_id: &str, rel_path: &str, bytes: &[u8]) {
        self.record_write(kb_id, rel_path, sha256_hex(bytes));
    }

    /// Records a host-initiated file deletion or rename-away.
    pub fn record_delete(&self, kb_id: &str, rel_path: &str) {
        self.record(kb_id, rel_path, ExpectedDiskState::Deleted);
    }

    fn record(&self, kb_id: &str, rel_path: &str, expected: ExpectedDiskState) {
        let now = Instant::now();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, entry| entry.expires_at > now);
        guard.insert(
            (kb_id.to_owned(), rel_path.to_owned()),
            SuppressionEntry {
                expected,
                expires_at: now + DEFAULT_ECHO_SUPPRESSION_TTL,
            },
        );
    }

    /// Returns `true` if the current on-disk state at `abs_path` matches a non-expired host write
    /// or deletion, meaning the OS watcher event is a self-echo and should be ignored.
    pub fn should_suppress(&self, kb_id: &str, rel_path: &str, abs_path: &Path) -> bool {
        let now = Instant::now();
        let key = (kb_id.to_owned(), rel_path.to_owned());
        let expected = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.get(&key) {
                Some(entry) if entry.expires_at > now => Some(entry.expected.clone()),
                Some(_) => {
                    guard.remove(&key);
                    None
                }
                None => None,
            }
        };

        let Some(expected) = expected else {
            return false;
        };

        let matches_self = match expected {
            ExpectedDiskState::Deleted => !abs_path.exists(),
            ExpectedDiskState::Sha256(expected_hex) => {
                pigcode_kb::index::hash_file_sha256(abs_path)
                    .is_ok_and(|actual| actual == expected_hex)
            }
        };

        if !matches_self {
            // External state diverged from host write — remove stale suppression immediately.
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&key);
        }

        matches_self
    }
}

#[derive(Debug, Clone)]
struct WatchedKb {
    kb_id: String,
    canonical_root: PathBuf,
    ignore_globs: Vec<String>,
}

struct WatcherShared {
    watcher: RecommendedWatcher,
    roots: HashMap<String, WatchedKb>,
}

/// Real-time debounced filesystem watcher shared across all registered Knowledge Bases on the host.
pub struct KbFsWatcher {
    shared: Arc<Mutex<WatcherShared>>,
    suppressor: EchoSuppressor,
    shutdown_tx: watch::Sender<bool>,
    task_handle: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for KbFsWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let watched_count = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .roots
            .len();
        f.debug_struct("KbFsWatcher")
            .field("watched_kbs", &watched_count)
            .finish()
    }
}

impl KbFsWatcher {
    /// Starts a new [`KbFsWatcher`] delivering debounced external change batches to `batch_tx`.
    pub fn start(
        batch_tx: mpsc::UnboundedSender<KbFsBatch>,
        debounce: Duration,
    ) -> Result<Self, KbWatcherError> {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => {
                if !event.paths.is_empty() {
                    let _sent = raw_tx.send(event.paths);
                }
            }
            Err(err) => {
                warn!(error = %err, "notify filesystem watcher reported error");
            }
        })?;

        let shared = Arc::new(Mutex::new(WatcherShared {
            watcher,
            roots: HashMap::new(),
        }));
        let suppressor = EchoSuppressor::new();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let task_handle = if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let shared_bg = Arc::clone(&shared);
            let supp_bg = suppressor.clone();
            Some(rt.spawn(run_debounce_loop(
                raw_rx,
                shared_bg,
                supp_bg,
                batch_tx,
                debounce,
                shutdown_rx,
            )))
        } else {
            debug!("KbFsWatcher created outside a Tokio runtime; debounce loop disabled");
            None
        };

        Ok(Self {
            shared,
            suppressor,
            shutdown_tx,
            task_handle: Mutex::new(task_handle),
        })
    }

    /// Returns a handle to the content-hash-aware [`EchoSuppressor`].
    #[must_use]
    pub fn suppressor(&self) -> EchoSuppressor {
        self.suppressor.clone()
    }

    /// Registers a Knowledge Base root directory for recursive watching.
    pub fn watch_kb(
        &self,
        kb_id: impl Into<String>,
        root_path: &Path,
        ignore_globs: Vec<String>,
    ) -> Result<(), KbWatcherError> {
        let kb_id = kb_id.into();
        let canonical_root =
            fs::canonicalize(root_path).map_err(|source| KbWatcherError::InvalidRoot {
                path: root_path.display().to_string(),
                source,
            })?;

        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = guard.roots.remove(&kb_id) {
            let _unwatched = guard.watcher.unwatch(&prev.canonical_root);
        }
        guard
            .watcher
            .watch(&canonical_root, RecursiveMode::Recursive)?;
        guard.roots.insert(
            kb_id.clone(),
            WatchedKb {
                kb_id,
                canonical_root,
                ignore_globs,
            },
        );
        Ok(())
    }

    /// Stops watching a Knowledge Base root directory.
    pub fn unwatch_kb(&self, kb_id: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = guard.roots.remove(kb_id)
            && let Err(err) = guard.watcher.unwatch(&prev.canonical_root)
        {
            debug!(
                kb_id,
                root = %prev.canonical_root.display(),
                error = %err,
                "best-effort unwatch of knowledge base root returned error"
            );
        }
    }

    /// Updates ignore globs for an already-watched Knowledge Base.
    pub fn update_ignore_globs(&self, kb_id: &str, ignore_globs: Vec<String>) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.roots.get_mut(kb_id) {
            entry.ignore_globs = ignore_globs;
        }
    }

    /// Records a host-initiated write so its OS watcher echo is suppressed.
    pub fn suppress_write(&self, kb_id: &str, rel_path: &str, content_sha256: impl Into<String>) {
        self.suppressor
            .record_write(kb_id, rel_path, content_sha256);
    }

    /// Records a host-initiated write by raw bytes so its OS watcher echo is suppressed.
    pub fn suppress_write_bytes(&self, kb_id: &str, rel_path: &str, bytes: &[u8]) {
        self.suppressor.record_write_bytes(kb_id, rel_path, bytes);
    }

    /// Records a host-initiated deletion so its OS watcher echo is suppressed.
    pub fn suppress_delete(&self, kb_id: &str, rel_path: &str) {
        self.suppressor.record_delete(kb_id, rel_path);
    }

    /// Stops the debounce task and releases all active OS directory watches.
    pub async fn shutdown(&self) {
        let _prev = self.shutdown_tx.send_replace(true);
        {
            let mut guard = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let roots: Vec<PathBuf> = guard
                .roots
                .drain()
                .map(|(_, entry)| entry.canonical_root)
                .collect();
            for root in roots {
                let _unwatched = guard.watcher.unwatch(&root);
            }
        }
        let handle = {
            let mut guard = self
                .task_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        if let Some(join) = handle {
            let _joined = join.await;
        }
    }
}

impl Drop for KbFsWatcher {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

struct PendingKbBucket {
    deadline: tokio::time::Instant,
    changes: BTreeSet<KbFsChange>,
}

async fn run_debounce_loop(
    mut raw_rx: mpsc::UnboundedReceiver<Vec<PathBuf>>,
    shared: Arc<Mutex<WatcherShared>>,
    suppressor: EchoSuppressor,
    batch_tx: mpsc::UnboundedSender<KbFsBatch>,
    debounce: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut pending: HashMap<String, PendingKbBucket> = HashMap::new();

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        let next_deadline = pending.values().map(|b| b.deadline).min();

        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            () = async {
                if let Some(deadline) = next_deadline {
                    sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if next_deadline.is_some() => {
                let now = tokio::time::Instant::now();
                let due_ids: Vec<String> = pending
                    .iter()
                    .filter(|(_, bucket)| bucket.deadline <= now)
                    .map(|(kb_id, _)| kb_id.clone())
                    .collect();

                for kb_id in due_ids {
                    if let Some(bucket) = pending.remove(&kb_id) {
                        let root_opt = {
                            let guard = shared
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.roots.get(&kb_id).map(|w| w.canonical_root.clone())
                        };
                        let Some(root) = root_opt else {
                            continue;
                        };
                        let filtered: Vec<KbFsChange> = bucket
                            .changes
                            .into_iter()
                            .filter(|change| {
                                let rel = change_rel_path(change);
                                let abs = root.join(rel);
                                !suppressor.should_suppress(&kb_id, rel, &abs)
                            })
                            .collect();
                        if !filtered.is_empty()
                            && batch_tx
                                .send(KbFsBatch {
                                    kb_id,
                                    changes: filtered,
                                })
                                .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            maybe_paths = raw_rx.recv() => {
                let Some(paths) = maybe_paths else {
                    break;
                };
                let roots_snapshot: Vec<WatchedKb> = {
                    let guard = shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.roots.values().cloned().collect()
                };
                if roots_snapshot.is_empty() {
                    continue;
                }

                let deadline = tokio::time::Instant::now() + debounce;
                for raw_path in paths {
                    // Canonicalize existing paths when possible so macOS `/var` vs `/private/var`
                    // matches `canonical_root`; for deleted files canonicalize parent dir.
                    let resolved = resolve_event_path(&raw_path);
                    for watched in &roots_snapshot {
                        let Ok(rel) = resolved.strip_prefix(&watched.canonical_root) else {
                            continue;
                        };
                        let Some(rel_str) = path_to_posix_rel(rel) else {
                            continue;
                        };
                        if should_ignore_rel_path(&rel_str, &watched.ignore_globs) {
                            continue;
                        }
                        let Some(change) = classify_rel_path(&rel_str, &resolved) else {
                            continue;
                        };
                        let bucket = pending.entry(watched.kb_id.clone()).or_insert_with(|| {
                            PendingKbBucket {
                                deadline,
                                changes: BTreeSet::new(),
                            }
                        });
                        bucket.deadline = deadline;
                        bucket.changes.insert(change);
                    }
                }
            }
        }
    }
}

fn change_rel_path(change: &KbFsChange) -> &str {
    match change {
        KbFsChange::Note { rel_path }
        | KbFsChange::Schema { rel_path, .. }
        | KbFsChange::Asset { rel_path } => rel_path,
    }
}

fn resolve_event_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

fn path_to_posix_rel(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() {
                    return None;
                }
                parts.push(s);
            }
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn is_temp_or_os_noise(rel_path: &str) -> bool {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    matches!(file_name, ".DS_Store" | "Thumbs.db")
        || file_name.ends_with(".tmp")
        || file_name.ends_with(".swp")
        || file_name.ends_with(".swo")
        || file_name.ends_with('~')
        || file_name.starts_with(".#")
        || file_name.starts_with(".pigcode-kb-tmp-")
}

/// Classifies recognized `.pigcode-kb/` schema files (`manifest.json`, `types/<slug>.json`,
/// `views/<slug>.json`, `templates/<slug>.md`). Returns `None` for dotfiles, nested subdirs,
/// temporary files, or unrecognized files under `.pigcode-kb/`.
fn classify_schema_rel_path(rel_path: &str) -> Option<WatchedSchemaKind> {
    if rel_path == ".pigcode-kb/manifest.json" {
        return Some(WatchedSchemaKind::Manifest);
    }
    if let Some(file) = rel_path.strip_prefix(".pigcode-kb/types/")
        && !file.is_empty()
        && !file.contains('/')
        && !file.starts_with('.')
        && file.ends_with(".json")
    {
        return Some(WatchedSchemaKind::NoteType);
    }
    if let Some(file) = rel_path.strip_prefix(".pigcode-kb/views/")
        && !file.is_empty()
        && !file.contains('/')
        && !file.starts_with('.')
        && file.ends_with(".json")
    {
        return Some(WatchedSchemaKind::DataView);
    }
    if let Some(file) = rel_path.strip_prefix(".pigcode-kb/templates/")
        && !file.is_empty()
        && !file.contains('/')
        && !file.starts_with('.')
        && file.ends_with(".md")
    {
        return Some(WatchedSchemaKind::Template);
    }
    None
}

/// Returns `true` if `rel_path` matches built-in temp patterns, default ignores, or manifest globs.
///
/// Recognized `.pigcode-kb/` schema files (`manifest.json`, `types/*.json`, `views/*.json`,
/// `templates/*.md`) are exempt from note-scanning ignore globs (such as `".pigcode-kb/**"`) so
/// external schema edits still emit `kb.schemaChanged`, while temporary/swap files inside
/// `.pigcode-kb/` remain strictly ignored.
#[must_use]
pub fn should_ignore_rel_path(rel_path: &str, custom_globs: &[String]) -> bool {
    if is_temp_or_os_noise(rel_path) {
        return true;
    }

    if classify_schema_rel_path(rel_path).is_some() {
        return false;
    }

    if pigcode_kb::is_reserved_internal_path(rel_path) {
        return true;
    }
    for pattern in DEFAULT_KB_IGNORE_GLOBS {
        if simple_glob_match(pattern, rel_path) {
            return true;
        }
    }
    for pattern in custom_globs {
        if simple_glob_match(pattern, rel_path) {
            return true;
        }
    }
    false
}

/// Lightweight deterministic glob matcher supporting `**`, `*`, and `?` over POSIX paths.
#[must_use]
pub fn simple_glob_match(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if let Some(prefix) = pat.strip_suffix("/**") {
        let trimmed = prefix.trim_end_matches('/');
        return path == trimmed || path.starts_with(&format!("{trimmed}/"));
    }
    glob_match_segments(
        &pat.split('/').collect::<Vec<_>>(),
        &path.split('/').collect::<Vec<_>>(),
    )
}

fn glob_match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            glob_match_segments(&pat[1..], path)
                || (!path.is_empty() && glob_match_segments(pat, &path[1..]))
        }
        (Some(p), Some(s)) => wildcard_match(p, s) && glob_match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s_idx) = star_idx {
            pi = s_idx + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Classifies a normalized relative path into a [`KbFsChange`], returning `None` for directory-only
/// events or unrecognized hidden internal files.
#[must_use]
pub fn classify_rel_path(rel_path: &str, abs_path: &Path) -> Option<KbFsChange> {
    if abs_path.is_dir() {
        return None;
    }

    if let Some(kind) = classify_schema_rel_path(rel_path) {
        return Some(KbFsChange::Schema {
            kind,
            rel_path: rel_path.to_owned(),
        });
    }
    if rel_path == ".pigcode-kb" || rel_path.starts_with(".pigcode-kb/") {
        return None;
    }

    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        Some(KbFsChange::Note {
            rel_path: rel_path.to_owned(),
        })
    } else {
        Some(KbFsChange::Asset {
            rel_path: rel_path.to_owned(),
        })
    }
}

/// Computes lowercase hex SHA-256 digest for `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::time::timeout;

    #[test]
    fn glob_and_ignore_rules_filter_vcs_and_temp_files() {
        let default_globs = pigcode_kb::default_ignore_globs();
        assert!(should_ignore_rel_path(".git/HEAD", &default_globs));
        assert!(should_ignore_rel_path(
            "node_modules/pkg/index.js",
            &default_globs
        ));
        assert!(should_ignore_rel_path("target/debug/app", &default_globs));
        assert!(should_ignore_rel_path(
            ".obsidian/workspace.json",
            &default_globs
        ));
        assert!(should_ignore_rel_path("notes/.DS_Store", &default_globs));
        assert!(should_ignore_rel_path("notes/a.md.tmp", &default_globs));
        assert!(!should_ignore_rel_path(
            "notes/architecture.md",
            &default_globs
        ));
        // Recognized `.pigcode-kb/` schema files MUST bypass `.pigcode-kb/**` so external edits
        // fire `kb.schemaChanged`, while temp/swap/unrecognized files inside `.pigcode-kb/` stay ignored.
        assert!(!should_ignore_rel_path(
            ".pigcode-kb/manifest.json",
            &default_globs
        ));
        assert!(!should_ignore_rel_path(
            ".pigcode-kb/types/adr.json",
            &default_globs
        ));
        assert!(!should_ignore_rel_path(
            ".pigcode-kb/views/board.json",
            &default_globs
        ));
        assert!(!should_ignore_rel_path(
            ".pigcode-kb/templates/adr.md",
            &default_globs
        ));
        assert!(should_ignore_rel_path(
            ".pigcode-kb/types/adr.json.swp",
            &default_globs
        ));
        assert!(should_ignore_rel_path(
            ".pigcode-kb/types/.adr.json.01ABC.tmp",
            &default_globs
        ));
        assert!(should_ignore_rel_path(
            ".pigcode-kb/other/notes.txt",
            &default_globs
        ));
        assert!(should_ignore_rel_path(
            "drafts/wip.md",
            &["drafts/**".to_owned()]
        ));
    }

    #[tokio::test]
    async fn watcher_debounces_external_edits_and_suppresses_exact_self_writes() {
        let dir = TempDir::new().expect("tempdir");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watcher = KbFsWatcher::start(tx, Duration::from_millis(120)).expect("start watcher");
        watcher
            .watch_kb("kb_test", dir.path(), pigcode_kb::default_ignore_globs())
            .expect("watch kb");

        // Give OS watcher a brief moment to register.
        tokio::time::sleep(Duration::from_millis(80)).await;

        // 1. Host self-write with echo suppression should produce NO external event.
        let self_note = dir.path().join("self.md");
        let self_bytes = b"# Self Write\n";
        watcher.suppress_write_bytes("kb_test", "self.md", self_bytes);
        fs::write(&self_note, self_bytes).expect("write self.md");

        let spurious = timeout(Duration::from_millis(350), rx.recv()).await;
        assert!(
            spurious.is_err(),
            "self-write echo should have been suppressed, got: {spurious:?}"
        );

        // 2. Immediate external modification of the SAME file with different content MUST fire!
        fs::write(&self_note, b"# Externally Modified\n").expect("external write self.md");
        let batch = timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for external modification batch")
            .expect("watcher channel open");
        assert_eq!(batch.kb_id, "kb_test");
        assert!(batch.changes.contains(&KbFsChange::Note {
            rel_path: "self.md".to_owned(),
        }));

        // 3. Schema file change under .pigcode-kb/types/ classifies as NoteType.
        fs::create_dir_all(dir.path().join(".pigcode-kb/types")).expect("mkdir types");
        fs::write(
            dir.path().join(".pigcode-kb/types/adr.json"),
            br#"{"schemaVersion":1,"slug":"adr","name":"ADR","fields":[]}"#,
        )
        .expect("write adr.json");

        let mut saw_schema = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) = timeout(Duration::from_millis(500), rx.recv()).await
                && ev.changes.contains(&KbFsChange::Schema {
                    kind: WatchedSchemaKind::NoteType,
                    rel_path: ".pigcode-kb/types/adr.json".to_owned(),
                })
            {
                saw_schema = true;
                break;
            }
        }
        assert!(saw_schema, "expected NoteType schema change event");

        watcher.shutdown().await;
    }
}
