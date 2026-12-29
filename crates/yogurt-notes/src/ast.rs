//! Block-level markdown AST for diff/merge.
//! Inline content stays as reconstructed markdown source because the merge happens at block granularity.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, text: String },
    Paragraph { md: String },
    ListItem { md: String, depth: u8 },
    CodeBlock { lang: Option<String>, body: String },
    BlockQuote { md: String },
    Hr,
}

/// Decides whether two blocks are the same across user_md and enriched_md.
/// It ignores case, punctuation, heading level and our wire-format spans, which the model may change on a user line.
/// `ListItem` keys ignore depth because models flatten nested lists, and `diff::merge` then keeps the user's depth.
pub fn block_key(b: &Block) -> String {
    // One key for every line shape, because models re-emit a bare line as a bullet, unquote a quote, and so on.
    // Otherwise the model's copy is tagged AiGrey and the user's original is placed again, duplicating the sentence.
    let (kind, raw) = match b {
        Block::Heading { text, .. } => ("h", strip_markers(text)),
        Block::Paragraph { md } | Block::ListItem { md, .. } | Block::BlockQuote { md } => {
            ("t", strip_markers(md))
        }
        Block::CodeBlock { body, .. } => return format!("code:{}", body.trim()),
        Block::Hr => return "hr".into(),
    };
    let words = crate::weave::normalized(&raw);
    let text = if words.is_empty() { raw.trim() } else { &words };
    format!("{kind}:{text}")
}

/// Removes our wire-format spans in one linear scan, leaving other markup intact.
/// A `data-ai-grey` span keeps its inner text, which holds the user's bullet content.
/// A `data-transcript-link` span is dropped whole, including its `↳ HH:MM` text and the spaces on one side
/// of it (see `close_link_gaps`).
/// Stripping `</span>` globally would leave link text behind when the spans nest.
pub fn strip_markers(s: &str) -> String {
    if !s.contains("<span") && !s.contains("</span>") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && bytes[i..].starts_with(b"<span") {
            if let Some(open_end_rel) = s[i..].find('>') {
                let open_end = i + open_end_rel + 1;
                let open_tag = &s[i..open_end];
                let is_wire_format =
                    open_tag.contains("data-ai-grey") || open_tag.contains("data-transcript-link");
                if is_wire_format {
                    let is_link_span = open_tag.contains("data-transcript-link");
                    if is_link_span {
                        out.push(LINK_GAP);
                    }
                    let mut depth = 1;
                    let mut j = open_end;
                    while j < bytes.len() && depth > 0 {
                        if bytes[j] == b'<' && s[j..].starts_with("<span") {
                            depth += 1;
                            if let Some(rel) = s[j..].find('>') {
                                let nested_open = &s[j..j + rel + 1];
                                if nested_open.contains("data-transcript-link") {
                                    out.push(LINK_GAP);
                                    let mut k = j + rel + 1;
                                    let mut inner_depth = 1;
                                    while k < bytes.len() && inner_depth > 0 {
                                        if bytes[k] == b'<' && s[k..].starts_with("<span") {
                                            inner_depth += 1;
                                            if let Some(r2) = s[k..].find('>') {
                                                k += r2 + 1;
                                                continue;
                                            } else {
                                                break;
                                            }
                                        }
                                        if bytes[k] == b'<' && s[k..].starts_with("</span>") {
                                            inner_depth -= 1;
                                            k += "</span>".len();
                                            continue;
                                        }
                                        k += 1;
                                    }
                                    depth -= 1;
                                    j = k;
                                    continue;
                                }
                                j += rel + 1;
                                continue;
                            } else {
                                break;
                            }
                        }
                        if bytes[j] == b'<' && s[j..].starts_with("</span>") {
                            depth -= 1;
                            j += "</span>".len();
                            continue;
                        }
                        if !is_link_span && depth == 1 {
                            let c = char_at(s, j);
                            out.push(c);
                            j += c.len_utf8();
                        } else {
                            j += 1;
                        }
                    }
                    i = j;
                    continue;
                } else {
                    out.push_str(open_tag);
                    i = open_end;
                    continue;
                }
            }
        }
        if bytes[i] == b'<' && s[i..].starts_with("</span>") {
            i += "</span>".len();
            continue;
        }
        let c = char_at(s, i);
        out.push(c);
        i += c.len_utf8();
    }
    close_link_gaps(&out)
}

