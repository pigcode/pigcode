//! Dedicated loopback HTTP inbound webhook server for Pigcode Bots (`bots/webhook_server.rs`).
//!
//! Hardened HTTP ingress:
//! - Binds on `127.0.0.1:0` (or `PIGCODE_BOT_WEBHOOK_PORT` when set) without modifying `mcp_bridge.rs`.
//! - Bounded concurrent connections (`Semaphore` max 64), 10s `header_read_timeout`, 15s body read
//!   timeout, and 256 KiB payload cap (mitigating slowloris / memory exhaustion).
//! - Rejects duplicate security-sensitive auth/signature headers with HTTP 400.
//! - Passes **raw body bytes** directly into [`BotService::dispatch_connector_inbound_bytes`] so
//!   HMAC verification runs over exact wire bytes BEFORE UTF-8 decoding.
//! - Runs startup connector URL sealing, 7-day ledger pruning, crash recovery, and starts
//!   [`ConnectorManager`] outbound/MCP driver supervisors on startup (and stops them cleanly on
//!   `shutdown()`).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use pigcode_protocol::BotConnectorEventStatus;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tracing::{debug, info};

use super::BotError;
use super::service::BotService;

const MAX_WEBHOOK_HTTP_BODY_BYTES: usize = 256 * 1024;
const MAX_WEBHOOK_CONCURRENT_CONNS: usize = 64;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(15);

const SINGLETON_AUTH_HEADERS: &[&str] = &[
    "x-pigcode-signature-256",
    "x-hub-signature-256",
    "x-pigcode-timestamp",
    "x-telegram-bot-api-secret-token",
    "x-slack-signature",
    "x-slack-request-timestamp",
    "x-lark-signature",
    "x-lark-request-timestamp",
    "x-lark-request-nonce",
    "authorization",
];

