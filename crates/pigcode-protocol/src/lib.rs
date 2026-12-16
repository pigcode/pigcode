//! Canonical v1 protocol types, JSON-RPC 2.0 envelopes, `snow` Noise IK transport,
//! 64 KiB framing, Relay v1 wire contract, five-stage pairing, and `host.sock` admin contracts.

pub mod admin;
pub mod bots;
pub mod credentials;
pub mod domain;
pub mod framing;
pub mod kb;
pub mod methods;
pub mod noise;
pub mod pairing;
pub mod relay;
pub mod rpc;
pub mod schema;

/// Protocol major version negotiated during `session.hello` / `session.welcome`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Minimum supported protocol version.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// Maximum supported protocol version.
pub const MAX_PROTOCOL_VERSION: u32 = 1;

/// Hard Noise ciphertext ceiling per transport frame (RFC Noise rev 34: 65,535 bytes).
pub const MAX_NOISE_CIPHERTEXT_BYTES: usize = 65_535;

/// Poly1305 AEAD authentication tag overhead per Noise transport frame.
pub const NOISE_AEAD_TAG_BYTES: usize = 16;

/// Maximum plaintext bytes carried in a single Noise transport frame (`65,535 - 16`).
pub const MAX_NOISE_PLAINTEXT_BYTES: usize = MAX_NOISE_CIPHERTEXT_BYTES - NOISE_AEAD_TAG_BYTES;

/// Fixed header overhead for fragmented Noise plaintext frames (`[0x00] || total_len || offset`).
pub const FRAGMENT_HEADER_BYTES: usize = 9;

/// Maximum payload chunk bytes carried inside one fragmented Noise frame (`65,519 - 9`).
pub const MAX_FRAGMENT_CHUNK_BYTES: usize = MAX_NOISE_PLAINTEXT_BYTES - FRAGMENT_HEADER_BYTES;

/// Maximum reassembled logical message size permitted for Mobile devices (16 MiB, with lazy
/// chunk-by-chunk allocation in `FrameReassembler` so Mobile can upload photos `<= 5 MiB` and
/// preview Desktop screenshots `<= 10 MiB` via `attachment.read`).
pub const MOBILE_MAX_MESSAGE_BYTES: usize = 16_777_216;

/// Maximum reassembled logical message size permitted for Desktop devices (16 MiB).
pub const DESKTOP_MAX_MESSAGE_BYTES: usize = 16_777_216;

