use std::sync::Arc;

use async_trait::async_trait;
use driveway_ipc::{
    AccountStatus, DaemonService, IpcClient, IpcEvent, IpcRequest, IpcResponse, IpcServer,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct FakeDaemon {
    tx: broadcast::Sender<IpcEvent>,
}

#[async_trait]
impl DaemonService for FakeDaemon {
    async fn handle_request(&self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Ping => IpcResponse::Pong,
            IpcRequest::Status { .. } => IpcResponse::Status {
                accounts: vec![AccountStatus {
                    account_id: "personal".into(),
                    email: "u@example.com".into(),
                    mount_point: "/tmp/mnt".into(),
                    online: true,
                    paused: false,
                    syncing: false,
                    auth_required: false,
                    last_sync_at: Some(42),
                    last_error: None,
                    quota_limit: Some(1000),
                    quota_usage: 250,
                    pending_uploads: 0,
                    open_conflicts: 0,
                    pending_deletions: 0,
                    cached_bytes: 128,
                    confirm_deletions: true,
                    include_shared_drives: true,
                    include_shared_with_me: true,
                    poll_interval_secs: 15,
                    max_upload_kbps: 0,
                    max_download_kbps: 0,
                }],
            },
            IpcRequest::SetPaused { account_id, paused } => {
                let _ = self.tx.send(IpcEvent::StatusChanged {
                    account_id: account_id.unwrap_or_else(|| "personal".into()),
                    online: true,
                    paused,
                    syncing: false,
                    auth_required: false,
                });
                IpcResponse::Ok
            }
            IpcRequest::ConfigInfo => IpcResponse::ConfigInfo(driveway_ipc::ConfigInfo {
                config_path: "/nix/store/abc-config.toml".into(),
                resolved_path: Some("/nix/store/abc-config.toml".into()),
                read_only: true,
                nix_managed: true,
                reason: Some("Managed declaratively via Nix store (/nix/store)".into()),
                cache_dir: "/home/u/.cache/driveway".into(),
                data_dir: "/home/u/.local/share/driveway".into(),
                managed_theme: Some("dark".into()),
            }),
            _ => IpcResponse::Ok,
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent> {
        self.tx.subscribe()
    }
}

#[tokio::test]
async fn unix_socket_roundtrip_and_event_stream() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("test.sock");
    let (tx, _) = broadcast::channel(16);
    let server = IpcServer::new(sock.clone(), Arc::new(FakeDaemon { tx }));
    let listener = server.bind().unwrap();

    let cancel = CancellationToken::new();
    let srv_cancel = cancel.clone();
    let srv_task = tokio::spawn(async move {
        server.serve_listener(listener, srv_cancel).await.unwrap();
    });

    let client = IpcClient::new(sock.clone());
    client.ping().await.unwrap();
    let status = client.status(None).await.unwrap();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].email, "u@example.com");

    let mut events = client.subscribe_events().await.unwrap();
    client.set_paused(Some("personal".into()), true).await.unwrap();
    let ev = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, IpcEvent::StatusChanged { paused: true, .. }));

    let info = client.config_info().await.unwrap();
    assert!(info.read_only && info.nix_managed);
    assert_eq!(info.managed_theme.as_deref(), Some("dark"));
    client.move_cache("/tmp/new-cache".into()).await.unwrap();

    cancel.cancel();
    srv_task.await.unwrap();
    assert!(!sock.exists());
}

