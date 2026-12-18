//! Mtime-cached local model context-window resolver bridging user CLI configs and local model
//! catalogs (`opencode.json`, `~/.cache/opencode/models.json`, `~/.codex/config.toml`,
//! `~/.codex/models_cache.json`) ahead of the static [`infer_model_context_window`] fallback.
//!
//! Resolution precedence (below live runtime protocol reporting):
//! 1. Explicit user CLI config overrides (`opencode.json[c]` per-model `limit.context`; for
//!    Codex threads, `config.toml` top-level `model_context_window`).
//! 2. Local CLI model catalog caches (`~/.codex/models_cache.json` and
//!    `~/.cache/opencode/models.json`), preferring exact `<provider>/<model>` matches over bare
//!    `<model>` names.
//! 3. Pure static fallback [`infer_model_context_window`].

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::Value;

/// File-stat stamp `(modified_time, byte_len)` used for cheap zero-parse cache validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// Configurable filesystem roots for [`LocalModelContextCatalog`].
#[derive(Debug, Clone, Default)]
pub struct LocalContextCatalogRoots {
    /// Candidate OpenCode user config files (`opencode.json` / `opencode.jsonc`), highest priority first.
    pub opencode_config_files: Vec<PathBuf>,
    /// OpenCode cached models catalog (`~/.cache/opencode/models.json`).
    pub opencode_models_cache: Option<PathBuf>,
    /// Codex user config file (`~/.codex/config.toml`).
    pub codex_config_file: Option<PathBuf>,
    /// Codex cached models catalog (`~/.codex/models_cache.json`).
    pub codex_models_cache: Option<PathBuf>,
}

impl LocalContextCatalogRoots {
    /// Resolves default local CLI config and model-cache paths from the OS environment.
    #[must_use]
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            });

        let mut opencode_config_files = Vec::new();
        if let Some(dir) = std::env::var_os("OPENCODE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            opencode_config_files.push(dir.join("opencode.json"));
            opencode_config_files.push(dir.join("opencode.jsonc"));
        }
        let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        if let Some(cfg) = xdg_config {
            let dir = cfg.join("opencode");
            for name in ["opencode.json", "opencode.jsonc"] {
                let candidate = dir.join(name);
                if !opencode_config_files.contains(&candidate) {
                    opencode_config_files.push(candidate);
                }
            }
        }

        let opencode_models_cache = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(|c| PathBuf::from(c).join("opencode").join("models.json"))
            .or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".cache").join("opencode").join("models.json"))
            });

        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        let codex_config_file = codex_home.as_ref().map(|d| d.join("config.toml"));
        let codex_models_cache = codex_home.as_ref().map(|d| d.join("models_cache.json"));

        Self {
            opencode_config_files,
            opencode_models_cache,
            codex_config_file,
            codex_models_cache,
        }
    }
}

#[derive(Debug, Default)]
struct OpenCodeConfigLimits {
    active_exact: HashMap<String, u64>,
    active_bare: HashMap<String, u64>,
    disabled_exact: HashMap<String, u64>,
    disabled_bare: HashMap<String, u64>,
}

#[derive(Debug, Default)]
struct ModelCatalogLimits {
    exact: HashMap<String, u64>,
    bare: HashMap<String, u64>,
}

struct CachedEntry<T> {
    stamp: Option<FileStamp>,
    value: Arc<T>,
}

/// Thread-safe, mtime-cached resolver for local CLI model context-window limits.
pub struct LocalModelContextCatalog {
    roots: LocalContextCatalogRoots,
    opencode_config_cache: Mutex<HashMap<PathBuf, CachedEntry<OpenCodeConfigLimits>>>,
    opencode_models_cache: Mutex<HashMap<PathBuf, CachedEntry<ModelCatalogLimits>>>,
    codex_config_cache: Mutex<HashMap<PathBuf, CachedEntry<Option<u64>>>>,
    codex_models_cache: Mutex<HashMap<PathBuf, CachedEntry<ModelCatalogLimits>>>,
}

