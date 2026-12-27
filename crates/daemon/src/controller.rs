use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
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

use driveway_cache::BlockCache;
use driveway_core::config::{
    default_backup_remote_path, expand_tilde_path, inspect_config_path, make_backup_id,
    move_dir_contents, AccountConfig, BackupFolderConfig, Config,
};
use driveway_core::credentials::{CredentialStore, FileCredentialStore};
use driveway_core::error::{CoreError, CoreResult};
use driveway_core::ignore::{default_backup_excludes, is_excluded};
use driveway_core::mime::{drive_web_url, infer_mime_type};
use driveway_core::model::{NodeKind, ROOT_INODE};
use driveway_core::throttle::BandwidthLimiter;
use driveway_gdrive::{
    build_http_client_for_url, GDriveClient, KeyringCredentialStore, RetryPolicy, TokenManager,
};
use driveway_ipc::{
    AccountStatus, BackupFolderStatus, CacheStatsReport, ConfigInfo, DaemonService, IpcEvent,
    IpcRequest, IpcResponse, NodeSummary, PruneResult,
};
use driveway_store::{BackupFileRow, NodeRow, Store, UploadOpKind};
use driveway_sync::{SyncEngine, SyncEvent, TransferTracker};
use driveway_vfs::{cleanup_stale_mount, mount_unprivileged, DriveFs};

type BackupMetaMap = HashMap<String, (Option<i64>, Option<String>)>;

pub struct AccountRuntime {
    pub account_id: String,
    mount_point: RwLock<PathBuf>,
    pub read_only: bool,
    confirm_deletions: Arc<AtomicBool>,
    backup_folders: RwLock<Vec<BackupFolderConfig>>,
    backup_meta: RwLock<BackupMetaMap>,
    backup_scan_lock: Mutex<()>,
    backup_watch_reload: Arc<Notify>,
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

    pub fn backup_folders(&self) -> Vec<BackupFolderConfig> {
        self.backup_folders.read().unwrap().clone()
    }

    pub fn set_backup_folders(&self, list: Vec<BackupFolderConfig>) {
        *self.backup_folders.write().unwrap() = list;
        self.backup_watch_reload.notify_one();
    }

    pub fn confirm_deletions(&self) -> bool {
        self.confirm_deletions.load(Ordering::Relaxed)
    }

    pub fn set_confirm_deletions(&self, confirm: bool) {
        self.confirm_deletions.store(confirm, Ordering::Relaxed);
        self.fs.set_confirm_deletions(confirm);
    }

