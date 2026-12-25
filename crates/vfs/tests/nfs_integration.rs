use std::sync::Arc;

use chrono::Utc;
use drivevfs_cache::BlockCache;
use drivevfs_core::credentials::{CredentialStore, MemoryCredentialStore};
use drivevfs_core::gdoc::{StubFormat, GOOGLE_DOC_MIME};
use drivevfs_core::model::{
    OAuthTokens, ROOT_INODE, SHARED_DRIVES_DIR_NAME, SHARED_WITH_ME_DIR_NAME,
};
use drivevfs_core::provider::CloudProvider;
use drivevfs_mock_gdrive::MockGDriveServer;
use drivevfs_provider_gdrive::{
    build_http_client_for_url, GDriveProvider, RetryPolicy, TokenManager,
};
use drivevfs_store::{Store, UploadOpKind};
use drivevfs_vfs::{start_nfs_server, DriveNfs};
use nfsserve::nfs::{filename3, nfsstat3, sattr3, set_size3};
use nfsserve::vfs::NFSFileSystem;
use tokio::sync::Notify;

async fn setup_nfs() -> (
    tempfile::TempDir,
    MockGDriveServer,
    Store,
    Arc<BlockCache>,
    DriveNfs,
) {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    let root = srv.root_id();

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
    let provider: Arc<dyn CloudProvider> = Arc::new(GDriveProvider::new(
        http,
        srv.base_url(),
        tokens,
        RetryPolicy::fast_for_tests(),
    ));

    let store = Store::open_in_memory().unwrap();
    store
        .init_roots("acc1", "u@example.com", &root, true, true)
        .unwrap();

    let big: Vec<u8> = (0..(1024 * 3)).map(|i| (i % 251) as u8).collect();
    srv.seed_file("big1", &root, "big.bin", big, true);
    srv.seed_file("dup1", &root, "notes.txt", b"first".to_vec(), true);
    srv.seed_file("dup2", &root, "notes.txt", b"second".to_vec(), true);
    srv.seed_file("ro1", &root, "readonly.txt", b"locked".to_vec(), false);
    srv.seed_gdoc(
        "gdoc1",
        &root,
        "Roadmap",
        GOOGLE_DOC_MIME,
        "https://docs.google.com/document/d/gdoc1",
    );
    srv.seed_shortcut("sc1", &root, "big-link", "big1");

    let page = provider.list_all_files(None).await.unwrap();
    store.upsert_remote_nodes(&page.files).unwrap();
    store.relink_orphans().unwrap();
    srv.clear_requests();

    let cache = Arc::new(
        BlockCache::new(
            dir.path().join("cache"),
            1024,
            1024 * 100,
            1024 * 50,
            store.clone(),
            provider,
        )
        .unwrap(),
    );
    let nfs = DriveNfs::new(
        store.clone(),
        cache.clone(),
        Arc::new(Notify::new()),
        false,
        1000,
        1000,
    );
    (dir, srv, store, cache, nfs)
}

fn fname(s: &str) -> filename3 {
    filename3::from(s.as_bytes())
}

#[tokio::test]
async fn readdir_duplicates_gdoc_stub_and_shortcut() {
    let (_dir, srv, _store, _cache, nfs) = setup_nfs().await;

    let page1 = nfs.readdir(ROOT_INODE, 0, 2).await.unwrap();
    assert_eq!(page1.entries.len(), 2);
    assert!(!page1.end);
    let page2 = nfs
        .readdir(ROOT_INODE, page1.entries.last().unwrap().fileid, 100)
        .await
        .unwrap();
    assert!(page2.end);

    let names: Vec<String> = page1
        .entries
        .into_iter()
        .chain(page2.entries)
        .map(|e| String::from_utf8(e.name.0).unwrap())
        .collect();
    let expected_gdoc = format!("Roadmap{}", StubFormat::native().extension());
    assert!(names.contains(&SHARED_WITH_ME_DIR_NAME.to_string()));
    assert!(names.contains(&SHARED_DRIVES_DIR_NAME.to_string()));
    assert!(names.contains(&expected_gdoc));
    assert!(names.contains(&"notes.txt".to_string()));
    assert!(names.iter().any(|n| n.starts_with("notes (dup")));

    // Google Docs stub read makes ZERO HTTP requests and matches getattr size.
    let gdoc_id = nfs.lookup(ROOT_INODE, &fname(&expected_gdoc)).await.unwrap();
    let gdoc_attr = nfs.getattr(gdoc_id).await.unwrap();
    let (gdoc_bytes, eof) = nfs.read(gdoc_id, 0, 4096).await.unwrap();
    assert!(eof);
    assert_eq!(gdoc_bytes.len() as u64, gdoc_attr.size);
    let text = std::str::from_utf8(&gdoc_bytes).unwrap();
    assert!(text.contains("https://docs.google.com/document/d/gdoc1"));
    assert!(srv.recorded_requests().is_empty());

    // Shortcut readlink resolves target path.
    let sc_id = nfs.lookup(ROOT_INODE, &fname("big-link")).await.unwrap();
    let target = nfs.readlink(sc_id).await.unwrap();
    assert_eq!(target.0, b"big.bin");
}

