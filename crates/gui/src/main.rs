use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use driveway_core::config::{default_config_path, Config};
use driveway_gui::tray::{spawn_tray_graceful, TrayCommand, DriveTray};
use driveway_ipc::{IpcClient, IpcEvent};

#[derive(Debug, Parser)]
#[command(name = "driveway-gui", about = "Desktop tray and management UI for driveway")]
struct Args {
    #[arg(long)]
    config: Option<PathBuf>,

    #[arg(long)]
    socket: Option<PathBuf>,

    #[arg(long, help = "Run system tray icon only without opening the management window")]
    tray_only: bool,

    #[arg(long, help = "Run management window without registering a system tray icon")]
    no_tray: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let cfg_path = args.config.unwrap_or_else(default_config_path);
    let cfg = Config::load_or_default(&cfg_path).unwrap_or_default();
    let sock = args.socket.unwrap_or_else(|| cfg.ipc_socket_path.clone());

    if args.tray_only {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(run_tray_loop(sock, None, None))?;
        return Ok(());
    }

    let tray_active = Arc::new(AtomicBool::new(false));
    let tray_rx = if !args.no_tray {
        let (tx, rx) = async_channel::unbounded::<TrayCommand>();
        let tray_sock = sock.clone();
        let tray_active_thread = Arc::clone(&tray_active);
        std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Runtime::new() {
                let _ = rt.block_on(run_tray_loop(tray_sock, Some(tx), Some(tray_active_thread)));
            }
        });
        Some(rx)
    } else {
        None
    };

    driveway_gui::gnome::run(sock, cfg_path, tray_rx, tray_active)?;
    Ok(())
}

async fn refresh_tray_status(handle: &ksni::Handle<DriveTray>, client: &IpcClient) {
    match client.status(None).await {
        Ok(accounts) => {
            let online = accounts.iter().any(|a| a.online);
            let paused = !accounts.is_empty() && accounts.iter().all(|a| a.paused);
            let syncing = accounts.iter().any(|a| a.syncing);
            let attention: usize = accounts
                .iter()
                .map(|a| a.open_conflicts + a.pending_deletions + usize::from(a.auth_required))
                .sum();
            let mnt = accounts.first().map(|a| PathBuf::from(&a.mount_point));
            handle
                .update(|t| t.update_from_status(online, paused, syncing, attention, mnt))
                .await;
        }
        Err(_) => {
            handle
                .update(|t| t.update_from_status(false, false, false, 0, None))
                .await;
        }
    }
}

async fn run_tray_loop(
    sock: PathBuf,
    ui_tx: Option<async_channel::Sender<TrayCommand>>,
    tray_active: Option<Arc<AtomicBool>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(handle) = spawn_tray_graceful(sock.clone(), ui_tx).await else {
        return Ok(());
    };
    if let Some(ref flag) = tray_active {
        flag.store(true, Ordering::Relaxed);
    }
    let client = IpcClient::new(sock);
    let mut reconcile = tokio::time::interval(Duration::from_secs(30));
    reconcile.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        refresh_tray_status(&handle, &client).await;
        let Ok(mut events) = client.subscribe_events().await else {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        };

        loop {
            tokio::select! {
                _ = reconcile.tick() => {
                    refresh_tray_status(&handle, &client).await;
                }
                maybe_ev = events.recv() => {
                    let Some(ev) = maybe_ev else { break; };
                    match ev {
                        IpcEvent::StatusChanged { .. }
                        | IpcEvent::ConflictDetected(_)
                        | IpcEvent::ConflictResolved { .. }
                        | IpcEvent::DeletionPending(_)
                        | IpcEvent::DeletionResolved { .. }
                        | IpcEvent::AccountsChanged => {
                            refresh_tray_status(&handle, &client).await;
                        }
                        IpcEvent::TransferUpdated(_)
                        | IpcEvent::TransferRemoved { .. }
                        | IpcEvent::BackupsChanged => {}
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
