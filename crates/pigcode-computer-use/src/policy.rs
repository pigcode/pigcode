//! Codex-parity layered application policy engine (macOS, Windows, Linux) + L0–L3 risk classifier.
//!
//! Security invariants:
//! 1. Hard-blocked apps (terminals, Pigcode itself, OS security/UAC/Keychain/polkit dialogs) can
//!    NEVER be allowed by any local config, requirements layer, or session grant.
//! 2. Layered intersection (`requirements ∩ user_config`): explicit `Deny` in either layer wins.
//! 3. Windows non-packaged EXEs match strictly by cryptographic Authenticode identity
//!    (`publisher_name`, `product_name`, optional `binary_name`), never by spoofable paths;
//!    unverifiable/tampered signatures are hard-blocked.
//! 4. High-risk L3 actions require explicit Host-side approval regardless of Agent `FullAccess`.

use std::collections::{BTreeMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{ComputerAction, ExecutionTier, TargetContext};

/// Binary allow/deny rule matching Codex `AllowDeny`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AllowDeny {
    Allow,
    Deny,
}

/// macOS app policy keyed by Bundle ID (`com.apple.calculator`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MacOsPolicyConfig {
    #[serde(default, alias = "bundle_ids")]
    pub bundle_ids: BTreeMap<String, AllowDeny>,
}

/// Cryptographically verified Windows desktop EXE rule (mirrors Codex `windows.exes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowsExeIdentity {
    /// Exact X.500 Distinguished Name from the trusted Authenticode certificate.
    #[serde(alias = "publisher_name")]
    pub publisher_name: String,
    /// Exact signed `ProductName` from version metadata.
    #[serde(alias = "product_name")]
    pub product_name: String,
    /// Optional case-insensitive `OriginalFilename` from signed version metadata.
    #[serde(
        default,
        alias = "binary_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub binary_name: Option<String>,
    pub access: AllowDeny,
}

/// Windows app policy covering packaged AUMIDs and Authenticode-verified EXEs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowsPolicyConfig {
    #[serde(default)]
    pub aumids: BTreeMap<String, AllowDeny>,
    #[serde(default)]
    pub exes: Vec<WindowsExeIdentity>,
}

/// Linux app policy extending Codex schema with `.desktop` IDs and Flatpak App IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LinuxPolicyConfig {
    #[serde(default, alias = "desktop_ids")]
    pub desktop_ids: BTreeMap<String, AllowDeny>,
    #[serde(default, alias = "flatpak_ids")]
    pub flatpak_ids: BTreeMap<String, AllowDeny>,
}

/// User/project-level Computer Use configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseConfig {
    #[serde(default = "default_allow", alias = "default_app_access")]
    pub default_app_access: AllowDeny,
    #[serde(default)]
    pub macos: MacOsPolicyConfig,
    #[serde(default)]
    pub windows: WindowsPolicyConfig,
    #[serde(default)]
    pub linux: LinuxPolicyConfig,
    /// Configurable kill-switch shortcut (never forced to single-key `Esc`).
    #[serde(default = "default_kill_switch_hotkey", alias = "kill_switch_hotkey")]
    pub kill_switch_hotkey: String,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            default_app_access: AllowDeny::Allow,
            macos: MacOsPolicyConfig::default(),
            windows: WindowsPolicyConfig::default(),
            linux: LinuxPolicyConfig::default(),
            kill_switch_hotkey: default_kill_switch_hotkey(),
        }
    }
}

/// Enterprise/admin-enforced requirements layer intersected with [`ComputerUseConfig`] (deny-wins).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseRequirements {
    #[serde(default = "default_true", alias = "allow_computer_use")]
    pub allow_computer_use: bool,
    #[serde(default, alias = "allow_locked_computer_use")]
    pub allow_locked_computer_use: bool,
    #[serde(default = "default_true", alias = "allow_persistent_approval")]
    pub allow_persistent_approval: bool,
    #[serde(default = "default_allow", alias = "default_app_access")]
    pub default_app_access: AllowDeny,
    #[serde(default)]
    pub macos: MacOsPolicyConfig,
    #[serde(default)]
    pub windows: WindowsPolicyConfig,
    #[serde(default)]
    pub linux: LinuxPolicyConfig,
}

impl Default for ComputerUseRequirements {
    fn default() -> Self {
        Self {
            allow_computer_use: true,
            allow_locked_computer_use: false,
            allow_persistent_approval: true,
            default_app_access: AllowDeny::Allow,
            macos: MacOsPolicyConfig::default(),
            windows: WindowsPolicyConfig::default(),
            linux: LinuxPolicyConfig::default(),
        }
    }
}

const fn default_allow() -> AllowDeny {
    AllowDeny::Allow
}

const fn default_true() -> bool {
    true
}

fn default_kill_switch_hotkey() -> String {
    "Ctrl+Shift+Esc".to_owned()
}

/// OS-verified runtime identity of a target application window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "os", rename_all = "snake_case")]
pub enum AppIdentity {
    MacOs {
        bundle_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team_id: Option<String>,
        #[serde(default)]
        code_signed: bool,
    },
    WindowsMsix {
        aumid: String,
    },
    WindowsExe {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publisher_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        product_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        original_filename: Option<String>,
        /// True when `WinVerifyTrust` confirmed a valid trusted Authenticode signature.
        signature_verified: bool,
        /// True when the file had a signature block that failed cryptographic verification.
        #[serde(default)]
        signature_tampered: bool,
    },
    Linux {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desktop_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flatpak_id: Option<String>,
        exe_name: String,
    },
}

