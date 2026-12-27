use std::ffi::OsStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use driveway_cache::BlockCache;
use driveway_core::credentials::{CredentialStore, MemoryCredentialStore};
use driveway_core::model::{ConflictResolution, OAuthTokens, ROOT_INODE};
use driveway_gdrive::{
    build_http_client_for_url, GDriveClient, RetryPolicy, TokenManager,
};
use driveway_mock_gdrive::MockGDriveServer;
use driveway_store::Store;
use driveway_sync::{SyncEngine, TransferTracker};
use driveway_vfs::DriveFs;
use fuse3::raw::{Filesystem, Request};
use tokio::sync::Notify;

struct Harness {
    _dir: tempfile::TempDir,
    srv: MockGDriveServer,
    store: Store,
    cache: Arc<BlockCache>,
    engine: Arc<SyncEngine>,
    fs: DriveFs,
}

async fn setup_harness(chunk_size: u64) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;

    let creds = Arc::new(MemoryCredentialStore::new());
    creds
        .save_tokens(
            "acc1",
            &OAuthTokens {
                access_token: "tok".into(),
                refresh_token: "ref".into(),
                expires_at: Utc::now().timestamp() + 3600,
            },
        )
        .await
        .unwrap();
    let http = build_http_client_for_url(&srv.base_url()).unwrap();
    let tokens = Arc::new(TokenManager::new(
        http.clone(),
        srv.base_url(),
        "cid".into(),
        None,
        "acc1".into(),
        creds,
    ));
    let client = Arc::new(GDriveClient::new(
        http,
        srv.base_url(),
        tokens,
        RetryPolicy::fast_for_tests(),
    ));

    let store = Store::open_in_memory().unwrap();
    let cache = Arc::new(
        BlockCache::new(
            dir.path().join("cache"),
            chunk_size,
            chunk_size * 100,
            chunk_size * 50,
            store.clone(),
            client.clone(),
        )
        .unwrap(),
    );
    let sync_notify = Arc::new(Notify::new());
    let tracker = Arc::new(TransferTracker::new("acc1".into()));
    let engine = Arc::new(SyncEngine::new(
        "acc1".into(),
        true,
        true,
        chunk_size,
        Duration::from_secs(60),
        store.clone(),
        cache.clone(),
        client,
        sync_notify.clone(),
        tracker,
    ));
    engine.set_retry_base_secs(0);
    let fs = DriveFs::new(store.clone(), cache.clone(), sync_notify, false, 1000, 1000);
    Harness {
        _dir: dir,
        srv,
        store,
        cache,
        engine,
        fs,
    }
}

#[tokio::test]
async fn full_sync_and_incremental_changes() {
    let h = setup_harness(1024).await;
    let root = h.srv.root_id();
    h.srv.seed_file("f1", &root, "alpha.txt", b"v1".to_vec(), true);
    h.engine.full_sync().await.unwrap();
    assert_eq!(h.store.resolve_path("/alpha.txt").unwrap().unwrap().remote_id, "f1");

    h.srv.seed_file("f2", &root, "beta.txt", b"hello".to_vec(), true);
    h.srv.mutate_remote_file("f1", b"v2-updated".to_vec());
    let count = h.engine.poll_once().await.unwrap();
    assert_eq!(count, 2);
    assert!(h.store.resolve_path("/beta.txt").unwrap().is_some());
    assert_eq!(h.store.resolve_path("/alpha.txt").unwrap().unwrap().size, 10);

    h.srv.remove_remote_file("f2");
    h.engine.poll_once().await.unwrap();
    assert!(h.store.resolve_path("/beta.txt").unwrap().is_none());
}

#[tokio::test]
async fn local_folder_and_nested_file_respect_parent_ordering() {
    let h = setup_harness(1024).await;
    h.engine.full_sync().await.unwrap();
    let req = Request::default();

    let dir_entry = h
        .fs
        .mkdir(req, ROOT_INODE, OsStr::new("Projects"), 0o755, 0)
        .await
        .unwrap();
    let file_entry = h
        .fs
        .create(
            req,
            dir_entry.attr.ino,
            OsStr::new("todo.txt"),
            0o644,
            libc::O_RDWR as u32,
        )
        .await
        .unwrap();
    h.fs.write(req, file_entry.attr.ino, file_entry.fh, 0, b"ship it", 0, 0)
        .await
        .unwrap();
    h.fs.flush(req, file_entry.attr.ino, file_entry.fh, 0)
        .await
        .unwrap();
    h.fs.release(req, file_entry.attr.ino, file_entry.fh, 0, 0, true)
        .await
        .unwrap();

    let drained = h.engine.drain_uploads().await.unwrap();
    assert_eq!(drained, 2);

    let root = h.srv.root_id();
    let remote_folder = h.srv.get_file_by_name(&root, "Projects").unwrap();
    let remote_file = h.srv.get_file_by_name(&remote_folder.id, "todo.txt").unwrap();
    assert_eq!(remote_file.content, b"ship it");
}

