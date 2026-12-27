use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use fuse3::raw::MountHandle;
use serde_json::json;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use drivevfs_cache::BlockCache;
use drivevfs_core::config::{AccountConfig, Config};
use drivevfs_core::credentials::{CredentialStore, FileCredentialStore};
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::model::{NodeKind, ROOT_INODE};
use drivevfs_gdrive::{
    build_http_client_for_url, GDriveClient, KeyringCredentialStore, RetryPolicy, TokenManager,
};
use drivevfs_ipc::{
    AccountStatus, CacheStatsReport, DaemonService, IpcEvent, IpcRequest, IpcResponse,
    NodeSummary, PruneResult,
};
use drivevfs_store::{Store, UploadOpKind};
use drivevfs_sync::{SyncEngine, SyncEvent, TransferTracker};
use drivevfs_vfs::{cleanup_stale_mount, mount_unprivileged, DriveFs};

pub struct AccountRuntime {
    pub account_id: String,
    mount_point: RwLock<PathBuf>,
    pub read_only: bool,
    pub store: Store,
    pub cache: Arc<BlockCache>,
    pub engine: Arc<SyncEngine>,
    pub fs: DriveFs,
    pub sync_notify: Arc<Notify>,
    cancel: CancellationToken,
    mount_handle: Mutex<Option<MountHandle>>,
}

impl AccountRuntime {
    pub fn mount_point(&self) -> PathBuf {
        self.mount_point.read().unwrap().clone()
    }

    pub fn set_mount_point(&self, path: PathBuf) {
        *self.mount_point.write().unwrap() = path;
    }
}

pub struct DaemonController {
    config_path: Option<PathBuf>,
    config: std::sync::Mutex<Config>,
    retry_policy: RetryPolicy,
    override_creds: Option<Arc<dyn CredentialStore>>,
    accounts: RwLock<HashMap<String, Arc<AccountRuntime>>>,
    ordered_ids: RwLock<Vec<String>>,
    events: broadcast::Sender<IpcEvent>,
    background_cancel: std::sync::Mutex<Option<CancellationToken>>,
    fuse_enabled: AtomicBool,
    uid: u32,
    gid: u32,
}

impl DaemonController {
    pub fn from_config(
        cfg: &Config,
        retry_policy: RetryPolicy,
        override_creds: Option<Arc<dyn CredentialStore>>,
    ) -> CoreResult<Self> {
        Self::from_config_with_path(cfg, None, retry_policy, override_creds)
    }

    pub fn from_config_with_path(
        cfg: &Config,
        config_path: Option<PathBuf>,
        retry_policy: RetryPolicy,
        override_creds: Option<Arc<dyn CredentialStore>>,
    ) -> CoreResult<Self> {
        let (events, _) = broadcast::channel(512);
        let mut accounts = HashMap::new();
        let mut ordered_ids = Vec::new();
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };

        for acc in &cfg.accounts {
            let creds = make_creds(cfg, acc, &override_creds);
            let runtime = build_account_runtime(cfg, acc, creds, retry_policy.clone(), uid, gid)?;
            bridge_events(runtime.engine.tracker().subscribe(), events.clone());
            ordered_ids.push(acc.id.clone());
            accounts.insert(acc.id.clone(), Arc::new(runtime));
        }

