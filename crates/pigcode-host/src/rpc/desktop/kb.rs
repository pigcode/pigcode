//! Desktop full-access `kb.*` JSON-RPC 2.0 handlers (11 `desktop_only` + 58 `shared`) and
//! role-aware shared dispatch helper reused by `rpc/mobile/kb.rs`.

use pigcode_protocol::domain::DeviceRole;
use pigcode_protocol::kb::{
    KbAssetReadChunkParams, KbAssetUploadChunkParams, KbBookmarksListParams, KbBookmarksSetParams,
    KbConfigureParams, KbCreateParams, KbDailyOpenParams, KbDistillCommitParams,
    KbDistillPreviewParams, KbGraphGlobalParams, KbGraphLocalParams, KbHistoryDiffParams,
    KbHistoryListParams, KbHistoryRestoreParams, KbImportExternalParams, KbLinksBacklinksParams,
    KbLinksOutlinksParams, KbListParams, KbMountProjectParams, KbNoteCreateParams,
    KbNoteDeleteParams, KbNoteReadParams, KbNoteRenameParams, KbNoteRestoreParams,
    KbNoteUpdateParams, KbRegisterParams, KbReindexParams, KbSearchParams, KbSubscribeParams,
    KbSubscribeResult, KbTemplateApplyParams, KbTemplateListParams, KbTrashListParams,
    KbTrashPurgeParams, KbTreeParams, KbTypeDeleteParams, KbTypeListParams, KbTypeUpsertParams,
    KbUnmountProjectParams, KbUnregisterParams, KbUnsubscribeParams, KbUnsubscribeResult,
    KbViewDeleteParams, KbViewListParams, KbViewQueryParams, KbViewUpsertParams,
};
use pigcode_protocol::methods::{desktop_only, shared};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::kb::KnowledgeBaseManager;
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result,
};

