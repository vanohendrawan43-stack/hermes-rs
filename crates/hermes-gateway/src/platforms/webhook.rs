//! Generic Webhook server (`:8644`) mirrored 1:1 from
//! `./reference/hermes-agent/gateway/platforms/webhook.py`, `webhook_replay.py`,
//! and `webhook_coalesce.py`.
//!
//! Supports:
//! - HMAC-SHA256 verification for **GitHub** (`X-Hub-Signature-256`), **GitLab** (`X-Gitlab-Token`),
//!   **Linear** (`Linear-Signature`), **Svix / Standard Webhooks** (`svix-id` + `svix-timestamp` + `svix-signature`),
//!   and **Generic V2** (`X-Webhook-Timestamp` + `X-Webhook-Signature`, rejecting unsigned/body-only V1).
//! - Signed-content replay deduplication (TTL cache).
//! - Event coalescing/batching (`WebhookCoalescer`).
//! - `{dotted.key}` prompt template rendering.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::adapter::MessageDeduplicator;
use crate::platforms::{HttpRequest, constant_time_eq, read_http_request, write_http_response};

pub const DEFAULT_WEBHOOK_PORT: u16 = 8644;
pub const MAX_WEBHOOK_BODY_BYTES: usize = 1_048_576;
pub const TIMESTAMP_FRESHNESS_SECS: i64 = 300;

static TEMPLATE_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"\{([a-zA-Z0-9_.]+)\}").expect("valid TEMPLATE_KEY_RE")
});

