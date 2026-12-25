use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::error::CoreResult;
use crate::model::OAuthTokens;

#[async_trait]
pub trait CredentialStore: Send + Sync {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>>;
    async fn save_tokens(&self, account_id: &str, tokens: &OAuthTokens) -> CoreResult<()>;
    async fn delete_tokens(&self, account_id: &str) -> CoreResult<()>;
}

#[derive(Debug, Default, Clone)]
pub struct MemoryCredentialStore {
    inner: Arc<Mutex<HashMap<String, OAuthTokens>>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl CredentialStore for MemoryCredentialStore {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        Ok(self.inner.lock().await.get(account_id).cloned())
    }

    async fn save_tokens(&self, account_id: &str, tokens: &OAuthTokens) -> CoreResult<()> {
        self.inner
            .lock()
            .await
            .insert(account_id.to_string(), tokens.clone());
        Ok(())
    }

    async fn delete_tokens(&self, account_id: &str) -> CoreResult<()> {
        self.inner.lock().await.remove(account_id);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct FileCredentialStore {
    base_dir: PathBuf,
}

impl FileCredentialStore {
    pub fn new(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    fn path_for(&self, account_id: &str) -> PathBuf {
        let safe: String = account_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.base_dir.join(format!("{safe}.tokens.json"))
    }
}

#[async_trait]
impl CredentialStore for FileCredentialStore {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        let path = self.path_for(account_id);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let tokens = serde_json::from_slice(&bytes)
                    .map_err(|e| crate::error::CoreError::Other(format!("corrupt token file: {e}")))?;
                Ok(Some(tokens))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn save_tokens(&self, account_id: &str, tokens: &OAuthTokens) -> CoreResult<()> {
        tokio::fs::create_dir_all(&self.base_dir).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.base_dir, std::fs::Permissions::from_mode(0o700));
        }

        let path = self.path_for(account_id);
        let tmp = path.with_extension("tmp");
        let data = serde_json::to_vec_pretty(tokens)
            .map_err(|e| crate::error::CoreError::Other(format!("serialize token error: {e}")))?;

        tokio::fs::write(&tmp, &data).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        tokio::fs::rename(&tmp, &path).await?;
        Ok(())
    }

    async fn delete_tokens(&self, account_id: &str) -> CoreResult<()> {
        let path = self.path_for(account_id);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_store_roundtrip() {
        let store = MemoryCredentialStore::new();
        assert!(store.load_tokens("acc1").await.unwrap().is_none());
        let tokens = OAuthTokens {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 9999,
        };
        store.save_tokens("acc1", &tokens).await.unwrap();
        assert_eq!(store.load_tokens("acc1").await.unwrap(), Some(tokens));
        store.delete_tokens("acc1").await.unwrap();
        assert!(store.load_tokens("acc1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn file_store_roundtrip_and_mode_600() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileCredentialStore::new(dir.path().join("creds"));
        let tokens = OAuthTokens {
            access_token: "access-1".into(),
            refresh_token: "refresh-1".into(),
            expires_at: 123456,
        };
        store.save_tokens("user@example.com", &tokens).await.unwrap();
        let loaded = store.load_tokens("user@example.com").await.unwrap();
        assert_eq!(loaded, Some(tokens));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(store.path_for("user@example.com")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        store.delete_tokens("user@example.com").await.unwrap();
        assert!(store.load_tokens("user@example.com").await.unwrap().is_none());
    }
}