/// Dispatches any `desktop_only` or `shared` `kb.*` JSON-RPC method for `DeviceRole::Desktop`.
/// Returns `None` if `method` is not a `kb.*` method.
pub(crate) async fn dispatch_desktop_kb(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    method: &str,
    params: Option<Value>,
) -> Option<RpcResult> {
    let kb = &inner.deps.kb_manager;
    let res = match method {
        // --- 11 Desktop-only KB management methods ---
        desktop_only::KB_SETUP_PREVIEW => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.setup_preview(ctx.device_id.clone(), p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_SETUP_CONFIRM => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.setup_confirm(ctx.device_id.clone(), p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_CREATE => {
            let p: KbCreateParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.create_kb(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_REGISTER => {
            let p: KbRegisterParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.register_kb(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_UNREGISTER => {
            let p: KbUnregisterParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.unregister_kb(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_CONFIGURE => {
            let p: KbConfigureParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.configure_kb(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_MOUNT_PROJECT => {
            let p: KbMountProjectParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.mount_project(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_UNMOUNT_PROJECT => {
            let p: KbUnmountProjectParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.unmount_project(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_REINDEX => {
            let p: KbReindexParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.reindex_kb(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        desktop_only::KB_IMPORT_EXTERNAL => {
            let p: KbImportExternalParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.import_external(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }

        // --- Desktop subscription methods ---
        shared::KB_SUBSCRIBE => {
            let p: KbSubscribeParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if p.kb_id.0.trim().is_empty() {
                return Some(Err(RpcError::new(
                    ErrorCode::InvalidParams,
                    "kbId must not be empty",
                )));
            }
            match kb.storage().get_knowledge_base(p.kb_id.0.clone()).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Some(Err(RpcError::new(
                        ErrorCode::NotFound,
                        format!("knowledge base not found: {}", p.kb_id.0),
                    )));
                }
                Err(err) => {
                    return Some(Err(RpcError::new(err.to_error_code(), err.to_string())));
                }
            }
            let subscribed = match ctx.peer_connection_id {
                Some(conn_id) => inner.subscribe_peer_kb(conn_id, p.kb_id.clone()),
                None => true,
            };
            encode_result(&KbSubscribeResult {
                subscribed,
                kb_id: p.kb_id,
            })
        }
        shared::KB_UNSUBSCRIBE => {
            let p: KbUnsubscribeParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if p.kb_id.0.trim().is_empty() {
                return Some(Err(RpcError::new(
                    ErrorCode::InvalidParams,
                    "kbId must not be empty",
                )));
            }
            let unsubscribed = match ctx.peer_connection_id {
                Some(conn_id) => inner.unsubscribe_peer_kb(conn_id, &p.kb_id),
                None => true,
            };
            encode_result(&KbUnsubscribeResult {
                unsubscribed,
                kb_id: p.kb_id,
            })
        }

        desktop_only::KB_ASK_INSTALL => {
            if ctx.device_id.is_some() || ctx.peer_connection_id.is_some() {
                return Some(Err(RpcError::new(
                    ErrorCode::Forbidden,
                    "请在本机桌面端安装问答模型。",
                )));
            }
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.ask_install(p)
                .await
                .map_err(|e| e.to_rpc_error(DeviceRole::Desktop))
                .and_then(|r| encode_result(&r))
        }
        // --- Shared methods other than subscriptions ---
        other => {
            return dispatch_shared_kb_method(
                kb,
                DeviceRole::Desktop,
                "user_desktop",
                ctx.device_id.as_ref(),
                other,
                params,
            )
            .await;
        }
    };
    Some(res)
}

/// Shared role-aware dispatcher for all non-subscription `shared` `kb.*` RPC methods.
///
/// Strictly applies `role` redaction (e.g. `KbSummary::for_role(DeviceRole::Mobile)` clears
/// `rootPath`) and role-appropriate error sanitization.
pub(crate) async fn dispatch_shared_kb_method(
    kb: &KnowledgeBaseManager,
    role: DeviceRole,
    actor: &str,
    device_id: Option<&pigcode_protocol::DeviceId>,
    method: &str,
    params: Option<Value>,
) -> Option<RpcResult> {
    let map_err = |err: crate::kb::KbManagerError| err.to_rpc_error(role);
    let owner = || device_id.map_or_else(|| "local".to_owned(), |id| format!("{role:?}:{}", id.0));

    let res = match method {
        shared::KB_LIST => {
            let p: KbListParams = match decode_optional_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_kbs(p, role)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TREE => {
            let p: KbTreeParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.tree(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_READ => {
            let p: KbNoteReadParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.read_note(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_CREATE => {
            let p: KbNoteCreateParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.create_note_owned(p, actor, &owner())
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_UPDATE => {
            let p: KbNoteUpdateParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.update_note_owned(p, actor, &owner())
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_RENAME => {
            let p: KbNoteRenameParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.rename_note(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_DELETE => {
            let p: KbNoteDeleteParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.delete_note(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_NOTE_RESTORE => {
            let p: KbNoteRestoreParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.restore_note(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TRASH_LIST => {
            let p: KbTrashListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_trash(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TRASH_PURGE => {
            let p: KbTrashPurgeParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.purge_trash(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_HISTORY_LIST => {
            let p: KbHistoryListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_history(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_HISTORY_DIFF => {
            let p: KbHistoryDiffParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.diff_history(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_HISTORY_RESTORE => {
            let p: KbHistoryRestoreParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.restore_history(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_SEARCH => {
            let p: KbSearchParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.search(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_LINKS_BACKLINKS => {
            let p: KbLinksBacklinksParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.backlinks(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_LINKS_OUTLINKS => {
            let p: KbLinksOutlinksParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.outlinks(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_GRAPH_LOCAL => {
            let p: KbGraphLocalParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.local_graph(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_GRAPH_GLOBAL => {
            let p: KbGraphGlobalParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.global_graph(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TYPE_LIST => {
            let p: KbTypeListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_types(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TYPE_UPSERT => {
            let p: KbTypeUpsertParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.upsert_type(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TYPE_DELETE => {
            let p: KbTypeDeleteParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.delete_type(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_VIEW_LIST => {
            let p: KbViewListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_views(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_BOARD_PAGE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.board_page(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_VIEW_QUERY => {
            let p: KbViewQueryParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.query_view(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_VIEW_UPSERT => {
            let p: KbViewUpsertParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.upsert_view(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_VIEW_DELETE => {
            let p: KbViewDeleteParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.delete_view(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TEMPLATE_LIST => {
            let p: KbTemplateListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_templates(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TEMPLATE_APPLY => {
            let p: KbTemplateApplyParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.apply_template(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_DAILY_OPEN => {
            let p: KbDailyOpenParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.open_daily(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_CAPTURE => {
            let params = match decode_required_params(params) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            kb.capture(params, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TASK_LIST => {
            let params = match decode_required_params(params) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            kb.list_tasks(params)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TASK_SET_CHECKED => {
            let params = match decode_required_params(params) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            kb.set_task_checked(params, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_TASK_SET_DUE => {
            let params = match decode_required_params(params) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            kb.set_task_due(params, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_BOOKMARKS_LIST => {
            let p: KbBookmarksListParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.list_bookmarks(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_BOOKMARKS_SET => {
            let p: KbBookmarksSetParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.set_bookmarks(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASSET_UPLOAD_CHUNK => {
            let p: KbAssetUploadChunkParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.upload_asset_chunk(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASSET_READ_CHUNK => {
            let p: KbAssetReadChunkParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.read_asset_chunk(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASK_STATUS => encode_result(&kb.ask_status().await),
        shared::KB_ASK_PREPARE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.ask_prepare(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASK_ANSWER => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.ask_answer(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASK_OPEN => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.ask_open(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_ASK_RELEASE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            encode_result(&kb.ask_release(&owner(), p))
        }
        shared::KB_MANUAL_TARGETS => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_targets(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_OUTLINE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_outline(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_REVIEW => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_review(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_COMMIT => {
            // Protocol v1 tolerates new client metadata. Reject attempts to
            // submit a second edit in place of the immutable reviewed one.
            if params.as_ref().is_some_and(|p| {
                std::iter::once(p).chain(p.get("key")).any(|part| {
                    [
                        "body",
                        "content",
                        "rawContent",
                        "target",
                        "noteKey",
                        "relPath",
                        "sectionId",
                        "action",
                        "source",
                        "version",
                        "verification",
                        "evidence",
                    ]
                    .iter()
                    .any(|field| part.get(field).is_some())
                })
            }) {
                return Some(Err(RpcError::new(
                    ErrorCode::InvalidParams,
                    "确认时不能更换正文、来源或目标，请重新核对差异。",
                )));
            }
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_commit(&owner(), actor, p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_RELEASE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_release(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_REVERT => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_revert(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_MANUAL_REFINE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.manual_refine(&owner(), p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_REVIEW_LIST => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.review_list(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_REVIEW_VERIFY => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.review_verify(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_REVIEW_REMOVE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.review_remove(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_REVIEW_CASE => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.review_case(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_REVIEW_FILES => {
            let p = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.review_files(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_DISTILL_PREVIEW => {
            let p: KbDistillPreviewParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.distill_preview(p)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        shared::KB_DISTILL_COMMIT => {
            let p: KbDistillCommitParams = match decode_required_params(params) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            kb.distill_commit(p, actor)
                .await
                .map_err(map_err)
                .and_then(|r| encode_result(&r))
        }
        _ => return None,
    };

    Some(res)
}
