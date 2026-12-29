use std::collections::{HashMap, HashSet};

use crate::TranscriptSegment;

/// Inverted word index over transcript segments, so a lookup scales with the segments that share a word.
pub struct TimestampIndex {
    first_ts_sec: Option<u64>,
    ts_secs: Vec<u64>,
    /// Normalized word (>3 chars) -> `(segment_index, occurrences_in_segment)` in ascending segment order.
    postings: HashMap<String, Vec<(usize, usize)>>,
}

impl TimestampIndex {
    pub fn build(transcript: &[TranscriptSegment]) -> Self {
        let first_ts_sec = transcript.first().map(|s| s.ts_ms / 1000);
        let mut ts_secs = Vec::with_capacity(transcript.len());
        let mut postings: HashMap<String, Vec<(usize, usize)>> = HashMap::new();

        for (idx, seg) in transcript.iter().enumerate() {
            ts_secs.push(seg.ts_ms / 1000);
            let lower = seg.text.to_lowercase();
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for word in lower
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() > 3)
            {
                *counts.entry(word).or_insert(0) += 1;
            }
            for (word, freq) in counts {
                postings
                    .entry(word.to_string())
                    .or_default()
                    .push((idx, freq));
            }
        }

        Self {
            first_ts_sec,
            ts_secs,
            postings,
        }
    }

    pub fn guess_ts_sec(&self, block_md: &str) -> Option<u64> {
        let lower = block_md.to_lowercase();
        let block_words: HashSet<&str> = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 3)
            .collect();
        if block_words.is_empty() {
            return self.first_ts_sec;
        }

        let mut scores: HashMap<usize, usize> = HashMap::new();
        for word in block_words {
            if let Some(hits) = self.postings.get(word) {
                for &(seg_idx, freq) in hits {
                    *scores.entry(seg_idx).or_insert(0) += freq;
                }
            }
        }

        // The earliest segment wins a tie.
        scores
            .into_iter()
            .max_by(|&(idx_a, count_a), &(idx_b, count_b)| {
                count_a.cmp(&count_b).then_with(|| idx_b.cmp(&idx_a))
            })
            .map(|(idx, _)| self.ts_secs[idx])
            .or(self.first_ts_sec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(ts_ms: u64, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            ts_ms,
            channel: "them".into(),
            text: text.into(),
        }
    }

    #[test]
    fn index_matches_highest_overlap_and_breaks_ties_by_earliest_segment() {
        let transcript = vec![
            seg(10_000, "We talked about pricing briefly."),
            seg(
                60_000,
                "Pricing and rollout budget for enterprise customers.",
            ),
            seg(
                120_000,
                "Pricing and rollout timeline for enterprise customers.",
            ),
        ];
        let index = TimestampIndex::build(&transcript);
        assert_eq!(index.guess_ts_sec("Enterprise rollout budget"), Some(60));
        // Tie between seg 1 and seg 2 on "pricing", "rollout", "enterprise" -> earliest wins.
        assert_eq!(index.guess_ts_sec("Enterprise pricing rollout"), Some(60));
        assert_eq!(index.guess_ts_sec("unrelated words"), Some(10));
        assert_eq!(index.guess_ts_sec("ok"), Some(10));
    }
}
