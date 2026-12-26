//! Interactive OAuth & cloud credential exchange flows for `hermes auth` / `hermes login`:
//! - Nous Portal OAuth 2.0 Device Authorization Grant (RFC 8628)
//! - PKCE S256 (`code_verifier` + `code_challenge`) + local TCP loopback callback server
//! - Cloud token exchange (Vertex AI / Azure OpenAI / AWS Bedrock profile validation)
//! - Atomic `auth.json` credential store persistence (with loopback proxy bypass for tests).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use chrono::Utc;
use hermes_tools::mcp::http::is_loopback_url;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const AUTH_STORE_VERSION: u32 = 1;
pub const DEFAULT_NOUS_PORTAL_URL: &str = "https://portal.nousresearch.com";
pub const DEFAULT_NOUS_CLIENT_ID: &str = "hermes-cli";

/// Persisted `auth.json` schema (`~/.hermes/auth.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthStore {
    #[serde(default = "default_store_version")]
    pub version: u32,
    #[serde(default)]
    pub active_provider: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, StoredAuthProvider>,
}

fn default_store_version() -> u32 {
    AUTH_STORE_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAuthProvider {
    pub provider: String,
    pub auth_type: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

impl AuthStore {
    pub fn load(path: &Path) -> Self {
        match Self::load_strict(path) {
            Ok(store) => store,
            Err(e) => {
                hermes_types::redaction::log_stderr("WARN", "auth", &e);
                Self::default()
            }
        }
    }

    /// Strict loader for write paths: returns `Err` if `auth.json` exists but is corrupt,
    /// preventing accidental wipe of existing provider credentials on `auth add`.
    pub fn load_strict(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str::<Self>(&raw).map_err(|e| {
            format!(
                "corrupt auth store at {} (refusing to overwrite): {e}",
                path.display()
            )
        })
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let payload = serde_json::to_string_pretty(self).unwrap_or_default();
        hermes_memory::fs_utils::atomic_write_text(path, &payload, "auth_")
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    pub fn upsert_provider(&mut self, entry: StoredAuthProvider) {
        self.active_provider = Some(entry.provider.clone());
        self.providers.insert(entry.provider.clone(), entry);
    }

    pub fn remove_provider(&mut self, provider: &str) -> bool {
        let removed = self.providers.remove(provider).is_some();
        if self.active_provider.as_deref() == Some(provider) {
            self.active_provider = self.providers.keys().next().cloned();
        }
        removed
    }
}

fn oauth_http_client(url: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
    if is_loopback_url(url) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}

/// Device code initiation response (RFC 8628).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    #[serde(default = "default_expires_in")]
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_expires_in() -> u64 {
    600
}
fn default_interval() -> u64 {
    5
}

/// OAuth token exchange response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub inference_url: Option<String>,
}

/// Step 1 of Nous Portal Device Code flow: request a `device_code` + `user_code`.
pub async fn request_device_code(
    portal_base_url: &str,
    client_id: &str,
    scope: &str,
) -> Result<DeviceCodeResponse, String> {
    let url = format!(
        "{}/oauth/device/code",
        portal_base_url.trim_end_matches('/')
    );
    let client = oauth_http_client(&url)?;
    let resp = client
        .post(&url)
        .json(&json!({
            "client_id": client_id,
            "scope": scope,
        }))
        .send()
        .await
        .map_err(|e| format!("device code request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "device code endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    resp.json::<DeviceCodeResponse>()
        .await
        .map_err(|e| format!("invalid device code JSON: {e}"))
}

/// Step 2 of Nous Portal Device Code flow: poll `/oauth/token` until approved or timed out.
pub async fn poll_device_token(
    portal_base_url: &str,
    client_id: &str,
    device_code: &str,
    poll_interval: Duration,
    max_attempts: usize,
) -> Result<OAuthTokenResponse, String> {
    let url = format!("{}/oauth/token", portal_base_url.trim_end_matches('/'));
    let client = oauth_http_client(&url)?;
    for attempt in 0..max_attempts.max(1) {
        let resp = client
            .post(&url)
            .json(&json!({
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
                "client_id": client_id,
                "device_code": device_code,
            }))
            .send()
            .await
            .map_err(|e| format!("token poll failed: {e}"))?;

        if resp.status().is_success() {
            return resp
                .json::<OAuthTokenResponse>()
                .await
                .map_err(|e| format!("invalid OAuth token JSON: {e}"));
        }

        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let err_code = body.get("error").and_then(Value::as_str).unwrap_or("");
        if err_code == "authorization_pending" || err_code == "slow_down" {
            if attempt + 1 < max_attempts {
                tokio::time::sleep(poll_interval).await;
                continue;
            }
            return Err("device authorization timed out waiting for approval".to_string());
        }
        return Err(format!(
            "device token exchange failed (HTTP {status}, error={err_code})"
        ));
    }
    Err("device authorization exhausted max poll attempts".to_string())
}

/// PKCE S256 verifier + challenge pair.
#[derive(Debug, Clone)]
pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkcePair {
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        let verifier_bytes: [u8; 32] = rng.random();
        let state_bytes: [u8; 16] = rng.random();
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let state = hex::encode(state_bytes);
        Self {
            verifier,
            challenge,
            state,
        }
    }
}

/// Local TCP loopback callback server for PKCE OAuth authorization code capture.
pub struct PkceLoopbackServer {
    listener: TcpListener,
    pub redirect_uri: String,
}

impl PkceLoopbackServer {
    pub async fn bind() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("failed to bind PKCE loopback listener: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        Ok(Self {
            listener,
            redirect_uri: format!("http://127.0.0.1:{port}/callback"),
        })
    }

    /// Wait for a single `GET /callback?code=...&state=...` redirect and validate `expected_state`.
    pub async fn wait_for_code(
        self,
        expected_state: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let (mut stream, _) = tokio::time::timeout(timeout, self.listener.accept())
            .await
            .map_err(|_| "PKCE loopback callback timed out".to_string())?
            .map_err(|e| format!("PKCE accept failed: {e}"))?;

        let mut buf = [0u8; 4096];
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|e| format!("PKCE read failed: {e}"))?;
        let req_str = String::from_utf8_lossy(&buf[..n]);
        let req_line = req_str.lines().next().unwrap_or("");
        let path_and_query = req_line.split_whitespace().nth(1).unwrap_or("");
        let query = path_and_query.split_once('?').map(|(_, q)| q).unwrap_or("");

        let mut code = None;
        let mut state = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "code" => code = Some(v.to_string()),
                    "state" => state = Some(v.to_string()),
                    _ => {}
                }
            }
        }

        let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h2>Hermes Login Complete</h2><p>You may close this window.</p></body></html>";
        let _ = stream.write_all(html.as_bytes()).await;

        if state.as_deref() != Some(expected_state) {
            return Err("PKCE state mismatch (possible CSRF)".to_string());
        }
        code.filter(|c| !c.is_empty())
            .ok_or_else(|| "PKCE callback missing `code` query parameter".to_string())
    }
}

