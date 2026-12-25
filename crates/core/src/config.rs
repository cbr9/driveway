use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

pub const DEFAULT_API_BASE_URL: &str = "https://www.googleapis.com";
pub const DEFAULT_OAUTH_BASE_URL: &str = "https://oauth2.googleapis.com";
pub const DEFAULT_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_CHUNK_SIZE_BYTES: u64 = 512 * 1024;
pub const DEFAULT_UPLOAD_CHUNK_BYTES: u64 = 1024 * 1024;
pub const DEFAULT_CACHE_HIGH_WATERMARK_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub const DEFAULT_CACHE_LOW_WATERMARK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default = "default_provider")]
    pub provider: String,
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
}

fn default_provider() -> String {
    "gdrive".to_string()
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VfsBackend {
    #[default]
    Auto,
    Fuse3,
    Nfs,
}

impl VfsBackend {
    pub const fn resolve(self) -> Self {
        match self {
            Self::Auto => {
                #[cfg(target_os = "macos")]
                {
                    Self::Nfs
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Self::Fuse3
                }
            }
            other => other,
        }
    }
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
    #[serde(default)]
    pub vfs_backend: VfsBackend,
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
            vfs_backend: VfsBackend::default(),
            accounts: Vec::new(),
        }
    }
}

pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("drivevfs")
        .join("config.toml")
}

pub fn default_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from(".cache"))
        .join("drivevfs")
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from(".local/share"))
        .join("drivevfs")
}

pub fn default_ipc_socket_path() -> PathBuf {
    dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("drivevfs")
        .join("drivevfsd.sock")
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
        if self.cache_low_watermark_bytes > self.cache_high_watermark_bytes {
            return Err(CoreError::InvalidConfig(
                "cache_low_watermark_bytes must be <= cache_high_watermark_bytes".into(),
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
            ipc_socket_path: dir.path().join("drivevfsd.sock"),
            ..Config::default()
        };
        cfg.upsert_account(AccountConfig {
            id: "personal".into(),
            email: "me@example.com".into(),
            provider: "gdrive".into(),
            mount_point: dir.path().join("mnt"),
            oauth_client_id: "client-id.apps.googleusercontent.com".into(),
            oauth_client_secret: Some("secret".into()),
            api_base_url: DEFAULT_API_BASE_URL.into(),
            oauth_base_url: DEFAULT_OAUTH_BASE_URL.into(),
            include_shared_drives: true,
            include_shared_with_me: true,
            read_only: false,
            use_file_keyring: false,
        });

        cfg.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, cfg);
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
    fn vfs_backend_roundtrip_and_resolve() {
        let cfg = Config {
            vfs_backend: VfsBackend::Nfs,
            ..Config::default()
        };
        let toml_text = toml::to_string(&cfg).unwrap();
        let parsed: Config = toml::from_str(&toml_text).unwrap();
        assert_eq!(parsed.vfs_backend, VfsBackend::Nfs);
        assert_eq!(VfsBackend::Fuse3.resolve(), VfsBackend::Fuse3);
        assert_eq!(VfsBackend::Nfs.resolve(), VfsBackend::Nfs);
        #[cfg(target_os = "macos")]
        assert_eq!(VfsBackend::Auto.resolve(), VfsBackend::Nfs);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(VfsBackend::Auto.resolve(), VfsBackend::Fuse3);
    }
}
