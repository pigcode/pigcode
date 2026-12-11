//! Direct LAN WebSocket server (`GET /ws`), TCP keepalive/nodelay tuning, and `if-addrs` discovery.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use pigcode_protocol::MAX_NOISE_CIPHERTEXT_BYTES;
use pigcode_protocol::pairing::TransportChannel;
use pigcode_protocol::relay::validate_peer_binary_frame;
use socket2::{SockRef, TcpKeepalive};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, WebSocketConfig};
use tracing::{debug, info, warn};

use crate::config::DEFAULT_LAN_PORT;
use crate::transport::session::{
    BinarySessionLink, SessionContext, SessionWireOut, run_responder_session, wait_watch_true,
};

/// Exclusive HTTP upgrade path accepted by the Host LAN WebSocket listener.
pub const LAN_WS_PATH: &str = "/ws";

/// TCP keepalive idle and probe interval enforced on accepted LAN and Relay sockets.
pub const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum number of LAN `ws://<ip>:<port>/ws` endpoints advertised in `session.welcome`.
pub const MAX_ADVERTISED_LAN_ADDRESSES: usize = 6;

/// Default cap on concurrent LAN WebSocket connections.
pub const DEFAULT_MAX_LAN_CONNECTIONS: usize = 64;

/// Maximum time allowed for a LAN TCP connection to complete HTTP WebSocket upgrade.
const LAN_WS_UPGRADE_TIMEOUT: Duration = Duration::from_secs(5);

/// Write timeout guarding against half-open or stalled LAN TCP sockets.
const LAN_WS_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

/// Virtual network interface prefixes excluded from LAN address advertisement per RFC 01 §4.3.
const VIRTUAL_INTERFACE_PREFIXES: &[&str] = &["awdl", "llw", "bridge", "anpi", "ap", "vnic"];

/// Errors returned when starting the LAN WebSocket listener.
#[derive(Debug, Error)]
pub enum LanServerError {
    #[error("failed to bind LAN listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error("failed to inspect bound LAN listener address: {0}")]
    LocalAddr(#[source] io::Error),
}

/// Configuration for [`LanServer`].
#[derive(Debug, Clone)]
pub struct LanServerConfig {
    pub bind_ip: IpAddr,
    pub port: u16,
    pub fallback_to_ephemeral: bool,
    pub max_connections: usize,
    /// Optional explicit LAN address list (intended for deterministic tests).
    pub advertised_addresses_override: Option<Vec<String>>,
}

impl Default for LanServerConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_LAN_PORT,
            fallback_to_ephemeral: true,
            max_connections: DEFAULT_MAX_LAN_CONNECTIONS,
            advertised_addresses_override: None,
        }
    }
}

impl LanServerConfig {
    /// Creates a config binding `0.0.0.0:<port>` with automatic fallback to ephemeral port `0`.
    #[must_use]
    pub fn with_port(port: u16) -> Self {
        Self {
            port,
            ..Self::default()
        }
    }

    /// Creates a loopback-only ephemeral config (`127.0.0.1:0`) suitable for isolated tests.
    #[must_use]
    pub fn loopback_ephemeral() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            fallback_to_ephemeral: false,
            max_connections: DEFAULT_MAX_LAN_CONNECTIONS,
            advertised_addresses_override: None,
        }
    }
}

/// Configures `TCP_NODELAY` and 15-second TCP keepalive on `stream` via safe `socket2::SockRef`.
pub fn configure_tcp_socket(stream: &TcpStream) -> io::Result<()> {
    let sock = SockRef::from(stream);
    sock.set_tcp_nodelay(true)?;
    let keepalive = TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE_INTERVAL)
        .with_interval(TCP_KEEPALIVE_INTERVAL);
    sock.set_tcp_keepalive(&keepalive)?;
    Ok(())
}

/// Enumerates non-loopback LAN WebSocket URLs (`ws://<ip>:<port>/ws`) on this host via `if-addrs`,
/// applying RFC 01 §4.3 filtering, priority ranking, deduplication, and the 6-entry cap.
#[must_use]
pub fn enumerate_lan_addresses(port: u16) -> Vec<String> {
    if port == 0 {
        return Vec::new();
    }
    let interfaces = match if_addrs::get_if_addrs() {
        Ok(list) => list,
        Err(err) => {
            warn!(error = %err, "failed to enumerate network interfaces via if-addrs");
            return Vec::new();
        }
    };
    let pairs: Vec<(String, IpAddr)> = interfaces
        .into_iter()
        .map(|iface| (iface.name, iface.addr.ip()))
        .collect();
    select_lan_addresses(&pairs, port)
}

