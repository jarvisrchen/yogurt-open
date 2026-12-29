//! What the Mac and the Cloud webapp both do with an enhance reply: clean it, merge it with the user's notes, and render `enriched_md`.
//! Keeping it here, beside the merge, is what keeps the two byte-identical.

use crate::{
    merge_notes, render, sanitize::sanitize_enriched_md, weave::normalized, MergedDoc,
    TranscriptSegment,
};
use yogurt_prompts::{one_microphone, split_header, thinking::strip_thinking, TEMPLATE_IDS};

/// A meeting with no typed notes and fewer transcript words than this is an
/// accidental start/stop. Deliberately low: a real single sentence
/// ("today is my last day, thanks everyone") must still enhance.
const TOO_SHORT_TRANSCRIPT_WORDS: usize = 6;

pub fn too_short(notes_md: &str, transcript_json: &str) -> bool {
    let words: usize = serde_json::from_str::<Vec<TranscriptSegment>>(transcript_json)
        .unwrap_or_default()
        .iter()
        .filter(|seg| yogurt_prompts::is_speech_text(&seg.text))
        .map(|seg| seg.text.split_whitespace().count())
        .sum();
    notes_md.trim().is_empty() && words < TOO_SHORT_TRANSCRIPT_WORDS
}

#[derive(Debug)]
pub struct Enhanced {
    pub doc: MergedDoc,
    /// Rendered and sanitized, with the wire-format spans.
    pub enriched_md: String,
    /// The forced format, or the one the model picked, or `general` when it named nothing usable.
    pub template: &'static str,
    /// Set when the model's own pick was unusable and `template` fell back to `general`, with what it named.
    pub unrecognized_pick: Option<Option<String>>,
    /// The `titles:` line's names, best first, empty when the model wrote none.
    pub titles: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum EnhanceError {
    /// `merge_notes(notes, "")` returns the notes untouched, which would be stored as the "enhanced" document.
    #[error("the model returned no text")]
    EmptyReply,
    #[error("merge_notes: {0}")]
    Merge(anyhow::Error),
}

/// Turns the model's whole reply into the stored document.
/// `llm_output` is the reply as streamed, which may still carry the `template:` line, `<think>` blocks, and mojibake.
pub fn finish(
    notes_md: &str,
    transcript_json: &str,
    llm_output: &str,
    forced_template: Option<&'static str>,
) -> Result<Enhanced, EnhanceError> {
    // Some models (MiniMax-Text-01) emit CP1252-mangled punctuation and echo the
    // prompt's section scaffolding, so scrub both before storing.
    // A forced format wins over the model's `template:` line. In auto mode an
    // unknown or missing id falls back to `general` since the document is still good.
    let llm_output = strip_thinking(&fix_model_mojibake(llm_output));
    let header = split_header(&llm_output);
    let (picked, body) = (header.template, header.body);
    let mut unrecognized_pick = None;
    let template: &'static str = match forced_template {
        Some(id) => id,
        None => {
            let picked = picked.map(|p| p.to_ascii_lowercase());
            match TEMPLATE_IDS
                .iter()
                .copied()
                .find(|t| Some(*t) == picked.as_deref())
            {
                Some(known) => known,
                None => {
                    unrecognized_pick = Some(picked);
                    TEMPLATE_IDS[0]
                }
            }
        }
    };
    let body = settle_owners(
        &strip_prompt_scaffolding(body),
        notes_md,
        one_microphone(transcript_json),
    );
    if body.trim().is_empty() {
        return Err(EnhanceError::EmptyReply);
    }
    let doc = merge_notes(notes_md, &body, transcript_json).map_err(EnhanceError::Merge)?;
    // Strip LLM-hallucinated script/img/iframe/on* handlers/javascript: URLs. The wire-format spans survive.
    let enriched_md = sanitize_enriched_md(&render::to_markdown(&doc));
    Ok(Enhanced {
        doc,
        enriched_md,
        template,
        unrecognized_pick,
        titles: header.titles,
    })
}

