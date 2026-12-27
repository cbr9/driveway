use std::ffi::OsStr;
use std::sync::Arc;

use chrono::Utc;
use driveway_cache::BlockCache;
use driveway_core::credentials::{CredentialStore, MemoryCredentialStore};
use driveway_core::gdoc::GOOGLE_DOC_MIME;
use driveway_core::model::{
    OAuthTokens, ROOT_INODE, SHARED_DRIVES_DIR_NAME, SHARED_WITH_ME_DIR_NAME,
};
use driveway_gdrive::{
    build_http_client_for_url, GDriveClient, RetryPolicy, TokenManager,
};
use driveway_mock_gdrive::MockGDriveServer;
use driveway_store::{Store, UploadOpKind};
use driveway_vfs::DriveFs;
use fuse3::raw::{Filesystem, Request};
use futures_util::StreamExt;
use tokio::sync::Notify;

async fn setup_vfs() -> (
    tempfile::TempDir,
    MockGDriveServer,
    Store,
    Arc<BlockCache>,
    DriveFs,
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
    let client = Arc::new(GDriveClient::new(
        http,
        srv.base_url(),
        tokens,
        RetryPolicy::fast_for_tests(),
    ));

    let store = Store::open_in_memory().unwrap();
    store
        .init_roots("acc1", "u@example.com", &root, true, true)
        .unwrap();

    // Seed remote fixtures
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

    let page = client.list_all_files(None).await.unwrap();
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
            client,
        )
        .unwrap(),
    );
    let fs = DriveFs::new(store.clone(), cache.clone(), Arc::new(Notify::new()), false, 1000, 1000);
    (dir, srv, store, cache, fs)
}

#[tokio::test]
async fn readdir_duplicates_gdoc_stub_and_shortcut() {
    let (_dir, srv, _store, _cache, fs) = setup_vfs().await;
    let req = Request::default();

    let rd = fs.readdir(req, ROOT_INODE, 0, 0).await.unwrap();
    let entries: Vec<_> = rd.entries.collect().await;
    let names: Vec<String> = entries
        .into_iter()
        .map(|e| e.unwrap().name.to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&SHARED_WITH_ME_DIR_NAME.to_string()));
    assert!(names.contains(&SHARED_DRIVES_DIR_NAME.to_string()));
    assert!(names.contains(&"Roadmap.desktop".to_string()));
    assert!(names.contains(&"notes.txt".to_string()));
    assert!(names.iter().any(|n| n.starts_with("notes (dup")));

    // Google Docs stub read makes ZERO HTTP requests and matches getattr size.
    let gdoc_entry = fs
        .lookup(req, ROOT_INODE, OsStr::new("Roadmap.desktop"))
        .await
        .unwrap();
    let gdoc_open = fs.open(req, gdoc_entry.attr.ino, libc::O_RDONLY as u32).await.unwrap();
    let gdoc_data = fs
        .read(req, gdoc_entry.attr.ino, gdoc_open.fh, 0, 4096)
        .await
        .unwrap();
    assert_eq!(gdoc_data.data.len() as u64, gdoc_entry.attr.size);
    let text = std::str::from_utf8(&gdoc_data.data).unwrap();
    assert!(text.contains("https://docs.google.com/document/d/gdoc1"));
    assert!(srv.recorded_requests().is_empty());

    // Shortcut readlink resolves target path.
    let sc_entry = fs
        .lookup(req, ROOT_INODE, OsStr::new("big-link"))
        .await
        .unwrap();
    let link = fs.readlink(req, sc_entry.attr.ino).await.unwrap();
    assert_eq!(link.data.as_ref(), b"big.bin");
}

#[tokio::test]
async fn partial_read_fetches_one_range_chunk_and_caches() {
    let (_dir, srv, _store, _cache, fs) = setup_vfs().await;
    let req = Request::default();

    let big = fs
        .lookup(req, ROOT_INODE, OsStr::new("big.bin"))
        .await
        .unwrap();
    let open = fs.open(req, big.attr.ino, libc::O_RDONLY as u32).await.unwrap();
    let data = fs.read(req, big.attr.ino, open.fh, 1024 + 8, 64).await.unwrap();
    assert_eq!(data.data.len(), 64);
    assert_eq!(data.data[0], ((1024 + 8) % 251) as u8);

    let reqs = srv.recorded_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].range.as_deref(), Some("bytes=1024-2047"));

    // Second read hits cache with 0 additional HTTP requests.
    let _ = fs.read(req, big.attr.ino, open.fh, 1024 + 100, 16).await.unwrap();
    assert_eq!(srv.recorded_requests().len(), 1);
}

