//! Each reply is paired with the initiating host and panel request.
use super::{BridgeContext, BridgeEvent, RpcCallError, resolve_rpc_target};
use pigcode_protocol::{HostId, kb::*, methods::shared, rpc::ErrorCode};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum ReviewCommand {
    List(KbReviewListParams),
    Files(KbReviewFilesParams),
    Verify(KbReviewVerifyParams),
    Remove(KbReviewRemoveParams),
    Case(KbReviewCaseParams),
    Search(KbSearchParams),
    Open(KbReviewListParams),
}
#[derive(Debug)]
pub(crate) struct ReviewFailure {
    pub conflict: bool,
    pub message: String,
}
#[derive(Debug)]
pub(crate) enum ReviewReply {
    Page(KbReviewResult),
    Files(KbReviewFilesResult),
    Notes(KbSearchResult),
    Original(Box<KbNoteDetail>),
}

pub(super) fn dispatch(ctx: &BridgeContext, host_id: HostId, ticket: Uuid, request: ReviewCommand) {
    let target = resolve_rpc_target(ctx, &host_id);
    let emitter = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let rpc = target.map_err(|message| RpcCallError {
                code: None,
                message,
                details: None,
            })?;
            use ReviewCommand as C;
            use ReviewReply as R;
            let reply = match request {
                C::List(p) => R::Page(
                    rpc.call_typed_detailed(shared::KB_REVIEW_LIST, Some(&p))
                        .await?,
                ),
                C::Verify(p) => R::Page(
                    rpc.call_typed_detailed(shared::KB_REVIEW_VERIFY, Some(&p))
                        .await?,
                ),
                C::Case(p) => R::Page(
                    rpc.call_typed_detailed(shared::KB_REVIEW_CASE, Some(&p))
                        .await?,
                ),
                C::Remove(p) => R::Page(
                    rpc.call_typed_detailed(shared::KB_REVIEW_REMOVE, Some(&p))
                        .await?,
                ),
                C::Search(p) => {
                    R::Notes(rpc.call_typed_detailed(shared::KB_SEARCH, Some(&p)).await?)
                }
                C::Files(p) => R::Files(
                    rpc.call_typed_detailed(shared::KB_REVIEW_FILES, Some(&p))
                        .await?,
                ),
                C::Open(p) => {
                    let page: KbReviewResult = rpc
                        .call_typed_detailed(shared::KB_REVIEW_LIST, Some(&p))
                        .await?;
                    let stale = || RpcCallError {
                        code: Some(ErrorCode::Conflict),
                        message: "原文位置或版本已变化，请刷新后再核对。".into(),
                        details: None,
                    };
                    let t = page
                        .target
                        .filter(|t| {
                            page.scope == p.scope
                                && t.kb_id == p.scope.kb_id
                                && p.note_key.as_ref() == Some(&t.note_key)
                        })
                        .ok_or_else(stale)?;
                    let r: KbNoteReadResult = rpc
                        .call_typed_detailed(
                            shared::KB_NOTE_READ,
                            Some(&KbNoteReadParams {
                                kb_id: t.kb_id,
                                rel_path: None,
                                note_key: p.note_key,
                                anchor: None,
                            }),
                        )
                        .await?;
                    if r.note.summary.note_key != t.note_key
                        || r.note.summary.rel_path != t.rel_path
                        || r.note.content_sha256 != t.content_sha256
                        || r.note.summary.revision != t.revision
                    {
                        return Err(stale());
                    }
                    R::Original(Box::new(r.note))
                }
            };
            Ok::<_, RpcCallError>(Box::new(reply))
        }
        .await
        .map_err(|error| ReviewFailure {
            conflict: error.code == Some(ErrorCode::Conflict),
            message: if error.code == Some(ErrorCode::MethodNotFound) {
                "请升级主机后再使用知识复核。".into()
            } else {
                error.message
            },
        });
        emitter.send(BridgeEvent::KbReviewReturned {
            host_id,
            ticket,
            result,
        });
    }));
}