        Ok(Self {
            config_path,
            config: std::sync::Mutex::new(cfg.clone()),
            retry_policy,
            override_creds,
            accounts: RwLock::new(accounts),
            ordered_ids: RwLock::new(ordered_ids),
            events,
            background_cancel: std::sync::Mutex::new(None),
            fuse_enabled: AtomicBool::new(false),
            uid,
            gid,
        })
    }

    pub fn account(&self, id: &str) -> Option<Arc<AccountRuntime>> {
        self.accounts.read().unwrap().get(id).cloned()
    }

    pub fn account_ids(&self) -> Vec<String> {
        self.ordered_ids.read().unwrap().clone()
    }

    fn resolve_targets(&self, account_id: Option<&str>) -> CoreResult<Vec<Arc<AccountRuntime>>> {
        let map = self.accounts.read().unwrap();
        if let Some(id) = account_id {
            let rt = map
                .get(id)
                .ok_or_else(|| CoreError::NotFound(format!("unknown account '{id}'")))?;
            return Ok(vec![rt.clone()]);
        }
        let ids = self.ordered_ids.read().unwrap();
        Ok(ids.iter().filter_map(|id| map.get(id).cloned()).collect())
    }

    fn resolve_one(&self, account_id: Option<&str>) -> CoreResult<Arc<AccountRuntime>> {
        let map = self.accounts.read().unwrap();
        if let Some(id) = account_id {
            return map
                .get(id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound(format!("unknown account '{id}'")));
        }
        let ids = self.ordered_ids.read().unwrap();
        let first = ids
            .first()
            .ok_or_else(|| CoreError::InvalidConfig("no accounts configured".into()))?;
        map.get(first)
            .cloned()
            .ok_or_else(|| CoreError::InvalidConfig("no accounts configured".into()))
    }

    pub async fn initial_sync_all(&self) {
        let targets = self.resolve_targets(None).unwrap_or_default();
        for rt in targets {
            let needs_sync = rt
                .store
                .sync_meta()
                .ok()
                .flatten()
                .and_then(|m| m.start_page_token)
                .is_none();
            if needs_sync {
                if let Err(e) = rt.engine.full_sync().await {
                    warn!(account = %rt.account_id, error = %e, "initial full_sync failed");
                }
            }
        }
    }

    pub async fn mount_all(&self) -> CoreResult<()> {
        self.fuse_enabled.store(true, Ordering::Relaxed);
        let targets = self.resolve_targets(None).unwrap_or_default();
        for rt in targets {
            let mnt = rt.mount_point();
            info!(account = %rt.account_id, mount_point = ?mnt, "mounting fuse3 filesystem");
            cleanup_stale_mount(&mnt);
            if !rt.read_only {
                match ingest_offline_mount_files(&rt).await {
                    Ok(n) if n > 0 => info!(account = %rt.account_id, count = n, "ingested offline files for sync"),
                    Ok(_) => {}
                    Err(e) => warn!(account = %rt.account_id, error = %e, "offline mount ingest failed"),
                }
            }
            match mount_unprivileged(rt.fs.clone(), &mnt, rt.read_only).await {
                Ok(handle) => {
                    *rt.mount_handle.lock().await = Some(handle);
                }
                Err(e) => {
                    warn!(account = %rt.account_id, mount_point = ?mnt, error = %e, "failed mounting account; continuing with remaining accounts");
                    rt.engine
                        .tracker()
                        .mark_error(false, format!("mount failed: {e}"));
                }
            }
        }
        Ok(())
    }

    pub async fn unmount_all(&self) {
        let targets = self.resolve_targets(None).unwrap_or_default();
        for rt in targets {
            rt.cancel.cancel();
            if let Some(handle) = rt.mount_handle.lock().await.take() {
                let mnt = rt.mount_point();
                info!(account = %rt.account_id, mount_point = ?mnt, "unmounting fuse3 filesystem");
                if let Err(e) = handle.unmount().await {
                    warn!(account = %rt.account_id, error = %e, "unmount error");
                }
            }
        }
    }

    pub async fn move_mount(
        &self,
        account_id: Option<&str>,
        raw_new_mount: PathBuf,
    ) -> CoreResult<PathBuf> {
        let rt = self.resolve_one(account_id)?;
        let new_path = expand_tilde_path(&raw_new_mount);
        if new_path.as_os_str().is_empty() {
            return Err(CoreError::InvalidConfig("new mount point cannot be empty".into()));
        }
        let old_mount = rt.mount_point();
        if new_path == old_mount {
            return Ok(new_path);
        }
        if new_path.starts_with(&old_mount) {
            return Err(CoreError::InvalidConfig(
                "new mount point cannot be inside the current Google Drive folder".into(),
            ));
        }
        if new_path.exists() && !new_path.is_dir() {
            return Err(CoreError::InvalidConfig(format!(
                "{} exists and is not a directory",
                new_path.display()
            )));
        }
        for other in self.resolve_targets(None)? {
            if other.account_id != rt.account_id && other.mount_point() == new_path {
                return Err(CoreError::InvalidConfig(format!(
                    "mount point {} is already used by account '{}'",
                    new_path.display(),
                    other.account_id
                )));
            }
        }

        if let Some(handle) = rt.mount_handle.lock().await.take() {
            info!(account = %rt.account_id, from = ?old_mount, "unmounting before moving Google Drive folder");
            handle.unmount().await.map_err(CoreError::Io)?;
        }

        if !rt.read_only && old_mount.exists() {
            let _ = ingest_offline_mount_files(&rt).await;
        }
        if old_mount.exists() {
            let _ = std::fs::remove_dir(&old_mount);
        }

        std::fs::create_dir_all(&new_path)?;
        rt.set_mount_point(new_path.clone());
        if !rt.read_only {
            let _ = ingest_offline_mount_files(&rt).await;
        }

        let updated_cfg = {
            let mut cfg = self.config.lock().unwrap();
            if let Some(acc) = cfg.accounts.iter_mut().find(|a| a.id == rt.account_id) {
                acc.mount_point = new_path.clone();
            }
            cfg.clone()
        };
        if let Some(ref path) = self.config_path {
            updated_cfg.save(path)?;
        }

        if self.fuse_enabled.load(Ordering::Relaxed) {
            cleanup_stale_mount(&new_path);
            let handle = mount_unprivileged(rt.fs.clone(), &new_path, rt.read_only).await?;
            *rt.mount_handle.lock().await = Some(handle);
        }

        let _ = self.events.send(IpcEvent::AccountsChanged);
        Ok(new_path)
    }

    pub fn run_all_background(&self, cancel: CancellationToken) {
        *self.background_cancel.lock().unwrap() = Some(cancel.clone());
        let targets = self.resolve_targets(None).unwrap_or_default();
        for rt in targets {
            spawn_account_background(&rt, &cancel);
        }
    }

    pub async fn reload_config(&self) -> CoreResult<()> {
        let Some(ref path) = self.config_path else {
            return Ok(());
        };
        let new_cfg = Config::load_or_default(path)?;
        let current_ids: HashSet<String> = self.account_ids().into_iter().collect();
        let next_ids: HashSet<String> = new_cfg.accounts.iter().map(|a| a.id.clone()).collect();

        // Remove deleted accounts.
        let mut to_unmount = Vec::new();
        {
            let mut map = self.accounts.write().unwrap();
            let mut ids = self.ordered_ids.write().unwrap();
            ids.retain(|id| {
                if !next_ids.contains(id) {
                    if let Some(rt) = map.remove(id) {
                        to_unmount.push(rt);
                    }
                    false
                } else {
                    true
                }
            });
        }
        for rt in to_unmount {
            info!(account = %rt.account_id, "removing account after config reload");
            rt.cancel.cancel();
            if let Some(handle) = rt.mount_handle.lock().await.take() {
                if let Err(e) = handle.unmount().await {
                    warn!(account = %rt.account_id, error = %e, "unmount error on reload");
                }
            }
        }

        // Add new accounts and update watermarks on existing accounts.
        let bg_cancel = self.background_cancel.lock().unwrap().clone();
        let fuse_on = self.fuse_enabled.load(Ordering::Relaxed);
        let mut added_runtimes = Vec::new();
        for acc in &new_cfg.accounts {
            if current_ids.contains(&acc.id) {
                if let Some(rt) = self.account(&acc.id) {
                    let _ = rt.cache.set_watermarks(
                        new_cfg.cache_high_watermark_bytes,
                        new_cfg.cache_low_watermark_bytes,
                    );
                }
                continue;
            }
            let creds = make_creds(&new_cfg, acc, &self.override_creds);
            let rt = Arc::new(build_account_runtime(
                &new_cfg,
                acc,
                creds,
                self.retry_policy.clone(),
                self.uid,
                self.gid,
            )?);
            bridge_events(rt.engine.tracker().subscribe(), self.events.clone());
            {
                let mut map = self.accounts.write().unwrap();
                let mut ids = self.ordered_ids.write().unwrap();
                ids.push(acc.id.clone());
                map.insert(acc.id.clone(), rt.clone());
            }
            added_runtimes.push(rt);
        }

        for rt in added_runtimes {
            info!(account = %rt.account_id, "activating newly added account");
            let needs_sync = rt
                .store
                .sync_meta()
                .ok()
                .flatten()
                .and_then(|m| m.start_page_token)
                .is_none();
            if needs_sync {
                if let Err(e) = rt.engine.full_sync().await {
                    warn!(account = %rt.account_id, error = %e, "initial sync failed for new account");
                }
            }
            if fuse_on {
                let mnt = rt.mount_point();
                cleanup_stale_mount(&mnt);
                if !rt.read_only {
                    let _ = ingest_offline_mount_files(&rt).await;
                }
                match mount_unprivileged(rt.fs.clone(), &mnt, rt.read_only).await {
                    Ok(handle) => {
                        *rt.mount_handle.lock().await = Some(handle);
                    }
                    Err(e) => {
                        warn!(account = %rt.account_id, error = %e, "mount failed for new account");
                        rt.engine
                            .tracker()
                            .mark_error(false, format!("mount failed: {e}"));
                    }
                }
            }
            if let Some(ref cancel) = bg_cancel {
                spawn_account_background(&rt, cancel);
            }
        }

        *self.config.lock().unwrap() = new_cfg;
        let _ = self.events.send(IpcEvent::AccountsChanged);
        Ok(())
    }
}

