//! Vendor-specific, non-interactive status commands for first-party ACP drivers.
//! Never infer a provider from a local command's filename or the instance's ID.
use super::resolve_acp_launch;
use crate::{AgentAuthStatus, AgentDetection, AgentLaunchConfig, runtime};
use pigcode_protocol::{AgentModelOption, ModelEffortOption};
use serde_json::Value;
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::time::{Duration, timeout};

pub(super) fn kind(cfg: &AgentLaunchConfig) -> Option<&str> {
    cfg.extra
        .get("driverKind")
        .and_then(Value::as_str)
        .filter(|v| matches!(*v, "fx" | "kiro"))
}

async fn cli_json(cfg: &AgentLaunchConfig, args: &[&str]) -> Option<Value> {
    let program = resolve_acp_launch(cfg).ok()?.program;
    let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut cmd = runtime::command(cfg, &program, &args);
    if let Some(dir) = cfg.profile_dir.as_deref().filter(|dir| dir.is_dir()) {
        cmd.current_dir(dir);
    }
    let mut child = cmd.stdout(Stdio::piped()).spawn().ok()?;
    let mut stdout = child.stdout.take()?.take(4 * 1024 * 1024);
    let mut bytes = Vec::new();
    timeout(Duration::from_secs(8), async {
        stdout.read_to_end(&mut bytes).await.ok()?;
        if stdout.limit() == 0 {
            return None;
        }
        // kiro-cli whoami prints a JSON account:null even on exit code 1.
        child.wait().await.ok()?;
        serde_json::from_slice(&bytes)
            .ok()
            .or_else(|| serde_json::from_slice(bytes.split(|b| *b == b'\n').next()?).ok())
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn status(
    adapter: &super::AcpAdapter,
    cfg: &AgentLaunchConfig,
    mut result: AgentDetection,
) -> AgentDetection {
    if !result.available {
        return result;
    }
    let (probe, logged_in, login) = match kind(cfg) {
        Some("fx") => {
            if result.version.as_deref().is_some_and(|v| {
                crate::support::semver::compare_semver(v, "0.0.13")
                    == Some(std::cmp::Ordering::Less)
            }) {
                result.available = false;
                result.reason = Some("请将 fx 升级至 0.0.13 或以上版本".into());
                return result;
            }
            let auth = adapter
                .fx_snapshot(cfg)
                .await
                .ok()
                .and_then(|snapshot| snapshot.signed_in);
            ("fx", auth, "fx login")
        }
        Some("kiro") => {
            let response = cli_json(cfg, &["whoami", "--format", "json"]).await;
            (
                "Kiro",
                response
                    .as_ref()
                    .and_then(|v| v.get("account"))
                    .map(Value::is_object),
                "kiro-cli login",
            )
        }
        _ => return result,
    };
    if let Some(signed) = logged_in {
        result.auth = Some(AgentAuthStatus {
            logged_in: signed,
            auth_method: Some(probe.into()),
            ..Default::default()
        });
        if !signed {
            result.reason = Some(format!("请在所选主机执行 {login} 后重新扫描"));
        }
    }
    result
}

pub(super) async fn models(cfg: &AgentLaunchConfig) -> Vec<AgentModelOption> {
    let Some(kind) = kind(cfg) else {
        return Vec::new();
    };
    let args: &[&str] = if kind == "fx" {
        &["models", "--json"]
    } else {
        &["chat", "--list-models", "--format", "json"]
    };
    let Some(result) = cli_json(cfg, args).await else {
        return Vec::new();
    };
    parse_models(kind, &result)
}

fn parse_models(kind: &str, result: &Value) -> Vec<AgentModelOption> {
    let mut items = Vec::new();
    for entry in result["models"].as_array().into_iter().flatten() {
        let Some(id) = entry[if kind == "fx" { "id" } else { "model_id" }]
            .as_str()
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        let title = entry[if kind == "fx" { "name" } else { "model_name" }]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let efforts = entry["efforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| ModelEffortOption {
                value: s.to_owned(),
                label: s.to_owned(),
            })
            .collect();
        items.push(AgentModelOption {
            id: id.into(),
            display_name: title.into(),
            context_window: None,
            efforts,
            default_effort: None,
        });
    }
    if items.is_empty() && kind == "fx" {
        for id in result["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            items.push(AgentModelOption {
                id: id.into(),
                display_name: id.into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            });
        }
    }
    if let Some(default) = result["default_model"].as_str() {
        items.sort_by_key(|model| model.id != default);
    }
    items
}

