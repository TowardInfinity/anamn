//! Cue recall (A7 of the active-memory plan): a memory can name the
//! situation it is for — a command, a path, an error — so `hook cue`
//! surfaces it when a tool call hits that situation, not only when a
//! prompt happens to match it. Prospective memory: "when I run the gate,
//! remember it needs `env -u ANAMN_HARNESS`".
//!
//! A cue is a tag, `cue:<kind>:<pattern>`, so it syncs, exports and is
//! searched with the memory and needs no schema. Matching is deterministic
//! and offline: a word-bounded command prefix, a small glob, a substring.

/// The tag prefix every cue carries.
pub const TAG_PREFIX: &str = "cue:";

/// The longest pattern a cue keeps: a cue names a situation, not a log.
pub const MAX_PATTERN_CHARS: usize = 200;

/// What a cue watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueKind {
    /// A command segment that starts with the pattern (`cargo test`).
    Cmd,
    /// A path the tool touched, as a glob (`crates/*/Cargo.toml`).
    Path,
    /// Text in a failed tool's error, case-insensitive.
    Err,
}

impl CueKind {
    pub fn name(self) -> &'static str {
        match self {
            CueKind::Cmd => "cmd",
            CueKind::Path => "path",
            CueKind::Err => "err",
        }
    }

    /// Closed vocabulary: unknown kinds are refused, never guessed.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cmd" => Some(CueKind::Cmd),
            "path" => Some(CueKind::Path),
            "err" => Some(CueKind::Err),
            _ => None,
        }
    }
}

/// One cue: a kind and its pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub kind: CueKind,
    pub pattern: String,
}

/// What one tool call did, as `hook cue` read it from the host's payload.
#[derive(Debug, Clone, Default)]
pub struct Event {
    /// The shell command a tool ran, if any.
    pub command: Option<String>,
    /// The paths a tool read or wrote.
    pub paths: Vec<String>,
    /// The error text of a failed call; `None` for a success.
    pub error: Option<String>,
}

impl Cue {
    /// Parse a `<kind>:<pattern>` spec (`remember --cue`). Only the first
    /// colon splits, so an error pattern may hold more. Whitespace runs in
    /// a command collapse to one space, as matching sees them.
    pub fn parse_spec(spec: &str) -> Result<Cue, String> {
        let (kind, pattern) = spec
            .split_once(':')
            .ok_or_else(|| format!("cue `{spec}` wants <kind>:<pattern> (kind: cmd|path|err)"))?;
        let kind = CueKind::parse(kind)
            .ok_or_else(|| format!("unknown cue kind `{kind}` (want cmd|path|err)"))?;
        let pattern = match kind {
            CueKind::Cmd => squash_ws(pattern),
            CueKind::Path => pattern.trim().trim_start_matches("./").to_string(),
            CueKind::Err => pattern.trim().to_string(),
        };
        if pattern.is_empty() {
            return Err(format!("cue `{spec}` has an empty pattern"));
        }
        if pattern.chars().count() > MAX_PATTERN_CHARS {
            return Err(format!(
                "cue pattern is longer than {MAX_PATTERN_CHARS} characters"
            ));
        }
        Ok(Cue { kind, pattern })
    }

    /// Read a stored tag. `None` for any tag that is not a well-formed cue,
    /// so a hand-written `--tag cue:bogus:x` is ignored, not an error.
    pub fn from_tag(tag: &str) -> Option<Cue> {
        Cue::parse_spec(tag.strip_prefix(TAG_PREFIX)?).ok()
    }

    /// The tag that stores this cue.
    pub fn tag(&self) -> String {
        format!("{TAG_PREFIX}{}:{}", self.kind.name(), self.pattern)
    }

    /// Whether this tool call hits the cue.
    pub fn matches(&self, event: &Event) -> bool {
        match self.kind {
            CueKind::Cmd => event
                .command
                .as_deref()
                .is_some_and(|c| command_matches(&self.pattern, c)),
            CueKind::Path => event.paths.iter().any(|p| path_matches(&self.pattern, p)),
            CueKind::Err => event
                .error
                .as_deref()
                .is_some_and(|e| e.to_lowercase().contains(&self.pattern.to_lowercase())),
        }
    }
}

fn squash_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Words that run the rest of the line as the command: `sudo make`,
/// `time cargo test`, `env -u X sh gate.sh`.
const WRAPPERS: &[&str] = &["sudo", "time", "nohup", "exec", "command", "nice"];

/// Shells whose first argument is the script that runs: `sh x.sh` is
/// cued by `x.sh` as well as by `sh x.sh`.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash"];

