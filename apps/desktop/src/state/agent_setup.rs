//! A wizard is scoped to the selected host. No identity or credential draft is
//! shared between drivers. An older host explicitly opts into its legacy flow.
use super::{DesktopState, MultiInstanceProvider as Provider, NewInstanceDraft};
use crate::{
    host_bridge::BridgeCommand,
    state::{AddAgentMoreSourceTab, AddAgentWizardStep},
};
use pigcode_protocol::methods::{AgentCatalogResult, AgentDriver, valid_new_instance_id};
use pigcode_protocol::{
    CommandId, HostId,
    methods::{
        AcpRegistryPrepareResult, AgentCreateParams, AgentCreateSource, AgentMutationResult,
    },
};
use rune::TextEdit;
use std::collections::HashMap;
use uuid::Uuid;

pub struct ManagedCodexDraft {
    pub name: TextEdit,
    id: String,
}

#[derive(Default)]
pub struct AgentSetup {
    pub managed: Option<ManagedCodexDraft>,
    pub managed_login: bool,
    pub projects_expanded_for: Option<String>,
    pub catalog: Option<AgentCatalogResult>,
    pub legacy: bool,
    pub loading: Option<Uuid>,
    pub error: Option<String>,
    pub preparing: Option<(Uuid, String)>,
    pub registry_query: String,
    search_after: Option<std::time::Instant>,
    pub prepared: Option<AcpRegistryPrepareResult>,
    pub manual_id: TextEdit,
    pub local_args: Vec<TextEdit>,
    pub source: Option<AgentCreateSource>,
    catalog_host: Option<HostId>,
    pending: Option<(CommandId, bool)>,
    retry: Option<(u64, CommandId)>,
    drafts: HashMap<Provider, NewInstanceDraft>,
}

impl AgentSetup {
    pub fn missing_driver(&self, id: &str) -> bool {
        self.catalog.as_ref().is_some_and(|catalog| {
            catalog
                .unsupported_instance_ids
                .iter()
                .any(|missing| missing == id)
        })
    }

    pub fn references(
        &self,
        id: &str,
    ) -> Option<&pigcode_protocol::methods::AgentInstanceReferences> {
        self.catalog
            .as_ref()?
            .references
            .iter()
            .find(|r| r.instance_id == id)
    }

    pub fn supports_managed_codex(&self) -> bool {
        !self.legacy
            && self.catalog.as_ref().is_some_and(|c| {
                c.drivers.iter().any(|d| {
                    d.driver_kind == "codex" && d.auth_modes.iter().any(|m| m == "managed")
                })
            })
    }

    pub fn clear_drafts(&mut self) {
        self.drafts.clear();
        self.managed = None;
        self.managed_login = false;
        self.pending = None;
        self.retry = None;
        self.prepared = None;
        self.preparing = None;
        self.registry_query.clear();
        self.search_after = None;
        self.manual_id = TextEdit::default();
        self.local_args.clear();
        self.source = None;
    }

    pub fn change_provider(&mut self, current: &mut NewInstanceDraft, target: Provider) {
        if current.provider == target {
            return;
        }
        let draft = self
            .drafts
            .remove(&target)
            .unwrap_or_else(|| NewInstanceDraft::for_provider(target));
        self.drafts
            .insert(current.provider, std::mem::replace(current, draft));
    }
}

impl Provider {
    pub const fn driver_kind(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claudeAgent",
            Self::GrokBuild => "cursor",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Muse => "muse",
            Self::Pi => "pi",
            Self::Fx => "fx",
            Self::Kiro => "kiro",
            Self::Acp => "acpRegistry",
        }
    }

    pub fn from_driver(kind: &str) -> Option<Self> {
        Some(match kind {
            "codex" => Self::Codex,
            "claudeAgent" => Self::Claude,
            "cursor" => Self::GrokBuild,
            "opencode" => Self::OpenCode,
            "antigravity" => Self::Antigravity,
            "muse" => Self::Muse,
            "pi" => Self::Pi,
            "fx" => Self::Fx,
            "kiro" => Self::Kiro,
            "acpRegistry" => Self::Acp,
            _ => return None,
        })
    }

    pub fn definition(self) -> AgentDriver {
        AgentDriver::find(self.driver_kind()).expect("supported catalog driver")
    }
}

