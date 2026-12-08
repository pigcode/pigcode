//! Sidecar IPC protocol between `pigcode-desktop` (Rune) and `pigcode-browser-engine` (CEF OSR).
//!
//! Mirrors the verified `anomalyco/opencode-rune` zero-copy GPU (`NativeSurface`) +
//! `Pixels::update_rects` software fallback + `PET_POPUP` overlay + CJK IME anchor contract.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cdp::{DiagnosticsDelta, DownloadEntry};
use crate::profile::{BrowserProfileKind, RemoteLoopbackProxyConfig, TabControlState, TabState};

/// Maximum single IPC frame payload size (`16 MiB`).
pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Converts CEF software `OnPaint` `BGRA8` pixels into Rune `Pixels` `RGBA8` in place.
/// Uses fixed 4-byte chunks for auto-vectorization with zero `unsafe`.
pub fn bgra_to_rgba_in_place(buf: &mut [u8]) {
    let (chunks, _) = buf.as_chunks_mut::<4>();
    for px in chunks {
        px.swap(0, 2);
    }
}

/// Display color gamut matching Rune `Pixels` / `NativeSurface` (Display P3 & sRGB).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColorGamut {
    #[default]
    Srgb,
    DisplayP3,
}

/// Cross-process frame delivery descriptor pushed from Sidecar to Rune desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FrameDelivery {
    /// macOS zero-copy `IOSurface` passed via Mach port -> Rune `NativeSurface`.
    AcceleratedMacOs {
        frame_id: u64,
        mach_port_id: u32,
        width: u32,
        height: u32,
        scale_factor: f32,
        gamut: ColorGamut,
    },
    /// Windows zero-copy DXGI/D3D12 named shared texture + release fence -> Rune `NativeSurface`.
    AcceleratedWindows {
        frame_id: u64,
        shared_handle_name: String,
        fence_name: String,
        fence_value: u64,
        width: u32,
        height: u32,
        adapter_luid: Option<(i32, u32)>,
    },
    /// Linux zero-copy Vulkan DMA-BUF plane descriptor (fds passed via `SCM_RIGHTS`) -> Rune `NativeSurface`.
    AcceleratedLinux {
        frame_id: u64,
        plane_count: u8,
        width: u32,
        height: u32,
        drm_fourcc: u32,
        drm_modifier: u64,
    },
    /// Software OSR fallback (`OnPaint` BGRA->RGBA dirty rects in shared memory) -> Rune `Pixels::update_rects`.
    /// Avoids `NativeSurface::push_bytes` per-frame GPU texture reallocation!
    SoftwareDirtyRects {
        frame_id: u64,
        width: u32,
        height: u32,
        /// Dirty rectangles `[x, y, w, h]` passed directly to `rune::Pixels::update_rects`.
        dirty_rects: Vec<[u32; 4]>,
        shm_key: String,
    },
}

/// Secondary popup overlay texture (`CEF PET_POPUP` for `<select>`, date picker, autofill popups).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PopupOverlayFrame {
    pub visible: bool,
    /// Logical coordinates `[x, y, width, height]` relative to the main browser viewport.
    pub rect: [i32; 4],
    /// Physical framebuffer width in pixels (defaults to `rect[2]` when `0`).
    #[serde(default)]
    pub pixel_width: u32,
    /// Physical framebuffer height in pixels (defaults to `rect[3]` when `0`).
    #[serde(default)]
    pub pixel_height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shm_key: Option<String>,
}

/// Active web `<input>` caret rectangle reported by CEF `OnImeCompositionRangeChanged`,
/// used to position Rune's `.ime_cursor()` anchor for accurate CJK candidate windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImeCursorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Input events forwarded from Rune (`El::on_pointer_*`, `El::on_physical_input`, `App::on_ime`) to CEF.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputForwardEvent {
    MouseMove {
        x: f32,
        y: f32,
        mouse_leave: bool,
        modifiers: u32,
    },
    MouseClick {
        x: f32,
        y: f32,
        button: String,
        pressed: bool,
        click_count: u8,
        modifiers: u32,
    },
    MouseWheel {
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        modifiers: u32,
    },
    /// Physical key event mapped via `rune::dom_code(PhysicalKeyCode)`.
    PhysicalKey {
        dom_code: String,
        pressed: bool,
        repeat: bool,
        modifiers: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    ImePreedit {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor_range: Option<(usize, usize)>,
    },
    ImeCommit {
        text: String,
    },
    ImeCancel,
    Focus {
        focused: bool,
    },
}

