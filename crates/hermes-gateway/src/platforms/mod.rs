//! Built-in gateway HTTP/WebSocket, Core Tier (9) & Extended Tier (12) messaging adapters:
//! - Fase 8A: `api_server` (`:8642`), `webhook` (`:8644`), `msgraph` (`:8646`), `relay`
//! - Fase 8C (Core Tier 9): `telegram`, `discord`, `slack`, `whatsapp_cloud`,
//!   `signal`, `matrix`, `mattermost`, `email`, `sms`
//! - Fase 8D (Extended Tier 12): `whatsapp`, `bluebubbles`, `teams`, `google_chat`,
//!   `irc`, `line`, `ntfy`, `a2a`, `buzz`, `photon`, `raft`, `simplex`

pub mod a2a;
pub mod api_server;
pub mod bluebubbles;
pub mod buzz;
pub mod discord;
pub mod email;
pub mod google_chat;
pub mod irc;
pub mod line;
pub mod matrix;
pub mod mattermost;
pub mod msgraph;
pub mod ntfy;
pub mod photon;
pub mod raft;
pub mod relay;
pub mod signal;
pub mod simplex;
pub mod slack;
pub mod sms;
pub mod teams;
pub mod telegram;
pub mod webhook;
pub mod whatsapp;
pub mod whatsapp_cloud;

use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::adapter::PlatformAdapter;

