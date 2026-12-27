use std::sync::Arc;

use chrono::Utc;
use driveway_core::config::{AccountConfig, Config};
use driveway_core::credentials::{CredentialStore, MemoryCredentialStore};
use driveway_core::model::{
    ConflictResolution, OAuthTokens, PendingDeletionAction, ROOT_INODE,
};
use driveway_daemon::{ingest_offline_mount_files, DaemonController};
use driveway_ipc::{IpcClient, IpcServer};
use driveway_mock_gdrive::MockGDriveServer;
use driveway_gdrive::RetryPolicy;
use fuse3::raw::{Filesystem, Request};
use std::ffi::OsStr;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn multi_account_daemon_serves_all_ipc_operations() {
    let dir = tempfile::tempdir().unwrap();
    let srv1 = MockGDriveServer::start().await;
    let srv2 = MockGDriveServer::start().await;
    srv1.seed_file("a1", &srv1.root_id(), "alpha.txt", vec![1u8; 2048], true);
    srv1.seed_file("a2", &srv1.root_id(), "temp.txt", vec![2u8; 2048], true);
    srv2.seed_file("b1", &srv2.root_id(), "beta.txt", b"work".to_vec(), true);

    let creds = Arc::new(MemoryCredentialStore::new());
    for acc in ["personal", "work"] {
        creds
            .save_tokens(
                acc,
                &OAuthTokens {
                    access_token: "tok".into(),
                    refresh_token: "ref".into(),
                    expires_at: Utc::now().timestamp() + 3600,
                },
            )
            .await
            .unwrap();
    }

    let sock = dir.path().join("drivewayd.sock");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 100,
        cache_low_watermark_bytes: 1024 * 50,
        accounts: vec![
            AccountConfig {
                id: "personal".into(),
                email: "p@example.com".into(),
                mount_point: dir.path().join("mnt-personal"),
                oauth_client_id: "cid".into(),
                oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
                api_base_url: srv1.base_url(),
                oauth_base_url: srv1.base_url(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: false,
                confirm_deletions: true,
                backup_folders: Vec::new(),
            },
            AccountConfig {
                id: "work".into(),
                email: "w@example.com".into(),
                mount_point: dir.path().join("mnt-work"),
                oauth_client_id: "cid".into(),
                oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
                api_base_url: srv2.base_url(),
                oauth_base_url: srv2.base_url(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: false,
                confirm_deletions: true,
                backup_folders: Vec::new(),
            },
        ],
    };

    let controller = Arc::new(
        DaemonController::from_config(&cfg, RetryPolicy::fast_for_tests(), Some(creds)).unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let srv_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        server.serve_listener(listener, srv_cancel).await.unwrap();
    });

    let client = IpcClient::new(sock);
    let statuses = client.status(None).await.unwrap();
    assert_eq!(statuses.len(), 2);

    let p_entries = client
        .list_dir(Some("personal".into()), "/".into())
        .await
        .unwrap();
    assert!(p_entries.iter().any(|e| e.name == "alpha.txt"));
    let w_entries = client
        .list_dir(Some("work".into()), "/".into())
        .await
        .unwrap();
    assert!(w_entries.iter().any(|e| e.name == "beta.txt"));

    // Pin alpha.txt and wait briefly for background hydration.
    let pinned = client
        .pin(Some("personal".into()), "/alpha.txt".into(), false)
        .await
        .unwrap();
    assert_eq!(pinned, 1);

    let p_rt = controller.account("personal").unwrap();
    for _ in 0..40 {
        if p_rt.cache.stats().unwrap().pinned_bytes == 2048 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Cache temp.txt then prune to 0 -> temp.txt evicted, alpha.txt survives
    let temp = p_rt.store.resolve_path("/temp.txt").unwrap().unwrap();
    p_rt.cache.read_at(temp.inode, 0, 2048).await.unwrap();
    let pruned = client
        .cache_prune(Some("personal".into()), Some(0))
        .await
        .unwrap();
    assert_eq!(pruned.freed_bytes, 2048);

    let cstats = client.cache_stats(Some("personal".into())).await.unwrap();
    assert_eq!(cstats[0].pinned_bytes, 2048);
    assert_eq!(cstats[0].evictable_bytes, 0);

    client.set_cache_limits(8192, 4096).await.unwrap();
    assert_eq!(p_rt.cache.high_watermark(), 8192);
    assert_eq!(p_rt.cache.low_watermark(), 4096);

    client.set_paused(Some("personal".into()), true).await.unwrap();
    assert!(client.status(Some("personal".into())).await.unwrap()[0].paused);
    client.set_paused(Some("personal".into()), false).await.unwrap();

    // Unpin alpha.txt
    assert_eq!(
        client
            .unpin(Some("personal".into()), "/alpha.txt".into(), false)
            .await
            .unwrap(),
        1
    );

    // Trigger conflict and resolve via IPC
    let req = Request::default();
    let alpha = p_rt
        .fs
        .lookup(req, ROOT_INODE, OsStr::new("alpha.txt"))
        .await
        .unwrap();
    let oh = p_rt
        .fs
        .open(req, alpha.attr.ino, (libc::O_RDWR | libc::O_TRUNC) as u32)
        .await
        .unwrap();
    p_rt.fs
        .write(req, alpha.attr.ino, oh.fh, 0, b"local", 0, 0)
        .await
        .unwrap();
    p_rt.fs.flush(req, alpha.attr.ino, oh.fh, 0).await.unwrap();
    p_rt.fs
        .release(req, alpha.attr.ino, oh.fh, 0, 0, true)
        .await
        .unwrap();
    srv1.mutate_remote_file("a1", b"remote".to_vec());
    client.sync_now(Some("personal".into())).await.unwrap();

    let conflicts = client.conflicts(Some("personal".into())).await.unwrap();
    assert_eq!(conflicts.len(), 1);
    client
        .resolve_conflict(
            Some("personal".into()),
            conflicts[0].id,
            ConflictResolution::KeepRemote,
        )
        .await
        .unwrap();
    assert!(client
        .conflicts(Some("personal".into()))
        .await
        .unwrap()
        .is_empty());

    assert!(client.transfers(None).await.unwrap().is_empty());

    cancel.cancel();
    task.await.unwrap();
}


#[tokio::test]
async fn set_cache_limits_persists_and_reload_config_updates_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let srv1 = MockGDriveServer::start().await;
    let srv2 = MockGDriveServer::start().await;
    srv1.seed_file("f1", &srv1.root_id(), "one.txt", b"1".to_vec(), true);
    srv2.seed_file("f2", &srv2.root_id(), "two.txt", b"2".to_vec(), true);

    let creds = Arc::new(MemoryCredentialStore::new());
    for acc in ["acc1", "acc2"] {
        creds
            .save_tokens(
                acc,
                &OAuthTokens {
                    access_token: "tok".into(),
                    refresh_token: "ref".into(),
                    expires_at: Utc::now().timestamp() + 3600,
                },
            )
            .await
            .unwrap();
    }

    let sock = dir.path().join("reload.sock");
    let cfg_path = dir.path().join("config.toml");
    let mut cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "1@example.com".into(),
            mount_point: dir.path().join("mnt1"),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
            api_base_url: srv1.base_url(),
            oauth_base_url: srv1.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();

    let controller = Arc::new(
        DaemonController::from_config_with_path(
            &cfg,
            Some(cfg_path.clone()),
            RetryPolicy::fast_for_tests(),
            Some(creds),
        )
        .unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let srv_cancel = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, srv_cancel).await.unwrap() });

    let client = IpcClient::new(sock);
    let mut events = client.subscribe_events().await.unwrap();

    // Persistent cache limits
    client.set_cache_limits(2 * 1024 * 1024, 1024 * 1024).await.unwrap();
    let reloaded_cfg = Config::load(&cfg_path).unwrap();
    assert_eq!(reloaded_cfg.cache_high_watermark_bytes, 2 * 1024 * 1024);
    assert_eq!(reloaded_cfg.cache_low_watermark_bytes, 1024 * 1024);

    // ReloadConfig adds acc2 live and emits AccountsChanged.
    cfg = reloaded_cfg;
    cfg.upsert_account(AccountConfig {
        id: "acc2".into(),
        email: "2@example.com".into(),
        mount_point: dir.path().join("mnt2"),
        oauth_client_id: "cid".into(),
        oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
        api_base_url: srv2.base_url(),
        oauth_base_url: srv2.base_url(),
        include_shared_drives: true,
        include_shared_with_me: true,
        read_only: false,
        use_file_keyring: false,
        confirm_deletions: true,
        backup_folders: Vec::new(),
    });
    cfg.save(&cfg_path).unwrap();
    client.reload_config().await.unwrap();
    assert_eq!(client.status(None).await.unwrap().len(), 2);

    let mut saw_accounts_changed = false;
    for _ in 0..8 {
        if let Ok(Some(ev)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv()).await
        {
            if matches!(ev, driveway_ipc::IpcEvent::AccountsChanged) {
                saw_accounts_changed = true;
                break;
            }
        }
    }
    assert!(saw_accounts_changed);

    // ReloadConfig removes acc1 live.
    cfg.accounts.retain(|a| a.id != "acc1");
    cfg.save(&cfg_path).unwrap();
    client.reload_config().await.unwrap();
    let remaining = client.status(None).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].account_id, "acc2");

    cancel.cancel();
    task.await.unwrap();
}