#[derive(Clone, Default)]
pub(super) struct FxSnapshot {
    signed_in: Option<bool>,
    pub models: Vec<AgentModelOption>,
}

impl super::AcpAdapter {
    pub(super) async fn fx_snapshot(
        &self,
        cfg: &AgentLaunchConfig,
    ) -> Result<FxSnapshot, crate::AgentError> {
        self.fx
            .probe_for(cfg, Duration::from_secs(2), async {
                Ok(discover_fx(cfg).await)
            })
            .await
    }
}

fn fx_backends(cfg: &AgentLaunchConfig) -> Vec<String> {
    let mut names = vec![
        "gateway".into(),
        "google".into(),
        "codex".into(),
        "grok".into(),
    ];
    let env_dir = |name: &str| {
        cfg.env
            .get(name)
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                (!cfg.env_remove.iter().any(|k| k == name))
                    .then(|| std::env::var_os(name))
                    .flatten()
                    .filter(|p| !p.is_empty())
                    .map(std::path::PathBuf::from)
            })
    };
    let home = env_dir("FX_HOME").or_else(|| {
        env_dir("HOME")
            .or_else(|| env_dir("USERPROFILE"))
            .map(|p| p.join(".fx"))
    });
    if let Some(file) = home.map(|home| home.join("settings.json"))
        && file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() <= 1024 * 1024)
        && let Ok(contents) = std::fs::read(file)
        && let Ok(doc) = serde_json::from_slice::<Value>(&contents)
        && let Some(providers) = doc["providers"].as_object()
    {
        for id in providers.keys().take(32) {
            if !id.trim().is_empty()
                && id.len() <= 128
                && !id.contains(':')
                && !id.chars().any(char::is_control)
                && !names
                    .iter()
                    .any(|name: &String| name.eq_ignore_ascii_case(id))
            {
                names.push(id.clone());
            }
        }
    }
    names
}

/// Read each backend in a child-only environment. Running "fx provider" here
/// would change the user's persistent default for every other terminal.
async fn discover_fx(cfg: &AgentLaunchConfig) -> FxSnapshot {
    use futures_util::{StreamExt, stream};
    let status = cli_json(cfg, &["status", "--json"]).await;
    let default = status.as_ref().and_then(|v| v["model"].as_str());
    let source = match status.as_ref().and_then(|v| v["model_source"].as_str()) {
        None | Some("" | "Vercel AI Gateway") => "gateway",
        Some("Google") => "google",
        Some("Codex subscription") => "codex",
        Some("Grok subscription") => "grok",
        Some(other) => other,
    };
    let mut backends = fx_backends(cfg);
    backends.sort_by_key(|id| id != source);
    let results = stream::iter(backends)
        .map(|backend| async move {
            let mut local = cfg.clone();
            local.env.insert("FX_PROVIDER".into(), backend.clone());
            local.env.insert("FX_MODEL".into(), "default".into());
            let state = cli_json(&local, &["status", "--json"]).await;
            let signed = state
                .as_ref()
                .and_then(|reply| reply["auth"].as_str())
                .filter(|v| !v.trim().is_empty())
                .map(|v| v != "missing");
            let mut entries = Vec::new();
            if signed == Some(true)
                && let Some(json) = cli_json(&local, &["models", "--json"]).await
            {
                let mut seen = std::collections::HashSet::new();
                entries = parse_models("fx", &json);
                entries.retain(|m| seen.insert(m.id.clone()));
                if backend == source {
                    entries.sort_by_key(|m| Some(m.id.as_str()) != default);
                }
                for model in &mut entries {
                    model.id = format!("{backend}:{}", model.id);
                }
            }
            (signed, entries)
        })
        .buffered(4)
        .collect::<Vec<_>>()
        .await;
    let mut snapshot = FxSnapshot {
        signed_in: status
            .as_ref()
            .and_then(|v| v["auth"].as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s != "missing"),
        ..Default::default()
    };
    for (signed, items) in results {
        if signed == Some(true) || snapshot.signed_in.is_none() {
            snapshot.signed_in = signed;
        }
        snapshot.models.extend(items);
    }
    snapshot
}
