use std::path::PathBuf;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use drivevfs_core::config::{default_config_path, Config};
use drivevfs_gui::app;
use drivevfs_gui::state::GuiState;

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

        let initial_sock = sock.clone();
        iced::application("drivevfs — Cloud Storage", app::update, app::view)
            .subscription(app::subscription)
            .theme(app::theme)
            .window(iced::window::Settings {
                size: iced::Size::new(1040.0, 680.0),
                min_size: Some(iced::Size::new(780.0, 520.0)),
                ..Default::default()
            })
            .centered()
            .run_with(move || {
                let st = GuiState::new(initial_sock);
                let task = app::refresh_all_tasks(&st);
                (st, task)
            })?;
    }

    #[cfg(target_os = "macos")]
    {
        run_macos_app(sock, args.tray_only, args.no_tray)?;
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (args.tray_only, args.no_tray);
        let initial_sock = sock;
        iced::application("drivevfs — Cloud Storage", app::update, app::view)
            .subscription(app::subscription)
            .theme(app::theme)
            .window(iced::window::Settings {
                size: iced::Size::new(1040.0, 680.0),
                min_size: Some(iced::Size::new(780.0, 520.0)),
                ..Default::default()
            })
            .centered()
            .run_with(move || {
                let st = GuiState::new(initial_sock);
                let task = app::refresh_all_tasks(&st);
                (st, task)
            })?;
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

#[cfg(target_os = "macos")]
fn run_macos_app(
    sock: PathBuf,
    tray_only: bool,
    no_tray: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;

    use drivevfs_gui::state::Message;
    use drivevfs_gui::tray::macos::{MacTray, MacTrayAction};
    use drivevfs_ipc::IpcClient;
    use iced::{Element, Subscription, Task, Theme};

    struct MacApp {
        state: GuiState,
        tray: Option<MacTray>,
    }

    #[derive(Debug, Clone)]
    enum MacMessage {
        Ui(Message),
        PollTray,
    }

    if tray_only {
        tracing::info!(
            "macOS AppKit requires the main UI run loop for menu bar items; starting with tray enabled"
        );
    }

    let enable_tray = !no_tray || tray_only;

    fn update_mac(app: &mut MacApp, message: MacMessage) -> Task<MacMessage> {
        match message {
            MacMessage::Ui(ui_msg) => {
                let refresh_tray = matches!(ui_msg, Message::StatusLoaded(_));
                let task = app::update(&mut app.state, ui_msg).map(MacMessage::Ui);
                if refresh_tray {
                    if let Some(ref mut tray) = app.tray {
                        if !app.state.connected || app.state.accounts.is_empty() {
                            tray.update_from_status(false, false, false, 0, None);
                        } else {
                            let online = app.state.accounts.iter().any(|a| a.online);
                            let paused = app.state.accounts.iter().all(|a| a.paused);
                            let syncing = app.state.accounts.iter().any(|a| a.syncing);
                            let conflicts: usize =
                                app.state.accounts.iter().map(|a| a.open_conflicts).sum();
                            let mnt = app
                                .state
                                .accounts
                                .first()
                                .map(|a| PathBuf::from(&a.mount_point));
                            tray.update_from_status(online, paused, syncing, conflicts, mnt);
                        }
                    }
                }
                task
            }
            MacMessage::PollTray => {
                let Some(ref tray) = app.tray else {
                    return Task::none();
                };
                let sock = tray.socket_path.clone();
                let mut tasks = Vec::new();
                for action in tray.poll_events() {
                    match action {
                        MacTrayAction::OpenFolder(mnt) => {
                            let target = mnt.to_string_lossy();
                            let _ = drivevfs_core::platform::open_with_system(&target);
                        }
                        MacTrayAction::SyncNow => {
                            let s = sock.clone();
                            tasks.push(Task::perform(
                                async move {
                                    let _ = IpcClient::new(s).sync_now(None).await;
                                },
                                |_| MacMessage::Ui(Message::RefreshAll),
                            ));
                        }
                        MacTrayAction::SetPaused(paused) => {
                            let s = sock.clone();
                            tasks.push(Task::perform(
                                async move {
                                    let _ = IpcClient::new(s).set_paused(None, paused).await;
                                },
                                |_| MacMessage::Ui(Message::RefreshAll),
                            ));
                        }
                        MacTrayAction::Quit => {
                            std::process::exit(0);
                        }
                    }
                }
                Task::batch(tasks)
            }
        }
    }

    fn view_mac(app: &MacApp) -> Element<'_, MacMessage> {
        app::view(&app.state).map(MacMessage::Ui)
    }

    fn subscription_mac(app: &MacApp) -> Subscription<MacMessage> {
        let ui_sub = app::subscription(&app.state).map(MacMessage::Ui);
        if app.tray.is_some() {
            let poll_sub =
                iced::time::every(Duration::from_millis(250)).map(|_| MacMessage::PollTray);
            Subscription::batch([ui_sub, poll_sub])
        } else {
            ui_sub
        }
    }

    fn theme_mac(app: &MacApp) -> Theme {
        app::theme(&app.state)
    }

    iced::application("drivevfs — Cloud Storage", update_mac, view_mac)
        .subscription(subscription_mac)
        .theme(theme_mac)
        .window(iced::window::Settings {
            size: iced::Size::new(1040.0, 680.0),
            min_size: Some(iced::Size::new(780.0, 520.0)),
            ..Default::default()
        })
        .centered()
        .run_with(move || {
            let st = GuiState::new(sock.clone());
            // Initialize NSStatusItem on the main thread after AppKit starts.
            let tray = if enable_tray {
                match MacTray::new(sock) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        tracing::warn!(error = %e, "macOS menu bar tray unavailable; continuing without tray icon");
                        None
                    }
                }
            } else {
                None
            };
            let task = app::refresh_all_tasks(&st).map(MacMessage::Ui);
            (MacApp { state: st, tray }, task)
        })?;

    Ok(())
}