#[tokio::test]
async fn offline_files_ingested_before_mount_and_synced() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    let mnt = dir.path().join("mnt");
    std::fs::create_dir_all(mnt.join("SubFolder")).unwrap();
    std::fs::write(mnt.join("root-offline.txt"), b"added while stopped").unwrap();
    std::fs::write(mnt.join("SubFolder/nested.txt"), b"nested offline").unwrap();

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
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: dir.path().join("s.sock"),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: mnt.clone(),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    let controller =
        DaemonController::from_config(&cfg, RetryPolicy::fast_for_tests(), Some(creds)).unwrap();
    controller.initial_sync_all().await;

    let rt = controller.account("acc1").unwrap();
    let count = ingest_offline_mount_files(&rt).await.unwrap();
    assert_eq!(count, 2);
    // Mount dir must be empty so FUSE can mount cleanly.
    assert!(std::fs::read_dir(&mnt).unwrap().next().is_none());

    rt.engine.drain_uploads().await.unwrap();
    let root_file = srv.get_file_by_name(&srv.root_id(), "root-offline.txt").unwrap();
    assert_eq!(root_file.content, b"added while stopped");
    let sub_dir = srv.get_file_by_name(&srv.root_id(), "SubFolder").unwrap();
    let nested = srv.get_file_by_name(&sub_dir.id, "nested.txt").unwrap();
    assert_eq!(nested.content, b"nested offline");
}