/// Pure LAN address filter and ranker per RFC 01 §4.3:
/// - excludes IPv6, loopback (`127.0.0.0/8`), link-local (`169.254.0.0/16`), unspecified, broadcast,
///   multicast, documentation addresses, and virtual prefixes (`awdl`, `llw`, `bridge`, `anpi`, `ap`, `vnic`);
/// - ranks `192.168/16 > 10/8 > 172.16/12 > 100.64/10 > other`;
/// - deduplicates IPs and returns at most [`MAX_ADVERTISED_LAN_ADDRESSES`] (`6`) `ws://<ip>:<port>/ws` URLs.
#[must_use]
pub fn select_lan_addresses(interfaces: &[(String, IpAddr)], port: u16) -> Vec<String> {
    if port == 0 {
        return Vec::new();
    }

    let mut candidates: Vec<(u8, [u8; 4], &str, Ipv4Addr)> = Vec::new();
    for (name, ip) in interfaces {
        let IpAddr::V4(v4) = *ip else {
            continue;
        };
        if !is_usable_lan_ipv4(v4) || is_virtual_interface_name(name) {
            continue;
        }
        candidates.push((ipv4_priority_tier(v4), v4.octets(), name.as_str(), v4));
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(b.2))
    });

    let mut seen: HashSet<Ipv4Addr> = HashSet::new();
    let mut urls: Vec<String> = Vec::with_capacity(MAX_ADVERTISED_LAN_ADDRESSES);
    for (_, _, _, v4) in candidates {
        if seen.insert(v4) {
            urls.push(format!("ws://{v4}:{port}{LAN_WS_PATH}"));
            if urls.len() >= MAX_ADVERTISED_LAN_ADDRESSES {
                break;
            }
        }
    }
    urls
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation())
}

fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VIRTUAL_INTERFACE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn ipv4_priority_tier(ip: Ipv4Addr) -> u8 {
    let [a, b, _, _] = ip.octets();
    if a == 192 && b == 168 {
        0
    } else if a == 10 {
        1
    } else if a == 172 && (16..=31).contains(&b) {
        2
    } else if a == 100 && (64..=127).contains(&b) {
        3
    } else {
        4
    }
}

/// Running LAN WebSocket server handle.
pub struct LanServer {
    local_addr: SocketAddr,
    used_port_fallback: bool,
    advertised_override: Option<Vec<String>>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
}