/// Where `strip_markers` removed a link, so the spaces around it can be settled once the text after it is known.
const LINK_GAP: char = '\u{0}';

/// A removed link takes the spaces on one side with it.
/// After a word and before closing punctuation, a space, or the end: the spaces before it, so `year <link>.` reads "year.".
/// At the start of a line: the spaces after it, so `- <link> Pro` keeps its list marker and reads "- Pro".
/// Between two words, `15% <link>for` keeps its space and reads "15% for".
fn close_link_gaps(s: &str) -> String {
    let mut parts = s.split(LINK_GAP);
    let mut out = String::from(parts.next().unwrap_or_default());
    for part in parts {
        let before = out.trim_end_matches(' ');
        if before.is_empty() || before.ends_with(char::is_whitespace) {
            out.push_str(part.trim_start_matches(' '));
            continue;
        }
        if part
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || ".,;:!?)".contains(c))
        {
            out.truncate(before.len());
        }
        out.push_str(part);
    }
    out
}

/// Copying `bytes[i] as char` instead turns each byte of a multi-byte char into its own Latin-1 char.
fn char_at(s: &str, i: usize) -> char {
    s[i..].chars().next().expect("i < s.len()")
}

/// Lists are flattened, each `<li>` becoming a `Block::ListItem` with a depth.
/// Inline markup is dropped, leaving the text a reader sees.
pub fn parse(md: &str) -> Vec<Block> {
    parse_blocks(md, false)
}

/// The same blocks as `parse`, one for one, with each line's inline source exactly as typed.
pub fn parse_source(md: &str) -> Vec<Block> {
    parse_blocks(md, true)
}

