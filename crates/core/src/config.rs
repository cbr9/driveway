use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

pub const DEFAULT_API_BASE_URL: &str = "https://www.googleapis.com";
pub const DEFAULT_OAUTH_BASE_URL: &str = "https://oauth2.googleapis.com";
pub const DEFAULT_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_CHUNK_SIZE_BYTES: u64 = 512 * 1024;
pub const UPLOAD_CHUNK_ALIGNMENT_BYTES: u64 = 256 * 1024;
pub const DEFAULT_UPLOAD_CHUNK_BYTES: u64 = 1024 * 1024;
pub const DEFAULT_CACHE_HIGH_WATERMARK_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const DEFAULT_CACHE_LOW_WATERMARK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;
pub const DEFAULT_UPLOAD_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFolderConfig {
    pub id: String,
    pub local_path: PathBuf,
    pub remote_path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mirror_deletions: bool,
    #[serde(default = "crate::ignore::default_backup_excludes")]
    pub excludes: Vec<String>,
}

pub fn default_backup_remote_path(local_path: &Path) -> String {
    let raw_name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder");
    let sanitized = crate::disambiguate::sanitize_name(raw_name);
    let folder = if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        "folder"
    } else {
        sanitized.as_str()
    };
    format!("/Backups/{}/{}", crate::sys::current_hostname(), folder)
}

pub fn make_backup_id(local_path: &Path, existing_ids: &[String]) -> String {
    let raw = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("folder");
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            base.push(lower);
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
    }
    let base = base.trim_matches('-');
    let slug = if base.is_empty() { "folder" } else { base };
    if !existing_ids.iter().any(|id| id == slug) {
        return slug.to_string();
    }
    for n in 2..1000 {
        let cand = format!("{slug}-{n}");
        if !existing_ids.iter().any(|id| id == &cand) {
            return cand;
        }
    }
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{slug}-{suffix}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: String,
    #[serde(default)]
    pub email: String,
    pub mount_point: PathBuf,
    pub oauth_client_id: String,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default = "default_api_base_url")]
    pub api_base_url: String,
    #[serde(default = "default_oauth_base_url")]
    pub oauth_base_url: String,
    #[serde(default = "default_true")]
    pub include_shared_drives: bool,
    #[serde(default = "default_true")]
    pub include_shared_with_me: bool,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub use_file_keyring: bool,
    #[serde(default = "default_true")]
    pub confirm_deletions: bool,
    #[serde(default)]
    pub backup_folders: Vec<BackupFolderConfig>,
}

fn default_api_base_url() -> String {
    DEFAULT_API_BASE_URL.to_string()
}

fn default_oauth_base_url() -> String {
    DEFAULT_OAUTH_BASE_URL.to_string()
}

fn default_true() -> bool {
    true
}

fn default_chunk_size() -> u64 {
    DEFAULT_CHUNK_SIZE_BYTES
}

fn default_upload_chunk_size() -> u64 {
    DEFAULT_UPLOAD_CHUNK_BYTES
}

fn default_cache_high() -> u64 {
    DEFAULT_CACHE_HIGH_WATERMARK_BYTES
}

fn default_cache_low() -> u64 {
    DEFAULT_CACHE_LOW_WATERMARK_BYTES
}

fn default_poll_interval() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}

fn default_upload_concurrency() -> usize {
    DEFAULT_UPLOAD_CONCURRENCY
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_cache_dir")]
    pub cache_dir: PathBuf,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_ipc_socket_path")]
    pub ipc_socket_path: PathBuf,
    #[serde(default = "default_cache_high")]
    pub cache_high_watermark_bytes: u64,
    #[serde(default = "default_cache_low")]
    pub cache_low_watermark_bytes: u64,
    #[serde(default = "default_chunk_size")]
    pub chunk_size_bytes: u64,
    #[serde(default = "default_upload_chunk_size")]
    pub upload_chunk_bytes: u64,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_upload_concurrency")]
    pub upload_concurrency: usize,
    #[serde(default)]
    pub max_upload_kbps: u64,
    #[serde(default)]
    pub max_download_kbps: u64,
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cache_dir: default_cache_dir(),
            data_dir: default_data_dir(),
            ipc_socket_path: default_ipc_socket_path(),
            cache_high_watermark_bytes: DEFAULT_CACHE_HIGH_WATERMARK_BYTES,
            cache_low_watermark_bytes: DEFAULT_CACHE_LOW_WATERMARK_BYTES,
            chunk_size_bytes: DEFAULT_CHUNK_SIZE_BYTES,
            upload_chunk_bytes: DEFAULT_UPLOAD_CHUNK_BYTES,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            upload_concurrency: DEFAULT_UPLOAD_CONCURRENCY,
            max_upload_kbps: 0,
            max_download_kbps: 0,
            accounts: Vec::new(),
        }
    }
}

pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("driveway")
        .join("config.toml")
}

pub fn default_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join("driveway")
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("driveway")
}

pub fn default_ipc_socket_path() -> PathBuf {
    dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("driveway")
        .join("drivewayd.sock")
}

impl Config {
    pub fn load_or_default(path: &Path) -> CoreResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load(path)
    }

    pub fn load(path: &Path) -> CoreResult<Self> {
        let text = std::fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&text)
            .map_err(|e| CoreError::InvalidConfig(format!("failed parsing {path:?}: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| CoreError::InvalidConfig(format!("failed serializing config: {e}")))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.chunk_size_bytes == 0 {
            return Err(CoreError::InvalidConfig("chunk_size_bytes must be > 0".into()));
        }
        if self.upload_chunk_bytes == 0 {
            return Err(CoreError::InvalidConfig("upload_chunk_bytes must be > 0".into()));
        }
        if !self.upload_chunk_bytes.is_multiple_of(UPLOAD_CHUNK_ALIGNMENT_BYTES) {
            return Err(CoreError::InvalidConfig(format!(
                "upload_chunk_bytes must be a multiple of {UPLOAD_CHUNK_ALIGNMENT_BYTES} bytes (256 KiB)"
            )));
        }
        if self.cache_low_watermark_bytes > self.cache_high_watermark_bytes {
            return Err(CoreError::InvalidConfig(
                "cache_low_watermark_bytes must be <= cache_high_watermark_bytes".into(),
            ));
        }
        if self.upload_concurrency == 0 {
            return Err(CoreError::InvalidConfig(
                "upload_concurrency must be >= 1".into(),
            ));
        }
        Ok(())
    }

    pub fn upsert_account(&mut self, account: AccountConfig) {
        if let Some(existing) = self.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account;
        } else {
            self.accounts.push(account);
        }
    }

    pub fn account_data_dir(&self, account_id: &str) -> PathBuf {
        self.data_dir.join("accounts").join(account_id)
    }

    pub fn account_cache_dir(&self, account_id: &str) -> PathBuf {
        self.cache_dir.join("accounts").join(account_id)
    }

    pub fn keyring_dir(&self) -> PathBuf {
        self.data_dir.join("credentials")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let mut cfg = Config {
            cache_dir: dir.path().join("cache"),
            data_dir: dir.path().join("data"),
            ipc_socket_path: dir.path().join("drivewayd.sock"),
            ..Config::default()
        };
        cfg.upsert_account(AccountConfig {
            id: "personal".into(),
            email: "me@example.com".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "client-id.apps.googleusercontent.com".into(),
            oauth_client_secret: Some("secret".into()),
            api_base_url: DEFAULT_API_BASE_URL.into(),
            oauth_base_url: DEFAULT_OAUTH_BASE_URL.into(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
            confirm_deletions: true,
            backup_folders: vec![BackupFolderConfig {
                id: "documents".into(),
                local_path: dir.path().join("Documents"),
                remote_path: "/Backups/host/Documents".into(),
                enabled: true,
                mirror_deletions: false,
                excludes: crate::ignore::default_backup_excludes(),
            }],
        });

        cfg.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, cfg);

        let default_remote = default_backup_remote_path(Path::new("/home/u/Documents"));
        assert!(default_remote.starts_with("/Backups/"));
        assert!(default_remote.ends_with("/Documents"));
        assert_eq!(make_backup_id(Path::new("/home/u/My Docs"), &[]), "my-docs");
        assert_eq!(
            make_backup_id(Path::new("/home/u/My Docs"), &["my-docs".into()]),
            "my-docs-2"
        );
    }

    #[test]
    fn rejects_invalid_watermarks() {
        let cfg = Config {
            cache_high_watermark_bytes: 100,
            cache_low_watermark_bytes: 200,
            ..Config::default()
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_unaligned_upload_chunk_size() {
        let cfg = Config {
            upload_chunk_bytes: 1024,
            ..Config::default()
        };
        assert!(cfg.validate().is_err());
    }
}
