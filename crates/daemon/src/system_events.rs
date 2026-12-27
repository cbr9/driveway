use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use zbus::{Connection, Proxy};

/// Listens on the system D-Bus for resume-from-sleep (`org.freedesktop.login1.Manager`)
/// and network reconnect (`org.freedesktop.NetworkManager`) signals, invoking `on_wake`
/// so sync and uploads resume immediately instead of waiting out retry backoff.
pub fn spawn_system_wake_listener<F>(cancel: CancellationToken, on_wake: F)
where
    F: Fn(&'static str) + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let conn = match Connection::system().await {
            Ok(c) => c,
            Err(e) => {
                debug!(error = %e, "system D-Bus unavailable; skipping sleep/network wake listener");
                return;
            }
        };

        let login_proxy = Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await
        .ok();
        let nm_proxy = Proxy::new(
            &conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await
        .ok();

        let mut sleep_stream = match login_proxy {
            Some(ref p) => p.receive_signal("PrepareForSleep").await.ok(),
            None => None,
        };
        let mut nm_stream = match nm_proxy {
            Some(ref p) => p.receive_signal("StateChanged").await.ok(),
            None => None,
        };

        if sleep_stream.is_none() && nm_stream.is_none() {
            debug!("neither logind nor NetworkManager signals available");
            return;
        }
        info!("listening for system resume and network reconnect signals");

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                maybe_msg = async {
                    match sleep_stream.as_mut() {
                        Some(s) => s.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(msg) = maybe_msg else {
                        sleep_stream = None;
                        continue;
                    };
                    if let Ok(going_to_sleep) = msg.body().deserialize::<bool>() {
                        if !going_to_sleep {
                            on_wake("resume-from-sleep");
                        }
                    }
                }
                maybe_msg = async {
                    match nm_stream.as_mut() {
                        Some(s) => s.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(msg) = maybe_msg else {
                        nm_stream = None;
                        continue;
                    };
                    if let Ok(state) = msg.body().deserialize::<u32>() {
                        // NetworkManager NM_STATE_CONNECTED_SITE (60) / GLOBAL (70).
                        if state >= 60 {
                            on_wake("network-connected");
                        }
                    }
                }
            }
        }
    });
}
