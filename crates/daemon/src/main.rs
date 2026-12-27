use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use driveway_core::config::{default_config_path, Config};
use driveway_daemon::DaemonController;
use driveway_ipc::IpcServer;
use driveway_gdrive::RetryPolicy;

#[derive(Debug, Parser)]
#[command(name = "drivewayd", about = "Headless daemon for driveway")]
struct Args {
    #[arg(long)]
    config: Option<PathBuf>,

    #[arg(long, help = "Run without mounting FUSE filesystems (useful for headless tests)")]
    no_fuse: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let cfg_path = args.config.unwrap_or_else(default_config_path);
    let cfg = Config::load_or_default(&cfg_path)?;
    info!(config = ?cfg_path, accounts = cfg.accounts.len(), "starting drivewayd");

    let controller = Arc::new(DaemonController::from_config_with_path(
        &cfg,
        Some(cfg_path),
        RetryPolicy::default(),
        None,
    )?);

    controller.initial_sync_all().await;

    if !args.no_fuse {
        if let Err(e) = controller.mount_all().await {
            warn!(error = %e, "failed mounting one or more FUSE filesystems");
        }
    }

    let cancel = CancellationToken::new();
    controller.run_all_background(cancel.clone());

    let ipc_server = IpcServer::new(cfg.ipc_socket_path.clone(), controller.clone());
    let listener = ipc_server.bind()?;
    info!(socket = ?cfg.ipc_socket_path, "IPC server listening");
    let ipc_cancel = cancel.clone();
    let ipc_task = tokio::spawn(async move {
        if let Err(e) = ipc_server.serve_listener(listener, ipc_cancel).await {
            warn!(error = %e, "IPC server exited with error");
        }
    });

    wait_for_shutdown_signal().await;
    info!("shutdown signal received");
    cancel.cancel();
    let _ = ipc_task.await;
    if !args.no_fuse {
        controller.unmount_all().await;
    }
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("failed installing SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
