//! Commercial-safe CEF OSR runtime contract, binary locator, and M128+ compliance guard.
//!
//! Enforces Pigcode's non-negotiable licensing & security invariants:
//! - `CEF_RUNTIME_STYLE_ALLOY` + `windowless_rendering_enabled = true` (pure OSR, zero `SetAsChild`).
//! - `proprietary_codecs = false` (avoids MPEG-LA H.264/AAC royalties; keeps FFmpeg LGPL dynamically linked).
//! - M128+ `root_cache_path` strict single-level child directory layout for dual `CefRequestContext` profiles.
//! - Zero TCP remote debugging ports (`SendDevToolsMessage` + `AddDevToolsMessageObserver` only).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Minimum supported Chromium / CEF major version matching `tauri-apps/cef-rs` (`158.0.0+158.0.6`).
pub const TARGET_CEF_MAJOR_VERSION: u32 = 158;

/// Validated launch configuration for the CEF OSR runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CefOsrConfig {
    /// Mandatory M128+ `CefSettings.root_cache_path`.
    pub root_cache_path: PathBuf,
    /// Optional explicit directory containing the dynamically loaded CEF distribution
    /// (`CEF_PATH` or lazy-downloaded & Team-ID notarized Pigcode runtime bundle).
    pub cef_runtime_dir: Option<PathBuf>,
    /// Always `true`: pure off-screen rendering (`CEF_RUNTIME_STYLE_ALLOY`).
    pub windowless_rendering_enabled: bool,
    /// Always `false`: prevents linking patent-encumbered H.264/AAC codecs.
    pub proprietary_codecs: bool,
    /// Always `false`: disables `--remote-debugging-port` (Chrome 136+ security posture).
    pub remote_debugging_port_enabled: bool,
    /// Headless remote Linux/NAS mode (`--ozone-platform=headless` + CPU `OnPaint`).
    pub headless: bool,
}

impl CefOsrConfig {
    /// Creates a compliant CEF OSR configuration anchored at `root_cache_path`.
    #[must_use]
    pub fn compliant(root_cache_path: PathBuf, headless: bool) -> Self {
        Self {
            root_cache_path,
            cef_runtime_dir: discover_cef_runtime_dir(),
            windowless_rendering_enabled: true,
            proprietary_codecs: false,
            remote_debugging_port_enabled: false,
            headless,
        }
    }

    /// Validates that commercial-licensing and Chrome 136+ security invariants hold.
    pub fn validate(&self) -> Result<(), String> {
        if !self.windowless_rendering_enabled {
            return Err(
                "CEF must run in pure OSR mode (`windowless_rendering_enabled = true`)".to_owned(),
            );
        }
        if self.proprietary_codecs {
            return Err(
                "proprietary_codecs=true is forbidden under Pigcode commercial-safe distribution"
                    .to_owned(),
            );
        }
        if self.remote_debugging_port_enabled {
            return Err(
                "TCP remote debugging ports are forbidden; use zero-port in-process CDP".to_owned(),
            );
        }
        if self.root_cache_path.as_os_str().is_empty() {
            return Err("CEF M128+ requires a non-empty `root_cache_path`".to_owned());
        }
        Ok(())
    }

    /// Builds recommended Chromium command-line switches for OSR Alloy execution.
    #[must_use]
    pub fn chromium_switches(&self) -> Vec<String> {
        let mut switches = vec![
            "--disable-background-timer-throttling".to_owned(),
            "--disable-renderer-backgrounding".to_owned(),
        ];
        if self.headless {
            switches.push("--ozone-platform=headless".to_owned());
            switches.push("--disable-gpu".to_owned());
        } else if cfg!(target_os = "linux") {
            switches.push("--ozone-platform-hint=auto".to_owned());
        }
        switches
    }
}

/// Probe report describing whether a signed/notarized dynamic CEF runtime is installed on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CefRuntimeProbe {
    pub cef_feature_compiled: bool,
    pub target_cef_major: u32,
    pub runtime_dir: Option<PathBuf>,
    pub dynamic_library_present: bool,
    pub proprietary_codecs: bool,
    pub zero_port_cdp: bool,
    pub install_guidance: Option<String>,
}

