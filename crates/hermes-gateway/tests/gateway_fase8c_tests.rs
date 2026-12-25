#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt, stream};
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_gateway::adapter::PlatformAdapter;
use hermes_gateway::daemon::GatewayRunner;
use hermes_gateway::platforms::build_configured_core_adapters_from_map;
use hermes_gateway::platforms::discord::DiscordAdapter;
use hermes_gateway::platforms::email::{EmailAdapter, EmailConfig, EmailTransport, OutboundEmail};
use hermes_gateway::platforms::matrix::MatrixAdapter;
use hermes_gateway::platforms::mattermost::MattermostAdapter;
use hermes_gateway::platforms::signal::SignalAdapter;
use hermes_gateway::platforms::slack::SlackAdapter;
use hermes_gateway::platforms::sms::{SmsAdapter, build_twiml_response, compute_twilio_signature};
use hermes_gateway::platforms::telegram::TelegramAdapter;
use hermes_gateway::platforms::webhook::hmac_sha256;
use hermes_gateway::platforms::whatsapp_cloud::WhatsAppCloudAdapter;
use hermes_gateway::session::{Platform, build_session_key};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::wire::{ApiMode, FinishReason, Role, StreamEvent};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct MockCorePlatformProvider;

#[async_trait]
impl ProviderTransport for MockCorePlatformProvider {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let last_user = request
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m.role, Role::User))
            .and_then(|m| m.content.as_ref())
            .map(|c| c.as_text())
            .unwrap_or_default();
        let reply = format!("Hermes Core Reply: {last_user}");
        let events: Vec<ProviderResult<StreamEvent>> = vec![
            Ok(StreamEvent::TextDelta { text: reply }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: None,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

struct InMemoryEmailTransport {
    inbox: Mutex<Vec<String>>,
    sent: Mutex<Vec<OutboundEmail>>,
}

#[async_trait]
impl EmailTransport for InMemoryEmailTransport {
    async fn fetch_unseen_rfc822(&self) -> Result<Vec<String>, String> {
        Ok(self.inbox.lock().clone())
    }

    async fn send_email(&self, mail: &OutboundEmail) -> Result<String, String> {
        self.sent.lock().push(mail.clone());
        Ok(mail.message_id.clone())
    }
}

#[tokio::test]
async fn test_telegram_adapter_and_full_e2e_gateway_agent_roundtrip() {
    let mock = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/botTG_TOK/getUpdates"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": [{
                "update_id": 100,
                "message": {
                    "message_id": 42,
                    "message_thread_id": 7,
                    "chat": { "id": -100123, "type": "supergroup", "title": "Devs" },
                    "from": { "id": 555, "username": "alice", "is_bot": false },
                    "text": "hello telegram"
                }
            }]
        })))
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/botTG_TOK/sendChatAction"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&mock)
        .await;

    // First sendMessage with HTML fails with 400 -> adapter must fall back to plain text!
    Mock::given(method("POST"))
        .and(path("/botTG_TOK/sendMessage"))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({ "ok": false, "description": "Bad Request: can't parse entities" }),
        ))
        .up_to_n_times(1)
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/botTG_TOK/sendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true,
            "result": { "message_id": 99 }
        })))
        .mount(&mock)
        .await;

    let tg = Arc::new(TelegramAdapter::new("TG_TOK", Some(mock.uri())));
    assert!(tg.uses_utf16_length());
    assert_eq!(tg.max_message_length(), 4096);

    // 1. Poll inbound update
    let events = tg.poll_updates(1).await.unwrap();
    assert_eq!(events.len(), 1);
    let ev = &events[0];
    assert_eq!(ev.source.thread_id.as_deref(), Some("7"));
    assert_eq!(ev.text, "hello telegram");

    // 2. Full E2E: GatewayRunner guard -> live AIAgent::run_conversation -> TelegramAdapter::send
    let tmp = tempfile::tempdir().unwrap();
    let runner = GatewayRunner::new(tmp.path(), "default");
    runner.register_adapter("default", Arc::clone(&tg) as Arc<dyn PlatformAdapter>);
    assert!(runner.guard.admit_message(&ev.message_id));
    let session_key = build_session_key(&ev.source, true, false, None);
    let _session_lock = runner.guard.session_lock(&session_key);

    let mut agent = AIAgent::new(
        AgentConfig {
            platform: "telegram".to_string(),
            ..Default::default()
        },
        Arc::new(MockCorePlatformProvider) as Arc<dyn ProviderTransport>,
        None,
    )
    .with_session_id(&session_key);
    let outcome = agent.run_conversation(&ev.text).await.unwrap();
    assert_eq!(outcome.final_text, "Hermes Core Reply: hello telegram");

    tg.send_typing(&ev.source.chat_id).await.unwrap();
    let send_res = tg
        .send(
            &ev.source.chat_id,
            &outcome.final_text,
            Some(&json!({ "message_thread_id": "7" })),
        )
        .await
        .unwrap();
    assert!(send_res.success);
    assert_eq!(send_res.message_id.as_deref(), Some("99"));
}