/// Build a `reqwest::Client` that bypasses system proxies for loopback URLs (`127.0.0.1`,
/// `localhost`, `[::1]`) so local/sandboxed servers and `wiremock` tests work reliably on Windows.
pub fn build_http_client(base_url: &str) -> reqwest::Client {
    let lower = base_url.to_ascii_lowercase();
    let is_loopback = lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]");
    let builder = reqwest::Client::builder();
    let builder = if is_loopback {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

/// Auto-instantiate every configured Core Tier platform adapter from current process environment
/// variables (`TELEGRAM_BOT_TOKEN`, `DISCORD_BOT_TOKEN`, `SLACK_BOT_TOKEN`,
/// `WHATSAPP_CLOUD_ACCESS_TOKEN`, `SIGNAL_HTTP_URL`/`SIGNAL_ACCOUNT`, `MATRIX_HOMESERVER`,
/// `MATTERMOST_URL`, `EMAIL_*`, `TWILIO_*`).
pub fn build_configured_core_adapters() -> Vec<Arc<dyn PlatformAdapter>> {
    let mut out: Vec<Arc<dyn PlatformAdapter>> = Vec::new();
    if let Some(a) = telegram::TelegramAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = discord::DiscordAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = slack::SlackAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = whatsapp_cloud::WhatsAppCloudAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = signal::SignalAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = matrix::MatrixAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = mattermost::MattermostAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = email::EmailAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = sms::SmsAdapter::from_env() {
        out.push(Arc::new(a));
    }
    out
}

/// Deterministic variant of `build_configured_core_adapters` reading from an explicit env map.
pub fn build_configured_core_adapters_from_map(
    env: &BTreeMap<String, String>,
) -> Vec<Arc<dyn PlatformAdapter>> {
    let get = |k: &str| env.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    let mut out: Vec<Arc<dyn PlatformAdapter>> = Vec::new();

    if let Some(tok) = get("TELEGRAM_BOT_TOKEN") {
        out.push(Arc::new(telegram::TelegramAdapter::new(
            tok,
            get("TELEGRAM_API_BASE").map(str::to_string),
        )));
    }
    if let Some(tok) = get("DISCORD_BOT_TOKEN") {
        out.push(Arc::new(discord::DiscordAdapter::new(
            tok,
            get("DISCORD_API_BASE").map(str::to_string),
            get("DISCORD_GATEWAY_URL").map(str::to_string),
        )));
    }
    if let Some(bot) = get("SLACK_BOT_TOKEN") {
        out.push(Arc::new(slack::SlackAdapter::new(
            bot,
            get("SLACK_APP_TOKEN").map(str::to_string),
            get("SLACK_API_BASE").map(str::to_string),
        )));
    }
    if let (Some(tok), Some(pid)) = (
        get("WHATSAPP_CLOUD_ACCESS_TOKEN"),
        get("WHATSAPP_CLOUD_PHONE_NUMBER_ID"),
    ) {
        out.push(Arc::new(whatsapp_cloud::WhatsAppCloudAdapter::new(
            tok,
            pid,
            get("WHATSAPP_CLOUD_APP_SECRET").map(str::to_string),
            get("WHATSAPP_CLOUD_VERIFY_TOKEN").map(str::to_string),
            get("WHATSAPP_CLOUD_API_BASE").map(str::to_string),
        )));
    }
    if let (Some(url), Some(acc)) = (get("SIGNAL_HTTP_URL"), get("SIGNAL_ACCOUNT")) {
        out.push(Arc::new(signal::SignalAdapter::new(url, acc)));
    }
    if let (Some(hs), Some(tok)) = (get("MATRIX_HOMESERVER"), get("MATRIX_ACCESS_TOKEN")) {
        out.push(Arc::new(matrix::MatrixAdapter::new(hs, tok)));
    }
    if let (Some(url), Some(tok)) = (get("MATTERMOST_URL"), get("MATTERMOST_TOKEN")) {
        out.push(Arc::new(mattermost::MattermostAdapter::new(url, tok, None)));
    }
    if let (Some(addr), Some(pass), Some(imap), Some(smtp)) = (
        get("EMAIL_ADDRESS"),
        get("EMAIL_PASSWORD"),
        get("EMAIL_IMAP_HOST"),
        get("EMAIL_SMTP_HOST"),
    ) {
        let cfg = email::EmailConfig {
            address: addr.to_string(),
            password: pass.to_string(),
            imap_host: imap.to_string(),
            imap_port: get("EMAIL_IMAP_PORT")
                .and_then(|s| s.parse().ok())
                .unwrap_or(993),
            smtp_host: smtp.to_string(),
            smtp_port: get("EMAIL_SMTP_PORT")
                .and_then(|s| s.parse().ok())
                .unwrap_or(587),
        };
        let transport = Arc::new(email::TcpEmailTransport {
            config: cfg.clone(),
        });
        out.push(Arc::new(email::EmailAdapter::new(cfg, transport)));
    }
    if let (Some(sid), Some(tok), Some(from)) = (
        get("TWILIO_ACCOUNT_SID"),
        get("TWILIO_AUTH_TOKEN"),
        get("TWILIO_PHONE_NUMBER"),
    ) {
        out.push(Arc::new(sms::SmsAdapter::new(
            sid,
            tok,
            from,
            get("TWILIO_API_BASE").map(str::to_string),
        )));
    }
    out
}

/// Auto-instantiate all configured Core Tier (9) + Extended Tier (12) adapters (all 21 platforms)
/// from current process environment variables.
pub fn build_configured_all_adapters() -> Vec<Arc<dyn PlatformAdapter>> {
    let mut out = build_configured_core_adapters();
    if let Some(a) = whatsapp::WhatsAppBaileysAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = bluebubbles::BlueBubblesAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = teams::TeamsAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = google_chat::GoogleChatAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = irc::IrcAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = line::LineAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = ntfy::NtfyAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = a2a::A2aAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = buzz::BuzzAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = photon::PhotonAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = raft::RaftAdapter::from_env() {
        out.push(Arc::new(a));
    }
    if let Some(a) = simplex::SimplexAdapter::from_env() {
        out.push(Arc::new(a));
    }
    out
}

/// Deterministic variant of `build_configured_all_adapters` reading all 21 platforms from an env map.
pub fn build_configured_all_adapters_from_map(
    env: &BTreeMap<String, String>,
) -> Vec<Arc<dyn PlatformAdapter>> {
    let get = |k: &str| env.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
    let mut out = build_configured_core_adapters_from_map(env);

    if get("WHATSAPP_ENABLED")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        || get("WHATSAPP_BRIDGE_URL").is_some()
    {
        out.push(Arc::new(whatsapp::WhatsAppBaileysAdapter::new(
            get("WHATSAPP_BRIDGE_URL").unwrap_or(whatsapp::DEFAULT_WHATSAPP_BRIDGE_URL),
            get("WHATSAPP_NODE_BIN").map(str::to_string),
            get("WHATSAPP_BRIDGE_SCRIPT").map(str::to_string),
        )));
    }
    if let (Some(url), Some(pw)) = (get("BLUEBUBBLES_SERVER_URL"), get("BLUEBUBBLES_PASSWORD")) {
        out.push(Arc::new(bluebubbles::BlueBubblesAdapter::new(url, pw)));
    }
    if let (Some(cid), Some(sec)) = (get("TEAMS_CLIENT_ID"), get("TEAMS_CLIENT_SECRET")) {
        out.push(Arc::new(teams::TeamsAdapter::new(
            cid,
            sec,
            get("TEAMS_TENANT_ID").unwrap_or("botframework.com"),
            None,
            None,
        )));
    }
    if let Some(tok) =
        get("GOOGLE_CHAT_ACCESS_TOKEN").or_else(|| get("GOOGLE_CHAT_SERVICE_ACCOUNT_JSON"))
    {
        out.push(Arc::new(google_chat::GoogleChatAdapter::new(
            tok,
            get("GOOGLE_CHAT_API_BASE").map(str::to_string),
        )));
    }
    if let (Some(srv), Some(ch)) = (get("IRC_SERVER"), get("IRC_CHANNEL")) {
        out.push(Arc::new(irc::IrcAdapter::new(
            srv,
            get("IRC_PORT").and_then(|s| s.parse().ok()).unwrap_or(6667),
            get("IRC_NICKNAME").unwrap_or("hermes"),
            ch,
            get("IRC_SERVER_PASSWORD").map(str::to_string),
        )));
    }
    if let (Some(tok), Some(sec)) = (get("LINE_CHANNEL_ACCESS_TOKEN"), get("LINE_CHANNEL_SECRET")) {
        out.push(Arc::new(line::LineAdapter::new(
            tok,
            sec,
            get("LINE_API_BASE").map(str::to_string),
        )));
    }
    if let Some(topic) = get("NTFY_TOPIC") {
        out.push(Arc::new(ntfy::NtfyAdapter::new(
            get("NTFY_SERVER_URL").map(str::to_string),
            topic,
            get("NTFY_PUBLISH_TOPIC").map(str::to_string),
            get("NTFY_TOKEN").map(str::to_string),
        )));
    }
    if let Some(url) = get("A2A_ENDPOINT_URL") {
        out.push(Arc::new(a2a::A2aAdapter::new(
            url,
            get("A2A_AGENT_NAME").map(str::to_string),
            get("A2A_TOKEN").map(str::to_string),
        )));
    }
    if let (Some(key), Some(url)) = (get("BUZZ_PRIVATE_KEY"), get("BUZZ_RELAY_URL")) {
        out.push(Arc::new(buzz::BuzzAdapter::new(url, key)));
    }
    if let (Some(pid), Some(url)) = (get("PHOTON_PROJECT_ID"), get("PHOTON_API_URL")) {
        out.push(Arc::new(photon::PhotonAdapter::new(
            pid,
            url,
            get("PHOTON_TOKEN").map(str::to_string),
        )));
    }
    if let (Some(prof), Some(url)) = (get("RAFT_PROFILE"), get("RAFT_API_URL")) {
        out.push(Arc::new(raft::RaftAdapter::new(
            prof,
            url,
            get("RAFT_TOKEN").map(str::to_string),
        )));
    }
    if let Some(ws) = get("SIMPLEX_WS_URL") {
        out.push(Arc::new(simplex::SimplexAdapter::new(ws)));
    }
    out
}

/// Constant-time byte comparison for HMAC signatures and tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Minimal parsed HTTP/1.1 request for gateway servers.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// Parse a single HTTP/1.1 request from `stream` with a hard `max_body_bytes` cap.
pub async fn read_http_request(
    stream: &mut TcpStream,
    max_body_bytes: usize,
) -> Result<HttpRequest, String> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader
        .read_line(&mut request_line)
        .await
        .map_err(|e| format!("read request line failed: {e}"))?;
    if n == 0 {
        return Err("empty request".to_string());
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err("malformed HTTP request line".to_string());
    }
    let method = parts[0].to_ascii_uppercase();
    let raw_target = parts[1];
    let (path, query_str) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q)),
        None => (raw_target.to_string(), None),
    };
    let mut query = BTreeMap::new();
    if let Some(q) = query_str {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                query.insert(percent_decode(k), percent_decode(v));
            } else if !pair.is_empty() {
                query.insert(percent_decode(pair), String::new());
            }
        }
    }

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("read header failed: {e}"))?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end().split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > max_body_bytes {
        return Err("payload_too_large".to_string());
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader
            .read_exact(&mut body)
            .await
            .map_err(|e| format!("read body failed: {e}"))?;
    }

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(s, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "OK",
    }
}

/// Write a complete HTTP/1.1 response.
pub async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(), String> {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reason_phrase(status),
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream.write_all(body).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

/// Write an HTTP/1.1 SSE (`text/event-stream`) response with pre-formatted SSE frames.
pub async fn write_sse_response(
    stream: &mut TcpStream,
    extra_headers: &[(&str, &str)],
    sse_payload: &str,
) -> Result<(), String> {
    let mut head = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n",
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream
        .write_all(sse_payload.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}
