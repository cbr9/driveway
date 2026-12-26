use std::path::PathBuf;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use drivevfs_core::config::{default_config_path, Config};

#[derive(Debug, Parser)]
#[command(name = "drivevfs-gui", about = "Desktop tray and management UI for drivevfs")]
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

    #[cfg(target_os = "linux")]
    {
        if args.tray_only {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(run_tray_loop(sock))?;
            return Ok(());
        }

        if !args.no_tray {
            let tray_sock = sock.clone();
            std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Runtime::new() {
                    let _ = rt.block_on(run_tray_loop(tray_sock));
                }
            });
        }

        drivevfs_gui::gnome::run(sock)?;
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (sock, args.tray_only, args.no_tray);
        eprintln!(
            "drivevfs-gui uses GTK4/libadwaita on Linux. On macOS, build and run the native SwiftUI app in macos/DriveVFS/ (./macos/scripts/build-app.sh)."
        );
    }

    Ok(())
}

#[cfg(target_os = "linux")]
async fn run_tray_loop(sock: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;

    use drivevfs_gui::tray::spawn_tray_graceful;
    use drivevfs_ipc::IpcClient;

    let Some(handle) = spawn_tray_graceful(sock.clone()).await else {
        return Ok(());
    };
    let client = IpcClient::new(sock);
    let mut ticker = tokio::time::interval(Duration::from_secs(3));
    loop {
        ticker.tick().await;
        match client.status(None).await {
            Ok(accounts) => {
                let online = accounts.iter().any(|a| a.online);
                let paused = !accounts.is_empty() && accounts.iter().all(|a| a.paused);
                let syncing = accounts.iter().any(|a| a.syncing);
                let conflicts: usize = accounts.iter().map(|a| a.open_conflicts).sum();
                let mnt = accounts.first().map(|a| PathBuf::from(&a.mount_point));
                handle
                    .update(|t| t.update_from_status(online, paused, syncing, conflicts, mnt))
                    .await;
            }
            Err(_) => {
                handle
                    .update(|t| t.update_from_status(false, false, false, 0, None))
                    .await;
            }
        }
    }
}
