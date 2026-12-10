//! 8-digit DM Pairing engine for unknown external IM senders.
//!
//! When an external IM connector (Telegram / Feishu / Slack / Discord / MCP Channel) receives a
//! direct message from a sender not yet in `allowed_senders`, Pigcode NEVER starts an Agent run.
//! Instead it generates a time-limited 8-character code (alphabet `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`,
//! excluding `0/O/1/I`, 1-hour TTL, max 3 pending per connector, 5-failure 1-hour lockout),
//! surfaces the request in Desktop & Mobile, and sends a minimal pairing prompt back to the DM.

use pigcode_protocol::{
    BotConnectorPairingListParams, BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, HostEvent, InitiatorKind,
};

use crate::storage::NewBotAuditEvent;

use super::super::BotError;
use super::super::service::BotService;

/// Formats the short, secret-free reply sent to an unknown DM sender when a pairing code is issued.
#[must_use]
pub fn format_pairing_reply_message(code: &str, bot_name: &str) -> String {
    format!(
        "【Pigcode 安全配对】您尚未加入「{bot_name}」的授权发件人列表。\n\
         配对码：{code}（1 小时内有效）\n\
         请在 Pigcode 桌面端或手机端中批准该配对码后重试。"
    )
}

impl BotService {
    /// Lists pending (or historical) 8-digit DM pairing requests across Bots or for a specific
    /// Bot / connector.
    pub async fn list_bot_connector_pairings(
        &self,
        params: BotConnectorPairingListParams,
    ) -> Result<BotConnectorPairingListResult, BotError> {
        if let Some(ref bot_id) = params.bot_id
            && self.storage().get_bot(bot_id).await?.is_none()
        {
            return Err(BotError::NotFound(format!("bot `{}` not found", bot_id.0)));
        }
        let requests = self
            .storage()
            .list_bot_connector_pairings(
                &self.host_id(),
                params.bot_id,
                params.connector_id,
                params.only_pending,
            )
            .await?;
        Ok(BotConnectorPairingListResult { requests })
    }

    /// Approves or rejects a pending 8-digit DM pairing code.
    ///
    /// On approval, atomically appends the sender's immutable platform ID into the connector's
    /// `allowed_senders`, broadcasts `BotConnectorPairingChanged` + `BotConnectorChanged`, and
    /// writes a Bot audit entry.
    pub async fn resolve_bot_connector_pairing(
        &self,
        params: BotConnectorPairingResolveParams,
    ) -> Result<BotConnectorPairingResolveResult, BotError> {
        let trimmed = params.code.trim();
        if trimmed.is_empty() || trimmed.len() > 16 {
            return Err(BotError::InvalidInput(
                "pairing code must be a non-empty 8-character code".into(),
            ));
        }
        let resolved = self
            .storage()
            .resolve_bot_connector_pairing(&self.host_id(), trimmed.to_owned(), params.approve)
            .await?;

        if let Err(err) = self
            .storage()
            .append_bot_audit_event(NewBotAuditEvent {
                bot_id: resolved.bot_id.clone(),
                run_id: None,
                initiator_kind: InitiatorKind::Person,
                initiator_ref: Some(format!("connector:{}", resolved.connector_id.0)),
                tool_name: "bot.connector.pairingResolve".into(),
                target_summary: Some(format!(
                    "{} ({})",
                    resolved.request.connector_name, resolved.request.sender_label
                )),
                decision: if params.approve {
                    "allow".into()
                } else {
                    "deny".into()
                },
                reason: Some(if params.approve {
                    format!(
                        "owner approved DM pairing code {} for sender {}",
                        resolved.request.code, resolved.request.sender_id
                    )
                } else {
                    format!(
                        "owner rejected DM pairing code {} for sender {}",
                        resolved.request.code, resolved.request.sender_id
                    )
                }),
                created_at: None,
            })
            .await
        {
            tracing::warn!(%err, "failed to append connector pairing audit event");
        }

        self.broadcast_event(HostEvent::BotConnectorPairingChanged {
            request: resolved.request.clone(),
        });
        self.emit_connector_refresh(&resolved.bot_id, &resolved.connector_id)
            .await;

        Ok(BotConnectorPairingResolveResult {
            request: resolved.request,
        })
    }
}