/// Exchange a PKCE authorization `code` + `verifier` for an OAuth access token.
pub async fn exchange_pkce_code(
    token_url: &str,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthTokenResponse, String> {
    let client = oauth_http_client(token_url)?;
    let resp = client
        .post(token_url)
        .json(&json!({
            "grant_type": "authorization_code",
            "client_id": client_id,
            "code": code,
            "code_verifier": verifier,
            "redirect_uri": redirect_uri,
        }))
        .send()
        .await
        .map_err(|e| format!("PKCE token exchange failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "PKCE token endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    resp.json::<OAuthTokenResponse>()
        .await
        .map_err(|e| format!("invalid PKCE token response: {e}"))
}

/// Exchange cloud credentials (Vertex AI / Azure OpenAI OAuth client-credentials / AWS Bedrock env validation).
pub async fn exchange_cloud_token(
    provider: &str,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
    scope: &str,
) -> Result<StoredAuthProvider, String> {
    let client = oauth_http_client(token_url)?;
    let resp = client
        .post(token_url)
        .form(&[
            ("grant_type", "client_credentials"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("scope", scope),
        ])
        .send()
        .await
        .map_err(|e| format!("{provider} token exchange failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "{provider} token endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let tok: OAuthTokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid {provider} token JSON: {e}"))?;
    Ok(StoredAuthProvider {
        provider: provider.to_string(),
        auth_type: "cloud_oauth".to_string(),
        access_token: tok.access_token,
        refresh_token: tok.refresh_token,
        expires_at: tok
            .expires_in
            .map(|s| (Utc::now() + chrono::Duration::seconds(s as i64)).to_rfc3339()),
        base_url: tok.inference_url,
        updated_at: Utc::now().to_rfc3339(),
    })
}