/// `pattern` starts a segment of `command`, on a word boundary.
fn command_matches(pattern: &str, command: &str) -> bool {
    let pattern = pattern.trim_start_matches("./");
    command
        .split(['\n', ';', '|', '&', '(', ')', '`'])
        .flat_map(|seg| {
            let words = strip_prefix_words(seg.split_whitespace().collect());
            // The segment as run, and — for `sh script` — the script.
            let script = match words.as_slice() {
                [shell, script, ..] if SHELLS.contains(shell) && !script.starts_with('-') => {
                    Some(words[1..].join(" "))
                }
                _ => None,
            };
            std::iter::once(words.join(" ")).chain(script)
        })
        .any(|seg| starts_with_word(seg.trim_start_matches("./"), pattern))
}

/// Drop leading `VAR=value` assignments, `env` and its options, and
/// wrappers like `sudo`, so the segment starts at the program.
fn strip_prefix_words(mut words: Vec<&str>) -> Vec<&str> {
    loop {
        let Some(first) = words.first().copied() else {
            return words;
        };
        if is_assignment(first) || WRAPPERS.contains(&first) {
            words.remove(0);
        } else if first == "env" {
            words.remove(0);
            // `env`'s own flags; `-u` and `-C` take an argument.
            while let Some(w) = words.first().copied() {
                if w == "-u" || w == "-C" || w == "--unset" || w == "--chdir" {
                    words.drain(..words.len().min(2));
                } else if w.starts_with('-') || is_assignment(w) {
                    words.remove(0);
                } else {
                    break;
                }
            }
        } else {
            return words;
        }
    }
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// `text` starts with `prefix`, and a prefix ending in a letter or digit
/// is not glued to one: `make` matches `make validate`, not `makefile`.
fn starts_with_word(text: &str, prefix: &str) -> bool {
    let Some(rest) = text.strip_prefix(prefix) else {
        return false;
    };
    let glued_end = prefix
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    !glued_end || !rest.chars().next().is_some_and(char::is_alphanumeric)
}

/// `pattern` matches `path` whole, or a suffix of it that starts after a
/// `/`: `Cargo.toml` matches `/repo/crates/x/Cargo.toml`.
fn path_matches(pattern: &str, path: &str) -> bool {
    let path = path.trim().trim_start_matches("./");
    if path.is_empty() {
        return false;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = path.chars().collect();
    std::iter::once(0)
        .chain(
            text.iter()
                .enumerate()
                .filter(|(_, c)| **c == '/')
                .map(|(i, _)| i + 1),
        )
        .any(|start| glob(&pattern, &text[start..]))
}

/// Glob match: `**` spans anything, `*` anything but `/`, `?` one
/// character but `/`. Dynamic programming, so a hostile pattern cannot
/// backtrack exponentially.
fn glob(pattern: &[char], text: &[char]) -> bool {
    // dp[j]: pattern[..i] matches text[..j].
    let mut dp = vec![false; text.len() + 1];
    dp[0] = true;
    let mut i = 0;
    while i < pattern.len() {
        let mut next = vec![false; text.len() + 1];
        let double = pattern[i] == '*' && pattern.get(i + 1) == Some(&'*');
        match pattern[i] {
            '*' => {
                // A `**/` also matches no directory at all.
                let skip_slash = double && pattern.get(i + 2) == Some(&'/');
                for j in 0..=text.len() {
                    next[j] = dp[j] || (j > 0 && next[j - 1] && (double || text[j - 1] != '/'));
                }
                if skip_slash {
                    // Consume `**/` as one token: `a/**/b` matches `a/b`.
                    let mut after = vec![false; text.len() + 1];
                    for j in 1..=text.len() {
                        after[j] = next[j - 1] && text[j - 1] == '/';
                    }
                    for j in 0..=text.len() {
                        after[j] |= dp[j];
                    }
                    dp = after;
                    i += 3;
                    continue;
                }
            }
            '?' => {
                for j in 1..=text.len() {
                    next[j] = dp[j - 1] && text[j - 1] != '/';
                }
            }
            c => {
                for j in 1..=text.len() {
                    next[j] = dp[j - 1] && text[j - 1] == c;
                }
            }
        }
        dp = next;
        i += if double { 2 } else { 1 };
    }
    dp[text.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(c: &str) -> Event {
        Event {
            command: Some(c.to_string()),
            ..Event::default()
        }
    }

    fn path(p: &str) -> Event {
        Event {
            paths: vec![p.to_string()],
            ..Event::default()
        }
    }

    fn cue(spec: &str) -> Cue {
        Cue::parse_spec(spec).expect(spec)
    }

    #[test]
    fn specs_parse_to_canonical_tags_and_bad_ones_are_refused() {
        assert_eq!(cue("CMD:  cargo   test ").tag(), "cue:cmd:cargo test");
        assert_eq!(cue("path:./crates/*.rs").tag(), "cue:path:crates/*.rs");
        // Only the first colon splits: error text keeps its own.
        assert_eq!(
            cue("err:error[E0599]: no method").tag(),
            "cue:err:error[E0599]: no method"
        );
        for bad in ["cmd", "cmd:", "cmd:   ", "when:x", ":x"] {
            assert!(Cue::parse_spec(bad).is_err(), "{bad}");
        }
        assert!(Cue::parse_spec(&format!("err:{}", "x".repeat(201))).is_err());
    }

    #[test]
    fn tags_round_trip_and_malformed_ones_are_ignored() {
        let c = cue("cmd:make validate");
        assert_eq!(Cue::from_tag(&c.tag()), Some(c));
        for tag in ["cue:bogus:x", "cue:cmd:", "cuecmd:x", "salience:explicit"] {
            assert_eq!(Cue::from_tag(tag), None, "{tag}");
        }
    }

    #[test]
    fn the_gate_command_hits_the_gate_cue() {
        // The issue's use case, exactly as an agent runs it.
        let gate = "ANAMN_TEST_KEY=test-key-wp1a ANAMN_TEST_KEYSTORE=off env -u ANAMN_HARNESS \
                    -u ANAMN_SESSION sh scripts/validate.sh > /tmp/gate.log 2>&1";
        for spec in [
            "cmd:scripts/validate.sh",
            "cmd:sh scripts/validate.sh",
            "cmd:./scripts/validate.sh",
        ] {
            assert!(cue(spec).matches(&cmd(gate)), "{spec}");
        }
        assert!(cue("cmd:make validate").matches(&cmd("cd crates/anamn && make validate")));
        assert!(cue("cmd:make validate").matches(&cmd("./x.sh; make validate -j4")));
        assert!(cue("cmd:cargo test").matches(&cmd("cargo build && sudo cargo test -p x")));
        assert!(cue("cmd:git push").matches(&cmd("git status | cat\ngit push --force")));
        assert!(cue("cmd:validate.sh").matches(&cmd("bash validate.sh")));
    }

    #[test]
    fn commands_match_on_word_boundaries_at_segment_starts() {
        let c = cue("cmd:make");
        assert!(!c.matches(&cmd("makefile-lint")));
        assert!(!c.matches(&cmd("echo make")));
        assert!(!c.matches(&cmd("cmake .")));
        assert!(!cue("cmd:env").matches(&cmd("env -u X ls")));
        assert!(!cue("cmd:cargo test").matches(&cmd("cargo testx")));
        // `sh -c` runs a string, not a script named by its first word.
        assert!(!cue("cmd:-c").matches(&cmd("sh -c 'ls'")));
        assert!(!c.matches(&Event::default()));
    }

    #[test]
    fn paths_glob_over_the_whole_path_or_a_suffix() {
        assert!(cue("path:Cargo.toml").matches(&path("/repo/crates/x/Cargo.toml")));
        assert!(cue("path:crates/*/Cargo.toml").matches(&path("/repo/crates/x/Cargo.toml")));
        assert!(cue("path:docs/**").matches(&path("/r/docs/a/b/cli.md")));
        assert!(cue("path:src/**/*.rs").matches(&path("crates/anamn/src/main.rs")));
        assert!(cue("path:src/**/*.rs").matches(&path("src/a/b/main.rs")));
        assert!(cue("path:src/**/*.rs").matches(&path("/r/src/main.rs")));
        assert!(!cue("path:src/**/*.rs").matches(&path("/r/srcx/main.rs")));
        assert!(cue("path:*.ts").matches(&path("./ext/anamn-recall.ts")));
        assert!(cue("path:?.md").matches(&path("/a/b.md")));
        assert!(cue("path:/etc/hosts").matches(&path("/etc/hosts")));
        assert!(!cue("path:/etc/hosts").matches(&path("/x/etc/hosts")));
        assert!(!cue("path:Cargo.toml").matches(&path("/repo/NotCargo.toml")));
        assert!(!cue("path:crates/*.toml").matches(&path("crates/x/Cargo.toml")));
        assert!(!cue("path:?.md").matches(&path("ab.md")));
        assert!(!cue("path:x").matches(&path("")));
    }

    #[test]
    fn a_hostile_glob_stays_polynomial() {
        let pat = format!("path:{}b", "*a".repeat(40));
        let text = "a".repeat(400);
        assert!(!cue(&pat).matches(&path(&text)));
    }

    #[test]
    fn errors_match_case_insensitively_and_only_on_failure() {
        let c = cue("err:no such file");
        let failed = Event {
            error: Some("Exit code 2\n\"/x\": No Such File or directory".to_string()),
            ..Event::default()
        };
        assert!(c.matches(&failed));
        assert!(!c.matches(&cmd("ls no such file")));
    }
}
