use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use driveway_core::model::{
    ConflictRecord, ConflictStatus, PendingDeletionRecord, TransferStatus,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRuntimeState {
    pub account_id: String,
    pub online: bool,
    pub paused: bool,
    pub syncing: bool,
    #[serde(default)]
    pub auth_required: bool,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SyncEvent {
    StatusChanged(AccountRuntimeState),
    TransferUpdated(TransferStatus),
    TransferRemoved { id: String },
    ConflictDetected(ConflictRecord),
    ConflictResolved { conflict_id: i64, status: ConflictStatus },
    DeletionPending(PendingDeletionRecord),
    DeletionResolved { deletion_id: i64, restored: bool },
}

pub struct TransferTracker {
    state: Mutex<AccountRuntimeState>,
    transfers: Mutex<HashMap<String, TransferStatus>>,
    events: broadcast::Sender<SyncEvent>,
}

impl TransferTracker {
    pub fn new(account_id: String) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            state: Mutex::new(AccountRuntimeState {
                account_id,
                online: true,
                paused: false,
                syncing: false,
                auth_required: false,
                last_sync_at: None,
                last_error: None,
            }),
            transfers: Mutex::new(HashMap::new()),
            events,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.events.subscribe()
    }

    pub fn state(&self) -> AccountRuntimeState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_paused(&self, paused: bool) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            s.paused = paused;
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn is_paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    pub fn set_syncing(&self, syncing: bool) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            s.syncing = syncing;
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn mark_online(&self, now: i64) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            s.online = true;
            s.auth_required = false;
            s.last_sync_at = Some(now);
            s.last_error = None;
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn mark_auth_required(&self, err: String) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            s.online = false;
            s.auth_required = true;
            s.last_error = Some(err);
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn clear_auth_required(&self) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            if !s.auth_required {
                return;
            }
            s.auth_required = false;
            s.last_error = None;
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn mark_error(&self, online: bool, err: String) {
        let snapshot = {
            let mut s = self.state.lock().unwrap();
            s.online = online;
            s.last_error = Some(err);
            s.clone()
        };
        let _ = self.events.send(SyncEvent::StatusChanged(snapshot));
    }

    pub fn upsert_transfer(&self, status: TransferStatus) {
        self.transfers
            .lock()
            .unwrap()
            .insert(status.id.clone(), status.clone());
        let _ = self.events.send(SyncEvent::TransferUpdated(status));
    }

    pub fn remove_transfer(&self, id: &str) {
        self.transfers.lock().unwrap().remove(id);
        let _ = self.events.send(SyncEvent::TransferRemoved {
            id: id.to_string(),
        });
    }

    pub fn list_transfers(&self) -> Vec<TransferStatus> {
        let mut out: Vec<TransferStatus> = self.transfers.lock().unwrap().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn emit_conflict_detected(&self, record: ConflictRecord) {
        let _ = self.events.send(SyncEvent::ConflictDetected(record));
    }

    pub fn emit_conflict_resolved(&self, conflict_id: i64, status: ConflictStatus) {
        let _ = self
            .events
            .send(SyncEvent::ConflictResolved { conflict_id, status });
    }

    pub fn emit_deletion_pending(&self, record: PendingDeletionRecord) {
        let _ = self.events.send(SyncEvent::DeletionPending(record));
    }

    pub fn emit_deletion_resolved(&self, deletion_id: i64, restored: bool) {
        let _ = self.events.send(SyncEvent::DeletionResolved {
            deletion_id,
            restored,
        });
    }
}