impl AppIdentity {
    /// Returns `false` for unsigned/tampered Windows EXEs or empty identities, preventing
    /// spoofable or colliding unsigned binaries from persisting reusable session grants.
    #[must_use]
    pub fn can_persist_session_grant(&self) -> bool {
        match self {
            Self::MacOs { bundle_id, .. } => !bundle_id.trim().is_empty(),
            Self::WindowsMsix { aumid } => !aumid.trim().is_empty(),
            Self::WindowsExe {
                publisher_name,
                product_name,
                signature_verified,
                signature_tampered,
                ..
            } => {
                *signature_verified
                    && !*signature_tampered
                    && publisher_name
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                    && product_name
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
            }
            Self::Linux {
                desktop_id,
                flatpak_id,
                exe_name,
            } => {
                flatpak_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || desktop_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || !exe_name.trim().is_empty()
            }
        }
    }

    /// Stable canonical key used for per-session approval caching.
    #[must_use]
    pub fn canonical_key(&self) -> String {
        match self {
            Self::MacOs { bundle_id, .. } => format!("macos:{}", bundle_id.to_ascii_lowercase()),
            Self::WindowsMsix { aumid } => format!("win-aumid:{}", aumid.to_ascii_lowercase()),
            Self::WindowsExe {
                publisher_name,
                product_name,
                original_filename,
                signature_verified,
                ..
            } => format!(
                "win-exe:{}|{}|{}|{}",
                if *signature_verified {
                    "signed"
                } else {
                    "unsigned"
                },
                publisher_name.as_deref().unwrap_or(""),
                product_name.as_deref().unwrap_or(""),
                original_filename
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
            ),
            Self::Linux {
                desktop_id,
                flatpak_id,
                exe_name,
            } => {
                if let Some(id) = flatpak_id {
                    format!("linux-flatpak:{}", id.to_ascii_lowercase())
                } else if let Some(id) = desktop_id {
                    format!("linux-desktop:{}", id.to_ascii_lowercase())
                } else {
                    format!("linux-exe:{}", exe_name.to_ascii_lowercase())
                }
            }
        }
    }
}

/// Four-level risk classification enforced deterministically on the Host.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// Pure observation (screenshot, zoom, AX snapshot, window list).
    L0ReadOnly,
    /// Low-risk navigation within an allowed app (scroll, pointer move).
    L1LowNav,
    /// Standard interaction within an allowed app (click, drag, normal typing).
    L2MediumInteract,
    /// High-risk action always requiring explicit human confirmation (or takeover).
    L3HighRisk,
}

/// Outcome of evaluating an application against the layered policy engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Permitted automatically (e.g. explicitly allowlisted or granted for this session).
    Allow,
    /// Allowed by policy, but requires first-use session approval from the user.
    PromptUser { can_persist: bool },
    /// Denied by either user config or admin requirements layer.
    Denied { reason: String },
    /// Permanently blocked (terminal, Pigcode itself, OS security dialog, tampered signature).
    HardBlocked { reason: String },
}

const HARD_BLOCKED_MACOS_BUNDLES: &[&str] = &[
    "com.apple.terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "org.alacritty",
    "com.github.wez.wezterm",
    "net.kovidgoyal.kitty",
    "dev.warp.warp-stable",
    "co.zeit.hyper",
    "com.apple.securityagent",
    "com.apple.keychainaccess",
    "com.apple.passwords",
    "com.apple.localauthentication.uiagent",
    "com.apple.authorizationhost",
    "com.apple.coreservicesuiagent",
    "com.apple.usernotificationcenter",
    "com.agilebits.onepassword7",
    "com.1password.1password",
    "com.bitwarden.desktop",
    "dev.pigcode.desktop",
    "com.pigcode.desktop",
];

const HARD_BLOCKED_WINDOWS_EXES: &[&str] = &[
    "wt.exe",
    "windowsterminal.exe",
    "openconsole.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "conhost.exe",
    "wsl.exe",
    "wslhost.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "consent.exe",
    "credentialuibroker.exe",
    "logonui.exe",
    "sechealthui.exe",
    "lockapp.exe",
    "1password.exe",
    "bitwarden.exe",
    "keepassxc.exe",
    "pigcode-desktop.exe",
];

const HARD_BLOCKED_LINUX_NAMES: &[&str] = &[
    "org.gnome.terminal",
    "org.gnome.console",
    "org.kde.konsole",
    "org.wezfurlong.wezterm",
    "com.mitchellh.ghostty",
    "org.keepassxc.keepassxc",
    "com.bitwarden.desktop",
    "com.onepassword.onepassword",
    "alacritty",
    "kitty",
    "wezterm-gui",
    "ghostty",
    "foot",
    "xterm",
    "tilix",
    "kgx",
    "gnome-terminal",
    "gnome-terminal-server",
    "konsole",
    "bash",
    "zsh",
    "sh",
    "dash",
    "fish",
    "polkit-gnome-authentication-agent-1",
    "polkit-kde-authentication-agent-1",
    "pinentry",
    "1password",
    "bitwarden",
    "keepassxc",
    "pigcode-desktop",
];