/// Running loopback HTTP server forwarding inbound webhooks to [`BotService`] and supervising
/// outbound/MCP channel drivers on startup/shutdown.
pub struct BotWebhookServer {
    addr: SocketAddr,
    bot_service: BotService,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl BotWebhookServer {
    /// Starts the Bot inbound webhook server on `127.0.0.1:<port>` (`0` selects an ephemeral port)
    /// and reconciles all enabled Tier-1 outbound & Tier-2 MCP channel drivers.
    pub async fn start(bot_service: BotService, port: u16) -> Result<Self, std::io::Error> {
        // Seal any legacy plaintext `outbound_url` columns & prune expired >7d dedupe rows.
        bot_service.run_connector_startup_maintenance().await;

        // Scrub any legacy unmasked webhook URLs from pre-existing `connector-outbound` approval
        // cards on startup so upgraded profiles never retain raw webhook credentials in SQLite.
        match bot_service
            .storage()
            .scrub_legacy_connector_item_urls()
            .await
        {
            Ok(0) => {}
            Ok(scrubbed) => info!(
                scrubbed,
                "scrubbed legacy unmasked webhook URLs from persisted connector approval cards"
            ),
            Err(err) => tracing::warn!(
                %err,
                "failed to scrub legacy connector approval item URLs on startup"
            ),
        }

        // Release any orphaned pre-dispatch inbound dedup claims left behind by a previous Host
        // crash (pre-`create_run` or legacy unprompted rows), while keeping rows with durable
        // `replay_prompt` intact for automatic startup replay below.
        match bot_service
            .storage()
            .recover_orphaned_bot_connector_claims()
            .await
        {
            Ok(0) => {}
            Ok(count) => info!(
                recovered = count,
                "released orphaned pre-dispatch bot connector dedup claims on startup"
            ),
            Err(err) => tracing::warn!(
                %err,
                "failed to recover orphaned bot connector dedup claims on startup"
            ),
        }

        match bot_service
            .storage()
            .recover_orphaned_bot_connector_deliveries()
            .await
        {
            Ok((0, 0)) => {}
            Ok((finalized, reparked)) => {
                info!(
                    finalized,
                    reparked, "recovered in-flight bot connector outbound deliveries on startup"
                );
            }
            Err(err) => tracing::warn!(
                %err,
                "failed to recover orphaned bot connector outbound deliveries on startup"
            ),
        }

        match bot_service
            .storage()
            .recover_ambiguous_bot_connector_inbounds()
            .await
        {
            Ok(items) if items.is_empty() => {}
            Ok(items) => {
                let host_id = bot_service.host_id();
                let mut touched_bots = std::collections::BTreeSet::new();
                info!(
                    parked = items.len(),
                    "parked ambiguous in-flight bot connector inbound messages as NeedsYou review items on startup"
                );
                for rec in items {
                    touched_bots.insert(rec.bot_id.clone());
                    bot_service.broadcast_event(pigcode_protocol::HostEvent::BotItemChanged {
                        item: rec.into_summary(host_id.clone()),
                    });
                }
                for bid in touched_bots {
                    bot_service.emit_bot_changed(&bid).await;
                }
            }
            Err(err) => tracing::warn!(
                %err,
                "failed to recover ambiguous bot connector inbound messages on startup"
            ),
        }

        // Start outbound IM & MCP Push Channel drivers alongside startup outbox/replay drain.
        let drain_svc = bot_service.clone();
        drop(tokio::spawn(async move {
            drain_svc.connector_manager().start_all(&drain_svc).await;
            if let Err(err) = drain_svc.drain_item_outbox(32).await {
                tracing::warn!(
                    %err,
                    "startup drain_item_outbox after connector recovery failed"
                );
            }
            match drain_svc.resume_interrupted_connector_inbounds().await {
                Ok(0) => {}
                Ok(resumed) => info!(
                    resumed,
                    "automatically replayed interrupted pre-adapter connector inbound messages on startup"
                ),
                Err(err) => tracing::warn!(
                    %err,
                    "startup resume_interrupted_connector_inbounds failed"
                ),
            }
        }));

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let conn_semaphore = Arc::new(Semaphore::new(MAX_WEBHOOK_CONCURRENT_CONNS));

        info!(%addr, "Bot inbound webhook HTTP server listening");

        let svc_for_task = bot_service.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let Ok(permit) = Arc::clone(&conn_semaphore).try_acquire_owned() else {
                                    debug!("bot webhook HTTP server connection cap reached; dropping socket");
                                    drop(stream);
                                    continue;
                                };
                                let svc = svc_for_task.clone();
                                drop(tokio::spawn(async move {
                                    let _permit = permit;
                                    let io = TokioIo::new(stream);
                                    let service = service_fn(move |req| {
                                        handle_webhook_http_request(req, svc.clone())
                                    });
                                    let mut builder = hyper::server::conn::http1::Builder::new();
                                    builder.timer(hyper_util::rt::TokioTimer::new());
                                    builder.header_read_timeout(HEADER_READ_TIMEOUT);
                                    if let Err(err) = builder
                                        .serve_connection(io, service)
                                        .await
                                    {
                                        debug!(%err, "bot webhook HTTP connection ended");
                                    }
                                }));
                            }
                            Err(err) => {
                                debug!(%err, "bot webhook listener accept error");
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            addr,
            bot_service,
            shutdown_tx,
            task: Some(task),
        })
    }

    /// Returns the bound loopback socket address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the base HTTP URL (e.g. `http://127.0.0.1:49152`).
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Signals graceful shutdown, stops all outbound/MCP drivers, and awaits listener exit.
    pub async fn shutdown(mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
        self.bot_service
            .connector_manager()
            .shutdown(Some(&self.bot_service))
            .await;
        if let Some(task) = self.task.take()
            && let Err(err) = task.await
        {
            debug!(%err, "bot webhook server task join error during shutdown");
        }
    }
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("static webhook json response")
}

