//! Isolated CEF OSR Sidecar browser engine and first-class `Browser Use` core for Pigcode.
//!
//! Architectural invariants:
//! - Runs out-of-process as `pigcode-browser-engine` so Chromium/CEF crashes never take down
//!   `pigcode-desktop` (Rune) and headless `pigcode-host` keeps zero CEF compile dependencies.
//! - Uses **zero-port in-process CDP** (`CefBrowserHost::SendDevToolsMessage` +
//!   `DevToolsMessageObserver`), immune to Chrome 136+ debug port bans and local port scanning.
//! - Uses pure **OSR (`CEF_RUNTIME_STYLE_ALLOY`)** with zero-copy GPU delivery (`NativeSurface`)
//!   and software dirty-rect fallback (`Pixels::update_rects`), eliminating native child window
//!   airspace overlap and Wayland reparenting limitations.
//! - Commercial-safe: relies strictly on permissive crates and dynamic runtime loading of
//!   `proprietary_codecs=false` CEF builds (satisfying LGPL v2.1 dynamic relink requirements).

pub mod ax_prune;
pub mod cdp;
pub mod ipc;
pub mod profile;
pub mod recorder;
pub mod runner;

pub use ax_prune::{DEFAULT_MAX_AX_BYTES, PrunedAxNode, PrunedAxSnapshot, prune_cdp_ax_tree};
pub use cdp::{
    CdpError, CdpEvent, CdpSession, CdpTransport, ConsoleDiagnostic, DiagnosticsBuffer,
    DiagnosticsDelta, NetworkFailureDiagnostic,
};
pub use ipc::{
    BrowserCommand, BrowserEvent, ColorGamut, FrameDelivery, ImeCursorRect, InputForwardEvent,
    PopupOverlayFrame,
};
pub use profile::{
    BrowserProfileKind, RemoteLoopbackProxyConfig, SiteAccessDecision, SitePolicy, TabControlState,
    TabState, resolve_profile_cache_dir,
};
pub use recorder::{RecordedAction, RecordingSession, SkillDraft, compile_recording_to_skill_md};
pub use runner::{
    BrowserAction, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
    BrowserBatchReport, BrowserBatchRequest, BrowserRunner, BrowserStepResult,
};