impl LanServer {
    /// Binds the LAN WebSocket TCP listener (falling back to ephemeral port `0` on bind conflict
    /// when configured) and starts accepting connections on `GET /ws`.
    pub async fn bind(
        config: LanServerConfig,
        session_ctx: SessionContext,
    ) -> Result<Self, LanServerError> {
        let requested_addr = SocketAddr::new(config.bind_ip, config.port);
        let (listener, used_port_fallback) = match TcpListener::bind(requested_addr).await {
            Ok(listener) => (listener, false),
            Err(err)
                if config.port != 0
                    && config.fallback_to_ephemeral
                    && is_port_conflict_error(&err) =>
            {
                let fallback_addr = SocketAddr::new(config.bind_ip, 0);
                warn!(
                    requested = %requested_addr,
                    error = %err,
                    "LAN port conflict; falling back to ephemeral port 0"
                );
                let listener = TcpListener::bind(fallback_addr).await.map_err(|source| {
                    LanServerError::Bind {
                        addr: fallback_addr,
                        source,
                    }
                })?;
                (listener, true)
            }
            Err(source) => {
                return Err(LanServerError::Bind {
                    addr: requested_addr,
                    source,
                });
            }
        };

        let local_addr = listener.local_addr().map_err(LanServerError::LocalAddr)?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let max_conns = config.max_connections.max(1);
        let semaphore = Arc::new(Semaphore::new(max_conns));
        let mut parent_shutdown = session_ctx.shutdown_rx.clone();

        info!(
            addr = %local_addr,
            fallback = used_port_fallback,
            "Host LAN WebSocket listener started"
        );

        let accept_task = tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() || *parent_shutdown.borrow() {
                    break;
                }
                let accepted = tokio::select! {
                    biased;
                    () = wait_watch_true(&mut shutdown_rx) => break,
                    () = wait_watch_true(&mut parent_shutdown) => break,
                    res = listener.accept() => res,
                };

                let (stream, peer_addr) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        warn!(error = %err, "LAN accept failed");
                        continue;
                    }
                };

                let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                    debug!(peer = %peer_addr, "rejecting LAN connection: max concurrency reached");
                    drop(stream);
                    continue;
                };

                let ctx = session_ctx.clone();
                let conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    handle_lan_connection(stream, peer_addr, ctx, conn_shutdown).await;
                });
            }
        });

        Ok(Self {
            local_addr,
            used_port_fallback,
            advertised_override: config.advertised_addresses_override,
            shutdown_tx,
            accept_task,
        })
    }

    /// Returns the actual bound socket address.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the actual bound TCP port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Returns `true` if the configured port conflicted and binding fell back to port `0`.
    #[must_use]
    pub const fn used_port_fallback(&self) -> bool {
        self.used_port_fallback
    }

    /// Returns the Host's advertised LAN WebSocket URLs (`ws://<ip>:<port>/ws`).
    #[must_use]
    pub fn lan_addresses(&self) -> Vec<String> {
        if let Some(override_list) = &self.advertised_override {
            return override_list.clone();
        }
        enumerate_lan_addresses(self.local_addr.port())
    }

    /// Signals the accept loop to stop and awaits its termination.
    pub async fn shutdown(self) {
        let _previous = self.shutdown_tx.send_replace(true);
        if let Err(err) = self.accept_task.await {
            warn!(error = %err, "LAN accept task exited abnormally");
        }
    }
}

fn is_port_conflict_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
    )
}

