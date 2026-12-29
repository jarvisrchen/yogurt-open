//! Structural block diff/merge between user_md and enriched_md.
//! An enriched block whose key matches a user block is emitted as `Source::User` with the user's exact text.
//! Any other block is `Source::AiGrey` with a best-effort transcript timestamp.
//! An inline pass then records the user's lines woven into AI blocks as `user_runs`.
//! Finally, user blocks the model dropped go back beside the lines they were typed next to, so user text is never lost.

use crate::ast::{block_key, parse, strip_markers, Block};
use crate::bullet_lines_with_details;
use crate::{ts, weave, MergedBlock, Source, TranscriptSegment};
use std::collections::HashMap;

/// `user` holds the notes as read and `typed` the same blocks as written, one for one.
pub fn merge(
    user: &[Block],
    typed: &[Block],
    enriched: &[Block],
    transcript: &[TranscriptSegment],
) -> Vec<MergedBlock> {
    let keys: Vec<String> = user.iter().map(block_key).collect();
    let mut by_key: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, k) in keys.iter().enumerate().rev() {
        by_key.entry(k).or_default().push(i);
    }

    let ts_index = ts::TimestampIndex::build(transcript);
    let mut at: Vec<Option<usize>> = vec![None; user.len()];
    let mut out: Vec<MergedBlock> = Vec::with_capacity(enriched.len() + 4);

    let mut take = |key: &str| {
        let same = by_key.get_mut(key)?;
        // The last one stays, so a line the model repeats is still the user's.
        if same.len() > 1 {
            same.pop()
        } else {
            same.last().copied()
        }
    };
    for b in enriched.iter().flat_map(|b| readable(b, &keys)) {
        let key = block_key(&b);
        let line = match &b {
            // A plain line the model promoted to a heading.
            Block::Heading { .. } => take(&key).or_else(|| take(&key.replacen("h:", "t:", 1))),
            _ => take(&key),
        };
        let Some(i) = line else {
            let ts_sec = ts_index
                .guess_ts_sec(&strip_markers(&block_md_text(&b)))
                .unwrap_or(0);
            out.push(MergedBlock {
                block: match b {
                    Block::BlockQuote { md } => Block::Paragraph { md },
                    b => b,
                },
                source: Source::AiGrey {
                    transcript_ts_sec: ts_sec,
                },
                user_runs: Vec::new(),
            });
            continue;
        };
        at[i].get_or_insert(out.len());
        // The user's block shape wins too, keeping nesting depth when the model flattens.
        // A bare paragraph the model filed as a bullet stays a bullet, so the note sits in the list.
        out.push(users(match (&typed[i], b) {
            (Block::Paragraph { md }, Block::ListItem { depth, .. }) => Block::ListItem {
                md: md.clone(),
                depth,
            },
            (
                Block::Paragraph { md } | Block::ListItem { md, .. },
                Block::Heading { level, .. },
            ) => Block::Heading {
                level,
                text: md.clone(),
            },
            // Pulled back out of the headline the model filed it under, it would take the details after it along.
            (Block::ListItem { md, depth: own }, Block::ListItem { depth, .. }) => {
                Block::ListItem {
                    md: md.clone(),
                    depth: depth.max(*own),
                }
            }
            (typed, _) => typed.clone(),
        }));
    }

    for i in 0..user.len() {
        if at[i].is_none() {
            at[i] = weave_in(&mut out, &user[i], &typed[i]);
        }
    }
    put_back(out, typed, &at)
}

/// The model's block, with any fence that is not the user's opened up.
/// Notes in a fence are notes, and code becomes plain lines, since a code block has no way to show it is the AI's.
fn readable(b: &Block, user_keys: &[String]) -> Vec<Block> {
    let Block::CodeBlock { lang, body } = b else {
        return vec![b.clone()];
    };
    if user_keys.contains(&block_key(b)) {
        return vec![b.clone()];
    }
    let is_md = matches!(lang.as_deref(), None | Some("md" | "markdown"));
    if is_md && (body.contains("\n- ") || body.contains("\n#")) {
        return parse(&bullet_lines_with_details(body));
    }
    let lines = body.lines().map(str::trim).filter(|l| !l.is_empty());
    lines
        .map(|l| match l.strip_prefix("- ") {
            Some(item) => Block::ListItem {
                md: item.into(),
                depth: 0,
            },
            None => Block::Paragraph { md: l.into() },
        })
        .collect()
}

fn users(block: Block) -> MergedBlock {
    MergedBlock {
        block,
        source: Source::User,
        user_runs: Vec::new(),
    }
}