/// Deterministic Host-side policy evaluator combining admin requirements, user config, and session grants.
#[derive(Debug, Clone)]
pub struct PolicyEngine {
    requirements: ComputerUseRequirements,
    config: ComputerUseConfig,
    session_grants: HashSet<(String, String)>,
}

impl PolicyEngine {
    #[must_use]
    pub fn new(requirements: ComputerUseRequirements, config: ComputerUseConfig) -> Self {
        Self {
            requirements,
            config,
            session_grants: HashSet::new(),
        }
    }

    /// Loads user config from `<profileDir>/computer-use.json` and enterprise requirements from
    /// the OS-canonical `requirements.toml` path (missing or unreadable files fall back cleanly to
    /// safe defaults).
    #[must_use]
    pub fn load_from_disk(profile_dir: &std::path::Path) -> Self {
        let user_path = profile_dir.join("computer-use.json");
        let enterprise_path = default_enterprise_requirements_path();
        Self::load_from_paths(&user_path, enterprise_path.as_deref())
    }

    /// Hot-reloads disk policy layers while preserving active per-session grants.
    pub fn reload_from_disk(&mut self, profile_dir: &std::path::Path) {
        let fresh = Self::load_from_disk(profile_dir);
        self.requirements = fresh.requirements;
        self.config = fresh.config;
    }

