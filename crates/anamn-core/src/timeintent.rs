//! Time intent in a recall prompt (J5, #344): "what did we save today",
//! "anything you remembered recently". Deterministic and offline, like the
//! capture gate in `salience.rs`: a fixed phrase list, no model.
//!
//! A prompt counts only when it both names a time (today, yesterday, last
//! session, this week, ...) and asks to be reminded (what, did, remember,
//! told, ...). "Fix the flaky test today" names a time and asks for nothing
//! from memory, so it stays a topical prompt.

use crate::salience::has_phrase;

const DAY: i64 = 86_400;

/// Phrases and the window (in days) each one asks for. When several match,
/// the widest window wins, so "today and yesterday" reads two days.
/// "Yesterday" is 2 days, not 1: the window is a rolling span back from now,
/// so one day would miss the first hours of yesterday.
const WINDOWS: &[(&str, i64)] = &[
    ("today", 1),
    ("recently", 1),
    ("recent", 1),
    ("lately", 1),
    ("just now", 1),
    ("this morning", 1),
    ("tonight", 1),
    ("earlier", 1),
    ("last session", 1),
    ("previous session", 1),
    ("last conversation", 1),
    ("last time", 1),
    ("yesterday", 2),
    ("this week", 7),
    ("last week", 7),
    ("past week", 7),
    ("past few days", 7),
    ("last few days", 7),
    ("the other day", 7),
];

/// Words that make the prompt a request to be reminded.
const ASKS: &[&str] = &[
    "what",
    "which",
    "did",
    "remember",
    "remembered",
    "recall",
    "told",
    "tell",
    "said",
    "saved",
    "save",
    "stored",
    "noted",
    "memories",
    "memory",
    "notes",
    "anything",
    "discussed",
    "decided",
    "learned",
    "know",
    "recap",
    "catch me up",
    "catch up",
];

/// The window a prompt asks for, in seconds back from now, or `None` when
/// it is not a time-scoped request to recall.
pub fn recall_window_secs(prompt: &str) -> Option<i64> {
    let lower = prompt
        .trim()
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    let days = WINDOWS
        .iter()
        .filter(|(p, _)| has_phrase(&lower, p))
        .map(|(_, d)| *d)
        .max()?;
    ASKS.iter()
        .any(|a| has_phrase(&lower, a))
        .then_some(days * DAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_map_to_windows() {
        for (p, days) in [
            ("what did we save today", 1),
            ("What did I tell you last session?", 1),
            ("anything you remembered recently", 1),
            ("what did we do yesterday", 2),
            ("what did we decide this week", 7),
            ("recap last week", 7),
            ("what did we save today and yesterday", 2),
            ("Do you remember what I said the other day?", 7),
        ] {
            assert_eq!(recall_window_secs(p), Some(days * DAY), "{p}");
        }
    }

    #[test]
    fn no_time_or_no_ask_is_not_intent() {
        for p in [
            "what is the capital of France",
            "how do I configure the gate",
            "fix the flaky test today",
            "run the migration this week",
            "what does yesterdays mean here",
            "",
        ] {
            assert_eq!(recall_window_secs(p), None, "{p}");
        }
    }
}
