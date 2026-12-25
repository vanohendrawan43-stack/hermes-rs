//! End-to-end Voice Session Controller (`session.rs`, Fase 16):
//! PCM frames -> VAD -> Wake-Word -> `SttEngine` -> `AIAgent::run_conversation` -> `TtsEngine` -> `PlaybackSink`
//! with real-time **barge-in** interruption (`CancellationToken` + `InterruptController::interrupt`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use hermes_core::agent::AIAgent;
use hermes_core::interrupt::InterruptController;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::VoiceResult;
use crate::audio::PcmAudio;
use crate::stt::SttEngine;
use crate::tts::{TtsAudio, TtsEngine};
use crate::vad::{VadSegmenter, WakeWordDetector};

/// Output audio playback sink supporting immediate cancellation on barge-in.
#[async_trait]
pub trait PlaybackSink: Send + Sync {
    async fn play(&self, audio: &TtsAudio, cancel: CancellationToken) -> VoiceResult<bool>;
}

/// Deterministic in-memory `PlaybackSink` for headless testing and barge-in verification.
#[derive(Default)]
pub struct RecordingPlaybackSink {
    played: Mutex<Vec<TtsAudio>>,
    hold_until_cancel: AtomicBool,
    was_cancelled: AtomicBool,
}

impl RecordingPlaybackSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// When enabled, `play()` stays active until `cancel` is triggered (for testing barge-in).
    pub fn with_hold_until_cancel(self, hold: bool) -> Self {
        self.hold_until_cancel.store(hold, Ordering::SeqCst);
        self
    }

    pub fn played(&self) -> Vec<TtsAudio> {
        self.played.lock().clone()
    }

    pub fn was_cancelled(&self) -> bool {
        self.was_cancelled.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PlaybackSink for RecordingPlaybackSink {
    async fn play(&self, audio: &TtsAudio, cancel: CancellationToken) -> VoiceResult<bool> {
        self.played.lock().push(audio.clone());
        if self.hold_until_cancel.load(Ordering::SeqCst) {
            cancel.cancelled().await;
            self.was_cancelled.store(true, Ordering::SeqCst);
            return Ok(true);
        }
        if cancel.is_cancelled() {
            self.was_cancelled.store(true, Ordering::SeqCst);
            return Ok(true);
        }
        Ok(false)
    }
}

/// Summary of one completed voice turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceTurnResult {
    pub transcript: String,
    pub stripped_prompt: String,
    pub assistant_text: String,
    pub tts_bytes_len: usize,
    pub playback_interrupted: bool,
}

/// Full voice pipeline controller coordinating VAD, Wake-Word, STT, `AIAgent`, TTS, and barge-in.
pub struct VoiceSessionController {
    vad: VadSegmenter,
    wake_word: Option<WakeWordDetector>,
    stt: Arc<dyn SttEngine>,
    tts: Arc<dyn TtsEngine>,
    sink: Arc<dyn PlaybackSink>,
    active_playback_cancel: Arc<Mutex<Option<CancellationToken>>>,
    active_interrupt: Arc<Mutex<Option<Arc<InterruptController>>>>,
    is_playing: Arc<AtomicBool>,
}

impl VoiceSessionController {
    pub fn new(
        vad: VadSegmenter,
        wake_word: Option<WakeWordDetector>,
        stt: Arc<dyn SttEngine>,
        tts: Arc<dyn TtsEngine>,
        sink: Arc<dyn PlaybackSink>,
    ) -> Self {
        Self {
            vad,
            wake_word,
            stt,
            tts,
            sink,
            active_playback_cancel: Arc::new(Mutex::new(None)),
            active_interrupt: Arc::new(Mutex::new(None)),
            is_playing: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn vad_mut(&mut self) -> &mut VadSegmenter {
        &mut self.vad
    }

    /// Attach an `InterruptController` (from `AIAgent::interrupts`) so barge-in immediately
    /// interrupts both active audio playback and any in-flight LLM turn.
    pub fn attach_interrupt_controller(&self, ctrl: Arc<InterruptController>) {
        *self.active_interrupt.lock() = Some(ctrl);
    }

    /// Trigger an immediate barge-in: cancels active TTS playback and signals
    /// `InterruptController::interrupt`. Returns `true` if anything was interrupted.
    pub async fn trigger_barge_in(&self) -> bool {
        let mut did_interrupt = false;
        if let Some(tok) = self.active_playback_cancel.lock().take() {
            tok.cancel();
            did_interrupt = true;
        }
        let ctrl = self.active_interrupt.lock().clone();
        if let Some(ctrl) = ctrl {
            ctrl.interrupt(Some("voice barge-in"), false).await;
            did_interrupt = true;
        }
        did_interrupt
    }

    /// Inspect an incoming PCM frame for barge-in while playback is active.
    pub async fn check_frame_barge_in(&self, frame: &[i16]) -> bool {
        if self.is_playing.load(Ordering::SeqCst) && self.vad.is_speech_frame(frame) {
            return self.trigger_barge_in().await;
        }
        false
    }

    /// Push a PCM frame through VAD; if an utterance completes, run the full pipeline:
    /// `STT -> Wake-Word -> AIAgent::run_conversation -> TTS -> PlaybackSink`.
    pub async fn ingest_frame(
        &mut self,
        agent: &mut AIAgent,
        frame: &[i16],
    ) -> VoiceResult<Option<VoiceTurnResult>> {
        self.check_frame_barge_in(frame).await;
        let Some(samples) = self.vad.push_frame(frame) else {
            return Ok(None);
        };
        let audio = PcmAudio {
            sample_rate: self.vad.config().sample_rate,
            channels: 1,
            samples,
        };
        self.handle_pcm_utterance(agent, &audio).await
    }

    /// Process a segmented PCM utterance through STT, optional Wake-Word stripping,
    /// real `AIAgent::run_conversation`, TTS synthesis, and cancellable playback.
    pub async fn handle_pcm_utterance(
        &self,
        agent: &mut AIAgent,
        audio: &PcmAudio,
    ) -> VoiceResult<Option<VoiceTurnResult>> {
        self.attach_interrupt_controller(agent.interrupts.clone());

        let transcript = self.stt.transcribe(audio).await?;
        let prompt = if let Some(ref detector) = self.wake_word {
            match detector.detect_and_strip(&transcript.text) {
                Some(stripped) if !stripped.is_empty() => stripped,
                _ => return Ok(None),
            }
        } else {
            let trimmed = transcript.text.trim().to_string();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
        };

        let turn = agent.run_conversation(&prompt).await?;
        let tts_audio = self.tts.synthesize(&turn.final_text).await?;
        let tts_bytes_len = tts_audio.bytes.len();

        let playback_cancel = CancellationToken::new();
        *self.active_playback_cancel.lock() = Some(playback_cancel.clone());
        self.is_playing.store(true, Ordering::SeqCst);

        let playback_interrupted = self.sink.play(&tts_audio, playback_cancel).await?;

        self.is_playing.store(false, Ordering::SeqCst);
        *self.active_playback_cancel.lock() = None;

        Ok(Some(VoiceTurnResult {
            transcript: transcript.text,
            stripped_prompt: prompt,
            assistant_text: turn.final_text,
            tts_bytes_len,
            playback_interrupted,
        }))
    }
}
