//! Pure-Rust Offline Voice Pipeline (`hermes-voice`, Fase 16).
//!
//! Provides:
//! - RIFF/WAVE 16 kHz 16-bit mono PCM codec + RMS/ZCR signal utilities (`audio`)
//! - Energy + zero-crossing + hangover silence `VadSegmenter` & `WakeWordDetector` (`vad`)
//! - Pluggable `SttEngine` (`HttpSttEngine`, `CliWhisperSttEngine`) (`stt`)
//! - Pluggable `TtsEngine` (`HttpTtsEngine`, `PiperCliTtsEngine`) (`tts`)
//! - End-to-end `VoiceSessionController` wired to `AIAgent` with barge-in interruption (`session`)

pub mod audio;
pub mod session;
pub mod stt;
pub mod tts;
pub mod vad;

use thiserror::Error;

/// Top-level error type for `hermes-voice`.
#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("audio codec error: {0}")]
    Audio(String),

    #[error("STT error: {0}")]
    Stt(String),

    #[error("TTS error: {0}")]
    Tts(String),

    #[error("playback error: {0}")]
    Playback(String),

    #[error("agent error: {0}")]
    Agent(#[from] hermes_core::CoreError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type VoiceResult<T> = std::result::Result<T, VoiceError>;

pub use audio::{
    DEFAULT_BITS_PER_SAMPLE, DEFAULT_CHANNELS, DEFAULT_SAMPLE_RATE, PcmAudio, decode_wav_pcm16,
    encode_wav_pcm16, generate_silence, generate_sine_wave, rms_energy, zero_crossing_rate,
};
pub use session::{PlaybackSink, RecordingPlaybackSink, VoiceSessionController, VoiceTurnResult};
pub use stt::{CliWhisperSttEngine, HttpSttEngine, HttpSttFormat, SttEngine, SttTranscript};
pub use tts::{HttpTtsEngine, HttpTtsProvider, PiperCliTtsEngine, TtsAudio, TtsEngine};
pub use vad::{VadConfig, VadSegmenter, WakeWordDetector};