pub use admin::{AdminError, AdminErrorCode, AdminRequest, AdminResponse, HostLockRecord};
pub use bots::{
    BotAvatarConfig, BotBackupModel, BotChangedParams, BotChannelAuthorKind,
    BotChannelChangedParams, BotChannelCreateParams, BotChannelCreateResult,
    BotChannelDeleteParams, BotChannelDeleteResult, BotChannelDispatch,
    BotChannelDispatchChangedParams, BotChannelDispatchStatus, BotChannelId, BotChannelListParams,
    BotChannelListResult, BotChannelMessage, BotChannelMessageAppendedParams, BotChannelMessageId,
    BotChannelMessagesParams, BotChannelMessagesResult, BotChannelRetryParams,
    BotChannelRetryResult, BotChannelSendParams, BotChannelSendResult, BotChannelSummary,
    BotChannelUpdateParams, BotChannelUpdateResult, BotCodeWorktreeMode, BotConnectorChangedParams,
    BotConnectorConnectionState, BotConnectorDeleteParams, BotConnectorDeleteResult,
    BotConnectorDirection, BotConnectorDispatchInboundParams, BotConnectorDispatchInboundResult,
    BotConnectorEventId, BotConnectorEventStatus, BotConnectorEventSummary,
    BotConnectorEventsParams, BotConnectorEventsResult, BotConnectorId, BotConnectorKind,
    BotConnectorListParams, BotConnectorListResult, BotConnectorPairingChangedParams,
    BotConnectorPairingListParams, BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, BotConnectorPairingStatus, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTestParams, BotConnectorTestResult, BotConnectorTransport,
    BotConnectorUpsertParams, BotConnectorUpsertResult, BotCreateParams, BotCreateResult,
    BotDeleteParams, BotDeleteResult, BotDetail, BotDocReadParams, BotDocReadResult,
    BotDocWriteParams, BotDocWriteResult, BotEstopChangedParams, BotEstopSetParams, BotEstopStatus,
    BotExternalActionPolicy, BotGetParams, BotGetResult, BotId, BotItemAnswerParams,
    BotItemAnswerResult, BotItemChangedParams, BotItemId, BotItemListParams, BotItemListResult,
    BotItemQuestion, BotItemSnoozeParams, BotItemSnoozeResult, BotItemStatus, BotItemSummary,
    BotLearningChangedParams, BotLearningClearGuardsParams, BotLearningClearGuardsResult,
    BotLearningDecideParams, BotLearningDecideResult, BotLearningId, BotLearningKind,
    BotLearningListParams, BotLearningListResult, BotLearningProposal, BotLearningReviewParams,
    BotLearningReviewResult, BotLearningStatus, BotListParams, BotListResult, BotMemoryMode,
    BotNotifyPolicy, BotPermissionLevel, BotRoutineDeleteResult, BotRoutineId, BotRoutineIdParams,
    BotRoutineListParams, BotRoutineListResult, BotRoutineMissedPolicy, BotRoutineRunChangedParams,
    BotRoutineRunId, BotRoutineRunNowResult, BotRoutineRunStatus, BotRoutineRunSummary,
    BotRoutineSessionMode, BotRoutineSummary, BotRoutineToggleParams, BotRoutineToggleResult,
    BotRoutineTriggerKind, BotRoutineUpsertParams, BotRoutineUpsertResult, BotSkillDeleteParams,
    BotSkillDeleteResult, BotSkillListParams, BotSkillListResult, BotSkillSummary, BotSummary,
    BotTaskArchiveParams, BotTaskArchiveResult, BotTaskChangedParams, BotTaskCreateParams,
    BotTaskCreateResult, BotTaskListParams, BotTaskListResult, BotTaskState, BotTaskSummary,
    BotThreadKind, BotToolGrants, BotTopicNewParams, BotTopicNewResult, BotUnattendedPolicy,
    BotUpdateParams, BotUpdateResult, HostDesktopActivityParams, HostDesktopActivityResult,
    InitiatorKind,
};
pub use domain::{
    AcpAuthMethodSummary, AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult,
    AcpRegistryEntry, AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, AgentConfigSummary,
    AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod, AgentInstanceOption,
    AgentInstanceOrigin, AgentInstanceUsageSnapshot, AgentLocalUsageSummary, AgentModelOption,
    AgentModelSelection, AgentModelUsageSummary, AgentUsageLimits, AgentUsageUnavailableReason,
    AgentUsageWindow, AgentUsageWindowKind, AgentVersionInfo, AgentVersionStatus, ApprovalDecision,
    ApprovalPayload, AttachmentId, CapabilityChangeKind, CheckpointId, CheckpointPhase,
    CheckpointSummary, CommandId, CommandReceipt, DESKTOP_MAX_IMAGE_BYTES, DelegatedTaskStatus,
    DelegatedTaskView, DelegatedTaskWorkState, DeltaKind, DeviceId, DevicePlatform, DeviceRole,
    DeviceSummary, HostEvent, HostId, HostSummary, ImageAttachmentRef, MAX_MESSAGE_ATTACHMENTS,
    MOBILE_MAX_IMAGE_BYTES, McpDiscoveredFile, McpProbeSummary, McpServerEntry, McpServerScope,
    McpServerSource, McpToolSummary, McpTransport, ModelEffortOption, NoticeLevel,
    PendingRequestKind, PendingRequestView, PermissionMode, PlanStep, PlanStepStatus, ProjectId,
    ProjectSummary, QuestionAnswer, QuestionItem, QuestionOption, RequestActionState, RequestId,
    RunId, RunStatus, RunSummary, SkillDetail, SkillRef, SkillScope, SkillSource, SkillSummary,
    SubagentProfile, ThreadContextUsage, ThreadContextUsageSource, ThreadEvent, ThreadEventPayload,
    ThreadId, ThreadStatus, ThreadSummary, UsageBucketSlice, UsageInstanceBreakdown,
    UsageKpiSummary, UsageLogEntry, UsageLogSortBy, UsageModelBreakdown, UsageRange,
    UsageTimeBucket, WorktreeId, WorktreeStatus, WorktreeSummary, sanitize_host_paths_for_mobile,
};
pub use framing::{FrameReassembler, FramingError, encode_frames, encode_frames_for_role};
pub use kb::{
    KB_ASSET_MAX_CHUNK_BYTES, KB_DEFAULT_SEARCH_LIMIT, KB_DEFAULT_TRASH_RETENTION_DAYS,
    KB_DEFAULT_VIEW_PAGE_SIZE, KB_SCHEMA_VERSION, KbAgentPolicy, KbAnchor, KbAnchorKind,
    KbAskAnswerParams, KbAskClaim, KbAskInstallParams, KbAskModel, KbAskModelState,
    KbAskOpenParams, KbAskOpenResult, KbAskPrepareParams, KbAskPreview, KbAskReleaseParams,
    KbAskReleaseResult, KbAskResult, KbAskScope, KbAskSource, KbAskSourceState, KbAskStatus,
    KbAssetConfig, KbAssetReadChunkParams, KbAssetReadChunkResult, KbAssetStrategy, KbAssetSummary,
    KbAssetUploadChunkParams, KbAssetUploadChunkResult, KbBacklinkItem, KbBoardColumn, KbBoardPage,
    KbBoardPageParams, KbBookmarkItem, KbBookmarksListParams, KbBookmarksListResult,
    KbBookmarksSetParams, KbBookmarksSetResult, KbCaptureParams, KbCaptureResult, KbChangeKind,
    KbChangedParams, KbConfigureParams, KbConfigureResult, KbConflictDetail, KbCreateParams,
    KbCreateResult, KbDailyNotesConfig, KbDailyOpenParams, KbDailyOpenResult, KbDataView,
    KbDiagnosticKind, KbDistillCommitParams, KbDistillCommitResult, KbDistillDraft,
    KbDistillExtraction, KbDistillPreviewParams, KbDistillPreviewResult, KbFieldDef, KbFieldKind,
    KbFilterExpr, KbFilterOp, KbGraphCluster, KbGraphEdge, KbGraphGlobalParams, KbGraphLocalParams,
    KbGraphNode, KbGraphResult, KbHistoryDiffParams, KbHistoryDiffResult, KbHistoryListParams,
    KbHistoryListResult, KbHistoryRestoreParams, KbHistoryRestoreResult, KbId,
    KbImportExternalParams, KbImportExternalResult, KbImportReport, KbImportSourceKind,
    KbInboxConfig, KbLinkKind, KbLinksBacklinksParams, KbLinksBacklinksResult, KbLinksConfig,
    KbLinksOutlinksParams, KbLinksOutlinksResult, KbListParams, KbListResult, KbManifest,
    KbManualAction, KbManualCommitParams, KbManualCommitResult, KbManualExcerpt, KbManualKey,
    KbManualOutline, KbManualOutlineParams, KbManualReceipt, KbManualRefineParams,
    KbManualRefineResult, KbManualReleaseResult, KbManualRevertParams, KbManualReview,
    KbManualReviewParams, KbManualSection, KbManualTarget, KbManualTargetsParams,
    KbManualTargetsResult, KbMentionScope, KbMountProjectParams, KbMountProjectResult,
    KbNoteChangeKind, KbNoteChangedParams, KbNoteCreateParams, KbNoteCreateResult,
    KbNoteDeleteParams, KbNoteDeleteResult, KbNoteDetail, KbNoteReadParams, KbNoteReadResult,
    KbNoteRenameParams, KbNoteRenameResult, KbNoteRestoreParams, KbNoteRestoreResult, KbNoteSource,
    KbNoteSummary, KbNoteType, KbNoteUpdateParams, KbNoteUpdateResult, KbOutlinkItem,
    KbProjectMount, KbPropertyDiagnostic, KbReferenceKind, KbRegisterParams, KbRegisterResult,
    KbReindexParams, KbReindexResult, KbReviewCase, KbReviewCaseAction, KbReviewCaseParams,
    KbReviewCategory, KbReviewCount, KbReviewFilesParams, KbReviewFilesResult, KbReviewHint,
    KbReviewLink, KbReviewListParams, KbReviewRemoveParams, KbReviewResult, KbReviewScope,
    KbReviewVerifyParams, KbSchemaChangeKind, KbSchemaChangedParams, KbSearchHit, KbSearchParams,
    KbSearchPassage, KbSearchQuery, KbSearchResult, KbSelectOption, KbSetupConfirmParams,
    KbSetupKind, KbSetupPlan, KbSetupPreviewParams, KbSetupResult, KbSnapshotId, KbSnapshotReason,
    KbSnapshotSummary, KbSortDirection, KbSortRule, KbSubscribeParams, KbSubscribeResult,
    KbSummary, KbTaskItem, KbTaskListParams, KbTaskListResult, KbTaskSetCheckedParams,
    KbTaskSetCheckedResult, KbTaskSetDueParams, KbTemplateApplyParams, KbTemplateApplyResult,
    KbTemplateListParams, KbTemplateListResult, KbTemplateSummary, KbTrashId, KbTrashItem,
    KbTrashItemKind, KbTrashListParams, KbTrashListResult, KbTrashPurgeParams, KbTrashPurgeResult,
    KbTreeNode, KbTreeNodeKind, KbTreeParams, KbTreeResult, KbTurnRef, KbTypeDeleteParams,
    KbTypeDeleteResult, KbTypeListParams, KbTypeListResult, KbTypeUpsertParams, KbTypeUpsertResult,
    KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams, KbUnregisterResult,
    KbUnsubscribeParams, KbUnsubscribeResult, KbViewDeleteParams, KbViewDeleteResult, KbViewGroup,
    KbViewLayout, KbViewListParams, KbViewListResult, KbViewQueryParams, KbViewQueryResult,
    KbViewRow, KbViewSource, KbViewUpsertParams, KbViewUpsertResult,
};
pub use methods::{authorize_method, is_method_allowed};
pub use noise::{
    NOISE_DEFAULT_PROLOGUE, NOISE_PROTOCOL_NAME, NoiseError, NoiseHandshake, NoiseTransport,
    PAIRING_CHECK_DOMAIN, StaticKeypair, StaticPrivateKey, StaticPublicKey,
    constant_time_eq_sha256, derive_verification_code, is_valid_hex_id, sha256_hex,
};
pub use pairing::{
    DesktopPairPayload, HandshakeControlFrame, HandshakeStage, MobilePairPayload, NoiseMsg0Payload,
    NoiseMsg1Payload, PairingError, PairingSecurityContext, TransportChannel,
    generate_pairing_secret, negotiate_protocol_version, validate_existing_device_role,
    validate_pairing_request,
};
pub use relay::{
    RELAY_DEFAULT_PORT, RELAY_HEALTH_PATH, RELAY_PROTOCOL_VERSION, RELAY_WS_PATH,
    RelayControlFrame, RelayExtensions, RelayFrameError, RelayHealthResponse,
    RelayHostLifecycleState, RelayHostStatusState, RelayProbeStatus, RelayPushStatus,
    RelayResultStatus, RelayUrlError, decode_host_binary_frame, encode_host_binary_frame,
    normalize_relay_url, parse_control_frame, validate_peer_binary_frame,
};
pub use rpc::{
    ErrorCode, JSONRPC_VERSION, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest,
    RpcSuccess, RpcValidationError,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protocol_frame_constants_are_consistent() {
        assert_eq!(MAX_NOISE_CIPHERTEXT_BYTES, 65_535);
        assert_eq!(MAX_NOISE_PLAINTEXT_BYTES, 65_519);
        assert_eq!(MAX_FRAGMENT_CHUNK_BYTES, 65_510);
        assert_eq!(MOBILE_MAX_MESSAGE_BYTES, 16_777_216);
        assert_eq!(DESKTOP_MAX_MESSAGE_BYTES, 16_777_216);
        assert_eq!(MAX_MESSAGE_ATTACHMENTS, 6);
        assert_eq!(MOBILE_MAX_IMAGE_BYTES, 5 * 1024 * 1024);
        assert_eq!(DESKTOP_MAX_IMAGE_BYTES, 10 * 1024 * 1024);
    }

    #[test]
    fn image_attachments_roundtrip_and_preserve_backward_compatibility() {
        // Legacy MessageUser without attachments deserializes cleanly and omits empty attachments on re-encode.
        let legacy: ThreadEventPayload =
            serde_json::from_str(r#"{"kind":"message-user","text":"hello"}"#)
                .expect("decode legacy message-user");
        assert_eq!(
            legacy,
            ThreadEventPayload::MessageUser {
                text: "hello".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            }
        );
        let legacy_json = serde_json::to_string(&legacy).expect("encode legacy");
        assert!(!legacy_json.contains("attachments"));
        assert!(!legacy_json.contains("skillRefs"));

        // MessageUser with lightweight metadata attachments roundtrips in camelCase.
        let att = ImageAttachmentRef {
            id: AttachmentId("att_1".into()),
            mime_type: "image/png".into(),
            file_name: "diagram.png".into(),
            size_bytes: 1234,
            width: Some(640),
            height: Some(480),
        };
        let with_att = ThreadEventPayload::MessageUser {
            text: String::new(),
            attachments: vec![att.clone()],
            skill_refs: Vec::new(),
        };
        let val = serde_json::to_value(&with_att).expect("serialize with attachments");
        assert_eq!(val["kind"], "message-user");
        assert_eq!(val["attachments"][0]["id"], "att_1");
        assert_eq!(val["attachments"][0]["mimeType"], "image/png");
        assert_eq!(val["attachments"][0]["fileName"], "diagram.png");
        assert_eq!(val["attachments"][0]["sizeBytes"], 1234);
        assert_eq!(val["attachments"][0]["width"], 640);
        assert_eq!(val["attachments"][0]["height"], 480);
        assert_eq!(
            serde_json::from_value::<ThreadEventPayload>(val).expect("roundtrip"),
            with_att
        );

        // Attachment, Push, and Remote Terminal RPCs are shared (allowed for both Desktop and Mobile).
        for method in [
            methods::shared::ATTACHMENT_UPLOAD,
            methods::shared::ATTACHMENT_READ,
            methods::shared::PUSH_REGISTER,
            methods::shared::PUSH_UNREGISTER,
            methods::shared::TERMINAL_OPEN,
            methods::shared::TERMINAL_WRITE,
            methods::shared::TERMINAL_RESIZE,
            methods::shared::TERMINAL_CLOSE,
        ] {
            assert_eq!(authorize_method(DeviceRole::Desktop, method), Ok(()));
            assert_eq!(authorize_method(DeviceRole::Mobile, method), Ok(()));
        }
    }

    #[test]
    fn model_efforts_and_run_effort_roundtrip_with_backward_compat() {
        // Legacy AgentModelOption without efforts/defaultEffort decodes and omits empty fields.
        let legacy_model: AgentModelOption = serde_json::from_str(
            r#"{"id":"claude-sonnet-4-5","displayName":"Claude Sonnet 4.5","contextWindow":200000}"#,
        )
        .expect("decode legacy model");
        assert!(legacy_model.efforts.is_empty());
        assert_eq!(legacy_model.default_effort, None);
        let legacy_json = serde_json::to_string(&legacy_model).expect("encode legacy model");
        assert!(!legacy_json.contains("efforts"));
        assert!(!legacy_json.contains("defaultEffort"));

        // Model with per-model efforts + defaultEffort roundtrips in camelCase.
        let model = AgentModelOption {
            id: "gemini-4-neon".into(),
            display_name: "Gemini 4 Neon".into(),
            context_window: None,
            efforts: vec![
                ModelEffortOption {
                    value: "low".into(),
                    label: "Low".into(),
                },
                ModelEffortOption {
                    value: "xhigh".into(),
                    label: "Extra High".into(),
                },
            ],
            default_effort: Some("high".into()),
        };
        let encoded = serde_json::to_value(&model).expect("encode model");
        assert_eq!(encoded["efforts"][0]["value"], "low");
        assert_eq!(encoded["efforts"][1]["label"], "Extra High");
        assert_eq!(encoded["defaultEffort"], "high");
        assert_eq!(
            serde_json::from_value::<AgentModelOption>(encoded).expect("decode model"),
            model
        );

        // ThreadCreateParams and RunStartParams carry optional effort and omit when None.
        let create = methods::ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId("cmd_1".into()),
            project_id: ProjectId("proj_1".into()),
            worktree_id: None,
            instance_id: "antigravity-acp".into(),
            model_id: Some("gemini-4-neon".into()),
            effort: Some("xhigh".into()),
            permission_mode: PermissionMode::FullAccess,
            plan_mode: None,
            text: "Hello".into(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        };
        let create_val = serde_json::to_value(&create).expect("encode ThreadCreateParams");
        assert_eq!(create_val["effort"], "xhigh");
        assert_eq!(
            serde_json::from_value::<methods::ThreadCreateParams>(create_val).expect("decode"),
            create
        );

        let run_none = methods::RunStartParams {
            kb_refs: Vec::new(),
            command_id: CommandId("cmd_2".into()),
            thread_id: ThreadId("th_1".into()),
            text: "Next".into(),
            instance_id: None,
            model_id: None,
            effort: None,
            permission_mode: None,
            plan_mode: None,
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        };
        let run_val = serde_json::to_value(&run_none).expect("encode RunStartParams");
        assert!(run_val.get("effort").is_none());
        assert_eq!(
            serde_json::from_value::<methods::RunStartParams>(run_val).expect("decode"),
            run_none
        );
    }

    #[test]
    fn mcp_capability_models_and_role_permissions_roundtrip() {
        let entry = McpServerEntry {
            id: "mcp_github".into(),
            name: "github".into(),
            scope: McpServerScope::Global {},
            source: McpServerSource::Managed {},
            pack: None,
            transport: McpTransport::Http {
                url: "https://api.githubcopilot.com/mcp/".into(),
                headers: std::collections::BTreeMap::from([("X-Client".into(), "pigcode".into())]),
                secret_header_keys: vec!["Authorization".into()],
            },
            enabled: true,
            agent_allowlist: Vec::new(),
            shadowed_by: None,
            last_probe: Some(McpProbeSummary {
                ok: true,
                protocol_version: Some("2025-03-26".into()),
                server_name: Some("github-mcp".into()),
                server_version: Some("1.0.0".into()),
                tools: vec![McpToolSummary {
                    name: "list_issues".into(),
                    description: Some("List GitHub issues".into()),
                }],
                latency_ms: 42,
                error: None,
                probed_at_ms: 1_760_000_000_000,
            }),
        };
        let encoded = serde_json::to_value(&entry).expect("encode McpServerEntry");
        assert_eq!(encoded["scope"]["kind"], "global");
        assert_eq!(encoded["source"]["kind"], "managed");
        assert!(encoded.get("pack").is_none());
        assert_eq!(encoded["transport"]["kind"], "http");
        assert_eq!(encoded["transport"]["secretHeaderKeys"][0], "Authorization");
        let decoded: McpServerEntry = serde_json::from_value(encoded).expect("decode");
        assert_eq!(decoded, entry);

        let mut packed_entry = entry.clone();
        packed_entry.pack = Some("oh-my-claudecode".into());
        let packed_encoded = serde_json::to_value(&packed_entry).expect("encode packed entry");
        assert_eq!(packed_encoded["pack"], "oh-my-claudecode");
        let packed_decoded: McpServerEntry =
            serde_json::from_value(packed_encoded).expect("decode packed entry");
        assert_eq!(packed_decoded, packed_entry);

        // Mobile may read sanitized `mcp.list`, but all mutating/probing MCP RPCs are Desktop-only.
        assert_eq!(
            authorize_method(DeviceRole::Mobile, methods::shared::MCP_LIST),
            Ok(())
        );
        for method in [
            methods::desktop_only::MCP_UPSERT,
            methods::desktop_only::MCP_TOGGLE,
            methods::desktop_only::MCP_DELETE,
            methods::desktop_only::MCP_PROBE,
            methods::desktop_only::MCP_IMPORT,
        ] {
            assert_eq!(authorize_method(DeviceRole::Desktop, method), Ok(()));
            assert_eq!(
                authorize_method(DeviceRole::Mobile, method),
                Err(ErrorCode::Forbidden)
            );
        }
    }

    #[test]
    fn skills_and_acp_registry_models_and_permissions_roundtrip() {
        let skill = SkillSummary {
            id: "project-agents:review".into(),
            name: "review".into(),
            slug: "review".into(),
            description: "Code review checklist".into(),
            scope: SkillScope::Project {
                project_id: ProjectId("proj_1".into()),
            },
            source: SkillSource::ProjectAgents {
                path: Some("/Users/dev/repo/.agents/skills/review/SKILL.md".into()),
            },
            pack: Some("mattpocock-skills".into()),
            enabled: true,
            shadowed_by: None,
            diagnostic: None,
            file_count: 3,
            editable: true,
        };
        let mobile_skill = skill.for_role(DeviceRole::Mobile);
        assert_eq!(
            mobile_skill.source,
            SkillSource::ProjectAgents { path: None }
        );
        assert_eq!(mobile_skill.pack.as_deref(), Some("mattpocock-skills"));
        let encoded = serde_json::to_value(&skill).expect("encode SkillSummary");
        assert_eq!(encoded["scope"]["kind"], "project");
        assert_eq!(encoded["source"]["kind"], "project-agents");
        assert_eq!(encoded["pack"], "mattpocock-skills");
        assert_eq!(
            serde_json::from_value::<SkillSummary>(encoded).expect("decode SkillSummary"),
            skill
        );

        let mut unpacked_skill = skill.clone();
        unpacked_skill.pack = None;
        let unpacked_encoded = serde_json::to_value(&unpacked_skill).expect("encode unpacked");
        assert!(unpacked_encoded.get("pack").is_none());
        assert_eq!(
            serde_json::from_value::<SkillSummary>(unpacked_encoded).expect("decode unpacked"),
            unpacked_skill
        );

        let user_msg = ThreadEventPayload::MessageUser {
            text: "Run $review on this PR".into(),
            attachments: Vec::new(),
            skill_refs: vec![SkillRef {
                id: skill.id.clone(),
                name: skill.name.clone(),
            }],
        };
        let encoded_msg = serde_json::to_value(&user_msg).expect("encode MessageUser");
        assert_eq!(encoded_msg["skillRefs"][0]["id"], "project-agents:review");
        assert_eq!(
            serde_json::from_value::<ThreadEventPayload>(encoded_msg).expect("decode MessageUser"),
            user_msg
        );

        let probe = AcpProbeResult {
            ok: true,
            latency_ms: 85,
            protocol_version: Some("1".into()),
            agent_name: Some("codex-acp".into()),
            agent_version: Some("0.5.0".into()),
            capabilities: AcpProbeCapabilities {
                load_session: true,
                resume_session: true,
                mcp_http: true,
                mcp_sse: false,
                image_prompt: true,
            },
            auth_methods: vec![AcpAuthMethodSummary {
                id: "api-key".into(),
                name: "API Key".into(),
                description: Some("OPENAI_API_KEY".into()),
            }],
            error: None,
            stderr_tail: None,
            probed_at_ms: 1_760_000_000_000,
        };
        let encoded_probe = serde_json::to_value(&probe).expect("encode AcpProbeResult");
        assert_eq!(encoded_probe["capabilities"]["imagePrompt"], true);
        assert_eq!(
            serde_json::from_value::<AcpProbeResult>(encoded_probe).expect("decode AcpProbeResult"),
            probe
        );

        let entry = AcpRegistryEntry {
            entry_revision: None,
            license: None,
            id: "codex-acp".into(),
            name: "Codex ACP".into(),
            version: "0.5.0".into(),
            description: "Official Codex ACP adapter".into(),
            repository: Some("https://github.com/example/codex-acp".into()),
            homepage: None,
            distribution_kind: AcpDistributionKind::Binary,
            installed_instance_id: Some("codex-acp".into()),
            installed_version: Some("0.4.0".into()),
            update_available: true,
            local_cli_detected: true,
        };
        let encoded_entry = serde_json::to_value(&entry).expect("encode AcpRegistryEntry");
        assert_eq!(encoded_entry["distributionKind"], "binary");
        assert_eq!(encoded_entry["localCliDetected"], true);
        assert_eq!(
            serde_json::from_value::<AcpRegistryEntry>(encoded_entry)
                .expect("decode AcpRegistryEntry"),
            entry
        );

        assert_eq!(
            authorize_method(DeviceRole::Mobile, methods::shared::SKILL_LIST),
            Ok(())
        );
        for method in [
            methods::desktop_only::SKILL_READ,
            methods::desktop_only::SKILL_UPSERT,
            methods::desktop_only::SKILL_TOGGLE,
            methods::desktop_only::SKILL_DELETE,
            methods::desktop_only::SKILL_IMPORT,
            methods::desktop_only::AGENT_DELETE,
            methods::desktop_only::AGENT_PROBE,
            methods::desktop_only::ACP_REGISTRY_LIST,
            methods::desktop_only::ACP_REGISTRY_INSTALL,
            methods::desktop_only::ACP_REGISTRY_UNINSTALL,
            methods::desktop_only::AGENT_AUTH_START,
            methods::desktop_only::AGENT_AUTH_STATUS,
            methods::desktop_only::AGENT_AUTH_RESPOND,
            methods::desktop_only::AGENT_AUTH_CANCEL,
            methods::desktop_only::AGENT_AUTH_LOGOUT,
            methods::desktop_only::AGENT_VERSION_CHECK,
            methods::desktop_only::AGENT_VERSION_UPDATE,
            methods::desktop_only::AGENT_USAGE_CHECK,
            methods::desktop_only::USAGE_SUMMARY,
            methods::desktop_only::AGENT_DEFAULTS_GET,
            methods::desktop_only::AGENT_DEFAULTS_SET,
        ] {
            assert_eq!(authorize_method(DeviceRole::Desktop, method), Ok(()));
            assert_eq!(
                authorize_method(DeviceRole::Mobile, method),
                Err(ErrorCode::Forbidden)
            );
        }
    }

    #[test]
    fn jsonrpc_envelopes_roundtrip_and_ignore_unknown_fields() {
        let req = RpcRequest::new(
            "req-1",
            methods::shared::PROJECT_LIST,
            Some(json!({"limit": 20})),
        );
        req.validate().expect("valid request");
        let req_json = serde_json::to_string(&req).expect("serialize request");
        let decoded_msg: RpcMessage = serde_json::from_str(&req_json).expect("decode message");
        assert_eq!(decoded_msg, RpcMessage::Request(req));

        let ok = RpcSuccess::new("req-1", json!({"projects": []}));
        ok.validate().expect("valid success");
        let ok_json = serde_json::to_string(&ok).expect("serialize success");
        assert_eq!(
            serde_json::from_str::<RpcMessage>(&ok_json).expect("decode success"),
            RpcMessage::Success(ok)
        );

        let fail = RpcFailure::new(
            "req-2",
            RpcError::new(ErrorCode::Forbidden, "mobile cannot call project.add"),
        );
        fail.validate().expect("valid failure");
        let fail_json = serde_json::to_string(&fail).expect("serialize failure");
        assert!(fail_json.contains("\"code\":\"FORBIDDEN\""));
        assert!(fail_json.contains("\"retryable\":false"));
        assert_eq!(
            serde_json::from_str::<RpcMessage>(&fail_json).expect("decode failure"),
            RpcMessage::Failure(fail)
        );

        let notif = RpcNotification::from_typed(
            methods::notifications::THREAD_DELTA,
            &methods::ThreadDeltaParams {
                thread_id: ThreadId("th_1".into()),
                run_id: RunId("run_1".into()),
                revision: 3,
                kind: DeltaKind::Text,
                delta: "hello".into(),
                tool_id: None,
            },
        )
        .expect("serialize notification");
        notif.validate().expect("valid notification");
        let notif_json = serde_json::to_string(&notif).expect("stringify notif");
        assert!(notif_json.contains("\"threadId\":\"th_1\""));
        assert_eq!(
            serde_json::from_str::<RpcMessage>(&notif_json).expect("decode notif"),
            RpcMessage::Notification(notif)
        );

        // Forward-compatible parsing: unknown extra fields and unknown enum codes/events succeed.
        let future_fail: RpcFailure = serde_json::from_str(
            r#"{"jsonrpc":"2.0","id":"req-9","extraField":123,"error":{"code":"FUTURE_CODE","message":"future","retryable":true,"extra":true}}"#,
        )
        .expect("forward-compatible failure");
        assert_eq!(future_fail.error.code, ErrorCode::Unknown);

        let future_event: ThreadEvent = serde_json::from_str(
            r#"{"seq":42,"threadId":"th_1","createdAt":"2026-11-30T00:00:00Z","unknownTop":true,"payload":{"kind":"brand-new-event","foo":"bar"}}"#,
        )
        .expect("forward-compatible event");
        assert_eq!(future_event.payload, ThreadEventPayload::Unknown);
    }

    #[test]
    fn domain_enums_and_project_redaction_match_rfc() {
        assert_eq!(
            serde_json::to_string(&ThreadStatus::WaitingApproval).expect("status"),
            "\"waiting-approval\""
        );
        assert_eq!(
            serde_json::to_string(&ThreadStatus::Interrupted).expect("status"),
            "\"interrupted\""
        );
        assert_eq!(
            RunStatus::WaitingInput.to_thread_status(),
            ThreadStatus::WaitingApproval
        );
        assert_eq!(PermissionMode::default(), PermissionMode::FullAccess);

        let project = ProjectSummary {
            id: ProjectId("proj_1".into()),
            name: "pigcode".into(),
            root_path: Some("/Users/dev/pigcode".into()),
            is_git: Some(true),
            created_at: "2026-11-30T00:00:00Z".into(),
            archived_at: None,
        };
        let mobile_view = project.for_role(DeviceRole::Mobile);
        assert_eq!(mobile_view.root_path, None);
        assert_eq!(mobile_view.is_git, Some(true));
        let mobile_json = serde_json::to_string(&mobile_view).expect("mobile project json");
        assert!(!mobile_json.contains("rootPath"));
        assert!(!mobile_json.contains("/Users/dev"));

        let desktop_view = project.for_role(DeviceRole::Desktop);
        assert_eq!(
            desktop_view.root_path.as_deref(),
            Some("/Users/dev/pigcode")
        );
    }

    #[test]
    fn role_method_authorization_isolates_desktop_from_mobile() {
        for method in methods::MOBILE_ALLOWED_METHODS {
            assert_eq!(authorize_method(DeviceRole::Mobile, method), Ok(()));
            assert_eq!(authorize_method(DeviceRole::Desktop, method), Ok(()));
        }
        for method in methods::DESKTOP_ONLY_METHODS {
            assert_eq!(authorize_method(DeviceRole::Desktop, method), Ok(()));
            assert_eq!(
                authorize_method(DeviceRole::Mobile, method),
                Err(ErrorCode::Forbidden)
            );
        }
        assert_eq!(
            authorize_method(DeviceRole::Desktop, "unknown.method"),
            Err(ErrorCode::MethodNotFound)
        );
        assert_eq!(
            authorize_method(DeviceRole::Mobile, "unknown.method"),
            Err(ErrorCode::MethodNotFound)
        );
    }

    #[test]
    fn host_event_and_thread_event_payloads_use_kebab_case_and_camel_case() {
        let ev = ThreadEvent {
            seq: 7,
            thread_id: ThreadId("th_7".into()),
            run_id: Some(RunId("run_1".into())),
            created_at: "2026-11-30T00:00:00Z".into(),
            payload: ThreadEventPayload::ToolStarted {
                tool_id: "tool_1".into(),
                tool_name: "bash".into(),
                summary: Some("cargo test".into()),
                input: Some(json!({"cmd": "cargo test"})),
                parent_tool_use_id: Some("sub_1".into()),
            },
        };
        let encoded = serde_json::to_string(&ev).expect("serialize thread event");
        assert!(encoded.contains("\"kind\":\"tool-started\""));
        assert!(encoded.contains("\"toolId\":\"tool_1\""));
        assert!(encoded.contains("\"toolName\":\"bash\""));
        assert!(encoded.contains("\"parentToolUseId\":\"sub_1\""));
        let decoded: ThreadEvent = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, ev);

        let admin_lock = HostLockRecord {
            pid: 1234,
            instance_id: "inst-1".into(),
            runtime: "headless".into(),
            socket_path: "/tmp/pigcode/host.sock".into(),
            started_at: "2026-11-30T00:00:00Z".into(),
            version: "0.1.0".into(),
        };
        let lock_json = serde_json::to_string(&admin_lock).expect("lock json");
        assert!(lock_json.contains("\"instanceId\":\"inst-1\""));
        assert!(lock_json.contains("\"socketPath\":\"/tmp/pigcode/host.sock\""));
        assert_eq!(
            serde_json::from_str::<HostLockRecord>(&lock_json).expect("lock decode"),
            admin_lock
        );
    }

    #[test]
    fn all_thread_event_payload_variants_and_error_codes_roundtrip() {
        let payloads: Vec<(&str, ThreadEventPayload)> = vec![
            (
                "run-queued",
                ThreadEventPayload::RunQueued {
                    agent_id: Some("claude".into()),
                    instance_id: Some("inst-1".into()),
                    model_id: Some("sonnet".into()),
                },
            ),
            (
                "run-started",
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: None,
                    model_id: None,
                },
            ),
            (
                "run-completed",
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: Some(CheckpointId("cp-1".into())),
                },
            ),
            (
                "run-failed",
                ThreadEventPayload::RunFailed {
                    error_code: Some(ErrorCode::AgentUnavailable),
                    message: "agent exited".into(),
                },
            ),
            (
                "run-interrupted",
                ThreadEventPayload::RunInterrupted {
                    reason: Some("host-restart".into()),
                },
            ),
            (
                "message-user",
                ThreadEventPayload::MessageUser {
                    text: "hello".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ),
            (
                "message-assistant",
                ThreadEventPayload::MessageAssistant {
                    text: "world".into(),
                    parent_tool_use_id: None,
                },
            ),
            (
                "reasoning",
                ThreadEventPayload::Reasoning {
                    text: "thinking".into(),
                    parent_tool_use_id: Some("sub-1".into()),
                },
            ),
            (
                "tool-started",
                ThreadEventPayload::ToolStarted {
                    tool_id: "t1".into(),
                    tool_name: "read".into(),
                    summary: None,
                    input: None,
                    parent_tool_use_id: None,
                },
            ),
            (
                "tool-completed",
                ThreadEventPayload::ToolCompleted {
                    tool_id: "t1".into(),
                    tool_name: "read".into(),
                    is_error: false,
                    output: Some("ok".into()),
                    parent_tool_use_id: None,
                },
            ),
            (
                "subagent-started",
                ThreadEventPayload::SubagentStarted {
                    tool_id: "s1".into(),
                    name: Some("scout".into()),
                    prompt: Some("inspect".into()),
                    child_thread_id: None,
                    target_agent_id: None,
                    target_model_id: None,
                    isolation: None,
                },
            ),
            (
                "subagent-completed",
                ThreadEventPayload::SubagentCompleted {
                    tool_id: "s1".into(),
                    is_error: false,
                    summary: Some("done".into()),
                    child_thread_id: None,
                },
            ),
            (
                "plan-updated",
                ThreadEventPayload::PlanUpdated {
                    steps: vec![PlanStep {
                        id: Some("1".into()),
                        title: "Verify".into(),
                        status: PlanStepStatus::InProgress,
                    }],
                },
            ),
            (
                "approval-requested",
                ThreadEventPayload::ApprovalRequested {
                    request_id: RequestId("req_1".into()),
                    approval: ApprovalPayload {
                        tool_name: "bash".into(),
                        summary: Some("run tests".into()),
                        command: Some("cargo test".into()),
                        input: None,
                        risk_level: Some("medium".into()),
                        allows_session_grant: true,
                    },
                },
            ),
            (
                "approval-resolved",
                ThreadEventPayload::ApprovalResolved {
                    request_id: RequestId("req_1".into()),
                    decision: ApprovalDecision::AllowForSession,
                },
            ),
            (
                "question-requested",
                ThreadEventPayload::QuestionRequested {
                    request_id: RequestId("req_2".into()),
                    questions: vec![QuestionItem {
                        id: "q1".into(),
                        header: Some("Mode".into()),
                        question: "Pick one".into(),
                        multi_select: false,
                        options: vec![QuestionOption {
                            label: "A".into(),
                            description: Some("Option A".into()),
                        }],
                    }],
                },
            ),
            (
                "question-answered",
                ThreadEventPayload::QuestionAnswered {
                    request_id: RequestId("req_2".into()),
                    answers: vec![QuestionAnswer {
                        question_id: "q1".into(),
                        selected: vec!["A".into()],
                        custom_text: None,
                    }],
                },
            ),
            (
                "checkpoint-created",
                ThreadEventPayload::CheckpointCreated {
                    checkpoint_id: CheckpointId("cp-2".into()),
                    phase: CheckpointPhase::Baseline,
                    label: Some("before run".into()),
                },
            ),
            (
                "notice",
                ThreadEventPayload::Notice {
                    key: Some("host.restarted".into()),
                    message: "Host restarted".into(),
                    level: Some(NoticeLevel::Warning),
                },
            ),
        ];

        for (expected_kind, payload) in payloads {
            let val = serde_json::to_value(&payload).expect("serialize payload");
            assert_eq!(val["kind"], expected_kind);
            let decoded: ThreadEventPayload =
                serde_json::from_value(val).expect("deserialize payload");
            assert_eq!(decoded, payload);
        }

        let codes = [
            (ErrorCode::InvalidParams, "\"INVALID_PARAMS\""),
            (ErrorCode::MethodNotFound, "\"METHOD_NOT_FOUND\""),
            (ErrorCode::Forbidden, "\"FORBIDDEN\""),
            (ErrorCode::NotFound, "\"NOT_FOUND\""),
            (ErrorCode::Conflict, "\"CONFLICT\""),
            (ErrorCode::PayloadTooLarge, "\"PAYLOAD_TOO_LARGE\""),
            (ErrorCode::InternalError, "\"INTERNAL_ERROR\""),
            (ErrorCode::DeviceRevoked, "\"DEVICE_REVOKED\""),
            (ErrorCode::CommandIdConflict, "\"COMMAND_ID_CONFLICT\""),
            (ErrorCode::ThreadBusy, "\"THREAD_BUSY\""),
            (ErrorCode::RunQueueFull, "\"RUN_QUEUE_FULL\""),
            (ErrorCode::AgentUnavailable, "\"AGENT_UNAVAILABLE\""),
            (
                ErrorCode::GitInvalidBranchName,
                "\"GIT_INVALID_BRANCH_NAME\"",
            ),
            (ErrorCode::WorktreeFailed, "\"WORKTREE_FAILED\""),
        ];
        for (code, wire) in codes {
            assert_eq!(serde_json::to_string(&code).expect("code"), wire);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(wire).expect("decode"),
                code
            );
        }

        let admin_codes = [
            (AdminErrorCode::InvalidJson, "\"INVALID_JSON\""),
            (AdminErrorCode::InvalidRequest, "\"INVALID_REQUEST\""),
            (AdminErrorCode::MethodNotFound, "\"METHOD_NOT_FOUND\""),
            (AdminErrorCode::InvalidParams, "\"INVALID_PARAMS\""),
            (AdminErrorCode::RequestTooLarge, "\"REQUEST_TOO_LARGE\""),
            (AdminErrorCode::InternalError, "\"INTERNAL_ERROR\""),
        ];
        for (code, wire) in admin_codes {
            assert_eq!(serde_json::to_string(&code).expect("admin code"), wire);
            assert_eq!(
                serde_json::from_str::<AdminErrorCode>(wire).expect("decode"),
                code
            );
        }
    }

    #[test]
    fn jsonrpc_validation_rejects_malformed_envelopes() {
        let bad_ver = RpcRequest {
            jsonrpc: "1.0".into(),
            id: "1".into(),
            method: "host.status".into(),
            params: None,
        };
        assert!(matches!(
            bad_ver.validate(),
            Err(RpcValidationError::UnsupportedJsonRpcVersion(_))
        ));

        let empty_id = RpcRequest::new("   ", "host.status", None);
        assert_eq!(empty_id.validate(), Err(RpcValidationError::EmptyId));

        let non_obj_params = RpcRequest::new("1", "host.status", Some(json!([1, 2, 3])));
        assert_eq!(
            non_obj_params.validate(),
            Err(RpcValidationError::ParamsNotObject)
        );

        let empty_err_msg = RpcFailure::new("1", RpcError::new(ErrorCode::InternalError, " "));
        assert_eq!(
            empty_err_msg.validate(),
            Err(RpcValidationError::EmptyErrorMessage)
        );
    }

    #[test]
    fn full_layered_pipeline_fragments_encrypts_multiplexes_and_reassembles() {
        let host = StaticKeypair::generate().expect("host kp");
        let peer = StaticKeypair::generate().expect("peer kp");

        let mut init = NoiseHandshake::new_initiator(&peer.private, &host.public).expect("init");
        let mut resp = NoiseHandshake::new_responder(&host.private).expect("resp");
        let m0 = init
            .write_message(br#"{"type":"device.connect"}"#)
            .expect("m0");
        let _ = resp.read_message(&m0).expect("read m0");
        let m1 = resp.write_message(&[]).expect("m1");
        let _ = init.read_message(&m1).expect("read m1");

        let mut peer_noise = init.into_transport().expect("peer transport");
        let mut host_noise = resp.into_transport().expect("host transport");
        assert_eq!(
            peer_noise.verification_code(),
            host_noise.verification_code()
        );

        // Construct a JSON-RPC payload exceeding 65_519 bytes so 9B fragmentation is exercised.
        let large_text = "x".repeat(140_000);
        let original =
            RpcMessage::Success(RpcSuccess::new("req-large", json!({ "blob": large_text })));
        let frames =
            framing::encode_json_for_role(&original, DeviceRole::Mobile).expect("fragment json");
        assert_eq!(frames.len(), 3);

        let session_id: u32 = 7;
        let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
        let mut reconstructed: Option<Vec<u8>> = None;

        for frame in &frames {
            assert!(frame.len() <= MAX_NOISE_PLAINTEXT_BYTES);
            let ct = host_noise.encrypt(frame).expect("encrypt fragment");
            assert!(ct.len() <= MAX_NOISE_CIPHERTEXT_BYTES);
            let host_wire = encode_host_binary_frame(session_id, &ct).expect("wrap session");
            assert!(host_wire.len() <= relay::RELAY_MAX_HOST_BINARY_FRAME_BYTES);

            let (decoded_session, peer_wire) =
                decode_host_binary_frame(&host_wire).expect("unwrap session");
            assert_eq!(decoded_session, session_id);
            validate_peer_binary_frame(peer_wire).expect("valid peer wire");

            let pt = peer_noise.decrypt(peer_wire).expect("decrypt fragment");
            reconstructed = reassembler.push_frame(&pt).expect("reassemble");
        }

        let bytes = reconstructed.expect("complete reassembled message");
        let decoded: RpcMessage = serde_json::from_slice(&bytes).expect("parse jsonrpc");
        assert_eq!(decoded, original);
    }

    #[test]
    fn schemars_generates_forward_compatible_schemas_for_all_protocol_modules() {
        let schemas = [
            serde_json::to_string(&schemars::schema_for!(RpcMessage)).expect("RpcMessage"),
            serde_json::to_string(&schemars::schema_for!(ThreadSummary)).expect("ThreadSummary"),
            serde_json::to_string(&schemars::schema_for!(ThreadEvent)).expect("ThreadEvent"),
            serde_json::to_string(&schemars::schema_for!(PendingRequestView))
                .expect("PendingRequestView"),
            serde_json::to_string(&schemars::schema_for!(HostEvent)).expect("HostEvent"),
            serde_json::to_string(&schemars::schema_for!(methods::ThreadCreateParams))
                .expect("ThreadCreateParams"),
            serde_json::to_string(&schemars::schema_for!(methods::ThreadSubscribeResult))
                .expect("ThreadSubscribeResult"),
            serde_json::to_string(&schemars::schema_for!(RelayControlFrame))
                .expect("RelayControlFrame"),
            serde_json::to_string(&schemars::schema_for!(MobilePairPayload))
                .expect("MobilePairPayload"),
            serde_json::to_string(&schemars::schema_for!(DesktopPairPayload))
                .expect("DesktopPairPayload"),
            serde_json::to_string(&schemars::schema_for!(NoiseMsg0Payload))
                .expect("NoiseMsg0Payload"),
            serde_json::to_string(&schemars::schema_for!(HandshakeControlFrame))
                .expect("HandshakeControlFrame"),
            serde_json::to_string(&schemars::schema_for!(HostLockRecord)).expect("HostLockRecord"),
            serde_json::to_string(&schemars::schema_for!(AdminRequest)).expect("AdminRequest"),
            serde_json::to_string(&schemars::schema_for!(AdminResponse)).expect("AdminResponse"),
        ];

        for schema in schemas {
            assert!(schema.contains("\"$schema\""));
            assert!(
                !schema.contains("\"additionalProperties\":false"),
                "protocol schemas must stay forward-compatible without additionalProperties:false"
            );
        }
    }

    #[test]
    fn agent_config_summary_roundtrips_and_redacts_for_mobile() {
        let opt = AgentInstanceOption {
            driver_kind:None,
            id: "acp-custom".to_owned(),
            agent_id: "acp".to_owned(),
            display_name: "Custom ACP".to_owned(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::Custom),
            version: Some("2.1.0".to_owned()),
            status_message: Some(
                "Binary missing at /Users/dev/.local/bin/my-acp or C:\\Users\\dev\\bin\\acp.exe (see https://docs.example.com/setup or run /login)"
                    .to_owned(),
            ),
            auth_state: Some(AgentAuthState::Authenticated),
            auth_summary: Some("已登录 · Claude Max".to_owned()),
            can_sign_in: true,
            can_sign_out: true,
            accent_color: Some("#2563EB".to_owned()),
            preset_id: None,
            registry_id: None,
            registry_version: None,
            models: Vec::new(),
            default_model_id: None,
            custom_models: vec!["glm-5.2".to_owned()],
            hidden_models: vec!["claude-3-5-haiku".to_owned()],
            customized: true,
            supported_permission_modes: vec![PermissionMode::FullAccess],
            supports_plan_mode: true,
            config_summary: Some(AgentConfigSummary {
                auto_compact_window:None,idle_compaction:None,setup_mode: None, server_url:None,
                command: Some("/usr/local/bin/my-acp".to_owned()),
                args: vec!["--stdio".to_owned()],
                env: std::collections::BTreeMap::from([("MODE".to_owned(), "fast".to_owned())]),
                secret_env_keys: vec!["OPENAI_API_KEY".to_owned()],
                auth_method_id: Some("api-key".to_owned()),
                live_only: true,
                config_dir: Some("/Users/dev/.claude-custom".to_owned()),
                shadow_home: Some("/Users/dev/.pigcode/instances/codex/work".to_owned()),
                gcp_project: Some("my-vertex-proj".to_owned()),
                gcp_location: Some("us-central1".to_owned()),
                has_api_key: true,
                resolved_binary_path: Some("/usr/local/bin/my-acp".to_owned()),
            }),
            version_info: Some(AgentVersionInfo {
                current_version: Some("2.1.0".to_owned()),
                latest_version: Some("2.2.0".to_owned()),
                status: AgentVersionStatus::UpdateAvailable,
                install_method: AgentInstallMethod::NpmGlobal,
                install_method_label: Some("npm 全局".to_owned()),
                package_name: Some("@anthropic-ai/claude-code".to_owned()),
                can_update: true,
                supports_version_pinning: true,
                available_versions: vec!["2.2.0".to_owned(), "2.1.0".to_owned()],
                update_command: Some("npm install -g @anthropic-ai/claude-code@latest".to_owned()),
                checked_at_ms: Some(1_700_000_000_000),
                message: None,
            }),
            usage_limits: Some(AgentUsageLimits {
                checked_at_ms: 1_700_000_000_000,
                windows: vec![AgentUsageWindow {
                    id: "five_hour".to_owned(),
                    kind: AgentUsageWindowKind::Session,
                    label: "5 小时会话".to_owned(),
                    used_percent: 21.5,
                    resets_at_ms: Some(1_700_018_000_000),
                    window_duration_mins: Some(300),
                }],
                plan: Some("max".to_owned()),
                unavailable_reason: None,
                message: None,
            }),
        };

        let desktop_json = serde_json::to_string(&opt.for_role(DeviceRole::Desktop))
            .expect("serialize desktop AgentInstanceOption");
        assert!(desktop_json.contains("\"configSummary\""));
        assert!(desktop_json.contains("\"versionInfo\""));
        assert!(desktop_json.contains("\"usageLimits\""));
        assert!(desktop_json.contains("\"usedPercent\":21.5"));
        assert!(desktop_json.contains("\"installMethod\":\"npm-global\""));
        assert!(desktop_json.contains("\"status\":\"update-available\""));
        assert!(desktop_json.contains("\"secretEnvKeys\":[\"OPENAI_API_KEY\"]"));
        assert!(desktop_json.contains("\"authState\":\"authenticated\""));
        assert!(desktop_json.contains("\"canSignIn\":true"));
        assert!(desktop_json.contains("\"canSignOut\":true"));
        assert!(
            desktop_json.contains("\"shadowHome\":\"/Users/dev/.pigcode/instances/codex/work\"")
        );
        assert!(desktop_json.contains("\"gcpProject\":\"my-vertex-proj\""));
        assert!(desktop_json.contains("\"gcpLocation\":\"us-central1\""));
        let decoded: AgentInstanceOption =
            serde_json::from_str(&desktop_json).expect("decode AgentInstanceOption");
        assert_eq!(decoded, opt);

        let mobile_opt = opt.for_role(DeviceRole::Mobile);
        assert!(mobile_opt.config_summary.is_none());
        assert!(mobile_opt.version_info.is_none());
        assert!(mobile_opt.usage_limits.is_none());
        assert!(mobile_opt.auth_summary.is_none());
        assert!(!mobile_opt.can_sign_in);
        assert!(!mobile_opt.can_sign_out);
        assert_eq!(mobile_opt.accent_color.as_deref(), Some("#2563EB"));
        let mobile_status = mobile_opt
            .status_message
            .as_deref()
            .expect("status message kept after redaction");
        assert!(!mobile_status.contains("/Users/dev"));
        assert!(!mobile_status.contains("C:\\Users\\dev"));
        assert!(mobile_status.contains("[host path]"));
        assert!(mobile_status.contains("https://docs.example.com/setup"));
        assert!(mobile_status.contains("/login"));

        let mobile_json = serde_json::to_string(&mobile_opt).expect("serialize mobile option");
        assert!(!mobile_json.contains("configSummary"));
        assert!(!mobile_json.contains("versionInfo"));
        assert!(!mobile_json.contains("usageLimits"));
        assert!(!mobile_json.contains("/usr/local/bin/my-acp"));
        assert!(!mobile_json.contains("OPENAI_API_KEY"));

        // Backwards compatibility: older JSON without new auth fields defaults cleanly.
        let legacy: AgentInstanceOption = serde_json::from_value(serde_json::json!({
            "id": "claude",
            "agentId": "claude",
            "displayName": "Claude Code",
            "available": true
        }))
        .expect("decode legacy AgentInstanceOption");
        assert!(legacy.enabled);
        assert_eq!(legacy.auth_state, None);
        assert!(!legacy.can_sign_in);
        assert!(!legacy.can_sign_out);
        assert!(legacy.custom_models.is_empty());
        assert!(!legacy.customized);
    }

    #[test]
    fn per_instance_auth_models_and_rpc_payloads_roundtrip() {
        let status = AgentAuthStatusResult {
            login_session_id: "login_agy_1".into(),
            instance_id: "antigravity-work".into(),
            phase: AgentAuthPhase::AwaitingCode,
            auth_url: Some(
                "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=abc123"
                    .into(),
            ),
            user_code: None,
            message: Some("请在浏览器中完成授权并粘贴回调码".into()),
            auth_state: Some(AgentAuthState::Unauthenticated),
            auth_summary: Some("等待授权码".into()),
        };
        let encoded = serde_json::to_value(&status).expect("encode AgentAuthStatusResult");
        assert_eq!(encoded["phase"], "awaiting-code");
        assert_eq!(encoded["authState"], "unauthenticated");
        assert_eq!(encoded["instanceId"], "antigravity-work");
        assert_eq!(
            serde_json::from_value::<AgentAuthStatusResult>(encoded)
                .expect("decode AgentAuthStatusResult"),
            status
        );

        let logout = methods::AgentAuthLogoutResult {
            instance_id: "antigravity-work".into(),
            logged_out: true,
            auth_state: AgentAuthState::Unauthenticated,
            auth_summary: Some("未登录 · 请点击使用 Google 登录".into()),
        };
        let logout_val = serde_json::to_value(&logout).expect("encode AgentAuthLogoutResult");
        assert_eq!(logout_val["loggedOut"], true);
        assert_eq!(logout_val["authState"], "unauthenticated");
        assert_eq!(
            serde_json::from_value::<methods::AgentAuthLogoutResult>(logout_val)
                .expect("decode AgentAuthLogoutResult"),
            logout
        );
    }

    #[test]
    fn sanitize_host_paths_for_mobile_redacts_file_uris_unc_and_cjk_brackets() {
        let input = "打开「/Users/alice/secret.txt」或 file:///Users/alice/id_rsa，还有 FILE:///C:/Users/bob/key.pem 与 \\\\fileserver\\share\\doc.md、\\\\?\\C:\\Users\\bob\\.env、以及【~/private/token】，保留 https://docs.example.com/a/b 和 /login。";
        let sanitized = sanitize_host_paths_for_mobile(input);
        assert!(!sanitized.contains("/Users/alice"), "{sanitized}");
        assert!(!sanitized.contains("file://"), "{sanitized}");
        assert!(!sanitized.contains("FILE://"), "{sanitized}");
        assert!(!sanitized.contains("fileserver"), "{sanitized}");
        assert!(!sanitized.contains("C:\\Users"), "{sanitized}");
        assert!(!sanitized.contains("~/private"), "{sanitized}");
        assert!(
            sanitized.contains("https://docs.example.com/a/b"),
            "{sanitized}"
        );
        assert!(sanitized.contains("/login"), "{sanitized}");
        assert!(sanitized.contains("「[host path]」"), "{sanitized}");
        assert!(sanitized.contains("【[host path]】"), "{sanitized}");
    }

    #[test]
    fn sanitize_host_paths_handles_url_delimiters_multi_slash_and_regex_escapes() {
        // Angle-bracket / CJK-delimited URLs must stop before adjacent host paths.
        let url_adjacent = "参考 <https://example.com/docs>/Users/alice/.ssh/id_rsa 和 https://example.com，/etc/passwd";
        let sanitized = sanitize_host_paths_for_mobile(url_adjacent);
        assert!(
            sanitized.contains("https://example.com/docs"),
            "{sanitized}"
        );
        assert!(sanitized.contains("https://example.com"), "{sanitized}");
        assert!(!sanitized.contains("/Users/alice"), "{sanitized}");
        assert!(!sanitized.contains("/etc/passwd"), "{sanitized}");

        // Repeated leading slashes must be redacted, while protocol-relative URLs and comments stay intact.
        let multi_slash = "查看 //Users/alice/.ssh/id_rsa 与 ///etc/passwd 及 //.ssh/config，但保留 //cdn.example.com/app.js 与 // TODO";
        let ms_out = sanitize_host_paths_for_mobile(multi_slash);
        assert!(!ms_out.contains("Users/alice"), "{ms_out}");
        assert!(!ms_out.contains("etc/passwd"), "{ms_out}");
        assert!(!ms_out.contains(".ssh/config"), "{ms_out}");
        assert!(ms_out.contains("//cdn.example.com/app.js"), "{ms_out}");
        assert!(ms_out.contains("// TODO"), "{ms_out}");

        // Regex / escape sequences (`\\d+`, `\\n`) MUST NOT trigger UNC path redaction!
        let regex_cmd = r#"grep "\\d+" && printf "\\n" && cat \\fileserver\share\secret.txt"#;
        let rx_out = sanitize_host_paths_for_mobile(regex_cmd);
        assert!(rx_out.contains(r#"grep "\\d+""#), "{rx_out}");
        assert!(rx_out.contains(r#"printf "\\n""#), "{rx_out}");
        assert!(!rx_out.contains("fileserver"), "{rx_out}");
        assert!(rx_out.contains("[host path]"), "{rx_out}");
    }

    #[test]
    fn round3_sanitize_host_paths_cjk_shell_markdown_url_and_unc_variants() {
        // 1. URL stop characters (`<`, `？`, `「`) prevent swallowing adjacent host paths.
        let url_cases = "看 https://example.com/ok？/Users/alice/.ssh/id_rsa 与 https://example.com「/Users/alice/key」和 https://example.com</Users/alice/secret>";
        let out = sanitize_host_paths_for_mobile(url_cases);
        assert!(out.contains("https://example.com/ok"), "{out}");
        assert!(!out.contains("/Users/alice"), "{out}");

        // 2. CJK prose without spaces, shell `&&`/`|`, markdown `**`, and CJK stop punctuation.
        let mixed = "已读取/Users/alice/.ssh/id_rsa；保存至~/private/token！位于C:\\Users\\bob\\.env？打开file://127.0.0.1/Users/alice/key。true&&/Users/alice/run.sh && echo hi|/Users/alice/bin/tool **/Users/alice/k** 但保留 设计/UI/UX";
        let m_out = sanitize_host_paths_for_mobile(mixed);
        assert!(!m_out.contains("/Users/alice"), "{m_out}");
        assert!(!m_out.contains("~/private"), "{m_out}");
        assert!(!m_out.contains("C:\\Users"), "{m_out}");
        assert!(!m_out.contains("file://"), "{m_out}");
        assert!(
            m_out.contains("；保存至"),
            "must stop at Chinese semicolon: {m_out}"
        );
        assert!(
            m_out.contains("！位于"),
            "must stop at Chinese exclamation: {m_out}"
        );
        assert!(
            m_out.contains("？打开"),
            "must stop at Chinese question mark: {m_out}"
        );
        assert!(
            m_out.contains("设计/UI/UX"),
            "must not mangle CJK prose: {m_out}"
        );

        // 3. Consecutive shell/regex escapes MUST NOT false-positive, while 4-backslash UNC MUST redact.
        let esc_and_unc = r#"printf "\\r\\n" && printf "\\n\\n" && grep "\\d+\\s+" && sed 's/a/\\1\\2/' && cat \\\\fileserver\\share\\secret.txt"#;
        let eu_out = sanitize_host_paths_for_mobile(esc_and_unc);
        assert!(eu_out.contains(r#"printf "\\r\\n""#), "{eu_out}");
        assert!(eu_out.contains(r#"printf "\\n\\n""#), "{eu_out}");
        assert!(eu_out.contains(r#"grep "\\d+\\s+""#), "{eu_out}");
        assert!(eu_out.contains(r#"sed 's/a/\\1\\2/'"#), "{eu_out}");
        assert!(!eu_out.contains("fileserver"), "{eu_out}");
        assert!(eu_out.contains("cat [host path]"), "{eu_out}");
    }

    #[test]
    fn round4_sanitize_host_paths_gfm_strikethrough_and_lowercase_cjk_root() {
        let input = "删除 ~~/Users/alice/.ssh/id_rsa~~ 与 ~~C:\\Users\\bob\\.env~~，保留 PROGRA~1；读取/users/alice/secret，访问/mnt/data/prod.db 与 /run/secrets/token。";
        let out = sanitize_host_paths_for_mobile(input);
        assert!(!out.contains("/Users/alice"), "{out}");
        assert!(!out.contains("C:\\Users\\bob"), "{out}");
        assert!(!out.contains("/users/alice"), "{out}");
        assert!(!out.contains("/mnt/data"), "{out}");
        assert!(!out.contains("/run/secrets"), "{out}");
        assert!(
            out.contains("~~[host path]~~"),
            "GFM strikethrough wrapper must stay intact around redacted paths: {out}"
        );
        assert!(
            out.contains("PROGRA~1"),
            "Windows 8.3 short filename PROGRA~1 must not be treated as tilde path: {out}"
        );
    }

    #[test]
    fn round5_sanitize_host_paths_unified_diff_prefixes_and_case_insensitive_non_file_urls() {
        let diff = "+/Users/alice/.ssh/id_rsa\n-/Users/alice/.env\n+C:\\Users\\bob\\key.pem\n+~/.aws/credentials\n#/etc/passwd";
        let diff_out = sanitize_host_paths_for_mobile(diff);
        assert_eq!(
            diff_out, "+[host path]\n-[host path]\n+[host path]\n+[host path]\n#[host path]",
            "unified diff +/- and # path prefixes must be redacted: {diff_out}"
        );

        let urls = "Visit HTTP://localhost:3000/api/v1, postgres://user:pass@localhost:5432/mydb, ws://localhost:8080/ws/chat, and FILE:///Users/alice/secret plus C://Users/alice/secret";
        let urls_out = sanitize_host_paths_for_mobile(urls);
        assert!(
            urls_out.contains("HTTP://localhost:3000/api/v1"),
            "{urls_out}"
        );
        assert!(
            urls_out.contains("postgres://user:pass@localhost:5432/mydb"),
            "{urls_out}"
        );
        assert!(
            urls_out.contains("ws://localhost:8080/ws/chat"),
            "{urls_out}"
        );
        assert!(!urls_out.contains("FILE:///Users/alice"), "{urls_out}");
        assert!(!urls_out.contains("C://Users/alice"), "{urls_out}");
    }

    #[test]
    fn round6_sanitize_host_paths_local_uris_embedded_query_and_at_prefix() {
        let local_uris = "DB sqlite:///Users/alice/.pigcode/pigcode.db sock unix:///Users/alice/.pigcode/host.sock repo git+file:///Users/alice/repo ide vscode://file/Users/alice/repo/src/main.rs cur cursor://file/Users/alice/app.dart";
        let out = sanitize_host_paths_for_mobile(local_uris);
        assert!(!out.contains("/Users/alice"), "{out}");
        assert!(!out.contains("sqlite:///"), "{out}");
        assert!(!out.contains("unix:///"), "{out}");
        assert!(!out.contains("git+file:///"), "{out}");
        assert!(!out.contains("vscode://file/"), "{out}");
        assert!(!out.contains("cursor://file/"), "{out}");
        assert_eq!(out.matches("[host path]").count(), 5, "{out}");

        // Embedded local path parameters inside non-file URLs must be redacted without harming
        // normal URL paths (`/oauth/cb`, `/users/123`).
        let embedded = "https://example.com/open?u=file:///Users/alice/.ssh/id_rsa&p=C:\\Users\\bob\\.env#frag and https://example.com/oauth/cb?next=/users/123";
        let emb_out = sanitize_host_paths_for_mobile(embedded);
        assert!(
            emb_out.contains("https://example.com/open?u=[host path]&p=[host path]#frag"),
            "{emb_out}"
        );
        assert!(
            emb_out.contains("https://example.com/oauth/cb?next=/users/123"),
            "{emb_out}"
        );

        // `@`-prefixed tool/mention paths must be redacted while preserving emails & npm scopes.
        let at_cases = "curl --data-binary @/Users/alice/.ssh/id_rsa -F file=@/Users/alice/secret.txt rustc @C:\\Users\\bob\\args.rsp @~/private/key user@example.com/a/b @scope/pkg";
        let at_out = sanitize_host_paths_for_mobile(at_cases);
        assert!(!at_out.contains("/Users/alice"), "{at_out}");
        assert!(!at_out.contains("C:\\Users\\bob"), "{at_out}");
        assert!(!at_out.contains("~/private"), "{at_out}");
        assert!(at_out.contains("user@example.com/a/b"), "{at_out}");
        assert!(at_out.contains("@scope/pkg"), "{at_out}");
    }

    #[test]
    fn round7_sanitize_url_stops_at_rfc3986_illegal_delimiters() {
        let pipe_cmd = "curl https://example.com|/Users/alice/bin/tool";
        let pipe_out = sanitize_host_paths_for_mobile(pipe_cmd);
        assert_eq!(pipe_out, "curl https://example.com|[host path]");

        let backslash_cmd = r"https://example.com\C:\Users\bob\.env";
        let backslash_out = sanitize_host_paths_for_mobile(backslash_cmd);
        assert_eq!(backslash_out, r"https://example.com\[host path]");

        let brace_cmd = "https://example.com{/Users/alice/key}";
        let brace_out = sanitize_host_paths_for_mobile(brace_cmd);
        assert_eq!(brace_out, "https://example.com{[host path]}");
    }

    #[test]
    fn round8_sanitize_url_query_backslash_delimiters_and_ipv6_preservation() {
        // R8-P1-9: Query/fragment backslash smuggling and `[`/`^` delimiters must redact paths.
        assert_eq!(
            sanitize_host_paths_for_mobile(r"https://example.com?a=1\C:\Users\bob\.env"),
            r"https://example.com?a=1\[host path]"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile(r"https://example.com?a=1\/Users/alice/.ssh/id_rsa"),
            r"https://example.com?a=1\[host path]"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile(r"https://example.com#x\file:///etc/passwd"),
            r"https://example.com#x\[host path]"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile("https://example.com[/Users/alice/.ssh/id_rsa]"),
            "https://example.com[[host path]]"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile("https://example.com^/Users/alice/.ssh/id_rsa"),
            "https://example.com^[host path]"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile("echo foo^/Users/alice/.ssh/id_rsa"),
            "echo foo^[host path]"
        );
        // Valid IPv6 literal URLs must NEVER be split or over-redacted.
        assert_eq!(
            sanitize_host_paths_for_mobile("http://[::1]/api/v1"),
            "http://[::1]/api/v1"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile("https://[2001:db8::1]:8443/v1/chat"),
            "https://[2001:db8::1]:8443/v1/chat"
        );
        assert_eq!(
            sanitize_host_paths_for_mobile("https://user@[::1]/v1/status"),
            "https://user@[::1]/v1/status"
        );
    }

    #[test]
    fn round9_sanitize_url_unc_win_drive_and_plus_paren_delimiters() {
        // R9-P1-10: UNC paths in query, Windows drive in URL path, and `+`/`(`-delimited paths.
        for (input, forbidden) in [
            (
                r"https://example.com?a=1\\fileserver\share\secret.txt",
                "fileserver",
            ),
            (
                r"https://example.com?a=1\\\\fileserver\\share\\secret.txt",
                "fileserver",
            ),
            (r"https://example.com/C:\Users\bob\.env", "Users"),
            (
                r"https://example.com/search?q=open+C:\Users\bob\.env",
                "bob",
            ),
            (
                "https://example.com/search?q=cat+file:///Users/alice/.ssh/id_rsa",
                "alice",
            ),
            (r"https://example.com?x=(C:\Users\bob\.env)", "bob"),
            ("https://example.com(/Users/alice/.ssh/id_rsa)", "alice"),
        ] {
            let out = sanitize_host_paths_for_mobile(input);
            assert!(
                !out.contains(forbidden) && out.contains("[host path]"),
                "R9-P1-10: `{input}` leaked `{forbidden}` -> `{out}`"
            );
        }
        // Benign URLs remain untouched.
        assert_eq!(
            sanitize_host_paths_for_mobile("https://example.com/search?q=hello+world&p=/v1/users"),
            "https://example.com/search?q=hello+world&p=/v1/users"
        );
    }

    #[test]
    fn round10_sanitize_url_embedded_unc_win_drive_ipv6_and_query_slash_paths() {
        // R10-P1-6: URL-path UNC, escaped UNC, `+`-delimited drive, `[C:\...]` malformed IPv6,
        // and query/fragment `/`-preceded drive / `file://` / `~/` host paths must all be redacted.
        for (input, forbidden) in [
            (
                r"https://example.com/\\fileserver\share\secret.txt",
                "fileserver",
            ),
            (
                r"https://example.com/\\\\fileserver\\share\\secret.txt",
                "fileserver",
            ),
            (
                r"https://example.com/foo\\fileserver\share\secret.txt",
                "fileserver",
            ),
            (r"https://example.com/open+C:\Users\bob\.env", "Users"),
            (r"https://[C:\Users\bob\.env]", "Users"),
            (r"https://example.com/?p=/C:\Users\bob\.env", "Users"),
            (
                "https://example.com/?p=/file:///Users/alice/.ssh/id_rsa",
                "alice",
            ),
            ("https://example.com/?p=/~/.ssh/id_rsa", "id_rsa"),
        ] {
            let out = sanitize_host_paths_for_mobile(input);
            assert!(
                !out.contains(forbidden) && out.contains("[host path]"),
                "R10-P1-6: `{input}` leaked `{forbidden}` -> `{out}`"
            );
        }
        // Benign URL path/query segments remain intact.
        assert_eq!(
            sanitize_host_paths_for_mobile(
                "https://example.com/api/v1/users?p=/v1/orders&sort=asc"
            ),
            "https://example.com/api/v1/users?p=/v1/orders&sort=asc"
        );
    }
}
