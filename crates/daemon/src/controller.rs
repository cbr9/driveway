use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use fuse3::raw::MountHandle;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use drivevfs_cache::BlockCache;
use drivevfs_core::config::{AccountConfig, Config};
use drivevfs_core::credentials::{CredentialStore, FileCredentialStore};
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::model::NodeKind;
use drivevfs_gdrive::{
    build_http_client_for_url, GDriveClient, KeyringCredentialStore, RetryPolicy, TokenManager,
};
use drivevfs_ipc::{
    AccountStatus, CacheStatsReport, DaemonService, IpcEvent, IpcRequest, IpcResponse,
    NodeSummary, PruneResult,
};
use drivevfs_store::Store;
use drivevfs_sync::{SyncEngine, SyncEvent, TransferTracker};
use drivevfs_vfs::{cleanup_stale_mount, mount_unprivileged, DriveFs};

pub struct AccountRuntime {
    pub account_id: String,
    pub mount_point: PathBuf,
    pub read_only: bool,
    pub store: Store,
    pub cache: Arc<BlockCache>,
    pub engine: Arc<SyncEngine>,
    pub fs: DriveFs,
    pub sync_notify: Arc<Notify>,
    cancel: CancellationToken,
    mount_handle: Mutex<Option<MountHandle>>,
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
            info!(account = %rt.account_id, mount_point = ?rt.mount_point, "mounting fuse3 filesystem");
            cleanup_stale_mount(&rt.mount_point);
            match mount_unprivileged(rt.fs.clone(), &rt.mount_point, rt.read_only).await {
                Ok(handle) => {
                    *rt.mount_handle.lock().await = Some(handle);
                }
                Err(e) => {
                    warn!(account = %rt.account_id, mount_point = ?rt.mount_point, error = %e, "failed mounting account; continuing with remaining accounts");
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
                info!(account = %rt.account_id, mount_point = ?rt.mount_point, "unmounting fuse3 filesystem");
                if let Err(e) = handle.unmount().await {
                    warn!(account = %rt.account_id, error = %e, "unmount error");
                }
            }
        }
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
                cleanup_stale_mount(&rt.mount_point);
                match mount_unprivileged(rt.fs.clone(), &rt.mount_point, rt.read_only).await {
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
        tracker,
    ));
    let fs = DriveFs::new(
        store.clone(),
        cache.clone(),
        sync_notify.clone(),
        acc.read_only,
        uid,
        gid,
    );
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
        mount_point: acc.mount_point.clone(),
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
                    let cache_stats = rt.cache.stats()?;
                    accounts.push(AccountStatus {
                        account_id: rt.account_id.clone(),
                        email: meta.as_ref().map(|m| m.email.clone()).unwrap_or_default(),
                        mount_point: rt.mount_point.to_string_lossy().into_owned(),
                        online: st.online,
                        paused: st.paused,
                        syncing: st.syncing,
                        last_sync_at: st.last_sync_at,
                        last_error: st.last_error,
                        quota_limit: meta.as_ref().and_then(|m| m.quota_limit),
                        quota_usage: meta.as_ref().map(|m| m.quota_usage).unwrap_or(0),
                        pending_uploads,
                        open_conflicts,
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
        }
    }
}
