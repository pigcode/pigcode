use std::fs;
use std::process::Command;

use pigcode_protocol::admin::{
    ADMIN_METHODS, AdminErrorCode, AdminRequest, AdminResponse, HostLockRecord, HostStopParams,
    HostStopResult,
};
use pigcode_protocol::methods::{
    AcpRegistryListResult, AgentConfigureParams, AgentProbeResult, AgentUsageCheckParams,
    AgentUsageCheckResult, CheckpointDiffParams, CheckpointDiffResult, DESKTOP_ONLY_METHODS,
    HostStatusResult, MOBILE_ALLOWED_METHODS, PairingStartParams, PairingViewResult,
    ProjectListParams, ProjectListResult, PushRegisterParams, PushRegisterResult,
    PushUnregisterParams, PushUnregisterResult, RESERVED_EXTENSION_NAMESPACES,
    RelayAcknowledgeParams, RelayAcknowledgeResult, RequestResolvedParams, RunAnswerQuestionParams,
    RunAnswerQuestionResult, RunInterruptParams, RunInterruptResult, RunRespondApprovalParams,
    RunRespondApprovalResult, RunStartParams, RunStartResult, RunSteerParams, RunSteerResult,
    SkillListResult, TerminalExitNotification, TerminalOpenParams, TerminalOpenResult,
    TerminalOutputNotification, ThreadCompactParams, ThreadCompactResult, ThreadCreateParams,
    ThreadDeltaParams, ThreadDraftOptionsResult, ThreadEventsParams, ThreadForkParams,
    ThreadListParams, ThreadRewindParams, ThreadRewindResult, ThreadRewoundParams,
    ThreadSubscribeParams, ThreadSubscribeResult, ThreadUpdateParams, notifications,
};
use pigcode_protocol::schema::{
    DART_SRC_RELATIVE_DIR, PROTOCOL_SCHEMA_ID, PROTOCOL_SCHEMA_RELATIVE_PATH, check_workspace,
    default_workspace_root, export_to_workspace, generate_dart_files, protocol_v1_schema_value,
    render_protocol_v1_schema_json,
};
use pigcode_protocol::{
    AgentInstanceOption, CheckpointSummary, CommandReceipt, DESKTOP_MAX_MESSAGE_BYTES,
    DesktopPairPayload, DeviceSummary, ErrorCode, FRAGMENT_HEADER_BYTES, HandshakeControlFrame,
    HostEvent, HostSummary, JSONRPC_VERSION, MAX_FRAGMENT_CHUNK_BYTES, MAX_NOISE_CIPHERTEXT_BYTES,
    MAX_NOISE_PLAINTEXT_BYTES, MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION,
    MOBILE_MAX_MESSAGE_BYTES, MobilePairPayload, NOISE_AEAD_TAG_BYTES, NOISE_DEFAULT_PROLOGUE,
    NOISE_PROTOCOL_NAME, NoiseMsg0Payload, NoiseMsg1Payload, PAIRING_CHECK_DOMAIN,
    PROTOCOL_VERSION, PendingRequestView, ProjectSummary, RpcFailure, RpcMessage, RunSummary,
    ThreadEvent, ThreadEventPayload, ThreadSummary, WorktreeSummary,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn assert_json_keys_sorted(raw_json: &str) {
    // Parse with serde_json::Value and verify pretty re-serialization matches byte-for-byte,
    // and check recursive key ordering via manual scanning of canonical output.
    let val: Value = serde_json::from_str(raw_json).expect("valid JSON");
    assert_value_keys_sorted(&val);
}

fn assert_value_keys_sorted(val: &Value) {
    match val {
        Value::Object(map) => {
            let keys: Vec<&String> = map.keys().collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(keys, sorted, "JSON object keys must be canonically sorted");
            if let Some(Value::Array(req)) = map.get("required")
                && req.iter().all(Value::is_string)
            {
                let req_strs: Vec<&str> = req.iter().filter_map(Value::as_str).collect();
                let mut sorted_req = req_strs.clone();
                sorted_req.sort();
                assert_eq!(req_strs, sorted_req, "`required` array must be sorted");
            }
            for child in map.values() {
                assert_value_keys_sorted(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_value_keys_sorted(item);
            }
        }
        _ => {}
    }
}

fn assert_roundtrip<T>(case_name: &str, expected: &Value) -> T
where
    T: DeserializeOwned + Serialize,
{
    let decoded: T = serde_json::from_value(expected.clone())
        .unwrap_or_else(|err| panic!("failed to decode golden case `{case_name}`: {err}"));
    let reencoded = serde_json::to_value(&decoded)
        .unwrap_or_else(|err| panic!("failed to re-encode golden case `{case_name}`: {err}"));
    assert_eq!(
        &reencoded, expected,
        "roundtrip JSON mismatch for golden case `{case_name}`"
    );
    decoded
}

#[test]
fn draft_2020_12_schema_is_deterministic_forward_compatible_and_complete() {
    let rendered_a = render_protocol_v1_schema_json().expect("render schema a");
    let rendered_b = render_protocol_v1_schema_json().expect("render schema b");
    assert_eq!(
        rendered_a, rendered_b,
        "schema export must be deterministic"
    );
    assert!(rendered_a.ends_with('\n'));
    assert!(
        !rendered_a.contains("\"additionalProperties\": false")
            && !rendered_a.contains("\"additionalProperties\":false"),
        "schema must remain forward-compatible without additionalProperties: false"
    );
    assert_json_keys_sorted(&rendered_a);

    let schema = protocol_v1_schema_value();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(schema["$id"], PROTOCOL_SCHEMA_ID);
    assert_eq!(schema["x-protocolVersion"], PROTOCOL_VERSION);

    let defs = schema["$defs"].as_object().expect("$defs object");
    for required_def in [
        "ErrorCode",
        "RpcMessage",
        "RpcRequest",
        "RpcSuccess",
        "RpcFailure",
        "RpcNotification",
        "ProjectSummary",
        "ThreadSummary",
        "RunSummary",
        "ThreadEvent",
        "ThreadEventPayload",
        "ModelEffortOption",
        "AgentModelOption",
        "PendingRequestView",
        "HostEvent",
        "HostStatusResult",
        "ThreadCreateParams",
        "ThreadSubscribeResult",
        "RunRespondApprovalParams",
        "RunAnswerQuestionParams",
        "RelayControlFrame",
        "RelayExtensions",
        "MobilePairPayload",
        "DesktopPairPayload",
        "NoiseMsg0Payload",
        "NoiseMsg1Payload",
        "HandshakeControlFrame",
        "HostLockRecord",
        "AdminRequest",
        "AdminResponse",
        "AdminErrorCode",
        "SkillScope",
        "SkillSource",
        "SkillSummary",
        "SkillDetail",
        "SkillRef",
        "AcpDistributionKind",
        "AcpAuthMethodSummary",
        "AcpProbeCapabilities",
        "AcpProbeResult",
        "AcpRegistryEntry",
        "BotSummary",
        "BotDetail",
        "BotTaskSummary",
        "BotItemSummary",
        "BotRoutineSummary",
        "BotRoutineRunSummary",
        "BotEstopStatus",
    ] {
        assert!(
            defs.contains_key(required_def),
            "missing required definition `{required_def}` in $defs"
        );
    }
}

#[test]
fn generated_dart_files_are_deterministic_zero_dep_and_cover_all_constants() {
    let files_a = generate_dart_files().expect("generate dart a");
    let files_b = generate_dart_files().expect("generate dart b");
    assert_eq!(files_a, files_b, "Dart generation must be deterministic");
    assert_eq!(files_a.len(), 9, "expected barrel + 8 src dart files");

    for file in &files_a {
        assert!(
            !file.contents.contains("package:"),
            "generated Dart file `{}` must have zero external package imports",
            file.relative_path
        );
        assert!(
            !file.contents.contains("part '") && !file.contents.contains("build_runner"),
            "generated Dart file `{}` must not depend on build_runner",
            file.relative_path
        );
    }

    let constants = files_a
        .iter()
        .find(|f| f.relative_path.ends_with("/constants.dart"))
        .expect("constants.dart generated");

    for method in MOBILE_ALLOWED_METHODS
        .iter()
        .chain(DESKTOP_ONLY_METHODS.iter())
        .chain(ADMIN_METHODS.iter())
    {
        assert!(
            constants.contents.contains(&format!("'{method}'")),
            "constants.dart missing method `{method}`"
        );
    }
    for notif in [
        notifications::PROJECT_CHANGED,
        notifications::THREAD_CHANGED,
        notifications::THREAD_EVENT,
        notifications::THREAD_DELTA,
        notifications::THREAD_CONTEXT_USAGE,
        notifications::THREAD_REWOUND,
        notifications::REQUEST_PENDING,
        notifications::REQUEST_RESOLVED,
        notifications::BOT_CHANGED,
        notifications::BOT_TASK_CHANGED,
        notifications::BOT_ITEM_CHANGED,
        notifications::BOT_ROUTINE_RUN_CHANGED,
        notifications::BOT_ESTOP_CHANGED,
    ] {
        assert!(
            constants.contents.contains(&format!("'{notif}'")),
            "constants.dart missing notification `{notif}`"
        );
    }
    for ns in RESERVED_EXTENSION_NAMESPACES {
        assert!(
            constants.contents.contains(&format!("'{ns}'")),
            "constants.dart missing reserved namespace `{ns}`"
        );
    }
}

#[test]
fn workspace_snapshots_are_up_to_date_and_drift_detection_catches_mutations() {
    // 1. Live workspace snapshots must match current Rust definitions byte-for-byte.
    let live_report = check_workspace(&default_workspace_root()).expect("check live workspace");
    assert!(
        live_report.is_clean(),
        "live workspace artifacts drifted: {live_report:?}"
    );

    // 2. End-to-end drift detection against an isolated temporary workspace using both the
    //    library API and the compiled `export_schema` CLI binary.
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let bin = env!("CARGO_BIN_EXE_export_schema");

    // Empty directory must fail `--check` with all files missing.
    let empty_report = check_workspace(root).expect("check empty dir");
    assert!(!empty_report.is_clean());
    assert_eq!(empty_report.missing.len(), 10);
    let status = Command::new(bin)
        .args(["--check", "--root"])
        .arg(root)
        .status()
        .expect("run export_schema --check on empty dir");
    assert!(!status.success(), "--check on empty dir must exit non-zero");

    // Export into temp root -> `--check` must pass.
    let status = Command::new(bin)
        .arg("--root")
        .arg(root)
        .status()
        .expect("run export_schema into temp dir");
    assert!(status.success(), "export_schema export must succeed");

    let status = Command::new(bin)
        .args(["--check", "--root"])
        .arg(root)
        .status()
        .expect("run export_schema --check after export");
    assert!(status.success(), "--check right after export must exit 0");

    // Mutate 1 byte in protocol-v1.schema.json -> `--check` must detect modification and fail.
    let schema_path = root.join(PROTOCOL_SCHEMA_RELATIVE_PATH);
    let mut mutated_schema = fs::read_to_string(&schema_path).expect("read schema");
    mutated_schema.push(' ');
    fs::write(&schema_path, mutated_schema).expect("write mutated schema");

    let mod_report = check_workspace(root).expect("check mutated schema");
    assert_eq!(mod_report.modified, vec![PROTOCOL_SCHEMA_RELATIVE_PATH]);
    let status = Command::new(bin)
        .args(["--check", "--root"])
        .arg(root)
        .status()
        .expect("run --check on mutated schema");
    assert!(!status.success(), "--check must fail on mutated schema");

    // Re-export restores clean state; mutate a generated Dart file -> `--check` must fail.
    let _ = export_to_workspace(root).expect("re-export");
    let dart_rpc = root.join(format!("{DART_SRC_RELATIVE_DIR}/rpc.dart"));
    let mut mutated_dart = fs::read_to_string(&dart_rpc).expect("read rpc.dart");
    mutated_dart.push_str("\n// drift\n");
    fs::write(&dart_rpc, mutated_dart).expect("write mutated rpc.dart");

    let dart_report = check_workspace(root).expect("check mutated dart");
    assert_eq!(
        dart_report.modified,
        vec![format!("{DART_SRC_RELATIVE_DIR}/rpc.dart")]
    );
    let status = Command::new(bin)
        .args(["--check", "--root"])
        .arg(root)
        .status()
        .expect("run --check on mutated dart");
    assert!(!status.success(), "--check must fail on mutated Dart file");

    // Add an unexpected stale generated Dart file -> `--check` must flag it, re-export cleans it.
    let _ = export_to_workspace(root).expect("re-export");
    let stale = root.join(format!("{DART_SRC_RELATIVE_DIR}/stale_legacy.dart"));
    fs::write(&stale, "// stale\n").expect("write stale dart file");

    let stale_report = check_workspace(root).expect("check stale dart");
    assert_eq!(
        stale_report.unexpected,
        vec![format!("{DART_SRC_RELATIVE_DIR}/stale_legacy.dart")]
    );
    let status = Command::new(bin)
        .args(["--check", "--root"])
        .arg(root)
        .status()
        .expect("run --check with stale dart file");
    assert!(!status.success(), "--check must fail on stale Dart file");

    let _ = export_to_workspace(root).expect("cleanup re-export");
    assert!(!stale.exists(), "re-export must remove stale Dart files");
    assert!(
        check_workspace(root).expect("final check").is_clean(),
        "workspace must be clean after cleanup re-export"
    );
}

#[test]
fn protocol_v1_golden_fixture_roundtrips_and_validates_forward_compatibility() {
    let raw = include_str!("../fixtures/protocol-v1-golden.json");
    let fixture: Value = serde_json::from_str(raw).expect("parse protocol-v1-golden.json");

    // 1. Version & protocol constants
    assert_eq!(fixture["version"], PROTOCOL_VERSION);
    let c = &fixture["constants"];
    assert_eq!(c["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(c["minProtocolVersion"], MIN_PROTOCOL_VERSION);
    assert_eq!(c["maxProtocolVersion"], MAX_PROTOCOL_VERSION);
    assert_eq!(c["jsonrpcVersion"], JSONRPC_VERSION);
    assert_eq!(c["maxNoiseCiphertextBytes"], MAX_NOISE_CIPHERTEXT_BYTES);
    assert_eq!(c["noiseAeadTagBytes"], NOISE_AEAD_TAG_BYTES);
    assert_eq!(c["maxNoisePlaintextBytes"], MAX_NOISE_PLAINTEXT_BYTES);
    assert_eq!(c["fragmentHeaderBytes"], FRAGMENT_HEADER_BYTES);
    assert_eq!(c["maxFragmentChunkBytes"], MAX_FRAGMENT_CHUNK_BYTES);
    assert_eq!(c["mobileMaxMessageBytes"], MOBILE_MAX_MESSAGE_BYTES);
    assert_eq!(c["desktopMaxMessageBytes"], DESKTOP_MAX_MESSAGE_BYTES);
    assert_eq!(c["noiseProtocolName"], NOISE_PROTOCOL_NAME);
    assert_eq!(
        c["noiseDefaultPrologue"],
        std::str::from_utf8(NOISE_DEFAULT_PROLOGUE).expect("utf8")
    );
    assert_eq!(
        c["pairingCheckDomain"],
        std::str::from_utf8(PAIRING_CHECK_DOMAIN).expect("utf8")
    );

    // 2. Error codes & method catalogs
    let error_codes = fixture["errorCodes"].as_array().expect("errorCodes");
    assert_eq!(error_codes.len(), 14);
    for code_val in error_codes {
        let parsed: ErrorCode = serde_json::from_value(code_val.clone()).expect("ErrorCode");
        assert_ne!(parsed, ErrorCode::Unknown);
        assert_eq!(serde_json::to_value(parsed).expect("ser"), *code_val);
    }

    let admin_codes = fixture["adminErrorCodes"]
        .as_array()
        .expect("adminErrorCodes");
    assert_eq!(admin_codes.len(), 6);
    for code_val in admin_codes {
        let parsed: AdminErrorCode =
            serde_json::from_value(code_val.clone()).expect("AdminErrorCode");
        assert_eq!(serde_json::to_value(parsed).expect("ser"), *code_val);
    }

    let shared_methods: Vec<&str> = fixture["methods"]["shared"]
        .as_array()
        .expect("shared methods")
        .iter()
        .map(|v| v.as_str().expect("str"))
        .collect();
    assert_eq!(shared_methods, MOBILE_ALLOWED_METHODS);

    let desktop_methods: Vec<&str> = fixture["methods"]["desktopOnly"]
        .as_array()
        .expect("desktopOnly methods")
        .iter()
        .map(|v| v.as_str().expect("str"))
        .collect();
    assert_eq!(desktop_methods, DESKTOP_ONLY_METHODS);

    let admin_methods: Vec<&str> = fixture["methods"]["admin"]
        .as_array()
        .expect("admin methods")
        .iter()
        .map(|v| v.as_str().expect("str"))
        .collect();
    assert_eq!(admin_methods, ADMIN_METHODS);

    let reserved_ns: Vec<&str> = fixture["methods"]["reservedExtensionNamespaces"]
        .as_array()
        .expect("reservedExtensionNamespaces")
        .iter()
        .map(|v| v.as_str().expect("str"))
        .collect();
    assert_eq!(reserved_ns, RESERVED_EXTENSION_NAMESPACES);

    // 3. JSON-RPC 2.0 messages
    for case in fixture["rpcMessages"].as_array().expect("rpcMessages") {
        let name = case["name"].as_str().expect("name");
        let msg: RpcMessage = assert_roundtrip(name, &case["value"]);
        msg.validate()
            .unwrap_or_else(|e| panic!("rpcMessage `{name}` failed validation: {e}"));
    }

    // 4. Domain entities
    let domain = &fixture["domain"];
    for case in domain["projects"].as_array().expect("projects") {
        let _: ProjectSummary = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    for case in domain["threads"].as_array().expect("threads") {
        let _: ThreadSummary = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    for case in domain["runs"].as_array().expect("runs") {
        let _: RunSummary = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    let thread_events = domain["threadEvents"].as_array().expect("threadEvents");
    assert_eq!(
        thread_events.len(),
        19,
        "golden fixture must cover all 19 canonical ThreadEventPayload variants"
    );
    for case in thread_events {
        let ev: ThreadEvent = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
        assert_ne!(ev.payload, ThreadEventPayload::Unknown);
    }
    for case in domain["pendingRequests"]
        .as_array()
        .expect("pendingRequests")
    {
        let _: PendingRequestView =
            assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    let host_events = domain["hostEvents"].as_array().expect("hostEvents");
    assert_eq!(
        host_events.len(),
        8,
        "golden fixture must cover all 8 HostEvent variants"
    );
    for case in host_events {
        let _: HostEvent = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    let _: DeviceSummary = assert_roundtrip("deviceSummary", &domain["deviceSummary"]);
    let _: HostSummary = assert_roundtrip("hostSummary", &domain["hostSummary"]);
    let option: AgentInstanceOption =
        assert_roundtrip("agentInstanceOption", &domain["agentInstanceOption"]);
    let mut old = domain["agentInstanceOption"].clone();
    old.as_object_mut().unwrap().remove("enabled");
    let legacy: AgentInstanceOption = serde_json::from_value(old).unwrap();
    assert!(option.is_selectable() && legacy.is_selectable());
    assert_eq!(serde_json::to_value(legacy).unwrap()["enabled"], true);
    let _: WorktreeSummary = assert_roundtrip("worktreeSummary", &domain["worktreeSummary"]);
    let _: CheckpointSummary = assert_roundtrip("checkpointSummary", &domain["checkpointSummary"]);
    let _: CommandReceipt = assert_roundtrip("commandReceipt", &domain["commandReceipt"]);

    // 5. Method payloads
    for case in fixture["methodPayloads"]
        .as_array()
        .expect("methodPayloads")
    {
        let ty = case["type"].as_str().expect("type");
        let val = &case["value"];
        match ty {
            "HostStatusResult" => {
                let _: HostStatusResult = assert_roundtrip(ty, val);
            }
            "RelayAcknowledgeParams" => {
                let _: RelayAcknowledgeParams = assert_roundtrip(ty, val);
            }
            "RelayAcknowledgeResult" => {
                let _: RelayAcknowledgeResult = assert_roundtrip(ty, val);
            }
            "ProjectListParams" => {
                let _: ProjectListParams = assert_roundtrip(ty, val);
            }
            "ProjectListResult" => {
                let _: ProjectListResult = assert_roundtrip(ty, val);
            }
            "ThreadListParams" => {
                let _: ThreadListParams = assert_roundtrip(ty, val);
            }
            "ThreadDraftOptionsResult" => {
                let _: ThreadDraftOptionsResult = assert_roundtrip(ty, val);
            }
            "ThreadCreateParams" => {
                let _: ThreadCreateParams = assert_roundtrip(ty, val);
            }
            "ThreadUpdateParams" => {
                let _: ThreadUpdateParams = assert_roundtrip(ty, val);
            }
            "ThreadSubscribeParams" => {
                let _: ThreadSubscribeParams = assert_roundtrip(ty, val);
            }
            "ThreadSubscribeResult" => {
                let _: ThreadSubscribeResult = assert_roundtrip(ty, val);
            }
            "ThreadEventsParams" => {
                let _: ThreadEventsParams = assert_roundtrip(ty, val);
            }
            "RunStartParams" => {
                let _: RunStartParams = assert_roundtrip(ty, val);
            }
            "RunStartResult" => {
                let _: RunStartResult = assert_roundtrip(ty, val);
            }
            "RunInterruptParams" => {
                let _: RunInterruptParams = assert_roundtrip(ty, val);
            }
            "RunInterruptResult" => {
                let _: RunInterruptResult = assert_roundtrip(ty, val);
            }
            "RunSteerParams" => {
                let _: RunSteerParams = assert_roundtrip(ty, val);
            }
            "RunSteerResult" => {
                let _: RunSteerResult = assert_roundtrip(ty, val);
            }
            "ThreadRewindParams" => {
                let _: ThreadRewindParams = assert_roundtrip(ty, val);
            }
            "ThreadRewindResult" => {
                let _: ThreadRewindResult = assert_roundtrip(ty, val);
            }
            "ThreadForkParams" => {
                let _: ThreadForkParams = assert_roundtrip(ty, val);
            }
            "ThreadCompactParams" => {
                let _: ThreadCompactParams = assert_roundtrip(ty, val);
            }
            "ThreadCompactResult" => {
                let _: ThreadCompactResult = assert_roundtrip(ty, val);
            }
            "ThreadRewoundParams" => {
                let _: ThreadRewoundParams = assert_roundtrip(ty, val);
            }
            "RunRespondApprovalParams" => {
                let _: RunRespondApprovalParams = assert_roundtrip(ty, val);
            }
            "RunRespondApprovalResult" => {
                let _: RunRespondApprovalResult = assert_roundtrip(ty, val);
            }
            "RunAnswerQuestionParams" => {
                let _: RunAnswerQuestionParams = assert_roundtrip(ty, val);
            }
            "RunAnswerQuestionResult" => {
                let _: RunAnswerQuestionResult = assert_roundtrip(ty, val);
            }
            "ThreadDeltaParams" => {
                let _: ThreadDeltaParams = assert_roundtrip(ty, val);
            }
            "RequestResolvedParams" => {
                let _: RequestResolvedParams = assert_roundtrip(ty, val);
            }
            "CheckpointDiffParams" => {
                let _: CheckpointDiffParams = assert_roundtrip(ty, val);
            }
            "CheckpointDiffResult" => {
                let _: CheckpointDiffResult = assert_roundtrip(ty, val);
            }
            "PairingStartParams" => {
                let _: PairingStartParams = assert_roundtrip(ty, val);
            }
            "PairingViewResult" => {
                let _: PairingViewResult = assert_roundtrip(ty, val);
            }
            "AgentConfigureParams" => {
                let _: AgentConfigureParams = assert_roundtrip(ty, val);
            }
            "SkillListResult" => {
                let _: SkillListResult = assert_roundtrip(ty, val);
            }
            "AgentProbeResult" => {
                let _: AgentProbeResult = assert_roundtrip(ty, val);
            }
            "AcpRegistryListResult" => {
                let _: AcpRegistryListResult = assert_roundtrip(ty, val);
            }
            "AgentUsageCheckParams" => {
                let _: AgentUsageCheckParams = assert_roundtrip(ty, val);
            }
            "AgentUsageCheckResult" => {
                let _: AgentUsageCheckResult = assert_roundtrip(ty, val);
            }
            "PushRegisterParams" => {
                let _: PushRegisterParams = assert_roundtrip(ty, val);
            }
            "PushRegisterResult" => {
                let _: PushRegisterResult = assert_roundtrip(ty, val);
            }
            "PushUnregisterParams" => {
                let _: PushUnregisterParams = assert_roundtrip(ty, val);
            }
            "PushUnregisterResult" => {
                let _: PushUnregisterResult = assert_roundtrip(ty, val);
            }
            "TerminalOpenParams" => {
                let _: TerminalOpenParams = assert_roundtrip(ty, val);
            }
            "TerminalOpenResult" => {
                let _: TerminalOpenResult = assert_roundtrip(ty, val);
            }
            "TerminalOutputNotification" => {
                let _: TerminalOutputNotification = assert_roundtrip(ty, val);
            }
            "TerminalExitNotification" => {
                let _: TerminalExitNotification = assert_roundtrip(ty, val);
            }
            other => panic!("unhandled methodPayload type `{other}` in golden fixture"),
        }
    }

    // 6. Pairing payloads & handshake frames
    let pairing = &fixture["pairing"];
    let mobile_pair: MobilePairPayload =
        assert_roundtrip("mobilePairPayload", &pairing["mobilePairPayload"]);
    mobile_pair
        .validate(Some(1_796_022_900_000), false)
        .expect("valid golden mobilePairPayload");

    for case in pairing["desktopPairPayloads"]
        .as_array()
        .expect("desktopPairPayloads")
    {
        let desktop_pair: DesktopPairPayload =
            assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
        desktop_pair
            .validate(Some(1_796_022_900_000), false)
            .expect("valid golden desktopPairPayload");
    }
    for case in pairing["noiseMsg0Payloads"]
        .as_array()
        .expect("noiseMsg0Payloads")
    {
        let _: NoiseMsg0Payload = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    for case in pairing["noiseMsg1Payloads"]
        .as_array()
        .expect("noiseMsg1Payloads")
    {
        let _: NoiseMsg1Payload = assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }
    let handshake_frames = pairing["handshakeControlFrames"]
        .as_array()
        .expect("handshakeControlFrames");
    assert_eq!(
        handshake_frames.len(),
        8,
        "golden fixture must cover all 8 HandshakeControlFrame variants"
    );
    for case in handshake_frames {
        let _: HandshakeControlFrame =
            assert_roundtrip(case["name"].as_str().unwrap(), &case["value"]);
    }

    // 7. Admin contracts
    let admin = &fixture["admin"];
    let _: HostLockRecord = assert_roundtrip("hostLockRecord", &admin["hostLockRecord"]);
    let _: AdminRequest = assert_roundtrip("adminRequest", &admin["adminRequest"]);
    let _: AdminResponse = assert_roundtrip("adminResponseOk", &admin["adminResponseOk"]);
    let _: AdminResponse = assert_roundtrip("adminResponseErr", &admin["adminResponseErr"]);
    let _: HostStopParams = assert_roundtrip("hostStopParams", &admin["hostStopParams"]);
    let _: HostStopResult = assert_roundtrip("hostStopResult", &admin["hostStopResult"]);

    // 8. Forward-compatible cases (unknown fields & unknown error/event codes)
    for case in fixture["forwardCompatibleCases"]
        .as_array()
        .expect("forwardCompatibleCases")
    {
        let name = case["name"].as_str().unwrap();
        let ty = case["type"].as_str().unwrap();
        let raw_val = case["raw"].clone();
        match ty {
            "RpcMessage" => {
                let msg: RpcMessage = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                msg.validate().expect("valid forward rpc message");
            }
            "RpcFailure" => {
                let fail: RpcFailure = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                assert_eq!(fail.error.code, ErrorCode::Unknown);
                fail.validate().expect("valid forward rpc failure");
            }
            "ProjectSummary" => {
                let proj: ProjectSummary = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                assert_eq!(proj.name, "future-repo");
            }
            "ThreadSummary" => {
                let thread: ThreadSummary = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                assert_eq!(thread.title, "Forward compat thread");
            }
            "ThreadEvent" => {
                let ev: ThreadEvent = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                assert_eq!(ev.payload, ThreadEventPayload::Unknown);
            }
            "HandshakeControlFrame" => {
                let frame: HandshakeControlFrame = serde_json::from_value(raw_val)
                    .unwrap_or_else(|e| panic!("forward case `{name}` failed: {e}"));
                match frame {
                    HandshakeControlFrame::SessionWelcome {
                        capabilities,
                        lan_addresses,
                        extensions,
                        ..
                    } => {
                        assert!(capabilities.is_empty());
                        assert!(lan_addresses.is_empty());
                        assert_eq!(extensions, serde_json::json!({}));
                    }
                    other => panic!("expected SessionWelcome, got {other:?}"),
                }
            }
            other => panic!("unhandled forward-compat type `{other}`"),
        }
    }
}
