//! Serialize remote connection changes in the bridge actor, leaving network
//! work off its command loop. A host ID can outlive many connection attempts.

use tokio::sync::{broadcast, watch};

use super::*;

type Connection = watch::Receiver<bool>;

pub(super) enum Origin {
    Reconnect(Uuid),
    Pair {
        request_id: Uuid,
        cancelled: tokio::sync::oneshot::Receiver<()>,
    },
}

pub(super) enum InternalMsg {
    Connected {
        origin: Origin,
        creds: RemoteHostCredentials,
        session: Box<RemoteRpcSession>,
    },
    Failed {
        host_id: HostId,
        attempt: Uuid,
        reason: String,
    },
    Hydrated {
        host_id: HostId,
        connection: Connection,
        result: Result<Box<HostHydrationPayload>, String>,
        events: broadcast::Receiver<HostEvent>,
    },
    Disconnected {
        host_id: HostId,
        connection: Connection,
    },
}

/// Connection errors may include raw endpoint URLs. Give users a short
/// action for each class of failure without echoing transport internals.
pub(super) fn connection_message(error: &pigcode_client::RemoteClientError) -> &'static str {
    use pigcode_client::RemoteClientError as Failure;
    use pigcode_protocol::relay::RelayResultStatus as Status;
    match error {
        Failure::AllRoutesFailed(_) | Failure::WebSocket(_) | Failure::Closed => {
            "无法连接，请检查主机和中继是否在线"
        }
        Failure::Timeout => "连接超时，请稍后重试",
        Failure::DeviceRevoked => "授权已撤销，请重新配对",
        Failure::PairingRejected(_) => "主机未批准配对，请核对后重试",
        Failure::RelayRejected(Status::Offline) => "主机未连接中继，请检查远端服务",
        Failure::RelayRejected(Status::Busy) => "中继繁忙，请稍后重试",
        Failure::RelayRejected(Status::TokenRejected) => "中继令牌已失效，请更新配置后重新配对",
        Failure::RelayRejected(Status::Incompatible) | Failure::IncompatibleVersion { .. } => {
            "协议版本不兼容，请检查两端版本"
        }
        Failure::RelayUrl(_) => "中继地址无效，请检查连接配置",
        Failure::Pairing(_) | Failure::Noise(_) => "无法验证主机，请重新获取配对链接",
        _ => "无法建立连接，请检查两端版本和连接配置",
    }
}

impl BridgeContext {
    pub(super) fn reconnect(&mut self, host_id: HostId) {
        let profiles = match &self.profiles {
            Ok(profiles) => profiles,
            Err(err) => {
                self.emitter.send(BridgeEvent::Toast(err.clone()));
                return;
            }
        };
        let Some(creds) = profiles.hosts.get(&host_id).cloned() else {
            self.emitter
                .send(BridgeEvent::Toast("未找到远程主机的配对资料".into()));
            return;
        };
        let attempt = Uuid::new_v4();
        self.reconnecting.insert(host_id.clone(), attempt);
        let identity = profiles.identity.clone();
        let loopback = self.allow_insecure_loopback;
        let tx = self.cmd_tx.clone();
        drop(tokio::spawn(async move {
            let msg = match RemoteRpcSession::connect_desktop(&identity, &creds, loopback).await {
                Ok(session) => InternalMsg::Connected {
                    origin: Origin::Reconnect(attempt),
                    creds,
                    session: Box::new(session),
                },
                Err(err) => InternalMsg::Failed {
                    host_id,
                    attempt,
                    reason: connection_message(&err).to_owned(),
                },
            };
            drop(tx.send(msg));
        }));
    }

    pub(super) fn remove_remote(&mut self, host_id: HostId) {
        let result = match &mut self.profiles {
            Ok(profiles) => profiles.remove(&self.settings_store, &host_id),
            Err(err) => Err(err.clone()),
        };
        if let Err(err) = result {
            self.emitter
                .send(BridgeEvent::Toast(format!("未移除主机。{err}")));
            return;
        }
        self.reconnecting.remove(&host_id);
        if let Some(old) = self.remote_sessions.remove(&host_id) {
            old.close();
        }
        self.emitter.send(BridgeEvent::RemoteHostRemoved(host_id));
    }