    fn backup_status(&self, cfg: &BackupFolderConfig) -> BackupFolderStatus {
        let tracked_files = self.store.count_backup_files(&cfg.id).unwrap_or(0);
        let (last_scan_at, last_error) = self
            .backup_meta
            .read()
            .unwrap()
            .get(&cfg.id)
            .cloned()
            .unwrap_or((None, None));
        BackupFolderStatus {
            id: cfg.id.clone(),
            account_id: self.account_id.clone(),
            local_path: cfg.local_path.to_string_lossy().into_owned(),
            remote_path: cfg.remote_path.clone(),
            enabled: cfg.enabled,
            mirror_deletions: cfg.mirror_deletions,
            tracked_files,
            last_scan_at,
            last_error,
            excludes: cfg.excludes.clone(),
        }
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
        let (uid, gid) = driveway_core::sys::current_uid_gid();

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

    pub fn config_info(&self) -> ConfigInfo {
        let cfg = self.config.lock().unwrap();
        let status = match self.config_path {
            Some(ref path) => inspect_config_path(path),
            None => driveway_core::config::ConfigStatus {
                config_path: String::new(),
                resolved_path: None,
                read_only: false,
                nix_managed: false,
                reason: None,
            },
        };
        ConfigInfo {
            config_path: status.config_path,
            resolved_path: status.resolved_path,
            read_only: status.read_only,
            nix_managed: status.nix_managed,
            reason: status.reason,
            cache_dir: cfg.cache_dir.to_string_lossy().into_owned(),
            data_dir: cfg.data_dir.to_string_lossy().into_owned(),
            managed_theme: cfg.theme.clone(),
        }
    }

    fn ensure_config_writable(&self) -> CoreResult<()> {
        if let Some(ref path) = self.config_path {
            let status = inspect_config_path(path);
            if status.read_only {
                return Err(CoreError::ReadOnlyConfig(
                    status
                        .reason
                        .unwrap_or_else(|| "configuration file is read-only".into()),
                ));
            }
        }
        Ok(())
    }

    pub async fn move_mount(
        &self,
        account_id: Option<&str>,
        raw_new_mount: PathBuf,
    ) -> CoreResult<PathBuf> {
        self.ensure_config_writable()?;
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

    pub async fn move_cache(&self, raw_new_cache_dir: PathBuf) -> CoreResult<PathBuf> {
        self.ensure_config_writable()?;
        let new_path = expand_tilde_path(&raw_new_cache_dir);
        if new_path.as_os_str().is_empty() {
            return Err(CoreError::InvalidConfig(
                "new cache directory cannot be empty".into(),
            ));
        }
        let old_cache_dir = self.config.lock().unwrap().cache_dir.clone();
        if new_path == old_cache_dir {
            return Ok(new_path);
        }
        if new_path.exists() && !new_path.is_dir() {
            return Err(CoreError::InvalidConfig(format!(
                "{} exists and is not a directory",
                new_path.display()
            )));
        }
        if new_path.starts_with(&old_cache_dir) {
            return Err(CoreError::InvalidConfig(
                "new cache directory cannot be inside the current cache directory".into(),
            ));
        }
        let targets = self.resolve_targets(None)?;
        for rt in &targets {
            let mnt_raw = rt.mount_point();
            let mnt = std::fs::canonicalize(&mnt_raw).unwrap_or(mnt_raw);
            let new_canon = std::fs::canonicalize(&new_path).unwrap_or_else(|_| new_path.clone());
            if new_canon.starts_with(&mnt) || mnt.starts_with(&new_canon) {
                return Err(CoreError::InvalidConfig(format!(
                    "cache directory {} cannot overlap Google Drive mount point {}",
                    new_path.display(),
                    mnt.display()
                )));
            }
        }

        let prev_paused: Vec<(Arc<AccountRuntime>, bool)> = targets
            .iter()
            .map(|rt| {
                let was = rt.engine.tracker().is_paused();
                rt.engine.tracker().set_paused(true);
                (rt.clone(), was)
            })
            .collect();

        let move_res: CoreResult<()> = async {
            std::fs::create_dir_all(&new_path)?;
            for rt in &targets {
                let _backup_guard = rt.backup_scan_lock.lock().await;
                let _ = rt.cache.flush_touches().await;
                let old_acc_cache = rt.cache.cache_dir();
                let new_acc_cache = new_path.join("accounts").join(&rt.account_id);
                let old_bg = old_acc_cache.clone();
                let new_bg = new_acc_cache.clone();
                tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                    std::fs::create_dir_all(&new_bg)?;
                    if old_bg.exists() && old_bg != new_bg {
                        move_dir_contents(&old_bg, &new_bg)?;
                        let _ = std::fs::remove_dir(&old_bg);
                    }
                    Ok(())
                })
                .await
                .map_err(|e| CoreError::Other(format!("cache move task failed: {e}")))??;

                rt.cache.set_cache_dir(new_acc_cache.clone())?;
                rt.store.rewrite_cache_path_prefix(
                    &old_acc_cache.to_string_lossy(),
                    &new_acc_cache.to_string_lossy(),
                )?;
            }
            let _ = std::fs::remove_dir(old_cache_dir.join("accounts"));
            let _ = std::fs::remove_dir(&old_cache_dir);
            Ok(())
        }
        .await;

        for (rt, was_paused) in prev_paused {
            rt.engine.tracker().set_paused(was_paused);
        }
        move_res?;

        let updated_cfg = {
            let mut cfg = self.config.lock().unwrap();
            cfg.cache_dir = new_path.clone();
            cfg.clone()
        };
        if let Some(ref path) = self.config_path {
            updated_cfg.save(path)?;
        }
        let _ = self.events.send(IpcEvent::AccountsChanged);
        Ok(new_path)
    }