/// Finds the one AI bullet that carries the user's line and marks those words as the user's.
/// A bullet that opens with the line is an expansion of it, so it wins over an earlier one that mentions it.
fn weave_in(out: &mut [MergedBlock], line: &Block, typed: &Block) -> Option<usize> {
    let plain = strip_markers(line_md(line)?);
    let mut found: Option<(usize, String, (usize, usize))> = None;
    for (i, mb) in out.iter().enumerate() {
        if !matches!(mb.source, Source::AiGrey { .. }) {
            continue;
        }
        let Some(text) = line_md(&mb.block).map(strip_markers) else {
            continue;
        };
        let Some(run) = weave::find_user_line(&text, &plain) else {
            continue;
        };
        let opens = !text[..run.0].contains(char::is_alphanumeric);
        if opens || found.is_none() {
            found = Some((i, text, run));
        }
        if opens {
            break;
        }
    }
    let (i, mut text, mut run) = found?;
    let mb = &mut out[i];
    if mb.user_runs.iter().all(|r| r.1 <= run.0 || run.1 <= r.0) {
        let before = text.clone();
        if let Some(new) = weave::restore(&mut text, run, &plain, line_md(typed)?) {
            if text != before {
                let grown = text.len() as isize - before.len() as isize;
                for r in mb.user_runs.iter_mut().filter(|r| r.0 >= run.1) {
                    *r = (
                        r.0.saturating_add_signed(grown),
                        r.1.saturating_add_signed(grown),
                    );
                }
                if let Block::Paragraph { md } | Block::ListItem { md, .. } = &mut mb.block {
                    *md = text;
                }
            }
            run = new;
        }
    }
    mb.user_runs.push(run);
    mb.user_runs = weave::merge_ranges(std::mem::take(&mut mb.user_runs));
    Some(i)
}

/// Puts each user block the model dropped back where the user typed it, judged by its nearest neighbours that made it.
fn put_back(out: Vec<MergedBlock>, typed: &[Block], at: &[Option<usize>]) -> Vec<MergedBlock> {
    let depth = |i: usize| match out.get(i).map(|mb| &mb.block) {
        Some(Block::ListItem { depth, .. }) => Some(*depth),
        _ => None,
    };
    let is_heading =
        |i: usize| matches!(out.get(i).map(|mb| &mb.block), Some(Block::Heading { .. }));
    // `slots[i]` goes in front of `out[i]`.
    let mut slots: Vec<Vec<MergedBlock>> = vec![Vec::new(); out.len() + 1];
    // The previous user block: its place in `out`, or the slot a dropped one went to.
    let mut prev: Option<Result<usize, usize>> = None;
    let mut in_list = false;
    for (i, block) in typed.iter().enumerate() {
        if let Some(here) = at[i] {
            prev = Some(Ok(here));
            in_list = depth(here).is_some();
            continue;
        }
        let next = at[i + 1..].iter().flatten().next().copied();
        let own_depth = match block {
            Block::ListItem { depth, .. } => *depth,
            _ => 0,
        };
        // In front of the next line, or of the headline that line is nested under.
        let before = |mut n: usize| {
            while n > 0 && depth(n).is_some_and(|d| d > own_depth) {
                n -= 1;
            }
            n
        };
        let slot = match (block, prev, next) {
            (Block::Heading { .. }, _, Some(n)) if at[i + 1] == Some(n) && !is_heading(n) => {
                before(n)
            }
            (Block::Heading { .. }, Some(Ok(p)), _) => (p + 1..out.len())
                .find(|&j| is_heading(j))
                .unwrap_or(out.len()),
            (_, Some(Err(slot)), _) => slot,
            // The model moved the previous line past the next one, so the next one marks the spot.
            (_, Some(Ok(p)), Some(n)) if n < p && !is_heading(n) => before(n),
            (_, Some(Ok(p)), _) => {
                let mut j = p + 1;
                while depth(j).is_some_and(|d| d > own_depth) && !is_heading(p) {
                    j += 1;
                }
                j
            }
            (_, None, Some(n)) => before(n),
            (_, None, None) => out.len(),
        };
        let placed = match block {
            Block::Paragraph { md } if in_list => Block::ListItem {
                md: md.clone(),
                depth: 0,
            },
            b => b.clone(),
        };
        in_list = matches!(placed, Block::ListItem { .. });
        slots[slot].push(users(placed));
        prev = Some(Err(slot));
    }
    let mut placed = Vec::with_capacity(out.len() + typed.len());
    let mut slots = slots.into_iter();
    for mb in out {
        placed.extend(slots.next().unwrap_or_default());
        placed.push(mb);
    }
    placed.extend(slots.flatten());
    placed
}

