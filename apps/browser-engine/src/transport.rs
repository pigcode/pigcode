//! Cross-platform framed local IPC transport between `pigcode-desktop` / `pigcode-host`
//! and the isolated `pigcode-browser-engine` Sidecar process.
//!
//! - Unix (`macOS` / `Linux`): `AF_UNIX` stream socket (`0o600` owner-only permissions).
//! - Windows: Tokio Named Pipe (`\\.\pipe\pigcode-browser-<sha256_prefix>`), zero TCP ports.
//! - Frame pixel sharing: atomic temp-file + rename under `<runtime_dir>/frames/<shm_key>.rgba`
//!   so `pigcode-desktop` passes dirty rectangles directly into `rune::Pixels::update_rects`
//!   with zero `unsafe` shared-memory mappings.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};

use crate::cdp::{CdpSession, CdpTransport};
use crate::ipc::{
    BrowserCommand, BrowserEvent, MAX_IPC_FRAME_BYTES, decode_ipc_frame, encode_ipc_frame,
};

/// Resolves the canonical Sidecar IPC socket path for a Pigcode profile directory.
#[must_use]
pub fn default_sidecar_socket_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("run").join("browser-engine.sock")
}

/// Resolves the runtime frame buffer directory next to the Sidecar IPC socket.
#[must_use]
pub fn frame_buffer_dir(socket_path: &Path) -> PathBuf {
    socket_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("browser-frames")
}

/// Sanitizes `shm_key` and returns the absolute file path inside `frame_dir`.
pub fn resolve_shm_frame_path(frame_dir: &Path, shm_key: &str) -> Result<PathBuf, String> {
    if shm_key.is_empty()
        || shm_key.len() > 128
        || !shm_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(format!("invalid shm_key `{shm_key}`"));
    }
    Ok(frame_dir.join(format!("{shm_key}.rgba")))
}

/// Atomically writes an RGBA8 framebuffer for cross-process `Pixels::update_rects` consumption.
pub fn write_shm_frame(frame_dir: &Path, shm_key: &str, rgba: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(frame_dir).map_err(|e| format!("create frame dir: {e}"))?;
    let target = resolve_shm_frame_path(frame_dir, shm_key)?;
    let tmp = frame_dir.join(format!(".{shm_key}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, rgba).map_err(|e| format!("write tmp frame: {e}"))?;
    std::fs::rename(&tmp, &target).map_err(|e| {
        drop(std::fs::remove_file(&tmp));
        format!("commit frame file: {e}")
    })?;
    Ok(target)
}

/// Reads an RGBA8 framebuffer published by the Sidecar.
pub fn read_shm_frame(frame_dir: &Path, shm_key: &str) -> Result<Vec<u8>, String> {
    let target = resolve_shm_frame_path(frame_dir, shm_key)?;
    std::fs::read(&target).map_err(|e| format!("read frame `{}`: {e}", target.display()))
}

/// Derives a deterministic Windows Named Pipe path from any logical `socket_path`.
#[must_use]
pub fn windows_pipe_name(socket_path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(socket_path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        write!(&mut hex, "{byte:02x}").ok();
    }
    format!(r"\\.\pipe\pigcode-browser-{hex}")
}

/// Writes a single length-prefixed JSON IPC frame to an async writer.
pub async fn write_ipc_frame<W, T>(writer: &mut W, msg: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_ipc_frame(msg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writer.write_all(&frame).await?;
    writer.flush().await
}

/// Reads a single length-prefixed JSON IPC frame from an async reader.
/// Returns `Ok(None)` on clean EOF.
pub async fn read_ipc_frame<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("IPC frame length {len} exceeds maximum {MAX_IPC_FRAME_BYTES}"),
        ));
    }
    let mut buf = vec![0u8; 4 + len];
    buf[..4].copy_from_slice(&header);
    reader.read_exact(&mut buf[4..]).await?;
    match decode_ipc_frame(&buf, MAX_IPC_FRAME_BYTES) {
        Ok(Some((msg, _))) => Ok(Some(msg)),
        Ok(None) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete IPC frame",
        )),
        Err(err) => Err(io::Error::new(io::ErrorKind::InvalidData, err)),
    }
}

/// Async client handle connected to a running `pigcode-browser-engine` Sidecar.
#[derive(Clone)]
pub struct SidecarClient {
    socket_path: PathBuf,
    frame_dir: PathBuf,
    cmd_tx: mpsc::Sender<BrowserCommand>,
    events_tx: broadcast::Sender<BrowserEvent>,
    cdp_sessions: Arc<Mutex<HashMap<String, Arc<CdpSession>>>>,
}

