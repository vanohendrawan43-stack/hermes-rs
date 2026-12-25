#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use futures::{SinkExt, StreamExt};
use hermes_gateway::adapter::PlatformAdapter;
use hermes_gateway::platforms::a2a::A2aAdapter;
use hermes_gateway::platforms::bluebubbles::BlueBubblesAdapter;
use hermes_gateway::platforms::build_configured_all_adapters_from_map;
use hermes_gateway::platforms::buzz::BuzzAdapter;
use hermes_gateway::platforms::google_chat::GoogleChatAdapter;
use hermes_gateway::platforms::irc::{IRC_MAX_LINE_BYTES, IrcAdapter, split_irc_lines};
use hermes_gateway::platforms::line::LineAdapter;
use hermes_gateway::platforms::ntfy::NtfyAdapter;
use hermes_gateway::platforms::photon::PhotonAdapter;
use hermes_gateway::platforms::raft::RaftAdapter;
use hermes_gateway::platforms::simplex::SimplexAdapter;
use hermes_gateway::platforms::teams::TeamsAdapter;
use hermes_gateway::platforms::whatsapp::WhatsAppBaileysAdapter;
use hermes_gateway::session::Platform;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_extended_http_adapters_whatsapp_bluebubbles_teams_gchat_line_ntfy_a2a_buzz_photon_raft()
 {
    let mock = MockServer::start().await;

    // 1. WhatsApp Baileys bridge
    Mock::given(method("GET"))
        .and(path("/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": "b1", "remoteJid": "15551234@s.whatsapp.net", "body": "hi baileys" }
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/send"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "messageId": "b2" })))
        .mount(&mock)
        .await;
    let wa = WhatsAppBaileysAdapter::new(mock.uri(), None, None);
    let wa_evs = wa.poll_bridge_events().await.unwrap();
    assert_eq!(wa_evs[0].text, "hi baileys");
    assert_eq!(
        wa.send("15551234@s.whatsapp.net", "hello", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("b2")
    );

    // 2. BlueBubbles
    Mock::given(method("POST"))
        .and(path("/api/v1/message/text"))
        .and(query_param("password", "bb-pass"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "data": { "guid": "bb-g1" } })),
        )
        .mount(&mock)
        .await;
    let bb = BlueBubblesAdapter::new(mock.uri(), "bb-pass");
    let bb_ev = BlueBubblesAdapter::parse_webhook(&json!({
        "type": "new-message",
        "data": {
            "guid": "bb-in-1", "isFromMe": false, "text": "hi imessage",
            "chats": [{ "guid": "iMessage;-;+1555000" }],
            "handle": { "address": "+1555000" }
        }
    }))
    .unwrap();
    assert_eq!(bb_ev.text, "hi imessage");
    assert_eq!(
        bb.send("iMessage;-;+1555000", "reply bb", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("bb-g1")
    );

    // 3. Microsoft Teams (OAuth2 token + Bot Connector reply)
    Mock::given(method("POST"))
        .and(path("/oauth2/token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "access_token": "teams-tok-1" })),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v3/conversations/conv-1/activities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "act-9" })))
        .mount(&mock)
        .await;
    let teams = TeamsAdapter::new(
        "cid",
        "csec",
        "tenant-1",
        Some(format!("{}/oauth2/token", mock.uri())),
        Some(mock.uri()),
    );
    let tm_ev = TeamsAdapter::parse_activity(&json!({
        "type": "message", "id": "tm-1", "text": "hi teams", "serviceUrl": mock.uri(),
        "from": { "id": "u-tm" }, "conversation": { "id": "conv-1", "conversationType": "personal" }
    }))
    .unwrap();
    assert_eq!(tm_ev.text, "hi teams");
    assert_eq!(
        teams
            .send("conv-1", "reply teams", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("act-9")
    );

    // 4. Google Chat
    Mock::given(method("POST"))
        .and(path("/spaces/AAAA/messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "name": "spaces/AAAA/messages/m9" })),
        )
        .mount(&mock)
        .await;
    let gc = GoogleChatAdapter::new("gc-tok", Some(mock.uri()));
    let gc_ev = GoogleChatAdapter::parse_event(&json!({
        "type": "MESSAGE",
        "space": { "name": "spaces/AAAA", "type": "ROOM" },
        "message": { "name": "spaces/AAAA/messages/m1", "argumentText": "hi gchat", "thread": { "name": "spaces/AAAA/threads/t1" } }
    }))
    .unwrap();
    assert_eq!(
        gc_ev.source.thread_id.as_deref(),
        Some("spaces/AAAA/threads/t1")
    );
    assert_eq!(
        gc.send(
            "spaces/AAAA",
            "reply gchat",
            Some(&json!({ "thread_id": "spaces/AAAA/threads/t1" }))
        )
        .await
        .unwrap()
        .message_id
        .as_deref(),
        Some("spaces/AAAA/messages/m9")
    );

    // 5. LINE (X-Line-Signature HMAC-SHA256 + Reply/Push API)
    Mock::given(method("POST"))
        .and(path("/v2/bot/message/reply"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/bot/message/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&mock)
        .await;
    let line = LineAdapter::new("line-tok", "line-secret", Some(mock.uri()));
    let line_body = br#"{"events":[{"type":"message","replyToken":"rt-1","source":{"type":"user","userId":"U1"},"message":{"id":"m1","text":"hi line"}}]}"#;
    let line_sig = line.compute_signature(line_body);
    assert!(line.verify_signature(line_body, &line_sig));
    assert!(!line.verify_signature(line_body, "invalid-sig"));
    let line_evs = LineAdapter::parse_webhook(&serde_json::from_slice(line_body).unwrap());
    assert_eq!(line_evs[0].text, "hi line");
    assert!(
        line.send("U1", "reply", Some(&json!({ "reply_token": "rt-1" })))
            .await
            .unwrap()
            .success
    );
    assert!(line.send("U1", "push", None).await.unwrap().success);

    // 6. ntfy
    Mock::given(method("GET"))
        .and(path("/alerts/json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "{\"id\":\"n1\",\"event\":\"message\",\"topic\":\"alerts\",\"message\":\"hi ntfy\"}\n",
        ))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/alerts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "n2" })))
        .mount(&mock)
        .await;
    let ntfy = NtfyAdapter::new(
        Some(mock.uri()),
        "alerts",
        None,
        Some("ntfy-tok".to_string()),
    );
    let ntfy_evs = ntfy.poll_recent().await.unwrap();
    assert_eq!(ntfy_evs[0].text, "hi ntfy");
    assert_eq!(
        ntfy.send(
            "alerts",
            "ping",
            Some(&json!({ "title": "Hermes", "priority": "high" }))
        )
        .await
        .unwrap()
        .message_id
        .as_deref(),
        Some("n2")
    );

    // 7. A2A (`/.well-known/agent.json` + JSON-RPC `tasks/send` & `tasks/get`)
    Mock::given(method("GET"))
        .and(path("/.well-known/agent.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "peer-agent", "url": mock.uri(), "version": "1.0.0"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0", "id": 1, "result": { "id": "task-42", "status": "completed" }
        })))
        .mount(&mock)
        .await;
    let a2a = A2aAdapter::new(
        mock.uri(),
        Some("hermes-a2a".to_string()),
        Some("a2a-tok".to_string()),
    );
    assert_eq!(a2a.fetch_agent_card().await.unwrap().name, "peer-agent");
    assert_eq!(
        a2a.send("task-42", "delegate this", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("task-42")
    );
    assert_eq!(
        a2a.get_task_status("task-42").await.unwrap()["result"]["status"],
        "completed"
    );

    // 8-10. Buzz, Photon, Raft
    Mock::given(method("POST"))
        .and(path("/events"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "bz-1" })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/projects/proj-1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "ph-1" })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/rooms/r-1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "rf-1" })))
        .mount(&mock)
        .await;

    let buzz = BuzzAdapter::new(mock.uri(), "nsec1secretprivatekey");
    assert!(!buzz.pubkey_fingerprint().contains("nsec1"));
    assert_eq!(
        buzz.send("chan-1", "hi buzz", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("bz-1")
    );

    let photon = PhotonAdapter::new("proj-1", mock.uri(), Some("ph-tok".to_string()));
    assert_eq!(
        photon
            .send("c-1", "hi photon", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("ph-1")
    );

    let raft = RaftAdapter::new("default", mock.uri(), Some("rf-tok".to_string()));
    assert_eq!(
        raft.send("r-1", "hi raft", None)
            .await
            .unwrap()
            .message_id
            .as_deref(),
        Some("rf-1")
    );
}

#[tokio::test]
async fn test_irc_tcp_protocol_and_simplex_ws_correlation() {
    // 1. IRC native TCP server: NICK/USER/JOIN + PING -> PONG + PRIVMSG + 512-byte line split
    let long_msg = "x".repeat(IRC_MAX_LINE_BYTES * 2 + 10);
    assert_eq!(split_irc_lines(&long_msg).len(), 3);

    let irc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let irc_port = irc_listener.local_addr().unwrap().port();
    let irc_srv = tokio::spawn(async move {
        let (stream, _) = irc_listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let mut l = String::new();
            let _ = reader.read_line(&mut l).await;
            seen.push(l);
        }
        assert!(seen.iter().any(|l| l.starts_with("NICK hermesbot")));
        assert!(seen.iter().any(|l| l.starts_with("JOIN #dev")));

        // Send PING and verify PONG comes back, then send PRIVMSG
        w.write_all(b"PING :server123\r\n").await.unwrap();
        w.write_all(b":alice!u@h PRIVMSG #dev :hello irc\r\n")
            .await
            .unwrap();
        w.flush().await.unwrap();

        let mut pong = String::new();
        reader.read_line(&mut pong).await.unwrap();
        assert_eq!(pong.trim(), "PONG :server123");

        let mut privmsg = String::new();
        reader.read_line(&mut privmsg).await.unwrap();
        assert_eq!(privmsg.trim(), "PRIVMSG #dev :reply irc");
    });

    let irc = IrcAdapter::new("127.0.0.1", irc_port, "hermesbot", "#dev", None);
    irc.connect().await.unwrap();
    let irc_evs = irc.receive_privmsgs(1).await.unwrap();
    assert_eq!(irc_evs[0].text, "hello irc");
    assert_eq!(irc_evs[0].source.chat_id, "#dev");
    irc.send("#dev", "reply irc", None).await.unwrap();
    irc.disconnect().await.unwrap();
    irc_srv.await.unwrap();

    // 2. SimpleX WebSocket CLI adapter with `corrId` correlation + inbound event parser
    let sx_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sx_addr = sx_listener.local_addr().unwrap();
    let sx_srv = tokio::spawn(async move {
        let (stream, _) = sx_listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        if let Some(Ok(WsMessage::Text(txt))) = ws.next().await {
            let req: Value = serde_json::from_str(&txt).unwrap();
            let cid = req["corrId"].as_str().unwrap().to_string();
            assert_eq!(req["cmd"], "@42 hi simplex");
            ws.send(WsMessage::Text(
                json!({ "corrId": cid, "resp": { "type": "newChatItems" } })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        }
    });

    let sx = SimplexAdapter::new(format!("ws://{sx_addr}"));
    sx.connect().await.unwrap();
    let sx_sent = sx.send("42", "hi simplex", None).await.unwrap();
    assert!(sx_sent.success);
    assert_eq!(sx_sent.message_id.as_deref(), Some("c1"));
    sx.disconnect().await.unwrap();
    sx_srv.await.unwrap();

    let sx_in = SimplexAdapter::parse_inbound_event(&json!({
        "resp": {
            "type": "newChatItems",
            "chatItems": [{
                "chatInfo": { "contact": { "contactId": 42 } },
                "chatItem": { "meta": { "itemId": 7 }, "content": { "msgContent": { "text": "from simplex" } } }
            }]
        }
    }))
    .unwrap();
    assert_eq!(sx_in.text, "from simplex");
}

#[test]
fn test_auto_factory_builds_all_21_platform_adapters() {
    let mut env = BTreeMap::new();
    // 9 Core Tier
    env.insert("TELEGRAM_BOT_TOKEN".into(), "t".into());
    env.insert("DISCORD_BOT_TOKEN".into(), "d".into());
    env.insert("SLACK_BOT_TOKEN".into(), "s".into());
    env.insert("WHATSAPP_CLOUD_ACCESS_TOKEN".into(), "w".into());
    env.insert("WHATSAPP_CLOUD_PHONE_NUMBER_ID".into(), "1".into());
    env.insert("SIGNAL_HTTP_URL".into(), "http://127.0.0.1:8080".into());
    env.insert("SIGNAL_ACCOUNT".into(), "+1".into());
    env.insert("MATRIX_HOMESERVER".into(), "http://127.0.0.1:8008".into());
    env.insert("MATRIX_ACCESS_TOKEN".into(), "m".into());
    env.insert("MATTERMOST_URL".into(), "http://127.0.0.1:8065".into());
    env.insert("MATTERMOST_TOKEN".into(), "mm".into());
    env.insert("EMAIL_ADDRESS".into(), "a@b.c".into());
    env.insert("EMAIL_PASSWORD".into(), "p".into());
    env.insert("EMAIL_IMAP_HOST".into(), "127.0.0.1".into());
    env.insert("EMAIL_SMTP_HOST".into(), "127.0.0.1".into());
    env.insert("TWILIO_ACCOUNT_SID".into(), "AC1".into());
    env.insert("TWILIO_AUTH_TOKEN".into(), "AT1".into());
    env.insert("TWILIO_PHONE_NUMBER".into(), "+1".into());
    // 12 Extended Tier
    env.insert("WHATSAPP_ENABLED".into(), "true".into());
    env.insert(
        "BLUEBUBBLES_SERVER_URL".into(),
        "http://127.0.0.1:1234".into(),
    );
    env.insert("BLUEBUBBLES_PASSWORD".into(), "pw".into());
    env.insert("TEAMS_CLIENT_ID".into(), "cid".into());
    env.insert("TEAMS_CLIENT_SECRET".into(), "sec".into());
    env.insert("GOOGLE_CHAT_ACCESS_TOKEN".into(), "gc".into());
    env.insert("IRC_SERVER".into(), "127.0.0.1".into());
    env.insert("IRC_CHANNEL".into(), "#dev".into());
    env.insert("LINE_CHANNEL_ACCESS_TOKEN".into(), "ln".into());
    env.insert("LINE_CHANNEL_SECRET".into(), "ls".into());
    env.insert("NTFY_TOPIC".into(), "alerts".into());
    env.insert("A2A_ENDPOINT_URL".into(), "http://127.0.0.1:9000".into());
    env.insert("BUZZ_PRIVATE_KEY".into(), "k".into());
    env.insert("BUZZ_RELAY_URL".into(), "http://127.0.0.1:9001".into());
    env.insert("PHOTON_PROJECT_ID".into(), "p1".into());
    env.insert("PHOTON_API_URL".into(), "http://127.0.0.1:9002".into());
    env.insert("RAFT_PROFILE".into(), "default".into());
    env.insert("RAFT_API_URL".into(), "http://127.0.0.1:9003".into());
    env.insert("SIMPLEX_WS_URL".into(), "ws://127.0.0.1:5225".into());

    let all = build_configured_all_adapters_from_map(&env);
    assert_eq!(all.len(), 21, "all 21 platform adapters must be built");
    let plats: Vec<Platform> = all.iter().map(|a| a.platform()).collect();
    for p in [
        Platform::Telegram,
        Platform::Discord,
        Platform::Slack,
        Platform::WhatsappCloud,
        Platform::Signal,
        Platform::Matrix,
        Platform::Mattermost,
        Platform::Email,
        Platform::Sms,
        Platform::Whatsapp,
        Platform::Bluebubbles,
        Platform::Teams,
        Platform::GoogleChat,
        Platform::Irc,
        Platform::Line,
        Platform::Ntfy,
        Platform::A2a,
        Platform::Buzz,
        Platform::Photon,
        Platform::Raft,
        Platform::Simplex,
    ] {
        assert!(plats.contains(&p), "missing {p:?}");
    }
}
