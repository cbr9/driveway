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
    #[serde(default)]
    pub id: String,
    pub local_path: PathBuf,
    #[serde(default)]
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
    #[serde(default)]
    pub oauth_client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id_file: Option<PathBuf>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_secret_file: Option<PathBuf>,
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

impl AccountConfig {
    /// Returns the OAuth Client ID from `oauth_client_id_file` (if configured) or `oauth_client_id`.
    pub fn resolved_oauth_client_id(&self) -> CoreResult<String> {
        if let Some(ref path) = self.oauth_client_id_file {
            let content = std::fs::read_to_string(path).map_err(|e| {
                CoreError::InvalidConfig(format!(
                    "failed reading oauth_client_id_file {}: {e}",
                    path.display()
                ))
            })?;
            let trimmed = content.trim().to_string();
            if trimmed.is_empty() {
                return Err(CoreError::InvalidConfig(format!(
                    "oauth_client_id_file {} is empty",
                    path.display()
                )));
            }
            return Ok(trimmed);
        }
        Ok(self.oauth_client_id.trim().to_string())
    }

    /// Returns the optional OAuth Client Secret from `oauth_client_secret_file` or `oauth_client_secret`.
    pub fn resolved_oauth_client_secret(&self) -> CoreResult<Option<String>> {
        if let Some(ref path) = self.oauth_client_secret_file {
            let content = std::fs::read_to_string(path).map_err(|e| {
                CoreError::InvalidConfig(format!(
                    "failed reading oauth_client_secret_file {}: {e}",
                    path.display()
                ))
            })?;
            let trimmed = content.trim().to_string();
            return Ok((!trimmed.is_empty()).then_some(trimmed));
        }
        Ok(self.oauth_client_secret.clone())
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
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
            theme: None,
            accounts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigStatus {
    pub config_path: String,
    #[serde(default)]
    pub resolved_path: Option<String>,
    pub read_only: bool,
    pub nix_managed: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

pub fn expand_tilde_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if s == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    }
    path.to_path_buf()
}

/// Recursively moves regular files and directories from `src` into `dst`,
/// falling back to `copy` + `remove_file` across different filesystems (`EXDEV`).
pub fn move_dir_contents(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ftype.is_dir() {
            std::fs::create_dir_all(&target)?;
            move_dir_contents(&entry.path(), &target)?;
            let _ = std::fs::remove_dir(entry.path());
        } else if ftype.is_file() && std::fs::rename(entry.path(), &target).is_err() {
            std::fs::copy(entry.path(), &target)?;
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub fn is_nix_store_path(path: &Path) -> bool {
    if path.starts_with("/nix/store") {
        return true;
    }
    if let Ok(target) = std::fs::read_link(path) {
        if target.starts_with("/nix/store") {
            return true;
        }
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        if canon.starts_with("/nix/store") {
            return true;
        }
    }
    false
}

/// Inspects a config file path (including symlinks and parent directories) to detect
/// read-only files and declarative Nix store configurations without modifying disk.
pub fn inspect_config_path(path: &Path) -> ConfigStatus {
    let config_path = path.to_string_lossy().into_owned();
    let link_target = std::fs::read_link(path).ok();
    let canonical = std::fs::canonicalize(path).ok();
    let resolved_path = canonical
        .as_ref()
        .or(link_target.as_ref())
        .map(|p| p.to_string_lossy().into_owned());

    let forced_ro = std::env::var("DRIVEWAY_READ_ONLY_CONFIG")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);

    if is_nix_store_path(path) {
        return ConfigStatus {
            config_path,
            resolved_path,
            read_only: true,
            nix_managed: true,
            reason: Some("Managed declaratively via Nix store (/nix/store)".into()),
        };
    }
    if forced_ro {
        return ConfigStatus {
            config_path,
            resolved_path,
            read_only: true,
            nix_managed: false,
            reason: Some("Configuration marked read-only by DRIVEWAY_READ_ONLY_CONFIG".into()),
        };
    }

    if let Ok(sym_meta) = std::fs::symlink_metadata(path) {
        let target_meta = std::fs::metadata(path).ok();
        let meta_ro = target_meta
            .as_ref()
            .map(|m| m.permissions().readonly())
            .unwrap_or_else(|| sym_meta.permissions().readonly());
        if meta_ro {
            return ConfigStatus {
                config_path,
                resolved_path,
                read_only: true,
                nix_managed: false,
                reason: Some("Configuration file is read-only".into()),
            };
        }
        if let Err(err) = std::fs::OpenOptions::new().append(true).open(path) {
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || err.raw_os_error() == Some(30)
            {
                return ConfigStatus {
                    config_path,
                    resolved_path,
                    read_only: true,
                    nix_managed: false,
                    reason: Some("Configuration file is read-only".into()),
                };
            }
        }
    } else {
        let mut ancestor = path.parent();
        while let Some(dir) = ancestor {
            if dir.exists() {
                if is_nix_store_path(dir) {
                    return ConfigStatus {
                        config_path,
                        resolved_path: Some(dir.to_string_lossy().into_owned()),
                        read_only: true,
                        nix_managed: true,
                        reason: Some("Managed declaratively via Nix store (/nix/store)".into()),
                    };
                }
                if let Ok(meta) = std::fs::metadata(dir) {
                    if meta.permissions().readonly() {
                        return ConfigStatus {
                            config_path,
                            resolved_path: Some(dir.to_string_lossy().into_owned()),
                            read_only: true,
                            nix_managed: false,
                            reason: Some("Configuration directory is read-only".into()),
                        };
                    }
                }
                break;
            }
            ancestor = dir.parent();
        }
    }

    ConfigStatus {
        config_path,
        resolved_path,
        read_only: false,
        nix_managed: false,
        reason: None,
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
        let mut cfg: Self = toml::from_str(&text)
            .map_err(|e| CoreError::InvalidConfig(format!("failed parsing {path:?}: {e}")))?;
        cfg.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    /// Expands `~/` paths and populates omitted declarative backup `id` / `remote_path` values.
    pub fn normalize(&mut self) {
        self.cache_dir = expand_tilde_path(&self.cache_dir);
        self.data_dir = expand_tilde_path(&self.data_dir);
        self.ipc_socket_path = expand_tilde_path(&self.ipc_socket_path);
        for acc in &mut self.accounts {
            acc.mount_point = expand_tilde_path(&acc.mount_point);
            acc.oauth_client_id_file = acc
                .oauth_client_id_file
                .as_ref()
                .map(|p| expand_tilde_path(p));
            acc.oauth_client_secret_file = acc
                .oauth_client_secret_file
                .as_ref()
                .map(|p| expand_tilde_path(p));
            let mut seen_ids: Vec<String> = acc
                .backup_folders
                .iter()
                .filter(|b| !b.id.trim().is_empty())
                .map(|b| b.id.clone())
                .collect();
            for b in &mut acc.backup_folders {
                b.local_path = expand_tilde_path(&b.local_path);
                if b.id.trim().is_empty() {
                    let generated = make_backup_id(&b.local_path, &seen_ids);
                    seen_ids.push(generated.clone());
                    b.id = generated;
                }
                if b.remote_path.trim().is_empty() {
                    b.remote_path = default_backup_remote_path(&b.local_path);
                }
            }
        }
    }

    pub fn save(&self, path: &Path) -> CoreResult<()> {
        let status = inspect_config_path(path);
        if status.read_only {
            return Err(CoreError::ReadOnlyConfig(
                status
                    .reason
                    .unwrap_or_else(|| "configuration file is read-only".into()),
            ));
        }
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
        if let Some(ref t) = self.theme {
            if !matches!(t.trim().to_ascii_lowercase().as_str(), "system" | "light" | "dark") {
                return Err(CoreError::InvalidConfig(format!(
                    "invalid theme '{t}': expected system, light, or dark"
                )));
            }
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
            oauth_client_id_file: None,
            oauth_client_secret: Some("secret".into()),
            oauth_client_secret_file: None,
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

    #[test]
    fn inspects_read_only_and_nix_config_paths_and_refuses_save() {
        assert!(is_nix_store_path(Path::new("/nix/store/abc-driveway-config.toml")));
        let nix_status = inspect_config_path(Path::new("/nix/store/abc-driveway-config.toml"));
        assert!(nix_status.read_only);
        assert!(nix_status.nix_managed);

        let dir = tempfile::tempdir().unwrap();
        let writable = dir.path().join("writable.toml");
        Config::default().save(&writable).unwrap();
        let w_status = inspect_config_path(&writable);
        assert!(!w_status.read_only);
        assert!(!w_status.nix_managed);

        let ro_target = dir.path().join("readonly.toml");
        Config::default().save(&ro_target).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ro_target, std::fs::Permissions::from_mode(0o444)).unwrap();
        }
        let ro_status = inspect_config_path(&ro_target);
        assert!(ro_status.read_only);
        assert!(matches!(
            Config::default().save(&ro_target),
            Err(CoreError::ReadOnlyConfig(_))
        ));

        #[cfg(unix)]
        {
            let link = dir.path().join("linked.toml");
            std::os::unix::fs::symlink(&ro_target, &link).unwrap();
            let link_status = inspect_config_path(&link);
            assert!(link_status.read_only);
            assert!(matches!(
                Config::default().save(&link),
                Err(CoreError::ReadOnlyConfig(_))
            ));
            // Symlink itself must remain intact.
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&ro_target, std::fs::Permissions::from_mode(0o644));
        }
    }

    #[test]
    fn loads_declarative_config_with_secret_files_and_theme() {
        let dir = tempfile::tempdir().unwrap();
        let id_file = dir.path().join("client_id");
        let secret_file = dir.path().join("client_secret");
        std::fs::write(&id_file, "my-client-id.apps.googleusercontent.com\n").unwrap();
        std::fs::write(&secret_file, "my-secret\n").unwrap();

        let cfg_path = dir.path().join("config.toml");
        let toml_text = format!(
            r#"
theme = "dark"

[[accounts]]
id = "personal"
mount_point = "/tmp/driveway-mnt"
oauth_client_id_file = "{}"
oauth_client_secret_file = "{}"

[[accounts.backup_folders]]
local_path = "/tmp/my-docs"
"#,
            id_file.display(),
            secret_file.display()
        );
        std::fs::write(&cfg_path, toml_text).unwrap();

        let cfg = Config::load(&cfg_path).unwrap();
        assert_eq!(cfg.theme.as_deref(), Some("dark"));
        let acc = &cfg.accounts[0];
        assert_eq!(
            acc.resolved_oauth_client_id().unwrap(),
            "my-client-id.apps.googleusercontent.com"
        );
        assert_eq!(
            acc.resolved_oauth_client_secret().unwrap().as_deref(),
            Some("my-secret")
        );
        assert_eq!(acc.backup_folders[0].id, "my-docs");
        assert!(acc.backup_folders[0].remote_path.starts_with("/Backups/"));

        let bad = Config {
            theme: Some("neon".into()),
            ..Config::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn moves_nested_dir_contents() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::write(src.join("nested/b.txt"), b"beta").unwrap();

        move_dir_contents(&src, &dst).unwrap();
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(dst.join("nested/b.txt")).unwrap(), b"beta");
        assert!(!src.join("a.txt").exists());
        assert!(!src.join("nested/b.txt").exists());
    }
}