#[test]
fn wire_format_contract_matches_external_clients() {
    use driveway_core::model::{
        ConflictRecord, ConflictResolution, ConflictStatus, LocalState, NodeKind,
    };
    use driveway_ipc::{NodeSummary, PruneResult};
    use serde_json::Value;

    let reqs: Vec<(IpcRequest, &str, Vec<&str>)> = vec![
        (
            IpcRequest::ListDir {
                account_id: Some("personal".into()),
                path: "/Docs".into(),
            },
            "list_dir",
            vec!["account_id", "path"],
        ),
        (
            IpcRequest::Pin {
                account_id: None,
                path: "/Docs".into(),
                recursive: true,
            },
            "pin",
            vec!["account_id", "path", "recursive"],
        ),
        (
            IpcRequest::ResolveConflict {
                account_id: Some("personal".into()),
                conflict_id: 7,
                resolution: ConflictResolution::KeepBoth,
            },
            "resolve_conflict",
            vec!["account_id", "conflict_id", "resolution"],
        ),
        (
            IpcRequest::CachePrune {
                account_id: None,
                target_bytes: Some(4096),
            },
            "cache_prune",
            vec!["account_id", "target_bytes"],
        ),
        (
            IpcRequest::SetCacheLimits {
                high_watermark_bytes: 1024 * 1024,
                low_watermark_bytes: 512 * 1024,
            },
            "set_cache_limits",
            vec!["high_watermark_bytes", "low_watermark_bytes"],
        ),
        (
            IpcRequest::SetPaused {
                account_id: None,
                paused: true,
            },
            "set_paused",
            vec!["account_id", "paused"],
        ),
        (
            IpcRequest::SyncNow { account_id: None },
            "sync_now",
            vec!["account_id"],
        ),
        (IpcRequest::ReloadConfig, "reload_config", vec![]),
        (
            IpcRequest::MoveMount {
                account_id: Some("personal".into()),
                new_mount_point: "/home/u/Drive".into(),
            },
            "move_mount",
            vec!["account_id", "new_mount_point"],
        ),
        (
            IpcRequest::PendingDeletions { account_id: None },
            "pending_deletions",
            vec!["account_id"],
        ),
        (
            IpcRequest::ResolveDeletion {
                account_id: None,
                deletion_id: 5,
                action: driveway_core::model::PendingDeletionAction::Restore,
            },
            "resolve_deletion",
            vec!["account_id", "deletion_id", "action"],
        ),
        (
            IpcRequest::ListBackups { account_id: None },
            "list_backups",
            vec!["account_id"],
        ),
        (
            IpcRequest::AddBackup {
                account_id: Some("personal".into()),
                local_path: "/home/u/Documents".into(),
                remote_path: Some("/Backups/host/Documents".into()),
                mirror_deletions: false,
                excludes: Some(vec!["*.tmp".into()]),
            },
            "add_backup",
            vec!["account_id", "local_path", "remote_path", "mirror_deletions", "excludes"],
        ),
        (
            IpcRequest::UpdateBackup {
                account_id: Some("personal".into()),
                backup_id: "documents".into(),
                remote_path: Some("/Backups/new".into()),
                mirror_deletions: Some(true),
                excludes: Some(vec!["target/".into()]),
            },
            "update_backup",
            vec!["account_id", "backup_id", "remote_path", "mirror_deletions", "excludes"],
        ),
        (
            IpcRequest::Search {
                account_id: None,
                query: "budget".into(),
                limit: Some(50),
            },
            "search",
            vec!["account_id", "query", "limit"],
        ),
        (
            IpcRequest::UpdateAccountSettings {
                account_id: Some("personal".into()),
                confirm_deletions: Some(false),
                include_shared_drives: Some(true),
                include_shared_with_me: Some(true),
                poll_interval_secs: Some(30),
                max_upload_kbps: Some(512),
                max_download_kbps: Some(1024),
            },
            "update_account_settings",
            vec!["account_id", "confirm_deletions", "poll_interval_secs", "max_upload_kbps"],
        ),
        (
            IpcRequest::RemoveBackup {
                account_id: None,
                backup_id: "documents".into(),
            },
            "remove_backup",
            vec!["account_id", "backup_id"],
        ),
        (
            IpcRequest::SetBackupEnabled {
                account_id: None,
                backup_id: "documents".into(),
                enabled: false,
            },
            "set_backup_enabled",
            vec!["account_id", "backup_id", "enabled"],
        ),
        (
            IpcRequest::RunBackupsNow { account_id: None },
            "run_backups_now",
            vec!["account_id"],
        ),
    ];

    for (req, expected_op, expected_keys) in reqs {
        let v: Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["op"].as_str(), Some(expected_op));
        for k in expected_keys {
            assert!(v.get(k).is_some(), "missing key {k} in {v}");
        }
    }

    let resolve_val: Value = serde_json::to_value(IpcRequest::ResolveConflict {
        account_id: None,
        conflict_id: 1,
        resolution: ConflictResolution::KeepBoth,
    })
    .unwrap();
    assert_eq!(resolve_val["resolution"].as_str(), Some("keep_both"));

    let dir_val: Value = serde_json::to_value(IpcResponse::DirListing {
        entries: vec![NodeSummary {
            inode: 101,
            name: "Plan.desktop".into(),
            path: "/Plan.desktop".into(),
            kind: NodeKind::GoogleDocStub,
            size: 120,
            local_state: LocalState::CloudOnly,
            pinned: false,
            dirty: false,
            read_only: true,
            web_view_link: Some("https://docs.google.com/document/d/plan".into()),
            mtime: 1_700_000_000,
            remote_id: "plan".into(),
            md5: None,
            revision_id: Some("rev-1".into()),
            cached_bytes: 0,
        }],
    })
    .unwrap();
    // Backwards compatibility: older payloads omit web_view_link and mtime.
    let legacy_summary: NodeSummary = serde_json::from_value(serde_json::json!({
        "inode": 1,
        "name": "legacy.txt",
        "path": "/legacy.txt",
        "kind": "file",
        "size": 10,
        "local_state": "cloud_only",
        "pinned": false,
        "dirty": false,
        "read_only": false
    }))
    .unwrap();
    assert_eq!(legacy_summary.web_view_link, None);
    assert_eq!(legacy_summary.mtime, 0);
    assert_eq!(dir_val["kind"].as_str(), Some("dir_listing"));
    assert_eq!(
        dir_val["entries"][0]["kind"].as_str(),
        Some("google_doc_stub")
    );
    assert_eq!(
        dir_val["entries"][0]["local_state"].as_str(),
        Some("cloud_only")
    );

    let pruned_val: Value = serde_json::to_value(IpcResponse::Pruned(PruneResult {
        freed_bytes: 8192,
        removed_chunks: 4,
    }))
    .unwrap();
    assert_eq!(pruned_val["kind"].as_str(), Some("pruned"));
    assert_eq!(pruned_val["freed_bytes"].as_u64(), Some(8192));
    assert_eq!(pruned_val["removed_chunks"].as_u64(), Some(4));

    let conflicts_val: Value = serde_json::to_value(IpcResponse::Conflicts {
        conflicts: vec![ConflictRecord {
            id: 3,
            inode: 102,
            remote_id: "rem1".into(),
            local_path: "/doc.txt".into(),
            local_md5: Some("aaa".into()),
            remote_md5: Some("bbb".into()),
            base_revision_id: Some("rev1".into()),
            remote_revision_id: Some("rev2".into()),
            staging_path: "/tmp/s".into(),
            status: ConflictStatus::Open,
            detected_at: 1000,
        }],
    })
    .unwrap();
    assert_eq!(conflicts_val["kind"].as_str(), Some("conflicts"));
    assert_eq!(conflicts_val["conflicts"][0]["status"].as_str(), Some("open"));

    let err_val: Value = serde_json::to_value(IpcResponse::Error {
        message: "boom".into(),
    })
    .unwrap();
    assert_eq!(err_val["kind"].as_str(), Some("error"));
    assert_eq!(err_val["message"].as_str(), Some("boom"));

    let backup_val: Value = serde_json::to_value(IpcResponse::BackupAdded {
        backup: driveway_ipc::BackupFolderStatus {
            id: "docs".into(),
            account_id: "personal".into(),
            local_path: "/home/u/Docs".into(),
            remote_path: "/Backups/host/Docs".into(),
            enabled: true,
            mirror_deletions: false,
            tracked_files: 12,
            last_scan_at: Some(100),
            last_error: None,
            excludes: vec!["target/".into()],
        },
    })
    .unwrap();
    assert_eq!(backup_val["kind"].as_str(), Some("backup_added"));
    assert_eq!(backup_val["backup"]["id"].as_str(), Some("docs"));

    let move_cache_val: Value = serde_json::to_value(IpcRequest::MoveCache {
        new_cache_dir: "/mnt/data/driveway-cache".into(),
    })
    .unwrap();
    assert_eq!(move_cache_val["op"].as_str(), Some("move_cache"));
    assert_eq!(
        move_cache_val["new_cache_dir"].as_str(),
        Some("/mnt/data/driveway-cache")
    );
    let cfg_req_val: Value = serde_json::to_value(IpcRequest::ConfigInfo).unwrap();
    assert_eq!(cfg_req_val["op"].as_str(), Some("config_info"));
}