    /// Deterministic policy loader reading user JSON config and optional enterprise TOML policy.
    ///
    /// Security invariant (Fail-Closed): missing files (`ErrorKind::NotFound`) use defaults, while
    /// any unreadable or malformed existing policy file fails closed instead of silently widening access.
    #[must_use]
    pub fn load_from_paths(
        user_json_path: &std::path::Path,
        enterprise_toml_path: Option<&std::path::Path>,
    ) -> Self {
        let config = match std::fs::read_to_string(user_json_path) {
            Ok(raw) => serde_json::from_str::<ComputerUseConfig>(&raw).unwrap_or_else(|_| {
                ComputerUseConfig {
                    default_app_access: AllowDeny::Deny,
                    ..Default::default()
                }
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => ComputerUseConfig::default(),
            Err(_) => ComputerUseConfig {
                default_app_access: AllowDeny::Deny,
                ..Default::default()
            },
        };
        let requirements = match enterprise_toml_path {
            None => ComputerUseRequirements::default(),
            Some(path) => match std::fs::read_to_string(path) {
                Ok(raw) => {
                    toml::from_str::<ComputerUseRequirements>(&raw).unwrap_or_else(|_| {
                        ComputerUseRequirements {
                            allow_computer_use: false,
                            default_app_access: AllowDeny::Deny,
                            ..Default::default()
                        }
                    })
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    ComputerUseRequirements::default()
                }
                Err(_) => ComputerUseRequirements {
                    allow_computer_use: false,
                    default_app_access: AllowDeny::Deny,
                    ..Default::default()
                },
            },
        };
        Self::new(requirements, config)
    }

    /// Checks whether a free-form `OpenApp` / `FocusApp` target matches a hard-blocked security
    /// boundary (terminals, shells, password managers, OS security prompts, or Pigcode itself).
    #[must_use]
    pub fn hard_block_app_query(app_query: &str) -> Option<String> {
        let lower = app_query.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Some("应用标识不能为空".to_owned());
        }
        let normalized_linux = normalize_linux_app_name(&lower);
        const FORBIDDEN_KEYWORDS: &[&str] = &[
            "terminal",
            "iterm",
            "warp",
            "alacritty",
            "kitty",
            "wezterm",
            "ghostty",
            "hyper",
            "konsole",
            "xterm",
            "openconsole",
            "cmd.exe",
            "powershell",
            "pwsh",
            "conhost",
            "wsl.exe",
            "wslhost",
            "sechealthui",
            "lockapp",
            "keychain",
            "passwords",
            "securityagent",
            "authorizationhost",
            "localauthentication",
            "1password",
            "bitwarden",
            "keepass",
            "lastpass",
            "dashlane",
            "polkit",
            "policykit",
            "pinentry",
            "pigcode",
            "dev.pigcode",
            "com.pigcode",
        ];
        if HARD_BLOCKED_MACOS_BUNDLES.contains(&lower.as_str())
            || HARD_BLOCKED_WINDOWS_EXES.contains(&lower.as_str())
            || HARD_BLOCKED_LINUX_NAMES.contains(&normalized_linux.as_str())
            || matches!(
                normalized_linux.as_str(),
                "cmd" | "wsl" | "sh" | "bash" | "zsh" | "fish" | "dash" | "kgx"
            )
            || FORBIDDEN_KEYWORDS.iter().any(|kw| lower.contains(kw))
        {
            return Some(format!(
                "应用 `{app_query}` 属于硬阻断安全目标，禁止拉起或聚焦"
            ));
        }
        None
    }

    #[must_use]
    pub fn requirements(&self) -> &ComputerUseRequirements {
        &self.requirements
    }

    #[must_use]
    pub fn config(&self) -> &ComputerUseConfig {
        &self.config
    }

    /// Grants access to `identity` for the remainder of the current session (never overrides hard blocks or denies).
    pub fn grant_for_session(&mut self, identity: &AppIdentity) {
        self.grant_for_thread("", identity);
    }

    /// Only the chat whose user approved the application may reuse the grant.
    pub fn grant_for_thread(&mut self, thread: &str, identity: &AppIdentity) {
        if !identity.can_persist_session_grant() {
            return;
        }
        self.session_grants
            .insert((thread.to_owned(), identity.canonical_key()));
    }

    /// Checks whether an application is permanently hard-blocked (terminals, Pigcode itself, OS security dialogs, password managers).
    #[must_use]
    pub fn hard_block_reason(identity: &AppIdentity) -> Option<String> {
        match identity {
            AppIdentity::MacOs { bundle_id, .. } => {
                let lower = bundle_id.trim().to_ascii_lowercase();
                if HARD_BLOCKED_MACOS_BUNDLES.contains(&lower.as_str())
                    || lower.starts_with("dev.pigcode.")
                    || lower.starts_with("com.pigcode.")
                {
                    return Some(format!("macOS 应用 `{bundle_id}` 属于硬阻断安全目标"));
                }
                None
            }
            AppIdentity::WindowsMsix { aumid } => {
                let lower = aumid.trim().to_ascii_lowercase();
                if lower.contains("windowsterminal")
                    || lower.contains("pigcode")
                    || lower.contains("sechealthui")
                    || lower.contains("lockapp")
                    || lower.contains("credentialdialog")
                {
                    return Some(format!("Windows 打包应用 `{aumid}` 属于硬阻断安全目标"));
                }
                None
            }
            AppIdentity::WindowsExe {
                original_filename,
                signature_tampered,
                ..
            } => {
                if *signature_tampered {
                    return Some("Windows 可执行文件签名校验失败，已强制阻断".to_owned());
                }
                if let Some(name) = original_filename {
                    let lower = name.trim().to_ascii_lowercase();
                    if HARD_BLOCKED_WINDOWS_EXES.contains(&lower.as_str()) {
                        return Some(format!("Windows 应用 `{name}` 属于硬阻断安全目标"));
                    }
                }
                None
            }
            AppIdentity::Linux {
                desktop_id,
                flatpak_id,
                exe_name,
            } => {
                for candidate in [
                    desktop_id.as_deref(),
                    flatpak_id.as_deref(),
                    Some(exe_name.as_str()),
                ]
                .into_iter()
                .flatten()
                {
                    let normalized = normalize_linux_app_name(candidate);
                    if HARD_BLOCKED_LINUX_NAMES.contains(&normalized.as_str())
                        || normalized.contains("polkit")
                        || normalized.contains("policykit")
                        || normalized.contains("pinentry")
                        || normalized.contains("pigcode")
                    {
                        return Some(format!("Linux 应用 `{candidate}` 属于硬阻断安全目标"));
                    }
                }
                None
            }
        }
    }

    /// Evaluates whether Computer Use may interact with `identity`.
    #[must_use]
    pub fn evaluate_app(&self, identity: &AppIdentity) -> PolicyDecision {
        self.evaluate_app_for_thread("", identity)
    }

    /// Lists canonical app keys currently granted for `thread_id` in this session.
    #[must_use]
    pub fn list_session_grants(&self, thread_id: &str) -> Vec<String> {
        let mut list: Vec<String> = self
            .session_grants
            .iter()
            .filter(|(t, _)| t == thread_id)
            .map(|(_, app)| app.clone())
            .collect();
        list.sort();
        list
    }

    /// Revokes a session grant for `(thread_id, canonical_app_key)`.
    pub fn revoke_session_grant(&mut self, thread_id: &str, canonical_key: &str) -> bool {
        self.session_grants
            .remove(&(thread_id.to_owned(), canonical_key.to_owned()))
    }

    #[must_use]
    pub fn evaluate_app_for_thread(&self, thread: &str, identity: &AppIdentity) -> PolicyDecision {
        if !self.requirements.allow_computer_use {
            return PolicyDecision::Denied {
                reason: "管理员策略已全局禁用 Computer Use".to_owned(),
            };
        }

        if let Some(reason) = Self::hard_block_reason(identity) {
            return PolicyDecision::HardBlocked { reason };
        }

        // Layer 1: Requirements (admin) explicit match or default.
        let req_match = match_layer_rule(
            identity,
            &self.requirements.macos,
            &self.requirements.windows,
            &self.requirements.linux,
        );
        if req_match == Some(AllowDeny::Deny) {
            return PolicyDecision::Denied {
                reason: "管理员策略拒绝控制该应用".to_owned(),
            };
        }
        let req_effective = req_match.unwrap_or(self.requirements.default_app_access);
        if req_effective == AllowDeny::Deny {
            return PolicyDecision::Denied {
                reason: "管理员默认策略拒绝未列入白名单的应用".to_owned(),
            };
        }

        // Layer 2: User config explicit match or default (deny-wins intersection).
        let cfg_match = match_layer_rule(
            identity,
            &self.config.macos,
            &self.config.windows,
            &self.config.linux,
        );
        if cfg_match == Some(AllowDeny::Deny) {
            return PolicyDecision::Denied {
                reason: "本地配置拒绝控制该应用".to_owned(),
            };
        }
        let cfg_effective = cfg_match.unwrap_or(self.config.default_app_access);
        if cfg_effective == AllowDeny::Deny {
            return PolicyDecision::Denied {
                reason: "本地默认策略拒绝未列入白名单的应用".to_owned(),
            };
        }

        // Explicitly allowlisted by user config or already granted in this session -> Allow.
        if cfg_match == Some(AllowDeny::Allow)
            || (identity.can_persist_session_grant()
                && self
                    .session_grants
                    .contains(&(thread.to_owned(), identity.canonical_key())))
        {
            return PolicyDecision::Allow;
        }

        PolicyDecision::PromptUser {
            can_persist: self.requirements.allow_persistent_approval
                && identity.can_persist_session_grant(),
        }
    }

    /// Classifies an action's deterministic risk tier given live target context and isolation tier.
    #[must_use]
    pub fn classify_action(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
        tier: ExecutionTier,
    ) -> RiskLevel {
        if target.model_requested_confirmation {
            return RiskLevel::L3HighRisk;
        }

        if action.is_read_only() {
            return RiskLevel::L0ReadOnly;
        }

        if target.is_password_field || target.is_submit_or_financial {
            return RiskLevel::L3HighRisk;
        }

        let target_is_code_or_script_host = target
            .window
            .as_ref()
            .map(|w| &w.identity)
            .or(target.app_identity.as_ref())
            .is_some_and(is_code_or_script_editor_identity);

        match action {
            ComputerAction::MouseMove { .. } | ComputerAction::Scroll { .. } => RiskLevel::L1LowNav,
            ComputerAction::Key { combo, .. } | ComputerAction::HoldKey { combo, .. } => {
                if is_high_risk_shortcut(combo) || target_is_code_or_script_host {
                    RiskLevel::L3HighRisk
                } else {
                    RiskLevel::L2MediumInteract
                }
            }
            ComputerAction::Type { .. }
            | ComputerAction::Paste { .. }
            | ComputerAction::AxSetValue { .. } => {
                if target_is_code_or_script_host {
                    RiskLevel::L3HighRisk
                } else {
                    RiskLevel::L2MediumInteract
                }
            }
            ComputerAction::Click { modifiers, .. }
            | ComputerAction::ClickImage { modifiers, .. }
            | ComputerAction::Drag { modifiers, .. } => {
                let joined = modifiers.join("+");
                if is_high_risk_shortcut(&joined) {
                    RiskLevel::L3HighRisk
                } else {
                    RiskLevel::L2MediumInteract
                }
            }
            ComputerAction::AxSetChecked { .. }
            | ComputerAction::AxSetExpanded { .. }
            | ComputerAction::MoveWindow { .. }
            | ComputerAction::ResizeWindow { .. }
            | ComputerAction::AxPress { .. }
            | ComputerAction::AxPerformAction { .. }
            | ComputerAction::AxSelectText { .. }
            | ComputerAction::MouseDown { .. }
            | ComputerAction::MouseUp { .. }
            | ComputerAction::OpenApp { .. }
            | ComputerAction::FocusApp { .. } => {
                let _ = tier;
                RiskLevel::L2MediumInteract
            }
            ComputerAction::Screenshot { .. }
            | ComputerAction::DisplayScreenshot { .. }
            | ComputerAction::Zoom { .. }
            | ComputerAction::ListWindows
            | ComputerAction::AxSnapshot { .. }
            | ComputerAction::CursorPosition
            | ComputerAction::Wait { .. } => RiskLevel::L0ReadOnly,
        }
    }
}

fn default_enterprise_requirements_path() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(std::path::PathBuf::from(
            "/Library/Application Support/Pigcode/requirements.toml",
        ))
    }
    #[cfg(target_os = "windows")]
    {
        // Use the fixed system-drive ProgramData path rather than the mutable `%ProgramData%`
        // environment variable so a child process cannot redirect enterprise `requirements.toml`.
        let drive = std::env::var_os("SystemDrive")
            .and_then(|v| v.into_string().ok())
            .filter(|s| s.len() == 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic())
            .unwrap_or_else(|| "C:".to_owned());
        Some(
            std::path::PathBuf::from(format!(r"{drive}\ProgramData"))
                .join("Pigcode")
                .join("requirements.toml"),
        )
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        Some(std::path::PathBuf::from("/etc/pigcode/requirements.toml"))
    }
}