#[tokio::test]
async fn move_mount_relocates_folder_and_persists_config() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    let old_mnt = dir.path().join("old-drive");
    let new_mnt = dir.path().join("new-drive");
    std::fs::create_dir_all(&old_mnt).unwrap();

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
    let sock = dir.path().join("mv.sock");
    let cfg_path = dir.path().join("config.toml");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: old_mnt.clone(),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();

    let controller = Arc::new(
        DaemonController::from_config_with_path(
            &cfg,
            Some(cfg_path.clone()),
            RetryPolicy::fast_for_tests(),
            Some(creds),
        )
        .unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let client = IpcClient::new(sock);
    let mut events = client.subscribe_events().await.unwrap();
    client
        .move_mount(Some("acc1".into()), new_mnt.to_string_lossy().into_owned())
        .await
        .unwrap();

    assert!(!old_mnt.exists());
    assert!(new_mnt.is_dir());
    let saved = Config::load(&cfg_path).unwrap();
    assert_eq!(saved.accounts[0].mount_point, new_mnt);
    assert_eq!(controller.account("acc1").unwrap().mount_point(), new_mnt);

    let mut saw_change = false;
    for _ in 0..8 {
        if let Ok(Some(ev)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv()).await
        {
            if matches!(ev, driveway_ipc::IpcEvent::AccountsChanged) {
                saw_change = true;
                break;
            }
        }
    }
    assert!(saw_change);

    cancel.cancel();
    task.await.unwrap();
}