impl DesktopState {
    fn reserved_agent_ids(&self) -> impl Iterator<Item = &str> {
        ["codex", "claude"]
            .into_iter()
            .chain(self.settings.agents.iter().map(|item| item.id.as_str()))
            .chain(
                self.settings
                    .agent_setup
                    .catalog
                    .iter()
                    .flat_map(|c| c.reserved_instance_ids.iter().map(String::as_str)),
            )
    }

    pub fn suggested_agent_id(&self, provider: Provider, label: &str) -> String {
        provider
            .definition()
            .suggest_id(label, self.reserved_agent_ids())
    }

    pub fn sync_agent_identity(&mut self) {
        let draft = &self.settings.new_instance_draft;
        if draft.custom_id_edited || draft.display_name_edit.is_composing() {
            return;
        }
        let suggested = self.suggested_agent_id(draft.provider, &draft.display_name_edit.text);
        let draft = &mut self.settings.new_instance_draft;
        draft.instance_id_edit.replace_text(&suggested);
        draft.error = None;
    }

    pub fn agent_identity_error(&self) -> Option<String> {
        let draft = &self.settings.new_instance_draft;
        if draft.display_name_edit.text.trim().is_empty() {
            return Some("请填写显示名称".into());
        }
        let id = draft.instance_id_edit.text.trim();
        if !valid_new_instance_id(id) {
            return Some(
                "实例 ID 需以英文字母开头，仅允许英文字母、数字、下划线和短横线，最多 64 个字符"
                    .into(),
            );
        }
        if self
            .reserved_agent_ids()
            .any(|current| current.eq_ignore_ascii_case(id))
            || ["opencode-acp", "kiro-acp", "goose-acp"]
                .iter()
                .any(|reserved| reserved.eq_ignore_ascii_case(id))
            || (id.eq_ignore_ascii_case("antigravity")
                && (id != "antigravity" || draft.provider != Provider::Antigravity))
        {
            return Some(format!("实例 ID「{id}」已占用，请换一个 ID"));
        }
        None
    }
}

impl DesktopState {
    pub fn request_agent_catalog(&mut self) {
        let host_id = self.settings_target_host_id();
        let setup = &mut self.settings.agent_setup;
        if setup.catalog_host.as_ref() != Some(&host_id) {
            *setup = AgentSetup::default();
            setup.catalog_host = Some(host_id.clone());
        }
        if !self.live_mode {
            setup.legacy = false;
            setup.catalog = Some(AgentCatalogResult {
                references: Vec::new(),
                unsupported_instance_ids: Vec::new(),
                supports_project_availability: true,
                version: 1,
                drivers: AgentDriver::ALL
                    .into_iter()
                    .map(AgentDriver::info)
                    .collect(),
                reserved_instance_ids: vec!["codex".into(), "claude".into()],
            });
            return;
        }
        if setup.loading.is_some() {
            return;
        }
        let request_id = Uuid::new_v4();
        setup.loading = Some(request_id);
        setup.error = None;
        self.send_bridge(BridgeCommand::AgentCatalog {
            host_id,
            request_id,
        });
    }

    pub fn receive_agent_catalog(
        &mut self,
        host: &HostId,
        request_id: Uuid,
        result: Result<Option<AgentCatalogResult>, String>,
    ) {
        if self.settings_target_host_id() != *host
            || self.settings.agent_setup.loading != Some(request_id)
        {
            return;
        }
        let setup = &mut self.settings.agent_setup;
        setup.loading = None;
        match result {
            Ok(catalog) => {
                setup.legacy = catalog.is_none();
                setup.catalog = catalog;
                setup.error = None;
                if let Some(ref current) = setup.catalog
                    && !current.drivers.iter().any(|d| {
                        d.driver_kind == self.settings.new_instance_draft.provider.driver_kind()
                    })
                    && let Some(first) = current
                        .drivers
                        .iter()
                        .find_map(|d| Provider::from_driver(&d.driver_kind))
                {
                    setup.change_provider(&mut self.settings.new_instance_draft, first);
                }
            }
            Err(err) => setup.error = Some(format!("无法读取主机的 Agent 类型 · {err}")),
        }
    }

