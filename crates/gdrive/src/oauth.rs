use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

use driveway_core::config::DEFAULT_OAUTH_AUTH_URL;
use driveway_core::credentials::CredentialStore;
use driveway_core::error::{CoreError, CoreResult};
use driveway_core::model::OAuthTokens;

pub const GOOGLE_DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
pub const DEFAULT_OAUTH_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Self {
        let mut verifier_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut verifier_bytes);
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);

        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(digest);

        let mut state_bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut state_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);

        Self {
            verifier,
            challenge,
            state,
        }
    }

    pub fn build_auth_url(&self, auth_endpoint: &str, client_id: &str, redirect_uri: &str) -> CoreResult<String> {
        let mut url = Url::parse(auth_endpoint)
            .map_err(|e| CoreError::InvalidConfig(format!("invalid auth url: {e}")))?;
        url.query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", GOOGLE_DRIVE_SCOPE)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("code_challenge", &self.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &self.state);
        Ok(url.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_pkce_loopback_login(
    http: &reqwest::Client,
    oauth_base_url: &str,
    auth_url_base: Option<&str>,
    client_id: &str,
    client_secret: Option<&str>,
    account_id: &str,
    creds: &dyn CredentialStore,
    open_browser: bool,
) -> CoreResult<OAuthTokens> {
    run_pkce_loopback_login_with_options(
        http,
        oauth_base_url,
        auth_url_base,
        client_id,
        client_secret,
        account_id,
        creds,
        open_browser,
        DEFAULT_OAUTH_TIMEOUT,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_pkce_loopback_login_with_options(
    http: &reqwest::Client,
    oauth_base_url: &str,
    auth_url_base: Option<&str>,
    client_id: &str,
    client_secret: Option<&str>,
    account_id: &str,
    creds: &dyn CredentialStore,
    open_browser: bool,
    timeout: Duration,
    auth_url_tx: Option<tokio::sync::oneshot::Sender<String>>,
) -> CoreResult<OAuthTokens> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");
    let pkce = PkceChallenge::generate();
    let auth_url = pkce.build_auth_url(
        auth_url_base.unwrap_or(DEFAULT_OAUTH_AUTH_URL),
        client_id,
        &redirect_uri,
    )?;

    if let Some(tx) = auth_url_tx {
        let _ = tx.send(auth_url.clone());
    }
    eprintln!("Open this URL to authorize driveway:\n\n  {auth_url}\n");
    if open_browser {
        let _ = std::process::Command::new("xdg-open").arg(&auth_url).spawn();
    }

    let html_ok = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h2>Authorization complete</h2><p>You can close this tab and return to driveway.</p></body></html>";
    let html_err = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h2>Authorization failed</h2></body></html>";
    let http_not_found = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";

    let code = tokio::time::timeout(timeout, async {
        loop {
            let (mut stream, _) = listener.accept().await?;
            let mut buf = [0u8; 4096];
            let n = match stream.read(&mut buf).await {
                Ok(0) => continue,
                Ok(n) => n,
                Err(_) => continue,
            };
            let req_line = std::str::from_utf8(&buf[..n])
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("");
            let path_and_query = req_line.split_whitespace().nth(1).unwrap_or("/");
            let Ok(callback_url) = Url::parse(&format!("http://127.0.0.1{path_and_query}")) else {
                let _ = stream.write_all(http_not_found.as_bytes()).await;
                continue;
            };
            if callback_url.path() == "/favicon.ico" {
                let _ = stream.write_all(http_not_found.as_bytes()).await;
                continue;
            }

            let mut code = None;
            let mut state = None;
            let mut err_param = None;
            for (k, v) in callback_url.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "error" => err_param = Some(v.into_owned()),
                    _ => {}
                }
            }

            if code.is_none() && err_param.is_none() {
                let _ = stream.write_all(http_not_found.as_bytes()).await;
                continue;
            }

            if let Some(e) = err_param {
                let _ = stream.write_all(html_err.as_bytes()).await;
                let _ = stream.flush().await;
                return Err(CoreError::AuthRequired(format!("oauth error: {e}")));
            }
            if state.as_deref() != Some(pkce.state.as_str()) {
                let _ = stream.write_all(html_err.as_bytes()).await;
                let _ = stream.flush().await;
                return Err(CoreError::AuthRequired("oauth state mismatch".into()));
            }
            let Some(code) = code else {
                let _ = stream.write_all(html_err.as_bytes()).await;
                let _ = stream.flush().await;
                return Err(CoreError::AuthRequired("missing authorization code".into()));
            };

            let _ = stream.write_all(html_ok.as_bytes()).await;
            let _ = stream.flush().await;
            return Ok(code);
        }
    })
    .await
    .map_err(|_| CoreError::AuthRequired("oauth login timed out waiting for callback".into()))??;

    let token_url = format!("{}/oauth2/token", oauth_base_url.trim_end_matches('/'));
    let token_url_google = format!("{}/token", oauth_base_url.trim_end_matches('/'));
    let endpoint = if oauth_base_url.contains("oauth2.googleapis.com") {
        token_url_google
    } else {
        token_url
    };

    let mut form = vec![
        ("code", code),
        ("client_id", client_id.to_string()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code".to_string()),
        ("code_verifier", pkce.verifier),
    ];
    if let Some(secret) = client_secret {
        if !secret.is_empty() {
            form.push(("client_secret", secret.to_string()));
        }
    }

    let resp = http
        .post(&endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|e| CoreError::Offline(format!("token exchange failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(CoreError::AuthRequired(format!(
            "token exchange returned {status}: {body}"
        )));
    }

    let parsed: TokenEndpointResponse = resp
        .json()
        .await
        .map_err(|e| CoreError::Api(format!("invalid token response: {e}")))?;
    let refresh_token = parsed
        .refresh_token
        .ok_or_else(|| CoreError::AuthRequired("no refresh_token returned".into()))?;
    let tokens = OAuthTokens {
        access_token: parsed.access_token,
        refresh_token,
        expires_at: Utc::now().timestamp() + parsed.expires_in,
    };
    creds.save_tokens(account_id, &tokens).await?;
    Ok(tokens)
}

pub struct TokenManager {
    http: reqwest::Client,
    oauth_base_url: String,
    client_id: String,
    client_secret: Option<String>,
    account_id: String,
    creds: Arc<dyn CredentialStore>,
    lock: Mutex<Option<OAuthTokens>>,
}

impl TokenManager {
    pub fn new(
        http: reqwest::Client,
        oauth_base_url: String,
        client_id: String,
        client_secret: Option<String>,
        account_id: String,
        creds: Arc<dyn CredentialStore>,
    ) -> Self {
        Self {
            http,
            oauth_base_url,
            client_id,
            client_secret,
            account_id,
            creds,
            lock: Mutex::new(None),
        }
    }

    pub async fn access_token(&self) -> CoreResult<String> {
        let mut guard = self.lock.lock().await;
        if guard.is_none() {
            *guard = self.creds.load_tokens(&self.account_id).await?;
        }
        let tokens = guard
            .clone()
            .ok_or_else(|| CoreError::AuthRequired(format!("no tokens for {}", self.account_id)))?;
        let now = Utc::now().timestamp();
        if !tokens.is_expired_within(now, 60) {
            return Ok(tokens.access_token);
        }
        let refreshed = self.refresh_locked(&tokens.refresh_token).await?;
        let access = refreshed.access_token.clone();
        *guard = Some(refreshed);
        Ok(access)
    }

    pub async fn force_refresh(&self, failed_token: &str) -> CoreResult<String> {
        let mut guard = self.lock.lock().await;
        if guard.is_none() {
            *guard = self.creds.load_tokens(&self.account_id).await?;
        }
        let tokens = guard
            .clone()
            .ok_or_else(|| CoreError::AuthRequired(format!("no tokens for {}", self.account_id)))?;
        // Another task may already have refreshed while we waited on the mutex.
        if tokens.access_token != failed_token {
            return Ok(tokens.access_token);
        }
        let refreshed = self.refresh_locked(&tokens.refresh_token).await?;
        let access = refreshed.access_token.clone();
        *guard = Some(refreshed);
        Ok(access)
    }

    async fn refresh_locked(&self, refresh_token: &str) -> CoreResult<OAuthTokens> {
        let base = self.oauth_base_url.trim_end_matches('/');
        let endpoint = if base.contains("oauth2.googleapis.com") {
            format!("{base}/token")
        } else {
            format!("{base}/oauth2/token")
        };

        let mut form = vec![
            ("refresh_token", refresh_token.to_string()),
            ("client_id", self.client_id.clone()),
            ("grant_type", "refresh_token".to_string()),
        ];
        if let Some(ref secret) = self.client_secret {
            if !secret.is_empty() {
                form.push(("client_secret", secret.clone()));
            }
        }

        let resp = self
            .http
            .post(&endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|e| CoreError::Offline(format!("token refresh network error: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(CoreError::AuthRequired(format!(
                "token refresh returned {status}: {body}"
            )));
        }

        let parsed: TokenEndpointResponse = resp
            .json()
            .await
            .map_err(|e| CoreError::Api(format!("invalid refresh response: {e}")))?;
        let next = OAuthTokens {
            access_token: parsed.access_token,
            refresh_token: parsed
                .refresh_token
                .unwrap_or_else(|| refresh_token.to_string()),
            expires_at: Utc::now().timestamp() + parsed.expires_in,
        };
        self.creds.save_tokens(&self.account_id, &next).await?;
        Ok(next)
    }
}