#[tokio::test]
async fn test_discord_slack_and_mattermost_ws_plus_rest_adapters() {
    let mock = MockServer::start().await;

    // --- 1. Discord Gateway WS v10 + REST v10 ---
    let dc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dc_addr = dc_listener.local_addr().unwrap();
    let dc_ws_task = tokio::spawn(async move {
        let (stream, _) = dc_listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        ws.send(WsMessage::Text(
            json!({ "op": 10, "d": { "heartbeat_interval": 41250 } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        // Expect IDENTIFY (op 2)
        let id_frame: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(id_frame["op"], 2);
        // Dispatch READY + MESSAGE_CREATE
        ws.send(WsMessage::Text(
            json!({ "op": 0, "s": 1, "t": "READY", "d": { "session_id": "dc-sess-1" } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        ws.send(WsMessage::Text(
            json!({
                "op": 0, "s": 2, "t": "MESSAGE_CREATE",
                "d": {
                    "id": "m-dc-1", "channel_id": "ch-10", "guild_id": "g-1",
                    "content": "hi discord", "author": { "id": "u-1", "username": "bob", "bot": false }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    });

    Mock::given(method("POST"))
        .and(path("/channels/ch-10/messages"))
        .and(header("authorization", "Bot DC_TOK"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "dc-sent-1" })))
        .mount(&mock)
        .await;

    let discord = DiscordAdapter::new("DC_TOK", Some(mock.uri()), Some(format!("ws://{dc_addr}")));
    let dc_evs = discord.receive_gateway_events(1).await.unwrap();
    assert_eq!(dc_evs.len(), 1);
    assert_eq!(dc_evs[0].source.scope_id.as_deref(), Some("g-1"));
    let dc_sent = discord.send("ch-10", "reply dc", None).await.unwrap();
    assert!(dc_sent.success);
    assert_eq!(dc_sent.message_id.as_deref(), Some("dc-sent-1"));
    dc_ws_task.abort();

    // --- 2. Slack Socket Mode WS + Web API ---
    let sl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sl_addr = sl_listener.local_addr().unwrap();
    let sl_ws_task = tokio::spawn(async move {
        let (stream, _) = sl_listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        ws.send(WsMessage::Text(
            json!({
                "envelope_id": "env-slack-1",
                "type": "events_api",
                "payload": {
                    "team_id": "T123",
                    "event": {
                        "type": "message",
                        "channel": "C456",
                        "channel_type": "channel",
                        "user": "U789",
                        "text": "hi slack",
                        "ts": "170000.1",
                        "thread_ts": "170000.0"
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        // Verify adapter sent envelope ACK!
        let ack: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(ack["envelope_id"], "env-slack-1");
    });

    Mock::given(method("POST"))
        .and(path("/apps.connections.open"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "url": format!("ws://{sl_addr}") })),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "ts": "170000.2" })),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/reactions.add"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&mock)
        .await;

    let slack = SlackAdapter::new("xoxb-tok", Some("xapp-tok".to_string()), Some(mock.uri()));
    let sl_evs = slack.receive_socket_mode_events(1).await.unwrap();
    assert_eq!(sl_evs[0].source.scope_id.as_deref(), Some("T123"));
    assert_eq!(sl_evs[0].source.thread_id.as_deref(), Some("170000.0"));
    let sl_sent = slack
        .send(
            "C456",
            "reply slack",
            Some(&json!({ "thread_ts": "170000.0" })),
        )
        .await
        .unwrap();
    assert!(sl_sent.success);
    slack
        .add_reaction("C456", "170000.1", "thumbsup")
        .await
        .unwrap();
    sl_ws_task.abort();

    // --- 3. Mattermost WS + REST ---
    let mm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mm_addr = mm_listener.local_addr().unwrap();
    let mm_ws_task = tokio::spawn(async move {
        let (stream, _) = mm_listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let auth: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(auth["action"], "authentication_challenge");
        ws.send(WsMessage::Text(
            json!({
                "event": "posted",
                "data": {
                    "channel_type": "O",
                    "post": json!({
                        "id": "p-1", "channel_id": "mm-ch-1", "user_id": "mm-u-1",
                        "root_id": "root-1", "message": "hi mattermost"
                    }).to_string()
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    });

    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": "mm-sent-1" })))
        .mount(&mock)
        .await;

    let mm = MattermostAdapter::new(mock.uri(), "MM_TOK", Some(format!("ws://{mm_addr}")));
    let mm_evs = mm.receive_ws_events(1).await.unwrap();
    assert_eq!(mm_evs[0].source.thread_id.as_deref(), Some("root-1"));
    let mm_sent = mm
        .send("mm-ch-1", "reply mm", Some(&json!({ "root_id": "root-1" })))
        .await
        .unwrap();
    assert!(mm_sent.success);
    mm_ws_task.abort();
}

#[tokio::test]
async fn test_whatsapp_cloud_signal_matrix_email_sms_and_core_factory() {
    let mock = MockServer::start().await;

    // --- 4. WhatsApp Cloud ---
    Mock::given(method("POST"))
        .and(path("/100200300/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "messages": [{ "id": "wamid.123" }]
        })))
        .mount(&mock)
        .await;

    let wa = WhatsAppCloudAdapter::new(
        "WA_TOK",
        "100200300",
        Some("wa-secret".to_string()),
        Some("wa-verify".to_string()),
        Some(mock.uri()),
    );
    assert_eq!(
        wa.verify_challenge("subscribe", "wa-verify", "ch-999")
            .unwrap(),
        "ch-999"
    );
    let wa_body = br#"{"entry":[{"changes":[{"value":{"messages":[{"id":"w1","from":"15551234","text":{"body":"hi wa"}}]}}]}]}"#;
    let wa_sig = format!("sha256={}", hex::encode(hmac_sha256(b"wa-secret", wa_body)));
    wa.verify_signature(wa_body, &wa_sig).unwrap();
    let wa_evs =
        WhatsAppCloudAdapter::parse_webhook_payload(&serde_json::from_slice(wa_body).unwrap());
    assert_eq!(wa_evs[0].text, "hi wa");
    let wa_sent = wa.send("15551234", "reply wa", None).await.unwrap();
    assert_eq!(wa_sent.message_id.as_deref(), Some("wamid.123"));

    // --- 5. Signal ---
    Mock::given(method("GET"))
        .and(path("/v1/receive/+15550001111"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "envelope": { "sourceNumber": "+15559998888", "timestamp": 170001, "dataMessage": { "message": "hi signal" } } }
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/send"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "timestamp": 170002 })))
        .mount(&mock)
        .await;

    let sig = SignalAdapter::new(mock.uri(), "+15550001111");
    let sig_evs = sig.poll_messages().await.unwrap();
    assert_eq!(sig_evs[0].text, "hi signal");
    let sig_sent = sig
        .send("+15559998888", "reply signal", None)
        .await
        .unwrap();
    assert!(sig_sent.success);

    // --- 6. Matrix ---
    Mock::given(method("GET"))
        .and(path("/_matrix/client/v3/sync"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "next_batch": "s2",
            "rooms": {
                "join": {
                    "!room1:example.org": {
                        "timeline": {
                            "events": [{
                                "type": "m.room.message",
                                "event_id": "$ev1",
                                "sender": "@alice:example.org",
                                "content": { "msgtype": "m.text", "body": "hi matrix" }
                            }]
                        }
                    }
                }
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(
            r"^/_matrix/client/v3/rooms/.+/send/m\.room\.message/.+$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "event_id": "$ev2" })))
        .mount(&mock)
        .await;

    let mx = MatrixAdapter::new(mock.uri(), "MX_TOK");
    let mx_evs = mx.sync_once(0).await.unwrap();
    assert_eq!(mx_evs[0].text, "hi matrix");
    let mx_sent = mx
        .send("!room1:example.org", "reply\nmatrix", None)
        .await
        .unwrap();
    assert_eq!(mx_sent.message_id.as_deref(), Some("$ev2"));

    // --- 7. Email (deterministic offline EmailTransport) ---
    let email_transport = Arc::new(InMemoryEmailTransport {
        inbox: Mutex::new(vec![
            "From: Alice <alice@example.com>\r\nSubject: Status\r\nMessage-ID: <m1@example.com>\r\nContent-Type: text/html\r\n\r\n<p>Hello <b>Hermes</b></p>".to_string(),
        ]),
        sent: Mutex::new(Vec::new()),
    });
    let email = EmailAdapter::new(
        EmailConfig {
            address: "bot@hermes.local".to_string(),
            password: "pw".to_string(),
            imap_host: "127.0.0.1".to_string(),
            imap_port: 993,
            smtp_host: "127.0.0.1".to_string(),
            smtp_port: 587,
        },
        Arc::clone(&email_transport) as Arc<dyn EmailTransport>,
    );
    let em_evs = email.poll_inbox().await.unwrap();
    assert_eq!(em_evs[0].text, "Hello Hermes");
    email
        .send(
            "alice@example.com",
            "All systems green",
            Some(&json!({ "subject": "Status", "in_reply_to": "<m1@example.com>" })),
        )
        .await
        .unwrap();
    let sent_mails = email_transport.sent.lock().clone();
    assert_eq!(sent_mails.len(), 1);
    assert_eq!(sent_mails[0].subject, "Re: Status");
    assert_eq!(
        sent_mails[0].in_reply_to.as_deref(),
        Some("<m1@example.com>")
    );

    // --- 8. SMS (Twilio HMAC-SHA1 + TwiML + REST Basic-Auth) ---
    Mock::given(method("POST"))
        .and(path("/AC123/Messages.json"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "sid": "SM999" })))
        .mount(&mock)
        .await;

    let sms = SmsAdapter::new(
        "AC123",
        "twilio-auth-secret",
        "+15550009999",
        Some(mock.uri()),
    );
    let mut sms_params = BTreeMap::new();
    sms_params.insert("From".to_string(), "+15551112222".to_string());
    sms_params.insert("Body".to_string(), "hi sms".to_string());
    sms_params.insert("MessageSid".to_string(), "SM111".to_string());
    let tw_url = "https://example.test/sms/webhook";
    let tw_sig = compute_twilio_signature("twilio-auth-secret", tw_url, &sms_params);
    assert!(sms.verify_webhook_signature(tw_url, &sms_params, &tw_sig));
    assert!(!sms.verify_webhook_signature(tw_url, &sms_params, "bad-sig"));
    assert!(build_twiml_response(Some("ok")).contains("<Message>ok</Message>"));
    let sms_ev = SmsAdapter::parse_webhook_params(&sms_params).unwrap();
    assert_eq!(sms_ev.text, "hi sms");
    let sms_sent = sms.send("+15551112222", "reply sms", None).await.unwrap();
    assert_eq!(sms_sent.message_id.as_deref(), Some("SM999"));

    // --- 9. Factory: build_configured_core_adapters_from_map constructs all 9 Core Tier adapters ---
    let mut env = BTreeMap::new();
    env.insert("TELEGRAM_BOT_TOKEN".into(), "t1".into());
    env.insert("DISCORD_BOT_TOKEN".into(), "d1".into());
    env.insert("SLACK_BOT_TOKEN".into(), "s1".into());
    env.insert("WHATSAPP_CLOUD_ACCESS_TOKEN".into(), "w1".into());
    env.insert("WHATSAPP_CLOUD_PHONE_NUMBER_ID".into(), "123".into());
    env.insert("SIGNAL_HTTP_URL".into(), "http://127.0.0.1:8080".into());
    env.insert("SIGNAL_ACCOUNT".into(), "+15550001111".into());
    env.insert("MATRIX_HOMESERVER".into(), "http://127.0.0.1:8008".into());
    env.insert("MATRIX_ACCESS_TOKEN".into(), "m1".into());
    env.insert("MATTERMOST_URL".into(), "http://127.0.0.1:8065".into());
    env.insert("MATTERMOST_TOKEN".into(), "mm1".into());
    env.insert("EMAIL_ADDRESS".into(), "a@b.c".into());
    env.insert("EMAIL_PASSWORD".into(), "pw".into());
    env.insert("EMAIL_IMAP_HOST".into(), "127.0.0.1".into());
    env.insert("EMAIL_SMTP_HOST".into(), "127.0.0.1".into());
    env.insert("TWILIO_ACCOUNT_SID".into(), "AC1".into());
    env.insert("TWILIO_AUTH_TOKEN".into(), "AT1".into());
    env.insert("TWILIO_PHONE_NUMBER".into(), "+15550009999".into());

    let built = build_configured_core_adapters_from_map(&env);
    assert_eq!(
        built.len(),
        9,
        "all 9 Core Tier adapters must be constructed"
    );
    let platforms: Vec<Platform> = built.iter().map(|a| a.platform()).collect();
    for expected in [
        Platform::Telegram,
        Platform::Discord,
        Platform::Slack,
        Platform::WhatsappCloud,
        Platform::Signal,
        Platform::Matrix,
        Platform::Mattermost,
        Platform::Email,
        Platform::Sms,
    ] {
        assert!(platforms.contains(&expected), "missing {expected:?}");
    }
}