#[tokio::test]
async fn readonly_enforcement_and_writeback_ops() {
    let (_dir, _srv, store, _cache, fs) = setup_vfs().await;
    let req = Request::default();

    let ro = fs
        .lookup(req, ROOT_INODE, OsStr::new("readonly.txt"))
        .await
        .unwrap();
    let err = fs
        .open(req, ro.attr.ino, libc::O_WRONLY as u32)
        .await
        .unwrap_err();
    assert_eq!(err, fuse3::Errno::from(libc::EACCES));
    assert_eq!(
        fs.unlink(req, ROOT_INODE, OsStr::new("readonly.txt"))
            .await
            .unwrap_err(),
        fuse3::Errno::from(libc::EACCES)
    );

    // Create, write, flush, release, read back
    let created = fs
        .create(req, ROOT_INODE, OsStr::new("draft.txt"), 0o644, libc::O_RDWR as u32)
        .await
        .unwrap();
    let w = fs
        .write(req, created.attr.ino, created.fh, 0, b"hello vfs", 0, 0)
        .await
        .unwrap();
    assert_eq!(w.written, 9);
    fs.flush(req, created.attr.ino, created.fh, 0).await.unwrap();
    fs.release(req, created.attr.ino, created.fh, 0, 0, true)
        .await
        .unwrap();

    let r = fs.read(req, created.attr.ino, 0, 0, 64).await.unwrap();
    assert_eq!(r.data.as_ref(), b"hello vfs");

    let jobs = store.list_pending_uploads().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].op_kind, UploadOpKind::CreateFile);

    // mkdir + non-empty rmdir check + atomic rename replace + unlink
    let dir_entry = fs
        .mkdir(req, ROOT_INODE, OsStr::new("work"), 0o755, 0)
        .await
        .unwrap();
    fs.rename(
        req,
        ROOT_INODE,
        OsStr::new("draft.txt"),
        dir_entry.attr.ino,
        OsStr::new("final.txt"),
    )
    .await
    .unwrap();
    assert_eq!(
        fs.rmdir(req, ROOT_INODE, OsStr::new("work"))
            .await
            .unwrap_err(),
        fuse3::Errno::from(libc::ENOTEMPTY)
    );
    fs.unlink(req, dir_entry.attr.ino, OsStr::new("final.txt"))
        .await
        .unwrap();
    fs.rmdir(req, ROOT_INODE, OsStr::new("work")).await.unwrap();
}

#[tokio::test]
async fn cloud_only_blocks_statfs_xattrs_and_mime_inference() {
    use fuse3::raw::reply::ReplyXAttr;

    let (_dir, srv, store, _cache, fs) = setup_vfs().await;
    let req = Request::default();

    // CloudOnly file reports 0 local blocks for `du` while keeping real `size`.
    let big = fs
        .lookup(req, ROOT_INODE, OsStr::new("big.bin"))
        .await
        .unwrap();
    assert_eq!(big.attr.size, 3072);
    assert_eq!(big.attr.blocks, 0);

    // listxattr and getxattr work with 0 HTTP requests.
    let list_sz = match fs.listxattr(req, big.attr.ino, 0).await.unwrap() {
        ReplyXAttr::Size(n) => n,
        _ => panic!("expected Size"),
    };
    assert_eq!(
        fs.listxattr(req, big.attr.ino, list_sz - 1)
            .await
            .unwrap_err(),
        fuse3::Errno::from(libc::ERANGE)
    );
    let list_data = match fs.listxattr(req, big.attr.ino, list_sz).await.unwrap() {
        ReplyXAttr::Data(d) => d,
        _ => panic!("expected Data"),
    };
    let names = std::str::from_utf8(&list_data).unwrap();
    assert!(names.contains("user.driveway.state"));
    assert!(names.contains("user.driveway.web_link"));

    let state = match fs
        .getxattr(req, big.attr.ino, OsStr::new("user.driveway.state"), 64)
        .await
        .unwrap()
    {
        ReplyXAttr::Data(d) => d,
        _ => panic!("expected Data"),
    };
    assert_eq!(state.as_ref(), b"cloud_only");
    assert_eq!(
        fs.getxattr(req, big.attr.ino, OsStr::new("user.driveway.missing"), 64)
            .await
            .unwrap_err(),
        fuse3::Errno::from(libc::ENODATA)
    );
    assert!(srv.recorded_requests().is_empty());

    // Partial read caches 1 KiB chunk -> blocks > 0.
    let open = fs
        .open(req, big.attr.ino, libc::O_RDONLY as u32)
        .await
        .unwrap();
    let _ = fs.read(req, big.attr.ino, open.fh, 0, 128).await.unwrap();
    let attr_after = fs.getattr(req, big.attr.ino, Some(open.fh), 0).await.unwrap();
    assert_eq!(attr_after.attr.blocks, 2); // 1024 / 512

    // statfs reflects real Google Drive quota and node count.
    store.set_quota(Some(10 * 4096), 3 * 4096).unwrap();
    let sf = fs.statfs(req, ROOT_INODE).await.unwrap();
    assert_eq!(sf.blocks, 10);
    assert_eq!(sf.bfree, 7);
    assert_eq!(sf.bavail, 7);
    assert_eq!(sf.files, store.total_node_count().unwrap());

    // create infers MIME type from filename extension.
    let img = fs
        .create(
            req,
            ROOT_INODE,
            OsStr::new("diagram.png"),
            0o644,
            libc::O_RDWR as u32,
        )
        .await
        .unwrap();
    let row = store.get_node(img.attr.ino).unwrap().unwrap();
    assert_eq!(row.mime_type, "image/png");
}
