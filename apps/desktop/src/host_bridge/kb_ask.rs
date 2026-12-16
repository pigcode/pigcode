//! A slow inference must not block subscriptions, the editor or cancellation.
use super::{BridgeContext, BridgeEvent, resolve_rpc_target};
use pigcode_protocol::{
    HostId,
    kb::*,
    methods::{desktop_only, shared},
};
use uuid::Uuid;

#[derive(Debug)]
pub enum AskCommand {
    Status,
    Install,
    Prepare(KbAskPrepareParams),
    Answer(KbAskAnswerParams),
    Open(KbAskOpenParams),
    Release(String),
}
#[derive(Debug)]
pub enum AskReply {
    Model(KbAskModel),
    Preview(Box<KbAskPreview>),
    Answer(KbAskResult),
    Open(Box<KbAskOpenResult>),
}

pub(super) fn dispatch(ctx: &BridgeContext, host_id: HostId, ticket: Uuid, request: AskCommand) {
    let target = resolve_rpc_target(ctx, &host_id);
    let emitter = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let target = target?;
            match request {
                AskCommand::Status => target
                    .call_typed::<(), _>(shared::KB_ASK_STATUS, None)
                    .await
                    .map(AskReply::Model),
                AskCommand::Install => target
                    .call_typed(
                        desktop_only::KB_ASK_INSTALL,
                        Some(&KbAskInstallParams {
                            confirm_download: true,
                        }),
                    )
                    .await
                    .map(AskReply::Model),
                AskCommand::Prepare(p) => target
                    .call_typed(shared::KB_ASK_PREPARE, Some(&p))
                    .await
                    .map(AskReply::Preview),
                AskCommand::Answer(p) => target
                    .call_typed(shared::KB_ASK_ANSWER, Some(&p))
                    .await
                    .map(AskReply::Answer),
                AskCommand::Open(p) => target
                    .call_typed(shared::KB_ASK_OPEN, Some(&p))
                    .await
                    .map(AskReply::Open),
                AskCommand::Release(ask_id) => {
                    let _released: KbAskReleaseResult = target
                        .call_typed(shared::KB_ASK_RELEASE, Some(&KbAskReleaseParams { ask_id }))
                        .await?;
                    return Ok(None);
                }
            }
            .map(|r| Some(Box::new(r)))
        }
        .await;
        match result {
            Ok(None) => {}
            Ok(Some(reply)) => emitter.send(BridgeEvent::KbAskReturned {
                host_id,
                ticket,
                result: Ok(reply),
            }),
            Err(error) => emitter.send(BridgeEvent::KbAskReturned {
                host_id,
                ticket,
                result: Err(error),
            }),
        }
    }));
}
