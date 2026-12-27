use std::sync::Arc;

use chrono::Utc;
use clap::Parser;
use driveway_cli::{run_cli, Cli};
use driveway_core::config::{AccountConfig, Config};
use driveway_core::credentials::{CredentialStore, MemoryCredentialStore};
use driveway_core::model::OAuthTokens;
use driveway_daemon::DaemonController;
use driveway_ipc::IpcServer;
use driveway_mock_gdrive::MockGDriveServer;
use driveway_gdrive::RetryPolicy;
use tokio_util::sync::CancellationToken;

#[test]
fn parses_cli_subcommands() {
    let cli = Cli::try_parse_from(["driveway", "--json", "pin", "/Docs", "-r"]).unwrap();
    assert!(cli.json);
    let cli2 = Cli::try_parse_from([
        "driveway",
        "resolve",
        "7",
        "--strategy",
        "keep-both",
    ])
    .unwrap();
    assert!(format!("{:?}", cli2.command).contains("KeepBoth"));

    let b_add = Cli::try_parse_from([
        "driveway",
        "backup",
        "add",
        "/tmp/docs",
        "--remote-path",
        "/Backups/box/Docs",
        "--mirror-deletions",
    ])
    .unwrap();
    assert!(format!("{:?}", b_add.command).contains("mirror_deletions: true"));
    assert!(Cli::try_parse_from(["driveway", "backup", "list"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "backup", "run"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "status", "--waybar"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "search", "roadmap", "--limit", "20"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "open"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "config"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "cache", "move", "/mnt/data/cache"]).is_ok());
    assert!(Cli::try_parse_from(["driveway", "login", "--account", "personal"]).is_ok());
    let b_ex = Cli::try_parse_from([
        "driveway",
        "backup",
        "add",
        "/tmp/docs",
        "--exclude",
        "target/",
        "--exclude",
        "*.log",
    ])
    .unwrap();
    assert!(format!("{:?}", b_ex.command).contains("target/"));
}

#[tokio::test]
async fn cli_commands_drive_live_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let srv = MockGDriveServer::start().await;
    srv.seed_file("f1", &srv.root_id(), "hello.txt", vec![7u8; 1024], true);

    let creds = Arc::new(MemoryCredentialStore::new());
    creds
        .save_tokens(
            "acc1",
            &OAuthTokens {
                access_token: "tok".into(),
                refresh_token: "ref".into(),
                expires_at: Utc::now().timestamp() + 3600,
            },
        )
        .await
        .unwrap();

    let sock = dir.path().join("d.sock");
    let cfg_path = dir.path().join("config.toml");
    let cfg = Config {
        cache_dir: dir.path().join("cache"),
        data_dir: dir.path().join("data"),
        ipc_socket_path: sock.clone(),
        chunk_size_bytes: 512,
        upload_chunk_bytes: 256 * 1024,
        poll_interval_secs: 60,
        upload_concurrency: 4,
        max_upload_kbps: 0,
        max_download_kbps: 0,
        theme: None,
        cache_high_watermark_bytes: 1024 * 1024,
        cache_low_watermark_bytes: 512 * 1024,
        accounts: vec![AccountConfig {
            id: "acc1".into(),
            email: "u@example.com".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "cid".into(),
            oauth_client_id_file: None,
            oauth_client_secret: None,
            oauth_client_secret_file: None,
            api_base_url: srv.base_url(),
            oauth_base_url: srv.base_url(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: Vec::new(),
        }],
    };
    cfg.save(&cfg_path).unwrap();

    let controller = Arc::new(
        DaemonController::from_config(&cfg, RetryPolicy::fast_for_tests(), Some(creds)).unwrap(),
    );
    controller.initial_sync_all().await;

    let server = IpcServer::new(sock.clone(), controller);
    let listener = server.bind().unwrap();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { server.serve_listener(listener, c2).await.unwrap() });

    let cfg_s = cfg_path.to_str().unwrap();
    let sock_s = sock.to_str().unwrap();

    let status_out = run_cli(
        Cli::try_parse_from(["driveway", "--config", cfg_s, "--socket", sock_s, "status"]).unwrap(),
    )
    .await
    .unwrap();
    assert!(status_out.contains("acc1"));

    let ls_out = run_cli(
        Cli::try_parse_from(["driveway", "--config", cfg_s, "--socket", sock_s, "ls", "/"])
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(ls_out.contains("hello.txt"));

    let pin_out = run_cli(
        Cli::try_parse_from([
            "driveway", "--config", cfg_s, "--socket", sock_s, "pin", "/hello.txt",
        ])
        .unwrap(),
    )
    .await
    .unwrap();
    assert!(pin_out.contains("Pinned 1"));

    // Pin hydration runs asynchronously; poll cache stats briefly.
    let mut stats_json = String::new();
    for _ in 0..40 {
        stats_json = run_cli(
            Cli::try_parse_from([
                "driveway", "--config", cfg_s, "--socket", sock_s, "--json", "cache", "stats",
            ])
            .unwrap(),
        )
        .await
        .unwrap();
        if stats_json.contains("\"pinned_bytes\": 1024") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(stats_json.contains("\"pinned_bytes\": 1024"));

    run_cli(
        Cli::try_parse_from(["driveway", "--config", cfg_s, "--socket", sock_s, "pause"]).unwrap(),
    )
    .await
    .unwrap();
    let paused_status = run_cli(
        Cli::try_parse_from(["driveway", "--config", cfg_s, "--socket", sock_s, "status"]).unwrap(),
    )
    .await
    .unwrap();
    assert!(paused_status.contains("state=paused"));

    cancel.cancel();
    task.await.unwrap();
}
