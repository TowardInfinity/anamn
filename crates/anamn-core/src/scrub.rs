//! Opt-in secret scrubbing for user-supplied bodies (issue #63).
//!
//! Default off. When enabled, known token shapes are replaced by a typed
//! marker (`[redacted:<label>]`) or the write is refused, chosen by mode.
//! The matched substring is never returned or logged — only the label.
//! No network, no provider, no regex dependency (hand-rolled scanning).
//!
//! This is not a retroactive scanner: existing rows are untouched. It runs
//! on the text a caller is about to store.
//!
//! A second, independent class covers conversational *noise* (#201 item 3):
//! keep-alive heartbeats, protocol no-ops such as `NO_REPLY`, and restated
//! system prompts — mem0's largest measured junk category. It is off unless
//! `--scrub-noise` asks for it, line-scoped, and conservative: a line only
//! matches when its trimmed content *is* a known marker, or *begins* with a
//! known system-prompt boilerplate, so ordinary prose is never touched.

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

/// What to do when a noise-class line is found (#201 item 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseMode {
    /// Replace each match with `[noise:<label>]`.
    Redact,
    /// Leave the text alone; the caller must refuse the write.
    Block,
}

impl NoiseMode {
    /// Parse `redact` or `block`. Unknown values return `None`.
    pub fn parse(s: &str) -> Option<NoiseMode> {
        match s {
            "redact" => Some(NoiseMode::Redact),
            "block" => Some(NoiseMode::Block),
            _ => None,
        }
    }
}

/// Scrub result. `labels`/`noise` name the matched pattern kinds, never the
/// matched text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scrubbed {
    /// Rewritten text (Redact) or the input unchanged (Block / no hit).
    pub text: String,
    /// Secret pattern labels that matched, in left-to-right order.
    pub labels: Vec<&'static str>,
    /// Noise pattern labels that matched, in left-to-right order.
    pub noise: Vec<&'static str>,
    /// True when everything that is not whitespace is a noise match, i.e.
    /// the body carries no real content and should not be stored at all.
    pub noise_only: bool,
}

impl Scrubbed {
    /// Number of matches of either class.
    pub fn hits(&self) -> usize {
        self.labels.len() + self.noise.len()
    }

    /// Number of secret-shape matches.
    pub fn secret_hits(&self) -> usize {
        self.labels.len()
    }

    /// Number of noise-class matches.
    pub fn noise_hits(&self) -> usize {
        self.noise.len()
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
            noise: Vec::new(),
            noise_only: false,
        };
    }
    Scrubbed {
        text: rewrite(input, &spans, "redacted"),
        labels,
        noise: Vec::new(),
        noise_only: false,
    }
}

/// Scan `input` for noise-class lines and, in [`NoiseMode::Redact`], rewrite
/// each to `[noise:<label>]`. In [`NoiseMode::Block`] the text is returned
/// unchanged so the caller can refuse the write. Either way
/// [`Scrubbed::noise_only`] tells the caller the body is pure noise and has
/// nothing worth storing (#201 item 3).
pub fn scrub_noise(input: &str, mode: NoiseMode) -> Scrubbed {
    let spans = find_noise_spans(input);
    let noise: Vec<&'static str> = spans.iter().map(|s| s.2).collect();
    let noise_only = gaps_are_blank(input, &spans);
    if spans.is_empty() || mode == NoiseMode::Block {
        return Scrubbed {
            text: input.to_string(),
            labels: Vec::new(),
            noise,
            noise_only,
        };
    }
    Scrubbed {
        text: rewrite(input, &spans, "noise"),
        labels: Vec::new(),
        noise,
        noise_only,
    }
}