    pub fn create_agent_on_host(
        &mut self,
        mut config: serde_json::Map<String, serde_json::Value>,
        sign_in: bool,
    ) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        if self.settings.add_agent_wizard.awaiting_creation {
            return;
        }
        let host_id = self.settings_target_host_id();
        let draft = &mut self.settings.new_instance_draft;
        let setup = &mut self.settings.agent_setup;
        let kind = draft.provider.driver_kind();
        if setup.catalog_host.as_ref() != Some(&host_id)
            || setup.loading.is_some()
            || setup
                .catalog
                .as_ref()
                .is_none_or(|c| !c.drivers.iter().any(|d| d.driver_kind == kind))
        {
            draft.error = Some("请先确认当前主机支持此 Agent".into());
            return;
        }
        for field in ["enabled", "presetId", "displayName", "accentColor"] {
            config.remove(field);
        }
        let mut params = AgentCreateParams {
            command_id: CommandId(String::new()),
            driver_kind: kind.into(),
            instance_id: draft.instance_id_edit.text.trim().into(),
            display_name: Some(draft.display_name_edit.text.trim().to_owned()),
            accent_color: draft.accent_color.clone(),
            source: setup.source.clone().unwrap_or_else(|| AgentCreateSource {
                kind: "builtin".into(),
                prepared_id: None,
            }),
            config: serde_json::Value::Object(config),
        };
        if let Some(account) = setup.managed.as_ref() {
            if kind != "codex"
                || params
                    .config
                    .get("setupMode")
                    .and_then(serde_json::Value::as_str)
                    != Some("managed")
            {
                return;
            }
            params.display_name = Some(format!("ChatGPT - {}", account.name.text.trim()));
            params.instance_id = account.id.clone();
            params.accent_color = None;
        }
        // Keep only a transient equality key, not a second copy of credentials.
        let mut hasher = DefaultHasher::new();
        params.instance_id.hash(&mut hasher);
        params.display_name.hash(&mut hasher);
        params.accent_color.hash(&mut hasher);
        params.driver_kind.hash(&mut hasher);
        params.source.kind.hash(&mut hasher);
        params.source.prepared_id.hash(&mut hasher);
        params.config.hash(&mut hasher);
        let signature = hasher.finish();
        let id = setup
            .retry
            .as_ref()
            .filter(|(old, _)| signature == *old)
            .map(|(_, id)| id.clone())
            .unwrap_or_else(|| CommandId(Uuid::new_v4().to_string()));
        setup.retry = Some((signature, id.clone()));
        setup.pending = Some((id.clone(), sign_in));
        params.command_id = id;
        self.settings.add_agent_wizard.awaiting_creation = true;
        draft.error = None;
        self.send_bridge(BridgeCommand::AgentCreate {
            host_id,
            params: Box::new(params),
        });
    }

    pub fn receive_agent_created(
        &mut self,
        host_id: HostId,
        command_id: CommandId,
        result: Result<AgentMutationResult, String>,
    ) {
        if self.settings_target_host_id() != host_id
            || !self.settings.add_agent_wizard.open
            || self
                .settings
                .agent_setup
                .pending
                .as_ref()
                .is_none_or(|(id, _)| *id != command_id)
        {
            return;
        }
        let Some((_, login)) = self.settings.agent_setup.pending.take() else {
            return;
        };
        self.settings.add_agent_wizard.awaiting_creation = false;
        match result {
            Err(err) => {
                self.settings.new_instance_draft.error = Some(format!("添加失败 · {err}"));
                if self.settings.add_agent_wizard.step == AddAgentWizardStep::SelectType {
                    self.settings.add_agent_wizard.step = AddAgentWizardStep::Identity;
                }
            }
            Ok(reply) => {
                let id = reply.instance_id;
                self.settings.pending_select_agent_id = Some(id.clone());
                if matches!(
                    self.settings.new_instance_draft.provider,
                    Provider::OpenCode | Provider::Pi | Provider::GrokBuild | Provider::Muse
                ) {
                    self.settings.pending_probe_agent_id = Some(id.clone());
                }
                let managed_login = self.settings.agent_setup.managed.is_some();
                if let Some(account) = &self.settings.agent_setup.managed {
                    let mut fresh = NewInstanceDraft::for_provider(Provider::Codex);
                    fresh
                        .display_name_edit
                        .replace_text(format!("ChatGPT - {}", account.name.text.trim()));
                    self.settings.new_instance_draft = fresh;
                }
                self.settings.agent_setup.clear_drafts();
                if login {
                    self.settings.agent_setup.managed_login = managed_login;
                    self.settings.add_agent_wizard.step = AddAgentWizardStep::Authenticate;
                    self.settings.add_agent_wizard.created_instance_id = Some(id.clone());
                    self.settings
                        .new_instance_draft
                        .auth_api_key_edit
                        .replace_text("");
                    self.settings.new_instance_draft.env_rows.clear();
                    self.start_agent_auth(&id);
                } else {
                    self.close_add_agent_wizard();
                    self.show_toast(format!("已添加 Agent · {id}"));
                }
            }
        }
    }

    pub fn schedule_registry_search(&mut self, now: std::time::Instant) -> std::time::Duration {
        let delay = std::time::Duration::from_millis(300);
        let setup = &mut self.settings.agent_setup;
        setup.search_after = Some(now + delay);
        self.settings.new_instance_draft.error = None;
        delay
    }

    pub fn poll_registry_search(&mut self, now: std::time::Instant) -> bool {
        let setup = &mut self.settings.agent_setup;
        if !setup.search_after.is_some_and(|deadline| now >= deadline) {
            return false;
        }
        setup.search_after = None;
        if !self.settings.add_agent_wizard.open
            || self.settings.acp_registry_search_edit.is_composing()
        {
            return false;
        }
        let query = self
            .settings
            .acp_registry_search_edit
            .text
            .trim()
            .to_ascii_lowercase();
        if query == setup.registry_query {
            return false;
        }
        setup.registry_query = query;
        true
    }

    pub fn prepare_registry_agent(&mut self, registry_id: &str) {
        let id = registry_id.trim();
        if id.is_empty() {
            self.settings.new_instance_draft.error = Some("请输入目录 ID".into());
            return;
        }
        if self.settings.agent_setup.preparing.is_some() {
            return;
        }
        let request_id = Uuid::new_v4();
        self.settings.agent_setup.preparing = Some((request_id, id.to_owned()));
        self.settings.new_instance_draft.error = None;
        let host_id = self.settings_target_host_id();
        if self.live_mode {
            self.send_bridge(BridgeCommand::AcpRegistryPrepare {
                host_id,
                request_id,
                params: pigcode_protocol::methods::AcpRegistryPrepareParams {
                    registry_id: id.to_owned(),
                    expected_revision: self
                        .settings
                        .acp_registry_entries
                        .iter()
                        .find(|e| e.id == id)
                        .and_then(|e| e.entry_revision.clone()),
                },
            });
        } else if let Some(entry) = self
            .settings
            .acp_registry_entries
            .iter()
            .find(|entry| entry.id == id)
        {
            self.receive_registry_prepared(
                host_id,
                request_id,
                Ok(AcpRegistryPrepareResult {
                    name: entry.name.clone(),
                    version: entry.version.clone(),
                    registry_id: entry.id.clone(),
                    distribution_kind: entry.distribution_kind,
                    prepared_id: request_id.to_string(),
                }),
            );
        } else {
            self.settings.agent_setup.preparing = None;
            self.settings.new_instance_draft.error = Some("目录中没有这个项目".into());
        }
    }

    pub fn receive_registry_prepared(
        &mut self,
        host_id: HostId,
        request_id: Uuid,
        result: Result<AcpRegistryPrepareResult, String>,
    ) {
        if host_id != self.settings_target_host_id()
            || !self.settings.add_agent_wizard.open
            || self
                .settings
                .agent_setup
                .preparing
                .as_ref()
                .is_none_or(|(request, _)| *request != request_id)
        {
            return;
        }
        let Some((_, id)) = self.settings.agent_setup.preparing.take() else {
            return;
        };
        if self.settings.add_agent_wizard.more_sources_tab == AddAgentMoreSourceTab::ManualId
            && self.settings.agent_setup.manual_id.text.trim() != id
        {
            return;
        }
        if result.as_ref().is_ok_and(|ready| ready.registry_id != id) {
            self.settings.new_instance_draft.error =
                Some("返回的目录 ID 不匹配，请重新准备".into());
            return;
        }
        match result {
            Ok(prepared) => {
                self.select_new_instance_provider(Provider::Acp);
                self.settings.agent_setup.source = Some(AgentCreateSource {
                    kind: "registry".into(),
                    prepared_id: Some(prepared.prepared_id.clone()),
                });
                let draft = &mut self.settings.new_instance_draft;
                draft.display_name_edit.replace_text(&prepared.name);
                draft.custom_id_edited = false;
                self.settings.agent_setup.prepared = Some(prepared);
                self.wizard_advance_from_select_type();
            }
            Err(e) => self.settings.new_instance_draft.error = Some(format!("准备失败 · {e}")),
        }
    }

    pub fn agent_setup_is_local(&self) -> bool {
        self.settings.add_agent_wizard.more_sources_open
            && self.settings.add_agent_wizard.more_sources_tab
                == AddAgentMoreSourceTab::CustomCommand
    }
}