/// Compute raw HMAC-SHA256 (`RFC 2104`) without needing an extra crate.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut o_key_pad = [0x5cu8; BLOCK_SIZE];
    let mut i_key_pad = [0x36u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        o_key_pad[i] ^= key_block[i];
        i_key_pad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookSignatureScheme {
    GitHub,
    GitLab,
    Linear,
    Svix,
    GenericV2,
}

#[derive(Debug, Clone)]
pub struct WebhookRouteConfig {
    pub path: String,
    pub secret: String,
    pub scheme: Option<WebhookSignatureScheme>,
    pub prompt_template: String,
    pub coalesce_window_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWebhook {
    pub scheme: WebhookSignatureScheme,
    pub delivery_id: String,
}

/// Verify webhook signature against `headers`, `body`, `secret`, and `now_secs`.
pub fn verify_webhook_signature(
    headers: &BTreeMap<String, String>,
    body: &[u8],
    secret: &str,
    pinned_scheme: Option<WebhookSignatureScheme>,
    now_secs: i64,
) -> Result<VerifiedWebhook, String> {
    let get_hdr = |name: &str| headers.get(&name.to_ascii_lowercase()).map(String::as_str);

    // 1. GitHub: `X-Hub-Signature-256: sha256=<hex>`
    if matches!(pinned_scheme, None | Some(WebhookSignatureScheme::GitHub))
        && let Some(sig_hdr) = get_hdr("x-hub-signature-256")
        && let Some(sig_hex) = sig_hdr.strip_prefix("sha256=")
    {
        let expected = hex::encode(hmac_sha256(secret.as_bytes(), body));
        if constant_time_eq(sig_hex.trim().as_bytes(), expected.as_bytes()) {
            let delivery_id = format!("sha256:{}", hex::encode(Sha256::digest(body)));
            return Ok(VerifiedWebhook {
                scheme: WebhookSignatureScheme::GitHub,
                delivery_id,
            });
        }
        return Err("invalid GitHub HMAC signature".to_string());
    }

    // 2. GitLab: `X-Gitlab-Token: <secret>`
    if matches!(pinned_scheme, None | Some(WebhookSignatureScheme::GitLab))
        && let Some(tok) = get_hdr("x-gitlab-token")
    {
        if constant_time_eq(tok.trim().as_bytes(), secret.as_bytes()) {
            let delivery_id = format!("sha256:{}", hex::encode(Sha256::digest(body)));
            return Ok(VerifiedWebhook {
                scheme: WebhookSignatureScheme::GitLab,
                delivery_id,
            });
        }
        return Err("invalid GitLab token".to_string());
    }

    // 3. Linear: `Linear-Signature: <hex>`
    if matches!(pinned_scheme, None | Some(WebhookSignatureScheme::Linear))
        && let Some(sig_hex) = get_hdr("linear-signature")
    {
        let expected = hex::encode(hmac_sha256(secret.as_bytes(), body));
        if constant_time_eq(sig_hex.trim().as_bytes(), expected.as_bytes()) {
            let delivery_id = format!("sha256:{}", hex::encode(Sha256::digest(body)));
            return Ok(VerifiedWebhook {
                scheme: WebhookSignatureScheme::Linear,
                delivery_id,
            });
        }
        return Err("invalid Linear HMAC signature".to_string());
    }

    // 4. Svix / Standard Webhooks: `svix-id` + `svix-timestamp` + `svix-signature: v1,<b64>`
    if matches!(pinned_scheme, None | Some(WebhookSignatureScheme::Svix))
        && let (Some(msg_id), Some(ts_str), Some(sig_hdr)) = (
            get_hdr("svix-id").or_else(|| get_hdr("webhook-id")),
            get_hdr("svix-timestamp").or_else(|| get_hdr("webhook-timestamp")),
            get_hdr("svix-signature").or_else(|| get_hdr("webhook-signature")),
        )
    {
        let ts = ts_str
            .trim()
            .parse::<i64>()
            .map_err(|_| "invalid svix timestamp".to_string())?;
        if (now_secs - ts).abs() > TIMESTAMP_FRESHNESS_SECS {
            return Err("stale svix timestamp".to_string());
        }
        let key_bytes = if let Some(b64) = secret.strip_prefix("whsec_") {
            BASE64_STD
                .decode(b64)
                .map_err(|_| "invalid whsec_ base64 secret".to_string())?
        } else {
            secret.as_bytes().to_vec()
        };
        let mut signed_content = format!("{msg_id}.{ts}.").into_bytes();
        signed_content.extend_from_slice(body);
        let expected_b64 = BASE64_STD.encode(hmac_sha256(&key_bytes, &signed_content));
        let valid = sig_hdr.split_whitespace().any(|tok| {
            tok.strip_prefix("v1,")
                .is_some_and(|sig| constant_time_eq(sig.as_bytes(), expected_b64.as_bytes()))
        });
        if valid {
            return Ok(VerifiedWebhook {
                scheme: WebhookSignatureScheme::Svix,
                delivery_id: msg_id.to_string(),
            });
        }
        return Err("invalid Svix signature".to_string());
    }

    // 5. Generic V2: `X-Webhook-Timestamp` + `X-Webhook-Signature: sha256=<hex>` over `<ts>.<body>`.
    // Body-only V1 without timestamp is strictly rejected.
    if matches!(
        pinned_scheme,
        None | Some(WebhookSignatureScheme::GenericV2)
    ) && let (Some(ts_str), Some(sig_hdr)) = (
        get_hdr("x-webhook-timestamp"),
        get_hdr("x-webhook-signature"),
    ) {
        let ts = ts_str
            .trim()
            .parse::<i64>()
            .map_err(|_| "invalid webhook timestamp".to_string())?;
        if (now_secs - ts).abs() > TIMESTAMP_FRESHNESS_SECS {
            return Err("stale webhook timestamp".to_string());
        }
        let sig_hex = sig_hdr.strip_prefix("sha256=").unwrap_or(sig_hdr).trim();
        let mut signed = format!("{ts}.").into_bytes();
        signed.extend_from_slice(body);
        let expected = hex::encode(hmac_sha256(secret.as_bytes(), &signed));
        if constant_time_eq(sig_hex.as_bytes(), expected.as_bytes()) {
            let delivery_id = format!("sha256:{}", hex::encode(Sha256::digest(&signed)));
            return Ok(VerifiedWebhook {
                scheme: WebhookSignatureScheme::GenericV2,
                delivery_id,
            });
        }
        return Err("invalid Generic V2 HMAC signature".to_string());
    }

    Err("missing or unsupported webhook signature".to_string())
}

/// Render `{dotted.key}` placeholders from `payload`; unknown keys remain literal.
pub fn render_prompt_template(template: &str, payload: &Value) -> String {
    TEMPLATE_KEY_RE
        .replace_all(template, |caps: &regex::Captures<'_>| {
            let key = &caps[1];
            let mut cur = payload;
            for part in key.split('.') {
                match cur.get(part) {
                    Some(v) => cur = v,
                    None => return format!("{{{key}}}"),
                }
            }
            match cur {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        })
        .to_string()
}

/// Event coalescer batching rapid webhook events per route key (`webhook_coalesce.py`).
#[derive(Default)]
pub struct WebhookCoalescer {
    pending: Mutex<BTreeMap<String, Vec<String>>>,
}

impl WebhookCoalescer {
    pub fn push(&self, route: &str, rendered_prompt: String) -> usize {
        let mut map = self.pending.lock();
        let entry = map.entry(route.to_string()).or_default();
        entry.push(rendered_prompt);
        entry.len()
    }

    pub fn flush(&self, route: &str) -> Option<String> {
        let items = self.pending.lock().remove(route)?;
        if items.is_empty() {
            None
        } else if items.len() == 1 {
            items.into_iter().next()
        } else {
            Some(items.join("\n---\n"))
        }
    }
}

pub type WebhookEventCallback = Arc<dyn Fn(&str, &str, Value) + Send + Sync + 'static>;

/// Running Webhook HTTP server handle.
pub struct WebhookServerHandle {
    pub addr: SocketAddr,
    pub coalescer: Arc<WebhookCoalescer>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl WebhookServerHandle {
    pub async fn start(
        bind_addr: &str,
        routes: Vec<WebhookRouteConfig>,
        on_event: WebhookEventCallback,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("failed to bind webhook server on '{bind_addr}': {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;

        let route_map: Arc<BTreeMap<String, WebhookRouteConfig>> =
            Arc::new(routes.into_iter().map(|r| (r.path.clone(), r)).collect());
        let dedup = Arc::new(MessageDeduplicator::new(4096, Duration::from_secs(3600)));
        let coalescer = Arc::new(WebhookCoalescer::default());
        let cancel = CancellationToken::new();
        let cancel_loop = cancel.clone();
        let coal_loop = Arc::clone(&coalescer);

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_loop.cancelled() => break,
                    res = listener.accept() => {
                        let Ok((mut stream, _)) = res else { break; };
                        let rmap = Arc::clone(&route_map);
                        let dd = Arc::clone(&dedup);
                        let coal = Arc::clone(&coal_loop);
                        let cb = Arc::clone(&on_event);
                        tokio::spawn(async move {
                            let Ok(req) = read_http_request(&mut stream, MAX_WEBHOOK_BODY_BYTES).await else {
                                return;
                            };
                            handle_webhook_http(&mut stream, &req, &rmap, &dd, &coal, &cb).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            coalescer,
            cancel,
            task,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

async fn handle_webhook_http(
    stream: &mut tokio::net::TcpStream,
    req: &HttpRequest,
    routes: &BTreeMap<String, WebhookRouteConfig>,
    dedup: &MessageDeduplicator,
    coalescer: &WebhookCoalescer,
    on_event: &WebhookEventCallback,
) {
    if req.method == "GET" && req.path == "/health" {
        let _ =
            write_http_response(stream, 200, "application/json", &[], br#"{"status":"ok"}"#).await;
        return;
    }
    let Some(route) = routes.get(&req.path) else {
        let _ = write_http_response(
            stream,
            404,
            "application/json",
            &[],
            br#"{"error":"route not found"}"#,
        )
        .await;
        return;
    };
    let now = chrono::Utc::now().timestamp();
    let verified =
        match verify_webhook_signature(&req.headers, &req.body, &route.secret, route.scheme, now) {
            Ok(v) => v,
            Err(e) => {
                let body = json!({ "error": e }).to_string();
                let _ = write_http_response(stream, 401, "application/json", &[], body.as_bytes())
                    .await;
                return;
            }
        };

    let dedup_key = format!("{}:{}", route.path, verified.delivery_id);
    if dedup.is_duplicate(&dedup_key) {
        let body =
            json!({ "status": "duplicate", "delivery_id": verified.delivery_id }).to_string();
        let _ = write_http_response(stream, 200, "application/json", &[], body.as_bytes()).await;
        return;
    }

    let payload: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
    let rendered = render_prompt_template(&route.prompt_template, &payload);
    if route.coalesce_window_ms > 0 {
        coalescer.push(&route.path, rendered.clone());
    }
    (on_event)(&route.path, &rendered, payload);

    let resp = json!({
        "status": "accepted",
        "delivery_id": verified.delivery_id,
        "rendered": rendered,
    })
    .to_string();
    let _ = write_http_response(stream, 202, "application/json", &[], resp.as_bytes()).await;
}