    pub fn run_all_background(self: &Arc<Self>, cancel: CancellationToken) {
        *self.background_cancel.lock().unwrap() = Some(cancel.clone());
        let targets = self.resolve_targets(None).unwrap_or_default();
        for rt in targets {
            spawn_account_background(&rt, &cancel);
        }
        let ctrl = self.clone();
        crate::system_events::spawn_system_wake_listener(cancel, move |reason| {
            info!(reason, "waking sync and uploads after system event");
            if let Ok(list) = ctrl.resolve_targets(None) {
                for rt in list {
                    if !rt.engine.tracker().is_paused() {
                        rt.engine.wake_poll();
                        rt.sync_notify.notify_one();
                    }
                }
            }
        });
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
                    rt.set_confirm_deletions(acc.confirm_deletions);
                    rt.engine
                        .set_shared_options(acc.include_shared_drives, acc.include_shared_with_me);
                    rt.engine
                        .set_poll_interval_secs(new_cfg.poll_interval_secs.max(5));
                    rt.engine.set_upload_limit_kbps(new_cfg.max_upload_kbps);
                    rt.cache.set_download_limit_kbps(new_cfg.max_download_kbps);
                    rt.set_backup_folders(acc.backup_folders.clone());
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

    pub fn list_backups(&self, account_id: Option<&str>) -> CoreResult<Vec<BackupFolderStatus>> {
        let mut out = Vec::new();
        for rt in self.resolve_targets(account_id)? {
            for b in rt.backup_folders() {
                out.push(rt.backup_status(&b));
            }
        }
        Ok(out)
    }

    pub async fn add_backup(
        &self,
        account_id: Option<&str>,
        raw_local_path: PathBuf,
        remote_path: Option<String>,
        mirror_deletions: bool,
        excludes: Option<Vec<String>>,
    ) -> CoreResult<BackupFolderStatus> {
        self.ensure_config_writable()?;
        let rt = self.resolve_one(account_id)?;
        let expanded = expand_tilde_path(&raw_local_path);
        let local_path = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        if !local_path.exists() || !local_path.is_dir() {
            return Err(CoreError::InvalidConfig(format!(
                "backup folder does not exist or is not a directory: {}",
                local_path.display()
            )));
        }
        for other in self.resolve_targets(None)? {
            let mnt_raw = other.mount_point();
            let mnt = std::fs::canonicalize(&mnt_raw).unwrap_or(mnt_raw);
            if local_path.starts_with(&mnt) || mnt.starts_with(&local_path) {
                return Err(CoreError::InvalidConfig(format!(
                    "backup folder {} cannot overlap Google Drive mount point {}",
                    local_path.display(),
                    mnt.display()
                )));
            }
        }

        let mut list = rt.backup_folders();
        if list.iter().any(|b| b.local_path == local_path) {
            return Err(CoreError::InvalidConfig(format!(
                "folder is already backed up: {}",
                local_path.display()
            )));
        }
        let existing_ids: Vec<String> = list.iter().map(|b| b.id.clone()).collect();
        let id = make_backup_id(&local_path, &existing_ids);
        let norm_remote = remote_path
            .filter(|s| !s.trim().is_empty())
            .map(|s| normalize_remote_path(&s))
            .unwrap_or_else(|| default_backup_remote_path(&local_path));
        let cfg_entry = BackupFolderConfig {
            id,
            local_path,
            remote_path: norm_remote,
            enabled: true,
            mirror_deletions,
            excludes: excludes.unwrap_or_else(default_backup_excludes),
        };
        list.push(cfg_entry.clone());
        rt.set_backup_folders(list.clone());
        self.persist_account_backups(&rt.account_id, list)?;

        let status = rt.backup_status(&cfg_entry);
        let _ = self.events.send(IpcEvent::BackupsChanged);

        let rt_bg = rt.clone();
        tokio::spawn(async move {
            if let Err(e) = scan_account_backups(&rt_bg).await {
                warn!(account = %rt_bg.account_id, error = %e, "initial backup scan failed");
            }
        });

        Ok(status)
    }

    pub fn update_backup(
        &self,
        account_id: Option<&str>,
        backup_id: &str,
        remote_path: Option<String>,
        mirror_deletions: Option<bool>,
        excludes: Option<Vec<String>>,
    ) -> CoreResult<BackupFolderStatus> {
        self.ensure_config_writable()?;
        let rt = self.resolve_one(account_id)?;
        let mut list = rt.backup_folders();
        let entry = list
            .iter_mut()
            .find(|b| b.id == backup_id)
            .ok_or_else(|| CoreError::NotFound(format!("unknown backup '{backup_id}'")))?;
        if let Some(rp) = remote_path.filter(|s| !s.trim().is_empty()) {
            entry.remote_path = normalize_remote_path(&rp);
        }
        if let Some(md) = mirror_deletions {
            entry.mirror_deletions = md;
        }
        if let Some(ex) = excludes {
            entry.excludes = ex;
        }
        let updated = entry.clone();
        rt.set_backup_folders(list.clone());
        self.persist_account_backups(&rt.account_id, list)?;
        let _ = self.events.send(IpcEvent::BackupsChanged);
        Ok(rt.backup_status(&updated))
    }

    pub fn remove_backup(&self, account_id: Option<&str>, backup_id: &str) -> CoreResult<()> {
        self.ensure_config_writable()?;
        let rt = self.resolve_one(account_id)?;
        let mut list = rt.backup_folders();
        let before = list.len();
        list.retain(|b| b.id != backup_id);
        if list.len() == before {
            return Err(CoreError::NotFound(format!("unknown backup '{backup_id}'")));
        }
        rt.set_backup_folders(list.clone());
        rt.backup_meta.write().unwrap().remove(backup_id);
        rt.store.delete_backup_files_for_backup(backup_id)?;
        self.persist_account_backups(&rt.account_id, list)?;
        let _ = self.events.send(IpcEvent::BackupsChanged);
        Ok(())
    }

    pub fn set_backup_enabled(
        &self,
        account_id: Option<&str>,
        backup_id: &str,
        enabled: bool,
    ) -> CoreResult<()> {
        self.ensure_config_writable()?;
        let rt = self.resolve_one(account_id)?;
        let mut list = rt.backup_folders();
        let entry = list
            .iter_mut()
            .find(|b| b.id == backup_id)
            .ok_or_else(|| CoreError::NotFound(format!("unknown backup '{backup_id}'")))?;
        entry.enabled = enabled;
        rt.set_backup_folders(list.clone());
        self.persist_account_backups(&rt.account_id, list)?;
        let _ = self.events.send(IpcEvent::BackupsChanged);
        Ok(())
    }

    pub async fn run_backups_now(&self, account_id: Option<&str>) -> CoreResult<()> {
        for rt in self.resolve_targets(account_id)? {
            let _ = scan_account_backups(&rt).await?;
            rt.engine.drain_uploads().await?;
        }
        let _ = self.events.send(IpcEvent::BackupsChanged);
        Ok(())
    }

    fn persist_account_backups(
        &self,
        account_id: &str,
        backups: Vec<BackupFolderConfig>,
    ) -> CoreResult<()> {
        let updated = {
            let mut cfg = self.config.lock().unwrap();
            if let Some(acc) = cfg.accounts.iter_mut().find(|a| a.id == account_id) {
                acc.backup_folders = backups;
            }
            cfg.clone()
        };
        if let Some(ref path) = self.config_path {
            updated.save(path)?;
        }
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
    let rt_watch = rt.clone();
    crate::watcher::spawn_backup_watcher(
        move || rt_watch.backup_folders(),
        rt.backup_watch_reload.clone(),
        rt.cancel.clone(),
        {
            let rt_cb = rt.clone();
            move || {
                let r = rt_cb.clone();
                tokio::spawn(async move {
                    if !r.engine.tracker().is_paused() {
                        if let Err(e) = scan_account_backups(&r).await {
                            warn!(account = %r.account_id, error = %e, "inotify backup scan failed");
                        }
                    }
                });
            }
        },
    );
    // Low-frequency safety fallback in case an inotify watch hit ENOSPC or missed an edge case.
    let rt_backup = rt.clone();
    let cancel_backup = rt.cancel.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(300));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel_backup.cancelled() => break,
                _ = ticker.tick() => {
                    if !rt_backup.engine.tracker().state().paused {
                        if let Err(e) = scan_account_backups(&rt_backup).await {
                            warn!(account = %rt_backup.account_id, error = %e, "periodic backup scan failed");
                        }
                    }
                }
            }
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
    let client_id = acc.resolved_oauth_client_id()?;
    let client_secret = acc.resolved_oauth_client_secret()?;
    let tokens = Arc::new(TokenManager::new(
        http.clone(),
        acc.oauth_base_url.clone(),
        client_id,
        client_secret,
        acc.id.clone(),
        creds,
    ));
    let client = Arc::new(GDriveClient::new(
        http,
        acc.api_base_url.clone(),
        tokens,
        retry_policy,
    ));
    let dl_limiter = Arc::new(BandwidthLimiter::new(
        cfg.max_download_kbps.saturating_mul(1024),
    ));
    let up_limiter = Arc::new(BandwidthLimiter::new(
        cfg.max_upload_kbps.saturating_mul(1024),
    ));
    let cache = Arc::new(
        BlockCache::new(
            cache_dir,
            cfg.chunk_size_bytes,
            cfg.cache_high_watermark_bytes,
            cfg.cache_low_watermark_bytes,
            store.clone(),
            client.clone(),
        )?
        .with_download_limiter(dl_limiter),
    );
    let sync_notify = Arc::new(Notify::new());
    let tracker = Arc::new(TransferTracker::new(acc.id.clone()));
    let engine = Arc::new(
        SyncEngine::new(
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
        )
        .with_upload_concurrency(cfg.upload_concurrency)
        .with_upload_limiter(up_limiter),
    );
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
        confirm_deletions: Arc::new(AtomicBool::new(acc.confirm_deletions)),
        backup_folders: RwLock::new(acc.backup_folders.clone()),
        backup_meta: RwLock::new(HashMap::new()),
        backup_scan_lock: Mutex::new(()),
        backup_watch_reload: Arc::new(Notify::new()),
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
                            auth_required: s.auth_required,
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
                        auth_required: st.auth_required,
                        last_sync_at: st.last_sync_at,
                        last_error: st.last_error,
                        quota_limit: meta.as_ref().and_then(|m| m.quota_limit),
                        quota_usage: meta.as_ref().map(|m| m.quota_usage).unwrap_or(0),
                        pending_uploads,
                        open_conflicts,
                        pending_deletions,
                        cached_bytes: cache_stats.total_bytes,
                        confirm_deletions: rt.confirm_deletions(),
                        include_shared_drives: rt.engine.include_shared_drives(),
                        include_shared_with_me: rt.engine.include_shared_with_me(),
                        poll_interval_secs: rt.engine.poll_interval_secs(),
                        max_upload_kbps: rt.engine.upload_limit_kbps(),
                        max_download_kbps: rt.cache.download_limit_kbps(),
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
                    entries.push(node_to_summary(&rt.store, c)?);
                }
                Ok(IpcResponse::DirListing { entries })
            }
            IpcRequest::Search {
                account_id,
                query,
                limit,
            } => {
                let rt = self.resolve_one(account_id.as_deref())?;
                let matches = rt.store.search_nodes(&query, limit.unwrap_or(50))?;
                let mut entries = Vec::with_capacity(matches.len());
                for c in matches {
                    entries.push(node_to_summary(&rt.store, c)?);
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
                self.ensure_config_writable()?;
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
            IpcRequest::MoveCache { new_cache_dir } => {
                self.move_cache(PathBuf::from(new_cache_dir)).await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::ConfigInfo => Ok(IpcResponse::ConfigInfo(self.config_info())),
            IpcRequest::ReloadConfig => {
                self.reload_config().await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::SyncNow { account_id } => {
                for rt in self.resolve_targets(account_id.as_deref())? {
                    let _ = scan_account_backups(&rt).await?;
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
            IpcRequest::ListBackups { account_id } => {
                let backups = self.list_backups(account_id.as_deref())?;
                Ok(IpcResponse::Backups { backups })
            }
            IpcRequest::AddBackup {
                account_id,
                local_path,
                remote_path,
                mirror_deletions,
                excludes,
            } => {
                let backup = self
                    .add_backup(
                        account_id.as_deref(),
                        PathBuf::from(local_path),
                        remote_path,
                        mirror_deletions,
                        excludes,
                    )
                    .await?;
                Ok(IpcResponse::BackupAdded { backup })
            }
            IpcRequest::UpdateBackup {
                account_id,
                backup_id,
                remote_path,
                mirror_deletions,
                excludes,
            } => {
                let backup = self.update_backup(
                    account_id.as_deref(),
                    &backup_id,
                    remote_path,
                    mirror_deletions,
                    excludes,
                )?;
                Ok(IpcResponse::BackupAdded { backup })
            }
            IpcRequest::RemoveBackup {
                account_id,
                backup_id,
            } => {
                self.remove_backup(account_id.as_deref(), &backup_id)?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::SetBackupEnabled {
                account_id,
                backup_id,
                enabled,
            } => {
                self.set_backup_enabled(account_id.as_deref(), &backup_id, enabled)?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::RunBackupsNow { account_id } => {
                self.run_backups_now(account_id.as_deref()).await?;
                Ok(IpcResponse::Ok)
            }
            IpcRequest::UpdateAccountSettings {
                account_id,
                confirm_deletions,
                include_shared_drives,
                include_shared_with_me,
                poll_interval_secs,
                max_upload_kbps,
                max_download_kbps,
            } => {
                self.ensure_config_writable()?;
                let rt = self.resolve_one(account_id.as_deref())?;
                if let Some(cd) = confirm_deletions {
                    rt.set_confirm_deletions(cd);
                }
                if include_shared_drives.is_some() || include_shared_with_me.is_some() {
                    let sd = include_shared_drives.unwrap_or_else(|| rt.engine.include_shared_drives());
                    let swm = include_shared_with_me.unwrap_or_else(|| rt.engine.include_shared_with_me());
                    rt.engine.set_shared_options(sd, swm);
                }
                if let Some(poll) = poll_interval_secs {
                    rt.engine.set_poll_interval_secs(poll.max(5));
                }
                if let Some(up) = max_upload_kbps {
                    rt.engine.set_upload_limit_kbps(up);
                }
                if let Some(dl) = max_download_kbps {
                    rt.cache.set_download_limit_kbps(dl);
                }

                let updated_cfg = {
                    let mut cfg = self.config.lock().unwrap();
                    if let Some(poll) = poll_interval_secs {
                        cfg.poll_interval_secs = poll.max(5);
                    }
                    if let Some(up) = max_upload_kbps {
                        cfg.max_upload_kbps = up;
                    }
                    if let Some(dl) = max_download_kbps {
                        cfg.max_download_kbps = dl;
                    }
                    if let Some(acc) = cfg.accounts.iter_mut().find(|a| a.id == rt.account_id) {
                        if let Some(cd) = confirm_deletions {
                            acc.confirm_deletions = cd;
                        }
                        if let Some(sd) = include_shared_drives {
                            acc.include_shared_drives = sd;
                        }
                        if let Some(swm) = include_shared_with_me {
                            acc.include_shared_with_me = swm;
                        }
                    }
                    cfg.clone()
                };
                if let Some(ref path) = self.config_path {
                    updated_cfg.save(path)?;
                }
                let _ = self.events.send(IpcEvent::AccountsChanged);
                Ok(IpcResponse::Ok)
            }
        }
    }
}

fn node_to_summary(store: &Store, c: NodeRow) -> CoreResult<NodeSummary> {
    let full_path = store.inode_to_path(c.inode)?;
    let cached_bytes = if c.kind == NodeKind::File {
        store
            .cached_bytes_for_inode(c.inode, c.generation)
            .unwrap_or(0)
    } else {
        0
    };
    let web_view_link = drive_web_url(c.kind, &c.remote_id, c.web_view_link.as_deref());
    Ok(NodeSummary {
        inode: c.inode,
        name: c.display_name,
        path: full_path,
        kind: c.kind,
        size: c.size,
        local_state: c.local_state,
        pinned: c.pinned,
        dirty: c.dirty,
        read_only: c.read_only,
        web_view_link,
        mtime: c.mtime,
        remote_id: c.remote_id,
        md5: c.md5,
        revision_id: c.revision_id,
        cached_bytes,
    })
}

/// Scans an **unmounted** mount point directory for real files/folders created while
/// `drivewayd` was stopped, stages them into the local dirty cache, enqueues upload jobs,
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
                .create_local_node(parent_inode, name, NodeKind::File, infer_mime_type(name))?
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

fn normalize_remote_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        "/Backups".to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn rel_path_key(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn file_md5_hex(path: &Path) -> CoreResult<String> {
    let mut f = std::fs::File::open(path)?;
    let mut ctx = md5::Context::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.consume(&buf[..n]);
    }
    Ok(format!("{:x}", ctx.compute()))
}

/// Scans enabled local backup folders for `rt` without modifying or deleting the originals.
/// Changed/new files are copied to dirty staging and queued for upload into `remote_path`.
pub async fn scan_account_backups(rt: &Arc<AccountRuntime>) -> CoreResult<usize> {
    if rt.read_only {
        return Ok(0);
    }
    let _scan_guard = rt.backup_scan_lock.lock().await;
    let enabled: Vec<BackupFolderConfig> = rt
        .backup_folders()
        .into_iter()
        .filter(|b| b.enabled)
        .collect();
    if enabled.is_empty() {
        return Ok(0);
    }

    let rt_bg = rt.clone();
    let queued = tokio::task::spawn_blocking(move || -> CoreResult<usize> {
        let now = Utc::now().timestamp();
        let mut total_queued = 0usize;

        for b in enabled {
            if !b.local_path.exists() || !b.local_path.is_dir() {
                rt_bg.backup_meta.write().unwrap().insert(
                    b.id.clone(),
                    (
                        Some(now),
                        Some(format!("folder unavailable: {}", b.local_path.display())),
                    ),
                );
                continue;
            }

            let mut _dirs = Vec::new();
            let mut files = Vec::new();
            if let Err(e) = collect_offline_entries(&b.local_path, &b.local_path, &mut _dirs, &mut files) {
                rt_bg
                    .backup_meta
                    .write()
                    .unwrap()
                    .insert(b.id.clone(), (Some(now), Some(e.to_string())));
                continue;
            }

            let remote_base = Path::new(b.remote_path.trim_start_matches('/'));
            let mut seen = HashSet::new();
            let mut folder_err: Option<String> = None;

            for rel_file in files {
                let Some(name) = rel_file.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let rel_key = rel_path_key(&rel_file);
                if rel_key.is_empty() || is_excluded(&rel_key, false, &b.excludes) {
                    continue;
                }
                seen.insert(rel_key.clone());

                let abs_path = b.local_path.join(&rel_file);
                let meta = match std::fs::metadata(&abs_path) {
                    Ok(m) => m,
                    Err(e) => {
                        folder_err = Some(e.to_string());
                        continue;
                    }
                };
                let size = meta.len();
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(now);

                let tracked = rt_bg.store.get_backup_file(&b.id, &rel_key)?;
                let tracked_live = tracked
                    .as_ref()
                    .and_then(|t| rt_bg.store.get_node(t.inode).ok().flatten())
                    .is_some_and(|n| !n.trashed);

                if let Some(ref tr) = tracked {
                    if tracked_live && tr.size == size && tr.mtime == mtime {
                        continue;
                    }
                }

                let md5_hex = match file_md5_hex(&abs_path) {
                    Ok(h) => h,
                    Err(e) => {
                        folder_err = Some(e.to_string());
                        continue;
                    }
                };
                if let Some(ref tr) = tracked {
                    if tracked_live && tr.md5 == md5_hex {
                        let _ = rt_bg.store.upsert_backup_file(&BackupFileRow {
                            backup_id: b.id.clone(),
                            rel_path: rel_key,
                            inode: tr.inode,
                            size,
                            mtime,
                            md5: md5_hex,
                            last_seen_at: now,
                        });
                        continue;
                    }
                }

                let parent_rel = match rel_file.parent() {
                    Some(p) if !p.as_os_str().is_empty() => remote_base.join(p),
                    _ => remote_base.to_path_buf(),
                };
                let parent_inode = ensure_store_folder(&rt_bg.store, &parent_rel)?;
                let existing = rt_bg.store.lookup_child(parent_inode, name)?;
                let node = if let Some(ex) = existing {
                    if ex.kind != NodeKind::File || ex.read_only {
                        continue;
                    }
                    ex
                } else {
                    rt_bg.store.create_local_node(
                        parent_inode,
                        name,
                        NodeKind::File,
                        infer_mime_type(name),
                    )?
                };

                let staging = rt_bg.cache.dirty_staging_path(node.inode, node.generation);
                if let Some(parent) = staging.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&abs_path, &staging)?;
                let (staged_size, staged_md5, staging_path) =
                    rt_bg.cache.finalize_dirty(node.inode)?;
                rt_bg
                    .store
                    .mark_dirty(node.inode, staged_size, mtime, Some(&staged_md5))?;
                rt_bg.store.cancel_content_uploads_for_inode(node.inode)?;

                let (op_kind, payload) = if node.is_local_only_id() {
                    (
                        UploadOpKind::CreateFile,
                        json!({
                            "parent_inode": parent_inode,
                            "name": node.name,
                            "mime_type": node.mime_type,
                            "total_size": staged_size,
                            "staging_path": staging_path.to_string_lossy(),
                            "local_md5": staged_md5,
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
                            "total_size": staged_size,
                            "staging_path": staging_path.to_string_lossy(),
                            "local_md5": staged_md5,
                            "mtime": mtime,
                            "base_revision_id": node.revision_id,
                            "base_md5": node.md5,
                        }),
                    )
                };
                rt_bg
                    .store
                    .enqueue_upload(node.inode, op_kind, &payload.to_string())?;
                rt_bg.store.upsert_backup_file(&BackupFileRow {
                    backup_id: b.id.clone(),
                    rel_path: rel_key,
                    inode: node.inode,
                    size: staged_size,
                    mtime,
                    md5: staged_md5,
                    last_seen_at: now,
                })?;
                total_queued += 1;
            }

            // Handle vanished local files.
            for tr in rt_bg.store.list_backup_files(&b.id)? {
                if !seen.contains(&tr.rel_path) {
                    if b.mirror_deletions {
                        if let Some(node) = rt_bg.store.get_node(tr.inode)? {
                            if !node.trashed && !node.is_local_only_id() {
                                let local_path = rt_bg
                                    .store
                                    .inode_to_path(node.inode)
                                    .unwrap_or_else(|_| format!("/{}", node.display_name));
                                rt_bg.store.cancel_uploads_for_inode(node.inode)?;
                                rt_bg.store.trash_local_node(node.inode)?;
                                rt_bg
                                    .cache
                                    .remove_dirty_staging(node.inode, node.generation);
                                if rt_bg.confirm_deletions() {
                                    let del_id = rt_bg.store.insert_pending_deletion(
                                        node.inode,
                                        &node.remote_id,
                                        &local_path,
                                        node.kind,
                                        node.size,
                                    )?;
                                    if let Ok(Some(rec)) = rt_bg.store.get_pending_deletion(del_id)
                                    {
                                        rt_bg.engine.tracker().emit_deletion_pending(rec);
                                    }
                                } else {
                                    let payload = json!({ "remote_id": node.remote_id });
                                    rt_bg.store.enqueue_upload(
                                        node.inode,
                                        UploadOpKind::Trash,
                                        &payload.to_string(),
                                    )?;
                                }
                                total_queued += 1;
                            }
                        }
                    }
                    rt_bg.store.delete_backup_file(&b.id, &tr.rel_path)?;
                }
            }

            rt_bg
                .backup_meta
                .write()
                .unwrap()
                .insert(b.id.clone(), (Some(now), folder_err));
        }

        Ok(total_queued)
    })
    .await
    .map_err(|e| CoreError::Other(format!("backup scan task panicked: {e}")))??;

    if queued > 0 {
        rt.sync_notify.notify_one();
    }
    Ok(queued)
}

fn ensure_store_folder(store: &Store, rel_dir: &Path) -> CoreResult<u64> {
    let mut parent = ROOT_INODE;
    for comp in rel_dir.components() {
        let Component::Normal(os_name) = comp else {
            continue;
        };
        let Some(name) = os_name.to_str() else {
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