#[tokio::test]
async fn delete_confirmation_can_restore_or_trash_remote() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    srv.seed_file("f_keep", &srv.root_id(), "keep.txt", b"stay".to_vec(), true);
    srv.seed_file("f_drop", &srv.root_id(), "drop.txt", b"gone".to_vec(), true);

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
    let sock = dir.path().join("del.sock");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    let controller = Arc::new(
        DaemonController::from_config(&cfg, RetryPolicy::fast_for_tests(), Some(creds)).unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let rt = controller.account("acc1").unwrap();
    let req = Request::default();
    rt.fs.unlink(req, ROOT_INODE, OsStr::new("keep.txt")).await.unwrap();
    rt.fs.unlink(req, ROOT_INODE, OsStr::new("drop.txt")).await.unwrap();
    rt.engine.drain_uploads().await.unwrap();

    // Neither file should be trashed remotely yet!
    assert!(srv.get_file_by_name(&srv.root_id(), "keep.txt").is_some());
    assert!(srv.get_file_by_name(&srv.root_id(), "drop.txt").is_some());

    let client = IpcClient::new(sock);
    let pending = client.pending_deletions(Some("acc1".into())).await.unwrap();
    assert_eq!(pending.len(), 2);

    let keep_del = pending.iter().find(|d| d.local_path == "/keep.txt").unwrap();
    let drop_del = pending.iter().find(|d| d.local_path == "/drop.txt").unwrap();

    client
        .resolve_deletion(Some("acc1".into()), keep_del.id, PendingDeletionAction::Restore)
        .await
        .unwrap();
    client
        .resolve_deletion(
            Some("acc1".into()),
            drop_del.id,
            PendingDeletionAction::ConfirmDelete,
        )
        .await
        .unwrap();

    rt.engine.drain_uploads().await.unwrap();
    assert!(rt.fs.lookup(req, ROOT_INODE, OsStr::new("keep.txt")).await.is_ok());
    assert!(srv.get_file_by_name(&srv.root_id(), "keep.txt").is_some());
    assert!(srv.get_file_by_name(&srv.root_id(), "drop.txt").is_none());
    assert!(client.pending_deletions(Some("acc1".into())).await.unwrap().is_empty());

    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn local_folder_backup_syncs_new_and_modified_files_without_touching_originals() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    let mnt = dir.path().join("mnt");
    std::fs::create_dir_all(&mnt).unwrap();

    let docs = dir.path().join("Documents");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.txt"), b"hello v1").unwrap();
    std::fs::write(docs.join("sub/b.txt"), b"nested backup").unwrap();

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

    let sock = dir.path().join("bk.sock");
    let cfg_path = dir.path().join("config.toml");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: mnt.clone(),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
        oauth_client_secret: None,
        oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();

    let controller = Arc::new(
        DaemonController::from_config_with_path(
            &cfg,
            Some(cfg_path.clone()),
            RetryPolicy::fast_for_tests(),
            Some(creds),
        )
        .unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let client = IpcClient::new(sock);

    // Reject a folder inside the mount point.
    let inside = mnt.join("inner");
    std::fs::create_dir_all(&inside).unwrap();
    assert!(client
        .add_backup(
            Some("acc1".into()),
            inside.to_string_lossy().into_owned(),
            None,
            false,
            None,
        )
        .await
        .is_err());

    let added = client
        .add_backup(
            Some("acc1".into()),
            docs.to_string_lossy().into_owned(),
            None,
            false,
            None,
        )
        .await
        .unwrap();
    assert!(added.remote_path.starts_with("/Backups/"));
    assert!(added.remote_path.ends_with("/Documents"));

    client.run_backups_now(Some("acc1".into())).await.unwrap();

    // Originals stay completely untouched on local disk.
    assert_eq!(std::fs::read(docs.join("a.txt")).unwrap(), b"hello v1");
    assert_eq!(std::fs::read(docs.join("sub/b.txt")).unwrap(), b"nested backup");

    let backups_root = srv.get_file_by_name(&srv.root_id(), "Backups").unwrap();
    let host_dir = srv
        .get_file_by_name(&backups_root.id, &driveway_core::sys::current_hostname())
        .unwrap();
    let docs_remote = srv.get_file_by_name(&host_dir.id, "Documents").unwrap();
    assert_eq!(
        srv.get_file_by_name(&docs_remote.id, "a.txt").unwrap().content,
        b"hello v1"
    );
    let sub_remote = srv.get_file_by_name(&docs_remote.id, "sub").unwrap();
    assert_eq!(
        srv.get_file_by_name(&sub_remote.id, "b.txt").unwrap().content,
        b"nested backup"
    );

    // Modify a.txt and add c.txt, then back up again.
    std::fs::write(docs.join("a.txt"), b"hello v2 updated").unwrap();
    std::fs::write(docs.join("c.txt"), b"brand new").unwrap();
    // Ignored temp file must not be uploaded.
    std::fs::write(docs.join("ignored.tmp"), b"skip me").unwrap();
    client.run_backups_now(Some("acc1".into())).await.unwrap();
    assert_eq!(
        srv.get_file_by_name(&docs_remote.id, "a.txt").unwrap().content,
        b"hello v2 updated"
    );
    assert_eq!(
        srv.get_file_by_name(&docs_remote.id, "c.txt").unwrap().content,
        b"brand new"
    );
    assert!(srv.get_file_by_name(&docs_remote.id, "ignored.tmp").is_none());

    // Update backup excludes/mirror flag and verify persistence + global search + web preview links.
    let updated_bk = client
        .update_backup(
            Some("acc1".into()),
            added.id.clone(),
            None,
            Some(true),
            Some(vec!["*.tmp".into(), "*.bak".into()]),
        )
        .await
        .unwrap();
    assert!(updated_bk.mirror_deletions);
    assert_eq!(updated_bk.excludes, vec!["*.tmp", "*.bak"]);

    let hits = client
        .search(Some("acc1".into()), "hello".into(), Some(10))
        .await
        .unwrap();
    assert!(hits.is_empty());
    let hits = client
        .search(Some("acc1".into()), "a.txt".into(), Some(10))
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0]
        .web_view_link
        .as_deref()
        .is_some_and(|u| u.contains("drive.google.com")));

    client
        .update_account_settings(
            Some("acc1".into()),
            Some(false),
            Some(true),
            Some(false),
            Some(30),
            Some(512),
            Some(1024),
        )
        .await
        .unwrap();
    let st = client.status(Some("acc1".into())).await.unwrap();
    assert!(!st[0].confirm_deletions);
    assert_eq!(st[0].poll_interval_secs, 30);
    assert_eq!(st[0].max_upload_kbps, 512);
    assert_eq!(st[0].max_download_kbps, 1024);

    // Removing the backup updates config.toml and leaves cloud files intact.
    client
        .remove_backup(Some("acc1".into()), added.id.clone())
        .await
        .unwrap();
    let saved = Config::load(&cfg_path).unwrap();
    assert!(saved.accounts[0].backup_folders.is_empty());
    assert!(srv.get_file_by_name(&docs_remote.id, "a.txt").is_some());

    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn move_cache_relocates_chunks_and_rewrites_staging_paths() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    srv.seed_file("doc", &srv.root_id(), "hello.bin", vec![9u8; 2048], true);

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

    let old_cache = dir.path().join("old-cache");
    let new_cache = dir.path().join("new-cache");
    let cfg_path = dir.path().join("config.toml");
    let sock = dir.path().join("d.sock");
    let cfg = Config {
        cache_dir: old_cache.clone(),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 512,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 2,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
            oauth_client_secret: None,
            oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();

    let controller = Arc::new(
        DaemonController::from_config_with_path(
            &cfg,
            Some(cfg_path.clone()),
            RetryPolicy::fast_for_tests(),
            Some(creds),
        )
        .unwrap(),
    );
    controller.initial_sync_all().await;

    let rt = controller.account("acc1").unwrap();
    let node = rt.store.resolve_path("/hello.bin").unwrap().unwrap();
    let before = rt.cache.read_at(node.inode, 0, 512).await.unwrap();
    let old_staging = rt.cache.dirty_staging_path(node.inode, node.generation);
    rt.store
        .insert_conflict(
            node.inode,
            "doc",
            "/hello.bin",
            Some("l"),
            Some("r"),
            Some("v1"),
            Some("v2"),
            &old_staging.to_string_lossy(),
        )
        .unwrap();
    let reqs_before = srv.recorded_requests().len();

    let server = IpcServer::new(sock.clone(), controller.clone());
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let client = IpcClient::new(sock);
    client
        .move_cache(new_cache.to_string_lossy().into_owned())
        .await
        .unwrap();

    let info = client.config_info().await.unwrap();
    assert_eq!(info.cache_dir, new_cache.to_string_lossy());
    assert_eq!(Config::load(&cfg_path).unwrap().cache_dir, new_cache);

    let conflicts = rt.store.list_open_conflicts().unwrap();
    assert!(conflicts[0]
        .staging_path
        .starts_with(&new_cache.to_string_lossy().into_owned()));

    // Cached chunk still readable from the new directory with zero extra network calls.
    let after = rt.cache.read_at(node.inode, 0, 512).await.unwrap();
    assert_eq!(after, before);
    assert_eq!(srv.recorded_requests().len(), reqs_before);

    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn read_only_config_blocks_mutations_and_exposes_config_info() {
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

    let cfg_path = dir.path().join("config.toml");
    let sock = dir.path().join("d.sock");
    let backup_dir = dir.path().join("bk");
    std::fs::create_dir_all(&backup_dir).unwrap();
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 512,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 2,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: Some("dark".into()),
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
            oauth_client_secret: None,
            oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o444)).unwrap();
    }

    let controller = Arc::new(
        DaemonController::from_config_with_path(
            &cfg,
            Some(cfg_path.clone()),
            RetryPolicy::fast_for_tests(),
            Some(creds),
        )
        .unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller);
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let client = IpcClient::new(sock);
    let info = client.config_info().await.unwrap();
    assert!(info.read_only);
    assert_eq!(info.managed_theme.as_deref(), Some("dark"));

    let e1 = client.set_cache_limits(2048, 1024).await.unwrap_err().to_string();
    assert!(e1.contains("read-only"));
    let e2 = client
        .move_mount(Some("acc1".into()), dir.path().join("mnt2").to_string_lossy().into_owned())
        .await
        .unwrap_err()
        .to_string();
    assert!(e2.contains("read-only"));
    let e3 = client
        .move_cache(dir.path().join("cache2").to_string_lossy().into_owned())
        .await
        .unwrap_err()
        .to_string();
    assert!(e3.contains("read-only"));
    let e4 = client
        .update_account_settings(Some("acc1".into()), Some(false), None, None, None, None, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e4.contains("read-only"));
    let e5 = client
        .add_backup(
            Some("acc1".into()),
            backup_dir.to_string_lossy().into_owned(),
            None,
            false,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e5.contains("read-only"));

    // Runtime actions still succeed on a read-only config.
    client.sync_now(Some("acc1".into())).await.unwrap();
    client.cache_prune(Some("acc1".into()), Some(0)).await.unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o644));
    }
    cancel.cancel();
    task.await.unwrap();
}
