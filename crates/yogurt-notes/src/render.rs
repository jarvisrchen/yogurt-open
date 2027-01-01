//! `MergedDoc` -> wire-format markdown with `data-ai-grey` / `data-transcript-link` marker spans.
//! Every `AiGrey` block, headings included, is wrapped in `<span data-ai-grey data-ts="N">` so the editor paints it grey.
//! Non-heading blocks also get a trailing `<span data-transcript-link>` deep-link.
//! Headings get none, since they are inferred topic labels, not transcript facts.

use crate::ast::{strip_markers, Block};
use crate::{MergedDoc, Source};
use pulldown_cmark::{Event, Parser, Tag};

pub fn to_markdown(doc: &MergedDoc) -> String {
    let mut out = String::new();
    let mut in_list = false;
    for mb in &doc.blocks {
        // Items have no trailing blank line so siblings stay one list.
        // The list must close before any other block, or a following paragraph becomes a lazy continuation.
        let is_item = matches!(mb.block, Block::ListItem { .. });
        if in_list && !is_item {
            out.push('\n');
        }
        in_list = is_item;
        let own = matches!(mb.source, Source::User);
        // AI text is escaped with its spans below.
        let text_of = |md: &str| if own { escape_line(md) } else { md.to_string() };
        let rendered = match &mb.block {
            Block::Heading { level, text } => {
                format!("{} {}\n\n", "#".repeat(*level as usize), text_of(text))
            }
            Block::Paragraph { md } => format!("{}\n\n", text_of(md)),
            Block::ListItem { md, depth } => {
                format!("{}- {}\n", "  ".repeat(*depth as usize), text_of(md))
            }
            Block::CodeBlock { lang, body } => {
                // Longer than any run inside, so nothing in the body can close it.
                let runs = body.split(|c| c != '`').map(str::len);
                let fence = "`".repeat(runs.max().unwrap_or(0).max(2) + 1);
                let body = escape_code(body);
                format!(
                    "{fence}{}\n{body}\n{fence}\n\n",
                    escape_code(lang.as_deref().unwrap_or(""))
                )
            }
            Block::BlockQuote { md } => format!("> {}\n\n", text_of(md)),
            Block::Hr => "---\n\n".into(),
        };
        let with_marks = match (&mb.source, &mb.block) {
            (Source::User, _) => rendered,
            (Source::AiGrey { transcript_ts_sec }, Block::Heading { level, text }) => {
                format!(
                    "{} <span data-ai-grey data-ts=\"{transcript_ts_sec}\">{}</span>\n\n",
                    "#".repeat(*level as usize),
                    html_escape::encode_safe(&strip_markers(text))
                )
            }
            (Source::AiGrey { transcript_ts_sec }, _) => {
                wrap_ai(&rendered, *transcript_ts_sec, &mb.user_runs)
            }
        };
        out.push_str(&with_marks);
    }
    out
}

/// Escapes the user's own line, or the sanitizer reads `a<b` as a tag and drops all that follows.
/// Outside code an entity is already the user's source for that character, and a wire-format span is markup, so both stay.
fn escape_line(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    for (ev, code) in Parser::new(md).into_offset_iter() {
        if matches!(ev, Event::Code(_)) {
            escape_text(&md[pos..code.start], &mut out);
            out.push_str(&escape_code(&md[code.clone()]));
            pos = code.end;
        }
    }
    escape_text(&md[pos..], &mut out);
    out
}

fn escape_text(md: &str, out: &mut String) {
    for (i, c) in md.char_indices() {
        let markup = || {
            [
                "<span data-ai-grey",
                "<span data-transcript-link",
                "</span>",
            ]
            .iter()
            .any(|t| md[i..].starts_with(t))
        };
        if c == '<' && !markup() {
            out.push_str("&lt;");
        } else {
            out.push(c);
        }
    }
}

/// Markdown shows an entity in code as typed, so the page decodes these again (`web/src/editor/html.ts`).
fn escape_code(code: &str) -> String {
    code.replace('&', "&amp;").replace('<', "&lt;")
}

/// A merged document for a reader other than the page: its code reads as typed.
pub fn code_as_typed(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    for (ev, code) in Parser::new(md).into_offset_iter() {
        if matches!(ev, Event::Code(_) | Event::Start(Tag::CodeBlock(_))) {
            out.push_str(&md[pos..code.start]);
            out.push_str(&decode_code(&md[code.clone()]));
            pos = code.end;
        }
    }
    out + &md[pos..]
}

