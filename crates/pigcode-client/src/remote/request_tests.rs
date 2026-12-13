use super::*;

fn idle_session() -> (RemoteRpcSession, mpsc::Receiver<QueuedRequest>) {
    let (outbound_tx, rx) = mpsc::channel(1);
    let session = RemoteRpcSession {
        welcome: RemoteSessionWelcome {
            protocol_version: 1,
            host_id: HostId("remote".into()),
            host_name: "test".into(),
            device_id: DeviceId("desktop".into()),
            runtime: "test".into(),
            channel: TransportChannel::Lan,
            lan_addresses: vec![],
            capabilities: vec![],
        },
        outbound_tx,
        pending: Default::default(),
        events_tx: broadcast::channel(1).0,
        terminal_events_tx: broadcast::channel(1).0,
        disconnected_tx: watch::channel(false).0,
        shutdown_tx: watch::channel(false).0,
    };
    (session, rx)
}

#[tokio::test]
async fn timeout_includes_waiting_for_outbound_capacity() {
    let (session, mut rx) = idle_session();
    let held = session.outbound_tx.reserve().await.unwrap();
    let call = session.call_raw_with_timeout("busy", None, Duration::from_millis(10));
    let result = timeout(Duration::from_secs(1), call).await;
    assert!(matches!(result, Ok(Err(RemoteClientError::Timeout))));
    drop(held);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn close_releases_waiters_and_rejects_new_calls() {
    let (session, _rx) = idle_session();
    let mut first = Box::pin(session.call_raw("queued", None));
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut second = Box::pin(session.call_raw("waiting", None));
    assert!(futures_util::poll!(&mut second).is_pending());
    session.close();
    assert!(!session.is_connected());
    for call in [first, second, Box::pin(session.call_raw("late", None))] {
        assert!(matches!(
            timeout(Duration::from_secs(1), call).await,
            Ok(Err(RemoteClientError::Closed))
        ));
    }
}

#[tokio::test]
async fn oversized_requests_fail_locally_without_waiting_for_a_reply() {
    let (session, mut rx) = idle_session();
    let value = Value::String("x".repeat(pigcode_protocol::DESKTOP_MAX_MESSAGE_BYTES));
    let result = session
        .call_raw_with_timeout("big", Some(value), Duration::from_millis(20))
        .await;
    assert!(matches!(
        result,
        Err(RemoteClientError::Framing(
            FramingError::MessageTooLarge { .. }
        ))
    ));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn cancelled_requests_leave_no_pending_reply_or_live_queued_action() {
    let (session, mut rx) = idle_session();
    let mut call = Box::pin(session.call_raw("cancelled", None));
    assert!(futures_util::poll!(&mut call).is_pending());
    assert_eq!(session.pending.lock().len(), 1);
    drop(call);
    assert!(session.pending.lock().is_empty());
    assert!(!rx.try_recv().unwrap().is_live(&session.pending));

    let mut next = Box::pin(session.call_raw("current", None));
    assert!(futures_util::poll!(&mut next).is_pending());
    let queued = rx.try_recv().unwrap();
    assert!(queued.is_live(&session.pending));
    let RpcMessage::Request(request) = serde_json::from_slice(&queued.frames[0]).unwrap() else {
        panic!("expected a request");
    };
    assert_eq!(request.id, queued.id);
    assert_eq!(request.method, "current");
    session.pending.finish(&request.id, Ok(Value::Bool(true)));
    assert_eq!(next.await.unwrap(), Value::Bool(true));
    assert!(session.pending.lock().is_empty());
}

#[tokio::test]
async fn expired_actions_are_skipped_even_if_the_waiter_has_not_polled_yet() {
    let (session, mut rx) = idle_session();
    let mut call = Box::pin(session.call_raw("expired", None));
    assert!(futures_util::poll!(&mut call).is_pending());
    let mut queued = rx.try_recv().unwrap();
    queued.timeout = Duration::ZERO;
    assert!(!queued.is_live(&session.pending));
}

#[tokio::test]
async fn shutdown_interrupts_stalled_writes() {
    let (tx, mut rx) = watch::channel(false);
    let mut write = Box::pin(send_or_shutdown(std::future::pending(), &mut rx));
    assert!(futures_util::poll!(&mut write).is_pending());
    tx.send_replace(true);
    assert!(!timeout(Duration::from_secs(1), write).await.unwrap());
}