async fn handle_lan_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    session_ctx: SessionContext,
    mut local_shutdown: watch::Receiver<bool>,
) {
    let mut parent_shutdown = session_ctx.shutdown_rx.clone();
    if *local_shutdown.borrow() || *parent_shutdown.borrow() {
        return;
    }

    if let Err(err) = configure_tcp_socket(&stream) {
        warn!(peer = %peer_addr, error = %err, "failed to configure LAN TCP nodelay/keepalive");
    }

    let ws_config = WebSocketConfig::default()
        .accept_unmasked_frames(false)
        .max_frame_size(Some(MAX_NOISE_CIPHERTEXT_BYTES))
        .max_message_size(Some(MAX_NOISE_CIPHERTEXT_BYTES));

    #[allow(clippy::result_large_err)] // Required by tungstenite's `Callback` trait signature.
    let path_guard = |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
        if request.uri().path() != LAN_WS_PATH || request.uri().query().is_some() {
            let mut err_resp = ErrorResponse::new(Some("not found".to_owned()));
            *err_resp.status_mut() = StatusCode::NOT_FOUND;
            return Err(err_resp);
        }
        Ok(response)
    };

    let ws_stream = match timeout(
        LAN_WS_UPGRADE_TIMEOUT,
        accept_hdr_async_with_config(stream, path_guard, Some(ws_config)),
    )
    .await
    {
        Ok(Ok(ws)) => ws,
        Ok(Err(err)) => {
            debug!(peer = %peer_addr, error = %err, "LAN WebSocket handshake rejected");
            return;
        }
        Err(_) => {
            debug!(peer = %peer_addr, "LAN WebSocket handshake timed out");
            return;
        }
    };

    let (mut ws_sink, mut ws_rx) = ws_stream.split();
    let (inbound_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(64);
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<SessionWireOut>(64);
    let (pong_tx, mut pong_rx) = mpsc::channel::<Bytes>(8);
    let (abort_close_tx, mut abort_close_rx) = oneshot::channel::<CloseFrame>();

    let mut pong_open = true;
    let writer_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                res = &mut abort_close_rx => {
                    if let Ok(frame) = res {
                        send_lan_close(&mut ws_sink, frame).await;
                    }
                    return;
                }
                maybe_pong = pong_rx.recv(), if pong_open => {
                    match maybe_pong {
                        Some(payload) => {
                            if timeout(LAN_WS_WRITE_TIMEOUT, ws_sink.send(Message::Pong(payload)))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        None => {
                            pong_open = false;
                        }
                    }
                }
                cmd = outbound_rx.recv() => {
                    match cmd {
                        Some(SessionWireOut::Frame(bytes)) => {
                            let send_res = timeout(
                                LAN_WS_WRITE_TIMEOUT,
                                ws_sink.send(Message::Binary(bytes.into())),
                            ).await;
                            if !matches!(send_res, Ok(Ok(()))) {
                                return;
                            }
                        }
                        Some(SessionWireOut::Close) | None => {
                            send_lan_close(
                                &mut ws_sink,
                                CloseFrame {
                                    code: CloseCode::Normal,
                                    reason: "session closed".into(),
                                },
                            ).await;
                            return;
                        }
                    }
                }
            }
        }
    });

    let link = BinarySessionLink::new(TransportChannel::Lan, inbound_rx, outbound_tx);
    let session_handle = tokio::spawn(async move {
        if let Err(err) = run_responder_session(link, session_ctx).await {
            debug!(peer = %peer_addr, error = %err, "LAN session terminated");
        }
    });

    let mut abort_close_tx = Some(abort_close_tx);

    loop {
        if *local_shutdown.borrow() || *parent_shutdown.borrow() {
            send_abort_close(&mut abort_close_tx, CloseCode::Away, "host shutting down");
            break;
        }
        let next = tokio::select! {
            biased;
            () = wait_watch_true(&mut local_shutdown) => {
                send_abort_close(&mut abort_close_tx, CloseCode::Away, "host shutting down");
                break;
            }
            () = wait_watch_true(&mut parent_shutdown) => {
                send_abort_close(&mut abort_close_tx, CloseCode::Away, "host shutting down");
                break;
            }
            () = inbound_tx.closed() => break,
            item = ws_rx.next() => item,
        };

        match next {
            Some(Ok(Message::Binary(data))) => {
                if validate_peer_binary_frame(&data).is_err() {
                    debug!(peer = %peer_addr, len = data.len(), "closing LAN WS on invalid binary size");
                    send_abort_close(
                        &mut abort_close_tx,
                        CloseCode::Size,
                        "invalid Noise binary frame size",
                    );
                    break;
                }
                if inbound_tx.send(data.to_vec()).await.is_err() {
                    break;
                }
            }
            Some(Ok(Message::Text(_))) => {
                debug!(peer = %peer_addr, "closing LAN WS: text frames are forbidden");
                send_abort_close(
                    &mut abort_close_tx,
                    CloseCode::Unsupported,
                    "text frames are not accepted",
                );
                break;
            }
            Some(Ok(Message::Ping(payload))) => {
                if pong_tx.try_send(payload).is_err() {
                    debug!(peer = %peer_addr, "pong queue full on LAN WS");
                }
            }
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Frame(_))) => {}
            Some(Ok(Message::Close(_))) | None => break,
            Some(Err(err)) => {
                debug!(peer = %peer_addr, error = %err, "LAN WebSocket read error");
                send_abort_close(&mut abort_close_tx, CloseCode::Protocol, "protocol error");
                break;
            }
        }
    }

    drop(inbound_tx);
    drop(pong_tx);
    if let Err(err) = session_handle.await {
        warn!(peer = %peer_addr, error = %err, "LAN session task exited abnormally");
    }
    if let Err(err) = writer_handle.await {
        warn!(peer = %peer_addr, error = %err, "LAN writer task exited abnormally");
    }
}

fn send_abort_close(
    abort_tx: &mut Option<oneshot::Sender<CloseFrame>>,
    code: CloseCode,
    reason: &'static str,
) {
    if let Some(tx) = abort_tx.take()
        && tx
            .send(CloseFrame {
                code,
                reason: reason.into(),
            })
            .is_err()
    {
        debug!("LAN writer task already terminated before abort close");
    }
}

async fn send_lan_close(
    ws_sink: &mut futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<TcpStream>,
        Message,
    >,
    frame: CloseFrame,
) {
    if timeout(
        Duration::from_millis(200),
        ws_sink.send(Message::Close(Some(frame))),
    )
    .await
    .is_err()
    {
        debug!("timed out delivering LAN WS close frame");
    }
}
