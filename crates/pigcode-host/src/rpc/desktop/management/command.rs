//! Command receipts live in SQLite, while Agent settings use an atomic JSON rename.
//! Keep the last few acknowledgements in that same rename to close the crash window.
use super::{DesktopRpcInner, RpcResult, encode_result, map_storage_error};
use crate::{
    settings::{SettingsDocument, SettingsError},
    storage::ReceiptLookup,
};
use pigcode_protocol::{
    domain::CommandId,
    methods::AgentMutationResult,
    rpc::{ErrorCode, RpcError},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEY: &str = "agents.recentCommands";
const LIMIT: usize = 128;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Commit {
    command_id: CommandId,
    fingerprint: String,
    pub result: AgentMutationResult,
}

impl Commit {
    pub fn include(&self, doc: &mut SettingsDocument) -> Result<(), SettingsError> {
        let mut records = doc.get_typed::<Vec<Self>>(KEY)?.unwrap_or_default();
        let excess = (records.len() + 1).saturating_sub(LIMIT);
        records.drain(..excess);
        records.push(self.clone());
        doc.set_typed(KEY, &records)
    }
}

/// The callback is synchronous so the document write never straddles a network
/// request. It must include the supplied acknowledgement in its settings update.
pub(super) async fn commit(
    inner: &DesktopRpcInner,
    method: &str,
    id: CommandId,
    payload: &Value,
    instance_id: String,
    apply: impl FnOnce(&mut Commit) -> Result<(), RpcError>,
) -> RpcResult {
    if id.0.trim().is_empty() || id.0.len() > 128 {
        return Err(RpcError::new(ErrorCode::InvalidParams, "无效的命令 ID"));
    }
    let _guard = inner.lock_command_id(&id).await;
    let bytes = zeroize::Zeroizing::new(
        serde_json::to_vec(payload)
            .map_err(|_| RpcError::new(ErrorCode::InvalidParams, "无法读取配置"))?,
    );
    let fingerprint = inner.deps.secret_store.command_fingerprint(method, &bytes);
    if let ReceiptLookup::Replayed(receipt) = inner
        .deps
        .storage
        .check_command_receipt(id.clone(), Some(fingerprint.clone()))
        .await
        .map_err(map_storage_error)?
    {
        return Ok(receipt.result);
    }
    let mut cmd = Commit {
        command_id: id.clone(),
        fingerprint: fingerprint.clone(),
        result: AgentMutationResult {
            instance_id,
            visible: true,
        },
    };
    let previous = inner
        .deps
        .settings_store
        .load()
        .and_then(|outcome| outcome.document.get_typed::<Vec<Commit>>(KEY))
        .map_err(|e| RpcError::new(ErrorCode::InternalError, e.to_string()))?
        .unwrap_or_default()
        .into_iter()
        .find(|rec| rec.command_id == id);
    if let Some(saved) = previous {
        if saved.fingerprint != fingerprint {
            return Err(RpcError::new(
                ErrorCode::CommandIdConflict,
                "同一命令不能使用不同的参数",
            ));
        }
        cmd = saved;
    } else {
        apply(&mut cmd)?;
    }
    let reply = encode_result(&cmd.result)?;
    inner.emit_host_event(pigcode_protocol::domain::HostEvent::CapabilitiesChanged {
        kind: pigcode_protocol::domain::CapabilityChangeKind::Agents,
        project_id: None,
    });
    if let Err(err) = inner
        .deps
        .storage
        .record_command_receipt(id, Some(fingerprint), reply.clone())
        .await
    {
        // The settings commit is authoritative. Returning failure here would
        // cause a user to retry a successfully committed change with a new ID.
        tracing::warn!(error=%err,"agent command committed with settings receipt only");
    }
    Ok(reply)
}