/// Commands sent from Desktop/Host to `pigcode-browser-engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentControlOp {
    Begin,
    Finish,
    Pause,
    Ask,
    Dismiss,
    Return,
    Close,
    Diagnostics,
}

/// Admission is checked on Chromium's UI thread, in the same queue as user takeover.
#[derive(Debug, Default)]
pub struct AgentTabGuard {
    owner: Option<String>,
    ticket: Option<String>,
}

impl AgentTabGuard {
    pub fn claim(&mut self, thread: &str) -> Result<(), &'static str> {
        if self.owner.as_deref().is_some_and(|owner| owner != thread) {
            return Err("标签页属于另一个聊天");
        }
        self.owner.get_or_insert_with(|| thread.to_owned());
        Ok(())
    }

    pub fn owner(&self) -> Option<String> {
        self.owner.clone()
    }

    pub fn user_changed_control(&mut self) {
        self.ticket = None;
    }

    pub fn pending_question(&self, state: &TabControlState) -> Option<&str> {
        if matches!(state, TabControlState::AwaitingHumanTakeover { .. }) {
            self.ticket.as_deref()
        } else {
            None
        }
    }

    pub fn permits(&self, ticket: &str, state: &TabControlState) -> bool {
        self.ticket.as_deref() == Some(ticket)
            && matches!(state, TabControlState::AgentControlled { .. })
    }

    pub fn transition(
        &mut self,
        state: &mut TabControlState,
        op: AgentControlOp,
        thread: &str,
        run: &str,
        ticket: &str,
    ) -> Result<(), &'static str> {
        if self.owner.as_deref().is_some_and(|owner| owner != thread) {
            return Err("标签页属于另一个聊天");
        }
        let human = matches!(
            state,
            TabControlState::AwaitingHumanTakeover { .. } | TabControlState::HumanTakenOver { .. }
        );
        match op {
            AgentControlOp::Begin if !human => {
                *state = TabControlState::AgentControlled {
                    thread_id: thread.to_owned(),
                    run_id: run.to_owned(),
                };
                self.ticket = Some(ticket.to_owned());
            }
            AgentControlOp::Ask => {
                *state = TabControlState::AwaitingHumanTakeover {
                    thread_id: thread.to_owned(),
                    reason: "等待用户明确交还标签页".into(),
                };
                self.ticket = Some(ticket.to_owned());
            }
            AgentControlOp::Dismiss if human && self.ticket.as_deref() == Some(ticket) => {
                // Only transition back to Idle when the tab was awaiting takeover (the user did
                // not actively claim `HumanTakenOver`); prevents aborted/timed-out requests from
                // permanently stranding the tab.
                if matches!(state, TabControlState::AwaitingHumanTakeover { .. }) {
                    *state = TabControlState::Idle;
                }
                self.ticket = None;
            }
            AgentControlOp::Return if human && self.ticket.as_deref() == Some(ticket) => {
                *state = TabControlState::Idle;
                self.ticket = None;
            }
            AgentControlOp::Pause if self.permits(ticket, state) => {
                *state = TabControlState::AwaitingHumanTakeover {
                    thread_id: thread.to_owned(),
                    reason: "等待人工操作".into(),
                };
                self.ticket = None;
            }
            AgentControlOp::Finish if self.permits(ticket, state) => {
                *state = TabControlState::Idle;
                self.ticket = None;
            }
            AgentControlOp::Close
                if self.permits(ticket, state)
                    || (matches!(state, TabControlState::Idle) && self.ticket.is_none())
                    || matches!(state, TabControlState::AwaitingHumanTakeover { .. }) => {}
            AgentControlOp::Diagnostics if self.permits(ticket, state) => {}
            _ => return Err("标签页控制权已变化，人工接管后需要用户明确交还"),
        }
        self.owner.get_or_insert_with(|| thread.to_owned());
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum BrowserCommand {
    /// Per-launch local IPC bearer token handshake (sent as the first frame by every client).
    Authenticate {
        token: String,
    },
    ReplyToDialog {
        tab_id: String,
        dialog_id: u64,
        accept: bool,
        prompt_text: Option<String>,
    },
    CreateTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_thread: Option<String>,
        tab_id: String,
        url: String,
        profile: BrowserProfileKind,
        width: u32,
        height: u32,
        scale_factor: f32,
        visible: bool,
        /// When `true` and `tab_id` already exists in the Sidecar, attach/resize/invalidate the
        /// existing tab instead of closing and recreating it (preserves Agent-driven sessions).
        #[serde(default)]
        preserve_if_exists: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_proxy: Option<RemoteLoopbackProxyConfig>,
    },
    CloseTab {
        tab_id: String,
    },
    ResizeTab {
        tab_id: String,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    SetVisibility {
        tab_id: String,
        visible: bool,
    },
    ForwardInput {
        tab_id: String,
        event: InputForwardEvent,
    },
    Navigate {
        tab_id: String,
        url: String,
    },
    GoBack {
        tab_id: String,
    },
    GoForward {
        tab_id: String,
    },
    Reload {
        tab_id: String,
    },
    /// Explicit gesture from the local workbench.
    ReturnToAgent {
        tab_id: String,
    },
    SetControlState {
        tab_id: String,
        state: TabControlState,
    },
    AgentControl {
        tab_id: String,
        thread_id: String,
        run_id: String,
        ticket: String,
        request_id: String,
        op: AgentControlOp,
    },
    AgentCdpCall {
        tab_id: String,
        ticket: String,
        call_id: i32,
        method: String,
        params: Value,
    },
    /// Zero-port CDP invocation routed inside the Sidecar (`SendDevToolsMessage`).
    CdpCall {
        tab_id: String,
        call_id: i32,
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Queries current tabs known to the Sidecar.
    ListTabs,
    /// Drains newly observed Console/Network diagnostics for `tab_id`.
    DrainDiagnostics {
        tab_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// Updates the zero-DOM-pollution Rune GPU target highlight overlay.
    SetTargetHighlight {
        tab_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BrowserDialog {
    pub id: u64,
    pub kind: String,
    pub url: String,
    pub message: String,
    pub default_prompt: String,
}

/// Events pushed from `pigcode-browser-engine` back to Desktop/Host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum BrowserEvent {
    JavascriptDialog {
        tab_id: String,
        dialog: Option<BrowserDialog>,
    },
    WorkbenchReturned {
        tab_id: String,
        question_ticket: String,
    },
    AgentControlResult {
        request_id: String,
        error: Option<String>,
    },
    EngineReady {
        #[serde(default)]
        run_scoped_control: bool,
        version: String,
        cef_runtime_linked: bool,
        zero_port_cdp: bool,
    },
    FrameReady {
        tab_id: String,
        frame: FrameDelivery,
    },
    PopupUpdated {
        tab_id: String,
        popup: PopupOverlayFrame,
    },
    CursorChanged {
        tab_id: String,
        /// Maps onto Rune's 29 standard `Cursor` variants (CSS `cursor: url(...)` falls back to `"default"`).
        cursor_name: String,
    },
    ImeCursorRectChanged {
        tab_id: String,
        rect: ImeCursorRect,
    },
    NavigationStateChanged {
        tab_id: String,
        url: String,
        title: String,
        can_go_back: bool,
        can_go_forward: bool,
        is_loading: bool,
    },
    ControlStateChanged {
        tab_id: String,
        state: TabControlState,
    },
    TabList {
        tabs: Vec<TabState>,
    },
    CdpResult {
        tab_id: String,
        call_id: i32,
        ok: bool,
        result: Value,
    },
    CdpEvent {
        tab_id: String,
        method: String,
        params: Value,
    },
    DiagnosticsUpdated {
        tab_id: String,
        delta: DiagnosticsDelta,
        /// Present on an explicit drain response and absent on live updates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    DownloadUpdated {
        tab_id: String,
        download: DownloadEntry,
    },
    TargetHighlightChanged {
        tab_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rect: Option<[f32; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<String>,
        message: String,
    },
}

/// Encodes an IPC frame as 4-byte big-endian length prefix + UTF-8 JSON payload.
pub fn encode_ipc_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, serde_json::Error> {
    let body = serde_json::to_vec(msg)?;
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decodes a single length-prefixed JSON IPC frame from `buf`, returning `(message, bytes_consumed)`.
pub fn decode_ipc_frame<T: for<'de> Deserialize<'de>>(
    buf: &[u8],
    max_frame_bytes: usize,
) -> Result<Option<(T, usize)>, String> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > max_frame_bytes {
        return Err(format!(
            "IPC frame length {len} exceeds maximum {max_frame_bytes}"
        ));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let value = serde_json::from_slice(&buf[4..4 + len]).map_err(|e| e.to_string())?;
    Ok(Some((value, 4 + len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_frame_roundtrip_and_size_guard_work() {
        let evt = BrowserEvent::FrameReady {
            tab_id: "tab_1".to_owned(),
            frame: FrameDelivery::SoftwareDirtyRects {
                frame_id: 7,
                width: 1280,
                height: 800,
                dirty_rects: vec![[0, 0, 64, 64]],
                shm_key: "pigcode-cef-tab1".to_owned(),
            },
        };
        let bytes = encode_ipc_frame(&evt).expect("encode");
        let (decoded, consumed): (BrowserEvent, usize) = decode_ipc_frame(&bytes, 64 * 1024)
            .expect("decode")
            .expect("complete");
        assert_eq!(consumed, bytes.len());
        assert_eq!(decoded, evt);

        // Oversized length rejected before allocation.
        let mut fake = Vec::new();
        fake.extend_from_slice(&(10_000_000u32).to_be_bytes());
        assert!(decode_ipc_frame::<BrowserEvent>(&fake, 1024).is_err());
    }
}

#[cfg(test)]
mod agent_control_tests {
    use super::*;
    #[test]
    fn human_takeover_retires_in_flight_commands_and_stale_returns() {
        let mut tab = AgentTabGuard::default();
        let mut state = TabControlState::Idle;
        tab.transition(
            &mut state,
            AgentControlOp::Begin,
            "chat-a",
            "run-a",
            "first",
        )
        .unwrap();
        assert!(tab.permits("first", &state));
        state = TabControlState::HumanTakenOver {
            thread_id: "chat-a".into(),
        };
        tab.user_changed_control();
        assert!(tab.pending_question(&state).is_none());
        assert!(
            tab.transition(
                &mut state,
                AgentControlOp::Finish,
                "chat-a",
                "run-a",
                "first"
            )
            .is_err()
        );
        assert!(
            tab.transition(
                &mut state,
                AgentControlOp::Begin,
                "chat-a",
                "run-a",
                "second"
            )
            .is_err()
        );
        tab.transition(
            &mut state,
            AgentControlOp::Ask,
            "chat-a",
            "run-a",
            "question",
        )
        .unwrap();
        tab.user_changed_control();
        assert!(
            tab.transition(
                &mut state,
                AgentControlOp::Return,
                "chat-a",
                "run-a",
                "question"
            )
            .is_err()
        );
        tab.transition(
            &mut state,
            AgentControlOp::Ask,
            "chat-a",
            "run-a",
            "new-question",
        )
        .unwrap();
        tab.transition(
            &mut state,
            AgentControlOp::Return,
            "chat-a",
            "run-a",
            "new-question",
        )
        .unwrap();
        assert!(!tab.permits("first", &state));
        assert!(
            tab.transition(
                &mut state,
                AgentControlOp::Begin,
                "chat-b",
                "run-b",
                "foreign"
            )
            .is_err()
        );
    }

    #[test]
    fn dismiss_restores_awaiting_takeover_to_idle_without_overriding_active_human() {
        let mut tab = AgentTabGuard::default();
        let mut state = TabControlState::Idle;
        tab.transition(&mut state, AgentControlOp::Ask, "chat-a", "run-a", "q1")
            .unwrap();
        assert!(matches!(
            state,
            TabControlState::AwaitingHumanTakeover { .. }
        ));
        // Aborted/dismissed Ask returns to Idle so subsequent calls do not deadlock.
        tab.transition(&mut state, AgentControlOp::Dismiss, "chat-a", "run-a", "q1")
            .unwrap();
        assert_eq!(state, TabControlState::Idle);
        tab.transition(&mut state, AgentControlOp::Begin, "chat-a", "run-a", "t2")
            .unwrap();
        assert!(tab.permits("t2", &state));
    }
}
