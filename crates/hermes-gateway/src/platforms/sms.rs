//! SMS (Twilio Webhook + REST API) adapter mirrored from
//! `./reference/hermes-agent/plugins/platforms/sms/`.
//!
//! - Env vars: `TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN`, `TWILIO_PHONE_NUMBER`
//! - Webhook: `X-Twilio-Signature` HMAC-SHA1 verification (RFC 2104) + TwiML response helper
//! - Outbound: `POST /2010-04-01/Accounts/{SID}/Messages.json` (HTTP Basic Auth, form-urlencoded)

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use serde_json::{Value, json};

use crate::adapter::{MessageEvent, MessageType, PlatformAdapter, SendResult};
use crate::platforms::{build_http_client, constant_time_eq};
use crate::session::{Platform, SessionSource};

pub const DEFAULT_TWILIO_API_BASE: &str = "https://api.twilio.com/2010-04-01/Accounts";

/// Pure-Rust SHA-1 (RFC 3174) for Twilio `X-Twilio-Signature` HMAC-SHA1 verification.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust HMAC-SHA1 (RFC 2104) for Twilio signature computation.
pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = sha1_digest(key);
        key_block[..20].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut o_key_pad = [0x5cu8; BLOCK_SIZE];
    let mut i_key_pad = [0x36u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        o_key_pad[i] ^= key_block[i];
        i_key_pad[i] ^= key_block[i];
    }
    let mut inner = Vec::with_capacity(BLOCK_SIZE + data.len());
    inner.extend_from_slice(&i_key_pad);
    inner.extend_from_slice(data);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(BLOCK_SIZE + 20);
    outer.extend_from_slice(&o_key_pad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

/// Compute Twilio `X-Twilio-Signature`: `base64(HMAC-SHA1(auth_token, url + sorted(k+v)))`.
pub fn compute_twilio_signature(
    auth_token: &str,
    url: &str,
    params: &BTreeMap<String, String>,
) -> String {
    let mut payload = String::from(url);
    for (k, v) in params {
        payload.push_str(k);
        payload.push_str(v);
    }
    BASE64_STD.encode(hmac_sha1(auth_token.as_bytes(), payload.as_bytes()))
}

/// Build an XML TwiML `<Response>` document (optionally carrying a `<Message>`).
pub fn build_twiml_response(reply_text: Option<&str>) -> String {
    match reply_text {
        Some(t) if !t.is_empty() => {
            let escaped = t
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response><Message>{escaped}</Message></Response>"
            )
        }
        _ => "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Response></Response>".to_string(),
    }
}

pub struct SmsAdapter {
    account_sid: String,
    auth_token: String,
    from_number: String,
    api_base: String,
    client: reqwest::Client,
}

impl SmsAdapter {
    pub fn new(
        account_sid: impl Into<String>,
        auth_token: impl Into<String>,
        from_number: impl Into<String>,
        api_base: Option<String>,
    ) -> Self {
        let base = api_base
            .unwrap_or_else(|| DEFAULT_TWILIO_API_BASE.to_string())
            .trim_end_matches('/')
            .to_string();
        let client = build_http_client(&base);
        Self {
            account_sid: account_sid.into(),
            auth_token: auth_token.into(),
            from_number: from_number.into(),
            api_base: base,
            client,
        }
    }

    pub fn from_env() -> Option<Self> {
        let sid = std::env::var("TWILIO_ACCOUNT_SID").ok()?;
        let tok = std::env::var("TWILIO_AUTH_TOKEN").ok()?;
        let from = std::env::var("TWILIO_PHONE_NUMBER").ok()?;
        if sid.trim().is_empty() || tok.trim().is_empty() || from.trim().is_empty() {
            return None;
        }
        let base = std::env::var("TWILIO_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Some(Self::new(sid.trim(), tok.trim(), from.trim(), base))
    }

    pub fn verify_webhook_signature(
        &self,
        url: &str,
        params: &BTreeMap<String, String>,
        signature_header: &str,
    ) -> bool {
        let expected = compute_twilio_signature(&self.auth_token, url, params);
        constant_time_eq(signature_header.trim().as_bytes(), expected.as_bytes())
    }

    pub fn parse_webhook_params(params: &BTreeMap<String, String>) -> Option<MessageEvent> {
        let from = params.get("From")?.clone();
        let body = params.get("Body")?.clone();
        let sid = params
            .get("MessageSid")
            .cloned()
            .unwrap_or_else(|| "SM0".to_string());
        let mut source = SessionSource::new(Platform::Sms, from.clone());
        source.chat_type = "dm".to_string();
        source.user_id = Some(from);
        source.message_id = Some(sid.clone());
        Some(MessageEvent {
            message_id: sid,
            text: body,
            message_type: MessageType::Text,
            source,
            metadata: HashMap::new(),
            attachments: Vec::new(),
        })
    }
}

#[async_trait]
impl PlatformAdapter for SmsAdapter {
    fn platform(&self) -> Platform {
        Platform::Sms
    }

    fn max_message_length(&self) -> usize {
        1600
    }

    fn handle_webhook(
        &self,
        _method: &str,
        _query: &str,
        _headers: &HashMap<String, String>,
        body: &[u8],
    ) -> Result<crate::adapter::WebhookDispatchResult, String> {
        let raw = std::str::from_utf8(body).unwrap_or("");
        let mut params = BTreeMap::new();
        for pair in raw.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                params.insert(k.to_string(), v.replace('+', " "));
            }
        }
        let events = Self::parse_webhook_params(&params).into_iter().collect();
        Ok(crate::adapter::WebhookDispatchResult {
            http_status: 200,
            content_type: "application/xml".to_string(),
            response_body: "<Response></Response>".to_string(),
            events,
        })
    }

    async fn connect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), String> {
        Ok(())
    }

    async fn send(
        &self,
        chat_id: &str,
        content: &str,
        _metadata: Option<&Value>,
    ) -> Result<SendResult, String> {
        let chunks = self.chunk_message(content);
        let mut last_sid = None;
        let url = format!("{}/{}/Messages.json", self.api_base, self.account_sid);
        for chunk in chunks {
            let resp = self
                .client
                .post(&url)
                .basic_auth(&self.account_sid, Some(&self.auth_token))
                .form(&[
                    ("From", self.from_number.as_str()),
                    ("To", chat_id),
                    ("Body", chunk.as_str()),
                ])
                .send()
                .await
                .map_err(|e| format!("twilio SMS send failed: {e}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                return Ok(SendResult::err(format!("HTTP {status}: {txt}")));
            }
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if let Some(sid) = val.get("sid").and_then(Value::as_str) {
                last_sid = Some(sid.to_string());
            }
        }
        Ok(SendResult {
            success: true,
            message_id: last_sid,
            error: None,
        })
    }
}
