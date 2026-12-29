//! Locates the user's note lines inside an AI block so the render paints just those words ink.
//! Without it, a note and the model's expansion of it show as two separate bullets.

/// Fraction of the line's words that must appear in order. The rest may only be `GLUE`.
const MIN_RATIO: f32 = 0.75;
/// Model words allowed between the line's words, however short the line.
/// Notes are shorthand: `pro tier $18?` comes back as "Pro tier: Dana proposed moving it to $18".
const MIN_GAP_WORDS: usize = 6;

/// Byte range of marker-stripped `text` carrying `line`, within a window of the line's words plus
/// as many interleaved model words, and at least `MIN_GAP_WORDS` of them.
/// The range spans first to last matched word, so interleaved model words are painted ink too.
pub fn find_user_line(text: &str, line: &str) -> Option<(usize, usize)> {
    let want: Vec<String> = words(line).into_iter().map(|(_, _, w)| w).collect();
    if want.is_empty() {
        return None;
    }
    let have = words(text);
    let max_span = want.len() + (want.len() + 1).max(MIN_GAP_WORDS);
    // (matched, start_idx, end_idx)
    let mut best: Option<(usize, usize, usize)> = None;
    'start: for (i, tok) in have.iter().enumerate() {
        if !same_word(&tok.2, &want[0]) {
            continue;
        }
        let limit = (i + max_span).min(have.len());
        // A "not" the user never wrote, right before the line or inside it, reverses what they said.
        if i > 0 && is_negation(&have[i - 1].2) {
            continue;
        }
        let mut matched = 1;
        let mut last = i;
        let mut j = i + 1;
        for w in &want[1..] {
            if let Some(k) = (j..limit).find(|&k| same_word(&have[k].2, w)) {
                if have[j..k].iter().any(|h| is_negation(&h.2)) {
                    continue 'start;
                }
                matched += 1;
                last = k;
                j = k + 1;
            } else if !is_glue(w) {
                continue 'start;
            }
        }
        let better = match best {
            None => true,
            Some((m, s, e)) => matched > m || (matched == m && last - i < e - s),
        };
        if better {
            best = Some((matched, i, last));
        }
    }
    let (matched, s, e) = best?;
    if (matched as f32) < (want.len() as f32) * MIN_RATIO {
        return None;
    }
    Some((have[s].0, have[e].1))
}

fn is_negation(word: &str) -> bool {
    word.ends_with("n't")
        || matches!(
            word,
            "no" | "not"
                | "never"
                | "without"
                | "cannot"
                | "cant"
                | "dont"
                | "wont"
                | "isnt"
                | "didnt"
        )
}

/// Equal, or a long word one typo apart (`recuiter` and `recruiter`). A plural is a different word.
fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() < 6 || long.len() - short.len() > 1 {
        return false;
    }
    if short.iter().chain(&long).any(|c| !c.is_alphabetic()) {
        return false;
    }
    let head = short.iter().zip(&long).take_while(|(x, y)| x == y).count();
    if head == short.len() {
        return long[head] != 's';
    }
    let skip = usize::from(long.len() == short.len());
    short[head + skip..] == long[head + 1..]
}

/// Words a model puts in for the user's `+`, `=`, `->` and `&`, or to make shorthand a sentence.
const GLUE: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "by", "for", "from", "in", "is", "of", "on", "the", "to",
    "with",
];

fn is_glue(word: &str) -> bool {
    GLUE.contains(&word)
}