/// Splice `[<marker>:<label>]` over every span, keeping everything between.
fn rewrite(input: &str, spans: &[(usize, usize, &'static str)], marker: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last = 0usize;
    for (start, end, label) in spans {
        out.push_str(&input[last..*start]);
        out.push('[');
        out.push_str(marker);
        out.push(':');
        out.push_str(label);
        out.push(']');
        last = *end;
    }
    out.push_str(&input[last..]);
    out
}

/// True when the spans leave nothing but whitespace outside them. An empty
/// span list is *not* noise-only: nothing matched, so nothing was removed.
fn gaps_are_blank(input: &str, spans: &[(usize, usize, &'static str)]) -> bool {
    if spans.is_empty() {
        return false;
    }
    let mut last = 0usize;
    for (start, end, _) in spans {
        if !input[last..*start].trim().is_empty() {
            return false;
        }
        last = *end;
    }
    input[last..].trim().is_empty()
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
    // GitHub fine-grained and app tokens, GitLab PATs (P4e, #114).
    spans.extend(find_prefixed(
        input,
        "github_pat_",
        "github",
        20,
        is_token_body,
    ));
    spans.extend(find_prefixed(input, "ghs_", "github", 20, |c| {
        c.is_ascii_alphanumeric()
    }));
    spans.extend(find_prefixed(input, "ghr_", "github", 20, |c| {
        c.is_ascii_alphanumeric()
    }));
    spans.extend(find_prefixed(input, "ghu_", "github", 20, |c| {
        c.is_ascii_alphanumeric()
    }));
    spans.extend(find_prefixed(input, "glpat-", "gitlab", 20, is_token_body));
    // Slack bot/user/app/refresh tokens.
    for prefix in ["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-"] {
        spans.extend(find_prefixed(input, prefix, "slack", 10, is_token_body));
    }
    // Stripe live keys, npm automation tokens, Google API keys.
    spans.extend(find_prefixed(
        input,
        "sk_live_",
        "stripe",
        16,
        is_token_body,
    ));
    spans.extend(find_prefixed(
        input,
        "rk_live_",
        "stripe",
        16,
        is_token_body,
    ));
    spans.extend(find_prefixed(input, "npm_", "npm", 16, is_token_body));
    spans.extend(find_prefixed(input, "AIza", "google", 30, is_token_body));
    // age secret keys, the format this project's own users hold.
    spans.extend(find_prefixed(
        input,
        "AGE-SECRET-KEY-1",
        "age-secret-key",
        20,
        |c| c.is_ascii_uppercase() || c.is_ascii_digit(),
    ));
    // Contextual shapes: JWTs, bearer headers, credentials in URLs.
    spans.extend(find_jwt(input));
    spans.extend(find_bearer(input));
    spans.extend(find_url_creds(input));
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

/// Three base64url segments separated by dots, the header starting `eyJ`
/// (which decodes to `{`): the shape of a JWT. Generic, so it catches
/// providers this list has never heard of.
fn find_jwt(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = input[from..].find("eyJ") {
        let start = from + rel;
        let mut end = start;
        let mut dots = 0usize;
        for ch in input[start..].chars() {
            if is_token_body(ch) {
                end += ch.len_utf8();
            } else if ch == '.' && dots < 2 {
                dots += 1;
                end += 1;
            } else {
                break;
            }
        }
        if dots == 2 && end - start >= 30 {
            out.push((start, end, "jwt"));
        }
        from = end.max(start + 1);
        if from >= input.len() {
            break;
        }
    }
    out
}

/// The token after `Bearer ` (any case), the common header form.
fn find_bearer(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(needle) {
        let word_start = from + rel;
        // A left word boundary: `bearer` inside `standard-bearer` or
        // `cupbearer` is prose, not a credential header (review, W4).
        let boundary = word_start == 0
            || !input[..word_start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let start = word_start + needle.len();
        if !boundary {
            from = start;
            continue;
        }
        let mut end = start;
        for ch in input[start..].chars() {
            if is_token_body(ch) || ch == '.' || ch == '=' || ch == '+' || ch == '/' {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        if end - start >= 16 {
            out.push((start, end, "bearer-token"));
        }
        from = end.max(start);
        if from >= input.len() {
            break;
        }
    }
    out
}

/// `scheme://user:password@host`: the userinfo is the secret, so only that
/// span is redacted (P4e, #114).
fn find_url_creds(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = input[from..].find("://") {
        let start = from + rel + 3;
        let rest = &input[start..];
        let limit = rest
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(rest.len());
        if let Some(at) = rest[..limit].find('@') {
            if at > 0 && rest[..at].contains(':') {
                out.push((start, start + at, "url-credentials"));
            }
        }
        // Advance past the stop character. `limit == 0` means it is the
        // first char of `rest`, which may be multi-byte whitespace: step by
        // its UTF-8 length, never by a hardcoded byte, or the next slice
        // lands mid-character and panics (review, W4).
        let stop = rest[limit..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(0);
        from = start + limit + stop;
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

/// Wrapper characters stripped before a line is checked against the exact
/// marker set, so `[heartbeat]`, `<HEARTBEAT>`, `**no_reply**` and
/// `NO_REPLY.` all classify as the same marker.
fn is_noise_wrapper(c: char) -> bool {
    matches!(
        c,
        '[' | ']'
            | '<'
            | '>'
            | '('
            | ')'
            | '{'
            | '}'
            | '"'
            | '\''
            | '`'
            | '*'
            | '_'
            | '!'
            | '.'
            | ','
            | ':'
    )
}

/// Whole-line markers that carry no content (#201 item 3).
const HEARTBEAT_MARKERS: &[&str] = &[
    "heartbeat",
    "heart beat",
    "heartbeat-ok",
    "heartbeat_ok",
    "keepalive",
    "keep-alive",
    "keep alive",
];

/// Whole-line no-ops: the agent was asked for nothing and said so.
const NO_REPLY_MARKERS: &[&str] = &[
    "no_reply", "no-reply", "no reply", "noreply", "no_op", "no-op", "no op", "noop",
];

/// Boilerplate openers that are full clauses: the restatement continues
/// after them, so a space or a sentence mark may follow.
const SYSTEM_CLAUSE_PREFIXES: &[&str] = &[
    "you are a helpful assistant",
    "you are an ai assistant",
    "you are a large language model",
    "you are chatgpt",
];

/// Noun-phrase openers. These only name a restatement when a delimiter
/// follows: `System prompt: be terse` is one, but `System prompt injection
/// is a real risk` is prose.
const SYSTEM_NOUN_PREFIXES: &[&str] = &["system prompt", "system message"];

/// Markdown/quote wrappers, kept separate from [`is_noise_wrapper`] so a
/// literal `<system>` tag survives wrapper stripping.
fn is_md_wrapper(c: char) -> bool {
    matches!(c, '`' | '\'' | '"' | '*' | '_' | '~')
}

/// A prefix match that must stop at a word boundary. `allow_space`
/// distinguishes a clause ("you are a helpful assistant who codes") from a
/// noun phrase, where a following word means prose, not a restatement.
fn prefix_at_word(core: &str, allow_space: bool, prefix: &str) -> bool {
    match core.strip_prefix(prefix) {
        None => false,
        Some(rest) => match rest.chars().next() {
            None => true,
            Some(c) if c.is_alphanumeric() => false,
            Some(' ') => allow_space,
            Some(_) => true,
        },
    }
}

/// Does this line open a `<system>`-style tag (optionally after a markdown
/// wrapper)? The character after `system` must end the tag name, so
/// `<systemd>` and `<systemic>` are prose, not a system prompt.
fn starts_system_tag(s: &str) -> bool {
    let lead = s.trim_start_matches(is_md_wrapper);
    for open in ["<system", "</system"] {
        if let Some(rest) = lead.strip_prefix(open) {
            return match rest.chars().next() {
                None => true,
                Some(c) => matches!(c, '>' | '/' | '-' | '_') || c.is_whitespace(),
            };
        }
    }
    false
}

/// Classify one trimmed line as noise, if it is.
fn classify_noise(trimmed: &str) -> Option<&'static str> {
    let lower = trimmed.to_ascii_lowercase();
    let core = lower.trim_matches(is_noise_wrapper).trim();
    if HEARTBEAT_MARKERS.contains(&core) {
        return Some("heartbeat");
    }
    if NO_REPLY_MARKERS.contains(&core) {
        return Some("no-reply");
    }
    // A restated `<system>...</system>` block, however it is wrapped.
    if starts_system_tag(&lower) {
        return Some("system-prompt");
    }
    if SYSTEM_CLAUSE_PREFIXES
        .iter()
        .any(|p| prefix_at_word(core, true, p))
        || SYSTEM_NOUN_PREFIXES
            .iter()
            .any(|p| prefix_at_word(core, false, p))
    {
        return Some("system-prompt");
    }
    None
}

/// Noise-class spans, one per matching line (#201 item 3). Line-scoped by
/// design: a heartbeat word inside a sentence is prose, not a keep-alive,
/// and the scan never looks at a line's interior.
fn find_noise_spans(input: &str) -> Vec<(usize, usize, &'static str)> {
    let mut out = Vec::new();
    let mut line_start = 0usize;
    for line in input.split_inclusive('\n') {
        let raw = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if let Some(label) = classify_noise(trimmed) {
                let start = line_start + (raw.len() - raw.trim_start().len());
                out.push((start, start + trimmed.len(), label));
            }
        }
        line_start += line.len();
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

    /// P4e (#114): the shape list covers the providers an anamn user is
    /// most likely to paste, not just the three original ones.
    #[test]
    fn broadened_provider_shapes_are_labelled() {
        let cases: Vec<(String, &str)> = vec![
            (format!("github_pat_{}", rep('a', 30)), "github"),
            (format!("ghs_{}", rep('a', 24)), "github"),
            (format!("glpat-{}", rep('a', 20)), "gitlab"),
            (format!("xoxb-{}", rep('a', 20)), "slack"),
            (format!("sk_live_{}", rep('a', 20)), "stripe"),
            (format!("npm_{}", rep('a', 20)), "npm"),
            (format!("AIza{}", rep('a', 35)), "google"),
            (
                format!("AGE-SECRET-KEY-1{}", rep('A', 30)),
                "age-secret-key",
            ),
        ];
        for (secret, label) in cases {
            let r = scrub(&format!("key {secret} end"), ScrubMode::Redact);
            assert_eq!(r.labels, vec![label], "{secret}");
            assert!(!r.text.contains(&secret), "{label} was left in place");
            assert!(r.text.contains("end"), "surrounding text survives");
        }
    }

    /// Contextual shapes: a JWT, a bearer header, and credentials in a URL
    /// are secrets whatever provider they came from.
    #[test]
    fn contextual_shapes_are_redacted() {
        let jwt = format!("eyJ{}.{}.{}", rep('a', 16), rep('b', 16), rep('c', 16));
        let r = scrub(&format!("auth {jwt} done"), ScrubMode::Redact);
        assert_eq!(r.labels, vec!["jwt"]);
        assert!(!r.text.contains(&jwt));

        let bearer = format!("Authorization: Bearer {}", rep('z', 24));
        let r = scrub(&bearer, ScrubMode::Redact);
        assert_eq!(r.labels, vec!["bearer-token"]);
        assert!(!r.text.contains(&rep('z', 24)));

        let url = "see https://alice:hunter2@example.com/path for it";
        let r = scrub(url, ScrubMode::Redact);
        assert_eq!(r.labels, vec!["url-credentials"]);
        assert!(!r.text.contains("hunter2"));
        assert!(r.text.contains("example.com/path"), "the host stays");
    }

    /// Review fix (W4): a multi-byte whitespace right after `://` used to
    /// advance the scan by one byte and panic on the next slice. It must
    /// simply not match.
    #[test]
    fn multibyte_whitespace_after_scheme_does_not_panic() {
        for text in [
            "x://\u{3000}",
            "x://\u{a0}rest",
            "http://\u{3000}user:pass@example.com",
            "://",
        ] {
            let r = scrub(text, ScrubMode::Redact);
            assert_eq!(r.hits(), 0, "{text:?}: {:?}", r.labels);
        }
        // A real credential still matches with plain ASCII around it.
        let r = scrub("see https://alice:hunter2@example.com/x", ScrubMode::Redact);
        assert_eq!(r.labels, vec!["url-credentials"]);
    }

    /// Review fix (W4): `bearer` inside a word is prose, not a header.
    #[test]
    fn bearer_needs_a_word_boundary() {
        for text in [
            "the standard-bearer acknowledgements were long",
            "a cupbearer token counterexample sits here",
        ] {
            let r = scrub(text, ScrubMode::Redact);
            assert_eq!(r.hits(), 0, "{text:?}: {:?}", r.labels);
        }
        let ok = format!("Authorization: Bearer {}", rep('z', 24));
        assert_eq!(scrub(&ok, ScrubMode::Redact).labels, vec!["bearer-token"]);
    }

    #[test]
    fn plain_prose_and_short_lookalikes_stay_clean() {
        for text in [
            "no secrets here, just a sentence about tokens",
            "https://example.com/no/creds",
            "sk_live_short",
            "glpat-x",
            "AIzaShort",
            "eyJ.too.short",
        ] {
            let r = scrub(text, ScrubMode::Redact);
            assert_eq!(r.hits(), 0, "{text}: {:?}", r.labels);
            assert_eq!(r.text, text);
        }
    }

    #[test]
    fn noise_markers_are_classified_and_redacted() {
        let src = "[heartbeat]\nNO_REPLY\nYou are a helpful assistant.\nok\n";
        let r = scrub_noise(src, NoiseMode::Redact);
        assert_eq!(r.noise, vec!["heartbeat", "no-reply", "system-prompt"]);
        assert_eq!(r.noise_hits(), 3);
        assert!(r.text.contains("[noise:heartbeat]"));
        assert!(r.text.contains("[noise:no-reply]"));
        assert!(r.text.contains("[noise:system-prompt]"));
        assert!(!r.text.contains("NO_REPLY"));
        assert!(r.text.contains("ok"));
        assert!(!r.noise_only, "a real line survives: {}", r.text);
    }

    #[test]
    fn a_body_of_pure_noise_is_flagged() {
        let r = scrub_noise("HEARTBEAT\n", NoiseMode::Redact);
        assert!(r.noise_only);
        assert_eq!(r.text.trim(), "[noise:heartbeat]");

        let r = scrub_noise("  [heartbeat]\n\n<no-reply>\n", NoiseMode::Redact);
        assert!(r.noise_only, "{:?}", r.noise);
        assert_eq!(r.noise, vec!["heartbeat", "no-reply"]);

        // A clean body is never noise-only.
        let r = scrub_noise("just a normal sentence", NoiseMode::Redact);
        assert_eq!(r.noise_hits(), 0);
        assert!(!r.noise_only);
    }

    #[test]
    fn noise_block_leaves_text_untouched() {
        let src = "HEARTBEAT\n";
        let r = scrub_noise(src, NoiseMode::Block);
        assert_eq!(r.text, src);
        assert_eq!(r.noise, vec!["heartbeat"]);
        assert!(r.noise_only);
    }

    #[test]
    fn prose_containing_noise_words_is_not_touched() {
        for text in [
            "my heartbeat raced during the deploy",
            "the standard-bearer kept the NO_REPLY rule in mind",
            "we discussed system prompts at length",
            "ping",
        ] {
            let r = scrub_noise(text, NoiseMode::Redact);
            assert_eq!(r.noise_hits(), 0, "{text}: {:?}", r.noise);
            assert_eq!(r.text, text);
            assert!(!r.noise_only);
        }
    }

    #[test]
    fn noise_redaction_keeps_surrounding_lines_intact() {
        let src = "before\nHEARTBEAT\nafter\n";
        let r = scrub_noise(src, NoiseMode::Redact);
        assert_eq!(r.text, "before\n[noise:heartbeat]\nafter\n");
        assert!(!r.noise_only);
    }

    #[test]
    fn noise_matching_is_case_and_wrapper_insensitive() {
        for marker in ["heartbeat", "HEARTBEAT", "  Heartbeat  ", "**heartbeat**"] {
            let r = scrub_noise(marker, NoiseMode::Redact);
            assert!(r.noise_only, "{marker:?}");
        }
        assert!(NoiseMode::parse("redact").is_some());
        assert!(NoiseMode::parse("block").is_some());
        assert!(NoiseMode::parse("bogus").is_none());
    }

    /// Review fix: `system prompt`/`system message` are prefixes, so a
    /// note that merely starts with those words used to be dropped whole.
    /// The match now stops at a word boundary.
    #[test]
    fn prose_starting_with_system_words_is_not_noise() {
        for text in [
            "System prompts are checked into git.",
            "System messages are logged to syslog.",
            "systematic review of the parser",
            "System prompt injection is a real risk.",
            "<systemd> units start after the mount",
            "<systemic> risk in the ledger",
        ] {
            let r = scrub_noise(text, NoiseMode::Redact);
            assert_eq!(r.noise_hits(), 0, "{text:?}: {:?}", r.noise);
            assert!(!r.noise_only, "{text:?}");
            assert_eq!(r.text, text);
        }
        // The real forms still match: a delimiter follows the prefix.
        for text in ["System prompt: be terse.", "You are a helpful assistant"] {
            let r = scrub_noise(text, NoiseMode::Redact);
            assert_eq!(r.noise, vec!["system-prompt"], "{text:?}");
            assert!(r.noise_only, "{text:?}");
        }
    }

    /// Review fix: `<system...>` tags match only when the tag name ends,
    /// and a markdown wrapper before the `<` does not hide them.
    #[test]
    fn system_tags_are_matched_with_or_without_wrappers() {
        let backtick = '\u{60}';
        let wrapped = format!("{backtick}<system>{backtick}");
        for text in [
            "<system>you are a retrieval assistant</system>",
            wrapped.as_str(),
            "**<system-reminder>**",
        ] {
            let r = scrub_noise(text, NoiseMode::Redact);
            assert_eq!(r.noise, vec!["system-prompt"], "{text:?}");
        }
    }
}