async fn handle_webhook_http_request(
    req: Request<Incoming>,
    bot_service: BotService,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    if method == Method::GET && path == "/healthz" {
        return Ok(json_response(StatusCode::OK, json!({ "ok": true })));
    }

    let Some(route_token) = path
        .strip_prefix("/webhooks/")
        .filter(|tok| !tok.is_empty() && !tok.contains('/'))
    else {
        return Ok(json_response(
            StatusCode::NOT_FOUND,
            json!({ "error": "not_found" }),
        ));
    };

    if method != Method::POST {
        return Ok(json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "method_not_allowed" }),
        ));
    }

    // Collect headers while rejecting duplicate security-sensitive auth/signature headers.
    let mut headers = BTreeMap::new();
    for (k, v) in req.headers() {
        let key_lower = k.as_str().to_ascii_lowercase();
        if SINGLETON_AUTH_HEADERS.contains(&key_lower.as_str()) && headers.contains_key(&key_lower)
        {
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                json!({ "error": "duplicate_security_header", "header": key_lower }),
            ));
        }
        if let Ok(val) = v.to_str() {
            headers.insert(key_lower, val.to_owned());
        }
    }

    let body_bytes = match timeout(
        BODY_READ_TIMEOUT,
        Limited::new(req.into_body(), MAX_WEBHOOK_HTTP_BODY_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(collected)) => collected.to_bytes().to_vec(),
        Ok(Err(_)) => {
            return Ok(json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({ "error": "payload_too_large" }),
            ));
        }
        Err(_) => {
            return Ok(json_response(
                StatusCode::REQUEST_TIMEOUT,
                json!({ "error": "request_timeout" }),
            ));
        }
    };

    match bot_service
        .dispatch_connector_inbound_bytes(route_token.to_owned(), headers, body_bytes)
        .await
    {
        Ok(res) => {
            if let Some(challenge) = res.challenge {
                return Ok(json_response(
                    StatusCode::OK,
                    json!({ "challenge": challenge }),
                ));
            }
            let status = match res.status {
                BotConnectorEventStatus::Accepted
                | BotConnectorEventStatus::SkippedDuplicate
                | BotConnectorEventStatus::Delivered => StatusCode::OK,
                BotConnectorEventStatus::RejectedSignature => StatusCode::UNAUTHORIZED,
                BotConnectorEventStatus::RejectedSender => StatusCode::FORBIDDEN,
                BotConnectorEventStatus::SkippedEstop => StatusCode::SERVICE_UNAVAILABLE,
                BotConnectorEventStatus::SkippedPaused => StatusCode::CONFLICT,
                BotConnectorEventStatus::ParkedNeedsYou => StatusCode::ACCEPTED,
                BotConnectorEventStatus::Failed => StatusCode::BAD_REQUEST,
            };
            Ok(json_response(
                status,
                json!({
                    "status": res.status,
                    "message": res.message,
                    "threadId": res.thread_id,
                    "runId": res.run_id,
                }),
            ))
        }
        Err(BotError::NotFound(msg)) => Ok(json_response(
            StatusCode::NOT_FOUND,
            json!({ "error": msg }),
        )),
        Err(BotError::Conflict(msg)) => {
            Ok(json_response(StatusCode::CONFLICT, json!({ "error": msg })))
        }
        Err(BotError::RetryLater(msg)) => {
            let mut resp = json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "error": "retry_later", "message": msg }),
            );
            resp.headers_mut().insert(
                hyper::header::RETRY_AFTER,
                hyper::header::HeaderValue::from_static("1"),
            );
            Ok(resp)
        }
        Err(BotError::EstopEngaged(reason)) => Ok(json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "estop_engaged", "reason": reason }),
        )),
        Err(BotError::InvalidInput(msg)) => Ok(json_response(
            StatusCode::BAD_REQUEST,
            json!({ "error": msg }),
        )),
        Err(err) => Ok(json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": err.to_string() }),
        )),
    }
}
