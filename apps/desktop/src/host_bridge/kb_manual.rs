//! Isolated requests keep the composer responsive during manual review.
use super::{BridgeContext, BridgeEvent, RpcCallError, resolve_rpc_target};
use pigcode_protocol::{HostId, kb::*, methods::shared, rpc::ErrorCode};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum ManualCommand {
    Targets(KbManualTargetsParams),
    Outline(KbManualOutlineParams),
    Refine(KbManualRefineParams),
    Review(Box<KbManualReviewParams>),
    Commit(KbManualCommitParams),
    Revert(KbManualRevertParams),
    Release(KbManualKey),
    Open(KbNoteReadParams),
}

#[derive(Debug)]
pub(crate) enum ManualReply {
    Targets(Box<KbManualTargetsResult>),
    Outline(Box<KbManualOutline>),
    Refined(KbManualRefineResult),
    Review(Box<KbManualReview>),
    Saved(Box<KbManualCommitResult>),
    Open(Box<KbNoteReadResult>),
}

#[derive(Debug)]
pub(crate) struct ManualFailure {
    pub code: Option<ErrorCode>,
    pub message: String,
}

pub(super) fn dispatch(ctx: &BridgeContext, host_id: HostId, ticket: Uuid, request: ManualCommand) {
    let target = resolve_rpc_target(ctx, &host_id);
    let emitter = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let rpc = target.map_err(|message| RpcCallError {
                code: None,
                message,
                details: None,
            })?;
            use ManualCommand as C;
            use ManualReply as R;
            let reply = match request {
                C::Targets(p) => R::Targets(
                    rpc.call_typed_detailed(shared::KB_MANUAL_TARGETS, Some(&p))
                        .await?,
                ),
                C::Outline(p) => R::Outline(
                    rpc.call_typed_detailed(shared::KB_MANUAL_OUTLINE, Some(&p))
                        .await?,
                ),
                C::Refine(p) => R::Refined(
                    rpc.call_typed_detailed(shared::KB_MANUAL_REFINE, Some(&p))
                        .await?,
                ),
                C::Review(p) => R::Review(
                    rpc.call_typed_detailed(shared::KB_MANUAL_REVIEW, Some(&p))
                        .await?,
                ),
                C::Revert(p) => R::Review(
                    rpc.call_typed_detailed(shared::KB_MANUAL_REVERT, Some(&p))
                        .await?,
                ),
                C::Commit(p) => R::Saved(
                    rpc.call_typed_detailed(shared::KB_MANUAL_COMMIT, Some(&p))
                        .await?,
                ),
                C::Open(p) => R::Open(
                    rpc.call_typed_detailed(shared::KB_NOTE_READ, Some(&p))
                        .await?,
                ),
                C::Release(p) => {
                    let _released: KbManualReleaseResult = rpc
                        .call_typed_detailed(shared::KB_MANUAL_RELEASE, Some(&p))
                        .await?;
                    return Ok(None);
                }
            };
            Ok::<_, RpcCallError>(Some(reply))
        }
        .await;
        let result = match result {
            Ok(None) => return,
            Ok(Some(value)) => Ok(value),
            Err(e) => Err(ManualFailure {
                code: e.code,
                message: e.message,
            }),
        };
        emitter.send(BridgeEvent::KbManualReturned {
            ticket,
            host_id,
            result,
        });
    }));
}