#[tokio::test]
async fn mid_upload_drop_persists_uri_and_resumes_from_offset() {
    let h = setup_harness(4).await;
    h.engine.full_sync().await.unwrap();
    let req = Request::default();

    let data = b"AAAABBBBCCCC"; // 3 chunks of 4 bytes
    let created = h
        .fs
        .create(req, ROOT_INODE, OsStr::new("chunked.bin"), 0o644, libc::O_RDWR as u32)
        .await
        .unwrap();
    h.fs.write(req, created.attr.ino, created.fh, 0, data, 0, 0)
        .await
        .unwrap();
    h.fs.flush(req, created.attr.ino, created.fh, 0)
        .await
        .unwrap();
    h.fs.release(req, created.attr.ino, created.fh, 0, 0, true)
        .await
        .unwrap();

    // First attempt uploads chunk 0, then gets 503 on chunk 1.
    h.srv.inject_upload_drop_after_chunks(1);
    assert!(h.engine.process_one_upload().await.is_err());

    let jobs = h.store.list_pending_uploads().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].upload_uri.is_some());
    assert_eq!(jobs[0].uploaded_bytes, 4);

    // Retry queries 308 offset (4) and finishes without re-uploading bytes 0-3.
    h.srv.clear_requests();
    assert!(h.engine.process_one_upload().await.unwrap());
    assert!(h.store.list_pending_uploads().unwrap().is_empty());

    let put_ranges: Vec<String> = h
        .srv
        .recorded_requests()
        .into_iter()
        .filter(|r| r.method == "PUT")
        .filter_map(|r| r.content_range)
        .collect();
    assert!(put_ranges.iter().any(|cr| cr == "bytes */12"));
    assert!(!put_ranges.iter().any(|cr| cr == "bytes 0-3/12"));

    let remote = h
        .srv
        .get_file_by_name(&h.srv.root_id(), "chunked.bin")
        .unwrap();
    assert_eq!(remote.content, data);
}

#[tokio::test]
async fn handles_rate_limits_and_offline_resilience() {
    let h = setup_harness(1024).await;
    h.engine.full_sync().await.unwrap();
    h.srv.inject_status_on_next("/drive/v3/changes", 429, Some(0), 2);
    h.engine.poll_once().await.unwrap();

    let req = Request::default();
    h.srv.set_offline(true);
    let created = h
        .fs
        .create(req, ROOT_INODE, OsStr::new("offline.txt"), 0o644, libc::O_RDWR as u32)
        .await
        .unwrap();
    h.fs.write(req, created.attr.ino, created.fh, 0, b"written offline", 0, 0)
        .await
        .unwrap();
    h.fs.flush(req, created.attr.ino, created.fh, 0)
        .await
        .unwrap();
    h.fs.release(req, created.attr.ino, created.fh, 0, 0, true)
        .await
        .unwrap();

    assert!(h.engine.process_one_upload().await.is_err());
    assert!(!h.engine.tracker().state().online);
    // Local reads remain intact while offline.
    let local_read = h.fs.read(req, created.attr.ino, 0, 0, 64).await.unwrap();
    assert_eq!(local_read.data.as_ref(), b"written offline");

    h.srv.set_offline(false);
    assert_eq!(h.engine.drain_uploads().await.unwrap(), 1);
    assert!(h.engine.tracker().state().online);
    let remote = h
        .srv
        .get_file_by_name(&h.srv.root_id(), "offline.txt")
        .unwrap();
    assert_eq!(remote.content, b"written offline");
}

async fn create_conflict_case(h: &Harness) -> (u64, i64) {
    let root = h.srv.root_id();
    h.srv.seed_file("c1", &root, "doc.txt", b"original".to_vec(), true);
    h.engine.full_sync().await.unwrap();
    let req = Request::default();
    let entry = h
        .fs
        .lookup(req, ROOT_INODE, OsStr::new("doc.txt"))
        .await
        .unwrap();
    let open = h
        .fs
        .open(req, entry.attr.ino, (libc::O_RDWR | libc::O_TRUNC) as u32)
        .await
        .unwrap();
    h.fs.write(req, entry.attr.ino, open.fh, 0, b"local-edit", 0, 0)
        .await
        .unwrap();
    h.fs.flush(req, entry.attr.ino, open.fh, 0).await.unwrap();
    h.fs.release(req, entry.attr.ino, open.fh, 0, 0, true)
        .await
        .unwrap();

    // Concurrent remote edit!
    h.srv.mutate_remote_file("c1", b"remote-edit".to_vec());
    assert!(h.engine.process_one_upload().await.unwrap());
    // Remote must NOT be clobbered.
    assert_eq!(h.srv.get_file_bytes("c1").unwrap(), b"remote-edit");

    let conflicts = h.store.list_open_conflicts().unwrap();
    assert_eq!(conflicts.len(), 1);
    (entry.attr.ino, conflicts[0].id)
}

