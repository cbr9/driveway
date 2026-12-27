use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use serde_json::json;
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use driveway_cache::BlockCache;
use driveway_core::error::{CoreError, CoreResult};
use driveway_core::model::{
    CacheInvalidation, ChangeEvent, ConflictResolution, ConflictStatus, LocalState, NodeKind,
    PendingDeletionAction, PendingDeletionStatus, RemoteNode, ResumableUploadInit,
    TransferDirection, TransferState, TransferStatus, UploadChunkResult, UploadSession, ROOT_INODE,
};
use driveway_core::throttle::BandwidthLimiter;
use driveway_gdrive::GDriveClient;
use driveway_store::{ConflictCandidate, Store, UploadJob, UploadOpKind};

use crate::tracker::TransferTracker;

pub struct SyncEngine {
    account_id: String,
    include_shared_drives: AtomicBool,
    include_shared_with_me: AtomicBool,
    upload_chunk_bytes: u64,
    upload_concurrency: usize,
    poll_interval_secs: AtomicU64,
    retry_base_secs: AtomicU64,
    store: Store,
    cache: Arc<BlockCache>,
    client: Arc<GDriveClient>,
    sync_notify: Arc<Notify>,
    poll_notify: Arc<Notify>,
    upload_limiter: Arc<BandwidthLimiter>,
    tracker: Arc<TransferTracker>,
    invalidation_tx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<CacheInvalidation>>>,
}

#[derive(Clone)]
struct UploadWorker {
    account_id: String,
    upload_chunk_bytes: u64,
    retry_base_secs: u64,
    store: Store,
    cache: Arc<BlockCache>,
    client: Arc<GDriveClient>,
    upload_limiter: Arc<BandwidthLimiter>,
    tracker: Arc<TransferTracker>,
}

