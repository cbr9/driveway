use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use driveway_core::mime::{MY_DRIVE_WEB_URL, SHARED_DRIVES_WEB_URL, SHARED_WITH_ME_WEB_URL};
use driveway_core::model::{
    ConflictRecord, ConflictResolution, LocalState, PendingDeletionAction, PendingDeletionRecord,
    TransferStatus,
};
use driveway_ipc::{
    AccountStatus, BackupFolderStatus, CacheStatsReport, ConfigInfo, IpcEvent, NodeSummary,
    PruneResult,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiPrefs {
    #[serde(default)]
    pub theme: ThemePreference,
}

impl GuiPrefs {
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("driveway")
            .join("gui.json")
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, body).map_err(|e| e.to_string())
    }
}

impl ThemePreference {
    pub const ALL: &'static [Self] = &[Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn to_index(self) -> u32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Files,
    Backups,
    Activity,
    Conflicts,
    Deletions,
    Settings,
}

impl Tab {
    pub const ALL: &'static [Self] = &[
        Self::Files,
        Self::Backups,
        Self::Activity,
        Self::Conflicts,
        Self::Deletions,
        Self::Settings,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Backups => "Backups",
            Self::Activity => "Activity",
            Self::Conflicts => "Conflicts",
            Self::Deletions => "Deletions",
            Self::Settings => "Settings",
        }
    }

    pub fn stack_name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Backups => "backups",
            Self::Activity => "activity",
            Self::Conflicts => "conflicts",
            Self::Deletions => "deletions",
            Self::Settings => "settings",
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Backups,
            2 => Self::Activity,
            3 => Self::Conflicts,
            4 => Self::Deletions,
            5 => Self::Settings,
            _ => Self::Files,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFilter {
    All,
    Pinned,
    Cached,
    CloudOnly,
    Dirty,
}

impl FileFilter {
    pub const ALL: &'static [Self] = &[
        Self::All,
        Self::Pinned,
        Self::Cached,
        Self::CloudOnly,
        Self::Dirty,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pinned => "Pinned",
            Self::Cached => "Cached",
            Self::CloudOnly => "Cloud Only",
            Self::Dirty => "Dirty",
        }
    }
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
    BackupsLoaded(Result<Vec<BackupFolderStatus>, String>),
    TransfersLoaded(Result<Vec<TransferStatus>, String>),
    ConflictsLoaded(Result<Vec<ConflictRecord>, String>),
    DeletionsLoaded(Result<Vec<PendingDeletionRecord>, String>),
    CacheStatsLoaded(Result<Vec<CacheStatsReport>, String>),
    ConfigInfoLoaded(Result<ConfigInfo, String>),
    PinToggle {
        path: String,
        pin: bool,
        recursive: bool,
    },
    ResolveConflict {
        conflict_id: i64,
        resolution: ConflictResolution,
    },
    ResolveDeletion {
        deletion_id: i64,
        action: PendingDeletionAction,
    },
    ResolveAllDeletions(PendingDeletionAction),
    MoveMountFolder,
    MoveMountConfirmed(PathBuf),
    MoveCacheFolder,
    MoveCacheConfirmed(PathBuf),
    OpenCacheFolder,
    AddBackupFolder,
    AddBackupConfirmed(PathBuf),
    RemoveBackup(String),
    ToggleBackupEnabled {
        backup_id: String,
        enabled: bool,
    },
    RunBackupsNow,
    SyncNow,
    TogglePause,
    HighMbChanged(String),
    LowMbChanged(String),
    ApplyCacheLimits,
    ApplyPresetLimits {
        high_mb: u64,
        low_mb: u64,
    },
    PruneCache,
    SetTheme(ThemePreference),
    ToggleTheme,
    SearchChanged(String),
    ClearSearch,
    ToggleGlobalSearch(bool),
    SearchResultsLoaded(Result<Vec<NodeSummary>, String>),
    SetFileFilter(FileFilter),
    OpenMountFolder,
    OpenMyDriveWeb,
    OpenCurrentFolderWeb,
    OpenInDrive(String),
    CopyDriveLink(String),
    ShowFileDetails(NodeSummary),
    EditBackup(BackupFolderStatus),
    SaveBackupEdit {
        backup_id: String,
        remote_path: String,
        mirror_deletions: bool,
        excludes: Vec<String>,
    },
    ReauthenticateAccount,
    SignOutAccount,
    UpdateAccountSettings {
        confirm_deletions: Option<bool>,
        include_shared_drives: Option<bool>,
        include_shared_with_me: Option<bool>,
        poll_interval_secs: Option<u64>,
        max_upload_kbps: Option<u64>,
        max_download_kbps: Option<u64>,
    },
    ShowConnectAccountDialog,
    IpcEventReceived(IpcEvent),
    ActionDone(Result<String, String>),
    Pruned(Result<PruneResult, String>),
    Tick,
}

