use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};

use drivevfs_core::config::{
    default_config_path, AccountConfig, Config, DEFAULT_API_BASE_URL, DEFAULT_OAUTH_BASE_URL,
};
use drivevfs_core::credentials::{CredentialStore, FileCredentialStore};
use drivevfs_core::model::ConflictResolution;
use drivevfs_ipc::IpcClient;
use drivevfs_gdrive::{
    build_http_client_for_url, run_pkce_loopback_login, KeyringCredentialStore,
};

#[derive(Debug, Parser)]
#[command(name = "drivevfs", about = "CLI for the drivevfs on-demand Google Drive client")]
pub struct Cli {
    #[arg(long, global = true, help = "Override path to config.toml")]
    pub config: Option<PathBuf>,

    #[arg(long, global = true, help = "Override Unix socket path of drivevfsd")]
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
    },
    Ls {
        #[arg(default_value = "/")]
        path: String,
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
                oauth_client_secret: client_secret,
                api_base_url: DEFAULT_API_BASE_URL.into(),
                oauth_base_url: DEFAULT_OAUTH_BASE_URL.into(),
                include_shared_drives: true,
                include_shared_with_me: true,
                read_only: false,
                use_file_keyring: file_keyring,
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
        Command::Status { account } => {
            let accounts = client.status(account).await?;
            if cli.json {
                return Ok(serde_json::to_string_pretty(&accounts)?);
            }
            if accounts.is_empty() {
                return Ok("No accounts configured.".into());
            }
            let mut out = String::new();
            for a in accounts {
                let state = if a.paused {
                    "paused"
                } else if !a.online {
                    "offline"
                } else if a.syncing {
                    "syncing"
                } else {
                    "idle"
                };
                out.push_str(&format!(
                    "[{}] {} ({}) state={} mount={} pending_uploads={} conflicts={} cached={}B\n",
                    a.account_id,
                    if a.email.is_empty() { "<pending>" } else { &a.email },
                    if a.online { "online" } else { "offline" },
                    state,
                    a.mount_point,
                    a.pending_uploads,
                    a.open_conflicts,
                    a.cached_bytes,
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
    }
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
