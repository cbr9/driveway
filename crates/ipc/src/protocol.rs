use serde::{Deserialize, Serialize};

use driveway_core::model::{
    ConflictRecord, ConflictResolution, ConflictStatus, LocalState, NodeKind,
    PendingDeletionAction, PendingDeletionRecord, TransferStatus,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatus {
    pub account_id: String,
    pub email: String,
    pub mount_point: String,
    pub online: bool,
    pub paused: bool,
    pub syncing: bool,
    #[serde(default)]
    pub auth_required: bool,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
    pub quota_limit: Option<u64>,
    pub quota_usage: u64,
    pub pending_uploads: usize,
    pub open_conflicts: usize,
    #[serde(default)]
    pub pending_deletions: usize,
    pub cached_bytes: u64,
    #[serde(default = "default_true")]
    pub confirm_deletions: bool,
    #[serde(default = "default_true")]
    pub include_shared_drives: bool,
    #[serde(default = "default_true")]
    pub include_shared_with_me: bool,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default)]
    pub max_upload_kbps: u64,
    #[serde(default)]
    pub max_download_kbps: u64,
}

fn default_true() -> bool {
    true
}

fn default_poll_interval() -> u64 {
    15
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSummary {
    pub inode: u64,
    pub name: String,
    pub path: String,
    pub kind: NodeKind,
    pub size: u64,
    pub local_state: LocalState,
    pub pinned: bool,
    pub dirty: bool,
    pub read_only: bool,
    #[serde(default)]
    pub web_view_link: Option<String>,
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub remote_id: String,
    #[serde(default)]
    pub md5: Option<String>,
    #[serde(default)]
    pub revision_id: Option<String>,
    #[serde(default)]
    pub cached_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStatsReport {
    pub account_id: String,
    pub total_bytes: u64,
    pub chunk_count: u64,
    pub pinned_bytes: u64,
    pub dirty_bytes: u64,
    pub evictable_bytes: u64,
    pub high_watermark_bytes: u64,
    pub low_watermark_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFolderStatus {
    pub id: String,
    pub account_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub enabled: bool,
    pub mirror_deletions: bool,
    pub tracked_files: usize,
    pub last_scan_at: Option<i64>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub excludes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneResult {
    pub freed_bytes: u64,
    pub removed_chunks: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigInfo {
    pub config_path: String,
    #[serde(default)]
    pub resolved_path: Option<String>,
    pub read_only: bool,
    pub nix_managed: bool,
    #[serde(default)]
    pub reason: Option<String>,
    pub cache_dir: String,
    pub data_dir: String,
    #[serde(default)]
    pub managed_theme: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    Status {
        account_id: Option<String>,
    },
    ListDir {
        account_id: Option<String>,
        path: String,
    },
    Search {
        account_id: Option<String>,
        query: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    Pin {
        account_id: Option<String>,
        path: String,
        recursive: bool,
    },
    Unpin {
        account_id: Option<String>,
        path: String,
        recursive: bool,
    },
    Transfers {
        account_id: Option<String>,
    },
    Conflicts {
        account_id: Option<String>,
    },
    ResolveConflict {
        account_id: Option<String>,
        conflict_id: i64,
        resolution: ConflictResolution,
    },
    CacheStats {
        account_id: Option<String>,
    },
    CachePrune {
        account_id: Option<String>,
        target_bytes: Option<u64>,
    },
    SetCacheLimits {
        high_watermark_bytes: u64,
        low_watermark_bytes: u64,
    },
    MoveCache {
        new_cache_dir: String,
    },
    ConfigInfo,
    SyncNow {
        account_id: Option<String>,
    },
    SetPaused {
        account_id: Option<String>,
        paused: bool,
    },
    MoveMount {
        account_id: Option<String>,
        new_mount_point: String,
    },
    PendingDeletions {
        account_id: Option<String>,
    },
    ResolveDeletion {
        account_id: Option<String>,
        deletion_id: i64,
        action: PendingDeletionAction,
    },
    ListBackups {
        account_id: Option<String>,
    },
    AddBackup {
        account_id: Option<String>,
        local_path: String,
        remote_path: Option<String>,
        mirror_deletions: bool,
        #[serde(default)]
        excludes: Option<Vec<String>>,
    },
    UpdateBackup {
        account_id: Option<String>,
        backup_id: String,
        remote_path: Option<String>,
        mirror_deletions: Option<bool>,
        #[serde(default)]
        excludes: Option<Vec<String>>,
    },
    RemoveBackup {
        account_id: Option<String>,
        backup_id: String,
    },
    SetBackupEnabled {
        account_id: Option<String>,
        backup_id: String,
        enabled: bool,
    },
    RunBackupsNow {
        account_id: Option<String>,
    },
    UpdateAccountSettings {
        account_id: Option<String>,
        confirm_deletions: Option<bool>,
        include_shared_drives: Option<bool>,
        include_shared_with_me: Option<bool>,
        poll_interval_secs: Option<u64>,
        max_upload_kbps: Option<u64>,
        max_download_kbps: Option<u64>,
    },
    ReloadConfig,
    SubscribeEvents,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong,
    Ok,
    Error { message: String },
    Status { accounts: Vec<AccountStatus> },
    DirListing { entries: Vec<NodeSummary> },
    PinnedCount { affected_files: usize },
    Transfers { transfers: Vec<TransferStatus> },
    Conflicts { conflicts: Vec<ConflictRecord> },
    PendingDeletions { deletions: Vec<PendingDeletionRecord> },
    Backups { backups: Vec<BackupFolderStatus> },
    BackupAdded { backup: BackupFolderStatus },
    CacheStats { stats: Vec<CacheStatsReport> },
    Pruned(PruneResult),
    ConfigInfo(ConfigInfo),
    Subscribed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IpcEvent {
    StatusChanged {
        account_id: String,
        online: bool,
        paused: bool,
        syncing: bool,
        #[serde(default)]
        auth_required: bool,
    },
    TransferUpdated(TransferStatus),
    TransferRemoved {
        id: String,
    },
    ConflictDetected(ConflictRecord),
    ConflictResolved {
        conflict_id: i64,
        status: ConflictStatus,
    },
    DeletionPending(PendingDeletionRecord),
    DeletionResolved {
        deletion_id: i64,
        restored: bool,
    },
    BackupsChanged,
    AccountsChanged,
}