impl SidecarClient {
    /// Connects to an already-listening `pigcode-browser-engine` Sidecar over local IPC.
    pub async fn connect(socket_path: PathBuf) -> io::Result<Self> {
        let frame_dir = frame_buffer_dir(&socket_path);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BrowserCommand>(256);
        let (events_tx, _) = broadcast::channel::<BrowserEvent>(512);
        let cdp_sessions: Arc<Mutex<HashMap<String, Arc<CdpSession>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(&socket_path).await?;
            let (mut reader, mut writer) = stream.into_split();
            let ev_tx = events_tx.clone();
            let sessions = Arc::clone(&cdp_sessions);

            tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    if write_ipc_frame(&mut writer, &cmd).await.is_err() {
                        break;
                    }
                }
            });

            tokio::spawn(async move {
                while let Ok(Some(evt)) = read_ipc_frame::<_, BrowserEvent>(&mut reader).await {
                    dispatch_cdp_event(&sessions, &evt);
                    drop(ev_tx.send(evt));
                }
                drain_all_cdp_sessions(&sessions);
            });
        }

        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;

            let pipe_name = windows_pipe_name(&socket_path);
            let client = ClientOptions::new().open(&pipe_name)?;
            let (mut reader, mut writer) = tokio::io::split(client);
            let ev_tx = events_tx.clone();
            let sessions = Arc::clone(&cdp_sessions);

            tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    if write_ipc_frame(&mut writer, &cmd).await.is_err() {
                        break;
                    }
                }
            });

            tokio::spawn(async move {
                while let Ok(Some(evt)) = read_ipc_frame::<_, BrowserEvent>(&mut reader).await {
                    dispatch_cdp_event(&sessions, &evt);
                    drop(ev_tx.send(evt));
                }
                drain_all_cdp_sessions(&sessions);
            });
        }

        Ok(Self {
            socket_path,
            frame_dir,
            cmd_tx,
            events_tx,
            cdp_sessions,
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn frame_dir(&self) -> &Path {
        &self.frame_dir
    }

    /// Subscribes to asynchronous [`BrowserEvent`] notifications pushed by the Sidecar.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<BrowserEvent> {
        self.events_tx.subscribe()
    }

    /// Sends a command frame to the Sidecar.
    pub async fn send_command(&self, cmd: BrowserCommand) -> Result<(), String> {
        self.cmd_tx
            .send(cmd)
            .await
            .map_err(|_| "browser sidecar IPC channel closed".to_owned())
    }

    /// Non-blocking try_send helper for UI callbacks.
    pub fn try_send_command(&self, cmd: BrowserCommand) -> Result<(), String> {
        self.cmd_tx
            .try_send(cmd)
            .map_err(|e| format!("browser sidecar command queue error: {e}"))
    }

    /// Reads an RGBA8 framebuffer published by the Sidecar for `Pixels::update_rects`.
    pub fn read_frame(&self, shm_key: &str) -> Result<Vec<u8>, String> {
        read_shm_frame(&self.frame_dir, shm_key)
    }

    /// Returns or creates a zero-port [`CdpSession`] bound to `tab_id` over this IPC link.
    #[must_use]
    pub fn cdp_session(&self, tab_id: &str) -> Arc<CdpSession> {
        let mut guard = self
            .cdp_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.get(tab_id) {
            return Arc::clone(existing);
        }
        let transport = Arc::new(IpcCdpTransport {
            tab_id: tab_id.to_owned(),
            cmd_tx: self.cmd_tx.clone(),
        });
        let session = Arc::new(CdpSession::new(transport));
        guard.insert(tab_id.to_owned(), Arc::clone(&session));
        session
    }

    /// Removes and detaches a tab's [`CdpSession`] on tab close.
    pub fn detach_cdp_session(&self, tab_id: &str) {
        let removed = self
            .cdp_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(tab_id);
        if let Some(sess) = removed {
            sess.handle_detached();
        }
    }
}

struct IpcCdpTransport {
    tab_id: String,
    cmd_tx: mpsc::Sender<BrowserCommand>,
}

impl CdpTransport for IpcCdpTransport {
    fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String> {
        let val: serde_json::Value =
            serde_json::from_slice(utf8_json).map_err(|e| e.to_string())?;
        let call_id = val
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| "CDP envelope missing integer `id`".to_owned())?;
        let method = val
            .get("method")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "CDP envelope missing string `method`".to_owned())?
            .to_owned();
        let params = val
            .get("params")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));

        self.cmd_tx
            .try_send(BrowserCommand::CdpCall {
                tab_id: self.tab_id.clone(),
                call_id,
                method,
                params,
            })
            .map_err(|e| format!("send CDP call over IPC: {e}"))
    }
}

fn dispatch_cdp_event(sessions: &Arc<Mutex<HashMap<String, Arc<CdpSession>>>>, evt: &BrowserEvent) {
    match evt {
        BrowserEvent::CdpResult {
            tab_id,
            call_id,
            ok,
            result,
        } => {
            let sess = sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(tab_id)
                .cloned();
            if let Some(s) = sess {
                s.handle_method_result(*call_id, *ok, result.clone());
            }
        }
        BrowserEvent::CdpEvent {
            tab_id,
            method,
            params,
        } => {
            let sess = sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(tab_id)
                .cloned();
            if let Some(s) = sess {
                s.handle_event(method, params.clone());
            }
        }
        _ => {}
    }
}

fn drain_all_cdp_sessions(sessions: &Arc<Mutex<HashMap<String, Arc<CdpSession>>>>) {
    let all: Vec<Arc<CdpSession>> = sessions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .drain()
        .map(|(_, s)| s)
        .collect();
    for s in all {
        s.handle_detached();
    }
}
