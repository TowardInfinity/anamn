//! Opt-in secret scrubbing for user-supplied bodies (issue #63).
//!
//! Default off. When enabled, known token shapes are replaced by a typed
//! marker (`[redacted:<label>]`) or the write is refused, chosen by mode.
//! The matched substring is never returned or logged — only the label.
//! No network, no provider, no regex dependency (hand-rolled scanning).
//!
//! This is not a retroactive scanner: existing rows are untouched. It runs
//! on the text a caller is about to store.

/// What to do when a secret shape is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrubMode {
    /// Replace each match with `[redacted:<label>]`.
    Redact,
    /// Leave the text alone; the caller must refuse the write.
    Block,
}

impl ScrubMode {
    /// Parse `redact` or `block`. Unknown values return `None`.
    pub fn parse(s: &str) -> Option<ScrubMode> {
        match s {
            "redact" => Some(ScrubMode::Redact),
            "block" => Some(ScrubMode::Block),
            _ => None,
        }
    }
}

/// Scrub result. `labels` names the matched pattern kinds, never the
/// matched text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scrubbed {
    /// Rewritten text (Redact) or the input unchanged (Block / no hit).
    pub text: String,
    /// Pattern labels that matched, in left-to-right order.
    pub labels: Vec<&'static str>,
}

impl Scrubbed {
    /// Number of matches.
    pub fn hits(&self) -> usize {
        self.labels.len()
    }
}

/// Scan `input` and, in [`ScrubMode::Redact`], rewrite every known token
/// shape. In [`ScrubMode::Block`] the text is returned unchanged so the
/// caller can refuse the write when `labels` is non-empty.
pub fn scrub(input: &str, mode: ScrubMode) -> Scrubbed {
    let spans = find_spans(input);
    let labels = spans.iter().map(|s| s.2).collect();
    if spans.is_empty() || mode == ScrubMode::Block {
        return Scrubbed {
            text: input.to_string(),
            labels,
        };
    }
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    for (start, end, label) in &spans {
        out.push_str(&input[last..*start]);
        out.push_str("[redacted:");
        out.push_str(label);
        out.push(']');
        last = *end;
    }
    out.push_str(&input[last..]);
    Scrubbed { text: out, labels }
}