fn normalize_linux_app_name(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(&trimmed);
    base.strip_suffix(".desktop").unwrap_or(base).to_owned()
}

fn lookup_case_insensitive_deny_wins(
    map: &BTreeMap<String, AllowDeny>,
    target: &str,
) -> Option<AllowDeny> {
    let mut matched: Option<AllowDeny> = None;
    for (k, v) in map {
        if k.eq_ignore_ascii_case(target) {
            if *v == AllowDeny::Deny {
                return Some(AllowDeny::Deny);
            }
            matched = Some(AllowDeny::Allow);
        }
    }
    matched
}

fn match_layer_rule(
    identity: &AppIdentity,
    macos: &MacOsPolicyConfig,
    windows: &WindowsPolicyConfig,
    linux: &LinuxPolicyConfig,
) -> Option<AllowDeny> {
    match identity {
        AppIdentity::MacOs { bundle_id, .. } => {
            lookup_case_insensitive_deny_wins(&macos.bundle_ids, bundle_id.trim())
        }
        AppIdentity::WindowsMsix { aumid } => {
            lookup_case_insensitive_deny_wins(&windows.aumids, aumid.trim())
        }
        AppIdentity::WindowsExe {
            publisher_name,
            product_name,
            original_filename,
            signature_verified,
            ..
        } => {
            if !signature_verified {
                // Unsigned EXEs never match cryptographic allow/deny rules; fall back to default.
                return None;
            }
            let (Some(pub_name), Some(prod_name)) =
                (publisher_name.as_deref(), product_name.as_deref())
            else {
                return None;
            };
            // Evaluate all matching rules; Deny wins if multiple match.
            let mut matched: Option<AllowDeny> = None;
            for rule in &windows.exes {
                if !rule.publisher_name.eq_ignore_ascii_case(pub_name)
                    || !rule.product_name.eq_ignore_ascii_case(prod_name)
                {
                    continue;
                }
                if let Some(expected_bin) = rule.binary_name.as_deref() {
                    let Some(actual_bin) = original_filename.as_deref() else {
                        // Codex invariant: rule requires binary_name, missing metadata => hard deny.
                        return Some(AllowDeny::Deny);
                    };
                    if !actual_bin.eq_ignore_ascii_case(expected_bin) {
                        continue;
                    }
                }
                if rule.access == AllowDeny::Deny {
                    return Some(AllowDeny::Deny);
                }
                matched = Some(AllowDeny::Allow);
            }
            matched
        }
        AppIdentity::Linux {
            desktop_id,
            flatpak_id,
            ..
        } => {
            let mut matched: Option<AllowDeny> = None;
            if let Some(id) = flatpak_id.as_deref()
                && let Some(v) = lookup_case_insensitive_deny_wins(&linux.flatpak_ids, id.trim())
            {
                if v == AllowDeny::Deny {
                    return Some(AllowDeny::Deny);
                }
                matched = Some(AllowDeny::Allow);
            }
            if let Some(id) = desktop_id.as_deref()
                && let Some(v) = lookup_case_insensitive_deny_wins(&linux.desktop_ids, id.trim())
            {
                if v == AllowDeny::Deny {
                    return Some(AllowDeny::Deny);
                }
                matched = Some(AllowDeny::Allow);
            }
            matched
        }
    }
}

