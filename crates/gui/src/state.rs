use std::path::PathBuf;

use drivevfs_core::model::{ConflictRecord, ConflictResolution, TransferStatus};
use drivevfs_ipc::{AccountStatus, CacheStatsReport, NodeSummary, PruneResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Files,
    Activity,
    Conflicts,
    Settings,
}

#[derive(Debug, Clone)]
pub enum Message {
    SwitchTab(Tab),
    SelectAccount(String),
    NavigateDir(String),
    NavigateUp,
    RefreshAll,
    StatusLoaded(Result<Vec<AccountStatus>, String>),
    DirLoaded(Result<Vec<NodeSummary>, String>),
    TransfersLoaded(Result<Vec<TransferStatus>, String>),
    ConflictsLoaded(Result<Vec<ConflictRecord>, String>),
    CacheStatsLoaded(Result<Vec<CacheStatsReport>, String>),
    PinToggle {
        path: String,
        pin: bool,
        recursive: bool,
    },
    ResolveConflict {
        conflict_id: i64,
        resolution: ConflictResolution,
    },
    SyncNow,
    TogglePause,
    HighMbChanged(String),
    LowMbChanged(String),
    ApplyCacheLimits,
    PruneCache,
    ActionDone(Result<String, String>),
    Pruned(Result<PruneResult, String>),
    Tick,
}

#[derive(Debug, Clone)]
pub struct GuiState {
    pub socket_path: PathBuf,
    pub tab: Tab,
    pub accounts: Vec<AccountStatus>,
    pub selected_account: Option<String>,
    pub current_path: String,
    pub entries: Vec<NodeSummary>,
    pub transfers: Vec<TransferStatus>,
    pub conflicts: Vec<ConflictRecord>,
    pub cache_stats: Vec<CacheStatsReport>,
    pub high_mb_input: String,
    pub low_mb_input: String,
    pub status_banner: String,
    pub connected: bool,
}