impl DesktopState {
    pub fn open_managed_codex(&mut self) {
        if self.settings.add_agent_wizard.awaiting_creation
            || self.settings.agent_setup.loading.is_some()
            || !self.settings.agent_setup.supports_managed_codex()
        {
            return;
        }
        self.select_new_instance_provider(Provider::Codex);
        self.settings.agent_setup.managed = Some(ManagedCodexDraft {
            name: TextEdit::new("个人"),
            id: format!("codex_{}", Uuid::new_v4()),
        });
        self.settings.new_instance_draft.error = None;
        self.settings.add_agent_wizard.step = AddAgentWizardStep::Identity;
    }

    pub fn create_managed_codex(&mut self) {
        let Some(account) = self.settings.agent_setup.managed.as_ref() else {
            return;
        };
        if account.name.is_composing() || self.settings.add_agent_wizard.awaiting_creation {
            return;
        }
        let name = account.name.text.trim();
        if name.is_empty() || name.contains(['\r', '\n']) || name.chars().count() > 64 {
            self.settings.new_instance_draft.error = Some("请输入 1 至 64 个字符的账号名称".into());
            return;
        }
        self.create_agent_on_host(
            [("setupMode".to_string(), serde_json::json!("managed"))]
                .into_iter()
                .collect(),
            true,
        );
    }

