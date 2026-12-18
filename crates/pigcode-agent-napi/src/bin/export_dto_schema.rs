//! Exports the Draft 2020-12 JSON Schema describing every JSON DTO accepted or returned by
//! `@pigcode/agent-native`. Consumed by `scripts/export-agent-native-dto.mjs` to generate `dto.d.ts`.

#[allow(dead_code)]
#[path = "../dto.rs"]
mod dto;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use schemars::generate::SchemaSettings;

use crate::dto::AgentNativeDtoBundle;

fn main() -> ExitCode {
    let mut output: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" | "--output" => match args.next() {
                Some(path) => output = Some(PathBuf::from(path)),
                None => {
                    eprintln!("error: missing path after {arg}");
                    return ExitCode::from(2);
                }
            },
            "-h" | "--help" => {
                println!("Usage: export_agent_napi_schema [-o <FILE>]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("error: unrecognized argument `{other}`");
                return ExitCode::from(2);
            }
        }
    }

    let generator = SchemaSettings::draft2020_12().into_generator();
    let schema = generator.into_root_schema_for::<AgentNativeDtoBundle>();
    let mut rendered = match serde_json::to_string_pretty(&schema) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: failed to serialize schema: {err}");
            return ExitCode::FAILURE;
        }
    };
    rendered.push('\n');

    if let Some(path) = output {
        if let Err(err) = fs::write(&path, rendered) {
            eprintln!("error: failed to write `{}`: {err}", path.display());
            return ExitCode::FAILURE;
        }
    } else {
        print!("{rendered}");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use pigcode_agents::mcp::{CompiledMcpServer, CompiledMcpTransport};
    use pigcode_agents::{AgentError, AgentEvent, TurnUsageStats};

    use super::dto::{
        AgentErrorCode, AgentNativeDtoBundle, CreateSessionInput, LaunchConfigInput,
        agent_error_to_payload,
    };

    #[test]
    fn maps_agent_errors_with_retryable_and_session_not_found_flags() {
        let missing = AgentError::SessionNotFound {
            native_session_id: Some("nat_123".to_owned()),
            message: "gone".to_owned(),
        };
        let payload = agent_error_to_payload(&missing, false);
        assert_eq!(payload.code, AgentErrorCode::SessionNotFound);
        assert!(payload.session_not_found);
        assert!(!payload.retryable);
        assert_eq!(payload.native_session_id.as_deref(), Some("nat_123"));

        let proto = AgentError::Protocol {
            code: Some(-32002),
            message: "resource not found".to_owned(),
        };
        let proto_payload = agent_error_to_payload(&proto, true);
        assert_eq!(proto_payload.code, AgentErrorCode::Protocol);
        assert!(proto_payload.session_not_found);
        assert_eq!(proto_payload.protocol_code, Some(-32002));

        let timeout = AgentError::Timeout {
            message: "slow".to_owned(),
        };
        assert!(agent_error_to_payload(&timeout, false).retryable);

        let invalid = AgentError::InvalidConfig {
            message: "bad".to_owned(),
        };
        assert_eq!(
            agent_error_to_payload(&invalid, false).code,
            AgentErrorCode::InvalidConfig
        );
    }

    #[test]
    fn launch_config_fills_runtime_defaults_and_preserves_overrides() {
        let default_profile = Path::new("/tmp/default-profile");
        let default_path = OsString::from("/usr/bin:/bin");

        let minimal: LaunchConfigInput = serde_json::from_str("{}").expect("parse empty");
        let resolved = minimal.into_launch_config(default_profile, &default_path);
        assert_eq!(resolved.profile_dir.as_deref(), Some(default_profile));
        assert_eq!(resolved.effective_path.as_ref(), Some(&default_path));

        let custom: LaunchConfigInput = serde_json::from_str(
            r#"{"instanceId":"director","appendSystemPrompt":"be concise","disallowedTools":["bash"],"effectivePath":"/custom/bin"}"#,
        )
        .expect("parse custom");
        let resolved = custom.into_launch_config(default_profile, &default_path);
        assert_eq!(resolved.instance_id.as_deref(), Some("director"));
        assert_eq!(resolved.append_system_prompt.as_deref(), Some("be concise"));
        assert_eq!(resolved.disallowed_tools, vec!["bash".to_owned()]);
        assert_eq!(resolved.effective_path, Some(OsString::from("/custom/bin")));
    }

    #[test]
    fn agent_event_and_compiled_mcp_use_kebab_kind_and_camel_fields() {
        let event = AgentEvent::ToolStarted {
            tool_id: "t1".to_owned(),
            tool_name: "read_file".to_owned(),
            summary: None,
            input: Some(serde_json::json!({"path": "a.txt"})),
            parent_tool_use_id: Some("p1".to_owned()),
        };
        let encoded = serde_json::to_value(&event).expect("serialize event");
        assert_eq!(encoded["type"], "tool-started");
        assert_eq!(encoded["toolId"], "t1");
        assert_eq!(encoded["parentToolUseId"], "p1");

        let usage = AgentEvent::ContextUsageUpdated(TurnUsageStats {
            input_tokens: 100,
            output_tokens: 25,
            ..TurnUsageStats::default()
        });
        let usage_val = serde_json::to_value(&usage).expect("serialize usage");
        assert_eq!(usage_val["type"], "context-usage-updated");
        assert_eq!(usage_val["inputTokens"], 100);

        let mcp = CompiledMcpServer {
            id: "builtin:demo".to_owned(),
            name: "demo".to_owned(),
            wire_name: Some("demo-wire".to_owned()),
            transport: CompiledMcpTransport::Http {
                url: "http://127.0.0.1:9999/mcp".to_owned(),
                headers: Default::default(),
            },
        };
        let mcp_val = serde_json::to_value(&mcp).expect("serialize mcp");
        assert_eq!(mcp_val["wireName"], "demo-wire");
        assert_eq!(mcp_val["transport"]["kind"], "http");
        let roundtrip: CompiledMcpServer =
            serde_json::from_value(mcp_val).expect("deserialize mcp");
        assert_eq!(roundtrip, mcp);
    }

    #[test]
    fn generates_root_json_schema_without_error() {
        let _req: CreateSessionInput =
            serde_json::from_str(r#"{"cwd":"/tmp"}"#).expect("minimal create session");
        let schema = schemars::generate::SchemaSettings::draft2020_12()
            .into_generator()
            .into_root_schema_for::<AgentNativeDtoBundle>();
        let text = serde_json::to_string(&schema).expect("serialize schema");
        assert!(text.contains("AgentEvent"));
        assert!(text.contains("AgentErrorPayload"));
        assert!(text.contains("InteractionRequestEnvelope"));
    }
}
