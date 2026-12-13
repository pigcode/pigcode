//! Check historical ownership separately from the adapter registry. Removing
//! credentials must not allow a new account to inherit earlier conversations.
use super::*;
use pigcode_protocol::methods::AgentInstanceReferences;

#[derive(Default)]
pub(super) struct References(BTreeMap<String, AgentInstanceReferences>);

impl References {
    pub async fn load(inner: &DesktopRpcInner) -> Result<Self, RpcError> {
        let data = inner
            .deps
            .storage
            .agent_references()
            .await
            .map_err(map_storage_error)?;
        Ok(Self(data))
    }

    pub fn with_settings(mut self, inner: &DesktopRpcInner) -> Result<Self, RpcError> {
        let defaults = load_agent_defaults(inner)?;
        if let Some(selection) = defaults.default_selection {
            self.get(&selection.instance_id).global_default = true;
        }
        if let Some(selection) = defaults.fallback_selection {
            self.get(&selection.instance_id).fallback = true;
        }
        for selection in defaults.project_overrides.values() {
            self.get(&selection.instance_id).project_defaults += 1;
        }
        for role in load_subagent_profiles(inner)? {
            if let Some(id) = role
                .target_instance_id
                .as_deref()
                .or(role.target_agent_id.as_deref())
            {
                self.get(id).subagents += 1;
            }
        }
        Ok(self)
    }

    fn get(&mut self, id: &str) -> &mut AgentInstanceReferences {
        self.0
            .entry(id.to_owned())
            .or_insert_with(|| AgentInstanceReferences {
                instance_id: id.to_owned(),
                ..Default::default()
            })
    }

    pub fn into_list(self) -> Vec<AgentInstanceReferences> {
        self.0.into_values().collect()
    }

    pub fn guard_removal(&self, id: &str) -> Result<(), RpcError> {
        if self
            .0
            .get(id)
            .is_some_and(AgentInstanceReferences::has_active_bindings)
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "请先更换引用此实例的默认选择、Bot、定时任务或子代理",
            ));
        }
        Ok(())
    }

    pub fn guard_new_id(&self, id: &str) -> Result<(), RpcError> {
        if DefaultAgentSlot::ALL
            .iter()
            .any(|slot| slot.id != id && slot.id.eq_ignore_ascii_case(id))
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "实例 ID 与内置实例大小写冲突",
            ));
        }
        if self.0.keys().any(|other| other.eq_ignore_ascii_case(id)) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("实例 ID「{id}」仍被历史会话或设置引用，请换一个 ID"),
            ));
        }
        Ok(())
    }
}