impl SyncEngine {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        account_id: String,
        include_shared_drives: bool,
        include_shared_with_me: bool,
        upload_chunk_bytes: u64,
        poll_interval: Duration,
        store: Store,
        cache: Arc<BlockCache>,
        client: Arc<GDriveClient>,
        sync_notify: Arc<Notify>,
        tracker: Arc<TransferTracker>,
    ) -> Self {
        Self {
            account_id,
            include_shared_drives: AtomicBool::new(include_shared_drives),
            include_shared_with_me: AtomicBool::new(include_shared_with_me),
            upload_chunk_bytes: upload_chunk_bytes.max(1),
            upload_concurrency: 4,
            poll_interval_secs: AtomicU64::new(poll_interval.as_secs().max(1)),
            retry_base_secs: AtomicU64::new(5),
            store,
            cache,
            client,
            sync_notify,
            poll_notify: Arc::new(Notify::new()),
            upload_limiter: Arc::new(BandwidthLimiter::unlimited()),
            tracker,
            invalidation_tx: std::sync::Mutex::new(None),
        }
    }

    pub fn with_upload_concurrency(mut self, concurrency: usize) -> Self {
        self.upload_concurrency = concurrency.max(1);
        self
    }

    pub fn with_upload_limiter(mut self, limiter: Arc<BandwidthLimiter>) -> Self {
        self.upload_limiter = limiter;
        self
    }

    pub fn set_upload_limit_kbps(&self, kbps: u64) {
        self.upload_limiter.set_limit_kbps(kbps);
    }

    pub fn upload_limit_kbps(&self) -> u64 {
        self.upload_limiter.limit_kbps()
    }

    pub fn set_poll_interval_secs(&self, secs: u64) {
        self.poll_interval_secs.store(secs.max(1), Ordering::Relaxed);
        self.poll_notify.notify_one();
    }

    pub fn poll_interval_secs(&self) -> u64 {
        self.poll_interval_secs.load(Ordering::Relaxed)
    }

    pub fn set_shared_options(&self, include_shared_drives: bool, include_shared_with_me: bool) {
        self.include_shared_drives
            .store(include_shared_drives, Ordering::Relaxed);
        self.include_shared_with_me
            .store(include_shared_with_me, Ordering::Relaxed);
    }

    pub fn include_shared_drives(&self) -> bool {
        self.include_shared_drives.load(Ordering::Relaxed)
    }

    pub fn include_shared_with_me(&self) -> bool {
        self.include_shared_with_me.load(Ordering::Relaxed)
    }

    pub fn wake_poll(&self) {
        self.poll_notify.notify_one();
    }

    fn upload_worker(&self) -> UploadWorker {
        UploadWorker {
            account_id: self.account_id.clone(),
            upload_chunk_bytes: self.upload_chunk_bytes,
            retry_base_secs: self.retry_base_secs.load(Ordering::Relaxed),
            store: self.store.clone(),
            cache: self.cache.clone(),
            client: self.client.clone(),
            upload_limiter: self.upload_limiter.clone(),
            tracker: self.tracker.clone(),
        }
    }

    fn record_sync_error(&self, err: &CoreError) {
        match err {
            CoreError::AuthRequired(msg) => self.tracker.mark_auth_required(msg.clone()),
            CoreError::Offline(_) | CoreError::RateLimited { .. } => {
                self.tracker.mark_error(false, err.to_string());
            }
            _ => self.tracker.mark_error(true, err.to_string()),
        }
    }

    pub fn set_invalidation_sender(&self, tx: tokio::sync::mpsc::UnboundedSender<CacheInvalidation>) {
        *self
            .invalidation_tx
            .lock()
            .expect("invalidation_tx poisoned") = Some(tx);
    }

    fn emit_invalidation(&self, ev: CacheInvalidation) {
        if let Some(tx) = self
            .invalidation_tx
            .lock()
            .expect("invalidation_tx poisoned")
            .as_ref()
        {
            let _ = tx.send(ev);
        }
    }

    pub fn set_retry_base_secs(&self, secs: u64) {
        self.retry_base_secs.store(secs, Ordering::Relaxed);
    }

    pub fn tracker(&self) -> &Arc<TransferTracker> {
        &self.tracker
    }

    pub async fn full_sync(&self) -> CoreResult<()> {
        self.tracker.set_syncing(true);
        let res = self.full_sync_inner().await;
        self.tracker.set_syncing(false);
        match &res {
            Ok(()) => self.tracker.mark_online(Utc::now().timestamp()),
            Err(e) => self.record_sync_error(e),
        }
        res
    }

    async fn full_sync_inner(&self) -> CoreResult<()> {
        let about = self.client.get_about().await?;
        self.store.init_roots(
            &self.account_id,
            &about.email,
            &about.root_remote_id,
            self.include_shared_with_me(),
            self.include_shared_drives(),
        )?;
        self.store.set_quota(about.quota_limit, about.quota_usage)?;

        let start_token = self.client.fetch_start_page_token().await?;

        if self.include_shared_drives() {
            let drives = self.client.list_shared_drives().await?;
            self.store.upsert_shared_drives(&drives)?;
        }

        let mut page_token: Option<String> = None;
        loop {
            let page = self.client.list_all_files(page_token.as_deref()).await?;
            let report = self.store.upsert_remote_nodes(&page.files)?;
            for cand in report.conflicts {
                self.record_conflict_candidate(cand)?;
            }
            for (ino, new_gen) in report.generation_bumped_inodes {
                self.cache.sweep_stale_generations(ino, new_gen).await?;
                self.emit_invalidation(CacheInvalidation::Inode(ino));
            }
            for (parent, name) in report.invalidated_entries {
                self.emit_invalidation(CacheInvalidation::Entry { parent, name });
            }
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }

        self.store.relink_orphans()?;
        self.store.set_start_page_token(&start_token)?;
        self.store.mark_full_sync_complete(Utc::now().timestamp())?;
        Ok(())
    }

    pub async fn poll_once(&self) -> CoreResult<usize> {
        if self.tracker.is_paused() {
            return Ok(0);
        }
        let meta = self.store.sync_meta()?;
        let Some(token) = meta.and_then(|m| m.start_page_token) else {
            self.full_sync().await?;
            return Ok(0);
        };

        self.tracker.set_syncing(true);
        let res = self.poll_changes_from(&token).await;
        self.tracker.set_syncing(false);
        match &res {
            Ok(_) => self.tracker.mark_online(Utc::now().timestamp()),
            Err(e) => self.record_sync_error(e),
        }
        res
    }

    async fn poll_changes_from(&self, initial_token: &str) -> CoreResult<usize> {
        let mut cursor = initial_token.to_string();
        let mut total_changes = 0usize;
        let mut new_start_token: Option<String> = None;
        let mut pinned_to_refresh: Vec<u64> = Vec::new();

        loop {
            let page = self.client.list_changes(&cursor).await?;
            let mut upserts = Vec::new();
            let mut removes = Vec::new();
            for ch in page.changes {
                total_changes += 1;
                match ch {
                    ChangeEvent::Upsert(n) => upserts.push(n),
                    ChangeEvent::Remove { remote_id } => removes.push(remote_id),
                }
            }
            if !upserts.is_empty() {
                let report = self.store.upsert_remote_nodes(&upserts)?;
                for cand in report.conflicts {
                    self.record_conflict_candidate(cand)?;
                }
                for (ino, new_gen) in report.generation_bumped_inodes {
                    self.cache.sweep_stale_generations(ino, new_gen).await?;
                    self.emit_invalidation(CacheInvalidation::Inode(ino));
                }
                for (parent, name) in report.invalidated_entries {
                    self.emit_invalidation(CacheInvalidation::Entry { parent, name });
                }
                pinned_to_refresh.extend(report.updated_pinned_inodes);
            }
            for rid in removes {
                if let Some(removed) = self.store.remove_remote_node_info(&rid)? {
                    if let Some(parent) = removed.parent_inode {
                        self.emit_invalidation(CacheInvalidation::Delete {
                            parent,
                            child: removed.inode,
                            name: removed.display_name,
                        });
                    }
                }
            }

            if let Some(nst) = page.new_start_page_token {
                new_start_token = Some(nst);
            }
            if let Some(next) = page.next_page_token {
                cursor = next;
            } else {
                break;
            }
        }

        self.store.relink_orphans()?;
        if let Some(ref tok) = new_start_token {
            self.store.set_start_page_token(tok)?;
        }
        self.store.mark_polled(Utc::now().timestamp())?;

        if !pinned_to_refresh.is_empty() {
            let _ = self.hydrate_pinned(&pinned_to_refresh).await;
        }

        Ok(total_changes)
    }

    fn record_conflict_candidate(&self, cand: ConflictCandidate) -> CoreResult<i64> {
        let backup_path = self.cache.snapshot_dirty_for_conflict(cand.inode)?;
        let id = self.store.insert_conflict(
            cand.inode,
            &cand.remote_id,
            &cand.local_path,
            cand.local_md5.as_deref(),
            cand.remote_md5.as_deref(),
            cand.base_revision_id.as_deref(),
            cand.remote_revision_id.as_deref(),
            &backup_path.to_string_lossy(),
        )?;
        self.store.cancel_content_uploads_for_inode(cand.inode)?;
        if let Some(rec) = self.store.get_conflict(id)? {
            self.tracker.emit_conflict_detected(rec);
        }
        warn!(inode = cand.inode, remote_id = %cand.remote_id, conflict_id = id, "conflict detected");
        Ok(id)
    }

    pub async fn drain_uploads(&self) -> CoreResult<usize> {
        if self.tracker.is_paused() {
            return Ok(0);
        }
        let mut completed = 0usize;
        let max_batch = self.upload_concurrency.max(1);
        let worker = self.upload_worker();

        loop {
            if self.tracker.is_paused() {
                break;
            }
            let now = Utc::now().timestamp();
            let due = self.store.list_due_uploads(now, max_batch.max(8))?;
            if due.is_empty() {
                break;
            }

            // Collect independent CreateFile/UpdateContent jobs with distinct inodes.
            // Stop before any structural/metadata job to guarantee parent-before-child ordering.
            let mut batch: Vec<UploadJob> = Vec::new();
            let mut seen_inodes = std::collections::HashSet::new();
            for job in due {
                let is_content = matches!(
                    job.op_kind,
                    UploadOpKind::CreateFile | UploadOpKind::UpdateContent
                );
                if !is_content {
                    if batch.is_empty() {
                        batch.push(job);
                    }
                    break;
                }
                if seen_inodes.contains(&job.inode) {
                    continue;
                }
                if job.op_kind == UploadOpKind::CreateFile {
                    let parent_ready = serde_json::from_str::<serde_json::Value>(&job.payload_json)
                        .ok()
                        .and_then(|v| v.get("parent_inode").and_then(|p| p.as_u64()))
                        .and_then(|pi| self.store.get_node(pi).ok().flatten())
                        .is_some_and(|n| !n.is_local_only_id());
                    if !parent_ready {
                        continue;
                    }
                }
                seen_inodes.insert(job.inode);
                batch.push(job);
                if batch.len() >= max_batch {
                    break;
                }
            }

            if batch.is_empty() {
                break;
            }
            if batch.len() == 1 {
                let progressed = worker.process_job(batch.remove(0)).await?;
                if !progressed {
                    break;
                }
                completed += 1;
                continue;
            }

            let mut set = JoinSet::new();
            for job in batch {
                let w = worker.clone();
                set.spawn(async move { w.process_job(job).await });
            }
            let mut batch_progressed = 0usize;
            let mut first_err: Option<CoreError> = None;
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok(Ok(true)) => {
                        batch_progressed += 1;
                        completed += 1;
                    }
                    Ok(Ok(false)) => {}
                    Ok(Err(e)) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(CoreError::Other(format!("upload task panicked: {e}")));
                        }
                    }
                }
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            if batch_progressed == 0 {
                break;
            }
        }
        Ok(completed)
    }

    pub async fn process_one_upload(&self) -> CoreResult<bool> {
        if self.tracker.is_paused() {
            return Ok(false);
        }
        let now = Utc::now().timestamp();
        let Some(job) = self.store.peek_due_upload(now)? else {
            return Ok(false);
        };
        self.upload_worker().process_job(job).await
    }
}

