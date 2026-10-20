//! The capture gate (A2 of the active-memory plan): which turns are worth
//! encoding. Deterministic and offline: a phrase the user chose (an explicit
//! instruction to keep something, or a correction of the assistant), never a
//! model's judgement. A turn that matches nothing is not stored; the store
//! is for what the user said should last, not a transcript.

/// Why a turn passed the gate. The name is recorded as a `salience:<name>`
/// tag, so `review` and `search --tag` can tell the two apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Salience {
    /// The user asked for something to last: "remember", "always", "from
    /// now on", "I prefer", …
    Explicit,
    /// The user corrected the assistant: "that's wrong", "no, …", "not what
    /// I asked", …
    Correction,
}

impl Salience {
    pub fn name(self) -> &'static str {
        match self {
            Salience::Explicit => "explicit",
            Salience::Correction => "correction",
        }
    }
}

/// Phrases that ask for something to last. Matched on word boundaries in
/// the lowercased prompt.
const EXPLICIT: &[&str] = &[
    "remember",
    "always",
    "never",
    "from now on",
    "going forward",
    "keep in mind",
    "make a note",
    "note that",
    "don't ever",
    "do not ever",
    "i prefer",
    "we prefer",
    "my preference",
    "the convention is",
    "our convention",
    "by default use",
    "default to",
];

/// Phrases that correct the assistant. Matched like [`EXPLICIT`]; a prompt
/// that *starts* with "no" (then a comma, period or dash) also counts.
const CORRECTION: &[&str] = &[
    "that's wrong",
    "that is wrong",
    "that's not right",
    "that is not right",
    "not what i asked",
    "not what i meant",
    "not what i wanted",
    "you misunderstood",
    "you got it wrong",
    "i told you",
    "i said",
    "wrong again",
    "stop doing",
    "don't do that",
    "do not do that",
];

/// Shortest prompt that can carry a durable fact ("always use pnpm" is 15).
const MIN_CHARS: usize = 12;

/// Assess one user turn. `None` for a trivial or unremarkable turn.
pub fn assess(prompt: &str) -> Option<Salience> {
    let text = prompt.trim();
    if text.chars().count() < MIN_CHARS || text.starts_with('/') {
        return None;
    }
    // Typographic apostrophes (macOS and phone keyboards) match the ASCII
    // phrases; "never mind" is a dismissal, not a rule.
    let lower = normalised(text);
    if starts_with_no(&lower) || CORRECTION.iter().any(|p| has_phrase(&lower, p)) {
        return Some(Salience::Correction);
    }
    if EXPLICIT.iter().any(|p| has_phrase(&lower, p)) {
        return Some(Salience::Explicit);
    }
    None
}

/// `text` lowercased the way the phrases are matched.
fn normalised(text: &str) -> String {
    let lower = text.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    lower.replace("never mind", "")
}

/// Words a sentence can hold beside its phrase and still say nothing
/// ("please remember this", "keep in mind:").
const POINTERS: &[&str] = &[
    "please",
    "this",
    "that",
    "it",
    "the",
    "following",
    "also",
    "and",
    "so",
    "ok",
    "okay",
];

/// The sentences of an explicit turn that carry one of its phrases, joined
/// by a space (#415): the rest of the turn ("just reply OK") was an order
/// for that turn, and stored whole it steered a later one. A kept sentence
/// that only points ahead ("remember this.", "keep in mind:") keeps the
/// sentence after it too. A turn with no phrase in any sentence is
/// returned whole.
pub fn salient_text(text: &str) -> String {
    let sentences = sentences(text);
    let mut kept: Vec<&str> = Vec::new();
    let mut take_next = false;
    for sentence in &sentences {
        let lower = normalised(sentence);
        let carried: Vec<&str> = EXPLICIT
            .iter()
            .chain(CORRECTION)
            .copied()
            .filter(|p| has_phrase(&lower, p))
            .collect();
        if carried.is_empty() && !take_next {
            continue;
        }
        kept.push(sentence);
        take_next = !carried.is_empty() && points_ahead(&lower, &carried);
    }
    if kept.is_empty() {
        return text.to_string();
    }
    kept.join(" ")
}

/// `lower` says nothing once its phrases and [`POINTERS`] are taken out.
fn points_ahead(lower: &str, phrases: &[&str]) -> bool {
    let mut rest = lower.to_string();
    for p in phrases {
        rest = rest.replace(p, " ");
    }
    rest.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .all(|w| POINTERS.contains(&w))
}

