use pigcode_protocol::bots::{
    BotAvatarConfig, BotBackupModel, BotChangedParams, BotChannelAuthorKind, BotChannelId,
    BotChannelMessage, BotChannelMessageId, BotChannelSummary, BotCodeWorktreeMode,
    BotConnectorConnectionState, BotConnectorId, BotConnectorKind, BotConnectorPairingListParams,
    BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, BotConnectorPairingStatus, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTransport, BotCreateParams, BotCreateResult, BotDeleteParams,
    BotDeleteResult, BotDetail, BotDocReadParams, BotDocReadResult, BotDocWriteParams,
    BotDocWriteResult, BotEstopChangedParams, BotEstopSetParams, BotEstopStatus,
    BotExternalActionPolicy, BotGetParams, BotGetResult, BotId, BotItemAnswerParams,
    BotItemAnswerResult, BotItemChangedParams, BotItemId, BotItemListParams, BotItemListResult,
    BotItemQuestion, BotItemSnoozeParams, BotItemSnoozeResult, BotItemStatus, BotItemSummary,
    BotLearningId, BotLearningKind, BotLearningProposal, BotLearningStatus, BotListParams,
    BotListResult, BotMemoryMode, BotNotifyPolicy, BotPermissionLevel, BotRoutineDeleteResult,
    BotRoutineId, BotRoutineIdParams, BotRoutineListParams, BotRoutineListResult,
    BotRoutineMissedPolicy, BotRoutineRunChangedParams, BotRoutineRunId, BotRoutineRunNowResult,
    BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineSummary,
    BotRoutineToggleParams, BotRoutineToggleResult, BotRoutineTriggerKind, BotRoutineUpsertParams,
    BotRoutineUpsertResult, BotSummary, BotTaskArchiveParams, BotTaskArchiveResult,
    BotTaskChangedParams, BotTaskCreateParams, BotTaskCreateResult, BotTaskListParams,
    BotTaskListResult, BotTaskState, BotTaskSummary, BotThreadKind, BotUnattendedPolicy,
    BotUpdateParams, BotUpdateResult, HostDesktopActivityParams, HostDesktopActivityResult,
    InitiatorKind,
};
use pigcode_protocol::domain::{
    DeviceRole, HostEvent, HostId, ProjectId, RunId, SkillRef, ThreadId, WorktreeId,
};
use pigcode_protocol::methods::{authorize_method, desktop_only, notifications, shared};
use pigcode_protocol::rpc::ErrorCode;
use serde_json::json;

fn sample_bot_summary() -> BotSummary {
    BotSummary {
        id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        slug: "code-watch".into(),
        name: "代码值班".into(),
        title: "CI 守卫".into(),
        description: "Watches PRs and CI failures".into(),
        avatar: BotAvatarConfig {
            accent_hex: Some("#3B82F6".into()),
            emoji: Some("🤖".into()),
            glyph: None,
            chat_color_hex: None,
        },
        default_agent_id: "claude".into(),
        default_instance_id: Some("claude-default".into()),
        default_model_id: Some("claude-sonnet-4-5".into()),
        home_thread_id: Some(ThreadId("th_home_01".into())),
        permission_level: BotPermissionLevel::Workspace,
        paused: false,
        needs_you_count: 1,
        active_task_count: 2,
        main_unread: true,
        side_unread_dot: false,
        last_preview: Some("CI failed on main".into()),
        updated_at: "2026-12-05T11:00:00Z".into(),
    }
}

fn sample_bot_detail() -> BotDetail {
    BotDetail {
        summary: sample_bot_summary(),
        default_effort: Some("high".into()),
        backup_models: vec![BotBackupModel {
            agent_id: "codex".into(),
            instance_id: Some("codex-default".into()),
            model_id: Some("gpt-5".into()),
            effort: None,
        }],
        linked_project_ids: vec![ProjectId("proj_1".into())],
        excluded_folders: vec!["/Users/dev/secrets".into(), "/Users/dev/repo/.env".into()],
        external_action_policy: BotExternalActionPolicy::Ask,
        unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
        code_task_worktree_mode: BotCodeWorktreeMode::Auto,
        max_concurrent_tasks: 3,
        memory_mode: BotMemoryMode::Auto,
        tool_grants: None,
        notify_policy: BotNotifyPolicy::default(),
        created_at: "2026-12-05T10:00:00Z".into(),
    }
}