impl UploadWorker {
    async fn process_job(&self, job: UploadJob) -> CoreResult<bool> {
        let result = self.run_upload_job(&job).await;
        match result {
            Ok(progressed) => {
                if progressed {
                    self.tracker.mark_online(Utc::now().timestamp());
                }
                Ok(progressed)
            }
            Err(err) => {
                let backoff_secs = match &err {
                    CoreError::RateLimited {
                        retry_after: Some(ra),
                        ..
                    } => ra.as_secs(),
                    _ => {
                        let exp = 1u64.checked_shl(job.attempts.min(6)).unwrap_or(64);
                        self.retry_base_secs.saturating_mul(exp).min(300)
                    }
                };
                let next_retry = Utc::now().timestamp() + backoff_secs as i64;
                self.store
                    .fail_upload_with_backoff(job.id, next_retry, &err.to_string())?;
                match &err {
                    CoreError::AuthRequired(msg) => {
                        self.tracker.mark_auth_required(msg.clone());
                    }
                    CoreError::Offline(_) | CoreError::RateLimited { .. } => {
                        self.tracker.mark_error(false, err.to_string());
                    }
                    _ => {
                        self.tracker.mark_error(true, err.to_string());
                    }
                }
                self.tracker.upsert_transfer(TransferStatus {
                    id: format!("up-{}", job.id),
                    account_id: self.account_id.clone(),
                    inode: job.inode,
                    path: self.store.inode_to_path(job.inode).unwrap_or_default(),
                    direction: TransferDirection::Upload,
                    state: TransferState::Retrying,
                    bytes_done: job.uploaded_bytes,
                    bytes_total: 0,
                    attempts: job.attempts + 1,
                    error: Some(err.to_string()),
                    updated_at: Utc::now().timestamp(),
                });
                Err(err)
            }
        }
    }

