//! Local STT with NVIDIA's Parakeet TDT 0.6B v3 through sherpa-onnx, the way the Android app runs it.
//!
//! The VAD in [`crate::pipeline`] cuts speech at pauses and each utterance goes to the offline transducer whole, with greedy search on the CPU.
//! A dictation has no such cuts, so a clip over [`MAX_CLIP_SAMPLES`] is decoded in pieces cut at its pauses.
//! CoreML ran slower than the CPU, and the CPU keeps Parakeet off the GPU a meeting's whisper would be using.
//! It is multilingual and picks the language itself, and it gives no confidence, so the meeting's low-confidence filter never drops its lines.

use crate::{AudioRx, Stt, TranscriptTx};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig};
use std::path::Path;
use std::sync::{Arc, Mutex, TryLockError};

/// Past 8 threads the work spills onto the efficiency cores and gets slower.
const MAX_THREADS: usize = 8;

/// The encoder's positional table holds 5,000 frames of 80 ms, so a clip past 400 s throws a C++ exception that aborts the process.
/// A longer clip is decoded in pieces of at most this many samples.
const MAX_CLIP_SAMPLES: usize = 300 * 16_000;

const CUT_SEARCH_SAMPLES: usize = 10 * 16_000;

/// The cut goes in the middle of the quietest window this long, which a stop consonant inside a word is too short to fill.
const PAUSE_SAMPLES: usize = 4_800;

/// Every piece after a cut is at least this long, so no sliver reaches the encoder.
const MIN_PIECE_SAMPLES: usize = 16_000;

/// Splits `pcm` into pieces of at most [`MAX_CLIP_SAMPLES`], each cut in the quietest [`PAUSE_SAMPLES`] window of its last [`CUT_SEARCH_SAMPLES`].
fn pieces(pcm: &[i16]) -> Vec<&[i16]> {
    const STEP: usize = 480;
    let mut out = Vec::new();
    let mut rest = pcm;
    while rest.len() > MAX_CLIP_SAMPLES {
        let end = MAX_CLIP_SAMPLES.min(rest.len() - MIN_PIECE_SAMPLES);
        let from = end - CUT_SEARCH_SAMPLES;
        let cut = (from..=end - PAUSE_SAMPLES)
            .step_by(STEP)
            .min_by_key(|&i| {
                rest[i..i + PAUSE_SAMPLES]
                    .iter()
                    .map(|&s| u64::from(s.unsigned_abs()))
                    .sum::<u64>()
            })
            .map_or(end, |i| i + PAUSE_SAMPLES / 2);
        let (head, tail) = rest.split_at(cut);
        out.push(head);
        rest = tail;
    }
    out.push(rest);
    out
}

/// One recognizer, which decodes one clip at a time.
pub struct ParakeetLocal {
    recognizer: Arc<Mutex<OfflineRecognizer>>,
}

