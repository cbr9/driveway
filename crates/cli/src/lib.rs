use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};

use driveway_core::config::{
    default_backup_remote_path, default_config_path, make_backup_id, AccountConfig,
    BackupFolderConfig, Config, DEFAULT_API_BASE_URL, DEFAULT_OAUTH_BASE_URL,
};
use driveway_core::credentials::{CredentialStore, FileCredentialStore};
use driveway_core::model::{ConflictResolution, PendingDeletionAction};
use driveway_ipc::IpcClient;
use driveway_gdrive::{
    build_http_client_for_url, run_pkce_loopback_login, KeyringCredentialStore,
};

#[derive(Debug, Parser)]
#[command(name = "driveway", about = "CLI for the driveway on-demand Google Drive client")]
pub struct Cli {
    #[arg(long, global = true, help = "Override path to config.toml")]
    pub config: Option<PathBuf>,

    #[arg(long, global = true, help = "Override Unix socket path of drivewayd")]
    pub socket: Option<PathBuf>,

    #[arg(long, global = true, help = "Emit machine-readable JSON output")]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Login {
        #[arg(long)]
        client_id: String,
        #[arg(long)]
        client_secret: Option<String>,
        #[arg(long)]
        mount: Option<PathBuf>,
        #[arg(long, default_value = "default")]
        account: String,
        #[arg(long)]
        file_keyring: bool,
        #[arg(long, default_value_t = true)]
        open_browser: bool,
    },
    Logout {
        #[arg(long)]
        account: Option<String>,
    },
    Status {
        #[arg(long)]
        account: Option<String>,
        #[arg(long, help = "Emit single-line JSON for Waybar custom modules")]
        waybar: bool,
    },
    Ls {
        #[arg(default_value = "/")]
        path: String,
        #[arg(long)]
        account: Option<String>,
    },
    Search {
        query: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        account: Option<String>,
    },
    Pin {
        path: String,
        #[arg(short, long)]
        recursive: bool,
        #[arg(long)]
        account: Option<String>,
    },
    Unpin {
        path: String,
        #[arg(short, long)]
        recursive: bool,
        #[arg(long)]
        account: Option<String>,
    },
    Transfers {
        #[arg(long)]
        account: Option<String>,
    },
    Conflicts {
        #[arg(long)]
        account: Option<String>,
    },
    Resolve {
        conflict_id: i64,
        #[arg(long, value_enum)]
        strategy: ResolutionArg,
        #[arg(long)]
        account: Option<String>,
    },
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    SyncNow {
        #[arg(long)]
        account: Option<String>,
    },
    Pause {
        #[arg(long)]
        account: Option<String>,
    },
    Resume {
        #[arg(long)]
        account: Option<String>,
    },
    #[command(alias = "move-mount")]
    MoveFolder {
        new_path: PathBuf,
        #[arg(long)]
        account: Option<String>,
    },
    Deletions {
        #[arg(long)]
        account: Option<String>,
    },
    ConfirmDelete {
        id: Option<i64>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        account: Option<String>,
    },
    RestoreDeleted {
        id: Option<i64>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        account: Option<String>,
    },
    Open {
        #[arg(default_value = "/")]
        path: String,
        #[arg(long)]
        account: Option<String>,
    },
    Backup {
        #[command(subcommand)]
        action: BackupAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum BackupAction {
    List {
        #[arg(long)]
        account: Option<String>,
    },
    Add {
        local_path: PathBuf,
        #[arg(long)]
        remote_path: Option<String>,
        #[arg(long)]
        mirror_deletions: bool,
        #[arg(long = "exclude", help = "Exclude glob pattern (repeatable)")]
        exclude: Vec<String>,
        #[arg(long)]
        account: Option<String>,
    },
    Update {
        backup_id: String,
        #[arg(long)]
        remote_path: Option<String>,
        #[arg(long)]
        mirror_deletions: Option<bool>,
        #[arg(long = "exclude", help = "Replace exclude glob patterns (repeatable)")]
        exclude: Vec<String>,
        #[arg(long)]
        account: Option<String>,
    },
    Remove {
        backup_id: String,
        #[arg(long)]
        account: Option<String>,
    },
    Enable {
        backup_id: String,
        #[arg(long)]
        account: Option<String>,
    },
    Disable {
        backup_id: String,
        #[arg(long)]
        account: Option<String>,
    },
    Run {
        #[arg(long)]
        account: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CacheAction {
    Stats {
        #[arg(long)]
        account: Option<String>,
    },
    Prune {
        #[arg(long)]
        target_mb: Option<u64>,
        #[arg(long)]
        account: Option<String>,
    },
    Limit {
        #[arg(long)]
        high_mb: u64,
        #[arg(long)]
        low_mb: u64,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ResolutionArg {
    KeepLocal,
    KeepRemote,
    KeepBoth,
}

impl From<ResolutionArg> for ConflictResolution {
    fn from(r: ResolutionArg) -> Self {
        match r {
            ResolutionArg::KeepLocal => Self::KeepLocal,
            ResolutionArg::KeepRemote => Self::KeepRemote,
            ResolutionArg::KeepBoth => Self::KeepBoth,
        }
    }
}

pub async fn run_cli(cli: Cli) -> Result<String, Box<dyn std::error::Error>> {
    let cfg_path = cli.config.unwrap_or_else(default_config_path);
    let mut cfg = Config::load_or_default(&cfg_path)?;
    let sock = cli.socket.unwrap_or_else(|| cfg.ipc_socket_path.clone());
    let client = IpcClient::new(sock);

    match cli.command {
        Command::Login {
            client_id,
            client_secret,
            mount,
            account,
            file_keyring,
            open_browser,
        } => {
            let creds: Arc<dyn CredentialStore> = if file_keyring {
                Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
            } else {
                Arc::new(KeyringCredentialStore::new())
            };
            let http = build_http_client_for_url(DEFAULT_OAUTH_BASE_URL)?;
            run_pkce_loopback_login(
                &http,
                DEFAULT_OAUTH_BASE_URL,
                None,
                &client_id,
                client_secret.as_deref(),
                &account,
                creds.as_ref(),
                open_browser,
            )
            .await?;

            let mount_point = mount.unwrap_or_else(|| {
                dirs_home().join(if account == "default" {
                    "GoogleDrive".to_string()
                } else {
                    format!("GoogleDrive-{account}")
                })
            });
            cfg.upsert_account(AccountConfig {
                id: account.clone(),
                email: String::new(),
                mount_point: mount_point.clone(),
                oauth_client_id: client_id,
                oauth_client_id_file: None,
                oauth_client_secret: client_secret,
                oauth_client_secret_file: None,
                api_base_url: DEFAULT_API_BASE_URL.into(),
                oauth_base_url: DEFAULT_OAUTH_BASE_URL.into(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: file_keyring,
                confirm_deletions: true,
                backup_folders: Vec::new(),
            });
            cfg.save(&cfg_path)?;
            let _ = client.reload_config().await;
            Ok(format!(
                "Logged in account '{account}'. Mount point: {}",
                mount_point.display()
            ))
        }
        Command::Logout { account } => {
            let target_id = account
                .or_else(|| cfg.accounts.first().map(|a| a.id.clone()))
                .ok_or("no account specified or configured")?;
            let use_file = cfg
                .accounts
                .iter()
                .find(|a| a.id == target_id)
                .map(|a| a.use_file_keyring)
                .unwrap_or(false);
            let creds: Arc<dyn CredentialStore> = if use_file {
                Arc::new(FileCredentialStore::new(cfg.keyring_dir()))
            } else {
                Arc::new(KeyringCredentialStore::new())
            };
            creds.delete_tokens(&target_id).await?;
            cfg.accounts.retain(|a| a.id != target_id);
            cfg.save(&cfg_path)?;
            let _ = client.reload_config().await;
            Ok(format!("Logged out account '{target_id}'."))
        }
        Command::Status { account, waybar } => {
            let accounts = client.status(account).await?;
            if waybar {
                let (text, class, tooltip) = format_waybar_status(&accounts);
                return Ok(serde_json::json!({
                    "text": text,
                    "tooltip": tooltip,
                    "class": class,
                })
                .to_string());
            }
            if cli.json {
                return Ok(serde_json::to_string_pretty(&accounts)?);
            }
            if accounts.is_empty() {
                return Ok("No accounts configured.".into());
            }
            let mut out = String::new();
            for a in accounts {
                let state = if a.auth_required {
                    "auth-required"
                } else if a.paused {
                    "paused"
                } else if !a.online {
                    "offline"
                } else if a.syncing {
                    "syncing"
                } else {
                    "idle"
                };
                out.push_str(&format!(
                    "[{}] {} ({}) state={} mount={} pending_uploads={} conflicts={} deletions={} cached={}B\n",
                    a.account_id,
                    if a.email.is_empty() { "<pending>" } else { &a.email },
                    if a.online { "online" } else { "offline" },
                    state,
                    a.mount_point,
                    a.pending_uploads,
                    a.open_conflicts,
                    a.pending_deletions,
                    a.cached_bytes,
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::Search {
            query,
            limit,
            account,
        } => {
            let entries = client.search(account, query, Some(limit)).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&entries)?);
            }
            if entries.is_empty() {
                return Ok("No matching items.".into());
            }
            let mut out = String::new();
            for e in entries {
                let pin_mark = if e.pinned { "P" } else { "-" };
                out.push_str(&format!(
                    "{pin_mark} {:<10} {:>10} {}\n",
                    e.local_state.as_str(),
                    e.size,
                    e.path
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::Ls { path, account } => {
            let entries = client.list_dir(account, path).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&entries)?);
            }
            let mut out = String::new();
            for e in entries {
                let pin_mark = if e.pinned { "P" } else { "-" };
                out.push_str(&format!(
                    "{pin_mark} {:<10} {:>10} {}\n",
                    e.local_state.as_str(),
                    e.size,
                    e.name
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::Pin {
            path,
            recursive,
            account,
        } => {
            let count = client.pin(account, path.clone(), recursive).await?;
            Ok(format!("Pinned {count} file(s) under {path}"))
        }
        Command::Unpin {
            path,
            recursive,
            account,
        } => {
            let count = client.unpin(account, path.clone(), recursive).await?;
            Ok(format!("Unpinned {count} file(s) under {path}"))
        }
        Command::Transfers { account } => {
            let transfers = client.transfers(account).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&transfers)?);
            }
            if transfers.is_empty() {
                return Ok("No active transfers.".into());
            }
            let mut out = String::new();
            for t in transfers {
                out.push_str(&format!(
                    "{} {:?} {:?} {}/{} {}\n",
                    t.id, t.direction, t.state, t.bytes_done, t.bytes_total, t.path
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::Conflicts { account } => {
            let conflicts = client.conflicts(account).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&conflicts)?);
            }
            if conflicts.is_empty() {
                return Ok("No open conflicts.".into());
            }
            let mut out = String::new();
            for c in conflicts {
                out.push_str(&format!(
                    "#{} {} local_md5={:?} remote_md5={:?}\n",
                    c.id, c.local_path, c.local_md5, c.remote_md5
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::Resolve {
            conflict_id,
            strategy,
            account,
        } => {
            client
                .resolve_conflict(account, conflict_id, strategy.into())
                .await?;
            Ok(format!("Resolved conflict #{conflict_id} with {strategy:?}"))
        }
        Command::Cache { action } => match action {
            CacheAction::Stats { account } => {
                let stats = client.cache_stats(account).await?;
                if cli.json {
                    return Ok(serde_json::to_string_pretty(&stats)?);
                }
                let mut out = String::new();
                for s in stats {
                    out.push_str(&format!(
                        "[{}] total={}B pinned={}B dirty={}B evictable={}B high={}B low={}B chunks={}\n",
                        s.account_id,
                        s.total_bytes,
                        s.pinned_bytes,
                        s.dirty_bytes,
                        s.evictable_bytes,
                        s.high_watermark_bytes,
                        s.low_watermark_bytes,
                        s.chunk_count,
                    ));
                }
                Ok(out.trim_end().to_string())
            }
            CacheAction::Prune { target_mb, account } => {
                let target_bytes = target_mb.map(|mb| mb * 1024 * 1024);
                let res = client.cache_prune(account, target_bytes).await?;
                if cli.json {
                    return Ok(serde_json::to_string_pretty(&res)?);
                }
                Ok(format!(
                    "Pruned {} bytes ({} chunks)",
                    res.freed_bytes, res.removed_chunks
                ))
            }
            CacheAction::Limit { high_mb, low_mb } => {
                let high = high_mb * 1024 * 1024;
                let low = low_mb * 1024 * 1024;
                client.set_cache_limits(high, low).await?;
                cfg.cache_high_watermark_bytes = high;
                cfg.cache_low_watermark_bytes = low;
                if cfg_path.exists() {
                    let _ = cfg.save(&cfg_path);
                }
                Ok(format!(
                    "Updated cache limits: high={high_mb} MiB, low={low_mb} MiB"
                ))
            }
        },
        Command::SyncNow { account } => {
            client.sync_now(account).await?;
            Ok("Sync complete.".into())
        }
        Command::Pause { account } => {
            client.set_paused(account, true).await?;
            Ok("Sync paused.".into())
        }
        Command::Resume { account } => {
            client.set_paused(account, false).await?;
            Ok("Sync resumed.".into())
        }
        Command::MoveFolder { new_path, account } => {
            let new_str = new_path.to_string_lossy().into_owned();
            if client.move_mount(account.clone(), new_str.clone()).await.is_ok() {
                return Ok(format!("Moved Google Drive folder to {new_str}"));
            }
            // Daemon offline: relocate config and any plain offline directory contents directly.
            let target_acc = if let Some(ref id) = account {
                cfg.accounts
                    .iter_mut()
                    .find(|a| &a.id == id)
                    .ok_or_else(|| format!("unknown account '{id}'"))?
            } else {
                cfg.accounts
                    .first_mut()
                    .ok_or("no accounts configured")?
            };
            let old_mount = target_acc.mount_point.clone();
            std::fs::create_dir_all(&new_path)?;
            if old_mount.exists() && old_mount != new_path {
                copy_plain_dir_into(&old_mount, &new_path)?;
                let _ = std::fs::remove_dir(&old_mount);
            }
            target_acc.mount_point = new_path.clone();
            cfg.save(&cfg_path)?;
            Ok(format!(
                "Updated Google Drive folder in config to {}",
                new_path.display()
            ))
        }
        Command::Deletions { account } => {
            let deletions = client.pending_deletions(account).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&deletions)?);
            }
            if deletions.is_empty() {
                return Ok("No pending deletions.".into());
            }
            let mut out = String::new();
            for d in deletions {
                out.push_str(&format!(
                    "#{} {:?} {:>10}B {}\n",
                    d.id, d.kind, d.size, d.local_path
                ));
            }
            Ok(out.trim_end().to_string())
        }
        Command::ConfirmDelete { id, all, account } => {
            let ids = collect_deletion_ids(&client, account.clone(), id, all).await?;
            for del_id in &ids {
                client
                    .resolve_deletion(account.clone(), *del_id, PendingDeletionAction::ConfirmDelete)
                    .await?;
            }
            Ok(format!("Confirmed deletion for {} item(s).", ids.len()))
        }
        Command::RestoreDeleted { id, all, account } => {
            let ids = collect_deletion_ids(&client, account.clone(), id, all).await?;
            for del_id in &ids {
                client
                    .resolve_deletion(account.clone(), *del_id, PendingDeletionAction::Restore)
                    .await?;
            }
            Ok(format!("Restored {} item(s).", ids.len()))
        }
        Command::Open { path, account } => {
            let norm = if path.starts_with('/') {
                path
            } else {
                format!("/{path}")
            };
            let trimmed = norm.trim_end_matches('/');
            let url = if trimmed.is_empty() {
                driveway_core::mime::MY_DRIVE_WEB_URL.to_string()
            } else if trimmed == "/Shared Drives" {
                driveway_core::mime::SHARED_DRIVES_WEB_URL.to_string()
            } else if trimmed == "/Shared with Me" {
                driveway_core::mime::SHARED_WITH_ME_WEB_URL.to_string()
            } else {
                let (parent, name) = match trimmed.rfind('/') {
                    Some(0) => ("/".to_string(), &trimmed[1..]),
                    Some(i) => (trimmed[..i].to_string(), &trimmed[i + 1..]),
                    None => ("/".to_string(), trimmed),
                };
                let entries = client.list_dir(account, parent).await?;
                let entry = entries
                    .into_iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| format!("path not found: {norm}"))?;
                entry
                    .web_view_link
                    .ok_or_else(|| format!("no Google Drive link available for {norm}"))?
            };
            std::process::Command::new("xdg-open").arg(&url).spawn()?;
            Ok(format!("Opened {url}"))
        }
        Command::Backup { action } => match action {
            BackupAction::List { account } => match client.list_backups(account.clone()).await {
                Ok(backups) => {
                    if cli.json {
                        return Ok(serde_json::to_string_pretty(&backups)?);
                    }
                    if backups.is_empty() {
                        return Ok("No local backup folders configured.".into());
                    }
                    let mut out = String::new();
                    for b in backups {
                        out.push_str(&format!(
                            "[{}] {} -> {} enabled={} mirror_deletions={} files={}\n",
                            b.id, b.local_path, b.remote_path, b.enabled, b.mirror_deletions, b.tracked_files
                        ));
                    }
                    Ok(out.trim_end().to_string())
                }
                Err(_) => {
                    let target = find_account_ref(&cfg, account.as_deref())?;
                    if cli.json {
                        return Ok(serde_json::to_string_pretty(&target.backup_folders)?);
                    }
                    if target.backup_folders.is_empty() {
                        return Ok("No local backup folders configured.".into());
                    }
                    let mut out = String::new();
                    for b in &target.backup_folders {
                        out.push_str(&format!(
                            "[{}] {} -> {} enabled={} mirror_deletions={}\n",
                            b.id,
                            b.local_path.display(),
                            b.remote_path,
                            b.enabled,
                            b.mirror_deletions
                        ));
                    }
                    Ok(out.trim_end().to_string())
                }
            },
            BackupAction::Add {
                local_path,
                remote_path,
                mirror_deletions,
                exclude,
                account,
            } => {
                let local_str = local_path.to_string_lossy().into_owned();
                let excludes_opt = (!exclude.is_empty()).then_some(exclude.clone());
                if let Ok(b) = client
                    .add_backup(
                        account.clone(),
                        local_str.clone(),
                        remote_path.clone(),
                        mirror_deletions,
                        excludes_opt,
                    )
                    .await
                {
                    if cli.json {
                        return Ok(serde_json::to_string_pretty(&b)?);
                    }
                    return Ok(format!(
                        "Added backup '{}' ({} -> {})",
                        b.id, b.local_path, b.remote_path
                    ));
                }
                let abs = std::fs::canonicalize(&local_path).unwrap_or(local_path);
                if !abs.is_dir() {
                    return Err(format!("backup folder does not exist or is not a directory: {}", abs.display()).into());
                }
                if cfg.accounts.iter().any(|a| abs.starts_with(&a.mount_point) || a.mount_point.starts_with(&abs)) {
                    return Err("backup folder cannot overlap a Google Drive mount point".into());
                }
                let target = find_account_mut(&mut cfg, account.as_deref())?;
                if target.backup_folders.iter().any(|b| b.local_path == abs) {
                    return Err(format!("folder is already backed up: {}", abs.display()).into());
                }
                let existing_ids: Vec<String> =
                    target.backup_folders.iter().map(|b| b.id.clone()).collect();
                let id = make_backup_id(&abs, &existing_ids);
                let remote = remote_path.unwrap_or_else(|| default_backup_remote_path(&abs));
                let entry = BackupFolderConfig {
                    id: id.clone(),
                    local_path: abs.clone(),
                    remote_path: remote.clone(),
                    enabled: true,
                    mirror_deletions,
                    excludes: if exclude.is_empty() {
                        driveway_core::ignore::default_backup_excludes()
                    } else {
                        exclude
                    },
                };
                target.backup_folders.push(entry);
                cfg.save(&cfg_path)?;
                Ok(format!(
                    "Added backup '{id}' in config ({} -> {remote})",
                    abs.display()
                ))
            }
            BackupAction::Update {
                backup_id,
                remote_path,
                mirror_deletions,
                exclude,
                account,
            } => {
                let excludes_opt = (!exclude.is_empty()).then_some(exclude.clone());
                if let Ok(b) = client
                    .update_backup(
                        account.clone(),
                        backup_id.clone(),
                        remote_path.clone(),
                        mirror_deletions,
                        excludes_opt,
                    )
                    .await
                {
                    if cli.json {
                        return Ok(serde_json::to_string_pretty(&b)?);
                    }
                    return Ok(format!("Updated backup '{}' (-> {})", b.id, b.remote_path));
                }
                let target = find_account_mut(&mut cfg, account.as_deref())?;
                let b = target
                    .backup_folders
                    .iter_mut()
                    .find(|b| b.id == backup_id)
                    .ok_or_else(|| format!("unknown backup '{backup_id}'"))?;
                if let Some(rp) = remote_path {
                    b.remote_path = rp;
                }
                if let Some(md) = mirror_deletions {
                    b.mirror_deletions = md;
                }
                if !exclude.is_empty() {
                    b.excludes = exclude;
                }
                let saved_remote = b.remote_path.clone();
                cfg.save(&cfg_path)?;
                Ok(format!(
                    "Updated backup '{backup_id}' in config (-> {saved_remote})"
                ))
            }
            BackupAction::Remove { backup_id, account } => {
                if client
                    .remove_backup(account.clone(), backup_id.clone())
                    .await
                    .is_ok()
                {
                    return Ok(format!("Removed backup '{backup_id}' (cloud files preserved)."));
                }
                let target = find_account_mut(&mut cfg, account.as_deref())?;
                let before = target.backup_folders.len();
                target.backup_folders.retain(|b| b.id != backup_id);
                if target.backup_folders.len() == before {
                    return Err(format!("unknown backup '{backup_id}'").into());
                }
                cfg.save(&cfg_path)?;
                Ok(format!(
                    "Removed backup '{backup_id}' from config (cloud files preserved)."
                ))
            }
            BackupAction::Enable { backup_id, account } => {
                if client
                    .set_backup_enabled(account.clone(), backup_id.clone(), true)
                    .await
                    .is_ok()
                {
                    return Ok(format!("Enabled backup '{backup_id}'."));
                }
                let target = find_account_mut(&mut cfg, account.as_deref())?;
                let b = target
                    .backup_folders
                    .iter_mut()
                    .find(|b| b.id == backup_id)
                    .ok_or_else(|| format!("unknown backup '{backup_id}'"))?;
                b.enabled = true;
                cfg.save(&cfg_path)?;
                Ok(format!("Enabled backup '{backup_id}' in config."))
            }
            BackupAction::Disable { backup_id, account } => {
                if client
                    .set_backup_enabled(account.clone(), backup_id.clone(), false)
                    .await
                    .is_ok()
                {
                    return Ok(format!("Disabled backup '{backup_id}'."));
                }
                let target = find_account_mut(&mut cfg, account.as_deref())?;
                let b = target
                    .backup_folders
                    .iter_mut()
                    .find(|b| b.id == backup_id)
                    .ok_or_else(|| format!("unknown backup '{backup_id}'"))?;
                b.enabled = false;
                cfg.save(&cfg_path)?;
                Ok(format!("Disabled backup '{backup_id}' in config."))
            }
            BackupAction::Run { account } => {
                client.run_backups_now(account).await?;
                Ok("Backup scan and upload complete.".into())
            }
        },
    }
}

fn find_account_ref<'a>(
    cfg: &'a Config,
    account: Option<&str>,
) -> Result<&'a AccountConfig, Box<dyn std::error::Error>> {
    if let Some(id) = account {
        cfg.accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("unknown account '{id}'").into())
    } else {
        cfg.accounts
            .first()
            .ok_or_else(|| "no accounts configured".into())
    }
}

fn find_account_mut<'a>(
    cfg: &'a mut Config,
    account: Option<&str>,
) -> Result<&'a mut AccountConfig, Box<dyn std::error::Error>> {
    if let Some(id) = account {
        cfg.accounts
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("unknown account '{id}'").into())
    } else {
        cfg.accounts
            .first_mut()
            .ok_or_else(|| "no accounts configured".into())
    }
}

async fn collect_deletion_ids(
    client: &IpcClient,
    account: Option<String>,
    id: Option<i64>,
    all: bool,
) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
    if all {
        Ok(client
            .pending_deletions(account)
            .await?
            .into_iter()
            .map(|d| d.id)
            .collect())
    } else if let Some(single) = id {
        Ok(vec![single])
    } else {
        Err("specify a deletion ID or --all".into())
    }
}

fn copy_plain_dir_into(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ftype.is_dir() {
            std::fs::create_dir_all(&target)?;
            copy_plain_dir_into(&entry.path(), &target)?;
            let _ = std::fs::remove_dir(entry.path());
        } else if ftype.is_file() && std::fs::rename(entry.path(), &target).is_err() {
            std::fs::copy(entry.path(), &target)?;
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn format_waybar_status(accounts: &[driveway_ipc::AccountStatus]) -> (&'static str, &'static str, String) {
    if accounts.is_empty() {
        return ("󰅟", "offline", "driveway: no accounts configured".into());
    }
    let auth_needed = accounts.iter().any(|a| a.auth_required);
    let conflicts: usize = accounts.iter().map(|a| a.open_conflicts).sum();
    let deletions: usize = accounts.iter().map(|a| a.pending_deletions).sum();
    let uploads: usize = accounts.iter().map(|a| a.pending_uploads).sum();
    let syncing = accounts.iter().any(|a| a.syncing);
    let paused = accounts.iter().all(|a| a.paused);
    let online = accounts.iter().any(|a| a.online);

    let (text, class) = if auth_needed {
        ("󰅟 !", "auth-required")
    } else if conflicts > 0 || deletions > 0 {
        ("󰅟 !", "attention")
    } else if paused {
        ("󰅟 ⏸", "paused")
    } else if !online {
        ("󰅟 ✕", "offline")
    } else if syncing || uploads > 0 {
        ("󰅟 ↑", "syncing")
    } else {
        ("󰅟", "idle")
    };

    let mut lines = Vec::new();
    for a in accounts {
        let label = if a.email.is_empty() { &a.account_id } else { &a.email };
        lines.push(format!(
            "{label}: uploads={} conflicts={} deletions={}{}",
            a.pending_uploads,
            a.open_conflicts,
            a.pending_deletions,
            if a.auth_required { " [re-auth needed]" } else { "" }
        ));
    }
    (text, class, lines.join("\n"))
}