fn spawn_account_background(rt: &Arc<AccountRuntime>, global_cancel: &CancellationToken) {
    let rt_tok = rt.cancel.clone();
    let global = global_cancel.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = global.cancelled() => rt_tok.cancel(),
            _ = rt_tok.cancelled() => {}
        }
    });
    rt.engine.clone().run_background(rt.cancel.clone());
}

fn make_creds(
    cfg: &Config,
    acc: &AccountConfig,
    override_creds: &Option<Arc<dyn CredentialStore>>,
) -> Arc<dyn CredentialStore> {
    if let Some(ref c) = override_creds {
        c.clone()
    } else if acc.use_file_keyring {
        Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
    } else {
        Arc::new(KeyringCredentialStore::new())
    }
}

fn build_account_runtime(
    cfg: &Config,
    acc: &AccountConfig,
    creds: Arc<dyn CredentialStore>,
    retry_policy: RetryPolicy,
    uid: u32,
    gid: u32,
) -> CoreResult<AccountRuntime> {
    let data_dir = cfg.account_data_dir(&acc.id);
    let cache_dir = cfg.account_cache_dir(&acc.id);
    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(&cache_dir)?;

    let store = Store::open(&data_dir.join("metadata.db"))?;
    let http = build_http_client_for_url(&acc.api_base_url)?;
    let tokens = Arc::new(TokenManager::new(
        http.clone(),
        acc.oauth_base_url.clone(),
        acc.oauth_client_id.clone(),
        acc.oauth_client_secret.clone(),
        acc.id.clone(),
        creds,
    ));
    let client = Arc::new(GDriveClient::new(
        http,
        acc.api_base_url.clone(),
        tokens,
        retry_policy,
    ));
    let cache = Arc::new(BlockCache::new(
        cache_dir,
        cfg.chunk_size_bytes,
        cfg.cache_high_watermark_bytes,
        cfg.cache_low_watermark_bytes,
        store.clone(),
        client.clone(),
    )?);
    let sync_notify = Arc::new(Notify::new());
    let tracker = Arc::new(TransferTracker::new(acc.id.clone()));
    let engine = Arc::new(SyncEngine::new(
        acc.id.clone(),
        acc.include_shared_drives,
        acc.include_shared_with_me,
        cfg.upload_chunk_bytes,
        Duration::from_secs(cfg.poll_interval_secs.max(1)),
        store.clone(),
        cache.clone(),
        client,
        sync_notify.clone(),
        tracker.clone(),
    ));
    let tracker_for_fs = tracker;
    let fs = DriveFs::new(
        store.clone(),
        cache.clone(),
        sync_notify.clone(),
        acc.read_only,
        uid,
        gid,
    )
    .with_confirm_deletions(acc.confirm_deletions)
    .with_deletion_callback(Arc::new(move |rec| {
        tracker_for_fs.emit_deletion_pending(rec);
    }));
    let cancel = CancellationToken::new();
    let (inv_tx, mut inv_rx) = tokio::sync::mpsc::unbounded_channel();
    engine.set_invalidation_sender(inv_tx);
    let fs_for_inv = fs.clone();
    let cancel_for_inv = cancel.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = cancel_for_inv.cancelled() => break,
                maybe_ev = inv_rx.recv() => {
                    let Some(ev) = maybe_ev else { break; };
                    fs_for_inv.invalidate_kernel(ev).await;
                }
            }
        }
    });

    Ok(AccountRuntime {
        account_id: acc.id.clone(),
        mount_point: RwLock::new(acc.mount_point.clone()),
        read_only: acc.read_only,
        store,
        cache,
        engine,
        fs,
        sync_notify,
        cancel,
        mount_handle: Mutex::new(None),
    })
}