impl LocalModelContextCatalog {
    /// Creates a catalog backed by explicit roots (deterministic in tests).
    #[must_use]
    pub fn with_roots(roots: LocalContextCatalogRoots) -> Self {
        Self {
            roots,
            opencode_config_cache: Mutex::new(HashMap::new()),
            opencode_models_cache: Mutex::new(HashMap::new()),
            codex_config_cache: Mutex::new(HashMap::new()),
            codex_models_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Resolves a model's context window (in tokens) across:
    /// 1. Explicit user config (`opencode.json[c]` per-model `limit.context`; for Codex threads,
    ///    `config.toml` `model_context_window` when `include_codex_global_override` is `true`).
    /// 2. Local CLI model catalog caches (`models_cache.json`, `models.json`).
    /// 3. Static [`infer_model_context_window`] fallback.
    #[must_use]
    pub fn resolve(
        &self,
        model_candidates: &[&str],
        agent_hint: Option<&str>,
        include_codex_global_override: bool,
        extra_config_dir: Option<&Path>,
    ) -> Option<u64> {
        let normalized: Vec<String> = model_candidates
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "default" && s != "unknown")
            .collect();
        if normalized.is_empty() {
            return None;
        }

        let is_codex = is_codex_hint(agent_hint);
        let is_claude = is_claude_hint(agent_hint);

        // Gather candidate OpenCode config files (instance override first, then user defaults).
        let mut oc_config_files: Vec<PathBuf> = Vec::new();
        if let Some(dir) = extra_config_dir {
            oc_config_files.push(dir.join("opencode.json"));
            oc_config_files.push(dir.join("opencode.jsonc"));
        }
        for path in &self.roots.opencode_config_files {
            if !oc_config_files.contains(path) {
                oc_config_files.push(path.clone());
            }
        }
        let oc_configs: Vec<Arc<OpenCodeConfigLimits>> = oc_config_files
            .iter()
            .filter_map(|p| self.load_opencode_config(p))
            .collect();

        // Tier 2a: Exact `<provider>/<model>` in user `opencode.json[c]` (active providers first).
        for cand in &normalized {
            if cand.contains('/') {
                for cfg in &oc_configs {
                    if let Some(&ctx) = cfg.active_exact.get(cand) {
                        return Some(ctx);
                    }
                }
                for cfg in &oc_configs {
                    if let Some(&ctx) = cfg.disabled_exact.get(cand) {
                        return Some(ctx);
                    }
                }
            }
        }

        // Tier 2b: Codex top-level `model_context_window` override in `config.toml` (Codex threads only).
        if include_codex_global_override && is_codex {
            if let Some(dir) = extra_config_dir
                && let Some(ctx) = self.load_codex_config_window(&dir.join("config.toml"))
            {
                return Some(ctx);
            }
            if let Some(path) = self.roots.codex_config_file.as_deref()
                && let Some(ctx) = self.load_codex_config_window(path)
            {
                return Some(ctx);
            }
        }

        // Tier 2c: Bare `<model>` in user `opencode.json[c]` (active before disabled).
        for cand in &normalized {
            let bare = bare_model_id(cand);
            if is_claude && bare.contains("claude") {
                continue;
            }
            for cfg in &oc_configs {
                if let Some(&ctx) = cfg.active_bare.get(bare) {
                    return Some(ctx);
                }
            }
            for cfg in &oc_configs {
                if let Some(&ctx) = cfg.disabled_bare.get(bare) {
                    return Some(ctx);
                }
            }
        }

        // Gather local catalog caches (Codex `models_cache.json` + OpenCode `models.json`).
        let mut codex_catalogs: Vec<Arc<ModelCatalogLimits>> = Vec::new();
        if let Some(dir) = extra_config_dir
            && let Some(cat) = self.load_codex_models_cache(&dir.join("models_cache.json"))
        {
            codex_catalogs.push(cat);
        }
        if let Some(path) = self.roots.codex_models_cache.as_deref()
            && let Some(cat) = self.load_codex_models_cache(path)
        {
            codex_catalogs.push(cat);
        }
        let opencode_catalog = self
            .roots
            .opencode_models_cache
            .as_deref()
            .and_then(|p| self.load_opencode_models_cache(p));

        // Tier 3a: Exact `<provider>/<model>` in local CLI catalog caches.
        for cand in &normalized {
            if cand.contains('/') {
                for cat in &codex_catalogs {
                    if let Some(&ctx) = cat.exact.get(cand) {
                        return Some(ctx);
                    }
                }
                if let Some(ref cat) = opencode_catalog
                    && let Some(&ctx) = cat.exact.get(cand)
                {
                    return Some(ctx);
                }
            }
        }

        // Tier 3b: Bare `<model>` in local CLI catalog caches (guarded for native Claude models so
        // third-party `opencode/claude-*` 1M entries never mask official Anthropic 200K defaults).
        for cand in &normalized {
            let bare = bare_model_id(cand);
            if is_claude && bare.contains("claude") {
                continue;
            }
            for cat in &codex_catalogs {
                if let Some(&ctx) = cat.bare.get(bare) {
                    return Some(ctx);
                }
            }
            if let Some(ref cat) = opencode_catalog
                && let Some(&ctx) = cat.bare.get(bare)
            {
                return Some(ctx);
            }
        }

        // Tier 4: Pure static model-family fallback.
        for cand in &normalized {
            if let Some(ctx) = infer_model_context_window(cand) {
                return Some(ctx);
            }
        }
        None
    }

    fn load_opencode_config(&self, path: &Path) -> Option<Arc<OpenCodeConfigLimits>> {
        let stamp = FileStamp::of(path)?;
        let mut cache = self
            .opencode_config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.get(path)
            && entry.stamp == Some(stamp)
        {
            return Some(Arc::clone(&entry.value));
        }
        let parsed = Arc::new(parse_opencode_config_file(path));
        cache.insert(
            path.to_path_buf(),
            CachedEntry {
                stamp: Some(stamp),
                value: Arc::clone(&parsed),
            },
        );
        Some(parsed)
    }

    fn load_opencode_models_cache(&self, path: &Path) -> Option<Arc<ModelCatalogLimits>> {
        let stamp = FileStamp::of(path)?;
        let mut cache = self
            .opencode_models_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.get(path)
            && entry.stamp == Some(stamp)
        {
            return Some(Arc::clone(&entry.value));
        }
        let parsed = Arc::new(parse_opencode_models_cache_file(path));
        cache.insert(
            path.to_path_buf(),
            CachedEntry {
                stamp: Some(stamp),
                value: Arc::clone(&parsed),
            },
        );
        Some(parsed)
    }

    fn load_codex_config_window(&self, path: &Path) -> Option<u64> {
        let stamp = FileStamp::of(path)?;
        let mut cache = self
            .codex_config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.get(path)
            && entry.stamp == Some(stamp)
        {
            return *entry.value;
        }
        let parsed = parse_codex_config_context_window_file(path);
        cache.insert(
            path.to_path_buf(),
            CachedEntry {
                stamp: Some(stamp),
                value: Arc::new(parsed),
            },
        );
        parsed
    }

    fn load_codex_models_cache(&self, path: &Path) -> Option<Arc<ModelCatalogLimits>> {
        let stamp = FileStamp::of(path)?;
        let mut cache = self
            .codex_models_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.get(path)
            && entry.stamp == Some(stamp)
        {
            return Some(Arc::clone(&entry.value));
        }
        let parsed = Arc::new(parse_codex_models_cache_file(path));
        cache.insert(
            path.to_path_buf(),
            CachedEntry {
                stamp: Some(stamp),
                value: Arc::clone(&parsed),
            },
        );
        Some(parsed)
    }
}

fn default_catalog() -> &'static LocalModelContextCatalog {
    static CATALOG: OnceLock<LocalModelContextCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        // Keep unit tests 100% isolated from developer `$HOME` configs; tests exercise filesystem
        // loading explicitly via `LocalModelContextCatalog::with_roots`.
        #[cfg(any(test, feature = "test-isolated-model-limits"))]
        let roots = LocalContextCatalogRoots::default();
        #[cfg(not(any(test, feature = "test-isolated-model-limits")))]
        let roots = LocalContextCatalogRoots::from_env();
        LocalModelContextCatalog::with_roots(roots)
    })
}

