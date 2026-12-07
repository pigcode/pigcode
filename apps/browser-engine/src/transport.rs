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

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

use crate::cdp::{CdpSession, CdpTransport};
use crate::ipc::{
    BrowserCommand, BrowserEvent, MAX_IPC_FRAME_BYTES, decode_ipc_frame, encode_ipc_frame,
};

/// Resolves the canonical Sidecar IPC socket path for a Pigcode profile directory.
#[must_use]
pub fn default_sidecar_socket_path(profile_dir: &Path) -> PathBuf {
    let socket_path = profile_dir.join("run").join("browser-engine.sock");
    #[cfg(unix)]
    if socket_path.as_os_str().as_bytes().len() > 103 {
        // macOS has 104 bytes in sockaddr_un.sun_path, including the terminator.
        let profile = profile_dir.canonicalize().unwrap_or_else(|_| {
            std::path::absolute(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf())
        });
        let digest = format!("{:x}", Sha256::digest(profile.as_os_str().as_bytes()));
        return Path::new("/tmp")
            .join(format!("{}{}", short_runtime_prefix(), &digest[..32]))
            .join("browser-engine.sock");
    }
    socket_path
}

#[cfg(unix)]
fn short_runtime_prefix() -> String {
    format!(".pigcode-browser-{}-", rustix::process::geteuid().as_raw())
}

#[cfg(unix)]
fn is_short_runtime_dir(parent: &Path) -> bool {
    parent.parent() == Some(Path::new("/tmp"))
        && parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.strip_prefix(&short_runtime_prefix())
                    .is_some_and(|suffix| {
                        suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
            })
}

#[cfg(unix)]
fn verify_short_runtime_dir(parent: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(parent)?;
    if metadata.is_dir()
        && metadata.uid() == rustix::process::geteuid().as_raw()
        && metadata.permissions().mode() & 0o777 == 0o700
    {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "browser IPC directory must be private to the current user",
    ))
}

/// Prepares the Sidecar IPC directory before binding a listener or publishing frames.
pub fn prepare_sidecar_runtime_dir(socket_path: &Path) -> io::Result<()> {
    if let Some(parent) = socket_path.parent() {
        #[cfg(unix)]
        {
            if is_short_runtime_dir(parent) {
                match std::fs::DirBuilder::new().mode(0o700).create(parent) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                return verify_short_runtime_dir(parent);
            }
            std::fs::create_dir_all(parent)?;
            let meta = std::fs::symlink_metadata(parent)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "browser IPC directory must not be a symlink",
                ));
            }
            if meta.uid() != rustix::process::geteuid().as_raw() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "browser IPC directory must be owned by the current user",
                ));
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            return Ok(());
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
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

/// Atomically writes an RGBA8 framebuffer for cross-process `Pixels::update_rects` consumption
/// with private `0o700`/`0o600` permissions on Unix.
pub fn write_shm_frame(frame_dir: &Path, shm_key: &str, rgba: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(frame_dir).map_err(|e| format!("create frame dir: {e}"))?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(frame_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod frame dir: {e}"))?;
    }
    let target = resolve_shm_frame_path(frame_dir, shm_key)?;
    let tmp = frame_dir.join(format!(
        ".{shm_key}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    {
        use std::io::Write as _;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("open tmp frame: {e}"))?;
        file.write_all(rgba)
            .map_err(|e| format!("write tmp frame: {e}"))?;
    }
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

/// Resolves the per-launch IPC auth token file next to `socket_path`.
#[must_use]
pub fn ipc_token_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".token");
    PathBuf::from(os)
}

