use async_trait::async_trait;
use oo7::Keyring;

use drivevfs_core::credentials::CredentialStore;
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::model::OAuthTokens;

const SERVICE_ATTR: &str = "drivevfs";

#[derive(Debug, Default, Clone)]
pub struct KeyringCredentialStore;

impl KeyringCredentialStore {
    pub fn new() -> Self {
        Self
    }

    fn attrs(account_id: &str) -> [(&'static str, &str); 2] {
        [("service", SERVICE_ATTR), ("account_id", account_id)]
    }
}

#[async_trait]
impl CredentialStore for KeyringCredentialStore {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        let keyring = Keyring::new()
            .await
            .map_err(|e| CoreError::AuthRequired(format!("secret service unavailable: {e}")))?;
        let attrs = Self::attrs(account_id);
        let items = keyring
            .search_items(&attrs.as_slice())
            .await
            .map_err(|e| CoreError::AuthRequired(format!("keyring search failed: {e}")))?;
        let Some(item) = items.into_iter().next() else {
            return Ok(None);
        };
        let secret = item
            .secret()
            .await
            .map_err(|e| CoreError::AuthRequired(format!("keyring secret read failed: {e}")))?;
        let tokens: OAuthTokens = serde_json::from_slice(&secret)
            .map_err(|e| CoreError::Other(format!("corrupt keyring token json: {e}")))?;
        Ok(Some(tokens))
    }

    async fn save_tokens(&self, account_id: &str, tokens: &OAuthTokens) -> CoreResult<()> {
        let keyring = Keyring::new()
            .await
            .map_err(|e| CoreError::AuthRequired(format!("secret service unavailable: {e}")))?;
        let data = serde_json::to_vec(tokens)
            .map_err(|e| CoreError::Other(format!("serialize token error: {e}")))?;
        let label = format!("drivevfs OAuth token ({account_id})");
        let attrs = Self::attrs(account_id);
        keyring
            .create_item(&label, &attrs.as_slice(), data, true)
            .await
            .map_err(|e| CoreError::AuthRequired(format!("keyring store failed: {e}")))?;
        Ok(())
    }

    async fn delete_tokens(&self, account_id: &str) -> CoreResult<()> {
        let keyring = Keyring::new()
            .await
            .map_err(|e| CoreError::AuthRequired(format!("secret service unavailable: {e}")))?;
        let attrs = Self::attrs(account_id);
        keyring
            .delete(&attrs.as_slice())
            .await
            .map_err(|e| CoreError::AuthRequired(format!("keyring delete failed: {e}")))?;
        Ok(())
    }
}