fn line_md(b: &Block) -> Option<&str> {
    match b {
        Block::Paragraph { md } | Block::ListItem { md, .. } | Block::BlockQuote { md } => Some(md),
        _ => None,
    }
}

fn block_md_text(b: &Block) -> String {
    match b {
        Block::Heading { text, .. } => text.clone(),
        Block::Paragraph { md } | Block::ListItem { md, .. } | Block::BlockQuote { md } => {
            md.clone()
        }
        Block::CodeBlock { body, .. } => body.clone(),
        Block::Hr => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_paragraph_the_model_bulletized_stays_a_bullet_with_user_text() {
        let user = vec![Block::Paragraph {
            md: "5% users on Tuesday".into(),
        }];
        let enriched = vec![
            Block::ListItem {
                md: "5% users on Tuesday".into(),
                depth: 0,
            },
            Block::ListItem {
                md: "Error rate at 0.3%".into(),
                depth: 0,
            },
        ];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 2, "no duplicate appended: {out:?}");
        assert!(out[0].user_runs.is_empty());
        assert_eq!(
            out[0].block,
            Block::ListItem {
                md: "5% users on Tuesday".into(),
                depth: 0
            }
        );
        assert_eq!(out[0].source, Source::User);
        assert!(matches!(out[1].source, Source::AiGrey { .. }));
    }

    #[test]
    fn a_recased_user_line_gets_the_users_own_text_back() {
        let user = vec![
            Block::ListItem {
                md: "recruiter capacity??".into(),
                depth: 0,
            },
            Block::ListItem {
                md: "ask Jordan re cost".into(),
                depth: 0,
            },
        ];
        let enriched = vec![Block::ListItem {
            md: "Recruiter capacity?? 81 hires, Ask Jordan re cost today".into(),
            depth: 0,
        }];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 1, "{out:?}");
        let Block::ListItem { md, .. } = &out[0].block else {
            panic!("{out:?}")
        };
        assert_eq!(
            md,
            "recruiter capacity?? 81 hires, ask Jordan re cost today"
        );
    }

    #[test]
    fn a_user_line_promoted_to_a_heading_stays_the_users_and_is_not_appended() {
        let user = vec![Block::Paragraph {
            md: "smart compose rollout".into(),
        }];
        let enriched = vec![Block::Heading {
            level: 2,
            text: "Smart Compose rollout".into(),
        }];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].source, Source::User);
        assert_eq!(
            out[0].block,
            Block::Heading {
                level: 2,
                text: "smart compose rollout".into()
            }
        );
    }

    #[test]
    fn one_word_note_folded_into_an_ai_bullet_is_painted_not_appended() {
        let user = vec![
            Block::Paragraph { md: "247k".into() },
            Block::Paragraph {
                md: "464k RSU".into(),
            },
        ];
        let enriched = vec![
            Block::ListItem {
                md: "Base salary: 247k".into(),
                depth: 0,
            },
            Block::ListItem {
                md: "464k RSU with quarterly vesting at 6.25%".into(),
                depth: 0,
            },
        ];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 2, "no orphan append: {out:?}");
        assert_eq!(out[0].user_runs, vec![(13, 17)]);
        assert_eq!(out[1].user_runs, vec![(0, 8)]);
    }

    #[test]
    fn a_note_paints_only_the_first_bullet_that_carries_it() {
        let user = vec![Block::Paragraph {
            md: "pro tier annual".into(),
        }];
        let enriched = vec![
            Block::ListItem {
                md: "Pro tier: annual plan at $180".into(),
                depth: 0,
            },
            Block::ListItem {
                md: "Price change for the pro tier and limits on the annual discount".into(),
                depth: 0,
            },
        ];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].user_runs, vec![(0, 15)]);
        assert!(out[1].user_runs.is_empty(), "{out:?}");
    }

    #[test]
    fn user_line_woven_into_an_ai_bullet_is_painted_not_appended() {
        let user = vec![
            Block::Paragraph {
                md: "25% on monday".into(),
            },
            Block::Paragraph {
                md: "totally unrelated line".into(),
            },
        ];
        let enriched = vec![Block::ListItem {
            md: "Rollout: 25% on Monday the 5th, then 50% the following week".into(),
            depth: 0,
        }];
        let out = merge(&user, &user, &enriched, &[]);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0].source, Source::AiGrey { .. }));
        assert_eq!(out[0].user_runs, vec![(9, 22)]);
        assert_eq!(out[1].source, Source::User);
        assert_eq!(
            out[1].block,
            Block::ListItem {
                md: "totally unrelated line".into(),
                depth: 0
            }
        );
    }

    /// The document as lines, `~` marking the AI's, for notes and a reply.
    fn merged(notes: &str, reply: &str) -> Vec<String> {
        crate::merge_notes(notes, reply, "[]")
            .unwrap()
            .blocks
            .iter()
            .map(|mb| {
                let ai = if mb.source == Source::User { "" } else { "~" };
                let line = crate::render::to_markdown(&crate::MergedDoc {
                    blocks: vec![users(mb.block.clone())],
                });
                format!("{ai}{}", line.trim_end())
            })
            .collect()
    }

    #[test]
    fn typed_formatting_survives_a_model_that_copies_the_line_plain() {
        for typed in [
            "- **urgent** call bob",
            "- [ ] call bob",
            "- run `just dev`",
            "- ~~old plan~~ new plan",
            "- \u{1f525} pricing",
            "- it's \"done\" -- really...",
            "> we cannot ship this",
            "```\nSELECT 1;\n```",
        ] {
            let plain = typed.replace("**", "").replace('`', "");
            let reply = if typed.starts_with("```") {
                typed
            } else {
                &plain
            };
            assert_eq!(merged(typed, reply), vec![typed.to_string()]);
        }
    }

    #[test]
    fn a_dropped_line_goes_back_beside_its_neighbour() {
        assert_eq!(
            merged(
                "## People\n- alpha topic\n- bob seemed tired\n\n## Money\n- beta topic",
                "## People\n- alpha topic\n  - a detail\n- AI bullet\n\n## Money\n- beta topic\n- more"
            ),
            vec![
                "## People", "- alpha topic", "~  - a detail", "- bob seemed tired", "~- AI bullet",
                "## Money", "- beta topic", "~- more"
            ]
        );
    }

    #[test]
    fn a_dropped_line_does_not_follow_a_neighbour_the_model_moved() {
        assert_eq!(
            merged(
                "- send the deck\n- eng number 52\n- office sublet",
                "- office sublet\n\n## Action items\n- send the deck\n- AI task"
            ),
            vec![
                "- eng number 52",
                "- office sublet",
                "~## Action items",
                "- send the deck",
                "~- AI task"
            ]
        );
    }

    #[test]
    fn a_line_filed_under_a_headline_does_not_take_the_details_after_it() {
        assert_eq!(
            merged(
                "- sam looked annoyed",
                "- Headcount is 124\n  - Sam looked annoyed\n  - Platform is 15"
            ),
            vec![
                "~- Headcount is 124",
                "  - sam looked annoyed",
                "~  - Platform is 15"
            ]
        );
    }

    #[test]
    fn a_dropped_heading_stays_over_its_own_lines() {
        assert_eq!(
            merged(
                "## Board\n- burn limit\n\n## Office\n- oriel",
                "- burn limit\n- oriel\n- AI bullet"
            ),
            vec![
                "## Board",
                "- burn limit",
                "## Office",
                "- oriel",
                "~- AI bullet"
            ]
        );
    }

    #[test]
    fn a_line_typed_twice_is_kept_twice() {
        assert_eq!(
            merged(
                "- follow up\n- pricing\n- follow up",
                "- follow up\n- pricing"
            ),
            vec!["- follow up", "- pricing", "- follow up"]
        );
    }

    #[test]
    fn a_one_word_note_claims_the_bullet_that_expands_it() {
        let doc = crate::merge_notes(
            "desks",
            "- Recruiter needs desks nearby\n- Desks: sublet 30",
            "[]",
        );
        let blocks = doc.unwrap().blocks;
        assert!(blocks[0].user_runs.is_empty(), "{blocks:?}");
        assert_eq!(blocks[1].user_runs, vec![(0, 5)]);
    }

    #[test]
    fn details_under_a_plain_line_nest_under_it() {
        assert_eq!(
            merged("theo is worn out", "theo is worn out\n  - four late nights"),
            vec!["- theo is worn out", "~  - four late nights"]
        );
    }

    #[test]
    fn a_fenced_reply_is_read_as_notes() {
        assert_eq!(
            merged(
                "- pricing",
                "```markdown\n## Topics\n- pricing\n- AI bullet\n```"
            ),
            vec!["~## Topics", "- pricing", "~- AI bullet"]
        );
    }
}