#[tokio::test]
async fn partial_read_fetches_one_range_chunk_and_caches() {
    let (_dir, srv, _store, _cache, nfs) = setup_nfs().await;

    let big_id = nfs.lookup(ROOT_INODE, &fname("big.bin")).await.unwrap();
    let (data, eof) = nfs.read(big_id, 1024 + 8, 64).await.unwrap();
    assert!(!eof);
    assert_eq!(data.len(), 64);
    assert_eq!(data[0], ((1024 + 8) % 251) as u8);

    let reqs = srv.recorded_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].range.as_deref(), Some("bytes=1024-2047"));

    // Second read hits cache with 0 additional HTTP requests.
    let _ = nfs.read(big_id, 1024 + 100, 16).await.unwrap();
    assert_eq!(srv.recorded_requests().len(), 1);
}

#[tokio::test]
async fn readonly_enforcement_and_writeback_ops() {
    let (_dir, _srv, store, _cache, nfs) = setup_nfs().await;

    let ro_id = nfs.lookup(ROOT_INODE, &fname("readonly.txt")).await.unwrap();
    let err = nfs.write(ro_id, 0, b"nope").await.unwrap_err();
    assert!(matches!(err, nfsstat3::NFS3ERR_ACCES));
    let rm_err = nfs.remove(ROOT_INODE, &fname("readonly.txt")).await.unwrap_err();
    assert!(matches!(rm_err, nfsstat3::NFS3ERR_ACCES));

    // Create, write twice, verify single coalesced CreateFile job, read back.
    let (created_id, _) = nfs
        .create(ROOT_INODE, &fname("draft.txt"), sattr3::default())
        .await
        .unwrap();
    nfs.write(created_id, 0, b"hello ").await.unwrap();
    let attr = nfs.write(created_id, 6, b"nfs").await.unwrap();
    assert_eq!(attr.size, 9);

    let (readback, eof) = nfs.read(created_id, 0, 64).await.unwrap();
    assert!(eof);
    assert_eq!(readback, b"hello nfs");

    let jobs = store.list_pending_uploads().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].op_kind, UploadOpKind::CreateFile);

    // Truncate via setattr.
    let truncated = nfs
        .setattr(
            created_id,
            sattr3 {
                size: set_size3::size(5),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(truncated.size, 5);

    // mkdir + rename + non-empty remove check + remove file & dir.
    let (dir_id, _) = nfs.mkdir(ROOT_INODE, &fname("work")).await.unwrap();
    nfs.rename(ROOT_INODE, &fname("draft.txt"), dir_id, &fname("final.txt"))
        .await
        .unwrap();
    let nonempty_err = nfs.remove(ROOT_INODE, &fname("work")).await.unwrap_err();
    assert!(matches!(nonempty_err, nfsstat3::NFS3ERR_NOTEMPTY));
    nfs.remove(dir_id, &fname("final.txt")).await.unwrap();
    nfs.remove(ROOT_INODE, &fname("work")).await.unwrap();
}

#[tokio::test]
async fn create_empty_file_enqueues_upload() {
    let (_dir, _srv, store, _cache, nfs) = setup_nfs().await;

    let (created_id, attr) = nfs
        .create(ROOT_INODE, &fname("empty1.txt"), sattr3::default())
        .await
        .unwrap();
    assert_eq!(attr.size, 0);

    let excl_id = nfs
        .create_exclusive(ROOT_INODE, &fname("empty2.txt"))
        .await
        .unwrap();

    let jobs = store.list_pending_uploads().unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs
        .iter()
        .any(|j| j.inode == created_id && j.op_kind == UploadOpKind::CreateFile));
    assert!(jobs
        .iter()
        .any(|j| j.inode == excl_id && j.op_kind == UploadOpKind::CreateFile));
}

#[tokio::test]
async fn nfs_loopback_server_binds_ephemeral_port_and_shuts_down() {
    let (_dir, _srv, _store, _cache, nfs) = setup_nfs().await;
    let handle = start_nfs_server(nfs, 0).await.unwrap();
    assert!(handle.port() > 0);
    handle.shutdown().await;
}
