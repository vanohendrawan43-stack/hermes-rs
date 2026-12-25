#![allow(clippy::unwrap_used, clippy::expect_used)]
//! End-to-end integration tests for Fase 16 — Offline Voice Pipeline (`hermes-voice`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream;
use hermes_core::agent::{AIAgent, AgentConfig};
use hermes_providers::{CompletionRequest, ProviderResult, ProviderTransport, TransportStream};
use hermes_types::wire::{ApiMode, FinishReason, StreamEvent, TokenUsage};
use hermes_voice::{
    DEFAULT_SAMPLE_RATE, HttpSttEngine, HttpSttFormat, HttpTtsEngine, HttpTtsProvider, PcmAudio,
    RecordingPlaybackSink, SttEngine, TtsEngine, VadConfig, VadSegmenter, VoiceSessionController,
    WakeWordDetector, decode_wav_pcm16, encode_wav_pcm16, generate_silence, generate_sine_wave,
    rms_energy, zero_crossing_rate,
};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct MockVoiceTransport {
    reply: String,
}

#[async_trait]
impl ProviderTransport for MockVoiceTransport {
    fn api_mode(&self) -> ApiMode {
        ApiMode::ChatCompletions
    }

    async fn stream(
        &self,
        _request: CompletionRequest,
        _cancel: CancellationToken,
    ) -> ProviderResult<TransportStream> {
        let events = vec![
            Ok(StreamEvent::TextDelta {
                text: self.reply.clone(),
            }),
            Ok(StreamEvent::Done {
                finish_reason: FinishReason::Stop,
                usage: Some(TokenUsage {
                    input_tokens: 12,
                    output_tokens: 8,
                    ..Default::default()
                }),
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

#[test]
fn test_pcm_wav_roundtrip_and_signal_metrics() {
    let tone = generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.5, 100);
    let silence = generate_silence(DEFAULT_SAMPLE_RATE, 100);

    assert!(rms_energy(&tone) > 0.3);
    assert_eq!(rms_energy(&silence), 0.0);
    let zcr = zero_crossing_rate(&tone);
    assert!(zcr > 0.02 && zcr < 0.15, "unexpected ZCR for 440Hz: {zcr}");

    let mut samples = Vec::new();
    samples.extend_from_slice(&silence);
    samples.extend_from_slice(&tone);
    let audio = PcmAudio::mono_16k(samples);
    assert_eq!(audio.duration_ms(), 200);

    let wav = encode_wav_pcm16(&audio);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");

    let decoded = decode_wav_pcm16(&wav).expect("decode wav");
    assert_eq!(decoded, audio);
}

#[test]
fn test_vad_segmenter_and_wake_word_detector() {
    let mut vad = VadSegmenter::new(VadConfig::default());
    let frame_len = vad.frame_samples(); // 320 samples (20ms @ 16kHz)

    let mut stream_pcm = Vec::new();
    stream_pcm.extend_from_slice(&generate_silence(DEFAULT_SAMPLE_RATE, 200));
    stream_pcm.extend_from_slice(&generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.4, 300));
    stream_pcm.extend_from_slice(&generate_silence(DEFAULT_SAMPLE_RATE, 300));

    let mut utterances = Vec::new();
    for frame in stream_pcm.chunks(frame_len) {
        if let Some(u) = vad.push_frame(frame) {
            utterances.push(u);
        }
    }
    assert_eq!(utterances.len(), 1, "expected exactly 1 VAD utterance");
    assert!(utterances[0].len() >= frame_len * 10);

    let detector = WakeWordDetector::default();
    assert_eq!(
        detector.detect_and_strip("Hey, Hermes! What is the status?"),
        Some("What is the status?".to_string())
    );
    assert_eq!(
        detector.detect_and_strip("HERMES: run diagnostics"),
        Some("run diagnostics".to_string())
    );
    assert_eq!(detector.detect_and_strip("hello world without wake"), None);
}

#[tokio::test]
async fn test_http_stt_and_tts_engines_wiremock() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .and(header("authorization", "Bearer stt-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "text": "Hey Hermes, check disk space" })),
        )
        .mount(&server)
        .await;

    let dummy_wav = encode_wav_pcm16(&PcmAudio::mono_16k(generate_sine_wave(
        DEFAULT_SAMPLE_RATE,
        300.0,
        0.2,
        40,
    )));
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .and(header("authorization", "Bearer tts-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "audio/wav")
                .set_body_bytes(dummy_wav.clone()),
        )
        .mount(&server)
        .await;

    let stt = HttpSttEngine::new(
        server.uri(),
        Some("stt-secret".to_string()),
        "whisper-1",
        HttpSttFormat::OpenAiWhisper,
    )
    .expect("stt client");
    let pcm = PcmAudio::mono_16k(generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.3, 100));
    let tr = stt.transcribe(&pcm).await.expect("transcribe");
    assert_eq!(tr.text, "Hey Hermes, check disk space");

    let tts = HttpTtsEngine::new(
        server.uri(),
        Some("tts-secret".to_string()),
        HttpTtsProvider::OpenAi {
            model: "tts-1".to_string(),
            voice: "alloy".to_string(),
        },
    )
    .expect("tts client");
    let out = tts.synthesize("Disk space is healthy.").await.expect("tts");
    assert_eq!(out.bytes, dummy_wav);
    assert_eq!(out.content_type, "audio/wav");
}

#[tokio::test]
async fn test_voice_session_e2e_real_agent_and_barge_in_interrupt() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/audio/transcriptions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "text": "Hey Hermes, say hello in Rust" })),
        )
        .mount(&server)
        .await;

    let reply_wav = encode_wav_pcm16(&PcmAudio::mono_16k(generate_sine_wave(
        DEFAULT_SAMPLE_RATE,
        520.0,
        0.25,
        50,
    )));
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "audio/wav")
                .set_body_bytes(reply_wav.clone()),
        )
        .mount(&server)
        .await;

    let stt: Arc<dyn SttEngine> = Arc::new(
        HttpSttEngine::new(
            server.uri(),
            None,
            "whisper-1",
            HttpSttFormat::OpenAiWhisper,
        )
        .unwrap(),
    );
    let tts: Arc<dyn TtsEngine> = Arc::new(
        HttpTtsEngine::new(
            server.uri(),
            None,
            HttpTtsProvider::OpenAi {
                model: "tts-1".to_string(),
                voice: "alloy".to_string(),
            },
        )
        .unwrap(),
    );

    // Part A: Full E2E VAD -> Wake-Word -> STT -> Real AIAgent -> TTS -> PlaybackSink
    let sink = Arc::new(RecordingPlaybackSink::new());
    let mut ctrl = VoiceSessionController::new(
        VadSegmenter::new(VadConfig::default()),
        Some(WakeWordDetector::default()),
        Arc::clone(&stt),
        Arc::clone(&tts),
        sink.clone(),
    );
    let mut agent = AIAgent::new(
        AgentConfig {
            model: "mock-voice-model".to_string(),
            platform: "voice".to_string(),
            ..Default::default()
        },
        Arc::new(MockVoiceTransport {
            reply: "Hello from Hermes Rust voice!".to_string(),
        }),
        None,
    );

    let frame_len = ctrl.vad_mut().frame_samples();
    let mut stream_pcm = Vec::new();
    stream_pcm.extend_from_slice(&generate_silence(DEFAULT_SAMPLE_RATE, 100));
    stream_pcm.extend_from_slice(&generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.4, 240));
    stream_pcm.extend_from_slice(&generate_silence(DEFAULT_SAMPLE_RATE, 260));

    let mut turn_res = None;
    for frame in stream_pcm.chunks(frame_len) {
        if let Some(res) = ctrl.ingest_frame(&mut agent, frame).await.expect("ingest") {
            turn_res = Some(res);
        }
    }
    let res = turn_res.expect("expected completed voice turn");
    assert_eq!(res.stripped_prompt, "say hello in Rust");
    assert_eq!(res.assistant_text, "Hello from Hermes Rust voice!");
    assert_eq!(res.tts_bytes_len, reply_wav.len());
    assert!(!res.playback_interrupted);
    assert_eq!(sink.played().len(), 1);

    // Part B: Barge-In cancels active playback and interrupts AIAgent's InterruptController
    let hold_sink = Arc::new(RecordingPlaybackSink::new().with_hold_until_cancel(true));
    let barge_ctrl = Arc::new(VoiceSessionController::new(
        VadSegmenter::new(VadConfig::default()),
        Some(WakeWordDetector::default()),
        stt,
        tts,
        hold_sink.clone(),
    ));
    let mut agent2 = AIAgent::new(
        AgentConfig {
            model: "mock-voice-model".to_string(),
            platform: "voice".to_string(),
            ..Default::default()
        },
        Arc::new(MockVoiceTransport {
            reply: "Long spoken response that gets interrupted.".to_string(),
        }),
        None,
    );
    let interrupts_handle = agent2.interrupts.clone();

    let ctrl_for_barge = Arc::clone(&barge_ctrl);
    let speech_frame = generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.5, 20);
    let barger = tokio::spawn(async move {
        for _ in 0..50 {
            if ctrl_for_barge.check_frame_barge_in(&speech_frame).await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    });

    let utt = PcmAudio::mono_16k(generate_sine_wave(DEFAULT_SAMPLE_RATE, 440.0, 0.4, 200));
    let barge_res = barge_ctrl
        .handle_pcm_utterance(&mut agent2, &utt)
        .await
        .expect("barge utterance")
        .expect("turn result");

    let did_barge = barger.await.expect("barger join");
    assert!(did_barge, "barge-in should fire while playback is active");
    assert!(barge_res.playback_interrupted);
    assert!(hold_sink.was_cancelled());
    assert!(interrupts_handle.is_interrupted());
}