fn bridge_events(mut rx: broadcast::Receiver<SyncEvent>, tx: broadcast::Sender<IpcEvent>) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let mapped = match ev {
                        SyncEvent::StatusChanged(s) => IpcEvent::StatusChanged {
                            account_id: s.account_id,
                            online: s.online,
                            paused: s.paused,
                            syncing: s.syncing,
                        },
                        SyncEvent::TransferUpdated(t) => IpcEvent::TransferUpdated(t),
                        SyncEvent::TransferRemoved { id } => IpcEvent::TransferRemoved { id },
                        SyncEvent::ConflictDetected(c) => IpcEvent::ConflictDetected(c),
                        SyncEvent::ConflictResolved {
                            conflict_id,
                            status,
                        } => IpcEvent::ConflictResolved {
                            conflict_id,
                            status,
                        },
                        SyncEvent::DeletionPending(rec) => IpcEvent::DeletionPending(rec),
                        SyncEvent::DeletionResolved {
                            deletion_id,
                            restored,
                        } => IpcEvent::DeletionResolved {
                            deletion_id,
                            restored,
                        },
                    };
                    let _ = tx.send(mapped);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[async_trait]
impl DaemonService for DaemonController {
    async fn handle_request(&self, req: IpcRequest) -> IpcResponse {
        match self.dispatch(req).await {
            Ok(resp) => resp,
            Err(e) => IpcResponse::Error {
                message: e.to_string(),
            },
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent> {
        self.events.subscribe()
    }
}

impl DaemonController {
    async fn dispatch(&self, req: IpcRequest) -> CoreResult<IpcResponse> {
        match req {
            IpcRequest::Ping => Ok(IpcResponse::Pong),
            IpcRequest::SubscribeEvents => Ok(IpcResponse::Subscribed),
            IpcRequest::Status { account_id } => {
                let mut accounts = Vec::new();
                for rt in self.resolve_targets(account_id.as_deref())? {
                    let st = rt.engine.tracker().state();
                    let meta = rt.store.sync_meta()?;
                    let pending_uploads = rt.store.list_pending_uploads()?.len();
                    let open_conflicts = rt.store.list_open_conflicts()?.len();
                    let pending_deletions = rt.store.list_pending_deletions()?.len();
                    let cache_stats = rt.cache.stats()?;
                    accounts.push(AccountStatus {
                        account_id: rt.account_id.clone(),
                        email: meta.as_ref().map(|m| m.email.clone()).unwrap_or_default(),
                        mount_point: rt.mount_point().to_string_lossy().into_owned(),
                        online: st.online,
                        paused: st.paused,
                        syncing: st.syncing,
                        last_sync_at: st.last_sync_at,
                        last_error: st.last_error,
                        quota_limit: meta.as_ref().and_then(|m| m.quota_limit),
                        quota_usage: meta.as_ref().map(|m| m.quota_usage).unwrap_or(0),
                        pending_uploads,
                        open_conflicts,
                        pending_deletions,
                        cached_bytes: cache_stats.total_bytes,
                    });
                }
                Ok(IpcResponse::Status { accounts })
            }
            IpcRequest::ListDir { account_id, path } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                let dir = rt
                    .store
                    .resolve_path(&path)?
                    .ok_or_else(|| CoreError::NotFound(format!("path '{path}'")))?;
                let children = rt.store.list_children(dir.inode)?;
                let mut entries = Vec::with_capacity(children.len());
                for c in children {
                    let full_path = rt.store.inode_to_path(c.inode)?;
                    let fallback_link = (!c.is_local_only_id() && c.kind != NodeKind::VirtualFolder)
                        .then(|| format!("https://drive.google.com/open?id={}", c.remote_id));
                    entries.push(NodeSummary {
                        inode: c.inode,
                        name: c.display_name,
                        path: full_path,
                        kind: c.kind,
                        size: c.size,
                        local_state: c.local_state,
                        pinned: c.pinned,
                        dirty: c.dirty,
                        read_only: c.read_only,
                        web_view_link: c.web_view_link.or(fallback_link),
                        mtime: c.mtime,
                    });
                }
                Ok(IpcResponse::DirListing { entries })
            }
            IpcRequest::Pin {
                account_id,
                path,
                recursive,
            } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                let node = rt
                    .store
                    .resolve_path(&path)?
                    .ok_or_else(|| CoreError::NotFound(format!("path '{path}'")))?;
                let files = rt.store.set_pinned(node.inode, true, recursive)?;
                let affected = files.len();
                if !files.is_empty() {
                    let engine = rt.engine.clone();
                    let account_id = rt.account_id.clone();
                    tokio::spawn(async move {
                        if let Err(e) = engine.hydrate_pinned(&files).await {
                            warn!(account = %account_id, error = %e, "background pin hydration failed");
                        }
                    });
                }
                Ok(IpcResponse::PinnedCount {
                    affected_files: affected,
                })
            }
            IpcRequest::Unpin {
                account_id,
                path,
                recursive,
            } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                let node = rt
                    .store
                    .resolve_path(&path)?
                    .ok_or_else(|| CoreError::NotFound(format!("path '{path}'")))?;
                let files = rt.store.set_pinned(node.inode, false, recursive)?;
                Ok(IpcResponse::PinnedCount {
                    affected_files: files.len(),
                })
            }
            IpcRequest::Transfers { account_id } => {
                let mut transfers = Vec::new();
                for rt in self.resolve_targets(account_id.as_deref())? {
                    transfers.extend(rt.engine.tracker().list_transfers());
                }
                Ok(IpcResponse::Transfers { transfers })
            }
            IpcRequest::Conflicts { account_id } => {
                let mut conflicts = Vec::new();
                for rt in self.resolve_targets(account_id.as_deref())? {
                    conflicts.extend(rt.store.list_open_conflicts()?);
                }
                Ok(IpcResponse::Conflicts { conflicts })
            }
            IpcRequest::ResolveConflict {
                account_id,
                conflict_id,
                resolution,
            } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                rt.engine.resolve_conflict(conflict_id, resolution).await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::CacheStats { account_id } => {
                let mut stats = Vec::new();
                for rt in self.resolve_targets(account_id.as_deref())? {
                    let s = rt.cache.stats()?;
                    stats.push(CacheStatsReport {
                        account_id: rt.account_id.clone(),
                        total_bytes: s.total_bytes,
                        chunk_count: s.chunk_count,
                        pinned_bytes: s.pinned_bytes,
                        dirty_bytes: s.dirty_bytes,
                        evictable_bytes: s.evictable_bytes,
                        high_watermark_bytes: rt.cache.high_watermark(),
                        low_watermark_bytes: rt.cache.low_watermark(),
                    });
                }
                Ok(IpcResponse::CacheStats { stats })
            }
            IpcRequest::CachePrune {
                account_id,
                target_bytes,
            } => {
                let mut freed_bytes = 0u64;
                let mut removed_chunks = 0usize;
                for rt in self.resolve_targets(account_id.as_deref())? {
                    let target = target_bytes.unwrap_or_else(|| rt.cache.low_watermark());
                    let (f, r) = rt.cache.prune_to(target).await?;
                    freed_bytes += f;
                    removed_chunks += r;
                }
                Ok(IpcResponse::Pruned(PruneResult {
                    freed_bytes,
                    removed_chunks,
                }))
            }
            IpcRequest::SetCacheLimits {
                high_watermark_bytes,
                low_watermark_bytes,
            } => {
                if low_watermark_bytes > high_watermark_bytes {
                    return Err(CoreError::InvalidConfig(
                        "low watermark must be <= high watermark".into(),
                    ));
                }
                for rt in self.resolve_targets(None)? {
                    rt.cache
                        .set_watermarks(high_watermark_bytes, low_watermark_bytes)?;
                }
                let updated_cfg = {
                    let mut cfg = self.config.lock().unwrap();
                    cfg.cache_high_watermark_bytes = high_watermark_bytes;
                    cfg.cache_low_watermark_bytes = low_watermark_bytes;
                    cfg.clone()
                };
                if let Some(ref path) = self.config_path {
                    updated_cfg.save(path)?;
                }
                Ok(IpcResponse::Ok)
            }
            IpcRequest::ReloadConfig => {
                self.reload_config().await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::SyncNow { account_id } => {
                for rt in self.resolve_targets(account_id.as_deref())? {
                    rt.engine.poll_once().await?;
                    rt.engine.drain_uploads().await?;
                }
                Ok(IpcResponse::Ok)
            }
            IpcRequest::SetPaused { account_id, paused } => {
                for rt in self.resolve_targets(account_id.as_deref())? {
                    rt.engine.tracker().set_paused(paused);
                }
                Ok(IpcResponse::Ok)
            }
            IpcRequest::MoveMount {
                account_id,
                new_mount_point,
            } => {
                self.move_mount(account_id.as_deref(), PathBuf::from(new_mount_point))
                    .await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::PendingDeletions { account_id } => {
                let mut deletions = Vec::new();
                for rt in self.resolve_targets(account_id.as_deref())? {
                    deletions.extend(rt.store.list_pending_deletions()?);
                }
                Ok(IpcResponse::PendingDeletions { deletions })
            }
            IpcRequest::ResolveDeletion {
                account_id,
                deletion_id,
                action,
            } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                rt.engine
                    .resolve_pending_deletion(deletion_id, action)
                    .await?;
                Ok(IpcResponse::Ok)
            }
        }
    }
}

