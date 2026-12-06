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
pub mod cef_runtime;
pub mod ipc;
pub mod profile;
pub mod recorder;
pub mod runner;
pub mod server;
pub mod transport;

pub use ax_prune::{
    BrowserNodeSource, DEFAULT_MAX_AX_BYTES, PrunedAxNode, PrunedAxSnapshot, SnapshotFilterOpts,
    prune_cdp_ax_tree,
};
pub use cdp::{
    CdpError, CdpEvent, CdpSession, CdpTransport, ConsoleDiagnostic, DiagnosticsBuffer,
    DiagnosticsDelta, NetworkFailureDiagnostic, NetworkRequestEntry,
};
pub use cef_runtime::{
    CefOsrConfig, CefRuntimeProbe, TARGET_CEF_MAJOR_VERSION, default_lazy_cef_dir,
    discover_cef_runtime_dir, discover_cef_sidecar_executable, has_cef_dynamic_library,
    probe_cef_runtime, spawn_cef_sidecar, verify_bundle_sha256,
};
pub use ipc::{
    BrowserCommand, BrowserEvent, ColorGamut, FrameDelivery, ImeCursorRect, InputForwardEvent,
    MAX_IPC_FRAME_BYTES, PopupOverlayFrame, bgra_to_rgba_in_place,
};
pub use profile::{
    BrowserProfileKind, RemoteLoopbackProxyConfig, SiteAccessDecision, SitePolicy, TabControlState,
    TabState, resolve_profile_cache_dir,
};
pub use recorder::{RecordedAction, RecordingSession, SkillDraft, compile_recording_to_skill_md};
pub use runner::{
    BrowserAction, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
    BrowserBatchReport, BrowserBatchRequest, BrowserRunner, BrowserStepResult, BrowserStopReason,
};
pub use server::{BrowserEngineServerHandle, start_browser_engine_server};
pub use transport::{
    SidecarClient, default_sidecar_socket_path, frame_buffer_dir, prepare_sidecar_runtime_dir,
    read_shm_frame, resolve_shm_frame_path, windows_pipe_name, write_shm_frame,
};
