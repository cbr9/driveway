use serde::{Deserialize, Serialize};

pub const ROOT_INODE: u64 = 1;
pub const SHARED_WITH_ME_INODE: u64 = 2;
pub const SHARED_DRIVES_ROOT_INODE: u64 = 3;
pub const FIRST_DYNAMIC_INODE: u64 = 100;

pub const SHARED_WITH_ME_REMOTE_ID: &str = "virtual:shared-with-me";
pub const SHARED_DRIVES_REMOTE_ID: &str = "virtual:shared-drives";

pub const SHARED_WITH_ME_DIR_NAME: &str = "Shared with Me";
pub const SHARED_DRIVES_DIR_NAME: &str = "Shared Drives";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Folder,
    File,
    GoogleDocStub,
    Shortcut,
    VirtualFolder,
}

impl NodeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
            Self::GoogleDocStub => "gdoc_stub",
            Self::Shortcut => "shortcut",
            Self::VirtualFolder => "virtual_folder",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "folder" => Self::Folder,
            "gdoc_stub" => Self::GoogleDocStub,
            "shortcut" => Self::Shortcut,
            "virtual_folder" => Self::VirtualFolder,
            _ => Self::File,
        }
    }

    pub fn is_dir(&self) -> bool {
        matches!(self, Self::Folder | Self::VirtualFolder)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    CloudOnly,
    Cached,
    Pinned,
    Dirty,
    Syncing,
    Conflict,
}

impl LocalState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CloudOnly => "cloud_only",
            Self::Cached => "cached",
            Self::Pinned => "pinned",
            Self::Dirty => "dirty",
            Self::Syncing => "syncing",
            Self::Conflict => "conflict",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "cached" => Self::Cached,
            "pinned" => Self::Pinned,
            "dirty" => Self::Dirty,
            "syncing" => Self::Syncing,
            "conflict" => Self::Conflict,
            _ => Self::CloudOnly,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteNode {
    pub remote_id: String,
    pub parent_remote_id: Option<String>,
    pub drive_id: Option<String>,
    pub name: String,
    pub kind: NodeKind,
    pub mime_type: String,
    pub size: u64,
    pub mtime: i64,
    pub ctime: i64,
    pub created_at: i64,
    pub md5: Option<String>,
    pub revision_id: Option<String>,
    pub trashed: bool,
    pub can_edit: bool,
    pub target_remote_id: Option<String>,
    pub web_view_link: Option<String>,
    pub shared_with_me: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub email: String,
    pub root_remote_id: String,
    pub quota_limit: Option<u64>,
    pub quota_usage: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedDrive {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListPage {
    pub files: Vec<RemoteNode>,
    pub next_page_token: Option<String>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChangeEvent {
    Upsert(RemoteNode),
    Remove { remote_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeListPage {
    pub changes: Vec<ChangeEvent>,
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumableUploadInit {
    pub remote_id: Option<String>,
    pub parent_remote_id: String,
    pub name: String,
    pub mime_type: String,
    pub total_size: u64,
    #[serde(default)]
    pub modified_time: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadSession {
    pub upload_uri: String,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadChunkResult {
    InProgress { next_offset: u64 },
    Complete(RemoteNode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Download,
    Upload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Queued,
    Active,
    Retrying,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferStatus {
    pub id: String,
    pub account_id: String,
    pub inode: u64,
    pub path: String,
    pub direction: TransferDirection,
    pub state: TransferState,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub attempts: u32,
    pub error: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictStatus {
    Open,
    ResolvedKeepLocal,
    ResolvedKeepRemote,
    ResolvedKeepBoth,
}

impl ConflictStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ResolvedKeepLocal => "resolved_keep_local",
            Self::ResolvedKeepRemote => "resolved_keep_remote",
            Self::ResolvedKeepBoth => "resolved_keep_both",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "resolved_keep_local" => Self::ResolvedKeepLocal,
            "resolved_keep_remote" => Self::ResolvedKeepRemote,
            "resolved_keep_both" => Self::ResolvedKeepBoth,
            _ => Self::Open,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    KeepLocal,
    KeepRemote,
    KeepBoth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictRecord {
    pub id: i64,
    pub inode: u64,
    pub remote_id: String,
    pub local_path: String,
    pub local_md5: Option<String>,
    pub remote_md5: Option<String>,
    pub base_revision_id: Option<String>,
    pub remote_revision_id: Option<String>,
    pub staging_path: String,
    pub status: ConflictStatus,
    pub detected_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingDeletionStatus {
    Pending,
    ConfirmedDelete,
    Restored,
}

impl PendingDeletionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::ConfirmedDelete => "confirmed_delete",
            Self::Restored => "restored",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "confirmed_delete" => Self::ConfirmedDelete,
            "restored" => Self::Restored,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingDeletionAction {
    ConfirmDelete,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDeletionRecord {
    pub id: i64,
    pub inode: u64,
    pub remote_id: String,
    pub local_path: String,
    pub kind: NodeKind,
    pub size: u64,
    pub status: PendingDeletionStatus,
    pub detected_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheInvalidation {
    Inode(u64),
    Entry { parent: u64, name: String },
    Delete { parent: u64, child: u64, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

impl OAuthTokens {
    pub fn is_expired_within(&self, now_epoch_secs: i64, leeway_secs: i64) -> bool {
        now_epoch_secs + leeway_secs >= self.expires_at
    }
}