/// Drop lines where the model echoed the enhance prompt's scaffolding (section
/// wrappers, instruction parentheticals, `---` separators). Lines are judged with
/// `<...>` tags removed, so a header wrapped in marker spans is still caught.
fn strip_prompt_scaffolding(s: &str) -> String {
    fn without_tags(line: &str) -> String {
        let mut out = String::new();
        let mut depth = 0u32;
        for c in line.chars() {
            match c {
                '<' => depth += 1,
                '>' => depth = depth.saturating_sub(1),
                _ if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out
    }
    s.lines()
        .filter(|line| {
            // Checked before tag-stripping, which would reduce these to kept blank lines.
            let raw = line.trim().to_lowercase();
            if matches!(
                raw.as_str(),
                "<user_notes>" | "</user_notes>" | "<transcript>" | "</transcript>"
            ) {
                return false;
            }
            let flat = without_tags(line);
            let flat = flat.trim();
            if flat.is_empty() {
                // Pure markup (e.g. an empty marker span) is dropped; real blanks are kept.
                return line.trim().is_empty();
            }
            let lower = flat.to_lowercase();
            // `---` separators: alone, as a bullet/heading, or followed only by a
            // `\u{21b3} mm:ss` transcript-link stub.
            let residue: String = flat
                .chars()
                .filter(|c| {
                    !matches!(c, '#' | '-' | '*' | ' ' | '\u{21b3}' | ':') && !c.is_ascii_digit()
                })
                .collect();
            let has_dashes = flat.contains("---");
            let is_separator =
                residue.is_empty() && (has_dashes || flat.trim_matches(['#', '*', ' ']).is_empty());
            let is_scaffold = lower.contains("user notes")
                && (lower.starts_with('#') || lower.contains("preserve verbatim"))
                || lower.starts_with("## transcript")
                || lower.contains("source for your additions");
            !(is_separator || is_scaffold)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `them` is the transcript's label for everyone but the user, and means nothing in the notes, so a line the model gave to it says `Other person:`.
/// With one microphone `Me:` is a guess too, so both labels go. A line the user typed that way stays.
fn settle_owners(md: &str, notes_md: &str, one_microphone: bool) -> String {
    const LABELS: [&str; 3] = ["them", "the other speaker", "me"];
    let labels = &LABELS[..if one_microphone { 3 } else { 2 }];
    fn past_checkbox(bullet: &str) -> &str {
        let boxes = ["[ ]", "[x]", "[X]"];
        let task = boxes.iter().find_map(|b| bullet.strip_prefix(b));
        task.unwrap_or(bullet).trim_start()
    }
    let unlabelled = |task: &str| -> Option<String> {
        let name = task.trim_start_matches('*');
        let rest = labels.iter().find_map(|label| {
            let (head, rest) = name.split_at_checked(label.len())?;
            head.eq_ignore_ascii_case(label)
                .then(|| rest.trim_start_matches('*'))
        })?;
        let rest = rest.strip_prefix(':')?.trim_start_matches('*').trim();
        // `**Me: pay Bob** today` opened its bold before the label.
        let unopened = rest.matches("**").count() % 2;
        (!rest.is_empty()).then(|| rest.replacen("**", "", unopened))
    };
    let owned = |line: &str| -> Option<(usize, String)> {
        let item = line.trim_start();
        let bullet = item.strip_prefix("- ").or(item.strip_prefix("* "))?;
        let task = past_checkbox(bullet.trim_start());
        Some((line.len() - task.len(), unlabelled(task)?))
    };
    let typed: Vec<String> = notes_md
        .lines()
        .map(|l| past_checkbox(l.trim_start_matches(['-', '*', ' ', '\t'])))
        .filter_map(unlabelled)
        .map(|l| normalized(&l))
        .collect();
    let is_typed = |task: &str| {
        let task = normalized(task) + " ";
        typed.iter().any(|t| task.starts_with(&format!("{t} ")))
    };
    md.lines()
        .map(|line| match owned(line) {
            Some((at, task)) if !is_typed(&task) => {
                let marker = &line[..at];
                if !one_microphone {
                    return format!("{marker}Other person: {task}");
                }
                let mut chars = task.chars();
                let first = chars.next().into_iter().flat_map(char::to_uppercase);
                format!("{marker}{}", first.chain(chars).collect::<String>())
            }
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Repair mojibake the model emits as literal tokens (observed from MiniMax in both
/// the CP1252 form "\u{e2}\u{20ac}\u{a6}" and the Latin-1 form with raw C1 controls).
/// Maps each char back to its source byte and decodes runs that form valid UTF-8.
/// ASCII and legitimate accented text pass through, since a lone "\u{e2}" followed
/// by ASCII never forms a valid sequence.
fn fix_model_mojibake(s: &str) -> String {
    fn mangled_byte(c: char) -> Option<u8> {
        let u = c as u32;
        if (0x80..=0xFF).contains(&u) {
            return Some(u as u8); // Latin-1 range, incl. raw C1 controls
        }
        // CP1252's 0x80-0x9F remappings.
        Some(match c {
            '\u{20AC}' => 0x80,
            '\u{201A}' => 0x82,
            '\u{0192}' => 0x83,
            '\u{201E}' => 0x84,
            '\u{2026}' => 0x85,
            '\u{2020}' => 0x86,
            '\u{2021}' => 0x87,
            '\u{02C6}' => 0x88,
            '\u{2030}' => 0x89,
            '\u{0160}' => 0x8A,
            '\u{2039}' => 0x8B,
            '\u{0152}' => 0x8C,
            '\u{017D}' => 0x8E,
            '\u{2018}' => 0x91,
            '\u{2019}' => 0x92,
            '\u{201C}' => 0x93,
            '\u{201D}' => 0x94,
            '\u{2022}' => 0x95,
            '\u{2013}' => 0x96,
            '\u{2014}' => 0x97,
            '\u{02DC}' => 0x98,
            '\u{2122}' => 0x99,
            '\u{0161}' => 0x9A,
            '\u{203A}' => 0x9B,
            '\u{0153}' => 0x9C,
            '\u{017E}' => 0x9E,
            '\u{0178}' => 0x9F,
            _ => return None,
        })
    }

    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let lead = mangled_byte(c).filter(|b| (0xC2..=0xF4).contains(b));
        if let Some(lead_byte) = lead {
            let need = match lead_byte {
                0xC2..=0xDF => 1,
                0xE0..=0xEF => 2,
                _ => 3,
            };
            let mut bytes = vec![lead_byte];
            for j in 1..=need {
                match chars.get(i + j).copied().and_then(mangled_byte) {
                    Some(b) if (0x80..=0xBF).contains(&b) => bytes.push(b),
                    _ => break,
                }
            }
            if bytes.len() == need + 1 {
                if let Ok(decoded) = std::str::from_utf8(&bytes) {
                    out.push_str(decoded);
                    i += need + 1;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{finish, fix_model_mojibake, settle_owners, strip_prompt_scaffolding, too_short};

    #[test]
    fn too_short_ignores_stt_status_lines() {
        let status_only = serde_json::json!([
            {"ts_ms": 1000, "channel": "system", "text": "[stt overloaded, transcript may be lossy]"},
        ])
        .to_string();
        assert!(too_short("", &status_only));
        assert!(!too_short("- kept note", &status_only));

        let mixed_short = serde_json::json!([
            {"ts_ms": 1000, "channel": "system", "text": "[stt overloaded, transcript may be lossy]"},
            {"ts_ms": 2000, "channel": "mic", "text": "only five real speech words"},
        ])
        .to_string();
        assert!(too_short("", &mixed_short));

        let mixed_real = serde_json::json!([
            {"ts_ms": 1000, "channel": "system", "text": "[stt overloaded, transcript may be lossy]"},
            {"ts_ms": 2000, "channel": "mic", "text": "today is my last day thanks everyone"},
        ])
        .to_string();
        assert!(!too_short("", &mixed_real));
    }

    #[test]
    fn a_line_owned_by_them_is_about_the_other_person() {
        for (reply, want) in [
            (
                "- Them: call with Dana by January 8",
                "- Other person: call with Dana by January 8",
            ),
            (
                "  - **them:** email Ingrid",
                "  - Other person: email Ingrid",
            ),
            (
                "- [ ] **Them**: email Ingrid",
                "- [ ] Other person: email Ingrid",
            ),
            (
                "- **Them: email Ingrid** today",
                "- Other person: email Ingrid today",
            ),
            (
                "- The other speaker: set up the call",
                "- Other person: set up the call",
            ),
            // A name, a pronoun, and prose are not the label.
            ("- Me: send them the sheet", "- Me: send them the sheet"),
            ("- Themis: ship the SDK", "- Themis: ship the SDK"),
            ("- Them and Dana: the plan", "- Them and Dana: the plan"),
            ("Them: a heading of sorts", "Them: a heading of sorts"),
            ("- them:", "- them:"),
            ("**Them:** email Ingrid", "**Them:** email Ingrid"),
        ] {
            assert_eq!(settle_owners(reply, "", false), want);
        }
    }

    #[test]
    fn one_microphone_gives_no_task_to_the_user_by_guess() {
        let room = r#"[{"ts_ms":0,"channel":"me","text":"I will connect the gutter pipes tomorrow and you send the plans"}]"#;
        let reply = "template: general\n\n## Action items\n- Me: connect the gutter pipes\n- **Them:** send the plans\n- Dana: call the city\n- Me: buy the rock\n- **Me: pay Bob** today";
        let out = finish("- me: buy the rock\n", room, reply, None)
            .unwrap()
            .enriched_md;
        for gone in ["Me: connect", "Them:", "Other person", "Me: pay"] {
            assert!(!out.contains(gone), "{gone}: {out}");
        }
        for kept in [
            "Connect the gutter pipes",
            "Send the plans",
            "Dana: call the city",
            "Pay Bob today",
            "- me: buy the rock",
        ] {
            assert!(out.contains(kept), "{kept}: {out}");
        }
    }

    #[test]
    fn a_line_the_user_typed_as_them_stays() {
        let out = finish(
            "- them: send the contract\n",
            "[]",
            "template: general\n\n- them: send the contract by Friday\n- Them: book the room",
            None,
        )
        .unwrap()
        .enriched_md;
        assert!(out.contains("- them: send the contract"), "got: {out}");
        assert!(out.contains("Other person: book the room"), "got: {out}");
    }

    #[test]
    fn a_task_the_user_gave_to_them_is_not_doubled() {
        for line in [
            "- [ ] Them: send it",
            "- **Them:** send it",
            "- The other speaker: send it",
        ] {
            let out = merged(line, line);
            assert_eq!(out.matches("send it").count(), 1, "got: {out}");
            assert!(!out.contains("Other person"), "got: {out}");
        }
        let out = merged("- [ ] Them: send it", "- **them**: Send it.");
        assert_eq!(out.to_lowercase().matches("send it").count(), 1, "{out}");
    }

    fn merged(notes: &str, reply: &str) -> String {
        let reply = format!("template: general\n\n{reply}");
        finish(notes, "[]", &reply, None).unwrap().enriched_md
    }

    #[test]
    fn an_angle_bracket_in_the_notes_cuts_nothing_off() {
        for (notes, reply, kept) in [
            ("- p95 a<b then fix", "- other", "- p95 a&lt;b then fix\n"),
            (
                "- p95 a&lt;b then",
                "- p95 a<b then fix",
                "- p95 a&lt;b then<span",
            ),
            (
                "- cost <span of time",
                "- other",
                "- cost &lt;span of time\n",
            ),
            (
                "- run `x<y && z`",
                "- other",
                "- run `x&lt;y &amp;&amp; z`\n",
            ),
            ("- run `a | b <c d`", "- other", "- run `a | b &lt;c d`\n"),
            ("- `x<y` & z", "- `x<y` & z too", "- `x&lt;y` &amp; z<span"),
            (
                "- the `&lt;` entity",
                "- other",
                "- the `&amp;lt;` entity\n",
            ),
            ("```a<b\nx\n```", "- other", "```a&lt;b\nx\n```\n"),
            (
                "- <b>hi</b> <script>x</script>",
                "- other",
                "- &lt;b&gt;hi&lt;/b&gt; &lt;script&gt;x",
            ),
            (
                "```\nif (a<b) go && stop\n```",
                "- ok\n\n```yaml\n- run: x\n```",
                "\n\n```\nif (a&lt;b) go &amp;&amp; stop\n```\n",
            ),
        ] {
            let out = merged(&format!("{notes}\n\n- last line"), reply);
            assert!(out.contains(kept), "{notes:?} gave: {out}");
            assert!(out.contains("- last line"), "{notes:?} gave: {out}");
        }
    }

    #[test]
    fn a_code_block_in_the_reply_does_not_swallow_the_notes_after_it() {
        let out = merged(
            "- my note\n- zeta",
            "- my note\n\n```js\nlet x=1\n```\n\n## Action items\n\n- Rosa: sheet\n- zeta",
        );
        assert!(!out.contains("```"), "got: {out}");
        assert!(out.contains("let x=1"), "got: {out}");
        assert!(out.contains("\n- zeta"), "got: {out}");
    }

    #[test]
    fn a_code_block_the_user_typed_comes_back_once() {
        for code in [
            "```sh\n# list\nls\n# more\nls -a\n```",
            "```\nsteps:\n  - a\n- b\n```",
            "````\n```\ninner\n```\n````",
        ] {
            let notes = format!("- run this:\n\n{code}\n");
            for reply in [notes.as_str(), "- something else"] {
                let out = merged(&notes, reply);
                assert_eq!(out.matches(code).count(), 1, "{reply:?} gave: {out}");
                assert!(out.contains("- run this:"), "got: {out}");
                assert!(!out.contains("list</span>"), "got: {out}");
            }
        }
    }

    #[test]
    fn dropped_lines_in_a_row_stay_in_the_list() {
        let out = merged(
            "alpha topic\nzebra one\nyak two\n",
            "- alpha topic\n- other",
        );
        assert!(
            out.starts_with("- alpha topic\n- zebra one\n- yak two\n"),
            "got: {out}"
        );
    }

    #[test]
    fn scrubs_cp1252_variant() {
        let got = fix_model_mojibake(
            "October.\u{e2}\u{20ac}\u{a6} then \u{e2}\u{20ac}\u{153}ship\u{e2}\u{20ac}\u{9d}",
        );
        assert_eq!(got, "October.\u{2026} then \u{201c}ship\u{201d}");
    }

    #[test]
    fn scrubs_latin1_control_variant() {
        let got = fix_model_mojibake("let\u{e2}\u{80}\u{99}s see and\u{e2}\u{80}\u{a6} done");
        assert_eq!(got, "let\u{2019}s see and\u{2026} done");
    }

    #[test]
    fn strips_echoed_prompt_scaffolding() {
        let raw = "## USER NOTES (preserve verbatim, do not wrap)\n\n                   <span data-ai-grey data-ts=\"3\">--- <span data-transcript-link data-ts=\"3\">\u{21b3} 00:03</span></span>\n\n                   ## TRANSCRIPT (source for your additions; ts_ms is millis since meeting start)\n\n                   - <span data-ai-grey data-ts=\"30\">12:00: Staff meeting <span data-transcript-link data-ts=\"30\">\u{21b3} 00:30</span></span>\n                   <user_notes>\n</user_notes>";
        let got = strip_prompt_scaffolding(raw);
        assert!(!got.contains("USER NOTES"), "got: {got}");
        assert!(!got.contains("TRANSCRIPT ("), "got: {got}");
        assert!(!got.contains("---"), "got: {got}");
        assert!(!got.contains("<user_notes>"), "got: {got}");
        assert!(
            got.contains("12:00: Staff meeting"),
            "real bullet kept: {got}"
        );
    }

    #[test]
    fn keeps_normal_headings_and_bullets() {
        let doc = "## Decisions\n- <span data-ai-grey data-ts=\"16\">Pro tier: $20/month</span>\n\n## Action items\n- follow up";
        assert_eq!(strip_prompt_scaffolding(doc), doc);
    }

    #[test]
    fn clean_text_passes_through_untouched() {
        let s = "normal text with real \u{2026} and \u{201c}quotes\u{201d} and \u{21b3} 00:16";
        assert_eq!(fix_model_mojibake(s), s);
        let fr = "c\u{e2}ble and caf\u{e9} \u{e0} Paris";
        assert_eq!(fix_model_mojibake(fr), fr);
    }
}
