pub mod client;
pub mod protocol;
pub mod server;

pub use client::IpcClient;
pub use protocol::{
    AccountStatus, BackupFolderStatus, CacheStatsReport, ConfigInfo, IpcEvent, IpcRequest,
    IpcResponse, NodeSummary, PruneResult,
};
pub use server::{DaemonService, IpcServer};