/// Puts the user's own line back over `text[a..b]` when the model only restyled it: case, punctuation, markup, a
/// typo or glue words. Returns the range it now covers, or `None` with `text` untouched when the model wove in
/// words of its own. `plain` is the line as read, `source` as typed.
pub fn restore(
    text: &mut String,
    (mut a, mut b): (usize, usize),
    plain: &str,
    source: &str,
) -> Option<(usize, usize)> {
    let want = words(plain);
    let mut next = 0;
    for (_, _, w) in words(&text[a..b]) {
        // Past any glue of the user's that the model left out.
        let glue = want[next..].iter().take_while(|x| is_glue(&x.2)).count();
        if let Some(k) =
            (next..want.len().min(next + glue + 1)).find(|&k| same_word(&w, &want[k].2))
        {
            next = k + 1;
        } else if !is_glue(&w) {
            return None;
        }
    }
    if !want[next..].iter().all(|x| is_glue(&x.2)) {
        return None;
    }
    // The match runs from word to word, so take in the edge punctuation the model kept.
    let lead = &plain[..want.first()?.0];
    let trail = &plain[want.last()?.1..];
    while let Some(c) = text[..a].chars().next_back().filter(|c| lead.contains(*c)) {
        a -= c.len_utf8();
    }
    let word_end = b;
    while let Some(c) = text[b..].chars().next().filter(|c| trail.contains(*c)) {
        b += c.len_utf8();
    }
    // Spaces inside the user's punctuation match too, so give the ones around the line back.
    a += text[a..b].len() - text[a..b].trim_start().len();
    b -= text[a..b].len() - text[a..b].trim_end().len();
    let mut line = source;
    // The model carried on past the user's full stop.
    if b == word_end && b < text.len() && trail.chars().all(|c| ".,;:".contains(c)) {
        line = source.strip_suffix(trail).unwrap_or(source);
    }
    text.replace_range(a..b, line);
    Some((a, a + line.len()))
}

/// `s` as its bare lowercase words, so two lines that differ only in case or punctuation compare equal.
pub fn normalized(s: &str) -> String {
    let words: Vec<String> = words(s).into_iter().map(|(_, _, w)| w).collect();
    words.join(" ")
}