#[tokio::test]
async fn conflict_resolution_keep_local() {
    let h = setup_harness(1024).await;
    let (_ino, cid) = create_conflict_case(&h).await;
    h.engine
        .resolve_conflict(cid, ConflictResolution::KeepLocal)
        .await
        .unwrap();
    h.engine.drain_uploads().await.unwrap();
    assert_eq!(h.srv.get_file_bytes("c1").unwrap(), b"local-edit");
    assert!(h.store.list_open_conflicts().unwrap().is_empty());
}

#[tokio::test]
async fn conflict_resolution_keep_remote() {
    let h = setup_harness(1024).await;
    let (ino, cid) = create_conflict_case(&h).await;
    h.engine
        .resolve_conflict(cid, ConflictResolution::KeepRemote)
        .await
        .unwrap();
    let req = Request::default();
    let data = h.fs.read(req, ino, 0, 0, 64).await.unwrap();
    assert_eq!(data.data.as_ref(), b"remote-edit");
    assert_eq!(h.srv.get_file_bytes("c1").unwrap(), b"remote-edit");
    assert!(h.store.list_open_conflicts().unwrap().is_empty());
}

#[tokio::test]
async fn conflict_resolution_keep_both() {
    let h = setup_harness(1024).await;
    let (ino, cid) = create_conflict_case(&h).await;
    h.engine
        .resolve_conflict(cid, ConflictResolution::KeepBoth)
        .await
        .unwrap();
    h.engine.drain_uploads().await.unwrap();
    assert_eq!(h.srv.get_file_bytes("c1").unwrap(), b"remote-edit");

    let copy = h
        .srv
        .all_files()
        .into_iter()
        .find(|f| f.name.contains("conflict copy"))
        .expect("expected conflict copy on server");
    assert_eq!(copy.content, b"local-edit");

    let req = Request::default();
    let orig = h.fs.read(req, ino, 0, 0, 64).await.unwrap();
    assert_eq!(orig.data.as_ref(), b"remote-edit");
}

#[tokio::test]
async fn recursive_folder_pin_hydrates_and_survives_prune() {
    let h = setup_harness(1024).await;
    let root = h.srv.root_id();
    h.srv.seed_folder("dir1", &root, "Important", true);
    h.srv.seed_file("p1", "dir1", "a.bin", vec![1u8; 2048], true);
    h.srv.seed_file("p2", "dir1", "b.bin", vec![2u8; 1024], true);
    h.srv.seed_file("u1", &root, "temp.bin", vec![3u8; 2048], true);
    h.engine.full_sync().await.unwrap();

    let dir_node = h.store.resolve_path("/Important").unwrap().unwrap();
    let file_inodes = h.store.set_pinned(dir_node.inode, true, true).unwrap();
    assert_eq!(file_inodes.len(), 2);
    h.engine.hydrate_pinned(&file_inodes).await.unwrap();

    let temp_node = h.store.resolve_path("/temp.bin").unwrap().unwrap();
    h.cache.read_at(temp_node.inode, 0, 2048).await.unwrap();

    let (freed, _) = h.cache.prune_to(0).await.unwrap();
    assert_eq!(freed, 2048); // Only unpinned temp.bin evicted
    let stats = h.cache.stats().unwrap();
    assert_eq!(stats.pinned_bytes, 3072);
    assert_eq!(stats.evictable_bytes, 0);
}

#[tokio::test]
async fn atomic_editor_save_preserves_remote_id_and_updates_revision() {
    let h = setup_harness(1024).await;
    let root = h.srv.root_id();
    h.srv.seed_file("doc-id-1", &root, "doc.txt", b"original".to_vec(), true);
    h.engine.full_sync().await.unwrap();

    let req = Request::default();
    let created = h
        .fs
        .create(req, ROOT_INODE, OsStr::new(".doc.txt.tmp"), 0o644, libc::O_RDWR as u32)
        .await
        .unwrap();
    h.fs.write(req, created.attr.ino, created.fh, 0, b"updated-via-atomic-save", 0, 0)
        .await
        .unwrap();
    h.fs.flush(req, created.attr.ino, created.fh, 0).await.unwrap();
    h.fs.release(req, created.attr.ino, created.fh, 0, 0, true)
        .await
        .unwrap();

    h.fs.rename(
        req,
        ROOT_INODE,
        OsStr::new(".doc.txt.tmp"),
        ROOT_INODE,
        OsStr::new("doc.txt"),
    )
    .await
    .unwrap();

    h.engine.drain_uploads().await.unwrap();

    let remote = h.srv.get_file_by_name(&root, "doc.txt").expect("doc.txt should exist");
    assert_eq!(remote.id, "doc-id-1");
    assert!(!remote.trashed);
    assert_eq!(remote.revision, 2);
    assert_eq!(remote.content, b"updated-via-atomic-save");
}