fn is_token_body(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// All match spans, sorted left-to-right with overlaps dropped
/// (longest-first on a tie, so a more specific prefix wins).
fn find_spans(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut spans = Vec::new();
    // Anthropic is listed before OpenAI; longest-first on a tie keeps it.
    spans.extend(find_prefixed(
        input,
        "sk-ant-",
        "anthropic",
        10,
        is_token_body,
    ));
    spans.extend(find_prefixed(input, "sk-", "openai", 16, is_token_body));
    spans.extend(find_prefixed(input, "ghp_", "github", 20, |c| {
        c.is_ascii_alphanumeric()
    }));
    spans.extend(find_prefixed(input, "gho_", "github", 20, |c| {
        c.is_ascii_alphanumeric()
    }));
    spans.extend(find_prefixed(input, "AKIA", "aws", 16, |c| {
        c.is_ascii_uppercase() || c.is_ascii_digit()
    }));
    spans.extend(find_pem_private_key(input));

    spans.sort_by_key(|s| (s.0, std::cmp::Reverse(s.1)));
    let mut out: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut cursor = 0usize;
    for s in spans {
        if s.0 >= cursor {
            cursor = s.1;
            out.push(s);
        }
    }
    out
}

fn find_prefixed(
    input: &str,
    prefix: &str,
    label: &'static str,
    min_body: usize,
    ok: fn(char) -> bool,
) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = input[from..].find(prefix) {
        let start = from + rel;
        let body_start = start + prefix.len();
        let mut end = body_start;
        for ch in input[body_start..].chars() {
            if ok(ch) {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        if end - body_start >= min_body {
            out.push((start, end, label));
        }
        from = end.max(body_start);
        if from >= input.len() {
            break;
        }
    }
    out
}

fn find_pem_private_key(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = input[from..].find("-----BEGIN ") {
        let start = from + rel;
        let line_end = match input[start..].find('\n') {
            Some(n) => start + n,
            None => input.len(),
        };
        let begin_line = &input[start..line_end];
        if !begin_line.contains("PRIVATE KEY-----") {
            from = line_end.saturating_add(1);
            if from >= input.len() {
                break;
            }
            continue;
        }
        match input[line_end..].find("-----END ") {
            Some(erel) => {
                let end_start = line_end + erel;
                let end = match input[end_start..].find('\n') {
                    Some(n) => end_start + n,
                    None => input.len(),
                };
                out.push((start, end, "pem-private-key"));
                from = end.saturating_add(1);
            }
            None => {
                // Unterminated PEM: redact to the end — a key with no
                // footer is still a key.
                out.push((start, input.len(), "pem-private-key"));
                break;
            }
        }
        if from >= input.len() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Secret-shaped fixtures are built at runtime so no source literal
    /// looks like a live token (the repo leak scanner would flag it, and
    /// it is not one).
    fn rep(c: char, n: usize) -> String {
        c.to_string().repeat(n)
    }
    fn github() -> String {
        format!("ghp_{}", rep('a', 24))
    }
    fn openai() -> String {
        format!("sk-{}", rep('a', 20))
    }
    fn anthropic() -> String {
        format!("sk-ant-{}", rep('a', 12))
    }
    fn aws() -> String {
        format!("AKIA{}", rep('A', 16))
    }
    fn pem() -> String {
        let begin = format!("-----BEGIN {} PRIVATE KEY-----", "RSA");
        let end = format!("-----END {} PRIVATE KEY-----", "RSA");
        format!("{begin}\nPLACEHOLDERBODY\n{end}")
    }

    #[test]
    fn redacts_known_shapes_and_labels_only() {
        let src = format!("token {} and {} plus {}", github(), anthropic(), aws());
        let r = scrub(&src, ScrubMode::Redact);
        assert_eq!(r.hits(), 3, "{}", r.text);
        assert_eq!(r.labels, vec!["github", "anthropic", "aws"]);
        assert!(r.text.contains("[redacted:github]"));
        assert!(r.text.contains("[redacted:anthropic]"));
        assert!(r.text.contains("[redacted:aws]"));
        assert!(!r.text.contains(&github()));
        assert!(!r.text.contains(&anthropic()));
        assert!(!r.text.contains(&aws()));
    }

    #[test]
    fn openai_prefix_and_clean_passthrough() {
        let r = scrub(&format!("key {} here", openai()), ScrubMode::Redact);
        assert_eq!(r.labels, vec!["openai"]);
        assert!(r.text.contains("[redacted:openai]"));
        assert!(!r.text.contains(&openai()));

        let clean = scrub("just a normal sentence", ScrubMode::Redact);
        assert_eq!(clean.hits(), 0);
        assert_eq!(clean.text, "just a normal sentence");
    }

    #[test]
    fn block_leaves_text_untouched() {
        let src = github();
        let r = scrub(&src, ScrubMode::Block);
        assert_eq!(r.text, src);
        assert_eq!(r.labels, vec!["github"]);
    }

    #[test]
    fn pem_block_is_redacted_whole() {
        let src = format!("before\n{}\nafter", pem());
        let r = scrub(&src, ScrubMode::Redact);
        assert_eq!(r.labels, vec!["pem-private-key"]);
        assert!(r.text.contains("[redacted:pem-private-key]"));
        assert!(!r.text.contains("PLACEHOLDERBODY"));
        assert!(r.text.contains("before"));
        assert!(r.text.contains("after"));
    }

    #[test]
    fn short_lookalikes_are_not_matches() {
        assert_eq!(scrub("sk-short", ScrubMode::Redact).hits(), 0);
        assert_eq!(scrub("ghp_short", ScrubMode::Redact).hits(), 0);
        assert_eq!(scrub("AKIASHORT", ScrubMode::Redact).hits(), 0);
    }

    #[test]
    fn anthropic_wins_over_openai_prefix() {
        let r = scrub(&anthropic(), ScrubMode::Redact);
        assert_eq!(r.labels, vec!["anthropic"]);
    }

    #[test]
    fn unterminated_pem_still_redacts() {
        let begin = format!("-----BEGIN {} PRIVATE KEY-----", "RSA");
        let src = format!("x\n{begin}\nPLACEHOLDERBODY");
        let r = scrub(&src, ScrubMode::Redact);
        assert_eq!(r.labels, vec!["pem-private-key"]);
        assert!(!r.text.contains("PLACEHOLDERBODY"));
    }
}
