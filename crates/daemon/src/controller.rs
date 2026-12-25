use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use drivevfs_cache::BlockCache;
use drivevfs_core::config::{AccountConfig, Config, VfsBackend};
use drivevfs_core::credentials::{CredentialStore, FileCredentialStore};
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::provider::CloudProvider;
use drivevfs_ipc::{
    AccountStatus, CacheStatsReport, DaemonService, IpcEvent, IpcRequest, IpcResponse,
    NodeSummary, PruneResult,
};
use drivevfs_provider_gdrive::{
    build_http_client_for_url, GDriveProvider, KeyringCredentialStore, RetryPolicy, TokenManager,
};
use drivevfs_store::Store;
use drivevfs_sync::{SyncEngine, SyncEvent, TransferTracker};
use drivevfs_vfs::{mount_vfs, DriveNfs, VfsMountHandle};

pub struct AccountRuntime {
    pub account_id: String,
    pub mount_point: PathBuf,
    pub read_only: bool,
    pub vfs_backend: VfsBackend,
    pub uid: u32,
    pub gid: u32,
    pub store: Store,
    pub cache: Arc<BlockCache>,
    pub engine: Arc<SyncEngine>,
    pub fs: DriveNfs,
    pub sync_notify: Arc<Notify>,
    mount_handle: Mutex<Option<VfsMountHandle>>,
}

pub struct DaemonController {
    accounts: HashMap<String, Arc<AccountRuntime>>,
    ordered_ids: Vec<String>,
    events: broadcast::Sender<IpcEvent>,
}

impl DaemonController {
    pub fn from_config(
        cfg: &Config,
        retry_policy: RetryPolicy,
        override_creds: Option<Arc<dyn CredentialStore>>,
    ) -> CoreResult<Self> {
        let (events, _) = broadcast::channel(512);
        let mut accounts = HashMap::new();
        let mut ordered_ids = Vec::new();
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };

        for acc in &cfg.accounts {
            let creds: Arc<dyn CredentialStore> = if let Some(ref c) = override_creds {
                c.clone()
            } else if acc.use_file_keyring {
                Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
            } else {
                Arc::new(KeyringCredentialStore::new())
            };

            let runtime = build_account_runtime(cfg, acc, creds, retry_policy.clone(), uid, gid)?;
            bridge_events(runtime.engine.tracker().subscribe(), events.clone());
            ordered_ids.push(acc.id.clone());
            accounts.insert(acc.id.clone(), Arc::new(runtime));
        }

        Ok(Self {
            accounts,
            ordered_ids,
            events,
        })
    }

    pub fn account(&self, id: &str) -> Option<Arc<AccountRuntime>> {
        self.accounts.get(id).cloned()
    }

    pub fn account_ids(&self) -> &[String] {
        &self.ordered_ids
    }

    fn resolve_targets(&self, account_id: Option<&str>) -> CoreResult<Vec<Arc<AccountRuntime>>> {
        if let Some(id) = account_id {
            let rt = self
                .accounts
                .get(id)
                .ok_or_else(|| CoreError::NotFound(format!("unknown account '{id}'")))?;
            return Ok(vec![rt.clone()]);
        }
        Ok(self
            .ordered_ids
            .iter()
            .filter_map(|id| self.accounts.get(id).cloned())
            .collect())
    }

    fn resolve_one(&self, account_id: Option<&str>) -> CoreResult<Arc<AccountRuntime>> {
        if let Some(id) = account_id {
            return self
                .accounts
                .get(id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound(format!("unknown account '{id}'")));
        }
        let first = self
            .ordered_ids
            .first()
            .ok_or_else(|| CoreError::InvalidConfig("no accounts configured".into()))?;
        self.accounts
            .get(first)
            .cloned()
            .ok_or_else(|| CoreError::InvalidConfig("no accounts configured".into()))
    }

    pub async fn initial_sync_all(&self) {
        for id in &self.ordered_ids {
            if let Some(rt) = self.accounts.get(id) {
                let needs_sync = rt
                    .store
                    .sync_meta()
                    .ok()
                    .flatten()
                    .and_then(|m| m.start_page_token)
                    .is_none();
                if needs_sync {
                    if let Err(e) = rt.engine.full_sync().await {
                        warn!(account = %id, error = %e, "initial full_sync failed");
                    }
                }
            }
        }
    }

    pub async fn mount_all(&self) -> CoreResult<()> {
        for id in &self.ordered_ids {
            if let Some(rt) = self.accounts.get(id) {
                info!(
                    account = %id,
                    mount_point = ?rt.mount_point,
                    backend = ?rt.vfs_backend.resolve(),
                    "mounting vfs filesystem"
                );
                let handle = mount_vfs(
                    rt.vfs_backend,
                    rt.fs.clone(),
                    &rt.mount_point,
                    rt.read_only,
                    rt.uid,
                    rt.gid,
                )
                .await?;
                *rt.mount_handle.lock().await = Some(handle);
            }
        }
        Ok(())
    }

    pub async fn unmount_all(&self) {
        for id in &self.ordered_ids {
            if let Some(rt) = self.accounts.get(id) {
                if let Some(handle) = rt.mount_handle.lock().await.take() {
                    info!(account = %id, mount_point = ?rt.mount_point, "unmounting vfs filesystem");
                    if let Err(e) = handle.unmount().await {
                        warn!(account = %id, error = %e, "unmount error");
                    }
                }
            }
        }
    }

    pub fn run_all_background(&self, cancel: CancellationToken) {
        for id in &self.ordered_ids {
            if let Some(rt) = self.accounts.get(id) {
                rt.engine.clone().run_background(cancel.clone());
            }
        }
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
    let provider: Arc<dyn CloudProvider> = Arc::new(GDriveProvider::new(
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
        provider.clone(),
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
        provider,
        sync_notify.clone(),
        tracker,
    ));
    let fs = DriveNfs::new(
        store.clone(),
        cache.clone(),
        sync_notify.clone(),
        acc.read_only,
        uid,
        gid,
    );

    Ok(AccountRuntime {
        account_id: acc.id.clone(),
        mount_point: acc.mount_point.clone(),
        read_only: acc.read_only,
        vfs_backend: cfg.vfs_backend,
        uid,
        gid,
        store,
        cache,
        engine,
        fs,
        sync_notify,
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
                rt.engine.hydrate_pinned(&files).await?;
                Ok(IpcResponse::PinnedCount {
                    affected_files: files.len(),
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
                for rt in self.resolve_targets(None)? {
                    rt.cache
                        .set_watermarks(high_watermark_bytes, low_watermark_bytes)?;
                }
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
