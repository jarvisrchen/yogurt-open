//! Turns 16 kHz mono i16 PCM into utterance-bounded `Segment` events using `webrtc-vad` in Aggressive mode, tuned for noisy meeting audio.
//!
//! Time is tracked in `cursor_ms`, advanced per 30 ms frame, so the segmenter is deterministic on its input.
//! Segments keep the trailing silence so Whisper catches final phonemes, and runs under `MIN_SPEECH_MS` are discarded as coughs or clicks.
//! 30 ms is the longest frame webrtc-vad accepts, which gives it the most context per decision.
use webrtc_vad::{SampleRate, Vad, VadMode};

pub const FRAME_MS: u64 = 30;

/// Sample rate (Hz), matching `yogurt-audio`'s resampled output.
pub const SAMPLE_RATE_HZ: usize = 16_000;

pub const FRAME_SAMPLES: usize = 480;

/// Minimum speech run that counts as an utterance, filtering coughs, clicks and single syllables.
pub const MIN_SPEECH_MS: u64 = 250;

/// Silence tail required before an utterance is flushed. Mirrors Granola's ~600 ms hangover.
pub const SILENCE_HANG_MS: u64 = 600;

/// Hard cap on a single segment so Whisper sees bounded input.
pub const MAX_SEGMENT_MS: u64 = 25_000;

/// The same cap in samples, applied to the buffer itself.
///
/// `speech_ms` counts only voice frames while `buffer` collects every frame during speech,
/// so speech with short pauses reaches 46 s of buffer (at a 37% duty cycle) before `speech_ms` hits 25 s.
/// whisper.cpp encodes in 30 s windows, and anything longer costs a second encoder pass that breaks the partial-decode budget.
pub const MAX_SEGMENT_SAMPLES: usize = SAMPLE_RATE_HZ * MAX_SEGMENT_MS as usize / 1000;

/// Whisper invents text such as "Thank you." for silence, so a clip that fails this is never decoded.
pub fn has_speech(pcm: &[i16]) -> bool {
    let mut vad = Vad::new_with_rate_and_mode(SampleRate::Rate16kHz, VadMode::Aggressive);
    let voiced = pcm
        .chunks_exact(FRAME_SAMPLES)
        .filter(|f| vad.is_voice_segment(f).unwrap_or(false))
        .count() as u64;
    voiced * FRAME_MS >= MIN_SPEECH_MS
}

#[derive(Debug, Clone)]
pub enum SegmenterEvent {
    /// Speech started at `at_ms` (cursor time).
    SpeechStart { at_ms: u64 },
    Segment {
        pcm: Vec<i16>,
        start_ms: u64,
        end_ms: u64,
    },
}

/// VAD-driven segmenter.
///
/// `webrtc_vad::Vad` wraps a raw `*mut Fvad` and is `!Send`.
/// The handle is exclusively owned and only touched through `&mut self`, and `WhisperLocal::start`'s future needs `Send`.
pub struct Segmenter {
    vad: Vad,
    /// Partial-frame tail of the previous `push`, always under `FRAME_SAMPLES`.
    leftover: Vec<i16>,
    buffer: Vec<i16>,
    in_speech: bool,
    speech_start_ms: u64,
    speech_ms: u64,
    silence_ms: u64,
    cursor_ms: u64,
}

// SAFETY: the `*mut Fvad` is exclusively owned by this `Segmenter` and only accessed through `&mut self`.
unsafe impl Send for Segmenter {}

impl Segmenter {
    /// Construct a segmenter for `sample_rate` (Hz), rounded down to a rate webrtc-vad supports (8, 16, 32 or 48 kHz).
    pub fn new(sample_rate: usize) -> Self {
        let rate = match sample_rate {
            r if r >= 48_000 => SampleRate::Rate48kHz,
            r if r >= 32_000 => SampleRate::Rate32kHz,
            r if r >= 16_000 => SampleRate::Rate16kHz,
            _ => SampleRate::Rate8kHz,
        };
        let vad = Vad::new_with_rate_and_mode(rate, VadMode::Aggressive);
        Self {
            vad,
            leftover: Vec::with_capacity(FRAME_SAMPLES),
            buffer: Vec::new(),
            in_speech: false,
            speech_start_ms: 0,
            speech_ms: 0,
            silence_ms: 0,
            cursor_ms: 0,
        }
    }