/// Resolves the effective context window for an active or historical thread (including Codex
/// `config.toml` `model_context_window` override when `agent_hint` is Codex).
#[must_use]
pub fn resolve_thread_model_context_window(
    model_candidates: &[&str],
    agent_hint: Option<&str>,
    extra_config_dir: Option<&Path>,
) -> Option<u64> {
    default_catalog().resolve(model_candidates, agent_hint, true, extra_config_dir)
}

/// Resolves a single catalog model's per-model context window for model pickers and discovery
/// (excludes Codex's global `config.toml` override so per-model limits stay accurate).
#[must_use]
pub fn resolve_catalog_model_context_window(
    model_id: &str,
    agent_hint: Option<&str>,
    extra_config_dir: Option<&Path>,
) -> Option<u64> {
    default_catalog().resolve(&[model_id], agent_hint, false, extra_config_dir)
}

/// Infers a well-known model's context window size (in tokens) from its identifier when the
/// adapter or model catalog did not supply one explicitly.
#[must_use]
pub fn infer_model_context_window(model_id: &str) -> Option<u64> {
    let raw = model_id.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let m = raw.rsplit('/').next().unwrap_or(&raw);
    if m.contains("[1m]") || m.ends_with("-1m") || m.contains("1000k") {
        return Some(1_000_000);
    }
    if m.contains("claude") {
        if m.contains("1m")
            || m.contains("claude-opus-5")
            || m.contains("claude-sonnet-5")
            || m.contains("claude-haiku-5")
            || m.contains("claude-fable-5")
        {
            return Some(1_000_000);
        }
        return Some(200_000);
    }
    if m.contains("gemini") {
        if m.contains("1.5-pro") {
            return Some(2_000_000);
        }
        return Some(1_000_000);
    }
    if m.contains("gpt-6") || m.contains("gpt-5.5") || m.contains("gpt-5.6") {
        return Some(1_050_000);
    }
    if m.contains("gpt-4.1") {
        return Some(1_047_576);
    }
    if m.contains("gpt-5") {
        return Some(400_000);
    }
    if m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("-o3")
        || m.contains("-o4")
    {
        return Some(200_000);
    }
    if m.contains("gpt-4o") || m.contains("gpt-4-turbo") || m.contains("chatgpt-4o") {
        return Some(128_000);
    }
    if m.contains("deepseek") {
        if m.contains("deepseek-v4") || m.contains("deepseek-flash") {
            return Some(1_048_576);
        }
        return Some(128_000);
    }
    if m.contains("qwen") {
        if m.contains("qwen3.7") || m.contains("qwen3.8") {
            return Some(1_000_000);
        }
        if m.contains("qwen3-coder")
            || m.contains("qwen3.5")
            || m.contains("qwen3.6")
            || m.contains("256k")
        {
            return Some(262_144);
        }
        return Some(131_072);
    }
    if m.contains("glm") {
        if m.contains("glm-5.2") || m.contains("glm-5.3") || m.contains("glm-5.4") {
            return Some(1_000_000);
        }
        if m.contains("glm-5")
            || m.contains("glm-4.5")
            || m.contains("glm-4.6")
            || m.contains("glm-4.7")
        {
            return Some(200_000);
        }
        return Some(128_000);
    }
    if m.contains("kimi") || m.contains("moonshot") {
        if m.contains("k3") {
            return Some(1_048_576);
        }
        if m.contains("k2") {
            return Some(262_144);
        }
        return Some(128_000);
    }
    if m.contains("minimax") {
        if m.contains("m2") {
            return Some(204_800);
        }
        return Some(1_000_000);
    }
    if m.contains("grok-4.6") || m.contains("grok-4.7") {
        return Some(500_000);
    }
    if m.contains("grok-4") {
        return Some(256_000);
    }
    if m.contains("grok-3") {
        return Some(131_072);
    }
    if m.contains("llama-4") || m.contains("llama4") {
        return Some(1_000_000);
    }
    if m.contains("llama-3") || m.contains("llama3") {
        return Some(128_000);
    }
    if m.contains("step-5")
        || m.contains("longcat-2")
        || m.starts_with("beam-")
        || m.starts_with("hy4")
        || m.contains("mimo-v2-pro")
        || m.contains("mimo-v2.5-pro")
        || m.contains("mimo-v2.6")
    {
        return Some(1_048_576);
    }
    if m.contains("flint-40b")
        || m.starts_with("iceman")
        || m.starts_with("hy3")
        || m.contains("mimo-v2")
    {
        return Some(262_144);
    }
    if m == "big-pickle" {
        return Some(200_000);
    }
    None
}