    pub fn confirm_agent_removal(&mut self, id: &str) {
        self.settings.pending_confirm_delete_agent_id = Some(id.to_owned());
        if self.live_mode && !self.settings.agent_setup.legacy {
            self.request_agent_catalog();
        }
    }

    pub fn quick_codex_login(&mut self) {
        if self.settings.add_agent_wizard.awaiting_creation
            || self.settings.agent_setup.loading.is_some()
        {
            return;
        }
        self.select_new_instance_provider(Provider::Codex);
        // A shortcut cannot silently submit an earlier manual path, gateway or key.
        self.settings.new_instance_draft = NewInstanceDraft::for_provider(Provider::Codex);
        self.settings.new_instance_draft.codex_auth_mode =
            super::CodexCreateAuthMode::ChatGptIsolated;
        self.wizard_advance_from_select_type();
        self.save_new_agent_instance_with_auth(true);
    }

    pub fn wizard_confirm_local_acp(&mut self) {
        if let Err(message) = self.build_custom_acp_config_json() {
            self.settings.new_instance_draft.error = Some(message);
            return;
        }
        self.select_new_instance_provider(Provider::Acp);
        self.settings.agent_setup.source = Some(AgentCreateSource {
            kind: "local".into(),
            prepared_id: None,
        });
        self.settings.agent_setup.prepared = None;
        self.settings
            .new_instance_draft
            .display_name_edit
            .replace_text("Local ACP");
        self.settings.new_instance_draft.custom_id_edited = false;
        self.wizard_advance_from_select_type();
    }

