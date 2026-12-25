use std::sync::Arc;

use async_trait::async_trait;
use drivevfs_ipc::{
    AccountStatus, DaemonService, IpcClient, IpcEvent, IpcRequest, IpcResponse, IpcServer,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct FakeDaemon {
    tx: broadcast::Sender<IpcEvent>,
}

#[async_trait]
impl DaemonService for FakeDaemon {
    async fn handle_request(&self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Ping => IpcResponse::Pong,
            IpcRequest::Status { .. } => IpcResponse::Status {
                accounts: vec![AccountStatus {
                    account_id: "personal".into(),
                    email: "u@example.com".into(),
                    mount_point: "/tmp/mnt".into(),
                    online: true,
                    paused: false,
                    syncing: false,
                    last_sync_at: Some(42),
                    last_error: None,
                    quota_limit: Some(1000),
                    quota_usage: 250,
                    pending_uploads: 0,
                    open_conflicts: 0,
                    cached_bytes: 128,
                }],
            },
            IpcRequest::SetPaused { account_id, paused } => {
                let _ = self.tx.send(IpcEvent::StatusChanged {
                    account_id: account_id.unwrap_or_else(|| "personal".into()),
                    online: true,
                    paused,
                    syncing: false,
                });
                IpcResponse::Ok
            }
            _ => IpcResponse::Ok,
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent> {
        self.tx.subscribe()
    }
}

#[tokio::test]
async fn unix_socket_roundtrip_and_event_stream() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("test.sock");
    let (tx, _) = broadcast::channel(16);
    let server = IpcServer::new(sock.clone(), Arc::new(FakeDaemon { tx }));
    let listener = server.bind().unwrap();

    let cancel = CancellationToken::new();
    let srv_cancel = cancel.clone();
    let srv_task = tokio::spawn(async move {
        server.serve_listener(listener, srv_cancel).await.unwrap();
    });

    let client = IpcClient::new(sock.clone());
    client.ping().await.unwrap();
    let status = client.status(None).await.unwrap();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].email, "u@example.com");

    let mut events = client.subscribe_events().await.unwrap();
    client.set_paused(Some("personal".into()), true).await.unwrap();
    let ev = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, IpcEvent::StatusChanged { paused: true, .. }));

    cancel.cancel();
    srv_task.await.unwrap();
    assert!(!sock.exists());
}
