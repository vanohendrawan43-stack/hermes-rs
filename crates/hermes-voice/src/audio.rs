//! Pure-Rust RIFF/WAVE 16 kHz 16-bit mono PCM codec and DSP helpers (`audio.rs`, Fase 16).

use std::f32::consts::PI;

use crate::{VoiceError, VoiceResult};

pub const DEFAULT_SAMPLE_RATE: u32 = 16_000;
pub const DEFAULT_CHANNELS: u16 = 1;
pub const DEFAULT_BITS_PER_SAMPLE: u16 = 16;

/// Uncompressed 16-bit signed linear PCM audio buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmAudio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

impl PcmAudio {
    pub fn mono_16k(samples: Vec<i16>) -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: DEFAULT_CHANNELS,
            samples,
        }
    }

    pub fn duration_ms(&self) -> u64 {
        if self.sample_rate == 0 || self.channels == 0 {
            return 0;
        }
        let frames = self.samples.len() as u64 / self.channels as u64;
        frames.saturating_mul(1000) / self.sample_rate as u64
    }
}

/// Encode `PcmAudio` into a standard 44-byte header RIFF/WAVE PCM16 byte vector.
pub fn encode_wav_pcm16(audio: &PcmAudio) -> Vec<u8> {
    let data_bytes = (audio.samples.len() * 2) as u32;
    let byte_rate = audio.sample_rate * audio.channels as u32 * 2;
    let block_align = audio.channels * 2;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format tag
    out.extend_from_slice(&audio.channels.to_le_bytes());
    out.extend_from_slice(&audio.sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&DEFAULT_BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in &audio.samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Decode a RIFF/WAVE 16-bit PCM buffer back into `PcmAudio`.
pub fn decode_wav_pcm16(bytes: &[u8]) -> VoiceResult<PcmAudio> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(VoiceError::Audio("invalid RIFF/WAVE header".to_string()));
    }

    let mut offset = 12usize;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut samples: Option<Vec<i16>> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.saturating_add(chunk_size);
        if payload_end > bytes.len() {
            return Err(VoiceError::Audio(format!(
                "truncated WAV chunk (need {payload_end}, have {})",
                bytes.len()
            )));
        }
        let payload = &bytes[payload_start..payload_end];

        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return Err(VoiceError::Audio("WAV fmt chunk too short".to_string()));
            }
            let audio_format = u16::from_le_bytes([payload[0], payload[1]]);
            let ch = u16::from_le_bytes([payload[2], payload[3]]);
            let sr = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let bps = u16::from_le_bytes([payload[14], payload[15]]);
            if audio_format != 1 || bps != 16 {
                return Err(VoiceError::Audio(format!(
                    "unsupported WAV format={audio_format} bits={bps} (only PCM16 supported)"
                )));
            }
            channels = Some(ch);
            sample_rate = Some(sr);
        } else if chunk_id == b"data" {
            let (pairs, _) = payload.as_chunks::<2>();
            let mut decoded = Vec::with_capacity(pairs.len());
            for pair in pairs {
                decoded.push(i16::from_le_bytes(*pair));
            }
            samples = Some(decoded);
        }

        // RIFF chunks are word-aligned (padded to even byte boundary)
        offset = payload_end + (chunk_size % 2);
    }

    Ok(PcmAudio {
        sample_rate: sample_rate
            .ok_or_else(|| VoiceError::Audio("WAV missing fmt chunk".to_string()))?,
        channels: channels.ok_or_else(|| VoiceError::Audio("WAV missing channels".to_string()))?,
        samples: samples.ok_or_else(|| VoiceError::Audio("WAV missing data chunk".to_string()))?,
    })
}

/// Normalized Root-Mean-Square (RMS) energy in `[0.0, 1.0]`.
pub fn rms_energy(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let norm = (s as f64) / (i16::MAX as f64);
            norm * norm
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Zero-crossing rate (fraction of adjacent sample pairs that cross zero) in `[0.0, 1.0]`.
pub fn zero_crossing_rate(samples: &[i16]) -> f32 {
    if samples.len() < 2 {
        return 0.0;
    }
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] >= 0 && w[1] < 0) || (w[0] < 0 && w[1] >= 0))
        .count();
    crossings as f32 / (samples.len() - 1) as f32
}

/// Generate silence PCM samples for deterministic testing.
pub fn generate_silence(sample_rate: u32, duration_ms: u32) -> Vec<i16> {
    let count = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    vec![0i16; count]
}

/// Generate a synthetic sine-wave tone (amplitude in `0.0..=1.0`) for deterministic VAD/WAV tests.
pub fn generate_sine_wave(
    sample_rate: u32,
    freq_hz: f32,
    amplitude: f32,
    duration_ms: u32,
) -> Vec<i16> {
    let count = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    let amp = amplitude.clamp(0.0, 1.0) * (i16::MAX as f32);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f32 / sample_rate as f32;
        let v = (2.0 * PI * freq_hz * t).sin() * amp;
        out.push(v as i16);
    }
    out
}