fn decode_code(code: &str) -> String {
    code.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// A typed table's rows come back together, since the merge parts them with blank lines.
/// An entity whose character would turn into markup stays escaped, with a backslash, so the rendered text is unchanged.
pub fn plain_markdown(md: &str) -> String {
    let md = join_table_rows(&strip_markers(md));
    let mut out = String::with_capacity(md.len());
    let mut pos = 0;
    for (ev, code) in Parser::new(&md).into_offset_iter() {
        if matches!(ev, Event::Code(_) | Event::Start(Tag::CodeBlock(_))) {
            decode_text(&md[pos..code.start], &mut out);
            out.push_str(&decode_code(&md[code.clone()]));
            pos = code.end;
        }
    }
    decode_text(&md[pos..], &mut out);
    out
}

fn decode_text(md: &str, out: &mut String) {
    let mut rest = md;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some((entity, after)) = ["&amp;", "&lt;", "&gt;", "&nbsp;"]
            .into_iter()
            .find_map(|e| rest.strip_prefix(e).map(|after| (e, after)))
        else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        // Granola's summaries arrive with `\&`, so the sanitizer's `&amp;` after it reads "&amp;" once rendered.
        let backslashes = out.len() - out.trim_end_matches('\\').len();
        if backslashes % 2 == 1 {
            out.pop();
        }
        let line = &out[out.rfind('\n').map_or(0, |n| n + 1)..];
        match entity {
            "&amp;" if starts_entity(after) => out.push_str("\\&"),
            "&amp;" => out.push('&'),
            "&lt;" if after.starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) => {
                out.push_str("\\<")
            }
            "&lt;" => out.push('<'),
            "&gt;" if starts_block(line) => out.push_str("\\>"),
            "&gt;" => out.push('>'),
            _ => out.push('\u{a0}'),
        }
        rest = after;
    }
    out.push_str(rest);
}

fn starts_entity(s: &str) -> bool {
    let name = s.strip_prefix('#').unwrap_or(s);
    let len = name.len()
        - name
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric())
            .len();
    len > 0 && name[len..].starts_with(';')
}