fn expand_tilde_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if s == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    path.to_path_buf()
}

/// Scans an **unmounted** mount point directory for real files/folders created while
/// `drivevfsd` was stopped, stages them into the local dirty cache, enqueues upload jobs,
/// and removes the ingested entries so FUSE can mount cleanly onto an empty directory.
pub async fn ingest_offline_mount_files(rt: &AccountRuntime) -> CoreResult<usize> {
    let root_dir = rt.mount_point();
    if !root_dir.exists() || !root_dir.is_dir() {
        return Ok(0);
    }
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    collect_offline_entries(&root_dir, &root_dir, &mut dirs, &mut files)?;
    if dirs.is_empty() && files.is_empty() {
        return Ok(0);
    }

    dirs.sort_by_key(|p| p.components().count());
    for rel_dir in &dirs {
        let _ = ensure_store_folder(&rt.store, rel_dir)?;
    }

    let now = Utc::now().timestamp();
    let mut ingested = 0usize;
    for rel_file in &files {
        let abs_path = root_dir.join(rel_file);
        let Some(name) = rel_file.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let parent_inode = match rel_file.parent() {
            Some(p) if !p.as_os_str().is_empty() => ensure_store_folder(&rt.store, p)?,
            _ => ROOT_INODE,
        };
        let existing = rt.store.lookup_child(parent_inode, name)?;
        let node = if let Some(ex) = existing {
            if ex.kind != NodeKind::File || ex.read_only {
                continue;
            }
            ex
        } else {
            rt.store
                .create_local_node(parent_inode, name, NodeKind::File, "application/octet-stream")?
        };

        let staging = rt.cache.dirty_staging_path(node.inode, node.generation);
        if let Some(parent) = staging.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&abs_path, &staging)?;
        let (size, md5_hex, staging_path) = rt.cache.finalize_dirty(node.inode)?;
        let mtime = std::fs::metadata(&abs_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(now);
        rt.store
            .mark_dirty(node.inode, size, mtime, Some(&md5_hex))?;
        rt.store.cancel_content_uploads_for_inode(node.inode)?;

        let (op_kind, payload) = if node.is_local_only_id() {
            (
                UploadOpKind::CreateFile,
                json!({
                    "parent_inode": parent_inode,
                    "name": node.name,
                    "mime_type": node.mime_type,
                    "total_size": size,
                    "staging_path": staging_path.to_string_lossy(),
                    "local_md5": md5_hex,
                    "mtime": mtime,
                }),
            )
        } else {
            (
                UploadOpKind::UpdateContent,
                json!({
                    "remote_id": node.remote_id,
                    "name": node.name,
                    "mime_type": node.mime_type,
                    "total_size": size,
                    "staging_path": staging_path.to_string_lossy(),
                    "local_md5": md5_hex,
                    "mtime": mtime,
                    "base_revision_id": node.revision_id,
                    "base_md5": node.md5,
                }),
            )
        };
        rt.store
            .enqueue_upload(node.inode, op_kind, &payload.to_string())?;
        let _ = std::fs::remove_file(&abs_path);
        ingested += 1;
    }

    for rel_dir in dirs.into_iter().rev() {
        let _ = std::fs::remove_dir(root_dir.join(rel_dir));
    }
    if ingested > 0 {
        rt.sync_notify.notify_one();
    }
    Ok(ingested)
}

fn collect_offline_entries(
    base: &Path,
    dir: &Path,
    out_dirs: &mut Vec<PathBuf>,
    out_files: &mut Vec<PathBuf>,
) -> CoreResult<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(base) else {
            continue;
        };
        if ftype.is_dir() {
            out_dirs.push(rel.to_path_buf());
            collect_offline_entries(base, &path, out_dirs, out_files)?;
        } else if ftype.is_file() {
            out_files.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn ensure_store_folder(store: &Store, rel_dir: &Path) -> CoreResult<u64> {
    let mut parent = ROOT_INODE;
    for comp in rel_dir.components() {
        let Some(name) = comp.as_os_str().to_str() else {
            continue;
        };
        if let Some(existing) = store.lookup_child(parent, name)? {
            parent = existing.inode;
        } else {
            let folder = store.create_local_node(
                parent,
                name,
                NodeKind::Folder,
                "application/vnd.google-apps.folder",
            )?;
            let payload = json!({
                "parent_inode": parent,
                "name": folder.name,
            });
            store.enqueue_upload(folder.inode, UploadOpKind::CreateFolder, &payload.to_string())?;
            parent = folder.inode;
        }
    }
    Ok(parent)
}