    /// PCM of the utterance in flight and the `cursor_ms` it started at, or `None` between utterances.
    ///
    /// This is the same buffer the eventual `Segment` carries, so the partial-preview decoder in `whisper_local` only ever sees it grow.
    /// A rolling window would make the displayed partial shrink once an utterance outran it.
    /// The `None` between utterances stops the ticker decoding a silent channel.
    pub fn pending(&self) -> Option<(&[i16], u64)> {
        if !self.in_speech || self.buffer.is_empty() {
            return None;
        }
        Some((&self.buffer, self.speech_start_ms))
    }

    /// Feed PCM samples, sliced into 480-sample frames. A trailing partial frame is kept for the next call.
    pub fn push<F>(&mut self, pcm: &[i16], mut on_event: F)
    where
        F: FnMut(SegmenterEvent),
    {
        let mut combined = Vec::with_capacity(self.leftover.len() + pcm.len());
        combined.extend_from_slice(&self.leftover);
        combined.extend_from_slice(pcm);
        self.leftover.clear();

        let full_frames = combined.len() / FRAME_SAMPLES;
        for i in 0..full_frames {
            let start = i * FRAME_SAMPLES;
            let end = start + FRAME_SAMPLES;
            let frame = &combined[start..end];
            self.process_frame(frame, &mut on_event);
        }

        let tail_start = full_frames * FRAME_SAMPLES;
        if tail_start < combined.len() {
            self.leftover.extend_from_slice(&combined[tail_start..]);
        }
    }

    fn process_frame<F>(&mut self, frame: &[i16], on_event: &mut F)
    where
        F: FnMut(SegmenterEvent),
    {
        debug_assert_eq!(frame.len(), FRAME_SAMPLES);
        // Err means a wrong frame length, which cannot happen here, so it counts as no voice.
        let is_voice = self.vad.is_voice_segment(frame).unwrap_or(false);

        if is_voice && !self.in_speech {
            self.in_speech = true;
            self.speech_start_ms = self.cursor_ms;
            self.speech_ms = 0;
            self.silence_ms = 0;
            self.buffer.clear();
            on_event(SegmenterEvent::SpeechStart {
                at_ms: self.cursor_ms,
            });
        }

        if self.in_speech {
            self.buffer.extend_from_slice(frame);
            if is_voice {
                self.speech_ms += FRAME_MS;
                self.silence_ms = 0;
            } else {
                self.silence_ms += FRAME_MS;
            }

            let silence_long_enough = self.silence_ms >= SILENCE_HANG_MS;
            let speech_too_long = self.speech_ms >= MAX_SEGMENT_MS;
            // Counts wall-clock, not voice time. See MAX_SEGMENT_SAMPLES.
            let buffer_too_long = self.buffer.len() >= MAX_SEGMENT_SAMPLES;

            if silence_long_enough || speech_too_long || buffer_too_long {
                if self.speech_ms >= MIN_SPEECH_MS {
                    let pcm = std::mem::take(&mut self.buffer);
                    let start_ms = self.speech_start_ms;
                    let end_ms = self.cursor_ms + FRAME_MS;
                    on_event(SegmenterEvent::Segment {
                        pcm,
                        start_ms,
                        end_ms,
                    });
                } else {
                    self.buffer.clear();
                }
                self.in_speech = false;
                self.speech_ms = 0;
                self.silence_ms = 0;
            }
        } else {
            // Defensive bound on `buffer`, which is only appended to while `in_speech`.
            if self.buffer.len() > SAMPLE_RATE_HZ * 2 {
                self.buffer.clear();
            }
        }

        self.cursor_ms += FRAME_MS;
    }
}

/// How far below the channel's speech level a short final must sit to count as background noise.
const QUIET_GATE_DB: f32 = 20.0;

/// Finals of this many words or fewer are the ones the gate judges, and longer ones set the speech level.
/// Engines turn noise into short stock phrases ("Thank you.", "Yeah."), and a quiet sentence of real words is a distant speaker worth keeping.
const GATE_MAX_WORDS: usize = 3;

