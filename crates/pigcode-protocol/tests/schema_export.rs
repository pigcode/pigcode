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
        "KbId",
        "KbSnapshotId",
        "KbTrashId",
        "KbAgentPolicy",
        "KbNoteChangeKind",
        "KbSchemaChangeKind",
        "KbSummary",
        "KbNoteType",
        "KbFieldDef",
        "KbFieldKind",
        "KbSelectOption",
        "KbPropertyDiagnostic",
        "KbDiagnosticKind",
        "KbDataView",
        "KbViewLayout",
        "KbFilterExpr",
        "KbSortRule",
        "KbViewQueryResult",
        "KbGraphNode",
        "KbGraphEdge",
        "KbGraphResult",
        "KbBacklinkItem",
        "KbOutlinkItem",
        "KbSearchQuery",
        "KbSearchHit",
        "KbSearchPassage",
        "KbMentionScope",
        "KbSnapshotSummary",
        "KbTrashItem",
        "KbTreeNode",
        "KbNoteDetail",
        "KbNoteSummary",
        "KbConflictDetail",
        "KbAssetUploadChunkParams",
        "KbAssetReadChunkResult",
        "KbDistillDraft",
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
    assert_eq!(files_a.len(), 10, "expected barrel + 9 src dart files");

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
        notifications::KB_CHANGED,
        notifications::KB_NOTE_CHANGED,
        notifications::KB_SCHEMA_CHANGED,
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
    assert_eq!(empty_report.missing.len(), 11);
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
        11,
        "golden fixture must cover all 11 HostEvent variants"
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

#[test]
fn kb_methods_role_authorization_and_mobile_redaction_are_strictly_enforced() {
    use pigcode_protocol::kb::{
        KbAgentPolicy, KbChangeKind, KbChangedParams, KbId, KbProjectMount, KbSummary,
    };
    use pigcode_protocol::methods::{desktop_only, shared};
    use pigcode_protocol::{DeviceRole, HostId, ProjectId, authorize_method};

    // Every Desktop-only KB method MUST return Ok for Desktop and Forbidden for Mobile.
    let kb_desktop_only = [
        desktop_only::KB_CREATE,
        desktop_only::KB_REGISTER,
        desktop_only::KB_UNREGISTER,
        desktop_only::KB_CONFIGURE,
        desktop_only::KB_MOUNT_PROJECT,
        desktop_only::KB_UNMOUNT_PROJECT,
        desktop_only::KB_REINDEX,
        desktop_only::KB_IMPORT_EXTERNAL,
        desktop_only::KB_ASK_INSTALL,
        desktop_only::KB_SETUP_PREVIEW,
        desktop_only::KB_SETUP_CONFIRM,
    ];
    assert_eq!(kb_desktop_only.len(), 11);
    for method in kb_desktop_only {
        assert_eq!(
            authorize_method(DeviceRole::Desktop, method),
            Ok(()),
            "desktop must be authorized for {method}"
        );
        assert_eq!(
            authorize_method(DeviceRole::Mobile, method),
            Err(ErrorCode::Forbidden),
            "mobile MUST be forbidden from {method}"
        );
    }

    // Every shared KB method MUST return Ok for BOTH Desktop and Mobile.
    let kb_shared = [
        shared::KB_LIST,
        shared::KB_TREE,
        shared::KB_SUBSCRIBE,
        shared::KB_UNSUBSCRIBE,
        shared::KB_NOTE_READ,
        shared::KB_NOTE_CREATE,
        shared::KB_NOTE_UPDATE,
        shared::KB_NOTE_RENAME,
        shared::KB_NOTE_DELETE,
        shared::KB_NOTE_RESTORE,
        shared::KB_TRASH_LIST,
        shared::KB_TRASH_PURGE,
        shared::KB_HISTORY_LIST,
        shared::KB_HISTORY_DIFF,
        shared::KB_HISTORY_RESTORE,
        shared::KB_SEARCH,
        shared::KB_LINKS_BACKLINKS,
        shared::KB_LINKS_OUTLINKS,
        shared::KB_GRAPH_LOCAL,
        shared::KB_GRAPH_GLOBAL,
        shared::KB_TYPE_LIST,
        shared::KB_TYPE_UPSERT,
        shared::KB_TYPE_DELETE,
        shared::KB_VIEW_LIST,
        shared::KB_VIEW_QUERY,
        shared::KB_VIEW_UPSERT,
        shared::KB_VIEW_DELETE,
        shared::KB_TEMPLATE_LIST,
        shared::KB_TEMPLATE_APPLY,
        shared::KB_DAILY_OPEN,
        shared::KB_BOOKMARKS_LIST,
        shared::KB_BOOKMARKS_SET,
        shared::KB_CAPTURE,
        shared::KB_TASK_LIST,
        shared::KB_TASK_SET_CHECKED,
        shared::KB_TASK_SET_DUE,
        shared::KB_ASSET_UPLOAD_CHUNK,
        shared::KB_ASSET_READ_CHUNK,
        shared::KB_DISTILL_PREVIEW,
        shared::KB_DISTILL_COMMIT,
        shared::KB_ASK_STATUS,
        shared::KB_ASK_PREPARE,
        shared::KB_ASK_ANSWER,
        shared::KB_ASK_OPEN,
        shared::KB_ASK_RELEASE,
        shared::KB_MANUAL_TARGETS,
        shared::KB_MANUAL_OUTLINE,
        shared::KB_MANUAL_REVIEW,
        shared::KB_MANUAL_COMMIT,
        shared::KB_MANUAL_REVERT,
        shared::KB_MANUAL_RELEASE,
        shared::KB_MANUAL_REFINE,
        shared::KB_REVIEW_LIST,
        shared::KB_REVIEW_VERIFY,
        shared::KB_REVIEW_REMOVE,
        shared::KB_REVIEW_CASE,
        shared::KB_REVIEW_FILES,
        shared::KB_BOARD_PAGE,
    ];
    assert_eq!(kb_shared.len(), 58);
    let registered = MOBILE_ALLOWED_METHODS
        .iter()
        .copied()
        .filter(|m| m.starts_with("kb."))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        registered,
        kb_shared.into_iter().collect(),
        "cover every shared KB method"
    );
    for method in kb_shared {
        assert_eq!(
            authorize_method(DeviceRole::Desktop, method),
            Ok(()),
            "desktop must be authorized for {method}"
        );
        assert_eq!(
            authorize_method(DeviceRole::Mobile, method),
            Ok(()),
            "mobile must be authorized for {method}"
        );
    }

    // KbSummary::for_role MUST strictly redact rootPath for Mobile and preserve for Desktop.
    let summary = KbSummary {
        id: KbId("kb_01JXYZ9A8B7C6D5E4F3G2H1J0K".into()),
        host_id: HostId("local".into()),
        name: "Engineering KB".into(),
        root_path: Some("/Users/dev/notes/engineering".into()),
        description: "ADRs and architecture specs".into(),
        global_enabled: true,
        default_agent_policy: KbAgentPolicy::ApprovalWrite,
        trash_retention_days: 30,
        has_meta_layer: true,
        inbox_dir: None,
        manifest: None,
        note_count: 128,
        review_counts: Vec::new(),
        mounted_projects: vec![KbProjectMount {
            project_id: ProjectId("proj_1".into()),
            agent_policy_override: Some(KbAgentPolicy::AutoWrite),
            mounted_at: "2026-12-07T10:00:00Z".into(),
        }],
        created_at: "2026-12-07T09:00:00Z".into(),
        updated_at: "2026-12-07T12:00:00Z".into(),
    };

    let desktop_summary = summary.for_role(DeviceRole::Desktop);
    assert_eq!(
        desktop_summary.root_path.as_deref(),
        Some("/Users/dev/notes/engineering")
    );

    let mobile_summary = summary.for_role(DeviceRole::Mobile);
    assert_eq!(mobile_summary.root_path, None);
    let mobile_json = serde_json::to_string(&mobile_summary).expect("serialize mobile KbSummary");
    assert!(!mobile_json.contains("rootPath"));
    assert!(!mobile_json.contains("/Users/dev"));

    let changed = KbChangedParams {
        kb_id: summary.id.clone(),
        kind: KbChangeKind::Updated,
        kb: Some(summary),
        indexed_notes: Some(120),
        total_notes: Some(128),
    };
    let mobile_changed = changed.for_role(DeviceRole::Mobile);
    assert_eq!(
        mobile_changed
            .kb
            .as_ref()
            .and_then(|k| k.root_path.as_ref()),
        None
    );
    let mobile_changed_json = serde_json::to_string(&mobile_changed).expect("serialize changed");
    assert!(!mobile_changed_json.contains("rootPath"));
    assert!(!mobile_changed_json.contains("/Users/dev"));
}

