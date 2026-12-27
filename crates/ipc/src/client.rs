use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use driveway_core::error::{CoreError, CoreResult};
use driveway_core::model::{
    ConflictRecord, ConflictResolution, PendingDeletionAction, PendingDeletionRecord,
    TransferStatus,
};

use crate::protocol::{
    AccountStatus, BackupFolderStatus, CacheStatsReport, ConfigInfo, IpcEvent, IpcRequest,
    IpcResponse, NodeSummary, PruneResult,
};

#[derive(Debug, Clone)]
pub struct IpcClient {
    socket_path: PathBuf,
}

impl IpcClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn request(&self, req: &IpcRequest) -> CoreResult<IpcResponse> {
        let stream = UnixStream::connect(&self.socket_path)
            .await
            .map_err(|e| CoreError::Offline(format!("daemon socket {:?}: {e}", self.socket_path)))?;
        let (read_half, mut write_half) = stream.into_split();
        let line = serde_json::to_string(req)
            .map_err(|e| CoreError::Other(format!("ipc encode: {e}")))?;
        write_half.write_all(line.as_bytes()).await?;
        write_half.write_all(b"\n").await?;
        write_half.flush().await?;

        let mut reader = BufReader::new(read_half);
        let mut resp_line = String::new();
        let n = reader.read_line(&mut resp_line).await?;
        if n == 0 {
            return Err(CoreError::Offline("daemon closed IPC connection".into()));
        }
        serde_json::from_str(&resp_line)
            .map_err(|e| CoreError::Other(format!("ipc decode: {e}")))
    }

    pub async fn ping(&self) -> CoreResult<()> {
        match self.request(&IpcRequest::Ping).await? {
            IpcResponse::Pong => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected pong reply: {other:?}"))),
        }
    }

    pub async fn status(&self, account_id: Option<String>) -> CoreResult<Vec<AccountStatus>> {
        match self.request(&IpcRequest::Status { account_id }).await? {
            IpcResponse::Status { accounts } => Ok(accounts),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected status reply: {other:?}"))),
        }
    }

    pub async fn list_dir(
        &self,
        account_id: Option<String>,
        path: String,
    ) -> CoreResult<Vec<NodeSummary>> {
        match self.request(&IpcRequest::ListDir { account_id, path }).await? {
            IpcResponse::DirListing { entries } => Ok(entries),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected ls reply: {other:?}"))),
        }
    }

    pub async fn search(
        &self,
        account_id: Option<String>,
        query: String,
        limit: Option<usize>,
    ) -> CoreResult<Vec<NodeSummary>> {
        match self
            .request(&IpcRequest::Search {
                account_id,
                query,
                limit,
            })
            .await?
        {
            IpcResponse::DirListing { entries } => Ok(entries),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected search reply: {other:?}"))),
        }
    }

    pub async fn pin(
        &self,
        account_id: Option<String>,
        path: String,
        recursive: bool,
    ) -> CoreResult<usize> {
        match self
            .request(&IpcRequest::Pin {
                account_id,
                path,
                recursive,
            })
            .await?
        {
            IpcResponse::PinnedCount { affected_files } => Ok(affected_files),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected pin reply: {other:?}"))),
        }
    }

    pub async fn unpin(
        &self,
        account_id: Option<String>,
        path: String,
        recursive: bool,
    ) -> CoreResult<usize> {
        match self
            .request(&IpcRequest::Unpin {
                account_id,
                path,
                recursive,
            })
            .await?
        {
            IpcResponse::PinnedCount { affected_files } => Ok(affected_files),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected unpin reply: {other:?}"))),
        }
    }

    pub async fn transfers(&self, account_id: Option<String>) -> CoreResult<Vec<TransferStatus>> {
        match self.request(&IpcRequest::Transfers { account_id }).await? {
            IpcResponse::Transfers { transfers } => Ok(transfers),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected transfers reply: {other:?}"))),
        }
    }

    pub async fn conflicts(&self, account_id: Option<String>) -> CoreResult<Vec<ConflictRecord>> {
        match self.request(&IpcRequest::Conflicts { account_id }).await? {
            IpcResponse::Conflicts { conflicts } => Ok(conflicts),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected conflicts reply: {other:?}"))),
        }
    }

    pub async fn resolve_conflict(
        &self,
        account_id: Option<String>,
        conflict_id: i64,
        resolution: ConflictResolution,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::ResolveConflict {
                account_id,
                conflict_id,
                resolution,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected resolve reply: {other:?}"))),
        }
    }

    pub async fn cache_stats(&self, account_id: Option<String>) -> CoreResult<Vec<CacheStatsReport>> {
        match self.request(&IpcRequest::CacheStats { account_id }).await? {
            IpcResponse::CacheStats { stats } => Ok(stats),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected cache_stats reply: {other:?}"))),
        }
    }

    pub async fn cache_prune(
        &self,
        account_id: Option<String>,
        target_bytes: Option<u64>,
    ) -> CoreResult<PruneResult> {
        match self
            .request(&IpcRequest::CachePrune {
                account_id,
                target_bytes,
            })
            .await?
        {
            IpcResponse::Pruned(r) => Ok(r),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected prune reply: {other:?}"))),
        }
    }

    pub async fn set_cache_limits(&self, high_bytes: u64, low_bytes: u64) -> CoreResult<()> {
        match self
            .request(&IpcRequest::SetCacheLimits {
                high_watermark_bytes: high_bytes,
                low_watermark_bytes: low_bytes,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected limits reply: {other:?}"))),
        }
    }

    pub async fn move_cache(&self, new_cache_dir: String) -> CoreResult<()> {
        match self
            .request(&IpcRequest::MoveCache { new_cache_dir })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected move_cache reply: {other:?}"))),
        }
    }

    pub async fn config_info(&self) -> CoreResult<ConfigInfo> {
        match self.request(&IpcRequest::ConfigInfo).await? {
            IpcResponse::ConfigInfo(info) => Ok(info),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected config_info reply: {other:?}"))),
        }
    }

    pub async fn sync_now(&self, account_id: Option<String>) -> CoreResult<()> {
        match self.request(&IpcRequest::SyncNow { account_id }).await? {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected sync_now reply: {other:?}"))),
        }
    }

    pub async fn set_paused(&self, account_id: Option<String>, paused: bool) -> CoreResult<()> {
        match self
            .request(&IpcRequest::SetPaused { account_id, paused })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected set_paused reply: {other:?}"))),
        }
    }

    pub async fn reload_config(&self) -> CoreResult<()> {
        match self.request(&IpcRequest::ReloadConfig).await? {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected reload_config reply: {other:?}"))),
        }
    }

    pub async fn move_mount(
        &self,
        account_id: Option<String>,
        new_mount_point: String,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::MoveMount {
                account_id,
                new_mount_point,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected move_mount reply: {other:?}"))),
        }
    }

    pub async fn pending_deletions(
        &self,
        account_id: Option<String>,
    ) -> CoreResult<Vec<PendingDeletionRecord>> {
        match self
            .request(&IpcRequest::PendingDeletions { account_id })
            .await?
        {
            IpcResponse::PendingDeletions { deletions } => Ok(deletions),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected pending_deletions reply: {other:?}"))),
        }
    }

    pub async fn resolve_deletion(
        &self,
        account_id: Option<String>,
        deletion_id: i64,
        action: PendingDeletionAction,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::ResolveDeletion {
                account_id,
                deletion_id,
                action,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected resolve_deletion reply: {other:?}"))),
        }
    }

    pub async fn list_backups(
        &self,
        account_id: Option<String>,
    ) -> CoreResult<Vec<BackupFolderStatus>> {
        match self.request(&IpcRequest::ListBackups { account_id }).await? {
            IpcResponse::Backups { backups } => Ok(backups),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected list_backups reply: {other:?}"))),
        }
    }

    pub async fn add_backup(
        &self,
        account_id: Option<String>,
        local_path: String,
        remote_path: Option<String>,
        mirror_deletions: bool,
        excludes: Option<Vec<String>>,
    ) -> CoreResult<BackupFolderStatus> {
        match self
            .request(&IpcRequest::AddBackup {
                account_id,
                local_path,
                remote_path,
                mirror_deletions,
                excludes,
            })
            .await?
        {
            IpcResponse::BackupAdded { backup } => Ok(backup),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected add_backup reply: {other:?}"))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_backup(
        &self,
        account_id: Option<String>,
        backup_id: String,
        remote_path: Option<String>,
        mirror_deletions: Option<bool>,
        excludes: Option<Vec<String>>,
    ) -> CoreResult<BackupFolderStatus> {
        match self
            .request(&IpcRequest::UpdateBackup {
                account_id,
                backup_id,
                remote_path,
                mirror_deletions,
                excludes,
            })
            .await?
        {
            IpcResponse::BackupAdded { backup } => Ok(backup),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected update_backup reply: {other:?}"))),
        }
    }

    pub async fn remove_backup(
        &self,
        account_id: Option<String>,
        backup_id: String,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::RemoveBackup {
                account_id,
                backup_id,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected remove_backup reply: {other:?}"))),
        }
    }

    pub async fn set_backup_enabled(
        &self,
        account_id: Option<String>,
        backup_id: String,
        enabled: bool,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::SetBackupEnabled {
                account_id,
                backup_id,
                enabled,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected set_backup_enabled reply: {other:?}"))),
        }
    }

    pub async fn run_backups_now(&self, account_id: Option<String>) -> CoreResult<()> {
        match self.request(&IpcRequest::RunBackupsNow { account_id }).await? {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!("unexpected run_backups_now reply: {other:?}"))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_account_settings(
        &self,
        account_id: Option<String>,
        confirm_deletions: Option<bool>,
        include_shared_drives: Option<bool>,
        include_shared_with_me: Option<bool>,
        poll_interval_secs: Option<u64>,
        max_upload_kbps: Option<u64>,
        max_download_kbps: Option<u64>,
    ) -> CoreResult<()> {
        match self
            .request(&IpcRequest::UpdateAccountSettings {
                account_id,
                confirm_deletions,
                include_shared_drives,
                include_shared_with_me,
                poll_interval_secs,
                max_upload_kbps,
                max_download_kbps,
            })
            .await?
        {
            IpcResponse::Ok => Ok(()),
            IpcResponse::Error { message } => Err(CoreError::Other(message)),
            other => Err(CoreError::Other(format!(
                "unexpected update_account_settings reply: {other:?}"
            ))),
        }
    }

    pub async fn subscribe_events(&self) -> CoreResult<mpsc::Receiver<IpcEvent>> {
        let stream = UnixStream::connect(&self.socket_path)
            .await
            .map_err(|e| CoreError::Offline(format!("daemon socket {:?}: {e}", self.socket_path)))?;
        let (read_half, mut write_half) = stream.into_split();
        let req_line = serde_json::to_string(&IpcRequest::SubscribeEvents)
            .map_err(|e| CoreError::Other(e.to_string()))?;
        write_half.write_all(req_line.as_bytes()).await?;
        write_half.write_all(b"\n").await?;
        write_half.flush().await?;

        let mut reader = BufReader::new(read_half);
        let mut ack = String::new();
        reader.read_line(&mut ack).await?;
        let parsed: IpcResponse =
            serde_json::from_str(&ack).map_err(|e| CoreError::Other(e.to_string()))?;
        if !matches!(parsed, IpcResponse::Subscribed) {
            return Err(CoreError::Other(format!("expected Subscribed, got {parsed:?}")));
        }

        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(event) = serde_json::from_str::<IpcEvent>(&line) {
                            if tx.send(event).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        });
        Ok(rx)
    }
}
