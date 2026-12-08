//! Cross-platform Computer Use core engine for Pigcode.
//!
//! Designed for commercial-safe redistribution (pure permissive dependencies, zero GPL/AGPL/FSL)
//! and full parity with Codex-class Computer Use across macOS, Windows, and Linux:
//! - [`policy`]: Layered deny-wins application policy (macOS bundle IDs, Windows AUMIDs &
//!   Authenticode-verified EXE identities, Linux desktop/Flatpak IDs), hard-blocked terminals &
//!   OS security dialogs, and L0–L3 action risk classification.
//! - [`geometry`]: Four-stage coordinate mapping pipeline (VLM ↔ physical capture ↔ display
//!   logical ↔ multi-monitor virtual desktop & Windows `SendInput` 0..65535 normalization) plus
//!   full-resolution `zoom` ROI projection.
//! - [`imaging`]: Guarded screenshot downscaling, privacy black-box redaction, 8×8 grid frame-diff
//!   dirty-rect computation, and byte-budget-enforced PNG encoding.
//! - [`session_guard`]: Single-desktop exclusive RAII lease, configurable kill-switch + hardware
//!   input takeover detection, and redacted append-only JSONL audit logging.
//! - [`batch_runtime`]: Single-turn batch action runtime (stop-on-first-failure with canonical
//!   backfill, pre-click anti-race target verification, and pluggable approval gate).

pub mod backend;
pub mod batch_runtime;
pub mod geometry;
pub mod imaging;
pub mod policy;
mod screenshot_reference;
pub mod session_guard;
pub mod types;

pub use backend::{
    ActionDelivery, ActionExecution, ActionReceipt, ActionRetry, ActionVerification, BackendError,
    CaptureFreshness, CaptureScope, PlatformBackend, StubPlatformBackend,
};
pub use batch_runtime::{
    ApprovalGate, ApprovalOutcome, ApprovalPrompt, BatchExecutionReport, BatchRequest,
    BatchRuntime, BatchStepOutcome, NOT_EXECUTED_AFTER_FAILURE_MSG,
};
pub use geometry::{CaptureTransform, DisplayInfo, RectI32, RectU32, VirtualDesktopBounds};
pub use imaging::{
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_LONG_EDGE, DEFAULT_MAX_TOOL_RESPONSE_BYTES,
    EncodedScreenshot, ImagingError,
};
pub use policy::{
    AllowDeny, AppIdentity, ComputerUseConfig, ComputerUseRequirements, LinuxPolicyConfig,
    MacOsPolicyConfig, PolicyDecision, PolicyEngine, RiskLevel, WindowsExeIdentity,
    WindowsPolicyConfig,
};
pub use session_guard::{
    AuditEntry, AuditLogger, DesktopLease, DesktopLeaseManager, KillSwitch, KillSwitchReason,
    KillSwitchState,
};
pub use types::{
    AxNode, AxTreeDiff, ComputerAction, ExecutionTier, MouseButton, PasteFormat, PermissionState,
    PermissionStatus, ReturnStateMode, ScrollDirection, TargetContext, TextSelectionType,
    WindowInfo, compute_ax_diff, resolve_text_selection_range,
};
