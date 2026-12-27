use std::sync::Arc;

use chrono::Utc;
use drivevfs_core::config::{AccountConfig, Config};
use drivevfs_core::credentials::{CredentialStore, MemoryCredentialStore};
use drivevfs_core::model::{ConflictResolution, OAuthTokens, ROOT_INODE};
use drivevfs_daemon::DaemonController;
use drivevfs_ipc::{IpcClient, IpcServer};
use drivevfs_mock_gdrive::MockGDriveServer;
use drivevfs_gdrive::RetryPolicy;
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

    let sock = dir.path().join("drivevfsd.sock");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 1024,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        cache_high_watermark_bytes: 1024 * 100,
        cache_low_watermark_bytes: 1024 * 50,
        accounts: vec![
            AccountConfig {
                id: "personal".into(),
                email: "p@example.com".into(),
                mount_point: dir.path().join("mnt-personal"),
                oauth_client_id: "cid".into(),
                oauth_client_secret: None,
                api_base_url: srv1.base_url(),
                oauth_base_url: srv1.base_url(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: false,
            },
            AccountConfig {
                id: "work".into(),
                email: "w@example.com".into(),
                mount_point: dir.path().join("mnt-work"),
                oauth_client_id: "cid".into(),
                oauth_client_secret: None,
                api_base_url: srv2.base_url(),
                oauth_base_url: srv2.base_url(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: false,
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
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "1@example.com".into(),
            mount_point: dir.path().join("mnt1"),
            oauth_client_id: "cid".into(),
            oauth_client_secret: None,
            api_base_url: srv1.base_url(),
            oauth_base_url: srv1.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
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
        oauth_client_secret: None,
        api_base_url: srv2.base_url(),
        oauth_base_url: srv2.base_url(),
        include_shared_drives: true,
        include_shared_with_me: true,
        read_only: false,
        use_file_keyring: false,
    });
    cfg.save(&cfg_path).unwrap();
    client.reload_config().await.unwrap();
    assert_eq!(client.status(None).await.unwrap().len(), 2);

    let mut saw_accounts_changed = false;
    for _ in 0..8 {
        if let Ok(Some(ev)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), events.recv()).await
        {
            if matches!(ev, drivevfs_ipc::IpcEvent::AccountsChanged) {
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