/// Generates a fresh 256-bit random IPC auth token and atomically writes it (`0o600` on Unix)
/// beside `socket_path`.
pub fn write_ipc_auth_token(socket_path: &Path) -> io::Result<String> {
    use std::io::Write as _;
    prepare_sidecar_runtime_dir(socket_path)?;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let path = ipc_token_path(socket_path);
    let tmp = path.with_extension(format!(
        "token.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&tmp, &path) {
        drop(std::fs::remove_file(&tmp));
        return Err(err);
    }
    Ok(token)
}

/// Reads the current Sidecar IPC auth token written next to `socket_path`, if present.
#[must_use]
pub fn read_ipc_auth_token(socket_path: &Path) -> Option<String> {
    let path = ipc_token_path(socket_path);
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Best-effort cleanup of the per-launch IPC auth token file on Sidecar shutdown.
pub fn remove_ipc_auth_token(socket_path: &Path) {
    drop(std::fs::remove_file(ipc_token_path(socket_path)));
}

/// Constant-time byte comparison for IPC auth tokens.
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
    real_engine: tokio::sync::watch::Receiver<Option<bool>>,
}

impl SidecarClient {
    /// Wait for the IPC listener of a child we own. Cold Chromium startup on
    /// Windows can include the first inspection of the unpacked runtime.
    pub async fn connect_starting(
        socket_path: &Path,
        child: &mut std::process::Child,
    ) -> Result<Self, String> {
        use std::time::Duration;
        let timeout = if cfg!(windows) { 45 } else { 8 };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
        loop {
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return Err(format!("CEF 引擎已退出（{status}）"));
            }
            if let Ok(client) = Self::connect(socket_path.to_owned()).await {
                return Ok(client);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("配套 CEF 引擎未在 {timeout} 秒内就绪"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Connects to an already-listening `pigcode-browser-engine` Sidecar over local IPC.
    pub async fn connect(socket_path: PathBuf) -> io::Result<Self> {
        let frame_dir = frame_buffer_dir(&socket_path);
        let (ready, real_engine) = tokio::sync::watch::channel(None);
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BrowserCommand>(256);
        let (events_tx, _) = broadcast::channel::<BrowserEvent>(512);
        let cdp_sessions: Arc<Mutex<HashMap<String, Arc<CdpSession>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let auth_token = read_ipc_auth_token(&socket_path);

        #[cfg(unix)]
        {
            if let Some(parent) = socket_path
                .parent()
                .filter(|parent| is_short_runtime_dir(parent))
            {
                verify_short_runtime_dir(parent)?;
            }
            let stream = tokio::net::UnixStream::connect(&socket_path).await?;
            let (mut reader, mut writer) = stream.into_split();
            if let Some(token) = auth_token {
                write_ipc_frame(&mut writer, &BrowserCommand::Authenticate { token }).await?;
            }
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
                    if let BrowserEvent::EngineReady {
                        cef_runtime_linked,
                        zero_port_cdp,
                        run_scoped_control,
                        ..
                    } = &evt
                    {
                        ready.send_replace(Some(
                            *cef_runtime_linked && *zero_port_cdp && *run_scoped_control,
                        ));
                    }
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
            if let Some(token) = auth_token {
                write_ipc_frame(&mut writer, &BrowserCommand::Authenticate { token }).await?;
            }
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
                    if let BrowserEvent::EngineReady {
                        cef_runtime_linked,
                        zero_port_cdp,
                        run_scoped_control,
                        ..
                    } = &evt
                    {
                        ready.send_replace(Some(
                            *cef_runtime_linked && *zero_port_cdp && *run_scoped_control,
                        ));
                    }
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
            real_engine,
        })
    }

    pub async fn require_real_engine(&self) -> Result<(), String> {
        let mut ready = self.real_engine.clone();
        let linked = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            ready.wait_for(Option::is_some),
        )
        .await
        .map_err(|_| "等待 CEF 运行时握手超时".to_owned())?
        .map_err(|_| "CEF 引擎已断开".to_owned())?;
        if *linked == Some(true) && !self.disconnected() {
            Ok(())
        } else {
            Err("当前连接未提供真实 CEF 引擎，请安装配套发布包".into())
        }
    }

    pub fn disconnected(&self) -> bool {
        self.real_engine.has_changed().is_err()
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
        self.tab_session(tab_id, None)
    }

    pub fn agent_cdp_session(
        &self,
        tab_id: &str,
        ticket: Arc<Mutex<Option<String>>>,
    ) -> Arc<CdpSession> {
        self.tab_session(tab_id, Some(ticket))
    }

    fn tab_session(
        &self,
        tab_id: &str,
        ticket: Option<Arc<Mutex<Option<String>>>>,
    ) -> Arc<CdpSession> {
        let mut guard = self
            .cdp_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.get(tab_id) {
            return Arc::clone(existing);
        }
        let transport = Arc::new(IpcCdpTransport {
            ticket,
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
    ticket: Option<Arc<Mutex<Option<String>>>>,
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

        let tab_id = self.tab_id.clone();
        let command = if let Some(slot) = &self.ticket {
            let ticket = slot
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
                .ok_or("Agent 没有标签页控制权")?;
            BrowserCommand::AgentCdpCall {
                tab_id,
                ticket,
                call_id,
                method,
                params,
            }
        } else {
            BrowserCommand::CdpCall {
                tab_id,
                call_id,
                method,
                params,
            }
        };
        self.cmd_tx
            .try_send(command)
            .map_err(|e| format!("send CDP call over IPC: {e}"))
    }
}

fn dispatch_cdp_event(sessions: &Arc<Mutex<HashMap<String, Arc<CdpSession>>>>, evt: &BrowserEvent) {
    match evt {
        BrowserEvent::DownloadUpdated { tab_id, download } => {
            if let Some(session) = sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(tab_id)
                .cloned()
            {
                session.record_download_update(download.clone());
            }
        }
        BrowserEvent::ControlStateChanged {
            tab_id,
            state:
                crate::TabControlState::AwaitingHumanTakeover { .. }
                | crate::TabControlState::HumanTakenOver { .. },
        } => {
            if let Some(session) = sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(tab_id)
            {
                session.invalidate_observations();
            }
        }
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
                if method == "Inspector.detached" {
                    s.handle_detached();
                }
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