/// Detects IDEs and script-execution hosts (aligned with `cc-haha` click-only IDE policy) where
/// arbitrary keyboard typing or shortcut injection could execute shell/code and must require L3 confirmation.
fn is_code_or_script_editor_identity(identity: &AppIdentity) -> bool {
    const IDE_BUNDLES: &[&str] = &[
        "com.microsoft.vscode",
        "com.microsoft.vscodeinsiders",
        "com.vscodium",
        "com.todesktop.230313mzl4w4u92", // Cursor
        "dev.zed.zed",
        "com.exafunction.windsurf",
        "com.apple.dt.xcode",
        "com.apple.scripteditor2",
        "com.apple.automator",
        "com.apple.shortcuts",
    ];
    const IDE_EXES: &[&str] = &[
        "code.exe",
        "code - insiders.exe",
        "cursor.exe",
        "windsurf.exe",
        "zed.exe",
        "devenv.exe",
        "idea64.exe",
    ];
    match identity {
        AppIdentity::MacOs { bundle_id, .. } => {
            let low = bundle_id.trim().to_ascii_lowercase();
            IDE_BUNDLES.contains(&low.as_str()) || low.starts_with("com.jetbrains.")
        }
        AppIdentity::WindowsExe {
            original_filename,
            product_name,
            ..
        } => {
            let file_name = original_filename
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let prod = product_name
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            IDE_EXES.contains(&file_name.as_str())
                || prod.contains("visual studio code")
                || prod.contains("cursor")
        }
        AppIdentity::WindowsMsix { aumid } => {
            let low = aumid.to_ascii_lowercase();
            low.contains("vscode") || low.contains("cursor")
        }
        AppIdentity::Linux {
            desktop_id,
            flatpak_id,
            exe_name,
        } => {
            let d = desktop_id.as_deref().unwrap_or("").to_ascii_lowercase();
            let f = flatpak_id.as_deref().unwrap_or("").to_ascii_lowercase();
            let e = exe_name.trim().to_ascii_lowercase();
            d.contains("code")
                || d.contains("cursor")
                || d.contains("zed")
                || f.contains("visualstudio.code")
                || matches!(e.as_str(), "code" | "cursor" | "zed" | "windsurf")
        }
    }
}

