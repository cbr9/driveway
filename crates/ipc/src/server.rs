use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use driveway_core::error::{CoreError, CoreResult};

use crate::protocol::{IpcEvent, IpcRequest, IpcResponse};

#[async_trait]
pub trait DaemonService: Send + Sync {
    async fn handle_request(&self, req: IpcRequest) -> IpcResponse;
    fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent>;
}

pub struct IpcServer {
    socket_path: PathBuf,
    service: Arc<dyn DaemonService>,
}

impl IpcServer {
    pub fn new(socket_path: PathBuf, service: Arc<dyn DaemonService>) -> Self {
        Self {
            socket_path,
            service,
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn bind(&self) -> CoreResult<UnixListener> {
        if let Some(parent) = self.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }
        let listener = UnixListener::bind(&self.socket_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &self.socket_path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        Ok(listener)
    }

    pub async fn run(self, cancel: CancellationToken) -> CoreResult<()> {
        let listener = self.bind()?;
        self.serve_listener(listener, cancel).await
    }

    pub async fn serve_listener(
        self,
        listener: UnixListener,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let svc = self.service.clone();
                            let conn_cancel = cancel.clone();
                            tokio::spawn(async move {
                                if let Err(e) = handle_connection(stream, svc, conn_cancel).await {
                                    debug!(error = %e, "ipc connection closed with error");
                                }
                            });
                        }
                        Err(e) => {
                            warn!(error = %e, "ipc accept failed");
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&self.socket_path);
        Ok(())
    }
}

async fn handle_connection(
    stream: UnixStream,
    service: Arc<dyn DaemonService>,
    cancel: CancellationToken,
) -> CoreResult<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(());
    }

    let req: IpcRequest = serde_json::from_str(&line)
        .map_err(|e| CoreError::Other(format!("invalid ipc request: {e}")))?;

    if matches!(req, IpcRequest::SubscribeEvents) {
        let mut rx = service.subscribe_events();
        let ack = serde_json::to_string(&IpcResponse::Subscribed)
            .map_err(|e| CoreError::Other(e.to_string()))?;
        write_half.write_all(ack.as_bytes()).await?;
        write_half.write_all(b"\n").await?;
        write_half.flush().await?;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                ev = rx.recv() => {
                    match ev {
                        Ok(event) => {
                            let json = serde_json::to_string(&event)
                                .map_err(|e| CoreError::Other(e.to_string()))?;
                            if write_half.write_all(json.as_bytes()).await.is_err() {
                                break;
                            }
                            if write_half.write_all(b"\n").await.is_err() {
                                break;
                            }
                            let _ = write_half.flush().await;
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        return Ok(());
    }

    let resp = service.handle_request(req).await;
    let json = serde_json::to_string(&resp).map_err(|e| CoreError::Other(e.to_string()))?;
    write_half.write_all(json.as_bytes()).await?;
    write_half.write_all(b"\n").await?;
    write_half.flush().await?;
    Ok(())
}