fn parse_blocks(md: &str, source: bool) -> Vec<Block> {
    // No extensions: they rewrite plain text, such as straight quotes to curly ones, `[ ]` to nothing,
    // and two `$140k` or `~14` in one line to a pair of delimiters.
    let parser = Parser::new_ext(md, Options::empty()).into_offset_iter();
    let mut blocks: Vec<Block> = Vec::new();
    let mut line = Line::default();
    let mut state: Option<ParseState> = None;
    let mut list_depth: u8 = 0;
    let mut quote_depth: u8 = 0;

    for (ev, range) in parser {
        match ev {
            Event::Start(Tag::Heading { level, .. }) => {
                flush_item(&mut blocks, &mut line, &mut state, md, source);
                state = Some(ParseState::Heading(heading_level_to_u8(level)));
                line = Line::default();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(ParseState::Heading(level)) = state.take() {
                    blocks.push(Block::Heading {
                        level,
                        text: line.take(md, source),
                    });
                    state = resumed_item(list_depth);
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_item(&mut blocks, &mut line, &mut state, md, source);
                let lang = match kind {
                    CodeBlockKind::Fenced(l) if !l.is_empty() => Some(l.to_string()),
                    _ => None,
                };
                state = Some(ParseState::Code(lang));
                line = Line::default();
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(ParseState::Code(lang)) = state.take() {
                    let body = line.take(md, false);
                    blocks.push(Block::CodeBlock {
                        lang,
                        body: body.trim_end_matches('\n').to_string(),
                    });
                    state = resumed_item(list_depth);
                }
            }
            Event::Start(Tag::BlockQuote(_)) => quote_depth = quote_depth.saturating_add(1),
            Event::End(TagEnd::BlockQuote(_)) => quote_depth = quote_depth.saturating_sub(1),
            // A blank line between items wraps each item's text in a paragraph, and it is still that item's text.
            Event::Start(Tag::Paragraph) if matches!(state, Some(ParseState::ListItem(_))) => {
                line.push(" ", range.start..range.start);
            }
            Event::Start(Tag::Paragraph) => {
                state = Some(ParseState::Paragraph);
                line = Line::default();
            }
            Event::End(TagEnd::Paragraph) => {
                if matches!(state, Some(ParseState::Paragraph)) {
                    state = None;
                    blocks.push(text_block(line.take(md, source), quote_depth));
                }
            }
            Event::Start(Tag::List(_)) => {
                flush_item(&mut blocks, &mut line, &mut state, md, source);
                list_depth = list_depth.saturating_add(1);
            }
            Event::End(TagEnd::List(_)) => {
                list_depth = list_depth.saturating_sub(1);
            }
            Event::Start(Tag::Item) => {
                state = Some(ParseState::ListItem(list_depth.saturating_sub(1)));
                line = Line::default();
            }
            Event::End(TagEnd::Item) => {
                flush_item(&mut blocks, &mut line, &mut state, md, source);
                if matches!(state, Some(ParseState::ListItem(_))) {
                    state = None;
                }
            }
            Event::Text(t) | Event::Code(t) | Event::Html(t) | Event::InlineHtml(t) => {
                line.push(&t, range);
            }
            // Lines typed one under another are separate notes, so each can be matched and placed on its own.
            Event::SoftBreak | Event::HardBreak if matches!(state, Some(ParseState::Paragraph)) => {
                // Bold that runs on to the next line spans both, and each line keeps only its own half.
                line.span = line.span.map(|(a, b)| (a, b.min(range.start)));
                blocks.push(text_block(line.take(md, source), quote_depth));
                let rest = &md[range.end..];
                let marker = if quote_depth > 0 {
                    rest.len() - rest.trim_start_matches([' ', '>']).len()
                } else {
                    0
                };
                line.floor = range.end + marker;
            }
            Event::SoftBreak | Event::HardBreak => line.push(" ", range),
            Event::Rule => blocks.push(Block::Hr),
            // Bold, italic and link delimiters belong to the source only.
            Event::Start(_) | Event::End(_) => line.push("", range),
            _ => {}
        }
    }
    blocks
}

/// pulldown-cmark opens a nested list, code block or heading inside an item before the item ends,
/// so the item's own text is pushed first or the inner block's reset erases it.
fn flush_item(
    blocks: &mut Vec<Block>,
    line: &mut Line,
    state: &mut Option<ParseState>,
    md: &str,
    source: bool,
) {
    if let Some(ParseState::ListItem(depth)) = *state {
        if !line.text.trim().is_empty() {
            blocks.push(Block::ListItem {
                md: line.take(md, source),
                depth,
            });
            *state = None;
        }
    }
}

fn resumed_item(list_depth: u8) -> Option<ParseState> {
    list_depth.checked_sub(1).map(ParseState::ListItem)
}

fn text_block(md: String, quote_depth: u8) -> Block {
    if quote_depth > 0 {
        Block::BlockQuote { md }
    } else {
        Block::Paragraph { md }
    }
}

#[derive(Default)]
struct Line {
    text: String,
    span: Option<(usize, usize)>,
    /// Where the line starts, when an earlier line of the same paragraph ends before it.
    floor: usize,
}

impl Line {
    fn push(&mut self, text: &str, range: std::ops::Range<usize>) {
        self.text.push_str(text);
        let (a, b) = self.span.unwrap_or((range.start, range.end));
        self.span = Some((a.min(range.start).max(self.floor), b.max(range.end)));
    }

    fn take(&mut self, md: &str, source: bool) -> String {
        let line = std::mem::take(self);
        match line.span {
            Some((a, b)) if source => {
                // The parser reports `\*` from the `*` on.
                let a = a - usize::from(md[..a].ends_with('\\'));
                let b = b.max(a);
                let parts: Vec<&str> = md[a..b].lines().map(str::trim).collect();
                parts.join(" ").trim().to_string()
            }
            _ => line.text.trim_start().to_string(),
        }
    }
}

enum ParseState {
    Heading(u8),
    Paragraph,
    ListItem(u8),
    Code(Option<String>),
}

fn heading_level_to_u8(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_text_between_two_dollar_amounts_or_tildes() {
        for line in [
            "Designer band: $140,000–$160,000",
            "Two years ~$162k vs. Corvessa ~$167k",
            "~14 hires, then ~20 more",
        ] {
            assert_eq!(
                parse(&format!("- {line}")),
                vec![Block::ListItem {
                    md: line.into(),
                    depth: 0
                }]
            );
        }
    }

    /// Non-ASCII text must survive as whole chars, never `byte as char`.
    #[test]
    fn strip_markers_preserves_non_ascii() {
        let input = "- Today is the user\u{2019}s last day <span data-ai-grey data-ts=\"4\">caf\u{e9} \u{2026} \u{4f1a}\u{8b70} <span data-transcript-link data-ts=\"4\">\u{21b3} 00:04</span></span> done";
        let stripped = strip_markers(input);
        assert_eq!(
            stripped,
            "- Today is the user\u{2019}s last day caf\u{e9} \u{2026} \u{4f1a}\u{8b70} done"
        );
    }

    #[test]
    fn strip_markers_handles_nested_wire_format_spans() {
        let input = r#"<span data-ai-grey data-ts="120">pricing <span data-transcript-link data-ts="120">↳ 02:00</span></span>"#;
        let stripped = strip_markers(input);
        assert!(
            stripped.contains("pricing"),
            "outer ai-grey text preserved, got: {stripped:?}"
        );
        assert!(
            !stripped.contains("↳"),
            "transcript-link content must be removed, got: {stripped:?}"
        );
        assert!(
            !stripped.contains("02:00"),
            "transcript timestamp must be removed, got: {stripped:?}"
        );
        assert!(
            !stripped.contains("<span"),
            "open spans removed, got: {stripped:?}"
        );
        assert!(
            !stripped.contains("</span>"),
            "close spans removed, got: {stripped:?}"
        );
    }

    #[test]
    fn strip_markers_settles_the_spaces_around_a_removed_link() {
        let link = r#"<span data-transcript-link data-ts="3">↳ 00:03</span>"#;
        assert_eq!(
            strip_markers(&format!("$180 a year {link}.")),
            "$180 a year."
        );
        assert_eq!(
            strip_markers(&format!(
                r#"<span data-ai-grey data-ts="3">$180 a year {link}</span>."#
            )),
            "$180 a year."
        );
        assert_eq!(strip_markers(&format!("year {link} and")), "year and");
        assert_eq!(strip_markers(&format!("15% {link}for")), "15% for");
        assert_eq!(strip_markers(&format!("{link} Pro tier")), "Pro tier");
        assert_eq!(strip_markers(&format!("- {link} Pro tier")), "- Pro tier");
        assert_eq!(strip_markers(&format!("a\n  {link} b")), "a\n  b");
    }

    #[test]
    fn block_key_matches_a_paragraph_the_model_turned_into_a_bullet() {
        let user = Block::Paragraph {
            md: "Follow up with Sarah".into(),
        };
        let llm = Block::ListItem {
            md: "<span data-ai-grey data-ts=\"24\">Follow up with Sarah</span>".into(),
            depth: 0,
        };
        assert_eq!(block_key(&user), block_key(&llm));
    }

    #[test]
    fn an_item_keeps_its_text_when_a_code_block_or_heading_is_nested_in_it() {
        let item = |md: &str| Block::ListItem {
            md: md.into(),
            depth: 0,
        };
        for source in [false, true] {
            assert_eq!(
                parse_blocks("- run this:\n\n  ```sh\n  npm i\n  ```\n- next\n", source),
                vec![
                    item("run this:"),
                    Block::CodeBlock {
                        lang: Some("sh".into()),
                        body: "npm i".into()
                    },
                    item("next"),
                ]
            );
            assert_eq!(
                parse_blocks("- foo\n  # bar\n", source),
                vec![
                    item("foo"),
                    Block::Heading {
                        level: 1,
                        text: "bar".into()
                    }
                ]
            );
        }
    }

    #[test]
    fn an_item_keeps_the_text_after_a_nested_block() {
        for md in [
            "- alpha\n  ```\n  code\n  ```\n  tail\n- next",
            "- alpha\n  # code\n  tail\n- next",
        ] {
            let texts: Vec<String> = parse_source(md).iter().map(block_key).collect();
            assert!(texts.contains(&"t:tail".into()), "got: {texts:?}");
            assert_eq!(texts.len(), 4, "got: {texts:?}");
        }
    }

    #[test]
    fn bold_across_two_lines_gives_each_line_its_own_half() {
        let lines: Vec<Block> = ["**foo", "bar** baz"]
            .map(|md| Block::Paragraph { md: md.into() })
            .into();
        assert_eq!(parse_source("**foo\nbar** baz\n"), lines);
        let quoted: Vec<Block> = ["**foo", "bar** baz"]
            .map(|md| Block::BlockQuote { md: md.into() })
            .into();
        assert_eq!(parse_source("> **foo\n> bar** baz\n"), quoted);
    }

    #[test]
    fn parse_preserves_parent_item_with_nested_children() {
        let md = "- pricing\n  - tiered\n  - discount\n";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 3, "expected 3 ListItems, got: {blocks:?}");
        let texts: Vec<_> = blocks
            .iter()
            .filter_map(|b| match b {
                Block::ListItem { md, .. } => Some(md.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["pricing", "tiered", "discount"]);
    }
}
