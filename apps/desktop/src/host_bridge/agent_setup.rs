//! Typed host-scoped operations for the Agent dialog. Only a real MethodNotFound
//! selects compatibility mode. Transport errors must leave the draft untouched.
use super::*;
use pigcode_protocol::{methods::AgentCatalogResult, rpc::ErrorCode};

#[derive(Default)]
pub(super) struct AgentRefreshGenerations(std::sync::Mutex<HashMap<HostId, Arc<AtomicU64>>>);
impl AgentRefreshGenerations {
    pub(super) fn for_host(&self, id: &HostId) -> Arc<AtomicU64> {
        let mut counters = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(counters.entry(id.clone()).or_default())
    }
}

async fn catalog(target: RpcTarget) -> Result<Option<AgentCatalogResult>, String> {
    let method = desktop_only::AGENT_CATALOG;
    let raw = match target {
        RpcTarget::Local(rpc) => {
            let req = RpcRequest::new(Uuid::new_v4().to_string(), method, None);
            match rpc.dispatch_local(req).await {
                RpcMessage::Success(ok) => ok.result,
                RpcMessage::Failure(e) if e.error.code == ErrorCode::MethodNotFound => {
                    return Ok(None);
                }
                RpcMessage::Failure(e) => return Err(e.error.message),
                _ => return Err("主机返回了无效的目录响应".into()),
            }
        }
        RpcTarget::Remote(remote) => match remote.call_raw(method, None).await {
            Ok(v) => v,
            Err(pigcode_client::RemoteClientError::Rpc {
                code: ErrorCode::MethodNotFound,
                ..
            }) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        },
    };
    serde_json::from_value(raw)
        .map(Some)
        .map_err(|e| e.to_string())
}

pub(super) fn fetch(ctx: &BridgeContext, host_id: HostId, request_id: Uuid) {
    let target = resolve_rpc_target(ctx, &host_id);
    let emitter = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = match target {
            Ok(t) => catalog(t).await,
            Err(e) => Err(e),
        };
        emitter.send(BridgeEvent::AgentCatalogLoaded {
            host_id,
            request_id,
            result,
        });
    }));
}

pub(super) fn prepare(ctx: &BridgeContext, host_id: HostId, request_id: Uuid, registry_id: String) {
    let target = resolve_rpc_target(ctx, &host_id);
    let emitter = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let target = target?;
            let params = pigcode_protocol::methods::AcpRegistryPrepareParams { registry_id };
            match target {
                RpcTarget::Remote(remote) => {
                    let value = serde_json::to_value(params).map_err(|e| e.to_string())?;
                    let raw = remote
                        .call_raw_with_timeout(
                            desktop_only::ACP_REGISTRY_PREPARE,
                            Some(value),
                            std::time::Duration::from_secs(200),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    serde_json::from_value(raw).map_err(|e| e.to_string())
                }
                _ => {
                    target
                        .call_typed(desktop_only::ACP_REGISTRY_PREPARE, Some(&params))
                        .await
                }
            }
        }
        .await;
        emitter.send(BridgeEvent::AcpRegistryPrepared {
            host_id,
            request_id,
            result,
        });
    }));
}
