//! Energy + Zero-Crossing Voice Activity Detection (`VadSegmenter`) and `WakeWordDetector`.

use serde::{Deserialize, Serialize};

use crate::audio::{DEFAULT_SAMPLE_RATE, rms_energy, zero_crossing_rate};

/// Tuning parameters for `VadSegmenter`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VadConfig {
    pub sample_rate: u32,
    pub frame_ms: u32,
    pub rms_threshold: f32,
    pub min_zcr: f32,
    pub max_zcr: f32,
    pub min_speech_frames: usize,
    pub hangover_silence_frames: usize,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            frame_ms: 20,
            rms_threshold: 0.02,
            min_zcr: 0.005,
            max_zcr: 0.45,
            min_speech_frames: 3,
            hangover_silence_frames: 10,
        }
    }
}

/// Streaming frame-by-frame Voice Activity Detector that segments speech utterances
/// using RMS energy, zero-crossing rate, and hangover silence framing.
#[derive(Debug, Clone)]
pub struct VadSegmenter {
    cfg: VadConfig,
    in_speech: bool,
    speech_frames: usize,
    silence_frames: usize,
    buffer: Vec<i16>,
}

impl VadSegmenter {
    pub fn new(cfg: VadConfig) -> Self {
        Self {
            cfg,
            in_speech: false,
            speech_frames: 0,
            silence_frames: 0,
            buffer: Vec::new(),
        }
    }

    pub fn config(&self) -> &VadConfig {
        &self.cfg
    }

    pub fn frame_samples(&self) -> usize {
        (self.cfg.sample_rate as u64 * self.cfg.frame_ms as u64 / 1000).max(1) as usize
    }

    pub fn is_speaking(&self) -> bool {
        self.in_speech
    }

    /// Classify whether a single PCM frame contains speech activity.
    pub fn is_speech_frame(&self, frame: &[i16]) -> bool {
        let rms = rms_energy(frame);
        let zcr = zero_crossing_rate(frame);
        rms >= self.cfg.rms_threshold && zcr >= self.cfg.min_zcr && zcr <= self.cfg.max_zcr
    }

    /// Push one PCM frame into the segmenter. Returns `Some(utterance)` once a complete
    /// speech segment finishes its hangover silence window.
    pub fn push_frame(&mut self, frame: &[i16]) -> Option<Vec<i16>> {
        let speech = self.is_speech_frame(frame);
        if speech {
            self.in_speech = true;
            self.speech_frames += 1;
            self.silence_frames = 0;
            self.buffer.extend_from_slice(frame);
            None
        } else if self.in_speech {
            self.silence_frames += 1;
            self.buffer.extend_from_slice(frame);
            if self.silence_frames >= self.cfg.hangover_silence_frames {
                let emitted = if self.speech_frames >= self.cfg.min_speech_frames {
                    Some(std::mem::take(&mut self.buffer))
                } else {
                    self.buffer.clear();
                    None
                };
                self.in_speech = false;
                self.speech_frames = 0;
                self.silence_frames = 0;
                emitted
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Flush any buffered speech utterance at end-of-stream.
    pub fn flush(&mut self) -> Option<Vec<i16>> {
        let emitted = if self.in_speech && self.speech_frames >= self.cfg.min_speech_frames {
            Some(std::mem::take(&mut self.buffer))
        } else {
            self.buffer.clear();
            None
        };
        self.in_speech = false;
        self.speech_frames = 0;
        self.silence_frames = 0;
        emitted
    }
}

/// Case- and punctuation-insensitive wake-word detector that strips the matched wake prefix.
#[derive(Debug, Clone)]
pub struct WakeWordDetector {
    phrases: Vec<Vec<String>>,
}

impl Default for WakeWordDetector {
    fn default() -> Self {
        Self::new(["hey hermes", "hermes"])
    }
}

impl WakeWordDetector {
    pub fn new<I, S>(phrases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut parsed: Vec<Vec<String>> = phrases
            .into_iter()
            .map(|p| {
                tokenize_words(p.as_ref())
                    .into_iter()
                    .map(|(w, _)| w)
                    .collect()
            })
            .filter(|tokens: &Vec<String>| !tokens.is_empty())
            .collect();
        // Match longest phrases first (e.g. "hey hermes" before "hermes").
        parsed.sort_by_key(|p| std::cmp::Reverse(p.len()));
        Self { phrases: parsed }
    }

    /// Detect if `transcript` starts with (or contains) a configured wake-word phrase,
    /// returning the remaining user prompt with leading punctuation/whitespace trimmed.
    pub fn detect_and_strip(&self, transcript: &str) -> Option<String> {
        let words = tokenize_words(transcript);
        if words.is_empty() {
            return None;
        }
        for phrase in &self.phrases {
            if phrase.len() > words.len() {
                continue;
            }
            for start in 0..=(words.len() - phrase.len()) {
                let matched = phrase
                    .iter()
                    .enumerate()
                    .all(|(i, pw)| words[start + i].0 == *pw);
                if matched {
                    let end_byte = words[start + phrase.len() - 1].1;
                    let remainder = transcript[end_byte..]
                        .trim_start_matches(|c: char| !c.is_alphanumeric())
                        .trim();
                    return Some(remainder.to_string());
                }
            }
        }
        None
    }
}

/// Extract lowercased alphanumeric words along with their exclusive end byte offset in `s`.
fn tokenize_words(s: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut end_idx = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
            end_idx = idx + ch.len_utf8();
        } else if !cur.is_empty() {
            out.push((std::mem::take(&mut cur), end_idx));
        }
    }
    if !cur.is_empty() {
        out.push((cur, end_idx));
    }
    out
}