#[test]
fn kb_all_dtos_enums_rpc_payloads_and_noise_chunk_budget_roundtrip() {
    use base64::Engine as _;
    use pigcode_protocol::kb::*;
    use pigcode_protocol::{
        DeviceRole, HostId, ProjectId, RpcRequest, RpcSuccess, RunId, ThreadId,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    fn rt<T>(val: &T) -> Value
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let encoded = serde_json::to_value(val).expect("serialize KB DTO");
        let decoded: T = serde_json::from_value(encoded.clone()).expect("deserialize KB DTO");
        assert_eq!(&decoded, val, "roundtrip mismatch");
        encoded
    }

    // 1. Canonical enum wire representations
    assert_eq!(rt(&KbAgentPolicy::ReadOnly), json!("read_only"));
    assert_eq!(rt(&KbAgentPolicy::ApprovalWrite), json!("approval_write"));
    assert_eq!(rt(&KbAgentPolicy::AutoWrite), json!("auto_write"));
    assert_eq!(rt(&KbNoteChangeKind::Created), json!("created"));
    assert_eq!(rt(&KbNoteChangeKind::Updated), json!("updated"));
    assert_eq!(rt(&KbNoteChangeKind::Renamed), json!("renamed"));
    assert_eq!(rt(&KbNoteChangeKind::Deleted), json!("deleted"));
    assert_eq!(rt(&KbNoteChangeKind::Restored), json!("restored"));
    assert_eq!(rt(&KbNoteChangeKind::External), json!("external"));
    assert_eq!(rt(&KbSchemaChangeKind::Manifest), json!("manifest"));
    assert_eq!(rt(&KbSchemaChangeKind::NoteType), json!("note_type"));
    assert_eq!(rt(&KbSchemaChangeKind::DataView), json!("data_view"));
    assert_eq!(rt(&KbSchemaChangeKind::Template), json!("template"));
    assert_eq!(rt(&KbFieldKind::MultiSelect), json!("multi_select"));
    assert_eq!(
        rt(&KbDiagnosticKind::BrokenRelation),
        json!("broken_relation")
    );
    assert_eq!(rt(&KbViewLayout::Board), json!("board"));
    assert_eq!(rt(&KbFilterOp::WithinDays), json!("within_days"));
    assert_eq!(rt(&KbFilterOp::In), json!("in"));
    assert_eq!(rt(&KbSortDirection::Desc), json!("desc"));
    assert_eq!(rt(&KbLinkKind::MarkdownLink), json!("markdown_link"));
    assert_eq!(rt(&KbAnchorKind::Heading), json!("heading"));
    assert_eq!(
        rt(&KbSnapshotReason::RenameRefactor),
        json!("rename_refactor")
    );
    assert_eq!(rt(&KbTrashItemKind::Note), json!("note"));
    assert_eq!(rt(&KbTreeNodeKind::Folder), json!("folder"));
    assert_eq!(rt(&KbAssetStrategy::CentralFolder), json!("central_folder"));
    assert_eq!(
        rt(&KbImportSourceKind::ObsidianVault),
        json!("obsidian_vault")
    );

    let kb_id = KbId("kb_01JXYZ9A8B7C6D5E4F3G2H1J0K".into());
    let snap_id = KbSnapshotId("snap_01JXYZ9A8B7C6D5E4F3G2H1J0K".into());
    let trash_id = KbTrashId("tr_01JXYZ9A8B7C6D5E4F3G2H1J0K".into());

    let summary = KbSummary {
        id: kb_id.clone(),
        host_id: HostId("local".into()),
        name: "Engineering KB".into(),
        root_path: Some("/Users/dev/kb".into()),
        description: "Specs and ADRs".into(),
        global_enabled: true,
        default_agent_policy: KbAgentPolicy::ApprovalWrite,
        trash_retention_days: 30,
        has_meta_layer: true,
        inbox_dir: None,
        manifest: None,
        note_count: 10,
        review_counts: Vec::new(),
        mounted_projects: vec![KbProjectMount {
            project_id: ProjectId("proj_1".into()),
            agent_policy_override: Some(KbAgentPolicy::ReadOnly),
            mounted_at: "2026-12-07T10:00:00Z".into(),
        }],
        created_at: "2026-12-07T10:00:00Z".into(),
        updated_at: "2026-12-07T12:00:00Z".into(),
    };
    let manifest = KbManifest {
        schema_version: KB_SCHEMA_VERSION,
        format: "pigcode-kb/v1".into(),
        name: "Engineering KB".into(),
        description: "Specs and ADRs".into(),
        assets: KbAssetConfig {
            strategy: KbAssetStrategy::CentralFolder,
            dir: "assets".into(),
            dedup_by_hash: false,
        },
        daily_notes: KbDailyNotesConfig {
            enabled: true,
            dir: "daily".into(),
            filename_pattern: "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".into(),
            template: Some("daily".into()),
        },
        inbox: KbInboxConfig {
            enabled: true,
            dir: "inbox".into(),
        },
        links: KbLinksConfig {
            auto_update_on_rename: true,
        },
        ignore_globs: vec![".git/**".into(), "target/**".into()],
    };
    rt(&manifest);
    let mut with_manifest = summary.clone();
    with_manifest.manifest = Some(Box::new(manifest.clone()));
    assert!(
        with_manifest
            .for_role(DeviceRole::Mobile)
            .manifest
            .is_none()
    );
    assert_eq!(
        with_manifest
            .for_role(DeviceRole::Desktop)
            .manifest
            .as_deref(),
        Some(&manifest)
    );

    // 2. Schema, diagnostics, tree, note, conflict
    let note_type = KbNoteType {
        schema_version: KB_SCHEMA_VERSION,
        slug: "adr".into(),
        name: "ADR".into(),
        icon: Some("scale".into()),
        color: Some("amber".into()),
        default_folder: Some("adr".into()),
        default_template: Some("adr".into()),
        fields: vec![KbFieldDef {
            key: "status".into(),
            label: "Status".into(),
            kind: KbFieldKind::Select,
            required: true,
            multiple: false,
            default_value: Some(json!("proposed")),
            options: vec![KbSelectOption {
                value: "accepted".into(),
                label: "Accepted".into(),
                color: Some("emerald".into()),
            }],
            target_types: Vec::new(),
            description: Some("Decision status".into()),
        }],
    };
    rt(&note_type);

    let diag = KbPropertyDiagnostic {
        field_key: "status".into(),
        kind: KbDiagnosticKind::UnknownOption,
        message: "Unknown option 'draft'".into(),
        raw_value: Some(json!("draft")),
        suggested_fix: Some("Use 'proposed'".into()),
    };
    let source = KbNoteSource {
        selected_seq: None,
        final_seq: None,
        item_seqs: Vec::new(),
        partial: None,
        host_id: Some(HostId("local".into())),
        project_id: Some(ProjectId("proj_1".into())),
        thread_id: Some(ThreadId("th_1".into())),
        run_id: Some(RunId("run_1".into())),
    };
    let note_summary = KbNoteSummary {
        content_sha256: None,
        note_key: "nt_01JXYZ9A8B7C6D5E4F3G2H1J0K".into(),
        note_id: Some("nt_01JXYZ9A8B7C6D5E4F3G2H1J0K".into()),
        rel_path: "adr/0003.md".into(),
        folder: "adr".into(),
        title: "ADR 0003".into(),
        note_type: Some("adr".into()),
        aliases: vec!["KB Format".into()],
        tags: vec!["architecture/kb".into()],
        revision: 3,
        byte_size: 512,
        word_count: 85,
        backlink_count: 2,
        outlink_count: 4,
        has_frontmatter: true,
        created_at: "2026-12-07T10:00:00Z".into(),
        updated_at: "2026-12-07T12:00:00Z".into(),
    };
    let note_detail = KbNoteDetail {
        summary: note_summary.clone(),
        raw_content: "---\nid: nt_01JXYZ9A8B7C6D5E4F3G2H1J0K\n---\n# ADR 0003\n".into(),
        body: "# ADR 0003\n".into(),
        content_sha256: "a".repeat(64),
        properties: BTreeMap::from([("status".into(), json!("accepted"))]),
        source: Some(source.clone()),
        diagnostics: vec![diag.clone()],
        anchors: vec![KbAnchor {
            kind: KbAnchorKind::Heading,
            anchor_id: "adr-0003".into(),
            label: "ADR 0003".into(),
            level: Some(1),
            line_no: 4,
        }],
    };
    rt(&note_detail);

    let conflict = KbConflictDetail {
        kb_id: kb_id.clone(),
        note_key: note_summary.note_key.clone(),
        rel_path: note_summary.rel_path.clone(),
        expected_revision: 2,
        current_revision: 3,
        remote_note: note_detail.clone(),
    };
    rt(&conflict);

    let tree_node = KbTreeNode {
        content_sha256: None,
        kind: KbTreeNodeKind::Folder,
        name: "adr".into(),
        rel_path: "adr".into(),
        note_key: None,
        note_id: None,
        title: None,
        note_type: None,
        mime_type: None,
        byte_size: None,
        updated_at: None,
        children: vec![KbTreeNode {
            content_sha256: None,
            kind: KbTreeNodeKind::Note,
            name: "0003.md".into(),
            rel_path: "adr/0003.md".into(),
            note_key: Some(note_summary.note_key.clone()),
            note_id: note_summary.note_id.clone(),
            title: Some("ADR 0003".into()),
            note_type: Some("adr".into()),
            mime_type: None,
            byte_size: Some(512),
            updated_at: Some("2026-12-07T12:00:00Z".into()),
            children: Vec::new(),
        }],
    };
    rt(&tree_node);

    // 3. Declarative Filter AST & Data Views
    let filter = KbFilterExpr::And {
        conditions: vec![
            KbFilterExpr::Condition {
                field: "status".into(),
                cmp: KbFilterOp::Neq,
                value: Some(json!("deprecated")),
            },
            KbFilterExpr::Not {
                condition: Box::new(KbFilterExpr::Or {
                    conditions: vec![KbFilterExpr::Condition {
                        field: "$tags".into(),
                        cmp: KbFilterOp::IsEmpty,
                        value: None,
                    }],
                }),
            },
        ],
    };
    let filter_val = rt(&filter);
    assert_eq!(filter_val["kind"], "and");
    assert_eq!(filter_val["conditions"][0]["kind"], "condition");
    assert_eq!(filter_val["conditions"][1]["kind"], "not");

    let view = KbDataView {
        schema_version: KB_SCHEMA_VERSION,
        slug: "adr-board".into(),
        name: "ADR Board".into(),
        layout: KbViewLayout::Board,
        source: KbViewSource {
            note_types: vec!["adr".into()],
            folder_prefix: None,
            tags: Vec::new(),
        },
        filter: Some(filter.clone()),
        sort: vec![KbSortRule {
            field: "$updated_at".into(),
            dir: KbSortDirection::Desc,
        }],
        group_by: Some("status".into()),
        columns: vec!["$title".into(), "status".into()],
    };
    let view_row = KbViewRow {
        note: note_summary.clone(),
        values: BTreeMap::from([("$title".into(), json!("ADR 0003"))]),
        diagnostics: vec![diag.clone()],
    };
    let view_result = KbViewQueryResult {
        view: Some(view.clone()),
        columns: vec!["$title".into(), "status".into()],
        total_count: 1,
        rows: vec![view_row.clone()],
        groups: vec![KbViewGroup {
            key: Some("accepted".into()),
            label: "Accepted".into(),
            total_count: 1,
            rows: vec![view_row],
        }],
        next_cursor: None,
    };
    rt(&view_result);

    // 4. Graph, Links, Search, History, Trash, Templates, Bookmarks, Distill, Import
    let graph = KbGraphResult {
        kb_id: kb_id.clone(),
        center_node_id: Some(note_summary.note_key.clone()),
        nodes: vec![KbGraphNode {
            id: note_summary.note_key.clone(),
            note_key: Some(note_summary.note_key.clone()),
            rel_path: Some(note_summary.rel_path.clone()),
            label: "ADR 0003".into(),
            note_type: Some("adr".into()),
            folder: Some("adr".into()),
            tags: vec!["architecture/kb".into()],
            is_ghost: false,
            degree: 2,
            cluster_id: Some("adr".into()),
        }],
        edges: vec![KbGraphEdge {
            source: note_summary.note_key.clone(),
            target: "ghost:adr-0004".into(),
            kind: KbLinkKind::Wikilink,
            weight: 1,
        }],
        clusters: vec![KbGraphCluster {
            id: "adr".into(),
            label: "ADR".into(),
            node_count: 1,
            color: Some("amber".into()),
        }],
        truncated: false,
    };
    rt(&graph);

    let snapshot = KbSnapshotSummary {
        id: snap_id.clone(),
        batch_group_id: Some("bg_1".into()),
        note_key: note_summary.note_key.clone(),
        rel_path: note_summary.rel_path.clone(),
        revision: 2,
        reason: KbSnapshotReason::RenameRefactor,
        actor: "user_desktop".into(),
        byte_size: 480,
        created_at: "2026-12-07T11:00:00Z".into(),
    };
    let trash_item = KbTrashItem {
        id: trash_id.clone(),
        item_kind: KbTrashItemKind::Note,
        original_path: "adr/0003.md".into(),
        note_id: note_summary.note_id.clone(),
        title: "ADR 0003".into(),
        byte_size: 512,
        deleted_by: "user_mobile".into(),
        deleted_at: "2026-12-07T12:30:00Z".into(),
        expires_at: "2027-01-06T12:30:00Z".into(),
    };
    let asset = KbAssetSummary {
        rel_path: "assets/arch.png".into(),
        mime_type: "image/png".into(),
        byte_size: KB_ASSET_MAX_CHUNK_BYTES as u64,
        sha256: "b".repeat(64),
    };
    let distill_draft = KbDistillDraft {
        extraction: None,
        kb_id: kb_id.clone(),
        suggested_rel_path: "inbox/distilled.md".into(),
        title: "Distilled Note".into(),
        note_type: Some("adr".into()),
        tags: vec!["kb".into()],
        properties: BTreeMap::from([("status".into(), json!("proposed"))]),
        body: "Summary".into(),
        source: source.clone(),
        diagnostics: Vec::new(),
    };

    // 5. Roundtrip every RPC Params & Result type
    rt(&KbCreateParams {
        name: "Engineering KB".into(),
        root_path: Some("/Users/dev/kb".into()),
        description: Some("Specs".into()),
        global_enabled: Some(true),
        default_agent_policy: Some(KbAgentPolicy::ReadOnly),
        trash_retention_days: Some(30),
    });
    rt(&KbCreateResult {
        kb: summary.clone(),
    });
    rt(&KbRegisterParams {
        root_path: "/Users/dev/repo/docs".into(),
        name: Some("Repo Docs".into()),
        description: None,
        global_enabled: Some(false),
        default_agent_policy: Some(KbAgentPolicy::ReadOnly),
        trash_retention_days: None,
    });
    rt(&KbRegisterResult {
        kb: summary.clone(),
    });
    rt(&KbUnregisterParams {
        kb_id: kb_id.clone(),
        delete_files: false,
        confirm_name: None,
    });
    rt(&KbUnregisterResult {
        unregistered: true,
        deleted_files: false,
    });
    rt(&KbConfigureParams {
        kb_id: kb_id.clone(),
        name: Some("Updated KB".into()),
        description: None,
        global_enabled: Some(true),
        default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
        trash_retention_days: Some(60),
        manifest: Some(manifest),
    });
    rt(&KbConfigureResult {
        kb: summary.clone(),
    });
    rt(&KbMountProjectParams {
        kb_id: kb_id.clone(),
        project_id: ProjectId("proj_1".into()),
        agent_policy_override: Some(KbAgentPolicy::AutoWrite),
    });
    rt(&KbMountProjectResult {
        kb: summary.clone(),
        mount: KbProjectMount {
            project_id: ProjectId("proj_1".into()),
            agent_policy_override: Some(KbAgentPolicy::AutoWrite),
            mounted_at: "2026-12-07T10:00:00Z".into(),
        },
    });
    rt(&KbUnmountProjectParams {
        kb_id: kb_id.clone(),
        project_id: ProjectId("proj_1".into()),
    });
    rt(&KbUnmountProjectResult {
        unmounted: true,
        kb: summary.clone(),
    });
    rt(&KbReindexParams {
        kb_id: kb_id.clone(),
        full_rebuild: true,
    });
    rt(&KbReindexResult {
        kb_id: kb_id.clone(),
        indexed_notes: 100,
        indexed_assets: 12,
        duration_ms: 18,
    });
    rt(&KbImportExternalParams {
        source_path: "/Users/dev/old-vault".into(),
        source_kind: KbImportSourceKind::ObsidianVault,
        target_name: "Migrated KB".into(),
        target_root_path: Some("/Users/dev/pigcode-kb".into()),
        global_enabled: Some(false),
        default_agent_policy: Some(KbAgentPolicy::ReadOnly),
    });
    rt(&KbImportExternalResult {
        report: KbImportReport {
            kb: summary.clone(),
            notes_imported: 200,
            assets_imported: 15,
            links_rewritten: 40,
            warnings: vec!["Skipped .obsidian/".into()],
        },
    });
    rt(&KbListParams {
        project_id: Some(ProjectId("proj_1".into())),
    });
    rt(&KbListResult {
        supports_turn_refs: true,
        kbs: vec![summary.clone()],
    });
    rt(&KbTreeParams {
        kb_id: kb_id.clone(),
        folder_prefix: Some("adr".into()),
        include_assets: Some(true),
    });
    rt(&KbTreeResult {
        kb_id: kb_id.clone(),
        root: vec![tree_node],
        total_notes: 1,
    });
    rt(&KbSubscribeParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbSubscribeResult {
        subscribed: true,
        kb_id: kb_id.clone(),
    });
    rt(&KbUnsubscribeParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbUnsubscribeResult {
        unsubscribed: true,
        kb_id: kb_id.clone(),
    });
    rt(&KbNoteReadParams {
        kb_id: kb_id.clone(),
        rel_path: Some("adr/0003.md".into()),
        note_key: None,
        anchor: Some("#adr-0003".into()),
    });
    rt(&KbNoteReadResult {
        note: note_detail.clone(),
    });
    rt(&KbNoteCreateParams {
        receipt_id: None,
        kb_id: kb_id.clone(),
        rel_path: "adr/0005.md".into(),
        title: Some("ADR 0005".into()),
        note_type: Some("adr".into()),
        body: "# ADR 0005\n".into(),
        properties: Some(BTreeMap::from([("status".into(), json!("proposed"))])),
        tags: vec!["adr".into()],
        aliases: vec!["ADR5".into()],
        source: Some(source.clone()),
    });
    rt(&KbNoteCreateResult {
        note: note_detail.clone(),
    });
    rt(&KbNoteUpdateParams {
        receipt_id: None,
        kb_id: kb_id.clone(),
        rel_path: "adr/0003.md".into(),
        base_revision: 3,
        raw_content: None,
        body: Some("# Updated\n".into()),
        properties: Some(BTreeMap::from([("status".into(), json!("accepted"))])),
        note_type: Some("adr".into()),
        expected_sha256: Some("a".repeat(64)),
        snapshot_reason: Some(KbSnapshotReason::Manual),
    });
    rt(&KbNoteUpdateResult {
        note: note_detail.clone(),
        snapshot_id: Some(snap_id.clone()),
    });
    rt(&KbNoteRenameParams {
        kb_id: kb_id.clone(),
        from_rel_path: "adr/0003.md".into(),
        to_rel_path: "adr/0003-native-format.md".into(),
        base_revision: Some(3),
        update_links: Some(true),
    });
    rt(&KbNoteRenameResult {
        note: note_detail.clone(),
        updated_backlinks: 5,
        affected_paths: vec!["README.md".into()],
        batch_group_id: Some("bg_rename_1".into()),
    });
    rt(&KbNoteDeleteParams {
        kb_id: kb_id.clone(),
        rel_path: "adr/0003.md".into(),
        base_revision: Some(3),
    });
    rt(&KbNoteDeleteResult {
        deleted: true,
        trash_item: trash_item.clone(),
        snapshot_id: Some(snap_id.clone()),
    });
    rt(&KbNoteRestoreParams {
        kb_id: kb_id.clone(),
        trash_id: trash_id.clone(),
        target_rel_path: None,
    });
    rt(&KbNoteRestoreResult {
        restored: true,
        rel_path: "adr/0003.md".into(),
        note: Some(note_detail.clone()),
    });
    rt(&KbTrashListParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbTrashListResult {
        kb_id: kb_id.clone(),
        items: vec![trash_item],
    });
    rt(&KbTrashPurgeParams {
        kb_id: kb_id.clone(),
        trash_id: Some(trash_id),
        purge_expired_only: false,
    });
    rt(&KbTrashPurgeResult { purged_count: 1 });
    rt(&KbHistoryListParams {
        kb_id: kb_id.clone(),
        note_key: Some(note_summary.note_key.clone()),
        rel_path: None,
        batch_group_id: None,
        limit: Some(20),
    });
    rt(&KbHistoryListResult {
        kb_id: kb_id.clone(),
        snapshots: vec![snapshot.clone()],
    });
    rt(&KbHistoryDiffParams {
        kb_id: kb_id.clone(),
        snapshot_id: snap_id.clone(),
        against_snapshot_id: None,
    });
    rt(&KbHistoryDiffResult {
        snapshot,
        against_snapshot_id: None,
        unified_diff: "--- a\n+++ b\n".into(),
        snapshot_content: "# Old\n".into(),
    });
    rt(&KbHistoryRestoreParams {
        kb_id: kb_id.clone(),
        snapshot_id: Some(snap_id),
        batch_group_id: None,
    });
    rt(&KbHistoryRestoreResult {
        restored_count: 1,
        restored_paths: vec!["adr/0003.md".into()],
        backup_batch_group_id: Some("bg_backup_1".into()),
    });
    rt(&KbSearchParams {
        kb_id: Some(kb_id.clone()),
        kb_ids: Vec::new(),
        query: KbSearchQuery {
            mention_scope: Some(pigcode_protocol::KbMentionScope {
                host_id: pigcode_protocol::HostId("target".into()),
                project_id: None,
            }),
            text: Some("知识库".into()),
            note_types: vec!["adr".into()],
            tags: vec!["architecture/kb".into()],
            folder_prefix: Some("adr".into()),
            filter: Some(filter),
            near_note_key: Some(note_summary.note_key.clone()),
            include_snippets: Some(false),
            match_all: Some(true),
            limit: Some(20),
            cursor: None,
        },
    });
    rt(&KbSearchResult {
        hits: vec![KbSearchHit {
            kb_id: kb_id.clone(),
            note: note_summary.clone(),
            score: 12.5,
            snippet: Some("Pigcode 知识库".into()),
            matched_fields: vec!["title".into(), "body".into()],
            matched_anchor: Some("#adr-0003".into()),
            matched_terms: vec!["知识库".into()],
            passage: Some(pigcode_protocol::KbSearchPassage {
                block_index: 3,
                block_sha256: "b".repeat(64),
                section_anchor: Some("#存储".into()),
                headings: vec!["ADR".into(), "存储".into()],
            }),
        }],
        total_count: 1,
        next_cursor: None,
    });
    rt(&KbLinksBacklinksParams {
        kb_id: kb_id.clone(),
        note_key: Some(note_summary.note_key.clone()),
        rel_path: None,
    });
    rt(&KbLinksBacklinksResult {
        kb_id: kb_id.clone(),
        note_key: note_summary.note_key.clone(),
        backlinks: vec![KbBacklinkItem {
            source_note_key: "path:README.md".into(),
            source_rel_path: "README.md".into(),
            source_title: "README".into(),
            raw_target: "adr/0003".into(),
            subpath: Some("#decision".into()),
            alias: Some("Format ADR".into()),
            kind: KbLinkKind::Wikilink,
            context_snippet: Some("See [[adr/0003#decision|Format ADR]].".into()),
            line_no: Some(12),
        }],
    });
    rt(&KbLinksOutlinksParams {
        kb_id: kb_id.clone(),
        note_key: None,
        rel_path: Some("adr/0003.md".into()),
    });
    rt(&KbLinksOutlinksResult {
        kb_id: kb_id.clone(),
        note_key: note_summary.note_key.clone(),
        outlinks: vec![KbOutlinkItem {
            raw_target: "adr/0004".into(),
            normalized_key: "adr/0004".into(),
            target_note_key: None,
            target_rel_path: None,
            target_title: None,
            subpath: None,
            alias: None,
            kind: KbLinkKind::Wikilink,
            is_ghost: true,
            byte_start: Some(10),
            byte_end: Some(22),
        }],
    });
    rt(&KbGraphLocalParams {
        kb_id: kb_id.clone(),
        note_key: Some(note_summary.note_key.clone()),
        rel_path: None,
        depth: Some(2),
        include_ghosts: Some(true),
        max_nodes: Some(100),
    });
    rt(&KbGraphGlobalParams {
        kb_id: kb_id.clone(),
        include_ghosts: Some(false),
        note_types: vec!["adr".into()],
        tags: Vec::new(),
        folder_prefix: None,
        max_nodes: Some(500),
    });
    rt(&KbTypeListParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbTypeListResult {
        kb_id: kb_id.clone(),
        types: vec![note_type.clone()],
    });
    rt(&KbTypeUpsertParams {
        kb_id: kb_id.clone(),
        note_type: note_type.clone(),
    });
    rt(&KbTypeUpsertResult {
        kb_id: kb_id.clone(),
        note_type,
    });
    rt(&KbTypeDeleteParams {
        kb_id: kb_id.clone(),
        slug: "adr".into(),
    });
    rt(&KbTypeDeleteResult {
        deleted: true,
        slug: "adr".into(),
    });
    rt(&KbViewListParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbViewListResult {
        kb_id: kb_id.clone(),
        views: vec![view.clone()],
    });
    rt(&KbViewQueryParams {
        kb_id: kb_id.clone(),
        slug: Some("adr-board".into()),
        inline_view: None,
        limit: Some(50),
        cursor: None,
    });
    rt(&KbViewUpsertParams {
        kb_id: kb_id.clone(),
        expected_view: Some(Box::new(view.clone())),
        create_only: None,
        view: view.clone(),
    });
    rt(&KbViewUpsertResult {
        kb_id: kb_id.clone(),
        view,
    });
    rt(&KbViewDeleteParams {
        kb_id: kb_id.clone(),
        slug: "adr-board".into(),
    });
    rt(&KbViewDeleteResult {
        deleted: true,
        slug: "adr-board".into(),
    });
    rt(&KbTemplateListParams {
        kb_id: kb_id.clone(),
    });
    rt(&KbTemplateListResult {
        kb_id: kb_id.clone(),
        templates: vec![KbTemplateSummary {
            slug: "daily".into(),
            name: "Daily Note".into(),
            rel_path: ".pigcode-kb/templates/daily.md".into(),
            note_type: None,
            variables: vec!["date".into(), "title".into()],
        }],
    });
    rt(&KbTemplateApplyParams {
        kb_id: kb_id.clone(),
        slug: "daily".into(),
        target_rel_path: "daily/2026/2026-12-07.md".into(),
        title: Some("2026-12-07".into()),
        variables: Some(BTreeMap::from([("project".into(), "pigcode".into())])),
        create_note: Some(true),
    });
    rt(&KbTemplateApplyResult {
        rel_path: "daily/2026/2026-12-07.md".into(),
        rendered_content: "# 2026-12-07\n".into(),
        note: Some(note_detail.clone()),
    });
    rt(&KbDailyOpenParams {
        kb_id: kb_id.clone(),
        date: Some("2026-12-07".into()),
        create_if_missing: Some(true),
    });
    rt(&KbDailyOpenResult {
        created: true,
        note: note_detail.clone(),
    });
    rt(&KbBookmarksListParams {
        kb_id: kb_id.clone(),
    });
    let bm = KbBookmarkItem {
        target: "adr/0003.md".into(),
        kind: "note".into(),
        title: Some("ADR 0003".into()),
        group: Some("Architecture".into()),
    };
    rt(&KbBookmarksListResult {
        kb_id: kb_id.clone(),
        items: vec![bm.clone()],
    });
    rt(&KbCaptureParams {
        kb_id: kb_id.clone(),
        capture_id: "83c2aacf-9c22-4134-9e79-d323d0b1adc0".into(),
        stem: Some("会议".into()),
        body: Some("记录".into()),
    });
    rt(&KbCaptureResult {
        rel_path: Some("收件箱/会议.md".into()),
    });
    rt(&KbTaskListParams {
        today: Some("2026-12-15".into()),
        due: Some("today".into()),
        kb_id: kb_id.clone(),
        query: Some("验收".into()),
        checked: Some(false),
        offset: Some(0),
        limit: Some(30),
    });
    rt(&KbTaskListResult {
        due_today: Some(1),
        overdue: Some(0),
        kb_id: kb_id.clone(),
        items: vec![KbTaskItem {
            due_date: Some("2026-12-15".into()),
            rel_path: "计划.md".into(),
            label: "验收".into(),
            checked: false,
            block_index: 1,
            line: 3,
            revision: 2,
            content_sha256: "abc".into(),
        }],
        total: 1,
        remaining: 1,
        next_offset: None,
    });
    rt(&KbTaskSetCheckedParams {
        kb_id: kb_id.clone(),
        rel_path: "计划.md".into(),
        block_index: 1,
        checked: true,
        base_revision: 2,
        expected_sha256: "abc".into(),
    });
    rt(&KbTaskSetDueParams {
        target: KbTaskSetCheckedParams {
            kb_id: kb_id.clone(),
            rel_path: "计划.md".into(),
            block_index: 1,
            checked: false,
            base_revision: 5,
            expected_sha256: "abc".into(),
        },
        due_date: Some("2026-12-15".into()),
    });
    rt(&KbTaskSetCheckedResult {
        revision: 3,
        content_sha256: "def".into(),
    });
    rt(&KbBookmarksSetParams {
        kb_id: kb_id.clone(),
        changed_note: Some(bm.target.clone()),
        items: vec![bm.clone()],
    });
    rt(&KbBookmarksSetResult {
        kb_id: kb_id.clone(),
        items: vec![bm],
    });
    rt(&KbDistillPreviewParams {
        selected_seq: None,
        plain: false,
        full_text: false,
        kb_id: kb_id.clone(),
        thread_id: ThreadId("th_1".into()),
        run_id: Some(RunId("run_1".into())),
        note_type: Some("adr".into()),
        template_slug: Some("adr".into()),
        title: Some("Distilled".into()),
        instructions: None,
    });
    rt(&KbDistillPreviewResult {
        draft: distill_draft,
    });
    rt(&KbDistillCommitParams {
        confirm_partial: false,
        kb_id: kb_id.clone(),
        rel_path: "inbox/distilled.md".into(),
        title: "Distilled".into(),
        note_type: Some("adr".into()),
        tags: vec!["kb".into()],
        properties: Some(BTreeMap::from([("status".into(), json!("proposed"))])),
        body: "Summary".into(),
        source,
    });
    rt(&KbDistillCommitResult { note: note_detail });

    // Notification payloads & HostEvent variants
    rt(&KbChangedParams {
        kb_id: kb_id.clone(),
        kind: KbChangeKind::ReindexProgress,
        kb: Some(summary),
        indexed_notes: Some(50),
        total_notes: Some(100),
    });
    rt(&KbNoteChangedParams {
        kb_id: kb_id.clone(),
        note_key: note_summary.note_key.clone(),
        rel_path: "adr/0003.md".into(),
        previous_rel_path: Some("adr/old.md".into()),
        revision: 4,
        kind: KbNoteChangeKind::Renamed,
        actor: "user_desktop".into(),
        batch_group_id: Some("bg_1".into()),
    });
    rt(&KbSchemaChangedParams {
        kb_id: kb_id.clone(),
        kind: KbSchemaChangeKind::DataView,
        slug: Some("adr-board".into()),
        removed: false,
    });

    // 6. Asset chunking fits comfortably within a SINGLE 64 KiB Noise frame (MAX_NOISE_PLAINTEXT_BYTES = 65,519)
    assert_eq!(KB_ASSET_MAX_CHUNK_BYTES, 32 * 1024);
    let max_chunk_b64 =
        base64::engine::general_purpose::STANDARD.encode(vec![0xABu8; KB_ASSET_MAX_CHUNK_BYTES]);
    let upload_chunk = KbAssetUploadChunkParams {
        kb_id: kb_id.clone(),
        upload_id: "upl_01".into(),
        file_name: "architecture-diagram.png".into(),
        mime_type: "image/png".into(),
        total_bytes: KB_ASSET_MAX_CHUNK_BYTES as u64,
        offset: 0,
        data_base64: max_chunk_b64.clone(),
        sha256: "b".repeat(64),
        is_final: true,
    };
    rt(&upload_chunk);
    let upload_req = RpcRequest::new(
        "req-kb-chunk-1",
        pigcode_protocol::methods::shared::KB_ASSET_UPLOAD_CHUNK,
        Some(serde_json::to_value(&upload_chunk).expect("val")),
    );
    let upload_wire = serde_json::to_vec(&upload_req).expect("serialize upload req");
    assert!(
        upload_wire.len() < MAX_NOISE_PLAINTEXT_BYTES,
        "max 32 KiB upload chunk RPC envelope ({} bytes) must fit inside a single Noise plaintext frame ({MAX_NOISE_PLAINTEXT_BYTES} bytes)",
        upload_wire.len()
    );

    rt(&KbAssetUploadChunkResult {
        upload_id: "upl_01".into(),
        bytes_received: KB_ASSET_MAX_CHUNK_BYTES as u64,
        completed: true,
        asset: Some(asset.clone()),
    });
    rt(&KbAssetReadChunkParams {
        kb_id,
        rel_path: "assets/arch.png".into(),
        offset: 0,
        max_bytes: Some(KB_ASSET_MAX_CHUNK_BYTES as u32),
        if_none_match_sha256: Some("b".repeat(64)),
    });
    let read_chunk_res = KbAssetReadChunkResult {
        asset,
        offset: 0,
        chunk_bytes: KB_ASSET_MAX_CHUNK_BYTES as u32,
        data_base64: max_chunk_b64,
        has_more: false,
        next_offset: None,
        not_modified: false,
    };
    rt(&read_chunk_res);
    let read_rpc = RpcSuccess::from_typed("req-kb-chunk-2", &read_chunk_res).expect("rpc");
    let read_wire = serde_json::to_vec(&read_rpc).expect("serialize read resp");
    assert!(
        read_wire.len() < MAX_NOISE_PLAINTEXT_BYTES,
        "max 32 KiB read chunk RPC envelope ({} bytes) must fit inside a single Noise plaintext frame ({MAX_NOISE_PLAINTEXT_BYTES} bytes)",
        read_wire.len()
    );
}
