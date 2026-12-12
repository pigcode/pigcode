//! Host-local ACP preparation. A prepared handle names a verified installation,
//! never a client-supplied path. Only an explicit create registers an instance.
use super::*;
use crate::rpc::desktop::capabilities::map_acp_registry_error;
use pigcode_protocol::methods::{AcpRegistryPrepareParams, AcpRegistryPrepareResult};
use std::{collections::HashMap, sync::Mutex};

const VALID_FOR: Duration = Duration::from_secs(15 * 60);
const MAX_PREPARED: usize = 48;

#[derive(Default)]
pub(crate) struct PreparedCatalog {
    pub(crate) installing: tokio::sync::Mutex<()>,
    entries: Mutex<HashMap<String, (Instant, InstalledRegistryAgent)>>,
}

impl PreparedCatalog {
    fn live(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, InstalledRegistryAgent)>> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, (created, _)| created.elapsed() < VALID_FOR);
        guard
    }

    pub(super) fn commit<T>(
        &self,
        id: &str,
        save: impl FnOnce(&InstalledRegistryAgent) -> Result<T, RpcError>,
    ) -> Result<T, RpcError> {
        let mut entries = self.live();
        let (_, installation) = entries.get(id).ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                "准备结果已失效，请重新选择目录中的 Agent",
            )
        })?;
        if installation.install_dir.is_some() && !installation.command.is_file() {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "目录运行时已移除，请重新准备",
            ));
        }
        let result = save(installation)?;
        entries.remove(id);
        Ok(result)
    }
}

pub(crate) async fn prepare(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AcpRegistryPrepareParams = decode_required_params(params)?;
    let id = parsed.registry_id.trim();
    if id.is_empty() {
        return Err(catalog::invalid("请输入目录 ID"));
    }
    if !inner.deps.scheduler.registry().contains(ACP_ADAPTER_ID) {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            "此主机不支持 ACP",
        ));
    }
    if let Some(driver) =
        catalog::supported_drivers(inner).find(|d| d.registry_aliases.contains(&id))
    {
        return Err(catalog::invalid(format!(
            "请通过内置的 {} 添加",
            driver.label
        )));
    }
    let prepared = &inner.prepared_agents;
    let _permit = prepared.installing.lock().await;
    if load_installed_registry_infos(inner)?
        .iter()
        .any(|row| row.registry_id == id)
    {
        return Err(RpcError::new(ErrorCode::Conflict, "这个目录项目已添加"));
    }
    {
        let entries = prepared.live();
        if let Some((key, (_, item))) = entries.iter().find(|(_, (_, a))| {
            a.registry_id == id && (a.install_dir.is_none() || a.command.is_file())
        }) {
            return response(key, item);
        }
    }
    let installed = inner
        .deps
        .acp_registry
        .install(id)
        .await
        .map_err(map_acp_registry_error)?;
    let token = Uuid::new_v4().to_string();
    let result = response(&token, &installed)?;
    let mut entries = prepared.live();
    if entries.len() >= MAX_PREPARED
        && let Some(oldest) = entries
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(key, _)| key.clone())
    {
        entries.remove(&oldest);
    }
    entries.insert(token, (Instant::now(), installed));
    Ok(result)
}

fn response(key: &str, item: &InstalledRegistryAgent) -> RpcResult {
    encode_result(&AcpRegistryPrepareResult {
        prepared_id: key.to_owned(),
        registry_id: item.registry_id.clone(),
        name: item.name.clone(),
        version: item.version.clone(),
        distribution_kind: item.distribution_kind,
    })
}