#[tokio::test]
async fn setattr_mtime_propagates_to_remote_and_emits_invalidations() {
    let h = setup_harness(1024).await;
    let root = h.srv.root_id();
    h.srv.seed_file("m1", &root, "notes.md", b"hello".to_vec(), true);

    let (inv_tx, mut inv_rx) = tokio::sync::mpsc::unbounded_channel();
    h.engine.set_invalidation_sender(inv_tx);
    h.engine.full_sync().await.unwrap();

    let req = Request::default();
    let node = h.store.resolve_path("/notes.md").unwrap().unwrap();
    let target_mtime = 1_700_123_456i64;
    let attr = fuse3::SetAttr {
        mtime: Some(fuse3::Timestamp::new(target_mtime, 0)),
        ..Default::default()
    };
    h.fs.setattr(req, node.inode, None, attr).await.unwrap();
    h.engine.drain_uploads().await.unwrap();

    let remote = h.srv.get_file_by_name(&root, "notes.md").unwrap();
    assert_eq!(remote.modified_time.timestamp(), target_mtime);

    // Clear initial sync invalidations then verify remote mutation + deletion emit events.
    while inv_rx.try_recv().is_ok() {}
    h.srv.mutate_remote_file("m1", b"changed".to_vec());
    h.srv.remove_remote_file("m1");
    h.engine.poll_once().await.unwrap();

    let mut saw_inode = false;
    let mut saw_delete = false;
    while let Ok(ev) = inv_rx.try_recv() {
        match ev {
            driveway_core::model::CacheInvalidation::Inode(ino) if ino == node.inode => {
                saw_inode = true;
            }
            driveway_core::model::CacheInvalidation::Delete { child, .. }
                if child == node.inode =>
            {
                saw_delete = true;
            }
            _ => {}
        }
    }
    assert!(saw_inode);
    assert!(saw_delete);
}

#[tokio::test]
async fn concurrent_uploads_and_auth_required_tracking() {
    let h = setup_harness(1024).await;
    h.engine.full_sync().await.unwrap();
    let req = Request::default();

    for i in 0..4 {
        let name = format!("batch-{i}.txt");
        let created = h
            .fs
            .create(req, ROOT_INODE, OsStr::new(&name), 0o644, libc::O_RDWR as u32)
            .await
            .unwrap();
        let body = format!("payload-{i}");
        h.fs.write(req, created.attr.ino, created.fh, 0, body.as_bytes(), 0, 0)
            .await
            .unwrap();
        h.fs.flush(req, created.attr.ino, created.fh, 0).await.unwrap();
        h.fs.release(req, created.attr.ino, created.fh, 0, 0, true)
            .await
            .unwrap();
    }

    let uploaded = h.engine.drain_uploads().await.unwrap();
    assert_eq!(uploaded, 4);
    for i in 0..4 {
        let f = h
            .srv
            .get_file_by_name(&h.srv.root_id(), &format!("batch-{i}.txt"))
            .unwrap();
        assert_eq!(f.content, format!("payload-{i}").as_bytes());
    }

    // Missing/revoked credentials surface auth_required = true.
    let dir2 = tempfile::tempdir().unwrap();
    let srv2 = MockGDriveServer::start().await;
    let creds = Arc::new(MemoryCredentialStore::new());
    let http = build_http_client_for_url(&srv2.base_url()).unwrap();
    let tokens = Arc::new(TokenManager::new(
        http.clone(),
        srv2.base_url(),
        "cid".into(),
        None,
        "acc-exp".into(),
        creds,
    ));
    let client = Arc::new(GDriveClient::new(
        http,
        srv2.base_url(),
        tokens,
        RetryPolicy::fast_for_tests(),
    ));
    let store = Store::open_in_memory().unwrap();
    let cache = Arc::new(
        BlockCache::new(
            dir2.path().join("cache"),
            1024,
            10240,
            5120,
            store.clone(),
            client.clone(),
        )
        .unwrap(),
    );
    let tracker = Arc::new(TransferTracker::new("acc-exp".into()));
    let engine = SyncEngine::new(
        "acc-exp".into(),
        true,
        true,
        1024,
        Duration::from_secs(60),
        store,
        cache,
        client,
        Arc::new(Notify::new()),
        tracker.clone(),
    );
    let err = engine.full_sync().await.unwrap_err();
    assert!(matches!(err, driveway_core::error::CoreError::AuthRequired(_)));
    assert!(tracker.state().auth_required);
    assert!(!tracker.state().online);
}
