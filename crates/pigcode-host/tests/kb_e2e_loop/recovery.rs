//! Connection loss after publication must not create a second version or
//! conflict copy. Only an unchanged request from the original device replays.
use super::*;

async fn call(h: &HostRuntime, method: &str, p: Value) -> Value {
    desktop_call(h, method, &p).await.unwrap()
}

#[tokio::test]
async fn lost_update_and_conflict_copy_acknowledgements_replay_after_restart_without_rewriting() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("book");
    fs::create_dir(&root).unwrap();
    let path = "联调.md";
    fs::write(root.join(path), "初稿").unwrap();
    let mut h = boot_test_host(dir.path()).await;
    let kb = call(
        &h,
        desktop_only::KB_REGISTER,
        json!({"rootPath":root,"globalEnabled":true}),
    )
    .await["kb"]["id"]
        .clone();
    let original = call(&h, shared::KB_NOTE_READ, json!({"kbId":kb,"relPath":path})).await;
    let phone = make_mobile_peer("phone");
    let p = json!({"receiptId":Uuid::new_v4(),"kbId":kb,"relPath":path,"baseRevision":original["note"]["summary"]["revision"],
        "expectedSha256":original["note"]["contentSha256"],"rawContent":"已同步的改动","properties":{"owner":"小陈"}});
    let copy = json!({"receiptId":Uuid::new_v4(),"kbId":kb,"relPath":"联调 (冲突).md","body":"离线草稿","properties":{"owner":"小姚"}});
    let saved: Value = mobile_call(&h, &phone, shared::KB_NOTE_UPDATE, &p)
        .await
        .unwrap();
    let created: Value = mobile_call(&h, &phone, shared::KB_NOTE_CREATE, &copy)
        .await
        .unwrap();
    let before = snapshot_dir_sha256_tree(&root);
    h.shutdown().await;
    let mut h = boot_test_host(dir.path()).await;
    let retry: Value = mobile_call(&h, &phone, shared::KB_NOTE_UPDATE, &p)
        .await
        .unwrap();
    assert_eq!(retry["note"]["rawContent"], saved["note"]["rawContent"]);
    let copied: Value = mobile_call(&h, &phone, shared::KB_NOTE_CREATE, &copy)
        .await
        .unwrap();
    assert_eq!(copied["note"]["rawContent"], created["note"]["rawContent"]);
    assert_eq!(
        call(
            &h,
            shared::KB_HISTORY_LIST,
            json!({"kbId":kb,"relPath":path})
        )
        .await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        mobile_call::<_, Value>(&h, &make_mobile_peer("someone"), shared::KB_NOTE_UPDATE, &p)
            .await
            .is_err()
    );
    let mut changed = p.clone();
    changed["rawContent"] = json!("被替换的正文");
    assert!(
        mobile_call::<_, Value>(&h, &phone, shared::KB_NOTE_UPDATE, &changed)
            .await
            .is_err()
    );
    assert_eq!(snapshot_dir_sha256_tree(&root), before);
    fs::write(root.join(path), "桌面后续改动").unwrap();
    fs::remove_file(root.join("联调 (冲突).md")).unwrap();
    assert!(
        mobile_call::<_, Value>(&h, &phone, shared::KB_NOTE_UPDATE, &p)
            .await
            .is_err()
    );
    assert!(
        mobile_call::<_, Value>(&h, &phone, shared::KB_NOTE_CREATE, &copy)
            .await
            .is_err()
    );
    assert!(!root.join("联调 (冲突).md").exists());
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "桌面后续改动");
    h.shutdown().await;
}