/// `text` cut into trimmed sentences: at a newline, or after `.`, `!` or
/// `?` followed by whitespace. A `.` inside a token (`db.key`, `v1.2`) or
/// ending an abbreviation (`e.g.`, a single letter) does not end one.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next_blank = chars.peek().is_none_or(|(_, n)| n.is_whitespace());
        let end = match c {
            '\n' => Some(i),
            '!' | '?' if next_blank => Some(i + 1),
            '.' if next_blank && !abbreviation(&text[start..i]) => Some(i + 1),
            _ => None,
        };
        if let Some(end) = end {
            out.push(text[start..end].trim());
            start = end;
        }
    }
    out.push(text[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// The word `before` ends with is an abbreviation when it holds a `.`
/// (`e.g`, `i.e`) or is one letter.
fn abbreviation(before: &str) -> bool {
    let word = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default();
    word.contains('.') || word.chars().count() == 1
}

fn starts_with_no(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("no") else {
        return false;
    };
    matches!(rest.chars().next(), Some(',' | '.' | '!' | '-' | '—'))
}

/// `phrase` occurs in `text` with no letter or digit glued to either end,
/// so "never" matches "never push" but not "nevertheless".
pub(crate) fn has_phrase(text: &str, phrase: &str) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(phrase) {
        let start = from + i;
        let end = start + phrase.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        let glued = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
        if !glued(before) && !glued(after) {
            return true;
        }
        from = start + phrase.chars().next().map_or(1, char::len_utf8);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_phrases_pass() {
        for p in [
            "Always use pnpm in this repo",
            "remember that the gate needs env -u ANAMN_HARNESS",
            "From now on, squash-merge every PR",
            "I prefer tabs over spaces for Go files",
            "never push to main directly",
        ] {
            assert_eq!(assess(p), Some(Salience::Explicit), "{p}");
        }
    }

    #[test]
    fn corrections_pass_and_win_over_explicit() {
        for p in [
            "No, use the worktree instead of the main checkout",
            "that's wrong — the key lives in db.key",
            "Not what I asked, I wanted the CLI",
            "I said never touch the real store",
            "That\u{2019}s wrong, the gate needs env -u",
        ] {
            assert_eq!(assess(p), Some(Salience::Correction), "{p}");
        }
    }

    #[test]
    fn only_the_sentences_that_ask_to_keep_something_are_kept() {
        for (turn, kept) in [
            (
                "Remember: release notes use British English. Just reply OK.",
                "Remember: release notes use British English.",
            ),
            (
                "Fix the flaky test first. From now on, run the gate before every push! Thanks",
                "From now on, run the gate before every push!",
            ),
            (
                "Look at the logs.\nAlways keep db.key at 0600 and v1.2 configs as they are.\nThen continue.",
                "Always keep db.key at 0600 and v1.2 configs as they are.",
            ),
            (
                "Ship it. I prefer squash merges, e.g. for docs. Never push to main? Done",
                "I prefer squash merges, e.g. for docs. Never push to main?",
            ),
            (
                "Always use pnpm in this repo",
                "Always use pnpm in this repo",
            ),
        ] {
            assert_eq!(salient_text(turn), kept, "{turn}");
        }
    }

    #[test]
    fn a_sentence_that_only_points_ahead_keeps_the_next_one() {
        for (turn, kept) in [
            (
                "Please remember this. The gate needs env -u ANAMN_HARNESS. Now run it.",
                "Please remember this. The gate needs env -u ANAMN_HARNESS.",
            ),
            (
                "Keep in mind:\nstaging is called heronstage\nand deploy after lunch",
                "Keep in mind: staging is called heronstage",
            ),
        ] {
            assert_eq!(salient_text(turn), kept, "{turn}");
        }
    }

    #[test]
    fn a_turn_with_no_phrase_is_left_whole() {
        let turn = "run the tests and fix what fails";
        assert_eq!(salient_text(turn), turn);
    }

    #[test]
    fn ordinary_and_trivial_turns_are_dropped() {
        for p in [
            "ok",
            "thanks!",
            "/compact",
            "run the tests and fix what fails",
            "nevertheless, show me the diff",
            "Nothing else for now, continue",
            "notes from the meeting are attached",
            "never mind, show me the diff",
        ] {
            assert_eq!(assess(p), None, "{p}");
        }
    }
}
