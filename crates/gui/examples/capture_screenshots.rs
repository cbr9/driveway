use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use driveway_core::model::{
    ConflictRecord, ConflictStatus, LocalState, NodeKind, PendingDeletionRecord,
    PendingDeletionStatus, TransferDirection, TransferState, TransferStatus,
};
use driveway_gui::gnome::{capture_screenshots, ScreenshotSpec};
use driveway_gui::state::{Tab, ThemePreference};
use driveway_ipc::{
    AccountStatus, BackupFolderStatus, CacheStatsReport, ConfigInfo, DaemonService, IpcEvent,
    IpcRequest, IpcResponse, IpcServer, NodeSummary,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct DemoDaemon {
    tx: broadcast::Sender<IpcEvent>,
    conflict_staging_path: String,
}

#[async_trait]
impl DaemonService for DemoDaemon {
    async fn handle_request(&self, req: IpcRequest) -> IpcResponse {
        let now = Utc::now().timestamp();
        let make_demo_entries = |now: i64| -> Vec<NodeSummary> {
            vec![
                NodeSummary {
                    inode: 101,
                    name: "Projects".into(),
                    path: "/Projects".into(),
                    kind: NodeKind::Folder,
                    size: 0,
                    local_state: LocalState::Pinned,
                    pinned: true,
                    dirty: false,
                    read_only: false,
                    web_view_link: Some("https://drive.google.com/drive/folders/fld-projects".into()),
                    mtime: now - 3600,
                    remote_id: "fld-projects".into(),
                    md5: None,
                    revision_id: None,
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 102,
                    name: "Design Assets".into(),
                    path: "/Design Assets".into(),
                    kind: NodeKind::Folder,
                    size: 0,
                    local_state: LocalState::Cached,
                    pinned: false,
                    dirty: false,
                    read_only: false,
                    web_view_link: Some("https://drive.google.com/drive/folders/fld-design".into()),
                    mtime: now - 7200,
                    remote_id: "fld-design".into(),
                    md5: None,
                    revision_id: None,
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 3,
                    name: "Shared Drives".into(),
                    path: "/Shared Drives".into(),
                    kind: NodeKind::VirtualFolder,
                    size: 0,
                    local_state: LocalState::CloudOnly,
                    pinned: false,
                    dirty: false,
                    read_only: true,
                    web_view_link: Some("https://drive.google.com/drive/shared-drives".into()),
                    mtime: now,
                    remote_id: "__shared_drives__".into(),
                    md5: None,
                    revision_id: None,
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 2,
                    name: "Shared with Me".into(),
                    path: "/Shared with Me".into(),
                    kind: NodeKind::VirtualFolder,
                    size: 0,
                    local_state: LocalState::CloudOnly,
                    pinned: false,
                    dirty: false,
                    read_only: true,
                    web_view_link: Some("https://drive.google.com/drive/shared-with-me".into()),
                    mtime: now,
                    remote_id: "__shared_with_me__".into(),
                    md5: None,
                    revision_id: None,
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 103,
                    name: "Q4 Product Roadmap.desktop".into(),
                    path: "/Q4 Product Roadmap.desktop".into(),
                    kind: NodeKind::GoogleDocStub,
                    size: 245,
                    local_state: LocalState::CloudOnly,
                    pinned: false,
                    dirty: false,
                    read_only: true,
                    web_view_link: Some("https://docs.google.com/document/d/roadmap-q4".into()),
                    mtime: now - 900,
                    remote_id: "roadmap-q4".into(),
                    md5: None,
                    revision_id: Some("rev-12".into()),
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 104,
                    name: "Architecture Spec.pdf".into(),
                    path: "/Architecture Spec.pdf".into(),
                    kind: NodeKind::File,
                    size: (4.8 * 1024.0 * 1024.0) as u64,
                    local_state: LocalState::Pinned,
                    pinned: true,
                    dirty: false,
                    read_only: false,
                    web_view_link: Some("https://drive.google.com/file/d/arch-spec/view".into()),
                    mtime: now - 5400,
                    remote_id: "arch-spec".into(),
                    md5: Some("4f9a8c12e7b03d55".into()),
                    revision_id: Some("rev-9".into()),
                    cached_bytes: (4.8 * 1024.0 * 1024.0) as u64,
                },
                NodeSummary {
                    inode: 105,
                    name: "Budget 2026.xlsx".into(),
                    path: "/Budget 2026.xlsx".into(),
                    kind: NodeKind::File,
                    size: (1.2 * 1024.0 * 1024.0) as u64,
                    local_state: LocalState::Dirty,
                    pinned: false,
                    dirty: true,
                    read_only: false,
                    web_view_link: Some("https://drive.google.com/file/d/budget-2026/view".into()),
                    mtime: now - 120,
                    remote_id: "budget-2026".into(),
                    md5: Some("a1b2c3d4e5f60718".into()),
                    revision_id: Some("rev-21".into()),
                    cached_bytes: (1.2 * 1024.0 * 1024.0) as u64,
                },
                NodeSummary {
                    inode: 106,
                    name: "Demo Recording.mp4".into(),
                    path: "/Demo Recording.mp4".into(),
                    kind: NodeKind::File,
                    size: (142.3 * 1024.0 * 1024.0) as u64,
                    local_state: LocalState::CloudOnly,
                    pinned: false,
                    dirty: false,
                    read_only: false,
                    web_view_link: Some("https://drive.google.com/file/d/demo-recording/view".into()),
                    mtime: now - 86400,
                    remote_id: "demo-recording".into(),
                    md5: Some("9988776655443322".into()),
                    revision_id: Some("rev-3".into()),
                    cached_bytes: 0,
                },
                NodeSummary {
                    inode: 107,
                    name: "Quickstart Guide".into(),
                    path: "/Quickstart Guide".into(),
                    kind: NodeKind::Shortcut,
                    size: 64,
                    local_state: LocalState::CloudOnly,
                    pinned: false,
                    dirty: false,
                    read_only: true,
                    web_view_link: Some("https://drive.google.com/open?id=quickstart-1".into()),
                    mtime: now - 1800,
                    remote_id: "quickstart-1".into(),
                    md5: None,
                    revision_id: None,
                    cached_bytes: 0,
                },
            ]
        };

        match req {
            IpcRequest::Ping => IpcResponse::Pong,
            IpcRequest::SubscribeEvents => IpcResponse::Subscribed,
            IpcRequest::Status { .. } => IpcResponse::Status {
                accounts: vec![
                    AccountStatus {
                        account_id: "personal".into(),
                        email: "alex@example.com".into(),
                        mount_point: "/home/alex/GoogleDrive".into(),
                        online: true,
                        paused: false,
                        syncing: true,
                        auth_required: false,
                        last_sync_at: Some(now - 12),
                        last_error: None,
                        quota_limit: Some(200 * 1024 * 1024 * 1024),
                        quota_usage: (84.6 * 1024.0 * 1024.0 * 1024.0) as u64,
                        pending_uploads: 1,
                        open_conflicts: 1,
                        pending_deletions: 2,
                        cached_bytes: (2.4 * 1024.0 * 1024.0 * 1024.0) as u64,
                        confirm_deletions: true,
                        include_shared_drives: true,
                        include_shared_with_me: true,
                        poll_interval_secs: 15,
                        max_upload_kbps: 0,
                        max_download_kbps: 0,
                    },
                    AccountStatus {
                        account_id: "work".into(),
                        email: "alex@acme.dev".into(),
                        mount_point: "/home/alex/GoogleDrive-Work".into(),
                        online: true,
                        paused: false,
                        syncing: false,
                        auth_required: false,
                        last_sync_at: Some(now - 45),
                        last_error: None,
                        quota_limit: Some(1024 * 1024 * 1024 * 1024),
                        quota_usage: (312.4 * 1024.0 * 1024.0 * 1024.0) as u64,
                        pending_uploads: 0,
                        open_conflicts: 0,
                        pending_deletions: 0,
                        cached_bytes: (5.8 * 1024.0 * 1024.0 * 1024.0) as u64,
                        confirm_deletions: true,
                        include_shared_drives: true,
                        include_shared_with_me: true,
                        poll_interval_secs: 15,
                        max_upload_kbps: 0,
                        max_download_kbps: 0,
                    },
                ],
            },
            IpcRequest::ListDir { .. } => IpcResponse::DirListing {
                entries: make_demo_entries(now),
            },
            IpcRequest::Search { query, .. } => {
                let needle = query.to_ascii_lowercase();
                let entries = make_demo_entries(now)
                    .into_iter()
                    .filter(|e| e.name.to_ascii_lowercase().contains(&needle))
                    .collect();
                IpcResponse::DirListing { entries }
            }
            IpcRequest::ListBackups { .. } => IpcResponse::Backups {
                backups: vec![
                    BackupFolderStatus {
                        id: "documents".into(),
                        account_id: "personal".into(),
                        local_path: "/home/alex/Documents".into(),
                        remote_path: "/Backups/thinkpad/Documents".into(),
                        enabled: true,
                        mirror_deletions: false,
                        tracked_files: 142,
                        last_scan_at: Some(now - 65),
                        last_error: None,
                        excludes: vec!["target/".into(), "node_modules/".into(), "*.tmp".into()],
                    },
                    BackupFolderStatus {
                        id: "camera".into(),
                        account_id: "personal".into(),
                        local_path: "/home/alex/Pictures/Camera".into(),
                        remote_path: "/Backups/thinkpad/Camera".into(),
                        enabled: true,
                        mirror_deletions: false,
                        tracked_files: 384,
                        last_scan_at: Some(now - 180),
                        last_error: None,
                        excludes: vec!["*.tmp".into(), ".DS_Store".into()],
                    },
                ],
            },
            IpcRequest::Transfers { .. } => IpcResponse::Transfers {
                transfers: vec![
                    TransferStatus {
                        id: "tx-1".into(),
                        account_id: "personal".into(),
                        inode: 105,
                        path: "/Budget 2026.xlsx".into(),
                        direction: TransferDirection::Upload,
                        state: TransferState::Active,
                        bytes_done: 780 * 1024,
                        bytes_total: (1.2 * 1024.0 * 1024.0) as u64,
                        attempts: 1,
                        error: None,
                        updated_at: now - 1,
                    },
                    TransferStatus {
                        id: "tx-2".into(),
                        account_id: "personal".into(),
                        inode: 108,
                        path: "/Design Assets/Hero Mockup.fig".into(),
                        direction: TransferDirection::Download,
                        state: TransferState::Active,
                        bytes_done: (14.2 * 1024.0 * 1024.0) as u64,
                        bytes_total: 24 * 1024 * 1024,
                        attempts: 1,
                        error: None,
                        updated_at: now,
                    },
                ],
            },
            IpcRequest::Conflicts { .. } => IpcResponse::Conflicts {
                conflicts: vec![ConflictRecord {
                    id: 1,
                    inode: 109,
                    remote_id: "1aBcDeFgHiJkLmNoP".into(),
                    local_path: "/Projects/launch-plan.md".into(),
                    local_md5: Some("9f8e7d6c5b4a3210".into()),
                    remote_md5: Some("12ab34cd56ef7890".into()),
                    base_revision_id: Some("rev-42".into()),
                    remote_revision_id: Some("rev-43".into()),
                    staging_path: self.conflict_staging_path.clone(),
                    status: ConflictStatus::Open,
                    detected_at: now - 240,
                }],
            },
            IpcRequest::PendingDeletions { .. } => IpcResponse::PendingDeletions {
                deletions: vec![
                    PendingDeletionRecord {
                        id: 1,
                        inode: 110,
                        remote_id: "r-del-1".into(),
                        local_path: "/Projects/legacy-notes.md".into(),
                        kind: NodeKind::File,
                        size: 49_356,
                        status: PendingDeletionStatus::Pending,
                        detected_at: now - 120,
                    },
                    PendingDeletionRecord {
                        id: 2,
                        inode: 111,
                        remote_id: "r-del-2".into(),
                        local_path: "/Archive/Old Mockups".into(),
                        kind: NodeKind::Folder,
                        size: 0,
                        status: PendingDeletionStatus::Pending,
                        detected_at: now - 300,
                    },
                ],
            },
            IpcRequest::CacheStats { .. } => IpcResponse::CacheStats {
                stats: vec![CacheStatsReport {
                    account_id: "personal".into(),
                    total_bytes: (2.4 * 1024.0 * 1024.0 * 1024.0) as u64,
                    chunk_count: 4915,
                    pinned_bytes: (1.1 * 1024.0 * 1024.0 * 1024.0) as u64,
                    dirty_bytes: (1.2 * 1024.0 * 1024.0) as u64,
                    evictable_bytes: (1.3 * 1024.0 * 1024.0 * 1024.0) as u64,
                    high_watermark_bytes: 5120 * 1024 * 1024,
                    low_watermark_bytes: 4096 * 1024 * 1024,
                }],
            },
            IpcRequest::ConfigInfo => IpcResponse::ConfigInfo(ConfigInfo {
                config_path: "/home/alex/.config/driveway/config.toml".into(),
                resolved_path: None,
                read_only: false,
                nix_managed: false,
                reason: None,
                cache_dir: "/home/alex/.cache/driveway".into(),
                data_dir: "/home/alex/.local/share/driveway".into(),
                managed_theme: None,
            }),
            _ => IpcResponse::Ok,
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent> {
        self.tx.subscribe()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("demo.sock");
    let out_dir = PathBuf::from("docs/screenshots");
    std::fs::create_dir_all(&out_dir)?;

    let conflict_file = dir.path().join("launch-plan-local.md");
    std::fs::write(
        &conflict_file,
        "# Q4 Launch Plan\n\n- Ship sequential read-ahead prefetching for large media files\n- Roll out native GTK4 / libadwaita desktop app for GNOME, niri & Linux DEs\n- Verify live IPC push updates and background pin hydration\n",
    )?;

    let (tx, _) = broadcast::channel(16);
    let server = IpcServer::new(
        sock.clone(),
        Arc::new(DemoDaemon {
            tx,
            conflict_staging_path: conflict_file.to_string_lossy().into_owned(),
        }),
    );
    let rt = tokio::runtime::Runtime::new()?;
    let listener = {
        let _guard = rt.enter();
        server.bind()?
    };
    let cancel = CancellationToken::new();
    let srv_cancel = cancel.clone();

    let srv_handle = rt.spawn(async move {
        let _ = server.serve_listener(listener, srv_cancel).await;
    });

    let specs = vec![
        ScreenshotSpec {
            tab: Tab::Files,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("files-dark.png"),
        },
        ScreenshotSpec {
            tab: Tab::Files,
            theme: ThemePreference::Light,
            output_path: out_dir.join("files-light.png"),
        },
        ScreenshotSpec {
            tab: Tab::Backups,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("backups-dark.png"),
        },
        ScreenshotSpec {
            tab: Tab::Activity,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("activity-dark.png"),
        },
        ScreenshotSpec {
            tab: Tab::Conflicts,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("conflicts-dark.png"),
        },
        ScreenshotSpec {
            tab: Tab::Deletions,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("deletions-dark.png"),
        },
        ScreenshotSpec {
            tab: Tab::Settings,
            theme: ThemePreference::Dark,
            output_path: out_dir.join("settings-dark.png"),
        },
    ];

    let result = capture_screenshots(sock, specs);
    cancel.cancel();
    let _ = rt.block_on(srv_handle);
    result
}
