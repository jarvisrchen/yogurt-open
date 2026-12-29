//! Augmented-notes merge: tags each block as the user's or the AI's, with transcript timestamps on AI blocks.
//! The diff is structural, over markdown AST blocks, not a character diff.
//! A second inline pass (`weave`) finds the user's note lines inside AI blocks so the render paints only those words ink.

pub mod ast;
pub mod diff;
pub mod enhance;
pub mod render;
pub mod sanitize;
pub mod ts;
pub mod weave;

use serde::{Deserialize, Serialize};

pub use sanitize::sanitize_enriched_md;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Source {
    User,
    AiGrey { transcript_ts_sec: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergedBlock {
    pub block: ast::Block,
    pub source: Source,
    /// Byte ranges of the marker-stripped text that are the user's words woven into an AI block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_runs: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergedDoc {
    pub blocks: Vec<MergedBlock>,
}

/// `enriched_md` may or may not already contain `<span data-ai-grey data-ts="N">` markers.
/// The transcript supplies a plausible timestamp for any AI block that came back untagged.
pub fn merge_notes(
    user_md: &str,
    enriched_md: &str,
    transcript_json: &str,
) -> anyhow::Result<MergedDoc> {
    let user_blocks = ast::parse(user_md);
    let typed_blocks = ast::parse_source(user_md);
    let enriched_blocks = ast::parse(&bullet_lines_with_details(enriched_md));
    let transcript: Vec<TranscriptSegment> =
        serde_json::from_str(transcript_json).unwrap_or_default();

    let merged = diff::merge(&user_blocks, &typed_blocks, &enriched_blocks, &transcript);
    Ok(MergedDoc { blocks: merged })
}

/// A plain line with details indented under it is a headline without its marker.
/// Unmarked, the details would read as a list of their own, which never folds.
pub(crate) fn bullet_lines_with_details(md: &str) -> String {
    let lines: Vec<&str> = md.lines().collect();
    let mut out = String::with_capacity(md.len() + 16);
    let mut in_fence = false;
    for (i, line) in lines.iter().enumerate() {
        in_fence ^= line.trim_start().starts_with("```");
        let plain = !in_fence
            && line.starts_with(|c: char| c.is_alphanumeric() || "[$\"'(".contains(c))
            && !line.starts_with(|c: char| c.is_ascii_digit() && line.contains(". "));
        let next = || lines[i + 1..].iter().find(|l| !l.trim().is_empty());
        if plain && next().is_some_and(|l| l.starts_with("  ") && l.trim_start().starts_with("- "))
        {
            out.push_str("- ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct TranscriptSegment {
    pub ts_ms: u64,
    pub channel: String,
    pub text: String,
}
