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
    let lower = text.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    let lower = lower.replace("never mind", "");
    if starts_with_no(&lower) || CORRECTION.iter().any(|p| has_phrase(&lower, p)) {
        return Some(Salience::Correction);
    }
    if EXPLICIT.iter().any(|p| has_phrase(&lower, p)) {
        return Some(Salience::Explicit);
    }
    None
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