impl ParakeetLocal {
    /// **Blocking:** it reads and initializes about 670 MB of weights, so async callers wrap it in `spawn_blocking`.
    pub fn load(encoder: &Path, decoder: &Path, joiner: &Path, tokens: &Path) -> Result<Self> {
        let path = |p: &Path| -> Result<String> {
            if !p.is_file() {
                return Err(anyhow!("Parakeet file not found at {}", p.display()));
            }
            p.to_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("model path is not utf-8: {}", p.display()))
        };
        let mut c = OfflineRecognizerConfig::default();
        c.model_config.transducer.encoder = Some(path(encoder)?);
        c.model_config.transducer.decoder = Some(path(decoder)?);
        c.model_config.transducer.joiner = Some(path(joiner)?);
        c.model_config.tokens = Some(path(tokens)?);
        c.model_config.model_type = Some("nemo_transducer".into());
        c.model_config.provider = Some("cpu".into());
        c.model_config.num_threads = std::thread::available_parallelism()
            .map_or(MAX_THREADS, |n| n.get().min(MAX_THREADS))
            as i32;
        c.decoding_method = Some("greedy_search".into());
        // sherpa-onnx returns no reason, and logs it to stderr.
        let recognizer = OfflineRecognizer::create(&c).ok_or_else(|| {
            anyhow!(
                "sherpa-onnx could not load Parakeet from {}",
                encoder.display()
            )
        })?;
        Ok(Self {
            recognizer: Arc::new(Mutex::new(recognizer)),
        })
    }

    /// **Blocks the calling thread.** Call it from `tokio::task::spawn_blocking`.
    pub fn transcribe(&self, pcm_i16: &[i16]) -> Result<String> {
        Self::decode(&self.recognizer, pcm_i16, false).map(|(text, _)| text)
    }

    /// A preview (`fast`) skips the decode while another one runs, so partials never queue up.
    /// A final waits for at most the one decode in flight.
    fn decode(
        recognizer: &Mutex<OfflineRecognizer>,
        pcm_i16: &[i16],
        fast: bool,
    ) -> Result<(String, Option<f32>)> {
        let recognizer = match recognizer.try_lock() {
            Ok(r) => r,
            Err(TryLockError::WouldBlock) if fast => return Ok((String::new(), None)),
            Err(_) => recognizer.lock().unwrap_or_else(|e| e.into_inner()),
        };
        let pieces = pieces(pcm_i16);
        let mut texts = Vec::new();
        for piece in &pieces {
            let samples: Vec<f32> = piece.iter().map(|&s| f32::from(s) / 32768.0).collect();
            let stream = recognizer.create_stream();
            stream.accept_waveform(16_000, &samples);
            recognizer.decode(&stream);
            match stream.get_result() {
                Some(r) => texts.push(r.text.trim().to_string()),
                // One failed piece of a long dictation keeps the text of the others.
                None if pieces.len() > 1 => {
                    tracing::warn!(
                        samples = piece.len(),
                        "parakeet: no result for one piece of a long clip"
                    );
                }
                None => return Err(anyhow!("sherpa-onnx returned no result")),
            }
        }
        if texts.is_empty() {
            return Err(anyhow!("sherpa-onnx returned no result"));
        }
        texts.retain(|t| !t.is_empty());
        Ok((texts.join(" "), None))
    }
}

#[async_trait]
impl Stt for ParakeetLocal {
    async fn start(&self, audio_rx: AudioRx, txn: TranscriptTx, _words: &[String]) -> Result<()> {
        let recognizer = self.recognizer.clone();
        crate::pipeline::run(
            Arc::new(move |pcm: &[i16], fast| Self::decode(&recognizer, pcm, fast)),
            audio_rx,
            txn,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_clip_is_cut_at_its_pause_into_pieces_the_encoder_accepts() {
        let mut pcm = vec![1000i16; 650 * 16_000];
        let pause = MAX_CLIP_SAMPLES - 4 * 16_000;
        pcm[pause..pause + 16_000].fill(0);
        let got = pieces(&pcm);
        assert!(got.iter().all(|p| p.len() <= MAX_CLIP_SAMPLES));
        assert_eq!(got.iter().map(|p| p.len()).sum::<usize>(), pcm.len());
        assert!((pause..pause + 16_000).contains(&got[0].len()));
        assert_eq!(got.len(), 3);
    }

    #[test]
    fn a_clip_just_over_the_limit_leaves_no_sliver() {
        let pcm = vec![1000i16; MAX_CLIP_SAMPLES + 1];
        let got = pieces(&pcm);
        assert_eq!(got.len(), 2);
        assert!(got[1].len() >= MIN_PIECE_SAMPLES);
    }

    #[test]
    fn a_clip_under_the_limit_stays_whole() {
        let pcm = vec![1000i16; MAX_CLIP_SAMPLES];
        assert_eq!(pieces(&pcm), vec![&pcm[..]]);
    }
}
