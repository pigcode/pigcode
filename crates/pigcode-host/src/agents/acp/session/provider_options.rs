//! Kiro V3 uses "mode" to select an agent, not a permission policy. fx
//! changes its model options when the provider changes. For both drivers,
//! require an acknowledged policy before accepting the first prompt.
use super::*;

/// A Kiro "always" decision writes a persistent rule. Pigcode's session
/// grant is temporary, so forward one-shot choices only and remember the
/// grant locally. fx Auto has already screened requests before forwarding.
pub(super) fn approval_scope(
    kind: Option<&str>,
    mut request: InboundRequest,
    mut policy: ExecutionPolicySnapshot,
) -> (InboundRequest, ExecutionPolicySnapshot) {
    if request.method == "session/request_permission" {
        if kind == Some("kiro")
            && let Some(options) = request
                .params
                .get_mut("options")
                .and_then(Value::as_array_mut)
        {
            options.retain(|opt| {
                !matches!(opt["kind"].as_str(), Some("allow_always" | "reject_always"))
            });
        }
        if matches!(kind, Some("kiro" | "fx"))
            && policy.permission_mode != PermissionMode::FullAccess
        {
            policy.permission_mode = PermissionMode::ApprovalRequired;
        }
    }
    (request, policy)
}

fn config_error(message: impl Into<String>) -> AgentError {
    AgentError::InvalidConfig {
        message: message.into(),
    }
}

fn advertised(options: &[AcpConfigOption], id: &str, value: &str) -> bool {
    options
        .iter()
        .find(|field| field.id == id)
        .is_some_and(|field| field.options.iter().any(|item| item.value == value))
}

impl AcpSession {
    pub(super) async fn apply_provider_policy(
        &self,
        kind: &str,
        policy: &ExecutionPolicySnapshot,
        deadline: Option<Instant>,
    ) -> Result<(), AgentError> {
        let (mut options, previous) = {
            let state = self
                .router
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.config_options.clone(), state.applied_policy.clone())
        };
        if previous.as_ref() == Some(policy) {
            return Ok(());
        }
        let supervised = policy.plan_mode || policy.enforce_host_approval_hooks;
        let full = !supervised && policy.permission_mode == PermissionMode::FullAccess;
        let (field, mode, effort_field) = if kind == "kiro" {
            ("autopilot", if full { "on" } else { "off" }, "effortLevel")
        } else {
            let mode = if full {
                "full-access"
            } else if !supervised && policy.permission_mode == PermissionMode::Auto {
                if advertised(&options, "mode", "auto") {
                    "auto"
                } else {
                    "code"
                }
            } else {
                "ask"
            };
            ("mode", mode, "effort")
        };
        // fx 0.0.13 may report "ask" until activated while still applying its
        // saved mode. Force the first write, even when currentValue matches.
        let force = kind == "fx" && previous.is_none();
        self.set_provider_option(&mut options, field, mode, force, deadline)
            .await?;
        let mut model = policy
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && *v != "default");
        if kind == "fx"
            && let Some((provider, local_id)) = model.and_then(|v| v.split_once(':'))
        {
            if !advertised(&options, "provider", provider) || local_id.is_empty() {
                return Err(config_error("所选 fx 后端不可用，请检查登录后重新探测"));
            }
            self.set_provider_option(&mut options, "provider", provider, false, deadline)
                .await?;
            model = Some(local_id);
        }
        if let Some(model) = model {
            self.set_provider_option(&mut options, "model", model, false, deadline)
                .await?;
        }
        if let Some(effort) = normalize_effort_value(policy.effort.as_deref()) {
            self.set_provider_option(&mut options, effort_field, &effort, false, deadline)
                .await?;
        } else if previous.as_ref().is_some_and(|p| p.effort.is_some())
            && advertised(&options, effort_field, "medium")
        {
            self.set_provider_option(&mut options, effort_field, "medium", false, deadline)
                .await?;
        }
        if !options
            .iter()
            .any(|o| o.id == field && o.current_value.as_deref() == Some(mode))
        {
            return Err(config_error("Agent 没有确认所需的权限模式，已停止本轮"));
        }
        let mut guard = self
            .router
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.applied_policy = Some(policy.clone());
        Ok(())
    }

    async fn set_provider_option(
        &self,
        options: &mut Vec<AcpConfigOption>,
        field: &str,
        value: &str,
        force: bool,
        deadline: Option<Instant>,
    ) -> Result<(), AgentError> {
        if !force
            && options
                .iter()
                .any(|f| f.id == field && f.current_value.as_deref() == Some(value))
        {
            return Ok(());
        }
        if !advertised(options, field, value) {
            return Err(config_error(format!(
                "当前 Agent 不支持 {field} 选项 {value}"
            )));
        }
        let timeout = match deadline {
            Some(dl) => remaining_timeout(dl, "session/set_config_option")?,
            None => self.timeouts.setup,
        };
        let reply = self
            .connection
            .request(
                "session/set_config_option",
                json!({"sessionId":self.native_session_id,"configId":field,"value":value}),
                Some(timeout),
            )
            .await
            .map_err(|e| e.into_agent_error(Some(self.native_session_id.clone())))?;
        let updated = parse_config_options(&reply["configOptions"]);
        if !updated
            .iter()
            .any(|f| f.id == field && f.current_value.as_deref() == Some(value))
        {
            return Err(config_error(format!(
                "当前 Agent 未确认 {field} 选项，已停止本轮"
            )));
        }
        *options = updated;
        self.router
            .apply_metadata_from_update(None, None, Some(options.clone()), None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::acp::connection::JsonRpcId;

    #[test]
    fn kiro_uses_only_temporary_choices_and_fx_auto_does_not_auto_allow_prompts() {
        let request = || InboundRequest {
            id: JsonRpcId::Uint(1),
            method: "session/request_permission".into(),
            params: json!({"options":[{"kind":"allow_always"},{"kind":"allow_once"},{"kind":"reject_once"},{"kind":"reject_always"}]}),
        };
        let policy = ExecutionPolicySnapshot::new(PermissionMode::Auto, false);
        let (kiro, _) = approval_scope(Some("kiro"), request(), policy.clone());
        assert_eq!(
            kiro.params["options"],
            json!([{"kind":"allow_once"},{"kind":"reject_once"}])
        );
        let (_, fx) = approval_scope(Some("fx"), request(), policy.clone());
        assert_eq!(fx.permission_mode, PermissionMode::ApprovalRequired);
        let (legacy, policy) = approval_scope(None, request(), policy);
        assert_eq!(legacy.params["options"].as_array().unwrap().len(), 4);
        assert_eq!(policy.permission_mode, PermissionMode::Auto);
    }
}
