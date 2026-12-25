//! Microsoft Graph change-notification webhook server (`:8646`) mirrored from
//! `./reference/hermes-agent/gateway/platforms/msgraph_webhook.py`.
//!
//! - Handles `validationToken` handshake (`200 OK`, `text/plain`)
//! - Validates `clientState` in constant time
//! - Filters resources by `accepted_resources` prefix list
//! - Deduplicates notification receipts

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::adapter::MessageDeduplicator;
use crate::platforms::{constant_time_eq, read_http_request, write_http_response};

pub const DEFAULT_MSGRAPH_PORT: u16 = 8646;
pub const DEFAULT_MSGRAPH_PATH: &str = "/msgraph/webhook";
pub const MAX_MSGRAPH_BODY_BYTES: usize = 1_048_576;

#[derive(Debug, Clone)]
pub struct MsGraphConfig {
    pub webhook_path: String,
    pub client_state: Option<String>,
    pub accepted_resources: Vec<String>,
}

impl Default for MsGraphConfig {
    fn default() -> Self {
        Self {
            webhook_path: DEFAULT_MSGRAPH_PATH.to_string(),
            client_state: None,
            accepted_resources: Vec::new(),
        }
    }
}

pub fn resource_prefix_match(resource: &str, prefix: &str) -> bool {
    resource == prefix || resource.starts_with(&format!("{prefix}/"))
}

pub type MsGraphCallback = Arc<dyn Fn(Value) + Send + Sync + 'static>;

pub struct MsGraphServerHandle {
    pub addr: SocketAddr,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl MsGraphServerHandle {
    pub async fn start(
        bind_addr: &str,
        config: MsGraphConfig,
        on_notification: MsGraphCallback,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("failed to bind msgraph server on '{bind_addr}': {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let cfg = Arc::new(config);
        let dedup = Arc::new(MessageDeduplicator::new(5000, Duration::from_secs(3600)));
        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    res = listener.accept() => {
                        let Ok((mut stream, _)) = res else { break; };
                        let cfg = Arc::clone(&cfg);
                        let dd = Arc::clone(&dedup);
                        let cb = Arc::clone(&on_notification);
                        tokio::spawn(async move {
                            let Ok(req) = read_http_request(&mut stream, MAX_MSGRAPH_BODY_BYTES).await else {
                                return;
                            };
                            if req.method == "GET" && req.path == "/health" {
                                let _ = write_http_response(&mut stream, 200, "application/json", &[], br#"{"status":"ok"}"#).await;
                                return;
                            }
                            if req.path != cfg.webhook_path {
                                let _ = write_http_response(&mut stream, 404, "application/json", &[], br#"{"error":"not found"}"#).await;
                                return;
                            }
                            // Microsoft Graph validation handshake: echo `validationToken` as `text/plain`.
                            if let Some(tok) = req.query.get("validationToken") {
                                let _ = write_http_response(&mut stream, 200, "text/plain; charset=utf-8", &[], tok.as_bytes()).await;
                                return;
                            }
                            let Ok(payload) = serde_json::from_slice::<Value>(&req.body) else {
                                let _ = write_http_response(&mut stream, 400, "application/json", &[], br#"{"error":"invalid JSON"}"#).await;
                                return;
                            };
                            let items = payload
                                .get("value")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let mut accepted = 0usize;
                            for item in items {
                                if let Some(expected_cs) = cfg.client_state.as_deref() {
                                    let got_cs = item.get("clientState").and_then(Value::as_str).unwrap_or("");
                                    if !constant_time_eq(got_cs.as_bytes(), expected_cs.as_bytes()) {
                                        continue;
                                    }
                                }
                                let resource = item.get("resource").and_then(Value::as_str).unwrap_or("");
                                if !cfg.accepted_resources.is_empty()
                                    && !cfg.accepted_resources.iter().any(|p| resource_prefix_match(resource, p))
                                {
                                    continue;
                                }
                                let receipt = format!(
                                    "{}:{}:{}",
                                    item.get("subscriptionId").and_then(Value::as_str).unwrap_or(""),
                                    item.get("changeType").and_then(Value::as_str).unwrap_or(""),
                                    resource
                                );
                                if dd.is_duplicate(&receipt) {
                                    continue;
                                }
                                accepted += 1;
                                (cb)(item);
                            }
                            let resp = json!({ "accepted": accepted }).to_string();
                            let _ = write_http_response(&mut stream, 202, "application/json", &[], resp.as_bytes()).await;
                        });
                    }
                }
            }
        });

        Ok(Self { addr, cancel, task })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(self) {
        self.cancel.cancel();
        self.task.abort();
    }
}