    fn record_conflict_candidate(&self, cand: ConflictCandidate) -> CoreResult<i64> {
        let backup_path = self.cache.snapshot_dirty_for_conflict(cand.inode)?;
        let id = self.store.insert_conflict(
            cand.inode,
            &cand.remote_id,
            &cand.local_path,
            cand.local_md5.as_deref(),
            cand.remote_md5.as_deref(),
            cand.base_revision_id.as_deref(),
            cand.remote_revision_id.as_deref(),
            &backup_path.to_string_lossy(),
        )?;
        self.store.cancel_content_uploads_for_inode(cand.inode)?;
        if let Some(rec) = self.store.get_conflict(id)? {
            self.tracker.emit_conflict_detected(rec);
        }
        warn!(inode = cand.inode, remote_id = %cand.remote_id, conflict_id = id, "conflict detected");
        Ok(id)
    }

    async fn run_upload_job(&self, job: &UploadJob) -> CoreResult<bool> {
        let payload: serde_json::Value = serde_json::from_str(&job.payload_json)
            .map_err(|e| CoreError::Other(format!("bad upload payload: {e}")))?;

        match job.op_kind {
            UploadOpKind::CreateFolder => {
                let parent_inode = payload
                    .get("parent_inode")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(ROOT_INODE);
                let name = payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Untitled Folder");
                let parent_node = self
                    .store
                    .get_node(parent_inode)?
                    .ok_or_else(|| CoreError::NotFound(format!("parent inode {parent_inode}")))?;
                if parent_node.is_local_only_id() {
                    debug!(job_id = job.id, parent_inode, "deferring folder create until parent syncs");
                    return Ok(false);
                }
                let remote = self
                    .client
                    .create_folder(&parent_node.remote_id, name)
                    .await?;
                self.store.mark_synced(job.inode, &remote, 1)?;
                self.store.complete_upload(job.id)?;
                Ok(true)
            }
            UploadOpKind::CreateFile => {
                let Some(node) = self.store.get_node(job.inode)? else {
                    self.store.complete_upload(job.id)?;
                    return Ok(true);
                };
                if node.trashed {
                    self.store.complete_upload(job.id)?;
                    return Ok(true);
                }
                let parent_inode = payload
                    .get("parent_inode")
                    .and_then(|v| v.as_u64())
                    .or(node.parent_inode)
                    .unwrap_or(ROOT_INODE);
                let parent_node = self
                    .store
                    .get_node(parent_inode)?
                    .ok_or_else(|| CoreError::NotFound(format!("parent inode {parent_inode}")))?;
                if parent_node.is_local_only_id() {
                    debug!(job_id = job.id, parent_inode, "deferring file upload until parent syncs");
                    return Ok(false);
                }
                let staging = payload
                    .get("staging_path")
                    .and_then(|v| v.as_str())
                    .map(Path::new)
                    .ok_or_else(|| CoreError::Other("missing staging_path".into()))?;
                let total_size = payload
                    .get("total_size")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(node.size);
                let init = ResumableUploadInit {
                    remote_id: None,
                    parent_remote_id: parent_node.remote_id,
                    name: node.name.clone(),
                    mime_type: node.mime_type.clone(),
                    total_size,
                    modified_time: payload.get("mtime").and_then(|v| v.as_i64()).or(Some(node.mtime)),
                };
                self.execute_resumable_upload(job, node.generation, &init, staging)
                    .await?;
                Ok(true)
            }
            UploadOpKind::UpdateContent => {
                let Some(node) = self.store.get_node(job.inode)? else {
                    self.store.complete_upload(job.id)?;
                    return Ok(true);
                };
                if node.trashed {
                    self.store.complete_upload(job.id)?;
                    return Ok(true);
                }
                let remote_id = payload
                    .get("remote_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&node.remote_id);
                let base_rev = payload.get("base_revision_id").and_then(|v| v.as_str());
                let base_md5 = payload.get("base_md5").and_then(|v| v.as_str());
                let local_md5 = payload.get("local_md5").and_then(|v| v.as_str());

                // Pre-upload conflict check: never silently clobber remote edits.
                if job.upload_uri.is_none() {
                    let remote_meta = self.client.get_metadata(remote_id).await?;
                    let rev_mismatch = base_rev.is_some()
                        && remote_meta.revision_id.as_deref() != base_rev;
                    let md5_mismatch =
                        base_md5.is_some() && remote_meta.md5.as_deref() != base_md5;
                    if rev_mismatch || md5_mismatch {
                        let local_path = self.store.inode_to_path(node.inode)?;
                        self.record_conflict_candidate(ConflictCandidate {
                            inode: node.inode,
                            remote_id: remote_id.to_string(),
                            local_path,
                            local_md5: local_md5.map(str::to_string),
                            remote_md5: remote_meta.md5.clone(),
                            base_revision_id: base_rev.map(str::to_string),
                            remote_revision_id: remote_meta.revision_id.clone(),
                            remote_node: remote_meta,
                        })?;
                        return Ok(true);
                    }
                }

                let staging = payload
                    .get("staging_path")
                    .and_then(|v| v.as_str())
                    .map(Path::new)
                    .ok_or_else(|| CoreError::Other("missing staging_path".into()))?;
                let total_size = payload
                    .get("total_size")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(node.size);
                let init = ResumableUploadInit {
                    remote_id: Some(remote_id.to_string()),
                    parent_remote_id: node.parent_remote_id.unwrap_or_default(),
                    name: node.name.clone(),
                    mime_type: node.mime_type.clone(),
                    total_size,
                    modified_time: payload.get("mtime").and_then(|v| v.as_i64()).or(Some(node.mtime)),
                };
                self.execute_resumable_upload(job, node.generation, &init, staging)
                    .await?;
                Ok(true)
            }
            UploadOpKind::UpdateMetadata => {
                let remote_id = payload
                    .get("remote_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| CoreError::Other("missing remote_id".into()))?;
                let mtime = payload
                    .get("mtime")
                    .and_then(|v| v.as_i64())
                    .ok_or_else(|| CoreError::Other("missing mtime".into()))?;
                let updated = self.client.update_mtime(remote_id, mtime).await?;
                let _ = self.store.upsert_remote_nodes(&[updated])?;
                self.store.complete_upload(job.id)?;
                Ok(true)
            }
            UploadOpKind::RenameMove => {
                let remote_id = payload
                    .get("remote_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| CoreError::Other("missing remote_id".into()))?;
                let new_name = payload.get("new_name").and_then(|v| v.as_str());
                let old_parent_ino = payload.get("old_parent_inode").and_then(|v| v.as_u64());
                let new_parent_ino = payload.get("new_parent_inode").and_then(|v| v.as_u64());
                let old_parent_rid = old_parent_ino
                    .and_then(|i| self.store.get_node(i).ok().flatten())
                    .map(|n| n.remote_id);
                let new_parent_rid = new_parent_ino
                    .and_then(|i| self.store.get_node(i).ok().flatten())
                    .map(|n| n.remote_id);
                if new_parent_rid
                    .as_deref()
                    .map(|s| s.starts_with("local:"))
                    .unwrap_or(false)
                {
                    return Ok(false);
                }
                let updated = self
                    .client
                    .rename_or_move(
                        remote_id,
                        new_name,
                        old_parent_rid.as_deref(),
                        new_parent_rid.as_deref(),
                    )
                    .await?;
                let _ = self.store.upsert_remote_nodes(&[updated])?;
                self.store.complete_upload(job.id)?;
                Ok(true)
            }
            UploadOpKind::Trash => {
                let remote_id = payload
                    .get("remote_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| CoreError::Other("missing remote_id".into()))?;
                self.client.trash_file(remote_id).await?;
                self.store.complete_upload(job.id)?;
                Ok(true)
            }
        }
    }

    async fn execute_resumable_upload(
        &self,
        job: &UploadJob,
        old_gen: u64,
        init: &ResumableUploadInit,
        staging_path: &Path,
    ) -> CoreResult<RemoteNode> {
        let tid = format!("up-{}", job.id);
        let path_str = self.store.inode_to_path(job.inode).unwrap_or_default();

        let (session, mut offset) = if let Some(ref uri) = job.upload_uri {
            let sess = UploadSession {
                upload_uri: uri.clone(),
            };
            match self.client.query_upload_offset(&sess, init.total_size).await? {
                UploadChunkResult::Complete(remote) => {
                    self.finalize_uploaded_file(job, old_gen, &remote, staging_path, &tid)
                        .await?;
                    return Ok(remote);
                }
                UploadChunkResult::InProgress { next_offset } => (sess, next_offset),
            }
        } else {
            let sess = self.client.start_resumable_upload(init).await?;
            self.store.set_upload_uri(job.id, &sess.upload_uri)?;
            (sess, 0)
        };

        self.tracker.upsert_transfer(TransferStatus {
            id: tid.clone(),
            account_id: self.account_id.clone(),
            inode: job.inode,
            path: path_str.clone(),
            direction: TransferDirection::Upload,
            state: TransferState::Active,
            bytes_done: offset,
            bytes_total: init.total_size,
            attempts: job.attempts,
            error: None,
            updated_at: Utc::now().timestamp(),
        });

        if init.total_size == 0 {
            if let UploadChunkResult::Complete(remote) =
                self.client.query_upload_offset(&session, 0).await?
            {
                self.finalize_uploaded_file(job, old_gen, &remote, staging_path, &tid)
                    .await?;
                return Ok(remote);
            }
            return Err(CoreError::Api("0-byte upload did not complete".into()));
        }

        let mut file = std::fs::File::open(staging_path)?;
        while offset < init.total_size {
            let len = self.upload_chunk_bytes.min(init.total_size - offset) as usize;
            let mut buf = vec![0u8; len];
            file.seek(SeekFrom::Start(offset))?;
            let mut filled = 0usize;
            while filled < len {
                let n = file.read(&mut buf[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            buf.truncate(filled);
            if buf.is_empty() {
                break;
            }

            self.upload_limiter.acquire(buf.len() as u64).await;
            let res = self
                .client
                .upload_chunk(&session, offset, init.total_size, Bytes::from(buf))
                .await?;
            match res {
                UploadChunkResult::InProgress { next_offset } => {
                    offset = next_offset;
                    self.store.set_upload_progress(job.id, offset)?;
                    self.tracker.upsert_transfer(TransferStatus {
                        id: tid.clone(),
                        account_id: self.account_id.clone(),
                        inode: job.inode,
                        path: path_str.clone(),
                        direction: TransferDirection::Upload,
                        state: TransferState::Active,
                        bytes_done: offset,
                        bytes_total: init.total_size,
                        attempts: job.attempts,
                        error: None,
                        updated_at: Utc::now().timestamp(),
                    });
                }
                UploadChunkResult::Complete(remote) => {
                    self.finalize_uploaded_file(job, old_gen, &remote, staging_path, &tid)
                        .await?;
                    return Ok(remote);
                }
            }
        }

        Err(CoreError::Api("resumable upload loop exited without completion".into()))
    }

    async fn finalize_uploaded_file(
        &self,
        job: &UploadJob,
        old_gen: u64,
        remote: &RemoteNode,
        staging_path: &Path,
        tid: &str,
    ) -> CoreResult<()> {
        let new_gen = old_gen + 1;
        self.store.mark_synced(job.inode, remote, new_gen)?;
        let _ = self
            .cache
            .promote_staging_to_chunks(job.inode, old_gen, new_gen, staging_path);
        self.cache.sweep_stale_generations(job.inode, new_gen).await?;
        self.store.complete_upload(job.id)?;
        self.tracker.remove_transfer(tid);
        info!(inode = job.inode, remote_id = %remote.remote_id, "upload synced");
        Ok(())
    }
}

impl SyncEngine {
    pub async fn resolve_conflict(
        &self,
        conflict_id: i64,
        resolution: ConflictResolution,
    ) -> CoreResult<()> {
        let conflict = self
            .store
            .get_conflict(conflict_id)?
            .ok_or_else(|| CoreError::NotFound(format!("conflict {conflict_id}")))?;
        let remote_meta = self.client.get_metadata(&conflict.remote_id).await?;
        let node = self
            .store
            .get_node(conflict.inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {}", conflict.inode)))?;
        let snapshot = Path::new(&conflict.staging_path);

        match resolution {
            ConflictResolution::KeepLocal => {
                let target_staging = self
                    .cache
                    .dirty_staging_path(conflict.inode, node.generation);
                if snapshot.exists() && snapshot != target_staging {
                    if let Some(parent) = target_staging.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::copy(snapshot, &target_staging)?;
                }
                let (size, md5_hex, path) = self.cache.finalize_dirty(conflict.inode)?;
                self.store
                    .mark_dirty(conflict.inode, size, Utc::now().timestamp(), Some(&md5_hex))?;
                let payload = json!({
                    "remote_id": conflict.remote_id,
                    "name": node.name,
                    "mime_type": node.mime_type,
                    "total_size": size,
                    "staging_path": path.to_string_lossy(),
                    "local_md5": md5_hex,
                    "base_revision_id": remote_meta.revision_id,
                    "base_md5": remote_meta.md5,
                });
                self.store.cancel_content_uploads_for_inode(conflict.inode)?;
                self.store
                    .enqueue_upload(conflict.inode, UploadOpKind::UpdateContent, &payload.to_string())?;
                self.store
                    .update_conflict_status(conflict_id, ConflictStatus::ResolvedKeepLocal)?;
                self.tracker
                    .emit_conflict_resolved(conflict_id, ConflictStatus::ResolvedKeepLocal);
                self.sync_notify.notify_one();
            }
            ConflictResolution::KeepRemote => {
                self.cache.remove_dirty_staging(conflict.inode, node.generation);
                self.store.cancel_content_uploads_for_inode(conflict.inode)?;
                if let Some(new_gen) = self.store.apply_remote_snapshot_keep_remote(&remote_meta)? {
                    self.cache
                        .sweep_stale_generations(conflict.inode, new_gen)
                        .await?;
                }
                self.store
                    .update_conflict_status(conflict_id, ConflictStatus::ResolvedKeepRemote)?;
                let _ = self.store.refresh_local_state(conflict.inode);
                self.tracker
                    .emit_conflict_resolved(conflict_id, ConflictStatus::ResolvedKeepRemote);
            }
            ConflictResolution::KeepBoth => {
                let ts = Utc::now().timestamp();
                let copy_name = conflict_copy_filename(&node.name, ts);
                let parent_inode = node.parent_inode.unwrap_or(ROOT_INODE);
                let copy_node = self.store.create_local_node(
                    parent_inode,
                    &copy_name,
                    NodeKind::File,
                    &node.mime_type,
                )?;
                let copy_staging = self
                    .cache
                    .dirty_staging_path(copy_node.inode, copy_node.generation);
                if let Some(parent) = copy_staging.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if snapshot.exists() {
                    std::fs::copy(snapshot, &copy_staging)?;
                } else {
                    std::fs::File::create(&copy_staging)?;
                }
                let (size, md5_hex, path) = self.cache.finalize_dirty(copy_node.inode)?;
                self.store
                    .mark_dirty(copy_node.inode, size, ts, Some(&md5_hex))?;
                let payload = json!({
                    "parent_inode": parent_inode,
                    "name": copy_node.name,
                    "mime_type": copy_node.mime_type,
                    "total_size": size,
                    "staging_path": path.to_string_lossy(),
                    "local_md5": md5_hex,
                });
                self.store
                    .enqueue_upload(copy_node.inode, UploadOpKind::CreateFile, &payload.to_string())?;

                self.cache.remove_dirty_staging(conflict.inode, node.generation);
                self.store.cancel_content_uploads_for_inode(conflict.inode)?;
                if let Some(new_gen) = self.store.apply_remote_snapshot_keep_remote(&remote_meta)? {
                    self.cache
                        .sweep_stale_generations(conflict.inode, new_gen)
                        .await?;
                }
                self.store
                    .update_conflict_status(conflict_id, ConflictStatus::ResolvedKeepBoth)?;
                let _ = self.store.refresh_local_state(conflict.inode);
                self.tracker
                    .emit_conflict_resolved(conflict_id, ConflictStatus::ResolvedKeepBoth);
                self.sync_notify.notify_one();
            }
        }
        Ok(())
    }

    pub async fn resolve_pending_deletion(
        &self,
        deletion_id: i64,
        action: PendingDeletionAction,
    ) -> CoreResult<()> {
        let rec = self
            .store
            .get_pending_deletion(deletion_id)?
            .ok_or_else(|| CoreError::NotFound(format!("pending deletion {deletion_id}")))?;
        match action {
            PendingDeletionAction::ConfirmDelete => {
                let payload = json!({ "remote_id": rec.remote_id });
                self.store
                    .enqueue_upload(rec.inode, UploadOpKind::Trash, &payload.to_string())?;
                self.store.update_pending_deletion_status(
                    deletion_id,
                    PendingDeletionStatus::ConfirmedDelete,
                )?;
                self.sync_notify.notify_one();
                self.tracker.emit_deletion_resolved(deletion_id, false);
            }
            PendingDeletionAction::Restore => {
                let restored = self.store.restore_trashed_node(rec.inode)?;
                self.store.update_pending_deletion_status(
                    deletion_id,
                    PendingDeletionStatus::Restored,
                )?;
                if let Some(node) = restored {
                    if let Some(parent) = node.parent_inode {
                        self.emit_invalidation(CacheInvalidation::Entry {
                            parent,
                            name: node.display_name,
                        });
                    }
                    if node.pinned && node.kind == NodeKind::File {
                        let _ = self.hydrate_pinned(&[node.inode]).await;
                    }
                }
                self.tracker.emit_deletion_resolved(deletion_id, true);
            }
        }
        Ok(())
    }

    pub async fn hydrate_pinned(&self, inodes: &[u64]) -> CoreResult<()> {
        let sem = Arc::new(Semaphore::new(4));
        let mut handles = Vec::new();
        for &inode in inodes {
            let sem = sem.clone();
            let cache = self.cache.clone();
            let store = self.store.clone();
            let tracker = self.tracker.clone();
            let account_id = self.account_id.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await.expect("semaphore closed");
                let Ok(Some(node)) = store.get_node(inode) else {
                    return Ok(());
                };
                if node.kind != NodeKind::File || node.is_local_only_id() {
                    return Ok(());
                }
                let tid = format!("dl-{inode}");
                let path = store.inode_to_path(inode).unwrap_or_default();
                let res = cache
                    .hydrate_inode(inode, |done, total| {
                        tracker.upsert_transfer(TransferStatus {
                            id: tid.clone(),
                            account_id: account_id.clone(),
                            inode,
                            path: path.clone(),
                            direction: TransferDirection::Download,
                            state: TransferState::Active,
                            bytes_done: done,
                            bytes_total: total,
                            attempts: 0,
                            error: None,
                            updated_at: Utc::now().timestamp(),
                        });
                    })
                    .await;
                tracker.remove_transfer(&tid);
                if res.is_ok() {
                    let _ = store.set_local_state(inode, LocalState::Pinned);
                }
                res
            }));
        }
        for h in handles {
            h.await.map_err(|e| CoreError::Other(e.to_string()))??;
        }
        Ok(())
    }

    pub fn run_background(self: Arc<Self>, cancel: CancellationToken) {
        let poller = self.clone();
        let cancel_poll = cancel.clone();
        tokio::spawn(async move {
            loop {
                let interval = Duration::from_secs(poller.poll_interval_secs());
                tokio::select! {
                    _ = cancel_poll.cancelled() => break,
                    _ = poller.poll_notify.notified() => {}
                    _ = tokio::time::sleep(interval) => {}
                }
                if let Err(e) = poller.poll_once().await {
                    warn!(account = %poller.account_id, error = %e, "poll_once failed");
                }
            }
        });

        let uploader = self.clone();
        let cancel_up = cancel.clone();
        tokio::spawn(async move {
            let mut retry_tick = tokio::time::interval(Duration::from_secs(2));
            retry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancel_up.cancelled() => break,
                    _ = uploader.sync_notify.notified() => {}
                    _ = retry_tick.tick() => {}
                }
                if let Err(e) = uploader.drain_uploads().await {
                    warn!(account = %uploader.account_id, error = %e, "upload drain paused on error");
                }
            }
        });

        let evictor = self;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        if let Err(e) = evictor.cache.flush_touches().await {
                            warn!(account = %evictor.account_id, error = %e, "flush_touches failed");
                        }
                        if let Err(e) = evictor.cache.evict_if_needed().await {
                            warn!(account = %evictor.account_id, error = %e, "eviction failed");
                        }
                    }
                }
            }
        });
    }
}

fn conflict_copy_filename(name: &str, ts: i64) -> String {
    if let Some(idx) = name.rfind('.') {
        if idx > 0 {
            return format!("{} (conflict copy {ts}){}", &name[..idx], &name[idx..]);
        }
    }
    format!("{name} (conflict copy {ts})")
}