    pub fn submit_acp_identity(&mut self) {
        let local = self
            .settings
            .agent_setup
            .source
            .as_ref()
            .is_some_and(|x| x.kind == "local");
        let mut cfg = serde_json::Map::new();
        if local {
            match self.build_custom_acp_config_json() {
                Ok(serde_json::Value::Object(obj)) => cfg = obj,
                Err(err) => {
                    self.settings.new_instance_draft.error = Some(err);
                    return;
                }
                _ => return,
            }
            cfg.insert(
                "launchArgs".into(),
                serde_json::json!(
                    self.settings
                        .agent_setup
                        .local_args
                        .iter()
                        .map(|e| e.text.as_str())
                        .collect::<Vec<_>>()
                ),
            );
        }
        if !self.live_mode {
            self.save_new_agent_instance_with_auth(false);
            return;
        }
        self.create_agent_on_host(cfg, false);
    }
}

impl super::SecretKvRow {
    pub fn agent_credential_name(&self) -> bool {
        pigcode_protocol::credentials::is_agent_secret_env_key(&self.key_edit.text)
    }

    pub fn agent_secret(&self) -> bool {
        self.is_secret || self.agent_credential_name()
    }

    pub fn validate_agent_env(rows: &[Self]) -> Result<(), String> {
        let mut keys = std::collections::HashSet::new();
        for row in rows {
            let key = row.key_edit.text.trim();
            if key.is_empty() {
                if row.value_edit.text.is_empty() && !row.has_existing_secret {
                    continue;
                }
                return Err("请填写环境变量名称".into());
            }
            if key.contains(['=', '\0', '\r', '\n']) || row.value_edit.text.contains('\0') {
                return Err("环境变量的名称或值无效".into());
            }
            if !keys.insert(key) {
                return Err(format!("环境变量「{key}」重复，请只保留一项"));
            }
        }
        Ok(())
    }
}

impl super::AgentConfigItem {
    pub fn brand_key(&self) -> &str {
        crate::ui::icons::driver_key(&self.agent_id, self.driver_kind.as_deref())
    }
    pub fn unavailable_label(&self) -> &'static str {
        if self.managed_codex() {
            "待准备"
        } else if self
            .config_summary
            .as_ref()
            .is_some_and(|c| c.server_url.is_some())
        {
            "服务不可用"
        } else if self.driver_kind.as_deref() == Some("cursor") {
            "检查 SDK"
        } else {
            "未安装"
        }
    }
    pub fn managed_codex(&self) -> bool {
        self.driver_kind.as_deref() == Some("codex")
            && self
                .config_summary
                .as_ref()
                .and_then(|cfg| cfg.setup_mode.as_deref())
                == Some("managed")
    }
    pub fn disappears_on_reset(&self) -> bool {
        !self.is_default()
            || pigcode_protocol::domain::DefaultAgentSlot::find(&self.id)
                .is_none_or(|s| !s.enabled_by_default && !s.id.ends_with("-acp"))
    }

    pub fn is_default(&self) -> bool {
        self.origin == Some(pigcode_protocol::AgentInstanceOrigin::BuiltinDefault)
            || (self.origin.is_none()
                && self.driver_kind.is_none()
                && pigcode_protocol::domain::DefaultAgentSlot::find(&self.id).is_some())
    }
    pub fn literal_argv(&self) -> bool {
        self.driver_kind.as_deref() == Some("acpRegistry")
    }
    pub fn editable_args(&self) -> bool {
        !matches!(
            self.driver_kind.as_deref(),
            Some("fx" | "kiro" | "antigravity" | "opencode" | "muse" | "cursor")
        ) && !(self.agent_id == "acp" && self.id == "antigravity")
    }
    pub fn editable_dir(&self) -> bool {
        !matches!(
            self.driver_kind.as_deref(),
            Some("acpRegistry" | "fx" | "kiro" | "muse" | "cursor")
        )
    }
    pub fn custom_acp_settings(&self) -> bool {
        self.agent_id == "acp"
            && self.id != "antigravity"
            && matches!(self.driver_kind.as_deref(), None | Some("acpRegistry"))
    }
    pub fn uses_legacy_slot(&self, legacy_host: bool) -> bool {
        self.is_default() && (legacy_host || self.id.ends_with("-acp"))
    }
}