    pub(super) fn apply_connection_event(&mut self, msg: InternalMsg, warm_up: bool) {
        match msg {
            InternalMsg::Connected {
                origin,
                creds,
                session,
            } => {
                let host_id = creds.host_id.clone();
                let session = *session;
                let pairing = match origin {
                    Origin::Reconnect(id) => {
                        if self.reconnecting.get(&host_id) != Some(&id) {
                            session.close();
                            return;
                        }
                        None
                    }
                    Origin::Pair {
                        request_id,
                        mut cancelled,
                    } => {
                        // The dialog may have closed after the network task completed
                        // but before the actor could commit the new credentials.
                        if !matches!(
                            cancelled.try_recv(),
                            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                        ) {
                            session.close();
                            return;
                        }
                        Some(request_id)
                    }
                };
                self.reconnecting.remove(&host_id);
                let result = match &mut self.profiles {
                    Ok(profiles) => profiles.save(&self.settings_store, creds),
                    Err(err) => Err(err.clone()),
                };
                if let Some(request_id) = pairing {
                    self.emitter.send(BridgeEvent::RemotePairingFinished {
                        request_id,
                        result: result.clone(),
                    });
                }
                if let Err(err) = result {
                    session.close();
                    if pairing.is_none() {
                        self.emitter.send(BridgeEvent::Toast(err));
                    }
                    return;
                }
                if let Some(old) = self
                    .remote_sessions
                    .insert(host_id.clone(), session.clone())
                {
                    old.close();
                }
                // Buffer live notifications during the snapshot. Apply them
                // afterwards so a late list page cannot undo a newer event.
                let events = session.subscribe_events();
                let connection = session.disconnected_rx();
                let tx = self.cmd_tx.clone();
                drop(tokio::spawn(async move {
                    let result = hydration::hydrate_host(RpcTarget::Remote(session), &host_id)
                        .await
                        .map(Box::new);
                    drop(tx.send(InternalMsg::Hydrated {
                        host_id,
                        connection,
                        result,
                        events,
                    }));
                }));
            }
            InternalMsg::Failed {
                host_id,
                attempt,
                reason,
            } => {
                if self.reconnecting.get(&host_id) != Some(&attempt) {
                    return;
                }
                self.reconnecting.remove(&host_id);
                if self
                    .remote_sessions
                    .get(&host_id)
                    .is_some_and(RemoteRpcSession::is_connected)
                {
                    self.emitter.send(BridgeEvent::Toast(reason));
                } else {
                    self.emitter
                        .send(BridgeEvent::HostDisconnected { host_id, reason });
                }
            }
            InternalMsg::Hydrated {
                host_id,
                connection,
                result,
                events,
            } => {
                let Some(session) = self
                    .remote_sessions
                    .get(&host_id)
                    .filter(|s| connection.same_channel(&s.disconnected_rx()))
                    .cloned()
                else {
                    return;
                };
                let mut snapshot = match result {
                    Ok(value) if session.is_connected() => value,
                    failed => {
                        let reason = failed.err().unwrap_or_else(|| "连接已断开".to_owned());
                        session.close();
                        self.remote_sessions.remove(&host_id);
                        // A first pairing can be saved just before the peer
                        // disappears. Leave the operator a Retry/Remove target.
                        if let Ok(profiles) = &self.profiles
                            && let Some(host) = profiles.summary_for(&host_id)
                        {
                            self.emitter.send(BridgeEvent::OfflineSnapshotLoaded(
                                OfflineSnapshot {
                                    hosts: vec![host],
                                    ..Default::default()
                                },
                            ));
                        }
                        self.emitter.send(BridgeEvent::HostDisconnected {
                            host_id,
                            reason: reason.clone(),
                        });
                        self.emitter.send(BridgeEvent::Toast(format!(
                            "无法加载远程主机数据：{reason}"
                        )));
                        return;
                    }
                };
                if let Ok(profiles) = &self.profiles
                    && let Some(host) = profiles.hosts.get(&host_id)
                    && !host.host_name.trim().is_empty()
                {
                    snapshot.slot.summary.name.clone_from(&host.host_name);
                }
                self.emitter.send(BridgeEvent::HostHydrated(snapshot));
                self.forward_events(host_id.clone(), connection, events);
                if warm_up {
                    let emitter = self.emitter.clone();
                    drop(tokio::spawn(async move {
                        let result = session
                            .agent_usage_check(&AgentUsageCheckParams {
                                instance_id: None,
                                force_refresh: false,
                            })
                            .await
                            .map_err(|e| e.to_string());
                        if session.is_connected() {
                            emitter.send(BridgeEvent::AgentUsageChecked {
                                force_refresh: false,
                                host_id,
                                instance_id: None,
                                result,
                            });
                        }
                    }));
                }
            }
            InternalMsg::Disconnected {
                host_id,
                connection,
            } => {
                if self
                    .remote_sessions
                    .get(&host_id)
                    .is_some_and(|s| connection.same_channel(&s.disconnected_rx()))
                {
                    self.remote_sessions.remove(&host_id);
                    self.emitter.send(BridgeEvent::HostDisconnected {
                        host_id,
                        reason: "连接已断开 · 只读缓存".into(),
                    });
                }
            }
        }
    }

    fn forward_events(
        &self,
        host_id: HostId,
        mut connection: Connection,
        mut events: broadcast::Receiver<HostEvent>,
    ) {
        let emitter = self.emitter.clone();
        let tx = self.cmd_tx.clone();
        drop(tokio::spawn(async move {
            while !*connection.borrow() {
                tokio::select! {
                    biased;
                    _ = connection.changed() => break,
                    result = events.recv() => match result {
                        Ok(event) => emitter.send(BridgeEvent::HostEvent {host_id: host_id.clone(), event}),
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            warn!(skipped = n, "desktop UI lagged remote host event stream");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
            drop(tx.send(InternalMsg::Disconnected {
                host_id,
                connection,
            }));
        }));
    }
}