/// Small, so one long final on a quieter mic or from a quieter speaker lowers the reference before their short replies get judged.
const GATE_HISTORY: usize = 3;

/// A segment's loudness in dBFS: the 90th-percentile RMS of its 30 ms frames, so the trailing silence the segmenter keeps does not dilute it.
pub fn level_db(pcm: &[i16]) -> f32 {
    let mut frames: Vec<f64> = pcm
        .chunks_exact(FRAME_SAMPLES)
        .map(|f| f.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / f.len() as f64)
        .collect();
    if frames.is_empty() {
        return f32::NEG_INFINITY;
    }
    frames.sort_by(f64::total_cmp);
    let ms = frames[(frames.len() - 1) * 9 / 10];
    (10.0 * (ms / (i16::MAX as f64).powi(2)).max(1e-12).log10()) as f32
}

/// Drops short finals that are much quieter than the channel's real speech: local engines decode background noise into "Thank you." or "Yeah.".
#[derive(Default)]
pub struct QuietGate {
    speech_levels: std::collections::VecDeque<f32>,
}

impl QuietGate {
    /// Long finals always pass and become the speech level. Until one arrives, everything is kept.
    pub fn keep(&mut self, level_db: f32, text: &str) -> bool {
        if text.split_whitespace().count() > GATE_MAX_WORDS {
            if self.speech_levels.len() == GATE_HISTORY {
                self.speech_levels.pop_front();
            }
            self.speech_levels.push_back(level_db);
            return true;
        }
        self.reference_db()
            .is_none_or(|r| level_db >= r - QUIET_GATE_DB)
    }

    /// The quietest recent speech level, so a gate error drops nothing a real speaker said at that level.
    pub fn reference_db(&self) -> Option<f32> {
        self.speech_levels.iter().copied().reduce(f32::min)
    }
}

#[cfg(test)]
mod quiet_gate_tests {
    use super::*;

    fn tone(amp: f64) -> Vec<i16> {
        (0..16_000)
            .map(|i| (amp * (i as f64 * 0.1).sin()) as i16)
            .collect()
    }

    #[test]
    fn level_tracks_amplitude_and_ignores_trailing_silence() {
        let loud = level_db(&tone(10_000.0));
        let quiet = level_db(&tone(1_000.0));
        assert!((loud - quiet - 20.0).abs() < 0.5, "{loud} vs {quiet}");
        let mut with_tail = tone(10_000.0);
        with_tail.extend(std::iter::repeat_n(0, 8_000));
        assert!((level_db(&with_tail) - loud).abs() < 0.5);
        assert_eq!(level_db(&[]), f32::NEG_INFINITY);
    }

    #[test]
    fn keeps_everything_until_a_speech_level_exists() {
        let mut g = QuietGate::default();
        assert!(g.keep(-80.0, "Thank you."));
        assert_eq!(g.reference_db(), None);
    }

    #[test]
    fn drops_only_short_finals_far_below_speech() {
        let mut g = QuietGate::default();
        assert!(g.keep(-20.0, "the rebar inspection is on tuesday"));
        assert!(!g.keep(-45.0, "Thank you."), "quiet stock phrase is noise");
        assert!(g.keep(-35.0, "Yeah."), "a quieter real reply stays");
        assert!(
            g.keep(-50.0, "the permit fee went up again"),
            "a distant sentence stays and is not judged"
        );
    }

    #[test]
    fn one_long_final_on_a_quieter_mic_protects_its_short_replies() {
        let mut g = QuietGate::default();
        for _ in 0..GATE_HISTORY {
            g.keep(-15.0, "said on the headset mic");
        }
        assert!(!g.keep(-40.0, "Sounds good."));
        g.keep(-40.0, "now on the laptop mic across the desk");
        assert_eq!(g.reference_db(), Some(-40.0));
        assert!(g.keep(-40.0, "Sounds good."));
        for _ in 0..GATE_HISTORY {
            g.keep(-15.0, "back on the headset mic");
        }
        assert_eq!(g.reference_db(), Some(-15.0), "the quiet level ages out");
    }
}
