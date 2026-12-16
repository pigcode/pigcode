//! Keep folder inspection and initial indexing off the bridge event loop.
use super::{BridgeContext, BridgeEvent, RpcCallError, resolve_rpc_target};
use pigcode_protocol::{HostId, kb::*, methods::desktop_only, rpc::ErrorCode};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum Command {
    Preview(KbSetupPreviewParams),
    Confirm(KbSetupConfirmParams),
}
#[derive(Debug)]
pub(crate) enum Reply {
    Preview(KbSetupPlan),
    Done(KbSetupResult),
}

pub(super) fn dispatch(ctx: &BridgeContext, host_id: HostId, id: Uuid, request: Command) {
    let rpc = resolve_rpc_target(ctx, &host_id);
    let send = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let rpc = rpc.map_err(|message| RpcCallError {
                message,
                details: None,
                code: None,
            })?;
            let reply = match request {
                Command::Preview(p) => Reply::Preview(
                    rpc.call_typed_detailed(desktop_only::KB_SETUP_PREVIEW, Some(&p))
                        .await?,
                ),
                Command::Confirm(p) => Reply::Done(
                    rpc.call_typed_detailed(desktop_only::KB_SETUP_CONFIRM, Some(&p))
                        .await?,
                ),
            };
            Ok::<_, RpcCallError>(Box::new(reply))
        }
        .await
        .map_err(|e| {
            if e.code == Some(ErrorCode::MethodNotFound) {
                "此主机暂不支持快速入门。请升级主机，或使用「挂载已有目录」。".into()
            } else {
                e.message
            }
        });
        send.send(BridgeEvent::KbSetupReturned {
            host_id,
            id,
            result,
        });
    }));
}
