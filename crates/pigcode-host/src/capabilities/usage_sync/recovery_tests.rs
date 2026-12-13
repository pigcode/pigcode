//! Local SQLite and compressed-file fixtures. No external CLIs or user logs.
use super::*;
use tempfile::TempDir;

#[tokio::test]
async fn unreadable_sync_state_never_triggers_cache_replacement() {
    let temp = TempDir::new().unwrap();
    let db = StorageHandle::open(temp.path().join("cache.db")).unwrap();
    let conn = rusqlite::Connection::open(db.db_path()).unwrap();
    conn.execute_batch(
        "INSERT INTO external_usage_records
        (record_key,instance_id,provider_kind,model_id,input_tokens,created_at_ms)
        VALUES ('old','work','codex','sample',124,1);
        INSERT INTO usage_sync_state (sync_key,last_mtime_ns,last_offset,updated_at_ms)
        VALUES ('unreadable','not an integer',0,1);",
    )
    .unwrap();
    let throttle = UsageSyncThrottle::new();
    let updated =
        sync_external_usage_sources(&[], &UsageSyncRoots::default(), &db, Some(&throttle), false)
            .await;
    let count: i64 = conn
        .query_row("SELECT count(*) FROM external_usage_records", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(updated, 0);
    assert!(throttle.recent_sync_ms().is_none());
    db.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_commit_does_not_publish_a_sync_timestamp_or_throttle_retry() {
    let temp = TempDir::new().unwrap();
    let db = StorageHandle::open(temp.path().join("cache.db")).unwrap();
    let conn = rusqlite::Connection::open(db.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_insert BEFORE INSERT ON usage_sync_state
        BEGIN SELECT RAISE(ABORT,'simulated write failure'); END;",
    )
    .unwrap();
    let throttle = UsageSyncThrottle::new();
    let roots = UsageSyncRoots::default();
    let failed = sync_external_usage_sources(&[], &roots, &db, Some(&throttle), false).await;
    assert_eq!(failed, 0);
    assert!(throttle.recent_sync_ms().is_none());
    conn.execute_batch("DROP TRIGGER fail_insert;").unwrap();
    let retry = sync_external_usage_sources(&[], &roots, &db, Some(&throttle), false).await;
    assert!(retry > 0);
    assert_eq!(throttle.recent_sync_ms(), Some(retry));
    assert!(
        db.load_usage_sync_states()
            .await
            .unwrap()
            .contains_key(USAGE_SYNC_VERSION_KEY)
    );
    db.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_first_queries_share_a_single_scan_and_changed_targets_refresh_immediately() {
    let temp = TempDir::new().unwrap();
    let db = StorageHandle::open(temp.path().join("cache.db")).unwrap();
    let conn = rusqlite::Connection::open(db.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TABLE updates (key TEXT);
        CREATE TRIGGER note_insert AFTER INSERT ON usage_sync_state
        BEGIN INSERT INTO updates VALUES (new.sync_key); END;",
    )
    .unwrap();
    let throttle = UsageSyncThrottle::new();
    let roots = UsageSyncRoots::default();
    let sync = || sync_external_usage_sources(&[], &roots, &db, Some(&throttle), false);
    let (first, second, third) = tokio::join!(sync(), sync(), sync());
    let count: i64 = conn
        .query_row("SELECT count(*) FROM updates", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    assert!(first > 0);
    assert_eq!((first, first), (second, third));

    fs::create_dir_all(temp.path().join("projects/test")).unwrap();
    fs::write(temp.path().join("projects/test/session.jsonl"), r#"{"type":"assistant","message":{"id":"x","model":"sample","usage":{"input_tokens":123}}}"#).unwrap();
    let targets = [UsageSyncTarget {
        instance_id: "new".into(),
        provider: InstanceProviderKind::Claude,
        config_dir: Some(temp.path().into()),
        shadow_home: None,
        env: BTreeMap::new(),
        is_default_slot: false,
    }];
    let synced = sync_external_usage_sources(&targets, &roots, &db, Some(&throttle), false).await;
    let usage = db
        .summarize_instance_usage("new".into(), synced)
        .await
        .unwrap();
    assert_eq!(usage.total_tokens, 123);
    db.shutdown().await.unwrap();
}

#[test]
fn truncated_archive_keeps_neither_partial_rows_nor_a_completed_watermark() {
    let temp = TempDir::new().unwrap();
    let sessions = temp.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let file = sessions.join("incomplete.jsonl.zst");
    let record = br#"{"type":"token_usage_record","payload":{"response_id":"a","usage":{"input_tokens":123}}}
"#;
    let good = zstd::stream::encode_all(&record[..], 1).unwrap();
    let mut damaged = good.clone();
    damaged.extend(&good[..good.len() / 2]);
    fs::write(&file, damaged).unwrap();
    let mut rows = Vec::new();
    let mut watermarks = Vec::new();
    scan_codex_dir_incremental(
        "work",
        temp.path(),
        &HashMap::new(),
        1_000,
        &mut rows,
        &mut watermarks,
    );
    assert!(watermarks.is_empty() && rows.is_empty());
    fs::write(&file, good).unwrap();
    scan_codex_dir_incremental(
        "work",
        temp.path(),
        &HashMap::new(),
        1_000,
        &mut rows,
        &mut watermarks,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].input_tokens, 123);
    assert_eq!(watermarks.len(), 1);
}

fn codex_source(dir: &Path) -> UsageSyncTarget {
    UsageSyncTarget {
        instance_id: "work".into(),
        provider: InstanceProviderKind::Codex,
        config_dir: Some(dir.into()),
        shadow_home: None,
        env: BTreeMap::new(),
        is_default_slot: false,
    }
}

#[tokio::test]
async fn interrupted_cache_upgrade_keeps_the_previous_generation_until_all_archives_read() {
    let tmp = TempDir::new().unwrap();
    let storage = StorageHandle::open(tmp.path().join("cache.db")).unwrap();
    let conn = rusqlite::Connection::open(storage.db_path()).unwrap();
    conn.execute_batch(
        "INSERT INTO external_usage_records
         (record_key,instance_id,provider_kind,model_id,input_tokens,created_at_ms)
         VALUES ('previous','work','codex','old',200,1);
         INSERT INTO usage_sync_state (sync_key,last_mtime_ns,last_offset,updated_at_ms)
         VALUES ('__usage_sync_version__',0,2,1);",
    )
    .unwrap();
    let sessions = tmp.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let file = sessions.join("broken.jsonl.zst");
    let record=br#"{"type":"token_usage_record","payload":{"response_id":"new","usage":{"input_tokens":321}}}
"#;
    fs::write(&file, b"incomplete").unwrap();
    let targets = [codex_source(tmp.path())];
    let throttle = UsageSyncThrottle::new();
    let roots = UsageSyncRoots::default();
    let sync = || sync_external_usage_sources(&targets, &roots, &storage, Some(&throttle), false);
    let read = || {
        conn.query_row("SELECT record_key FROM external_usage_records", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(sync().await, 0);
    assert_eq!(read(), "previous");
    assert_eq!(
        storage.load_usage_sync_states().await.unwrap()[USAGE_SYNC_VERSION_KEY].1,
        2
    );
    assert!(throttle.recent_sync_ms().is_none());
    fs::write(&file, zstd::stream::encode_all(&record[..], 1).unwrap()).unwrap();
    assert!(sync().await > 0);
    assert_eq!(read(), "codex:work:resp:new");
    assert_eq!(
        storage.load_usage_sync_states().await.unwrap()[USAGE_SYNC_VERSION_KEY].1,
        USAGE_SYNC_SCHEMA_VERSION
    );
    storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn incremental_scan_commits_good_files_but_retries_failed_ones() {
    let tmp = TempDir::new().unwrap();
    let db = StorageHandle::open(tmp.path().join("cache.db")).unwrap();
    let roots = UsageSyncRoots::default();
    let targets = [codex_source(tmp.path())];
    let throttle = UsageSyncThrottle::new();
    let sync = |force| sync_external_usage_sources(&targets, &roots, &db, Some(&throttle), force);
    assert!(sync(false).await > 0);
    let sessions = tmp.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let bad = sessions.join("bad.jsonl.zst");
    fs::write(&bad, b"invalid").unwrap();
    fs::write(
        sessions.join("ok.jsonl"),
        br#"{"type":"token_usage_record","payload":{"response_id":"a","usage":{"input_tokens":20}}}
"#,
    )
    .unwrap();
    assert_eq!(sync(true).await, 0);
    assert_eq!(
        db.summarize_instance_usage("work".into(), 0)
            .await
            .unwrap()
            .total_tokens,
        20
    );
    assert!(throttle.recent_sync_ms().is_none());
    let record =
        br#"{"type":"token_usage_record","payload":{"response_id":"b","usage":{"input_tokens":30}}}
"#;
    fs::write(bad, zstd::stream::encode_all(&record[..], 1).unwrap()).unwrap();
    assert!(sync(false).await > 0);
    assert_eq!(
        db.summarize_instance_usage("work".into(), 0)
            .await
            .unwrap()
            .total_tokens,
        50
    );
    db.shutdown().await.unwrap();
}