pub fn merge_ranges(mut runs: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    runs.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(runs.len());
    for (a, b) in runs {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Words with byte spans, lowercased with edge punctuation trimmed.
fn words(s: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        // `$18` is in `$18/month`, and `14` in a `14\u{2013}16` range.
        if c.is_whitespace() || matches!(c, '/' | '\u{2013}' | '\u{2014}') {
            if let Some(st) = start.take() {
                push_word(s, st, i, &mut out);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        push_word(s, st, s.len(), &mut out);
    }
    out
}

fn push_word(s: &str, st: usize, end: usize, out: &mut Vec<(usize, usize, String)>) {
    let raw = &s[st..end];
    let keep = |c: char| c.is_alphanumeric() || c == '%' || c == '$';
    let lead = raw.len() - raw.trim_start_matches(|c| !keep(c)).len();
    let trail = raw.len() - raw.trim_end_matches(|c| !keep(c)).len();
    if lead + trail >= raw.len() {
        return;
    }
    let (a, b) = (st + lead, end - trail);
    let word = s[a..b].to_lowercase().replace('\u{2019}', "'");
    out.push((a, b, word));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_words_inside_a_longer_bullet() {
        let t = "Rollout: 25% on Monday the 5th, then 50% the following week";
        let r = find_user_line(t, "25% on monday").unwrap();
        assert_eq!(&t[r.0..r.1], "25% on Monday");
    }

    #[test]
    fn interleaved_model_words_are_swallowed_into_the_run() {
        let t =
            "Dan: ask Jordan today for updated cost numbers (Finance wants a per-user estimate)";
        let r = find_user_line(t, "ask jordan for cost numbers").unwrap();
        assert_eq!(&t[r.0..r.1], "ask Jordan today for updated cost numbers");
    }

    #[test]
    fn shorthand_note_matches_across_a_model_clause() {
        let t = "Pro tier: Dana proposed moving it to $18 a month and $180 a year.";
        let r = find_user_line(t, "pro tier $18?").unwrap();
        assert_eq!(&t[r.0..r.1], "Pro tier: Dana proposed moving it to $18");
    }

    #[test]
    fn a_short_note_does_not_reach_across_a_whole_sentence() {
        assert_eq!(
            find_user_line(
                "We will ship the new pricing page once legal signs it",
                "ship it"
            ),
            None
        );
    }

    #[test]
    fn too_few_words_matched_is_no_match() {
        assert_eq!(
            find_user_line(
                "Sam: ping Priya about the language eval",
                "ask jordan for cost numbers"
            ),
            None
        );
    }

    #[test]
    fn one_word_note_matches_as_a_whole_word() {
        let t = "Base salary: 247k";
        let r = find_user_line(t, "247k").unwrap();
        assert_eq!(&t[r.0..r.1], "247k");
        assert_eq!(
            find_user_line("kill switch before Monday", "switch"),
            Some((5, 11))
        );
        assert_eq!(find_user_line("flip the switches", "switch"), None);
    }

    #[test]
    fn a_changed_number_or_a_dropped_not_is_no_match() {
        let line = "team plan goes to $15 for 900 accounts";
        let t = "Team plan goes to $15 for 850 accounts";
        assert_eq!(find_user_line(t, line), None);
        let t = "We are ready to ship in june";
        assert_eq!(find_user_line(t, "we are not ready to ship in june"), None);
        assert_eq!(
            find_user_line("We ship this Friday", "we cannot ship this friday"),
            None
        );
        assert_eq!(
            find_user_line("We can ship this Friday", "we cant ship this friday"),
            None
        );
    }

    #[test]
    fn a_not_the_user_never_wrote_is_no_match() {
        let line = "ship pricing on monday";
        for t in [
            "Ship pricing not on Monday",
            "Don\u{2019}t ship pricing on Monday",
        ] {
            assert_eq!(find_user_line(t, line), None);
        }
        // Past the end of the line it belongs to something else.
        assert!(find_user_line("Ship pricing on Monday, not the SDK", line).is_some());
    }

    #[test]
    fn a_dropped_word_is_no_match_but_a_dropped_article_is() {
        let t = "Call Bob about pricing";
        assert_eq!(find_user_line(t, "call bob about urgent pricing"), None);
        assert!(find_user_line(t, "call bob about the pricing").is_some());
    }

    #[test]
    fn a_typo_still_matches_but_a_plural_does_not() {
        let t = "Recruiter capacity: 81 hires";
        let r = find_user_line(t, "recuiter capcity").unwrap();
        assert_eq!(&t[r.0..r.1], "Recruiter capacity");
        assert_eq!(find_user_line("Two regions are down", "region"), None);
    }

    fn restored(text: &str, line: &str) -> Option<String> {
        let mut t = text.to_string();
        let r = find_user_line(&t, line)?;
        restore(&mut t, r, line, line)?;
        Some(t)
    }

    #[test]
    fn a_restyled_line_gets_the_users_own_text_back() {
        for (text, line, want) in [
            (
                "Recruiter capacity: 81 hires",
                "recuiter capcity??",
                "recuiter capcity??: 81 hires",
            ),
            (
                "Recruiter capacity? 81 hires",
                "recruiter capacity??",
                "recruiter capacity?? 81 hires",
            ),
            (
                "Q3: offline sync and push, checkout as stretch",
                "Q3: offline sync + push, checkout = stretch",
                "Q3: offline sync + push, checkout = stretch",
            ),
            (
                "Pilot first, then everyone else: April 5",
                "pilot first then everyone else.",
                "pilot first then everyone else: April 5",
            ),
            (
                "Pro tier \u{2192} $18/month, proposed by Dana",
                "pro tier \u{2192} $18",
                "pro tier \u{2192} $18/month, proposed by Dana",
            ),
            (
                "Call Bob about pricing by Friday",
                "call bob about the pricing",
                "call bob about the pricing by Friday",
            ),
            (
                "Me: [ ] Send the deck by Friday",
                "[ ] send the deck",
                "Me: [ ] send the deck by Friday",
            ),
        ] {
            assert_eq!(restored(text, line).as_deref(), Some(want));
        }
        assert_eq!(
            restored(
                "Ask Jordan today for cost numbers",
                "ask jordan for cost numbers"
            ),
            None
        );
    }

    #[test]
    fn merge_ranges_collapses_overlaps() {
        assert_eq!(
            merge_ranges(vec![(10, 20), (0, 5), (15, 30)]),
            vec![(0, 5), (10, 30)]
        );
    }
}