/// Detects destructive or system-escaping key combinations requiring L3 confirmation.
#[must_use]
pub fn is_high_risk_shortcut(combo: &str) -> bool {
    let normalized: Vec<String> = combo
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    if normalized.is_empty() {
        return false;
    }

    let has = |token: &str| normalized.iter().any(|p| p == token);
    let has_meta = has("cmd")
        || has("command")
        || has("super")
        || has("meta")
        || has("win")
        || has("windows")
        || has("lwin")
        || has("rwin");
    let has_alt = has("alt") || has("option") || has("opt") || has("lalt") || has("ralt");
    let has_ctrl = has("ctrl") || has("control") || has("lctrl") || has("rctrl");
    let has_shift = has("shift") || has("lshift") || has("rshift");

    let has_delete = has("delete") || has("del") || has("forwarddelete");
    // Quit / app-switcher / launcher / run dialog / show-desktop / force-close / lock / secure attention.
    (has_meta
        && (has("q")
            || has("tab")
            || has("space")
            || has("r")
            || has("l")
            || has("d")
            || has("x")))
        || (has_alt && (has("f4") || has("space") || has("tab")))
        || (has_meta && has_alt && (has("escape") || has("esc")))
        || (has_ctrl && has_alt && (has_delete || has("backspace") || has("t")))
        || (has_meta && has_shift && (has_delete || has("backspace") || has("q")))
        || (has_shift && has_delete)
        || (has_ctrl && has("q"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_blocked_terminals_and_pigcode_cannot_be_overridden() {
        let mut cfg = ComputerUseConfig::default();
        cfg.macos
            .bundle_ids
            .insert("com.apple.Terminal".to_owned(), AllowDeny::Allow);
        let engine = PolicyEngine::new(ComputerUseRequirements::default(), cfg);

        let terminal = AppIdentity::MacOs {
            bundle_id: "com.apple.Terminal".to_owned(),
            team_id: Some("APPLE".to_owned()),
            code_signed: true,
        };
        assert!(matches!(
            engine.evaluate_app(&terminal),
            PolicyDecision::HardBlocked { .. }
        ));

        let pigcode = AppIdentity::MacOs {
            bundle_id: "dev.pigcode.desktop".to_owned(),
            team_id: None,
            code_signed: true,
        };
        assert!(matches!(
            engine.evaluate_app(&pigcode),
            PolicyDecision::HardBlocked { .. }
        ));
    }

    #[test]
    fn requirements_deny_wins_over_user_allow() {
        let mut req = ComputerUseRequirements::default();
        req.macos
            .bundle_ids
            .insert("com.figma.Desktop".to_owned(), AllowDeny::Deny);

        let mut cfg = ComputerUseConfig::default();
        cfg.macos
            .bundle_ids
            .insert("com.figma.Desktop".to_owned(), AllowDeny::Allow);

        let engine = PolicyEngine::new(req, cfg);
        let figma = AppIdentity::MacOs {
            bundle_id: "com.figma.Desktop".to_owned(),
            team_id: None,
            code_signed: true,
        };
        assert!(matches!(
            engine.evaluate_app(&figma),
            PolicyDecision::Denied { .. }
        ));
    }

    #[test]
    fn app_grants_are_scoped_to_the_approving_thread() {
        let mut engine = PolicyEngine::new(
            ComputerUseRequirements::default(),
            ComputerUseConfig::default(),
        );
        let app = AppIdentity::MacOs {
            bundle_id: "org.example.editor".into(),
            team_id: None,
            code_signed: true,
        };
        assert!(matches!(
            engine.evaluate_app_for_thread("a", &app),
            PolicyDecision::PromptUser { .. }
        ));
        engine.grant_for_thread("a", &app);
        assert_eq!(
            engine.evaluate_app_for_thread("a", &app),
            PolicyDecision::Allow
        );
        assert!(matches!(
            engine.evaluate_app_for_thread("b", &app),
            PolicyDecision::PromptUser { .. }
        ));
    }

    #[test]
    fn windows_exe_signature_matching_enforces_codex_invariants() {
        let mut cfg = ComputerUseConfig {
            default_app_access: AllowDeny::Deny,
            ..Default::default()
        };
        cfg.windows.exes.push(WindowsExeIdentity {
            publisher_name: "CN=Microsoft Corporation, C=US".to_owned(),
            product_name: "Microsoft Windows Calculator".to_owned(),
            binary_name: Some("calc.exe".to_owned()),
            access: AllowDeny::Allow,
        });
        let engine = PolicyEngine::new(ComputerUseRequirements::default(), cfg);

        // Verified exact match -> Allow.
        let valid = AppIdentity::WindowsExe {
            publisher_name: Some("CN=Microsoft Corporation, C=US".to_owned()),
            product_name: Some("Microsoft Windows Calculator".to_owned()),
            original_filename: Some("CALC.EXE".to_owned()),
            signature_verified: true,
            signature_tampered: false,
        };
        assert_eq!(engine.evaluate_app(&valid), PolicyDecision::Allow);

        // Missing OriginalFilename when rule specifies binary_name -> Denied.
        let missing_bin = AppIdentity::WindowsExe {
            publisher_name: Some("CN=Microsoft Corporation, C=US".to_owned()),
            product_name: Some("Microsoft Windows Calculator".to_owned()),
            original_filename: None,
            signature_verified: true,
            signature_tampered: false,
        };
        assert!(matches!(
            engine.evaluate_app(&missing_bin),
            PolicyDecision::Denied { .. }
        ));

        // Tampered signature -> HardBlocked.
        let tampered = AppIdentity::WindowsExe {
            publisher_name: Some("CN=Microsoft Corporation, C=US".to_owned()),
            product_name: Some("Microsoft Windows Calculator".to_owned()),
            original_filename: Some("calc.exe".to_owned()),
            signature_verified: false,
            signature_tampered: true,
        };
        assert!(matches!(
            engine.evaluate_app(&tampered),
            PolicyDecision::HardBlocked { .. }
        ));
    }

    #[test]
    fn linux_desktop_and_flatpak_policy_and_hard_blocks_work() {
        let mut cfg = ComputerUseConfig::default();
        cfg.linux
            .flatpak_ids
            .insert("org.blender.Blender".to_owned(), AllowDeny::Allow);
        let engine = PolicyEngine::new(ComputerUseRequirements::default(), cfg);

        let blender = AppIdentity::Linux {
            desktop_id: Some("org.blender.Blender.desktop".to_owned()),
            flatpak_id: Some("org.blender.Blender".to_owned()),
            exe_name: "blender".to_owned(),
        };
        assert_eq!(engine.evaluate_app(&blender), PolicyDecision::Allow);

        let polkit = AppIdentity::Linux {
            desktop_id: None,
            flatpak_id: None,
            exe_name: "polkit-gnome-authentication-agent-1".to_owned(),
        };
        assert!(matches!(
            engine.evaluate_app(&polkit),
            PolicyDecision::HardBlocked { .. }
        ));
    }

    #[test]
    fn risk_classification_escalates_shortcuts_passwords_and_model_confirmation() {
        let engine = PolicyEngine::new(
            ComputerUseRequirements::default(),
            ComputerUseConfig::default(),
        );
        assert_eq!(
            engine.classify_action(
                &ComputerAction::Screenshot { window_id: None },
                &TargetContext::default(),
                ExecutionTier::DirectHost,
            ),
            RiskLevel::L0ReadOnly
        );
        assert_eq!(
            engine.classify_action(
                &ComputerAction::Key {
                    combo: "Cmd+Q".to_owned(),
                    repeat: 1,
                },
                &TargetContext::default(),
                ExecutionTier::DirectHost,
            ),
            RiskLevel::L3HighRisk
        );
        assert_eq!(
            engine.classify_action(
                &ComputerAction::Type {
                    text: "secret".to_owned(),
                },
                &TargetContext {
                    is_password_field: true,
                    ..Default::default()
                },
                ExecutionTier::DirectHost,
            ),
            RiskLevel::L3HighRisk
        );
    }

    #[test]
    fn hard_block_app_query_and_persistent_policy_precedence_work() {
        assert!(PolicyEngine::hard_block_app_query("Terminal").is_some());
        assert!(PolicyEngine::hard_block_app_query("com.1password.1password").is_some());
        assert!(PolicyEngine::hard_block_app_query("Pigcode").is_some());
        assert!(PolicyEngine::hard_block_app_query("Notes").is_none());

        let tmp = tempfile::tempdir().expect("tempdir");
        let user_json = tmp.path().join("computer-use.json");
        let ent_toml = tmp.path().join("requirements.toml");
        std::fs::write(
            &user_json,
            r#"{"macos":{"bundleIds":{"com.apple.Notes":"allow"}}}"#,
        )
        .expect("write user json");
        std::fs::write(&ent_toml, "allow_computer_use = false\n").expect("write enterprise toml");
        let loaded = PolicyEngine::load_from_paths(&user_json, Some(&ent_toml));
        assert!(!loaded.requirements().allow_computer_use);
        assert!(matches!(
            loaded.evaluate_app(&AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".into(),
                team_id: None,
                code_signed: true,
            }),
            PolicyDecision::Denied { .. }
        ));
    }

    #[test]
    fn audit_p0_4_fail_closed_corrupted_policy_case_duplicate_deny_wins_and_unsigned_key() {
        // 1. Malformed enterprise TOML and malformed user JSON must fail-closed.
        let tmp = tempfile::tempdir().expect("tempdir");
        let bad_user = tmp.path().join("bad-user.json");
        let bad_ent = tmp.path().join("bad-ent.toml");
        std::fs::write(&bad_user, "{ invalid json").expect("write bad json");
        std::fs::write(&bad_ent, "allow_computer_use = [not valid toml").expect("write bad toml");
        let loaded_ent = PolicyEngine::load_from_paths(&tmp.path().join("missing.json"), Some(&bad_ent));
        assert!(
            !loaded_ent.requirements().allow_computer_use,
            "corrupted enterprise TOML must fail-closed"
        );
        let loaded_user = PolicyEngine::load_from_paths(&bad_user, None);
        assert_eq!(
            loaded_user.config().default_app_access,
            AllowDeny::Deny,
            "corrupted user JSON must fail-closed to default Deny"
        );

        // 2. Case-duplicate app rules must enforce Deny-Wins regardless of map key order.
        let mut cfg = ComputerUseConfig::default();
        cfg.macos
            .bundle_ids
            .insert("com.apple.Notes".to_owned(), AllowDeny::Allow);
        cfg.macos
            .bundle_ids
            .insert("COM.APPLE.NOTES".to_owned(), AllowDeny::Deny);
        let engine = PolicyEngine::new(ComputerUseRequirements::default(), cfg);
        assert!(
            matches!(
                engine.evaluate_app(&AppIdentity::MacOs {
                    bundle_id: "com.apple.Notes".to_owned(),
                    team_id: Some("APPLE".to_owned()),
                    code_signed: true,
                }),
                PolicyDecision::Denied { .. }
            ),
            "case-duplicate Deny rule must always override Allow"
        );

        // 3. Unsigned Windows executable without verified signature cannot persist session grants.
        let unsigned_win = AppIdentity::WindowsExe {
            publisher_name: None,
            product_name: Some("tool".to_owned()),
            original_filename: Some("tool.exe".to_owned()),
            signature_verified: false,
            signature_tampered: false,
        };
        assert!(!unsigned_win.can_persist_session_grant());
        let mut engine = PolicyEngine::new(
            ComputerUseRequirements::default(),
            ComputerUseConfig::default(),
        );
        engine.grant_for_thread("th_1", &unsigned_win);
        assert!(engine.list_session_grants("th_1").is_empty());
    }
}