fn starts_block(line: &str) -> bool {
    line.split_whitespace().all(|t| {
        matches!(t, "-" | "*" | "+" | ">")
            || t.strip_suffix(['.', ')'])
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn join_table_rows(md: &str) -> String {
    let code: Vec<_> = Parser::new(md)
        .into_offset_iter()
        .filter(|(ev, _)| matches!(ev, Event::Start(Tag::CodeBlock(_))))
        .map(|(_, range)| range)
        .collect();
    let mut at = 0;
    let lines: Vec<(usize, &str)> = md
        .split_inclusive('\n')
        .map(|l| {
            at += l.len();
            (at - l.len(), l)
        })
        .collect();
    let text = |i: usize| lines.get(i).map_or("", |(_, l)| l.trim());
    let row = |l: &str| l.len() > 1 && l.starts_with('|') && l.ends_with('|');
    let divider = |l: &str| row(l) && l.contains('-') && l.chars().all(|c| "|-: ".contains(c));
    let header =
        |i: usize| divider(text(i + 1)) || (text(i + 1).is_empty() && divider(text(i + 2)));
    let mut out = String::with_capacity(md.len());
    let mut in_table = false;
    for (i, &(start, line)) in lines.iter().enumerate() {
        if code.iter().any(|r| r.contains(&start)) {
            in_table = false;
        } else if text(i).is_empty() {
            if in_table && row(text(i + 1)) && !header(i + 1) {
                continue;
            }
            in_table = false;
        } else if !row(text(i)) {
            in_table = false;
        } else if !in_table {
            in_table = header(i);
        }
        out.push_str(line);
    }
    out
}

fn wrap_ai(rendered: &str, ts: u64, user_runs: &[(usize, usize)]) -> String {
    let mins = ts / 60;
    let secs = ts % 60;
    let stamp = format!("{:02}:{:02}", mins, secs);
    let trim = rendered.trim_end_matches('\n');
    let suffix_node = format!(r#"<span data-transcript-link data-ts="{ts}">↳ {stamp}</span>"#);
    // Keep a nested item's indent outside the span.
    let indent_len = trim.len() - trim.trim_start().len();
    let (indent, body) = trim.split_at(indent_len);
    // Weaker models echo the prompt's span markers literally. Strip them before escaping,
    // or they come out HTML-escaped and double-wrapped. A hallucinated `<script>` survives
    // stripping and is escaped below. Stripping after the list marker is split off strips
    // exactly the text `diff` stripped, so `user_runs` offsets line up.
    if let Some(inner) = body.strip_prefix("- ") {
        let inner = strip_markers(inner);
        // `inner` is untrusted LLM output, so escape it. The wrapper span is ours and stays raw.
        if user_runs.is_empty() {
            let safe_inner = html_escape::encode_safe(&inner);
            format!(
                "{indent}- <span data-ai-grey data-ts=\"{ts}\">{safe_inner} {suffix_node}</span>\n"
            )
        } else {
            format!("{indent}- {} {suffix_node}\n", paint(&inner, ts, user_runs))
        }
    } else {
        let trim = strip_markers(trim);
        if user_runs.is_empty() {
            let safe_trim = html_escape::encode_safe(&trim);
            format!("<span data-ai-grey data-ts=\"{ts}\">{safe_trim} {suffix_node}</span>\n\n")
        } else {
            format!("{} {suffix_node}\n\n", paint(&trim, ts, user_runs))
        }
    }
}

/// Escapes `inner` and wraps everything outside `user_runs` in ai-grey spans, leaving the user's words bare.
/// Runs are byte offsets from `diff` on the same marker-stripped text.
/// Runs out of range or off a char boundary are skipped.
fn paint(inner: &str, ts: u64, user_runs: &[(usize, usize)]) -> String {
    let grey = |s: &str| {
        if s.is_empty() {
            String::new()
        } else {
            format!(
                "<span data-ai-grey data-ts=\"{ts}\">{}</span>",
                html_escape::encode_safe(s)
            )
        }
    };
    let mut out = String::new();
    let mut pos = 0;
    for &(a, b) in user_runs {
        if a < pos || b <= a || b > inner.len() {
            continue;
        }
        if !inner.is_char_boundary(a) || !inner.is_char_boundary(b) {
            continue;
        }
        out.push_str(&grey(&inner[pos..a]));
        out.push_str(&escape_line(&inner[a..b]));
        pos = b;
    }
    out.push_str(&grey(&inner[pos..]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::Block;
    use crate::MergedBlock;

    fn ai(block: Block) -> MergedBlock {
        MergedBlock {
            block,
            source: Source::AiGrey {
                transcript_ts_sec: 24,
            },
            user_runs: Vec::new(),
        }
    }

    #[test]
    fn woven_user_words_render_bare_between_grey_spans() {
        let mut mb = ai(Block::ListItem {
            md: "Rollout: 25% on Monday the 5th, then 50% the following week".into(),
            depth: 1,
        });
        mb.user_runs = vec![(9, 22)];
        let md = to_markdown(&MergedDoc { blocks: vec![mb] });
        assert_eq!(
            md,
            "  - <span data-ai-grey data-ts=\"24\">Rollout: </span>25% on Monday\
             <span data-ai-grey data-ts=\"24\"> the 5th, then 50% the following week</span> \
             <span data-transcript-link data-ts=\"24\">↳ 00:24</span>\n"
        );
    }

    #[test]
    fn code_leaves_the_merge_escaped_and_an_export_as_typed() {
        let typed = "- run `x<y && z` & `&lt;`\n\n```sh\nif (a<b) go\n```\n\n";
        let blocks = crate::ast::parse_source(typed);
        let doc = MergedDoc {
            blocks: blocks
                .into_iter()
                .map(|block| MergedBlock {
                    block,
                    source: Source::User,
                    user_runs: Vec::new(),
                })
                .collect(),
        };
        let stored = to_markdown(&doc);
        assert!(!stored.contains('<'), "got: {stored}");
        assert_eq!(code_as_typed(&stored), typed);
    }

    #[test]
    fn a_paragraph_after_a_list_does_not_lazy_continue_the_bullet() {
        let doc = MergedDoc {
            blocks: vec![
                ai(Block::ListItem {
                    md: "from the transcript".into(),
                    depth: 0,
                }),
                MergedBlock {
                    block: Block::Paragraph {
                        md: "my own line".into(),
                    },
                    source: Source::User,
                    user_runs: Vec::new(),
                },
            ],
        };
        let md = to_markdown(&doc);
        assert!(
            md.contains("</span>\n\nmy own line"),
            "blank line must close the list, got:\n{md}"
        );
    }

    #[test]
    fn ai_headings_are_marked_grey_without_a_deep_link() {
        let doc = MergedDoc {
            blocks: vec![
                ai(Block::Heading {
                    level: 1,
                    text: "Team <b>updates</b>".into(),
                }),
                ai(Block::Heading {
                    level: 3,
                    text: "Launch".into(),
                }),
                MergedBlock {
                    block: Block::Heading {
                        level: 2,
                        text: "Mine".into(),
                    },
                    source: Source::User,
                    user_runs: Vec::new(),
                },
            ],
        };
        let md = to_markdown(&doc);
        assert_eq!(
            md,
            "# <span data-ai-grey data-ts=\"24\">Team &lt;b&gt;updates&lt;&#x2F;b&gt;</span>\n\n\
             ### <span data-ai-grey data-ts=\"24\">Launch</span>\n\n\
             ## Mine\n\n"
        );
    }

    #[test]
    fn plain_markdown_drops_markers_and_reads_as_typed() {
        let stored = "## <span data-ai-grey=\"\" data-ts=\"0\">Decisions</span>\n\n\
            - <span data-ai-grey=\"\" data-ts=\"90\">Roll out to 25% <span data-transcript-link=\"\" data-ts=\"90\">↳ 01:30</span></span>\n\
            \x20 - <span data-ai-grey=\"\" data-ts=\"21\">R&amp;D error rate &lt;1% <span data-transcript-link=\"\" data-ts=\"21\">↳ 00:21</span></span>\n\
            - Ship the **beta** to [the list](https://example.com/?a=1&amp;b=2)\n\n\
            | Owner | Task |\n\n|---|---|\n\n| Sam | Landing |\n\n\
            ```sh\ncurl \"a?x=1&amp;y=2\" | jq '.n &lt; 3'\n\n| not | a row |\n\n| still | code |\n```\n";
        assert_eq!(
            plain_markdown(stored),
            "## Decisions\n\n\
             - Roll out to 25%\n\
             \x20 - R&D error rate <1%\n\
             - Ship the **beta** to [the list](https://example.com/?a=1&b=2)\n\n\
             | Owner | Task |\n|---|---|\n| Sam | Landing |\n\n\
             ```sh\ncurl \"a?x=1&y=2\" | jq '.n < 3'\n\n| not | a row |\n\n| still | code |\n```\n"
        );
    }

    #[test]
    fn plain_markdown_keeps_an_entity_escaped_where_its_character_would_be_markup() {
        assert_eq!(plain_markdown("a &lt;b&gt; tag"), "a \\<b> tag");
        assert_eq!(plain_markdown("&amp;lt; stays text"), "\\&lt; stays text");
        assert_eq!(plain_markdown("&gt; not a quote"), "\\> not a quote");
        assert_eq!(plain_markdown("- &gt; not a quote"), "- \\> not a quote");
        assert_eq!(plain_markdown("a &gt; b"), "a > b");
        assert_eq!(plain_markdown("x&nbsp;y &copy;"), "x\u{a0}y &copy;");
    }

    #[test]
    fn plain_markdown_reads_an_escaped_ampersand_once() {
        assert_eq!(
            plain_markdown("### Risks \\&amp; Next Steps, \\&lt;80%"),
            "### Risks & Next Steps, <80%"
        );
        assert_eq!(plain_markdown("a \\\\&amp; b"), "a \\\\& b");
    }

    #[test]
    fn plain_markdown_keeps_two_tables_apart() {
        let md = "| a |\n\n|---|\n\n| 1 |\n\n| b |\n\n|---|\n\n| 2 |\n";
        assert_eq!(
            plain_markdown(md),
            "| a |\n|---|\n| 1 |\n\n| b |\n|---|\n| 2 |\n"
        );
    }

    #[test]
    fn plain_markdown_reads_indented_code_as_typed() {
        assert_eq!(
            plain_markdown("text\n\n    a &amp;lt; b\n"),
            "text\n\n    a &lt; b\n"
        );
    }

    #[test]
    fn plain_markdown_leaves_lines_that_only_look_like_a_table() {
        let md = "| one |\n\n| two |\n";
        assert_eq!(plain_markdown(md), md);
    }
}