fn bare_model_id(normalized: &str) -> &str {
    normalized.rsplit('/').next().unwrap_or(normalized)
}

fn is_codex_hint(agent_hint: Option<&str>) -> bool {
    agent_hint.is_some_and(|h| {
        let low = h.trim().to_ascii_lowercase();
        low == "codex" || low == "codex-acp"
    })
}

fn is_claude_hint(agent_hint: Option<&str>) -> bool {
    agent_hint.is_some_and(|h| {
        let low = h.trim().to_ascii_lowercase();
        low == "claude" || low == "claude-acp"
    })
}

fn parse_opencode_config_file(path: &Path) -> OpenCodeConfigLimits {
    let Ok(raw) = fs::read_to_string(path) else {
        return OpenCodeConfigLimits::default();
    };
    let stripped = strip_jsonc_comments(&raw);
    let Ok(val) = serde_json::from_str::<Value>(&stripped) else {
        return OpenCodeConfigLimits::default();
    };

    let disabled: HashSet<String> = val
        .get("disabled_providers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut out = OpenCodeConfigLimits::default();
    let Some(providers) = val.get("provider").and_then(Value::as_object) else {
        return out;
    };

    let mut provider_keys: Vec<&String> = providers.keys().collect();
    provider_keys.sort();
    for prov_key in provider_keys {
        let Some(prov_obj) = providers.get(prov_key).and_then(Value::as_object) else {
            continue;
        };
        let Some(models) = prov_obj.get("models").and_then(Value::as_object) else {
            continue;
        };
        let prov_low = prov_key.trim().to_ascii_lowercase();
        if prov_low.is_empty() {
            continue;
        }
        let is_disabled = disabled.contains(&prov_low);

        let mut model_keys: Vec<&String> = models.keys().collect();
        model_keys.sort();
        for model_key in model_keys {
            let Some(model_obj) = models.get(model_key) else {
                continue;
            };
            let Some(ctx) = extract_limit_context(model_obj) else {
                continue;
            };
            let model_low = model_key.trim().to_ascii_lowercase();
            if model_low.is_empty() {
                continue;
            }
            let exact = format!("{prov_low}/{model_low}");
            let bare = bare_model_id(&model_low).to_owned();
            if is_disabled {
                out.disabled_exact.entry(exact).or_insert(ctx);
                out.disabled_bare.entry(bare).or_insert(ctx);
            } else {
                out.active_exact.entry(exact).or_insert(ctx);
                out.active_bare.entry(bare).or_insert(ctx);
            }
        }
    }
    out
}

fn parse_opencode_models_cache_file(path: &Path) -> ModelCatalogLimits {
    let Ok(raw) = fs::read_to_string(path) else {
        return ModelCatalogLimits::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return ModelCatalogLimits::default();
    };
    let Some(providers) = val.as_object() else {
        return ModelCatalogLimits::default();
    };

    let mut provider_keys: Vec<&String> = providers.keys().collect();
    provider_keys.sort_by(|a, b| {
        opencode_provider_rank(a)
            .cmp(&opencode_provider_rank(b))
            .then_with(|| a.cmp(b))
    });

    let mut out = ModelCatalogLimits::default();
    for prov_key in provider_keys {
        let Some(models) = providers
            .get(prov_key)
            .and_then(|p| p.get("models"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let prov_low = prov_key.trim().to_ascii_lowercase();
        if prov_low.is_empty() {
            continue;
        }
        for (model_key, model_obj) in models {
            let Some(ctx) = extract_limit_context(model_obj) else {
                continue;
            };
            let model_low = model_key.trim().to_ascii_lowercase();
            if model_low.is_empty() {
                continue;
            }
            let exact = if model_low.starts_with(&format!("{prov_low}/")) {
                model_low.clone()
            } else {
                format!("{prov_low}/{model_low}")
            };
            let bare = bare_model_id(&model_low).to_owned();
            out.exact.entry(exact).or_insert(ctx);
            out.bare.entry(bare).or_insert(ctx);
        }
    }
    out
}

fn opencode_provider_rank(provider: &str) -> u8 {
    match provider.trim().to_ascii_lowercase().as_str() {
        "deepseek" => 0,
        "opencode-go" => 1,
        "opencode" => 2,
        "anthropic" => 3,
        "openai" => 4,
        "google" => 5,
        "xai" => 6,
        "openrouter" => 7,
        _ => 50,
    }
}

fn parse_codex_models_cache_file(path: &Path) -> ModelCatalogLimits {
    let Ok(raw) = fs::read_to_string(path) else {
        return ModelCatalogLimits::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return ModelCatalogLimits::default();
    };
    let Some(models) = val
        .get("models")
        .or_else(|| val.get("data"))
        .and_then(Value::as_array)
    else {
        return ModelCatalogLimits::default();
    };

    let mut out = ModelCatalogLimits::default();
    for item in models {
        let Some(slug) = item
            .get("slug")
            .or_else(|| item.get("model"))
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(ctx) = extract_limit_context(item) else {
            continue;
        };
        let low = slug.to_ascii_lowercase();
        let bare = bare_model_id(&low).to_owned();
        out.exact.entry(low).or_insert(ctx);
        out.bare.entry(bare).or_insert(ctx);
    }
    out
}

fn parse_codex_config_context_window_file(path: &Path) -> Option<u64> {
    let raw = fs::read_to_string(path).ok()?;
    parse_codex_config_context_window(&raw)
}

/// Parses a top-level `model_context_window = <integer>` setting from Codex's `config.toml`.
fn parse_codex_config_context_window(raw: &str) -> Option<u64> {
    for line in raw.lines() {
        let trimmed = strip_toml_line_comment(line).trim();
        if trimmed.is_empty() {
            continue;
        }
        // Stop scanning once we enter any `[table]` section; only top-level keys apply globally.
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() == "model_context_window" {
            let cleaned: String = val.trim().chars().filter(|&c| c != '_').collect();
            if let Ok(parsed) = cleaned.parse::<u64>()
                && parsed > 0
            {
                return Some(parsed);
            }
        }
    }
    None
}

fn strip_toml_line_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn extract_limit_context(obj: &Value) -> Option<u64> {
    obj.get("limit")
        .and_then(|l| l.get("context"))
        .or_else(|| obj.get("context_window"))
        .or_else(|| obj.get("contextWindow"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f > 0.0).map(|f| f as u64))
        })
        .filter(|&w| w > 0)
}

/// Strips `//` and `/* ... */` JSONC comments outside string literals so `opencode.jsonc` parses
/// cleanly with standard `serde_json`.
fn strip_jsonc_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            let slice_start = i;
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                in_string = false;
            }
            // Copy full UTF-8 character safely.
            let c = input[slice_start..].chars().next().unwrap_or('\0');
            out.push(c);
            i += c.len_utf8();
            continue;
        }

        if ch == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }

        let c = input[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolves_four_tier_precedence_across_opencode_codex_and_claude_guards() {
        let dir = TempDir::new().expect("tempdir");
        let oc_cfg = dir.path().join("opencode.json");
        let oc_cache = dir.path().join("models.json");
        let codex_cfg = dir.path().join("config.toml");
        let codex_cache = dir.path().join("models_cache.json");

        fs::write(
            &oc_cfg,
            r#"{
              // JSONC comment + URL with slashes inside string must survive
              "$schema": "https://opencode.ai/config.json",
              "disabled_providers": ["legacy-prov"],
              "provider": {
                "my-corp": {
                  "models": {
                    "corp-custom-v1": { "limit": { "context": 512000 } }
                  }
                },
                "legacy-prov": {
                  "models": {
                    "deepseek-v3.2": { "limit": { "context": 131072 } }
                  }
                }
              }
            }"#,
        )
        .unwrap();

        fs::write(
            &oc_cache,
            r#"{
              "deepseek": {
                "models": {
                  "deepseek-flash": { "limit": { "context": 1048576 } }
                }
              },
              "opencode": {
                "models": {
                  "deepseek-v4.1-flash-free": { "limit": { "context": 200000 } },
                  "big-pickle": { "limit": { "context": 200000 } },
                  "claude-sonnet-4-6": { "limit": { "context": 1000000 } }
                }
              },
              "opencode-go": {
                "models": {
                  "deepseek-v4.1-flash": { "limit": { "context": 1000000 } }
                }
              }
            }"#,
        )
        .unwrap();

        fs::write(
            &codex_cfg,
            r#"
model = "opencode-go/glm-5.4"
model_context_window = 950_000 # user explicit override

[profiles.other]
model_context_window = 128000
"#,
        )
        .unwrap();

        fs::write(
            &codex_cache,
            r#"{
              "models": [
                { "slug": "opencode-go/glm-5.4", "context_window": 1000000 },
                { "slug": "opencode-go/iceman-contributor-free", "context_window": 262144 }
              ]
            }"#,
        )
        .unwrap();

        let catalog = LocalModelContextCatalog::with_roots(LocalContextCatalogRoots {
            opencode_config_files: vec![oc_cfg.clone()],
            opencode_models_cache: Some(oc_cache),
            codex_config_file: Some(codex_cfg),
            codex_models_cache: Some(codex_cache),
        });

        // 1. User `opencode.json` explicit limit works for unknown custom models.
        assert_eq!(
            catalog.resolve(&["my-corp/corp-custom-v1"], Some("opencode"), true, None),
            Some(512_000)
        );
        // Disabled provider exact match still works for historical threads.
        assert_eq!(
            catalog.resolve(&["legacy-prov/deepseek-v3.2"], Some("opencode"), true, None),
            Some(131_072)
        );

        // 2. OpenCode `models.json` accurately separates free (200K) vs paid (1M) DeepSeek variants.
        assert_eq!(
            catalog.resolve(&["deepseek-v4.1-flash-free"], Some("claude"), true, None),
            Some(200_000)
        );
        assert_eq!(
            catalog.resolve(
                &["deepseek/deepseek-flash", "deepseek-flash"],
                Some("opencode"),
                true,
                None
            ),
            Some(1_048_576)
        );
        assert_eq!(
            catalog.resolve(
                &["opencode-go/deepseek-v4.1-flash"],
                Some("opencode"),
                true,
                None
            ),
            Some(1_000_000)
        );

        // 3. Codex `config.toml` global override applies to Codex threads (`include=true`) ONLY,
        //    never to per-model catalog rows (`include=false`) or non-Codex agents.
        assert_eq!(
            catalog.resolve(
                &["opencode-go/iceman-contributor-free"],
                Some("codex"),
                true,
                None
            ),
            Some(950_000)
        );
        assert_eq!(
            catalog.resolve(
                &["opencode-go/iceman-contributor-free"],
                Some("codex"),
                false,
                None
            ),
            Some(262_144)
        );
        assert_eq!(
            catalog.resolve(&["opencode-go/glm-5.4"], Some("codex"), false, None),
            Some(1_000_000)
        );

        // 4. Native Claude `claude-sonnet-4-6` is NOT hijacked by OpenCode's 1M entry; falls back
        //    to standard 200K unless live `modelUsage.contextWindow` reports 1M.
        assert_eq!(
            catalog.resolve(&["claude-sonnet-4-6"], Some("claude"), true, None),
            Some(200_000)
        );

        // 5. Updating `opencode.json` invalidates the mtime/size cache cleanly without restart.
        fs::write(
            &oc_cfg,
            r#"{"provider":{"my-corp":{"models":{"corp-custom-v1":{"limit":{"context":768000}}}}}}"#,
        )
        .unwrap();
        assert_eq!(
            catalog.resolve(&["my-corp/corp-custom-v1"], Some("opencode"), true, None),
            Some(768_000)
        );
    }
}
