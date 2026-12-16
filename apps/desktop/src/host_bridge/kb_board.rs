//! An outstanding column request cannot block typing, a new filter, or saving a note.
use super::{BridgeContext, BridgeEvent, RpcCallError, resolve_rpc_target};
use pigcode_protocol::{
    HostId,
    kb::{KbBoardPage, KbBoardPageParams},
    methods::shared,
    rpc::ErrorCode,
};

#[derive(Debug)]
pub(crate) struct Request {
    pub host_id: HostId,
    pub tab_id: String,
    pub generation: u64,
    pub params: KbBoardPageParams,
}
#[derive(Debug)]
pub(crate) struct Response {
    pub host_id: HostId,
    pub tab_id: String,
    pub generation: u64,
    pub cursor: Option<String>,
    pub result: Result<KbBoardPage, (Option<ErrorCode>, String)>,
}
pub(super) fn dispatch(ctx: &BridgeContext, request: Request) {
    let rpc = resolve_rpc_target(ctx, &request.host_id);
    let send = ctx.emitter.clone();
    drop(tokio::spawn(async move {
        let result = async {
            let rpc = rpc.map_err(|message| RpcCallError {
                code: None,
                message,
                details: None,
            })?;
            rpc.call_typed_detailed(shared::KB_BOARD_PAGE, Some(&request.params))
                .await
        }
        .await
        .map_err(|e| (e.code, e.message));
        send.send(BridgeEvent::KbBoardReturned(Box::new(Response {
            host_id: request.host_id,
            tab_id: request.tab_id,
            generation: request.generation,
            cursor: request.params.cursor,
            result,
        })));
    }));
}