fn sample_routine_summary() -> BotRoutineSummary {
    BotRoutineSummary {
        id: BotRoutineId("rtn_01".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        name: "Hourly CI check".into(),
        enabled: true,
        trigger_kind: BotRoutineTriggerKind::Cron,
        schedule_spec: Some("0 * * * *".into()),
        timezone: "UTC".into(),
        precheck_cmd: Some("git fetch --dry-run && test -f /Users/dev/flag".into()),
        session_mode: BotRoutineSessionMode::Isolated,
        target_project_id: Some(ProjectId("proj_1".into())),
        unattended_override: Some(BotUnattendedPolicy::FailClosed),
        agent_id: None,
        instance_id: None,
        model_id: None,
        effort: None,
        prompt: "Check CI status".into(),
        skill_refs: vec![SkillRef {
            id: "global:review".into(),
            name: "review".into(),
        }],
        missed_run_policy: BotRoutineMissedPolicy::Skip,
        next_run_at: Some("2026-12-05T12:00:00Z".into()),
        quota_hold_until: None,
        consecutive_failures: 0,
        auto_paused_reason: None,
        updated_at: "2026-12-05T11:00:00Z".into(),
    }
}

#[test]
fn bot_defaults_enums_and_ids_match_spec() {
    assert_eq!(BotPermissionLevel::default(), BotPermissionLevel::Workspace);
    assert_eq!(
        BotExternalActionPolicy::default(),
        BotExternalActionPolicy::Ask
    );
    assert_eq!(
        BotUnattendedPolicy::default(),
        BotUnattendedPolicy::ParkNeedsYou
    );
    assert_eq!(BotCodeWorktreeMode::default(), BotCodeWorktreeMode::Auto);
    assert_eq!(BotMemoryMode::default(), BotMemoryMode::Auto);
    assert_eq!(BotThreadKind::default(), BotThreadKind::User);
    assert_eq!(
        BotRoutineSessionMode::default(),
        BotRoutineSessionMode::Isolated
    );
    assert_eq!(
        BotRoutineMissedPolicy::default(),
        BotRoutineMissedPolicy::Skip
    );
    assert_eq!(InitiatorKind::default(), InitiatorKind::Person);

    let notify = BotNotifyPolicy::default();
    assert!(notify.needs_you);
    assert!(notify.failures);
    assert!(!notify.task_complete);
    assert_eq!(notify.desktop_suppress_secs, 30);
    assert_eq!(notify.mobile_cascade_secs, 60);

    // Deserializing `{}` yields identical BotNotifyPolicy defaults.
    let decoded_notify: BotNotifyPolicy =
        serde_json::from_value(json!({})).expect("decode empty notify policy");
    assert_eq!(decoded_notify, notify);

    // Newtypes are transparent strings.
    assert_eq!(
        serde_json::to_value(BotId("bot_1".into())).unwrap(),
        json!("bot_1")
    );
    assert_eq!(
        serde_json::to_value(BotItemId("item_1".into())).unwrap(),
        json!("item_1")
    );
    assert_eq!(
        serde_json::to_value(BotRoutineId("rtn_1".into())).unwrap(),
        json!("rtn_1")
    );
    assert_eq!(
        serde_json::to_value(BotRoutineRunId("rrun_1".into())).unwrap(),
        json!("rrun_1")
    );

    // Kebab-case wire encoding checks for all enums.
    assert_eq!(
        serde_json::to_string(&BotPermissionLevel::Workspace).unwrap(),
        "\"workspace\""
    );
    assert_eq!(
        serde_json::to_string(&BotPermissionLevel::Ask).unwrap(),
        "\"ask\""
    );
    assert_eq!(
        serde_json::to_string(&BotPermissionLevel::Full).unwrap(),
        "\"full\""
    );
    assert_eq!(
        serde_json::to_string(&BotUnattendedPolicy::ParkNeedsYou).unwrap(),
        "\"park-needs-you\""
    );
    assert_eq!(
        serde_json::to_string(&BotUnattendedPolicy::FailClosed).unwrap(),
        "\"fail-closed\""
    );
    assert_eq!(
        serde_json::to_string(&BotThreadKind::BotHome).unwrap(),
        "\"bot-home\""
    );
    assert_eq!(
        serde_json::to_string(&BotThreadKind::BotSideTask).unwrap(),
        "\"bot-side-task\""
    );
    assert_eq!(
        serde_json::to_string(&BotThreadKind::BotRoutine).unwrap(),
        "\"bot-routine\""
    );
    assert_eq!(
        serde_json::to_string(&BotThreadKind::BotChannel).unwrap(),
        "\"bot-channel\""
    );
    assert_eq!(
        serde_json::to_string(&BotTaskState::Queued).unwrap(),
        "\"queued\""
    );
    assert_eq!(
        serde_json::to_string(&BotItemStatus::NeedsYou).unwrap(),
        "\"needs-you\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineTriggerKind::Interval).unwrap(),
        "\"interval\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineSessionMode::ReuseSideThread).unwrap(),
        "\"reuse-side-thread\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineMissedPolicy::RunOnceWithinGrace).unwrap(),
        "\"run-once-within-grace\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineRunStatus::SkippedPrecheck).unwrap(),
        "\"skipped-precheck\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineRunStatus::SkippedQuota).unwrap(),
        "\"skipped-quota\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineRunStatus::SkippedEstop).unwrap(),
        "\"skipped-estop\""
    );
    assert_eq!(
        serde_json::to_string(&BotRoutineRunStatus::QuietOk).unwrap(),
        "\"quiet-ok\""
    );
    assert_eq!(
        serde_json::to_string(&InitiatorKind::Handoff).unwrap(),
        "\"handoff\""
    );
}

#[test]
fn bot_for_role_redacts_host_paths_and_shell_commands_on_mobile() {
    let detail = sample_bot_detail();
    let desktop_detail = detail.clone().for_role(DeviceRole::Desktop);
    assert_eq!(desktop_detail.excluded_folders.len(), 2);

    let mobile_detail = detail.for_role(DeviceRole::Mobile);
    assert!(mobile_detail.excluded_folders.is_empty());
    let mobile_json = serde_json::to_string(&mobile_detail).expect("encode mobile detail");
    assert!(!mobile_json.contains("/Users/dev/secrets"));

    let routine = sample_routine_summary();
    let desktop_routine = routine.clone().for_role(DeviceRole::Desktop);
    assert!(desktop_routine.precheck_cmd.is_some());

    let mobile_routine = routine.for_role(DeviceRole::Mobile);
    assert_eq!(mobile_routine.precheck_cmd, None);
    let mobile_routine_json =
        serde_json::to_string(&mobile_routine).expect("encode mobile routine");
    assert!(!mobile_routine_json.contains("precheckCmd"));
    assert!(!mobile_routine_json.contains("/Users/dev/flag"));
}

#[test]
fn bot_rpc_payloads_and_host_events_roundtrip_in_camel_case() {
    let detail = sample_bot_detail();
    let summary = detail.summary.clone();
    let routine = sample_routine_summary();
    let estop = BotEstopStatus {
        engaged: true,
        reason: Some("manual stop".into()),
        updated_at: Some("2026-12-05T11:10:00Z".into()),
    };
    let task = BotTaskSummary {
        thread_id: ThreadId("th_side_1".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        title: "Fix flaky test".into(),
        state: BotTaskState::Running,
        hold_reason: None,
        project_id: Some(ProjectId("proj_1".into())),
        worktree_id: Some(WorktreeId("wt_1".into())),
        routine_id: Some(BotRoutineId("rtn_01".into())),
        is_archived_topic: false,
        has_conversation: Some(true),
        unread: true,
        updated_at: "2026-12-05T11:05:00Z".into(),
    };
    let item = BotItemSummary {
        id: BotItemId("item_01".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        number: 7,
        title: "Publish tag v1.0?".into(),
        description: "All checks passed.".into(),
        status: BotItemStatus::NeedsYou,
        source: "routine".into(),
        thread_id: Some(ThreadId("th_side_1".into())),
        question: Some(BotItemQuestion {
            prompt: "Confirm release?".into(),
            options: vec!["Publish".into(), "Cancel".into()],
            recommended_index: Some(0),
            allow_free_text: true,
        }),
        wait_reason: None,
        close_note: None,
        snoozed_until: None,
        version: 3,
        created_at: "2026-12-05T11:00:00Z".into(),
        updated_at: "2026-12-05T11:05:00Z".into(),
    };
    let run = BotRoutineRunSummary {
        id: BotRoutineRunId("rrun_01".into()),
        routine_id: BotRoutineId("rtn_01".into()),
        scheduled_instant: "2026-12-05T11:00:00Z".into(),
        run_id: Some(RunId("run_01".into())),
        status: BotRoutineRunStatus::Notified,
        summary: Some("Found 1 failing job".into()),
        started_at: "2026-12-05T11:00:01Z".into(),
        finished_at: Some("2026-12-05T11:00:15Z".into()),
    };

    // BotItemQuestion defaults allow_free_text = true when omitted.
    let q_decoded: BotItemQuestion =
        serde_json::from_value(json!({"prompt": "Proceed?"})).expect("decode minimal question");
    assert!(q_decoded.allow_free_text);
    assert!(q_decoded.options.is_empty());

    // BotUpdateParams tri-state Option<Option<String>> distinguishes omitted vs null vs value
    // across both deserialization and serialization roundtrips.
    let upd_omitted: BotUpdateParams =
        serde_json::from_value(json!({"botId": "bot_01"})).expect("decode omitted");
    assert_eq!(upd_omitted.default_instance_id, None);
    assert_eq!(upd_omitted.default_model_id, None);
    assert_eq!(upd_omitted.default_effort, None);
    let upd_omitted_json = serde_json::to_value(&upd_omitted).expect("encode omitted");
    assert_eq!(upd_omitted_json, json!({"botId": "bot_01"}));
    assert_eq!(
        serde_json::from_value::<BotUpdateParams>(upd_omitted_json).expect("roundtrip omitted"),
        upd_omitted
    );

    let upd_null: BotUpdateParams = serde_json::from_value(json!({
        "botId": "bot_01",
        "defaultInstanceId": null,
        "defaultModelId": null,
        "defaultEffort": null
    }))
    .expect("decode explicit null");
    assert_eq!(upd_null.default_instance_id, Some(None));
    assert_eq!(upd_null.default_model_id, Some(None));
    assert_eq!(upd_null.default_effort, Some(None));
    let upd_null_json = serde_json::to_value(&upd_null).expect("encode explicit null");
    assert_eq!(
        upd_null_json,
        json!({
            "botId": "bot_01",
            "defaultInstanceId": null,
            "defaultModelId": null,
            "defaultEffort": null
        })
    );
    assert_eq!(
        serde_json::from_value::<BotUpdateParams>(upd_null_json).expect("roundtrip null"),
        upd_null
    );

    let upd_val: BotUpdateParams = serde_json::from_value(json!({
        "botId": "bot_01",
        "defaultInstanceId": "codex-default",
        "defaultModelId": "gpt-5",
        "defaultEffort": "xhigh"
    }))
    .expect("decode explicit string");
    assert_eq!(
        upd_val.default_instance_id,
        Some(Some("codex-default".into()))
    );
    assert_eq!(upd_val.default_model_id, Some(Some("gpt-5".into())));
    assert_eq!(upd_val.default_effort, Some(Some("xhigh".into())));
    let upd_val_json = serde_json::to_value(&upd_val).expect("encode explicit string");
    assert_eq!(
        upd_val_json,
        json!({
            "botId": "bot_01",
            "defaultInstanceId": "codex-default",
            "defaultModelId": "gpt-5",
            "defaultEffort": "xhigh"
        })
    );
    assert_eq!(
        serde_json::from_value::<BotUpdateParams>(upd_val_json).expect("roundtrip value"),
        upd_val
    );

    // BotRoutineUpsertParams defaults timezone to "UTC" and omits `None` model selector fields.
    let upsert_min: BotRoutineUpsertParams = serde_json::from_value(json!({
        "botId": "bot_01",
        "name": "Nightly",
        "enabled": true,
        "triggerKind": "cron",
        "prompt": "Run check"
    }))
    .expect("decode minimal routine upsert");
    assert_eq!(upsert_min.timezone, "UTC");
    assert_eq!(upsert_min.session_mode, BotRoutineSessionMode::Isolated);
    assert_eq!(upsert_min.missed_run_policy, BotRoutineMissedPolicy::Skip);
    assert_eq!(upsert_min.agent_id, None);
    assert_eq!(upsert_min.instance_id, None);
    assert_eq!(upsert_min.model_id, None);
    assert_eq!(upsert_min.effort, None);
    let upsert_min_json = serde_json::to_value(&upsert_min).expect("serialize minimal upsert");
    for omitted in ["agentId", "instanceId", "modelId", "effort"] {
        assert!(
            upsert_min_json.get(omitted).is_none(),
            "None {omitted} must be omitted on the wire"
        );
    }

    // Explicit per-routine Agent & Model selector fields roundtrip cleanly and survive Mobile
    // `for_role` redaction (which strips host-local `precheckCmd` only).
    let upsert_with_model = BotRoutineUpsertParams {
        agent_id: Some("codex".into()),
        instance_id: Some("codex-work".into()),
        model_id: Some("gpt-5.3-codex".into()),
        effort: Some("high".into()),
        ..upsert_min
    };
    let upsert_with_model_json =
        serde_json::to_value(&upsert_with_model).expect("serialize routine upsert with model");
    assert_eq!(upsert_with_model_json["agentId"], "codex");
    assert_eq!(upsert_with_model_json["instanceId"], "codex-work");
    assert_eq!(upsert_with_model_json["modelId"], "gpt-5.3-codex");
    assert_eq!(upsert_with_model_json["effort"], "high");
    assert_eq!(
        serde_json::from_value::<BotRoutineUpsertParams>(upsert_with_model_json)
            .expect("roundtrip routine upsert with model"),
        upsert_with_model
    );

    let mut summary_with_model = sample_routine_summary();
    summary_with_model.agent_id = Some("codex".into());
    summary_with_model.instance_id = Some("codex-work".into());
    summary_with_model.model_id = Some("gpt-5.3-codex".into());
    summary_with_model.effort = Some("high".into());
    let summary_json =
        serde_json::to_value(&summary_with_model).expect("serialize routine summary with model");
    assert_eq!(summary_json["agentId"], "codex");
    assert_eq!(summary_json["instanceId"], "codex-work");
    assert_eq!(summary_json["modelId"], "gpt-5.3-codex");
    assert_eq!(summary_json["effort"], "high");
    assert_eq!(
        serde_json::from_value::<BotRoutineSummary>(summary_json)
            .expect("roundtrip routine summary with model"),
        summary_with_model
    );
    let mobile_routine = summary_with_model.clone().for_role(DeviceRole::Mobile);
    assert_eq!(mobile_routine.precheck_cmd, None);
    assert_eq!(mobile_routine.agent_id.as_deref(), Some("codex"));
    assert_eq!(mobile_routine.instance_id.as_deref(), Some("codex-work"));
    assert_eq!(mobile_routine.model_id.as_deref(), Some("gpt-5.3-codex"));
    assert_eq!(mobile_routine.effort.as_deref(), Some("high"));

    // Legacy BotRoutineSummary JSON without the 4 optional model selector fields still decodes.
    let mut legacy_routine_json =
        serde_json::to_value(sample_routine_summary()).expect("serialize legacy routine");
    let legacy_obj = legacy_routine_json.as_object_mut().expect("object");
    for key in ["agentId", "instanceId", "modelId", "effort"] {
        assert!(!legacy_obj.contains_key(key));
    }
    let decoded_legacy: BotRoutineSummary =
        serde_json::from_value(legacy_routine_json).expect("decode legacy routine summary");
    assert_eq!(decoded_legacy.agent_id, None);
    assert_eq!(decoded_legacy.instance_id, None);
    assert_eq!(decoded_legacy.model_id, None);
    assert_eq!(decoded_legacy.effort, None);

    // Roundtrip all RPC params/results and notification payloads.
    let list_params = BotListParams::default();
    assert!(!list_params.include_archived);
    let list_res = BotListResult {
        bots: vec![summary.clone()],
        estop: estop.clone(),
    };
    assert_eq!(
        serde_json::from_value::<BotListResult>(serde_json::to_value(&list_res).unwrap()).unwrap(),
        list_res
    );

    let get_params = BotGetParams {
        bot_id: BotId("bot_01".into()),
    };
    let get_res = BotGetResult {
        bot: detail.clone(),
    };
    assert_eq!(
        serde_json::from_value::<BotGetParams>(serde_json::to_value(&get_params).unwrap()).unwrap(),
        get_params
    );
    assert_eq!(
        serde_json::from_value::<BotGetResult>(serde_json::to_value(&get_res).unwrap()).unwrap(),
        get_res
    );

    let create_params = BotCreateParams {
        request_id: None,
        name: "Watcher".into(),
        slug: Some("watcher".into()),
        title: "CI".into(),
        description: "Desc".into(),
        avatar: BotAvatarConfig::default(),
        default_agent_id: "claude".into(),
        default_instance_id: None,
        default_model_id: None,
        default_effort: None,
        permission_level: BotPermissionLevel::Workspace,
        linked_project_ids: vec![ProjectId("proj_1".into())],
    };
    let create_res = BotCreateResult {
        bot: detail.clone(),
    };
    let update_res = BotUpdateResult { bot: detail };
    let delete_params = BotDeleteParams {
        bot_id: BotId("bot_01".into()),
        purge_files: true,
    };
    let delete_res = BotDeleteResult { deleted: true };
    let doc_read_params = BotDocReadParams {
        bot_id: BotId("bot_01".into()),
        topic: Some("deploy".into()),
    };
    let doc_read_res = BotDocReadResult {
        content: "# SOUL".into(),
        updated_at: Some("2026-12-05T11:00:00Z".into()),
    };
    let doc_write_params = BotDocWriteParams {
        bot_id: BotId("bot_01".into()),
        topic: None,
        content: "# SOUL v2".into(),
    };
    let doc_write_res = BotDocWriteResult {
        updated_at: "2026-12-05T11:12:00Z".into(),
    };
    let task_list_params = BotTaskListParams {
        draft_thread_ids: Vec::new(),
        bot_id: BotId("bot_01".into()),
        include_archived: false,
    };
    let task_list_res = BotTaskListResult {
        tasks: vec![task.clone()],
    };
    let task_create_params = BotTaskCreateParams {
        bot_id: BotId("bot_01".into()),
        title: "Fix build".into(),
        prompt: "Inspect CI failure".into(),
        project_id: Some(ProjectId("proj_1".into())),
        use_worktree: Some(true),
    };
    let task_create_res = BotTaskCreateResult { task: task.clone() };
    let task_archive_params = BotTaskArchiveParams {
        bot_id: BotId("bot_01".into()),
        thread_id: ThreadId("th_side_1".into()),
        archived: true,
    };
    let task_archive_res = BotTaskArchiveResult { task: task.clone() };
    let item_list_params = BotItemListParams {
        bot_id: Some(BotId("bot_01".into())),
        only_needs_you: true,
        include_closed: false,
    };
    let item_list_res = BotItemListResult {
        items: vec![item.clone()],
    };
    let item_answer_params = BotItemAnswerParams {
        item_id: BotItemId("item_01".into()),
        selected_option_index: Some(0),
        text: None,
        expected_version: Some(3),
    };
    let item_answer_res = BotItemAnswerResult { item: item.clone() };
    let item_snooze_params = BotItemSnoozeParams {
        item_id: BotItemId("item_01".into()),
        snooze_minutes: 60,
    };
    let item_snooze_res = BotItemSnoozeResult { item: item.clone() };
    let routine_list_params = BotRoutineListParams {
        bot_id: BotId("bot_01".into()),
    };
    let routine_list_res = BotRoutineListResult {
        routines: vec![routine.clone()],
        recent_runs: vec![run.clone()],
    };
    let routine_upsert_res = BotRoutineUpsertResult {
        routine: routine.clone(),
    };
    let routine_toggle_params = BotRoutineToggleParams {
        routine_id: BotRoutineId("rtn_01".into()),
        enabled: false,
    };
    let routine_toggle_res = BotRoutineToggleResult { routine };
    let routine_id_params = BotRoutineIdParams {
        routine_id: BotRoutineId("rtn_01".into()),
    };
    let routine_run_now_res = BotRoutineRunNowResult { run: run.clone() };
    let routine_delete_res = BotRoutineDeleteResult { deleted: true };
    let estop_set_params = BotEstopSetParams {
        engaged: true,
        reason: Some("incident".into()),
    };
    let activity_params = HostDesktopActivityParams {
        idle_secs: 12,
        window_focused: true,
    };
    let activity_res = HostDesktopActivityResult { recorded: true };

    assert_eq!(
        serde_json::from_value::<BotCreateParams>(serde_json::to_value(&create_params).unwrap())
            .unwrap(),
        create_params
    );
    assert_eq!(
        serde_json::from_value::<BotCreateResult>(serde_json::to_value(&create_res).unwrap())
            .unwrap(),
        create_res
    );
    assert_eq!(
        serde_json::from_value::<BotUpdateResult>(serde_json::to_value(&update_res).unwrap())
            .unwrap(),
        update_res
    );
    assert_eq!(
        serde_json::from_value::<BotDeleteParams>(serde_json::to_value(&delete_params).unwrap())
            .unwrap(),
        delete_params
    );
    assert_eq!(
        serde_json::from_value::<BotDeleteResult>(serde_json::to_value(&delete_res).unwrap())
            .unwrap(),
        delete_res
    );
    assert_eq!(
        serde_json::from_value::<BotDocReadParams>(serde_json::to_value(&doc_read_params).unwrap())
            .unwrap(),
        doc_read_params
    );
    assert_eq!(
        serde_json::from_value::<BotDocReadResult>(serde_json::to_value(&doc_read_res).unwrap())
            .unwrap(),
        doc_read_res
    );
    assert_eq!(
        serde_json::from_value::<BotDocWriteParams>(
            serde_json::to_value(&doc_write_params).unwrap()
        )
        .unwrap(),
        doc_write_params
    );
    assert_eq!(
        serde_json::from_value::<BotDocWriteResult>(serde_json::to_value(&doc_write_res).unwrap())
            .unwrap(),
        doc_write_res
    );
    assert_eq!(
        serde_json::from_value::<BotTaskListParams>(
            serde_json::to_value(&task_list_params).unwrap()
        )
        .unwrap(),
        task_list_params
    );
    assert_eq!(
        serde_json::from_value::<BotTaskListResult>(serde_json::to_value(&task_list_res).unwrap())
            .unwrap(),
        task_list_res
    );
    assert_eq!(
        serde_json::from_value::<BotTaskCreateParams>(
            serde_json::to_value(&task_create_params).unwrap()
        )
        .unwrap(),
        task_create_params
    );
    assert_eq!(
        serde_json::from_value::<BotTaskCreateResult>(
            serde_json::to_value(&task_create_res).unwrap()
        )
        .unwrap(),
        task_create_res
    );
    assert_eq!(
        serde_json::from_value::<BotTaskArchiveParams>(
            serde_json::to_value(&task_archive_params).unwrap()
        )
        .unwrap(),
        task_archive_params
    );
    assert_eq!(
        serde_json::from_value::<BotTaskArchiveResult>(
            serde_json::to_value(&task_archive_res).unwrap()
        )
        .unwrap(),
        task_archive_res
    );
    assert_eq!(
        serde_json::from_value::<BotItemListParams>(
            serde_json::to_value(&item_list_params).unwrap()
        )
        .unwrap(),
        item_list_params
    );
    assert_eq!(
        serde_json::from_value::<BotItemListResult>(serde_json::to_value(&item_list_res).unwrap())
            .unwrap(),
        item_list_res
    );
    assert_eq!(
        serde_json::from_value::<BotItemAnswerParams>(
            serde_json::to_value(&item_answer_params).unwrap()
        )
        .unwrap(),
        item_answer_params
    );
    assert_eq!(
        serde_json::from_value::<BotItemAnswerResult>(
            serde_json::to_value(&item_answer_res).unwrap()
        )
        .unwrap(),
        item_answer_res
    );
    assert_eq!(
        serde_json::from_value::<BotItemSnoozeParams>(
            serde_json::to_value(&item_snooze_params).unwrap()
        )
        .unwrap(),
        item_snooze_params
    );
    assert_eq!(
        serde_json::from_value::<BotItemSnoozeResult>(
            serde_json::to_value(&item_snooze_res).unwrap()
        )
        .unwrap(),
        item_snooze_res
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineListParams>(
            serde_json::to_value(&routine_list_params).unwrap()
        )
        .unwrap(),
        routine_list_params
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineListResult>(
            serde_json::to_value(&routine_list_res).unwrap()
        )
        .unwrap(),
        routine_list_res
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineUpsertResult>(
            serde_json::to_value(&routine_upsert_res).unwrap()
        )
        .unwrap(),
        routine_upsert_res
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineToggleParams>(
            serde_json::to_value(&routine_toggle_params).unwrap()
        )
        .unwrap(),
        routine_toggle_params
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineToggleResult>(
            serde_json::to_value(&routine_toggle_res).unwrap()
        )
        .unwrap(),
        routine_toggle_res
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineIdParams>(
            serde_json::to_value(&routine_id_params).unwrap()
        )
        .unwrap(),
        routine_id_params
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineRunNowResult>(
            serde_json::to_value(&routine_run_now_res).unwrap()
        )
        .unwrap(),
        routine_run_now_res
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineDeleteResult>(
            serde_json::to_value(&routine_delete_res).unwrap()
        )
        .unwrap(),
        routine_delete_res
    );
    assert_eq!(
        serde_json::from_value::<BotEstopSetParams>(
            serde_json::to_value(&estop_set_params).unwrap()
        )
        .unwrap(),
        estop_set_params
    );
    assert_eq!(
        serde_json::from_value::<HostDesktopActivityParams>(
            serde_json::to_value(&activity_params).unwrap()
        )
        .unwrap(),
        activity_params
    );
    assert_eq!(
        serde_json::from_value::<HostDesktopActivityResult>(
            serde_json::to_value(&activity_res).unwrap()
        )
        .unwrap(),
        activity_res
    );

    // Notification param structs
    let n_bot = BotChangedParams {
        bot: summary.clone(),
        removed: false,
    };
    let n_task = BotTaskChangedParams { task: task.clone() };
    let n_item = BotItemChangedParams { item: item.clone() };
    let n_run = BotRoutineRunChangedParams {
        bot_id: BotId("bot_01".into()),
        run: run.clone(),
    };
    let n_estop = BotEstopChangedParams {
        estop: estop.clone(),
    };
    assert_eq!(
        serde_json::from_value::<BotChangedParams>(serde_json::to_value(&n_bot).unwrap()).unwrap(),
        n_bot
    );
    assert_eq!(
        serde_json::from_value::<BotTaskChangedParams>(serde_json::to_value(&n_task).unwrap())
            .unwrap(),
        n_task
    );
    assert_eq!(
        serde_json::from_value::<BotItemChangedParams>(serde_json::to_value(&n_item).unwrap())
            .unwrap(),
        n_item
    );
    assert_eq!(
        serde_json::from_value::<BotRoutineRunChangedParams>(serde_json::to_value(&n_run).unwrap())
            .unwrap(),
        n_run
    );
    assert_eq!(
        serde_json::from_value::<BotEstopChangedParams>(serde_json::to_value(&n_estop).unwrap())
            .unwrap(),
        n_estop
    );

    // HostEvent additive Bot variants roundtrip with expected kebab-case `type` tags.
    let host_events = [
        (
            "bot-changed",
            HostEvent::BotChanged {
                bot: summary,
                removed: false,
            },
        ),
        ("bot-task-changed", HostEvent::BotTaskChanged { task }),
        ("bot-item-changed", HostEvent::BotItemChanged { item }),
        (
            "bot-routine-run-changed",
            HostEvent::BotRoutineRunChanged {
                bot_id: BotId("bot_01".into()),
                run,
            },
        ),
        ("bot-estop-changed", HostEvent::BotEstopChanged { estop }),
    ];
    for (expected_tag, ev) in host_events {
        let encoded = serde_json::to_value(&ev).expect("serialize HostEvent");
        assert_eq!(encoded["type"], expected_tag);
        let decoded: HostEvent = serde_json::from_value(encoded).expect("deserialize HostEvent");
        assert_eq!(decoded, ev);
    }
}

#[test]
fn bot_method_constants_and_role_authorization_match_spec() {
    // All 20 shared methods allowed for both Desktop and Mobile.
    let shared_bot_methods = [
        (shared::BOT_LIST, "bot.list"),
        (shared::BOT_GET, "bot.get"),
        (shared::BOT_TASK_LIST, "bot.task.list"),
        (shared::BOT_TASK_CREATE, "bot.task.create"),
        (shared::BOT_TASK_ARCHIVE, "bot.task.archive"),
        (shared::BOT_ITEM_LIST, "bot.item.list"),
        (shared::BOT_ITEM_ANSWER, "bot.item.answer"),
        (shared::BOT_ITEM_SNOOZE, "bot.item.snooze"),
        (shared::BOT_ROUTINE_LIST, "bot.routine.list"),
        (shared::BOT_ROUTINE_RUN_NOW, "bot.routine.runNow"),
        (shared::BOT_ROUTINE_TOGGLE, "bot.routine.toggle"),
        (shared::BOT_ESTOP_GET, "bot.estop.get"),
        (shared::BOT_ESTOP_SET, "bot.estop.set"),
        (shared::BOT_LEARNING_LIST, "bot.learning.list"),
        (shared::BOT_LEARNING_DECIDE, "bot.learning.decide"),
        (
            shared::BOT_CONNECTOR_PAIRING_LIST,
            "bot.connector.pairingList",
        ),
        (
            shared::BOT_CONNECTOR_PAIRING_RESOLVE,
            "bot.connector.pairingResolve",
        ),
        (shared::BOT_CHANNEL_LIST, "bot.channel.list"),
        (shared::BOT_CHANNEL_MESSAGES, "bot.channel.messages"),
        (shared::BOT_CHANNEL_SEND, "bot.channel.send"),
    ];
    for (method, expected) in shared_bot_methods {
        assert_eq!(method, expected);
        assert_eq!(
            authorize_method(DeviceRole::Desktop, method),
            Ok(()),
            "{method} must be desktop-allowed"
        );
        assert_eq!(
            authorize_method(DeviceRole::Mobile, method),
            Ok(()),
            "{method} must be mobile-allowed"
        );
    }

    // All desktop-only Bot methods allowed for Desktop and strictly Forbidden on Mobile.
    let desktop_only_bot_methods = [
        (desktop_only::BOT_CREATE, "bot.create"),
        (desktop_only::BOT_UPDATE, "bot.update"),
        (desktop_only::BOT_DELETE, "bot.delete"),
        (desktop_only::BOT_SOUL_READ, "bot.soul.read"),
        (desktop_only::BOT_SOUL_WRITE, "bot.soul.write"),
        (desktop_only::BOT_MEMORY_READ, "bot.memory.read"),
        (desktop_only::BOT_MEMORY_WRITE, "bot.memory.write"),
        (desktop_only::BOT_ROUTINE_UPSERT, "bot.routine.upsert"),
        (desktop_only::BOT_ROUTINE_DELETE, "bot.routine.delete"),
        (desktop_only::HOST_DESKTOP_ACTIVITY, "host.desktopActivity"),
        (desktop_only::BOT_LEARNING_REVIEW, "bot.learning.review"),
        (
            desktop_only::BOT_LEARNING_CLEAR_GUARDS,
            "bot.learning.clearGuards",
        ),
        (desktop_only::BOT_SKILL_LIST, "bot.skill.list"),
        (desktop_only::BOT_SKILL_DELETE, "bot.skill.delete"),
        (desktop_only::BOT_CONNECTOR_LIST, "bot.connector.list"),
        (desktop_only::BOT_CONNECTOR_UPSERT, "bot.connector.upsert"),
        (desktop_only::BOT_CONNECTOR_DELETE, "bot.connector.delete"),
        (desktop_only::BOT_CONNECTOR_TEST, "bot.connector.test"),
        (desktop_only::BOT_CONNECTOR_EVENTS, "bot.connector.events"),
        (
            desktop_only::BOT_CONNECTOR_DISPATCH_INBOUND,
            "bot.connector.dispatchInbound",
        ),
        (desktop_only::BOT_CHANNEL_CREATE, "bot.channel.create"),
        (desktop_only::BOT_CHANNEL_UPDATE, "bot.channel.update"),
        (desktop_only::BOT_CHANNEL_DELETE, "bot.channel.delete"),
    ];
    for (method, expected) in desktop_only_bot_methods {
        assert_eq!(method, expected);
        assert_eq!(
            authorize_method(DeviceRole::Desktop, method),
            Ok(()),
            "{method} must be desktop-allowed"
        );
        assert_eq!(
            authorize_method(DeviceRole::Mobile, method),
            Err(ErrorCode::Forbidden),
            "{method} must be forbidden on mobile"
        );
    }

    // All 10 Bot notification constants.
    assert_eq!(notifications::BOT_CHANGED, "bot.changed");
    assert_eq!(notifications::BOT_TASK_CHANGED, "bot.task.changed");
    assert_eq!(notifications::BOT_ITEM_CHANGED, "bot.item.changed");
    assert_eq!(
        notifications::BOT_ROUTINE_RUN_CHANGED,
        "bot.routine.runChanged"
    );
    assert_eq!(notifications::BOT_ESTOP_CHANGED, "bot.estop.changed");
    assert_eq!(notifications::BOT_LEARNING_CHANGED, "bot.learning.changed");
    assert_eq!(
        notifications::BOT_CONNECTOR_CHANGED,
        "bot.connector.changed"
    );
    assert_eq!(
        notifications::BOT_CONNECTOR_PAIRING_CHANGED,
        "bot.connector.pairingChanged"
    );
    assert_eq!(notifications::BOT_CHANNEL_CHANGED, "bot.channel.changed");
    assert_eq!(
        notifications::BOT_CHANNEL_MESSAGE_APPENDED,
        "bot.channel.messageAppended"
    );
}

#[test]
fn bot_connector_pairing_and_mobile_redaction_roundtrip() {
    assert_eq!(
        serde_json::to_string(&BotConnectorKind::McpChannel).unwrap(),
        "\"mcp-channel\""
    );
    assert_eq!(
        serde_json::to_string(&BotConnectorTransport::Outbound).unwrap(),
        "\"outbound\""
    );
    assert_eq!(
        serde_json::to_string(&BotConnectorTransport::McpPlugin).unwrap(),
        "\"mcp-plugin\""
    );
    assert_eq!(
        serde_json::to_string(&BotConnectorConnectionState::Connected).unwrap(),
        "\"connected\""
    );
    assert_eq!(
        serde_json::to_string(&BotConnectorPairingStatus::Pending).unwrap(),
        "\"pending\""
    );

    let pairing = BotConnectorPairingSummary {
        code: "AB23CD45".into(),
        connector_id: BotConnectorId("conn_01".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        kind: BotConnectorKind::Telegram,
        connector_name: "Ops /Users/alice/secret".into(),
        sender_id: "tg:42".into(),
        sender_label: "@alice (/Users/alice/key)".into(),
        chat_id: Some("1001".into()),
        status: BotConnectorPairingStatus::Pending,
        expires_at: "2026-12-07T05:00:00Z".into(),
        created_at: "2026-12-07T04:00:00Z".into(),
        resolved_at: None,
    };
    let mobile_pairing = pairing.for_role(DeviceRole::Mobile);
    assert!(!mobile_pairing.connector_name.contains("/Users/alice"));
    assert!(!mobile_pairing.sender_label.contains("/Users/alice"));

    let list_params = BotConnectorPairingListParams::default();
    assert!(!list_params.only_pending);
    let list_decoded: BotConnectorPairingListParams =
        serde_json::from_value(json!({})).expect("decode default pairing list");
    assert!(list_decoded.only_pending);

    let list_res = BotConnectorPairingListResult {
        requests: vec![pairing.clone()],
    };
    assert_eq!(
        serde_json::from_value::<BotConnectorPairingListResult>(
            serde_json::to_value(&list_res).unwrap()
        )
        .unwrap(),
        list_res
    );

    let resolve_params = BotConnectorPairingResolveParams {
        code: "AB23CD45".into(),
        approve: true,
    };
    let resolve_res = BotConnectorPairingResolveResult {
        request: pairing.clone(),
    };
    assert_eq!(
        serde_json::from_value::<BotConnectorPairingResolveParams>(
            serde_json::to_value(&resolve_params).unwrap()
        )
        .unwrap(),
        resolve_params
    );
    assert_eq!(
        serde_json::from_value::<BotConnectorPairingResolveResult>(
            serde_json::to_value(&resolve_res).unwrap()
        )
        .unwrap(),
        resolve_res
    );

    let ev = HostEvent::BotConnectorPairingChanged { request: pairing };
    let encoded = serde_json::to_value(&ev).unwrap();
    assert_eq!(encoded["type"], "bot-connector-pairing-changed");
    assert_eq!(serde_json::from_value::<HostEvent>(encoded).unwrap(), ev);

    let learning = BotLearningProposal {
        id: BotLearningId("lrn_01".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        kind: BotLearningKind::MemoryReplace,
        status: BotLearningStatus::Pending,
        title: "Use /Users/dev/repo".into(),
        target_doc: "MEMORY.md".into(),
        summary: "Found at /Users/dev/repo/file.rs".into(),
        old_text: Some("Check /Users/dev/old".into()),
        proposed_text: "Check /Users/dev/new".into(),
        skill_slug: None,
        skill_description: Some("Skill at /Users/dev/skill".into()),
        fact_hash: "hash_01".into(),
        source_thread_id: None,
        decision_note: Some("note /Users/dev/x".into()),
        created_at: "2026-12-07T04:00:00Z".into(),
        updated_at: "2026-12-07T04:00:00Z".into(),
        decided_at: None,
    };
    let mobile_learning = learning.for_role(DeviceRole::Mobile);
    let learning_json = serde_json::to_string(&mobile_learning).unwrap();
    assert!(!learning_json.contains("/Users/dev"));

    let connector = BotConnectorSummary {
        id: BotConnectorId("conn_01".into()),
        bot_id: BotId("bot_01".into()),
        host_id: HostId("host_local".into()),
        kind: BotConnectorKind::McpChannel,
        transport: BotConnectorTransport::McpPlugin,
        name: "MCP Bridge".into(),
        enabled: true,
        route_token: Some("tok_secret".into()),
        inbound_url: Some("http://127.0.0.1:9999/hooks/tok_secret".into()),
        outbound_url_preview: Some("https://hooks.example.com/abc...xyz".into()),
        app_id: Some("cli_abc".into()),
        chat_target: None,
        allowed_senders: vec![],
        group_mention_only: true,
        has_signing_secret: true,
        has_bot_token: true,
        has_app_secret: true,
        has_app_token: false,
        mcp_command: Some("/Users/dev/bin/mcp-im".into()),
        mcp_args: vec!["--token".into(), "secret".into()],
        auto_reply: true,
        connection_state: BotConnectorConnectionState::Error,
        connection_error: Some("failed to exec /Users/dev/bin/mcp-im".into()),
        pending_pairing_count: 2,
        last_event_at: None,
        last_error: Some("stderr /Users/dev/err".into()),
        created_at: "2026-12-07T04:00:00Z".into(),
        updated_at: "2026-12-07T04:00:00Z".into(),
    };
    let mobile_connector = connector.for_role(DeviceRole::Mobile);
    assert_eq!(mobile_connector.route_token, None);
    assert_eq!(mobile_connector.inbound_url, None);
    assert_eq!(mobile_connector.outbound_url_preview, None);
    assert_eq!(mobile_connector.app_id, None);
    assert_eq!(mobile_connector.mcp_command, None);
    assert!(mobile_connector.mcp_args.is_empty());
    let conn_json = serde_json::to_string(&mobile_connector).unwrap();
    assert!(!conn_json.contains("/Users/dev"));

    let ch = BotChannelSummary {
        id: BotChannelId("chn_01".into()),
        host_id: HostId("host_local".into()),
        name: "Ops /Users/dev/ops".into(),
        topic: "Path /Users/dev/topic".into(),
        member_bot_ids: vec![BotId("bot_01".into())],
        default_bot_id: Some(BotId("bot_01".into())),
        last_message_preview: Some("See /Users/dev/log".into()),
        last_message_at: None,
        needs_attention: Some(false),
        message_count: 1,
        created_at: "2026-12-07T04:00:00Z".into(),
        updated_at: "2026-12-07T04:00:00Z".into(),
    };
    let mobile_ch = ch.for_role(DeviceRole::Mobile);
    assert!(
        !serde_json::to_string(&mobile_ch)
            .unwrap()
            .contains("/Users/dev")
    );

    let msg = BotChannelMessage {
        id: BotChannelMessageId("cmsg_01".into()),
        channel_id: BotChannelId("chn_01".into()),
        host_id: HostId("host_local".into()),
        author_kind: BotChannelAuthorKind::Bot,
        author_bot_id: Some(BotId("bot_01".into())),
        author_name: "Bot /Users/dev".into(),
        text: "Opened /Users/dev/secret.txt".into(),
        mentioned_bot_ids: vec![],
        handoff_depth: 0,
        run_id: None,
        dispatches: vec![],
        seq: Some(1),
        created_at: "2026-12-07T04:00:00Z".into(),
    };
    let mobile_msg = msg.for_role(DeviceRole::Mobile);
    assert!(
        !serde_json::to_string(&mobile_msg)
            .unwrap()
            .contains("/Users/dev")
    );
}