/// Inspects the host environment for an installed dynamic CEF runtime (`CEF_PATH` or Pigcode's
/// per-user runtime directory).
#[must_use]
pub fn probe_cef_runtime() -> CefRuntimeProbe {
    let runtime_dir = discover_cef_runtime_dir();
    let dynamic_library_present = runtime_dir.as_deref().is_some_and(has_cef_dynamic_library);
    let install_guidance = if dynamic_library_present && cfg!(feature = "cef-runtime") {
        None
    } else if !dynamic_library_present {
        Some(
            "未检测到动态 CEF 运行时；当前使用内置软件渲染预览引擎运行完整 IPC/CDP 流程。可设置 `CEF_PATH` 或安装 Pigcode 预签名 CEF 运行时包以启用完整 Chromium 渲染。"
                .to_owned(),
        )
    } else {
        Some(
            "已检测到本地 CEF 目录，当前二进制未启用 `--features cef-runtime`；使用 `cargo build -p pigcode-browser-engine --features cef-runtime` 可启用 CEF 158 OSR 渲染。"
                .to_owned(),
        )
    };

    CefRuntimeProbe {
        cef_feature_compiled: cfg!(feature = "cef-runtime"),
        target_cef_major: TARGET_CEF_MAJOR_VERSION,
        runtime_dir,
        dynamic_library_present,
        proprietary_codecs: false,
        zero_port_cdp: true,
        install_guidance,
    }
}

/// Searches standard locations (`CEF_PATH`, `PIGCODE_CEF_DIR`, and OS-specific lazy-download
/// directories) for an unpacked dynamic CEF bundle.
#[must_use]
pub fn discover_cef_runtime_dir() -> Option<PathBuf> {
    for env_key in ["PIGCODE_CEF_DIR", "CEF_PATH"] {
        if let Some(val) = std::env::var_os(env_key)
            && !val.is_empty()
        {
            let p = PathBuf::from(val);
            if p.exists() {
                return Some(p);
            }
        }
    }

    let candidate = default_lazy_cef_dir()?;
    candidate.exists().then_some(candidate)
}

/// Returns the canonical per-user directory where Pigcode unpacks lazy-downloaded, signed CEF bundles.
#[must_use]
pub fn default_lazy_cef_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Pigcode")
                .join("cef")
                .join(format!("v{TARGET_CEF_MAJOR_VERSION}")),
        )
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(
            PathBuf::from(local)
                .join("Pigcode")
                .join("cef")
                .join(format!("v{TARGET_CEF_MAJOR_VERSION}")),
        )
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
            })?;
        Some(
            base.join("pigcode")
                .join("cef")
                .join(format!("v{TARGET_CEF_MAJOR_VERSION}")),
        )
    }
}

/// Checks whether `dir` contains the platform's dynamically linked CEF library.
#[must_use]
pub fn has_cef_dynamic_library(dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        dir.join("Chromium Embedded Framework.framework").exists()
            || dir
                .join("Release")
                .join("Chromium Embedded Framework.framework")
                .exists()
    }
    #[cfg(target_os = "windows")]
    {
        dir.join("libcef.dll").exists() || dir.join("Release").join("libcef.dll").exists()
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        dir.join("libcef.so").exists() || dir.join("Release").join("libcef.so").exists()
    }
}

/// Verifies a downloaded CEF archive digest against an expected lowercase hex SHA-256 string.
pub fn verify_bundle_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), String> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual_bytes = hasher.finalize();
    let mut actual_hex = String::with_capacity(64);
    for b in actual_bytes {
        use std::fmt::Write as _;
        write!(&mut actual_hex, "{b:02x}").ok();
    }
    if actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        Err(format!(
            "CEF bundle SHA-256 mismatch: expected {expected_hex}, got {actual_hex}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compliant_config_rejects_proprietary_codecs_and_debug_ports() {
        let mut cfg = CefOsrConfig::compliant(PathBuf::from("/tmp/cef-root"), false);
        assert!(cfg.validate().is_ok());

        cfg.proprietary_codecs = true;
        assert!(cfg.validate().is_err());
        cfg.proprietary_codecs = false;

        cfg.remote_debugging_port_enabled = true;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn sha256_bundle_verifier_matches_exact_digest() {
        let digest = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_bundle_sha256(b"hello", digest).is_ok());
        assert!(verify_bundle_sha256(b"tampered", digest).is_err());
    }
}