#[derive(Debug, Clone)]
pub struct GuiState {
    pub socket_path: PathBuf,
    pub tab: Tab,
    pub theme_mode: ThemePreference,
    pub config_info: ConfigInfo,
    pub accounts: Vec<AccountStatus>,
    pub selected_account: Option<String>,
    pub current_path: String,
    pub entries: Vec<NodeSummary>,
    pub search_query: String,
    pub global_search: bool,
    pub search_results: Vec<NodeSummary>,
    pub folder_web_urls: HashMap<String, String>,
    pub file_filter: FileFilter,
    pub backups: Vec<BackupFolderStatus>,
    pub transfers: Vec<TransferStatus>,
    pub conflicts: Vec<ConflictRecord>,
    pub pending_deletions: Vec<PendingDeletionRecord>,
    pub cache_stats: Vec<CacheStatsReport>,
    pub high_mb_input: String,
    pub low_mb_input: String,
    pub poll_interval_secs: u64,
    pub max_upload_kbps: u64,
    pub max_download_kbps: u64,
    pub settings_synced_account: Option<String>,
    pub status_banner: String,
    pub banner_is_error: bool,
    pub connected: bool,
}

impl GuiState {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            tab: Tab::Files,
            theme_mode: ThemePreference::System,
            config_info: ConfigInfo {
                config_path: String::new(),
                resolved_path: None,
                read_only: false,
                nix_managed: false,
                reason: None,
                cache_dir: String::new(),
                data_dir: String::new(),
                managed_theme: None,
            },
            accounts: Vec::new(),
            selected_account: None,
            current_path: "/".into(),
            entries: Vec::new(),
            search_query: String::new(),
            global_search: false,
            search_results: Vec::new(),
            folder_web_urls: HashMap::new(),
            file_filter: FileFilter::All,
            backups: Vec::new(),
            transfers: Vec::new(),
            conflicts: Vec::new(),
            pending_deletions: Vec::new(),
            cache_stats: Vec::new(),
            high_mb_input: "5120".into(),
            low_mb_input: "4096".into(),
            poll_interval_secs: 15,
            max_upload_kbps: 0,
            max_download_kbps: 0,
            settings_synced_account: None,
            status_banner: "Connecting to drivewayd…".into(),
            banner_is_error: false,
            connected: false,
        }
    }

    pub fn with_config_info(mut self, info: ConfigInfo) -> Self {
        self.config_info = info;
        self
    }

    pub fn active_account_status(&self) -> Option<&AccountStatus> {
        let sel = self.selected_account.as_deref();
        self.accounts
            .iter()
            .find(|a| sel == Some(a.account_id.as_str()))
            .or_else(|| self.accounts.first())
    }

    fn active_account_mut(&mut self) -> Option<&mut AccountStatus> {
        let sel = self.selected_account.clone();
        if let Some(pos) = self
            .accounts
            .iter()
            .position(|a| sel.as_deref() == Some(a.account_id.as_str()))
        {
            return self.accounts.get_mut(pos);
        }
        self.accounts.first_mut()
    }

    pub fn active_cache_stats(&self) -> Option<&CacheStatsReport> {
        let sel = self.selected_account.as_deref();
        self.cache_stats
            .iter()
            .find(|c| sel == Some(c.account_id.as_str()))
            .or_else(|| self.cache_stats.first())
    }

    pub fn current_folder_web_url(&self) -> String {
        match self.current_path.as_str() {
            "/" => MY_DRIVE_WEB_URL.to_string(),
            "/Shared with Me" => SHARED_WITH_ME_WEB_URL.to_string(),
            "/Shared Drives" => SHARED_DRIVES_WEB_URL.to_string(),
            other => self
                .folder_web_urls
                .get(other)
                .cloned()
                .unwrap_or_else(|| MY_DRIVE_WEB_URL.to_string()),
        }
    }

    pub fn filtered_entries(&self) -> Vec<&NodeSummary> {
        let needle = self.search_query.trim().to_ascii_lowercase();
        let using_global = self.global_search && !needle.is_empty();
        let source = if using_global {
            &self.search_results
        } else {
            &self.entries
        };
        source
            .iter()
            .filter(|e| {
                let matches_query = using_global
                    || needle.is_empty()
                    || e.name.to_ascii_lowercase().contains(&needle);
                let matches_filter = match self.file_filter {
                    FileFilter::All => true,
                    FileFilter::Pinned => e.pinned,
                    FileFilter::Cached => e.local_state == LocalState::Cached,
                    FileFilter::CloudOnly => e.local_state == LocalState::CloudOnly,
                    FileFilter::Dirty => e.dirty || e.local_state == LocalState::Dirty,
                };
                matches_query && matches_filter
            })
            .collect()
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
            Message::SetTheme(mode) => self.theme_mode = *mode,
            Message::ToggleTheme => {
                self.theme_mode = match self.theme_mode {
                    ThemePreference::System => ThemePreference::Light,
                    ThemePreference::Light => ThemePreference::Dark,
                    ThemePreference::Dark => ThemePreference::System,
                };
            }
            Message::SelectAccount(id) => {
                self.selected_account = Some(id.clone());
                self.current_path = "/".into();
                self.search_query.clear();
                self.global_search = false;
                self.search_results.clear();
                self.folder_web_urls.clear();
                self.settings_synced_account = None;
            }
            Message::NavigateDir(path) => {
                self.current_path = path.clone();
                self.search_query.clear();
                self.global_search = false;
                self.search_results.clear();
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
                    self.search_query.clear();
                    self.global_search = false;
                    self.search_results.clear();
                }
            }
            Message::SearchChanged(q) => {
                self.search_query = q.clone();
                if q.trim().is_empty() {
                    self.search_results.clear();
                }
            }
            Message::ClearSearch => {
                self.search_query.clear();
                self.search_results.clear();
            }
            Message::ToggleGlobalSearch(on) => {
                self.global_search = *on;
                if !*on {
                    self.search_results.clear();
                }
            }
            Message::SearchResultsLoaded(Ok(entries)) => {
                for e in entries {
                    if e.kind.is_dir() {
                        if let Some(ref url) = e.web_view_link {
                            self.folder_web_urls.insert(e.path.clone(), url.clone());
                        }
                    }
                }
                self.search_results = entries.clone();
            }
            Message::SearchResultsLoaded(Err(e)) => {
                self.status_banner = format!("Search error: {e}");
                self.banner_is_error = true;
            }
            Message::SetFileFilter(f) => self.file_filter = *f,
            Message::ApplyPresetLimits { high_mb, low_mb } => {
                self.high_mb_input = high_mb.to_string();
                self.low_mb_input = low_mb.to_string();
            }
            Message::StatusLoaded(Ok(accounts)) => {
                self.connected = true;
                let selected_missing = self
                    .selected_account
                    .as_deref()
                    .map(|sel| !accounts.iter().any(|a| a.account_id == sel))
                    .unwrap_or(true);
                if selected_missing {
                    self.selected_account = accounts.first().map(|a| a.account_id.clone());
                    self.settings_synced_account = None;
                }
                self.accounts = accounts.clone();
                let sync_needed = self.settings_synced_account.as_deref()
                    != self.selected_account.as_deref()
                    || self.settings_synced_account.is_none();
                if sync_needed {
                    if let Some((acc_id, poll, up, down)) =
                        self.active_account_status().map(|acc| {
                            (
                                acc.account_id.clone(),
                                acc.poll_interval_secs,
                                acc.max_upload_kbps,
                                acc.max_download_kbps,
                            )
                        })
                    {
                        self.poll_interval_secs = poll;
                        self.max_upload_kbps = up;
                        self.max_download_kbps = down;
                        self.settings_synced_account = Some(acc_id);
                    }
                }
                if self.status_banner.starts_with("Connecting")
                    || self.status_banner.starts_with("Disconnected")
                {
                    self.status_banner = format!("Connected ({} account(s))", accounts.len());
                    self.banner_is_error = false;
                }
            }
            Message::StatusLoaded(Err(e)) => {
                self.connected = false;
                self.status_banner = format!("Disconnected: {e}");
                self.banner_is_error = true;
            }
            Message::DirLoaded(Ok(entries)) => {
                for e in entries {
                    if e.kind.is_dir() {
                        if let Some(ref url) = e.web_view_link {
                            self.folder_web_urls.insert(e.path.clone(), url.clone());
                        }
                    }
                }
                self.entries = entries.clone();
            }
            Message::DirLoaded(Err(e)) => {
                self.status_banner = format!("Directory error: {e}");
                self.banner_is_error = true;
            }
            Message::BackupsLoaded(Ok(list)) => {
                self.backups = list.clone();
            }
            Message::TransfersLoaded(Ok(t)) => {
                self.transfers = t.clone();
            }
            Message::ConflictsLoaded(Ok(c)) => {
                self.conflicts = c.clone();
            }
            Message::DeletionsLoaded(Ok(items)) => {
                self.pending_deletions = items.clone();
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
            Message::ConfigInfoLoaded(Ok(info)) => {
                if info.read_only {
                    if let Some(pref) = info
                        .managed_theme
                        .as_deref()
                        .and_then(ThemePreference::from_str_opt)
                    {
                        self.theme_mode = pref;
                    }
                }
                self.config_info = info.clone();
            }
            Message::HighMbChanged(v) => self.high_mb_input = v.clone(),
            Message::LowMbChanged(v) => self.low_mb_input = v.clone(),
            Message::IpcEventReceived(ev) => match ev {
                IpcEvent::StatusChanged {
                    account_id,
                    online,
                    paused,
                    syncing,
                    auth_required,
                } => {
                    self.connected = true;
                    if let Some(acc) = self.accounts.iter_mut().find(|a| a.account_id == *account_id)
                    {
                        acc.online = *online;
                        acc.paused = *paused;
                        acc.syncing = *syncing;
                        acc.auth_required = *auth_required;
                    }
                }
                IpcEvent::TransferUpdated(tr) => {
                    if let Some(existing) = self.transfers.iter_mut().find(|t| t.id == tr.id) {
                        *existing = tr.clone();
                    } else {
                        self.transfers.push(tr.clone());
                        self.transfers.sort_by(|a, b| a.id.cmp(&b.id));
                    }
                }
                IpcEvent::TransferRemoved { id } => {
                    self.transfers.retain(|t| t.id != *id);
                }
                IpcEvent::ConflictDetected(c) => {
                    if let Some(existing) = self.conflicts.iter_mut().find(|x| x.id == c.id) {
                        *existing = c.clone();
                    } else {
                        self.conflicts.push(c.clone());
                        if let Some(acc) = self.active_account_mut() {
                            acc.open_conflicts = acc.open_conflicts.saturating_add(1);
                        }
                    }
                }
                IpcEvent::ConflictResolved { conflict_id, .. } => {
                    let before = self.conflicts.len();
                    self.conflicts.retain(|c| c.id != *conflict_id);
                    if self.conflicts.len() < before {
                        if let Some(acc) = self.active_account_mut() {
                            acc.open_conflicts = acc.open_conflicts.saturating_sub(1);
                        }
                    }
                }
                IpcEvent::DeletionPending(rec) => {
                    if let Some(existing) =
                        self.pending_deletions.iter_mut().find(|d| d.id == rec.id)
                    {
                        *existing = rec.clone();
                    } else {
                        self.pending_deletions.push(rec.clone());
                        if let Some(acc) = self.active_account_mut() {
                            acc.pending_deletions = acc.pending_deletions.saturating_add(1);
                        }
                    }
                }
                IpcEvent::DeletionResolved { deletion_id, .. } => {
                    let before = self.pending_deletions.len();
                    self.pending_deletions.retain(|d| d.id != *deletion_id);
                    if self.pending_deletions.len() < before {
                        if let Some(acc) = self.active_account_mut() {
                            acc.pending_deletions = acc.pending_deletions.saturating_sub(1);
                        }
                    }
                }
                IpcEvent::BackupsChanged | IpcEvent::AccountsChanged => {}
            },
            Message::ActionDone(Ok(text)) => {
                self.status_banner = text.clone();
                self.banner_is_error = false;
                self.settings_synced_account = None;
            }
            Message::ActionDone(Err(e)) => {
                self.status_banner = format!("Error: {e}");
                self.banner_is_error = true;
            }
            Message::Pruned(Ok(r)) => {
                self.status_banner = format!(
                    "Pruned {} ({} chunks)",
                    crate::format::format_bytes(r.freed_bytes),
                    r.removed_chunks
                );
                self.banner_is_error = false;
            }
            Message::Pruned(Err(e)) => {
                self.status_banner = format!("Prune failed: {e}");
                self.banner_is_error = true;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use driveway_core::model::NodeKind;

    fn sample_node(name: &str, state: LocalState, pinned: bool, dirty: bool) -> NodeSummary {
        NodeSummary {
            inode: 1,
            name: name.into(),
            path: format!("/{name}"),
            kind: NodeKind::File,
            size: 1024,
            local_state: state,
            pinned,
            dirty,
            read_only: false,
            web_view_link: None,
            mtime: 0,
            remote_id: name.into(),
            md5: None,
            revision_id: None,
            cached_bytes: 0,
        }
    }

    #[test]
    fn validates_cache_limits_and_navigation() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.apply_pure(&Message::SwitchTab(Tab::Settings));
        assert_eq!(st.tab, Tab::Settings);

        st.apply_pure(&Message::SearchChanged("report".into()));
        st.apply_pure(&Message::NavigateDir("/Projects/Rust/src".into()));
        assert!(st.search_query.is_empty());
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
            auth_required: false,
            last_sync_at: Some(1),
            last_error: None,
            quota_limit: Some(1000),
            quota_usage: 200,
            pending_uploads: 0,
            open_conflicts: 0,
            pending_deletions: 0,
            cached_bytes: 0,
            confirm_deletions: true,
            include_shared_drives: true,
            include_shared_with_me: true,
            poll_interval_secs: 15,
            max_upload_kbps: 0,
            max_download_kbps: 0,
        }])));
        assert!(st.connected);
        assert!(!st.banner_is_error);
        assert_eq!(st.selected_account.as_deref(), Some("personal"));
        st.apply_pure(&Message::StatusLoaded(Err("down".into())));
        assert!(!st.connected);
        assert!(st.banner_is_error);
        assert!(st.status_banner.contains("Disconnected"));
    }

    #[test]
    fn filters_entries_by_search_and_state() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.entries = vec![
            sample_node("Roadmap.pdf", LocalState::Pinned, true, false),
            sample_node("cache.bin", LocalState::Cached, false, false),
            sample_node("Archive.zip", LocalState::CloudOnly, false, false),
            sample_node("Draft.md", LocalState::Dirty, false, true),
        ];

        assert_eq!(st.filtered_entries().len(), 4);

        st.apply_pure(&Message::SetFileFilter(FileFilter::Pinned));
        assert_eq!(
            st.filtered_entries()
                .iter()
                .map(|e| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Roadmap.pdf"]
        );

        st.apply_pure(&Message::SetFileFilter(FileFilter::Cached));
        assert_eq!(st.filtered_entries()[0].name, "cache.bin");

        st.apply_pure(&Message::SetFileFilter(FileFilter::CloudOnly));
        assert_eq!(st.filtered_entries()[0].name, "Archive.zip");

        st.apply_pure(&Message::SetFileFilter(FileFilter::Dirty));
        assert_eq!(st.filtered_entries()[0].name, "Draft.md");

        st.apply_pure(&Message::SetFileFilter(FileFilter::All));
        st.apply_pure(&Message::SearchChanged("ROAD".into()));
        assert_eq!(st.filtered_entries().len(), 1);
        assert_eq!(st.filtered_entries()[0].name, "Roadmap.pdf");

        st.apply_pure(&Message::ClearSearch);
        assert_eq!(st.filtered_entries().len(), 4);
    }

    #[test]
    fn toggles_theme_preference_and_applies_presets() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        assert_eq!(st.theme_mode, ThemePreference::System);
        st.apply_pure(&Message::ToggleTheme);
        assert_eq!(st.theme_mode, ThemePreference::Light);
        st.apply_pure(&Message::ToggleTheme);
        assert_eq!(st.theme_mode, ThemePreference::Dark);
        st.apply_pure(&Message::ToggleTheme);
        assert_eq!(st.theme_mode, ThemePreference::System);
        st.apply_pure(&Message::SetTheme(ThemePreference::Dark));
        assert_eq!(st.theme_mode, ThemePreference::Dark);
        assert_eq!(ThemePreference::from_index(ThemePreference::Dark.to_index()), ThemePreference::Dark);

        st.apply_pure(&Message::ApplyPresetLimits {
            high_mb: 10240,
            low_mb: 8192,
        });
        assert_eq!(st.high_mb_input, "10240");
        assert_eq!(st.low_mb_input, "8192");
    }

    #[test]
    fn gui_prefs_roundtrip_and_live_ipc_events() {
        use driveway_core::model::{ConflictStatus, TransferDirection, TransferState};

        let dir = tempfile::tempdir().unwrap();
        let prefs_path = dir.path().join("gui.json");
        let prefs = GuiPrefs {
            theme: ThemePreference::Dark,
        };
        prefs.save_to(&prefs_path).unwrap();
        assert_eq!(GuiPrefs::load_from(&prefs_path), prefs);

        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.apply_pure(&Message::StatusLoaded(Ok(vec![AccountStatus {
            account_id: "personal".into(),
            email: "me@example.com".into(),
            mount_point: "/home/me/GoogleDrive".into(),
            online: true,
            paused: false,
            syncing: false,
            auth_required: false,
            last_sync_at: None,
            last_error: None,
            quota_limit: Some(1000),
            quota_usage: 100,
            pending_uploads: 0,
            open_conflicts: 0,
            pending_deletions: 0,
            cached_bytes: 0,
            confirm_deletions: true,
            include_shared_drives: true,
            include_shared_with_me: true,
            poll_interval_secs: 15,
            max_upload_kbps: 0,
            max_download_kbps: 0,
        }])));

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::StatusChanged {
            account_id: "personal".into(),
            online: true,
            paused: true,
            syncing: true,
            auth_required: false,
        }));
        let acc = st.active_account_status().unwrap();
        assert!(acc.paused && acc.syncing);

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::TransferUpdated(
            TransferStatus {
                id: "t1".into(),
                account_id: "personal".into(),
                inode: 42,
                path: "/a.bin".into(),
                direction: TransferDirection::Upload,
                state: TransferState::Active,
                bytes_done: 50,
                bytes_total: 100,
                attempts: 1,
                error: None,
                updated_at: 1,
            },
        )));
        assert_eq!(st.transfers.len(), 1);
        st.apply_pure(&Message::IpcEventReceived(IpcEvent::TransferRemoved {
            id: "t1".into(),
        }));
        assert!(st.transfers.is_empty());

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::ConflictDetected(
            ConflictRecord {
                id: 7,
                inode: 42,
                remote_id: "r".into(),
                local_path: "/doc.md".into(),
                local_md5: None,
                remote_md5: None,
                base_revision_id: None,
                remote_revision_id: None,
                staging_path: "/tmp/x".into(),
                status: ConflictStatus::Open,
                detected_at: 1,
            },
        )));
        assert_eq!(st.conflicts.len(), 1);
        assert_eq!(st.active_account_status().unwrap().open_conflicts, 1);

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::ConflictResolved {
            conflict_id: 7,
            status: ConflictStatus::ResolvedKeepLocal,
        }));
        assert!(st.conflicts.is_empty());
        assert_eq!(st.active_account_status().unwrap().open_conflicts, 0);
    }

    #[test]
    fn handles_deletions_tab_and_pending_deletion_events() {
        use driveway_core::model::PendingDeletionStatus;

        assert_eq!(Tab::from_index(1), Tab::Backups);
        assert_eq!(Tab::from_index(2), Tab::Activity);
        assert_eq!(Tab::from_index(3), Tab::Conflicts);
        assert_eq!(Tab::from_index(4), Tab::Deletions);
        assert_eq!(Tab::from_index(5), Tab::Settings);
        assert_eq!(Tab::Backups.stack_name(), "backups");
        assert_eq!(Tab::Deletions.stack_name(), "deletions");

        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        st.apply_pure(&Message::BackupsLoaded(Ok(vec![BackupFolderStatus {
            id: "docs".into(),
            account_id: "personal".into(),
            local_path: "/home/me/Documents".into(),
            remote_path: "/Backups/box/Documents".into(),
            enabled: true,
            mirror_deletions: false,
            tracked_files: 3,
            last_scan_at: Some(10),
            last_error: None,
            excludes: vec!["target/".into()],
        }])));
        assert_eq!(st.backups.len(), 1);
        assert_eq!(st.backups[0].tracked_files, 3);
        st.apply_pure(&Message::StatusLoaded(Ok(vec![AccountStatus {
            account_id: "personal".into(),
            email: "me@example.com".into(),
            mount_point: "/home/me/GoogleDrive".into(),
            online: true,
            paused: false,
            syncing: false,
            auth_required: false,
            last_sync_at: None,
            last_error: None,
            quota_limit: Some(1000),
            quota_usage: 100,
            pending_uploads: 0,
            open_conflicts: 0,
            pending_deletions: 0,
            cached_bytes: 0,
            confirm_deletions: true,
            include_shared_drives: true,
            include_shared_with_me: true,
            poll_interval_secs: 15,
            max_upload_kbps: 0,
            max_download_kbps: 0,
        }])));

        let rec = PendingDeletionRecord {
            id: 11,
            inode: 120,
            remote_id: "r-del".into(),
            local_path: "/Projects/old.md".into(),
            kind: NodeKind::File,
            size: 512,
            status: PendingDeletionStatus::Pending,
            detected_at: 100,
        };
        st.apply_pure(&Message::DeletionsLoaded(Ok(vec![rec.clone()])));
        assert_eq!(st.pending_deletions.len(), 1);

        let rec2 = PendingDeletionRecord {
            id: 12,
            inode: 121,
            remote_id: "r-del-2".into(),
            local_path: "/Archive".into(),
            kind: NodeKind::Folder,
            size: 0,
            status: PendingDeletionStatus::Pending,
            detected_at: 101,
        };
        st.apply_pure(&Message::IpcEventReceived(IpcEvent::DeletionPending(
            rec2.clone(),
        )));
        assert_eq!(st.pending_deletions.len(), 2);
        assert_eq!(st.active_account_status().unwrap().pending_deletions, 1);

        // Duplicate event updates in place without double-counting.
        st.apply_pure(&Message::IpcEventReceived(IpcEvent::DeletionPending(rec2)));
        assert_eq!(st.pending_deletions.len(), 2);
        assert_eq!(st.active_account_status().unwrap().pending_deletions, 1);

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::DeletionResolved {
            deletion_id: 12,
            restored: true,
        }));
        assert_eq!(st.pending_deletions.len(), 1);
        assert_eq!(st.active_account_status().unwrap().pending_deletions, 0);
    }

    #[test]
    fn resolves_folder_web_urls_global_search_and_auth_required() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        assert_eq!(st.current_folder_web_url(), MY_DRIVE_WEB_URL);

        let mut projects = sample_node("Projects", LocalState::Pinned, true, false);
        projects.kind = NodeKind::Folder;
        projects.path = "/Projects".into();
        projects.web_view_link = Some("https://drive.google.com/drive/folders/fld-1".into());
        st.apply_pure(&Message::DirLoaded(Ok(vec![projects])));

        st.apply_pure(&Message::NavigateDir("/Projects".into()));
        assert_eq!(
            st.current_folder_web_url(),
            "https://drive.google.com/drive/folders/fld-1"
        );
        st.apply_pure(&Message::NavigateDir("/Shared with Me".into()));
        assert_eq!(st.current_folder_web_url(), SHARED_WITH_ME_WEB_URL);
        st.apply_pure(&Message::NavigateDir("/Shared Drives".into()));
        assert_eq!(st.current_folder_web_url(), SHARED_DRIVES_WEB_URL);

        let hit = sample_node("Budget.xlsx", LocalState::Pinned, true, false);
        st.apply_pure(&Message::ToggleGlobalSearch(true));
        st.apply_pure(&Message::SearchChanged("bud".into()));
        st.apply_pure(&Message::SearchResultsLoaded(Ok(vec![hit])));
        assert_eq!(st.filtered_entries().len(), 1);
        assert_eq!(st.filtered_entries()[0].name, "Budget.xlsx");
        st.apply_pure(&Message::SetFileFilter(FileFilter::CloudOnly));
        assert!(st.filtered_entries().is_empty());
        st.apply_pure(&Message::SetFileFilter(FileFilter::All));
        st.apply_pure(&Message::ToggleGlobalSearch(false));
        assert!(st.search_results.is_empty());

        st.apply_pure(&Message::StatusLoaded(Ok(vec![AccountStatus {
            account_id: "personal".into(),
            email: "me@example.com".into(),
            mount_point: "/home/me/GoogleDrive".into(),
            online: true,
            paused: false,
            syncing: false,
            auth_required: false,
            last_sync_at: None,
            last_error: None,
            quota_limit: Some(1000),
            quota_usage: 100,
            pending_uploads: 0,
            open_conflicts: 0,
            pending_deletions: 0,
            cached_bytes: 0,
            confirm_deletions: true,
            include_shared_drives: true,
            include_shared_with_me: true,
            poll_interval_secs: 45,
            max_upload_kbps: 1024,
            max_download_kbps: 2048,
        }])));
        assert_eq!(st.poll_interval_secs, 45);
        assert_eq!(st.max_upload_kbps, 1024);
        assert_eq!(st.max_download_kbps, 2048);

        st.apply_pure(&Message::IpcEventReceived(IpcEvent::StatusChanged {
            account_id: "personal".into(),
            online: false,
            paused: false,
            syncing: false,
            auth_required: true,
        }));
        assert!(st.active_account_status().unwrap().auth_required);
    }

    #[test]
    fn loads_config_info_and_applies_managed_theme() {
        let mut st = GuiState::new(PathBuf::from("/tmp/d.sock"));
        assert!(!st.config_info.read_only);
        st.apply_pure(&Message::ConfigInfoLoaded(Ok(ConfigInfo {
            config_path: "/home/u/.config/driveway/config.toml".into(),
            resolved_path: Some("/nix/store/abc-driveway-config.toml".into()),
            read_only: true,
            nix_managed: true,
            reason: Some("Managed declaratively via Nix store (/nix/store)".into()),
            cache_dir: "/mnt/fast/driveway-cache".into(),
            data_dir: "/home/u/.local/share/driveway".into(),
            managed_theme: Some("light".into()),
        })));
        assert!(st.config_info.read_only);
        assert!(st.config_info.nix_managed);
        assert_eq!(st.config_info.cache_dir, "/mnt/fast/driveway-cache");
        assert_eq!(st.theme_mode, ThemePreference::Light);
        assert_eq!(
            ThemePreference::from_str_opt("DARK"),
            Some(ThemePreference::Dark)
        );
    }
}
