//! Project and assistant terminals share one ordered PTY transport. Subscribe
//! before opening to catch output that the shell emits before the RPC reply.

use super::*;
use crate::terminal_view::RemoteTerminalInput;
use pigcode_client::remote::RemoteTerminalEvent;
use pigcode_protocol::methods::{
    BotTerminalOpenParams, TerminalCloseParams, TerminalOpenParams, TerminalOpenResult,
    TerminalResizeParams, TerminalWriteParams,
};

pub(super) enum Target {
    Bot(BotTerminalOpenParams),
    Project(Uuid, TerminalOpenParams),
}

impl Target {
    fn failed(self, emitter: &UiEmitter, error: String) {
        match self {
            Self::Bot(_) => emitter.send(BridgeEvent::Toast(format!("打开助手终端失败：{error}"))),
            Self::Project(request_id, _) => emitter.send(BridgeEvent::ProjectTerminalOpened {
                request_id,
                result: Err(error),
            }),
        }
    }
}

pub(super) fn open(ctx: &BridgeContext, host_id: HostId, target: Target) {
    let Ok(RpcTarget::Remote(remote)) = resolve_rpc_target(ctx, &host_id) else {
        target.failed(&ctx.emitter, "远程主机未连接".into());
        return;
    };
    drop(tokio::spawn(run(
        host_id,
        target,
        remote,
        ctx.emitter.clone(),
    )));
}

async fn run(host_id: HostId, target: Target, remote: RemoteRpcSession, emitter: UiEmitter) {
    let mut events = remote.subscribe_terminal_events();
    let mut disconnected = remote.disconnected_rx();
    let result: Result<TerminalOpenResult, _> = match &target {
        Target::Bot(params) => {
            remote
                .call_typed(desktop_only::BOT_TERMINAL_OPEN, Some(params))
                .await
        }
        Target::Project(_, params) => remote.call_typed(shared::TERMINAL_OPEN, Some(params)).await,
    };
    let terminal = match result {
        Ok(terminal) => terminal,
        Err(err) => {
            target.failed(&emitter, err.to_string());
            return;
        }
    };
    let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let session_id = terminal.session_id.clone();
    let initial_size = (terminal.cols, terminal.rows);
    match target {
        Target::Bot(params) => emitter.send(BridgeEvent::BotTerminalOpened {
            host_id: host_id.clone(),
            bot_id: params.bot_id,
            thread_id: params.thread_id,
            terminal,
            sender,
        }),
        Target::Project(request_id, _) => emitter.send(BridgeEvent::ProjectTerminalOpened {
            request_id,
            result: Ok((terminal, sender)),
        }),
    }
    let resize = TerminalResizeParams {
        session_id: session_id.clone(),
        cols: initial_size.0,
        rows: initial_size.1,
    };
    let ready = remote
        .call_typed::<_, serde_json::Value>(shared::TERMINAL_RESIZE, Some(&resize))
        .await;
    if let Err(err) = &ready {
        emitter.send(BridgeEvent::Toast(format!("终端初始化失败：{err}")));
    }
    while ready.is_ok() {
        tokio::select! {
            _ = disconnected.changed() => break,
            event = events.recv() => match event {
                Ok(RemoteTerminalEvent::Output(event)) if event.session_id == session_id => {
                    emitter.send(BridgeEvent::RemoteTerminalOutput {
                        host_id: host_id.clone(), session_id: session_id.clone(), data: Some(event.data),
                    });
                }
                Ok(RemoteTerminalEvent::Exit(event)) if event.session_id == session_id => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    emitter.send(BridgeEvent::Toast("远程终端输出已中断，请重新打开终端".into()));
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                _ => {}
            },
            cmd = commands.recv() => {
                let result = match cmd {
                    Some(RemoteTerminalInput::Write(data)) => {
                        let request = TerminalWriteParams { session_id: session_id.clone(), data };
                        remote.call_typed::<_, serde_json::Value>(shared::TERMINAL_WRITE, Some(&request)).await
                    }
                    Some(RemoteTerminalInput::Resize(size)) => {
                        let request = TerminalResizeParams { session_id: session_id.clone(), cols: size.cols, rows: size.rows };
                        remote.call_typed::<_, serde_json::Value>(shared::TERMINAL_RESIZE, Some(&request)).await
                    }
                    None => break,
                };
                if let Err(err) = result {
                    emitter.send(BridgeEvent::Toast(format!("远程终端连接已中断：{err}")));
                    break;
                }
            }
        }
    }
    if remote.is_connected() {
        let request = TerminalCloseParams {
            session_id: session_id.clone(),
        };
        drop(
            remote
                .call_typed::<_, serde_json::Value>(shared::TERMINAL_CLOSE, Some(&request))
                .await,
        );
    }
    emitter.send(BridgeEvent::RemoteTerminalOutput {
        host_id,
        session_id,
        data: None,
    });
}
