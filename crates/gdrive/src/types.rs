use chrono::DateTime;
use serde::Deserialize;

use drivevfs_core::gdoc::{is_google_doc_mime, GOOGLE_FOLDER_MIME, GOOGLE_SHORTCUT_MIME};
use drivevfs_core::model::{NodeKind, RemoteNode, SharedDrive};

pub const DRIVE_FILE_FIELDS: &str = "id,name,mimeType,parents,driveId,size,modifiedTime,createdTime,md5Checksum,headRevisionId,version,trashed,capabilities(canEdit),shortcutDetails(targetId,targetMimeType),webViewLink,sharedWithMeTime";

#[derive(Debug, Deserialize)]
pub struct AboutResponse {
    pub user: Option<AboutUser>,
    #[serde(rename = "storageQuota")]
    pub storage_quota: Option<StorageQuota>,
    #[serde(rename = "rootId")]
    pub root_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AboutUser {
    #[serde(rename = "emailAddress")]
    pub email_address: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StorageQuota {
    pub limit: Option<String>,
    pub usage: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DrivesResponse {
    #[serde(default)]
    pub drives: Vec<DriveItem>,
    #[serde(rename = "nextPageToken")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DriveItem {
    pub id: String,
    pub name: String,
}

impl From<DriveItem> for SharedDrive {
    fn from(d: DriveItem) -> Self {
        Self {
            id: d.id,
            name: d.name,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StartPageTokenResponse {
    #[serde(rename = "startPageToken")]
    pub start_page_token: String,
}

#[derive(Debug, Deserialize)]
pub struct FileListResponse {
    #[serde(default)]
    pub files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChangesResponse {
    #[serde(default)]
    pub changes: Vec<DriveChange>,
    #[serde(rename = "nextPageToken")]
    pub next_page_token: Option<String>,
    #[serde(rename = "newStartPageToken")]
    pub new_start_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DriveChange {
    #[serde(rename = "fileId")]
    pub file_id: String,
    #[serde(default)]
    pub removed: bool,
    pub file: Option<DriveFile>,
}

#[derive(Debug, Deserialize)]
pub struct DriveCapabilities {
    #[serde(rename = "canEdit", default = "default_true")]
    pub can_edit: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct ShortcutDetails {
    #[serde(rename = "targetId")]
    pub target_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(rename = "driveId")]
    pub drive_id: Option<String>,
    pub size: Option<String>,
    #[serde(rename = "modifiedTime")]
    pub modified_time: Option<String>,
    #[serde(rename = "createdTime")]
    pub created_time: Option<String>,
    #[serde(rename = "md5Checksum")]
    pub md5_checksum: Option<String>,
    #[serde(rename = "headRevisionId")]
    pub head_revision_id: Option<String>,
    pub version: Option<String>,
    #[serde(default)]
    pub trashed: bool,
    pub capabilities: Option<DriveCapabilities>,
    #[serde(rename = "shortcutDetails")]
    pub shortcut_details: Option<ShortcutDetails>,
    #[serde(rename = "webViewLink")]
    pub web_view_link: Option<String>,
    #[serde(rename = "sharedWithMeTime")]
    pub shared_with_me_time: Option<String>,
}

fn parse_rfc3339_epoch(s: Option<&str>) -> i64 {
    s.and_then(|v| DateTime::parse_from_rfc3339(v).ok())
        .map(|dt| dt.timestamp())
        .unwrap_or(0)
}

impl From<DriveFile> for RemoteNode {
    fn from(f: DriveFile) -> Self {
        let kind = if f.mime_type == GOOGLE_FOLDER_MIME {
            NodeKind::Folder
        } else if f.mime_type == GOOGLE_SHORTCUT_MIME {
            NodeKind::Shortcut
        } else if is_google_doc_mime(&f.mime_type) {
            NodeKind::GoogleDocStub
        } else {
            NodeKind::File
        };

        let size = if kind == NodeKind::File {
            f.size.as_deref().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0)
        } else {
            0
        };
        let created_at = parse_rfc3339_epoch(f.created_time.as_deref());
        let mtime = parse_rfc3339_epoch(f.modified_time.as_deref()).max(created_at);
        let can_edit = f
            .capabilities
            .map(|c| c.can_edit)
            .unwrap_or(kind != NodeKind::GoogleDocStub && kind != NodeKind::Shortcut);

        Self {
            remote_id: f.id,
            parent_remote_id: f.parents.into_iter().next(),
            drive_id: f.drive_id,
            name: f.name,
            kind,
            mime_type: f.mime_type,
            size,
            mtime,
            ctime: mtime,
            created_at,
            md5: f.md5_checksum,
            revision_id: f.head_revision_id.or(f.version),
            trashed: f.trashed,
            can_edit,
            target_remote_id: f.shortcut_details.and_then(|d| d.target_id),
            web_view_link: f.web_view_link,
            shared_with_me: f.shared_with_me_time.is_some(),
        }
    }
}