fn copy_visible_and_hidden(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            copy_visible_and_hidden(&entry.path(), &dest);
        } else if kind.is_file() {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

async fn private_counts(h: &HostRuntime, kb: &Value, path: &str) -> [usize; 4] {
    let list = |op| call(h, op, json!({"kbId":kb}));
    [
        list(shared::KB_BOOKMARKS_LIST).await["items"]
            .as_array()
            .unwrap()
            .len(),
        list(shared::KB_TRASH_LIST).await["items"]
            .as_array()
            .unwrap()
            .len(),
        call(
            h,
            shared::KB_HISTORY_LIST,
            json!({"kbId":kb,"relPath":path}),
        )
        .await["snapshots"]
            .as_array()
            .unwrap()
            .len(),
        call(
            h,
            shared::KB_REVIEW_LIST,
            json!({"scope":{"hostId":h.host_id(),"kbId":kb}}),
        )
        .await["cases"]
            .as_array()
            .unwrap()
            .len(),
    ]
}

/// The portable boundary is the directory. A new, unrelated host does not
/// inherit private records, identity, project mounts, or device credentials.
#[tokio::test]
async fn new_machine_restores_portable_files_but_private_data_stays_on_the_owning_host() {
    let source = TempDir::new().unwrap();
    let dest = TempDir::new().unwrap();
    let mut a = boot_test_host(source.path()).await;
    let plan = call(
        &a,
        desktop_only::KB_SETUP_PREVIEW,
        json!({"hostId":a.host_id(),"kind":"example"}),
    )
    .await;
    let done = call(
        &a,
        desktop_only::KB_SETUP_CONFIRM,
        json!({"hostId":a.host_id(),"ticket":plan["ticket"],"confirm":true}),
    )
    .await;
    let id = &done["kb"]["id"];
    let root = Path::new(plan["rootPath"].as_str().unwrap());
    let path = "演练.md";
    fs::create_dir_all(root.join("附件")).unwrap();
    let bytes = b"Portable attachment 42";
    fs::write(root.join("附件/复测.txt"), bytes).unwrap();
    let original = call(
        &a,
        shared::KB_NOTE_CREATE,
        json!({"kbId":id,"relPath":path,"body":"第一版"}),
    )
    .await;
    let raw = "# 已复测\n\n[[手册/发布检查清单]]\n\n[附件](附件/复测.txt)\n";
    call(&a,shared::KB_NOTE_UPDATE,json!({"kbId":id,"relPath":path,"rawContent":raw,"baseRevision":original["note"]["summary"]["revision"]})).await;
    call(
        &a,
        shared::KB_BOOKMARKS_SET,
        json!({"kbId":id,"items":[{"kind":"note","target":path}]}),
    )
    .await;
    call(
        &a,
        shared::KB_NOTE_CREATE,
        json!({"kbId":id,"relPath":"留在回收站.md","body":"主机私有历史"}),
    )
    .await;
    call(
        &a,
        shared::KB_NOTE_DELETE,
        json!({"kbId":id,"relPath":"留在回收站.md"}),
    )
    .await;
    call(
        &a,
        shared::KB_REVIEW_CASE,
        json!({"scope":{"hostId":a.host_id(),"kbId":id},"action":"create",
        "kind":"no_result","label":"内部记录","id":Uuid::new_v4(),"confirm":true}),
    )
    .await;
    let project = source.path().join("demo");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("app.rs"), "v1").unwrap();
    let project = a
        .storage()
        .unwrap()
        .create_project(pigcode_host::storage::NewProject {
            id: None,
            root_path: project.display().to_string(),
            name: "演练项目".into(),
            created_at: None,
        })
        .await
        .unwrap();
    call(
        &a,
        desktop_only::KB_MOUNT_PROJECT,
        json!({"kbId":id,"projectId":project.id}),
    )
    .await;
    let scope = json!({"hostId":a.host_id(),"kbId":id,"projectId":project.id});
    let pin = call(
        &a,
        shared::KB_REVIEW_LIST,
        json!({"scope":scope,"noteKey":original["note"]["summary"]["noteKey"]}),
    )
    .await;
    call(&a,shared::KB_REVIEW_VERIFY,json!({"scope":scope,"target":pin["target"],"version":"v1","evidence":"内部验证记录","paths":["app.rs"],"confirm":true})).await;
    let old_host = a.host_id();
    assert_eq!(private_counts(&a, id, path).await, [1, 1, 1, 1]);
    a.shutdown().await;
    let expected = snapshot_dir_sha256_tree(root);
    let restored = dest.path().join("迁移副本");
    copy_visible_and_hidden(root, &restored);
    let mut b = boot_test_host(dest.path()).await;
    assert_ne!(old_host, b.host_id());
    let record = call(
        &b,
        desktop_only::KB_REGISTER,
        json!({"rootPath":restored,"globalEnabled":true}),
    )
    .await;
    let kb = &record["kb"]["id"];
    assert_ne!(kb, id);
    assert!(
        record["kb"]["mountedProjects"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert_eq!(record["kb"]["noteCount"], 7);
    assert_eq!(private_counts(&b, kb, path).await, [0, 0, 0, 0]);
    assert!(
        desktop_call::<_, Value>(&b, shared::KB_REVIEW_LIST, &json!({"scope":scope}))
            .await
            .is_err()
    );
    let phone = make_mobile_peer("fresh");
    let read: Value = mobile_call(
        &b,
        &phone,
        shared::KB_NOTE_READ,
        &json!({"kbId":kb,"relPath":path}),
    )
    .await
    .unwrap();
    assert_eq!(read["note"]["rawContent"], raw);
    let asset: Value = mobile_call(
        &b,
        &phone,
        shared::KB_ASSET_READ_CHUNK,
        &json!({"kbId":kb,"relPath":"附件/复测.txt","offset":0}),
    )
    .await
    .unwrap();
    assert_eq!(
        BASE64_STANDARD
            .decode(asset["dataBase64"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    for (op, key, n) in [
        (shared::KB_TEMPLATE_LIST, "templates", 2),
        (shared::KB_TYPE_LIST, "types", 1),
        (shared::KB_VIEW_LIST, "views", 1),
    ] {
        assert_eq!(
            call(&b, op, json!({"kbId":kb})).await[key]
                .as_array()
                .unwrap()
                .len(),
            n
        );
    }
    assert_eq!(
        call(
            &b,
            shared::KB_VIEW_QUERY,
            json!({"kbId":kb,"slug":"release-board"})
        )
        .await["totalCount"],
        3
    );
    b.shutdown().await;
    assert_eq!(snapshot_dir_sha256_tree(&restored), expected);
    let mut same = boot_test_host(source.path()).await;
    assert_eq!(same.host_id(), old_host);
    assert_eq!(private_counts(&same, id, path).await, [1, 1, 1, 1]);
    assert_eq!(
        call(&same, shared::KB_REVIEW_LIST, json!({"scope":scope})).await["totalLinks"],
        1
    );
    same.shutdown().await;
    assert_eq!(snapshot_dir_sha256_tree(root), expected);
    println!(
        "TRANSFER_OK entries={} files={} notes=7 type=1 templates=2 board_rows=3 identity_changed=true owner_private=[1,1,1,1] new_private=[0,0,0,0]",
        expected.len(),
        expected.keys().filter(|p| root.join(p).is_file()).count()
    );
}

/// One connection to the ephemeral, local fixture. Delay upstream traffic,
// then lose the return path only after pairing and reading the original.
#[tokio::test]
async fn remote_desktop_reconnects_over_noise_after_a_lost_reply() {
    use pigcode_client::{RemotePairingUpdate, RemoteRpcSession};
    use pigcode_host::{admin_socket::AdminSocketClient, transport::LanServerConfig};
    use pigcode_protocol::{
        methods::{PairingConfirmParams, PairingStartParams},
        noise::StaticKeypair,
        pairing::DesktopPairPayload,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::sleep,
    };

    let dir = TempDir::new().unwrap();
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = dir.path().to_path_buf();
    cfg.db_path = Some(dir.path().join("pigcode.db"));
    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
    opts.disable_ambient_cli_discovery = true;
    let mut host = HostRuntime::start_with_options(opts).await.unwrap();
    let addr = host.transport().unwrap().lan_local_addr().unwrap();
    assert!(addr.ip().is_loopback());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    let drop_reply = Arc::new(AtomicBool::new(false));
    let hold = Arc::clone(&drop_reply);
    let link = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(addr).await.unwrap();
        let (mut rx1, mut tx1) = client.split();
        let (mut rx2, mut tx2) = server.split();
        let mut up = [0; 8192];
        let mut down = [0; 8192];
        loop {
            tokio::select! {
                Ok(n)=rx1.read(&mut up)=>{
                    if n==0{break}
                    sleep(Duration::from_millis(120)).await;
                    if tx2.write_all(&up[..n]).await.is_err(){break}
                }
                Ok(n)=rx2.read(&mut down)=>{
                    if n==0||hold.load(Ordering::SeqCst)||tx1.write_all(&down[..n]).await.is_err(){break}
                }
                _=sleep(Duration::from_secs(15))=>break,
            }
        }
    });
    let admin = AdminSocketClient::for_profile_dir(dir.path()).unwrap();
    let start = admin
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Desktop,
            ttl_seconds: Some(120),
        })
        .await
        .unwrap();
    let mut payload =
        DesktopPairPayload::from_uri_or_json(start.pairing_uri.as_ref().unwrap()).unwrap();
    payload.lan_addresses = vec![format!("ws://{peer}/ws")];
    let key = StaticKeypair::generate().unwrap();
    let (mut creds, session) = RemoteRpcSession::pair_desktop(
        &key.private,
        "Desktop QA",
        &payload,
        true,
        move |progress| {
            let RemotePairingUpdate::AwaitingApproval {
                verification_code, ..
            } = progress;
            let admin = admin.clone();
            let session_id = Some(start.session_id.clone());
            drop(tokio::spawn(async move {
                admin
                    .pairing_confirm(&PairingConfirmParams {
                        session_id,
                        verification_code,
                    })
                    .await
                    .unwrap();
            }));
        },
    )
    .await
    .unwrap();
    let root = dir.path().join("notes");
    fs::create_dir(&root).unwrap();
    let path = "桌面联机.md";
    let file = root.join(path);
    fs::write(&file, "第一版").unwrap();
    let registration = session
        .call_raw(desktop_only::KB_REGISTER, Some(json!({"rootPath":root})))
        .await
        .unwrap();
    let id = &registration["kb"]["id"];
    let q = json!({"kbId":id,"relPath":path});
    let original = session
        .call_raw(shared::KB_NOTE_READ, Some(q.clone()))
        .await
        .unwrap();
    let p = json!({"kbId":id,"relPath":path,"baseRevision":original["note"]["summary"]["revision"],
        "expectedSha256":original["note"]["contentSha256"],"body":"第二版","receiptId":Uuid::new_v4()});
    drop_reply.store(true, Ordering::SeqCst);
    let lost = session
        .call_raw_with_timeout(
            shared::KB_NOTE_UPDATE,
            Some(p.clone()),
            Duration::from_secs(5),
        )
        .await;
    assert!(lost.is_err());
    session.close();
    link.await.unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "第二版");
    creds.lan_addresses = vec![format!("ws://{addr}/ws")];
    let resumed = RemoteRpcSession::connect_desktop(&key.private, &creds, true)
        .await
        .unwrap();
    let ack = resumed
        .call_raw(shared::KB_NOTE_UPDATE, Some(p.clone()))
        .await
        .unwrap();
    assert_eq!(ack["note"]["summary"]["revision"], 2);
    let history = resumed
        .call_raw(shared::KB_HISTORY_LIST, Some(q))
        .await
        .unwrap();
    assert_eq!(history["snapshots"].as_array().unwrap().len(), 1);
    fs::write(&file, "第三版，来自另一台设备").unwrap();
    assert!(
        resumed
            .call_raw(shared::KB_NOTE_UPDATE, Some(p))
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "第三版，来自另一台设备");
    resumed.close();
    host.shutdown().await;
}
