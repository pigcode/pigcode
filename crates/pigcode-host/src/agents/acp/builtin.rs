//! Vendor-specific, non-interactive status commands for first-party ACP drivers.
//! Never infer a provider from a local command's filename or the instance's ID.
use super::resolve_acp_launch;
use crate::agents::{AgentAuthStatus, AgentDetection, AgentLaunchConfig, runtime};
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

pub(super) async fn status(cfg: &AgentLaunchConfig, mut result: AgentDetection) -> AgentDetection {
    if !result.available {
        return result;
    }
    let (probe, logged_in, login) = match kind(cfg) {
        Some("fx") => {
            if result.version.as_deref().is_some_and(|v| {
                crate::capabilities::compare_semver(v, "0.0.13") == Some(std::cmp::Ordering::Less)
            }) {
                result.available = false;
                result.reason = Some("请将 fx 升级至 0.0.13 或以上版本".into());
                return result;
            }
            let response = cli_json(cfg, &["status", "--json"]).await;
            let auth = response
                .as_ref()
                .and_then(|v| v["auth"].as_str())
                .filter(|s| !s.trim().is_empty());
            ("fx", auth.map(|s| s != "missing"), "fx login")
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
