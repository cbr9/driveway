use async_trait::async_trait;

use drivevfs_core::credentials::CredentialStore;
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::model::OAuthTokens;

#[cfg(target_os = "linux")]
const SERVICE_ATTR: &str = "drivevfs";

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "dev.drivevfs.oauth";

#[cfg(target_os = "macos")]
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

#[derive(Debug, Default, Clone)]
pub struct KeyringCredentialStore;

impl KeyringCredentialStore {
    pub fn new() -> Self {
        Self
    }

    #[cfg(target_os = "linux")]
    fn attrs(account_id: &str) -> [(&'static str, &str); 2] {
        [("service", SERVICE_ATTR), ("account_id", account_id)]
    }
}

#[cfg(target_os = "linux")]
#[async_trait]
impl CredentialStore for KeyringCredentialStore {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        let keyring = oo7::Keyring::new()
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
        let keyring = oo7::Keyring::new()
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
        let keyring = oo7::Keyring::new()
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

#[cfg(target_os = "macos")]
#[async_trait]
impl CredentialStore for KeyringCredentialStore {
    async fn load_tokens(&self, account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        use security_framework::passwords::{generic_password, PasswordOptions};

        let opts = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, account_id);
        let secret = match generic_password(opts) {
            Ok(bytes) => bytes,
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(None),
            Err(e) => {
                return Err(CoreError::AuthRequired(format!(
                    "macOS Keychain read failed: {e}"
                )));
            }
        };
        let tokens: OAuthTokens = serde_json::from_slice(&secret)
            .map_err(|e| CoreError::Other(format!("corrupt keychain token json: {e}")))?;
        Ok(Some(tokens))
    }

    async fn save_tokens(&self, account_id: &str, tokens: &OAuthTokens) -> CoreResult<()> {
        use security_framework::passwords::set_generic_password;

        let data = serde_json::to_vec(tokens)
            .map_err(|e| CoreError::Other(format!("serialize token error: {e}")))?;
        set_generic_password(KEYCHAIN_SERVICE, account_id, &data)
            .map_err(|e| CoreError::AuthRequired(format!("macOS Keychain store failed: {e}")))?;
        Ok(())
    }

    async fn delete_tokens(&self, account_id: &str) -> CoreResult<()> {
        use security_framework::passwords::delete_generic_password;

        match delete_generic_password(KEYCHAIN_SERVICE, account_id) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(CoreError::AuthRequired(format!(
                "macOS Keychain delete failed: {e}"
            ))),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[async_trait]
impl CredentialStore for KeyringCredentialStore {
    async fn load_tokens(&self, _account_id: &str) -> CoreResult<Option<OAuthTokens>> {
        Err(CoreError::AuthRequired(
            "no system keyring backend available on this platform; use --file-keyring".into(),
        ))
    }

    async fn save_tokens(&self, _account_id: &str, _tokens: &OAuthTokens) -> CoreResult<()> {
        Err(CoreError::AuthRequired(
            "no system keyring backend available on this platform; use --file-keyring".into(),
        ))
    }

    async fn delete_tokens(&self, _account_id: &str) -> CoreResult<()> {
        Err(CoreError::AuthRequired(
            "no system keyring backend available on this platform; use --file-keyring".into(),
        ))
    }
}