impl GuiState {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            tab: Tab::Files,
            accounts: Vec::new(),
            selected_account: None,
            current_path: "/".into(),
            entries: Vec::new(),
            transfers: Vec::new(),
            conflicts: Vec::new(),
            cache_stats: Vec::new(),
            high_mb_input: "5120".into(),
            low_mb_input: "4096".into(),
            status_banner: "Connecting to drivevfsd…".into(),
            connected: false,
        }
    }

    pub fn active_account_status(&self) -> Option<&AccountStatus> {
        let sel = self.selected_account.as_deref();
        self.accounts
            .iter()
            .find(|a| sel == Some(a.account_id.as_str()))
            .or_else(|| self.accounts.first())
    }

    pub fn parse_cache_limits(&self) -> Result<(u64, u64), String> {
        let high_mb: u64 = self
            .high_mb_input
            .trim()
            .parse()
            .map_err(|_| "High watermark must be a valid integer (MiB)".to_string())?;
        let low_mb: u64 = self
            .low_mb_input
            .trim()
            .parse()
            .map_err(|_| "Low watermark must be a valid integer (MiB)".to_string())?;
        if low_mb > high_mb {
            return Err("Low watermark must be <= high watermark".into());
        }
        Ok((high_mb * 1024 * 1024, low_mb * 1024 * 1024))
    }

    pub fn apply_pure(&mut self, msg: &Message) {
        match msg {
            Message::SwitchTab(tab) => self.tab = *tab,
            Message::SelectAccount(id) => {
                self.selected_account = Some(id.clone());
                self.current_path = "/".into();
            }
            Message::NavigateDir(path) => {
                self.current_path = path.clone();
            }
            Message::NavigateUp => {
                if self.current_path != "/" {
                    let trimmed = self.current_path.trim_end_matches('/');
                    if let Some(idx) = trimmed.rfind('/') {
                        self.current_path = if idx == 0 {
                            "/".into()
                        } else {
                            trimmed[..idx].to_string()
                        };
                    } else {
                        self.current_path = "/".into();
                    }
                }
            }
            Message::StatusLoaded(Ok(accounts)) => {
                self.connected = true;
                if self.selected_account.is_none() {
                    self.selected_account = accounts.first().map(|a| a.account_id.clone());
                }
                self.accounts = accounts.clone();
                if self.status_banner.starts_with("Connecting")
                    || self.status_banner.starts_with("Disconnected")
                {
                    self.status_banner = format!("Connected ({} account(s))", accounts.len());
                }
            }
            Message::StatusLoaded(Err(e)) => {
                self.connected = false;
                self.status_banner = format!("Disconnected: {e}");
            }
            Message::DirLoaded(Ok(entries)) => {
                self.entries = entries.clone();
            }
            Message::DirLoaded(Err(e)) => {
                self.status_banner = format!("Directory error: {e}");
            }
            Message::TransfersLoaded(Ok(t)) => {
                self.transfers = t.clone();
            }
            Message::ConflictsLoaded(Ok(c)) => {
                self.conflicts = c.clone();
            }
            Message::CacheStatsLoaded(Ok(s)) => {
                if let Some(first) = s.first() {
                    let high_mb = first.high_watermark_bytes / (1024 * 1024);
                    let low_mb = first.low_watermark_bytes / (1024 * 1024);
                    if self.high_mb_input == "5120" && self.low_mb_input == "4096" {
                        self.high_mb_input = high_mb.to_string();
                        self.low_mb_input = low_mb.to_string();
                    }
                }
                self.cache_stats = s.clone();
            }
            Message::HighMbChanged(v) => self.high_mb_input = v.clone(),
            Message::LowMbChanged(v) => self.low_mb_input = v.clone(),
            Message::ActionDone(Ok(text)) => self.status_banner = text.clone(),
            Message::ActionDone(Err(e)) => self.status_banner = format!("Error: {e}"),
            Message::Pruned(Ok(r)) => {
                self.status_banner = format!(
                    "Pruned {} bytes ({} chunks)",
                    r.freed_bytes, r.removed_chunks
                );
            }
            Message::Pruned(Err(e)) => self.status_banner = format!("Prune failed: {e}"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_cache_limits_and_navigation() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.apply_pure(&Message::SwitchTab(Tab::Settings));
        assert_eq!(st.tab, Tab::Settings);

        st.apply_pure(&Message::NavigateDir("/Projects/Rust/src".into()));
        st.apply_pure(&Message::NavigateUp);
        assert_eq!(st.current_path, "/Projects/Rust");
        st.apply_pure(&Message::NavigateUp);
        st.apply_pure(&Message::NavigateUp);
        assert_eq!(st.current_path, "/");

        st.apply_pure(&Message::HighMbChanged("100".into()));
        st.apply_pure(&Message::LowMbChanged("200".into()));
        assert!(st.parse_cache_limits().is_err());

        st.apply_pure(&Message::LowMbChanged("50".into()));
        assert_eq!(
            st.parse_cache_limits().unwrap(),
            (100 * 1024 * 1024, 50 * 1024 * 1024)
        );
    }

    #[test]
    fn updates_connection_and_selects_default_account() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.apply_pure(&Message::StatusLoaded(Ok(vec![AccountStatus {
            account_id: "personal".into(),
            email: "me@example.com".into(),
            mount_point: "/home/me/GoogleDrive".into(),
            online: true,
            paused: false,
            syncing: false,
            last_sync_at: Some(1),
            last_error: None,
            quota_limit: Some(1000),
            quota_usage: 200,
            pending_uploads: 0,
            open_conflicts: 0,
            cached_bytes: 0,
        }])));
        assert!(st.connected);
        assert_eq!(st.selected_account.as_deref(), Some("personal"));
        st.apply_pure(&Message::StatusLoaded(Err("down".into())));
        assert!(!st.connected);
        assert!(st.status_banner.contains("Disconnected"));
    }
}
