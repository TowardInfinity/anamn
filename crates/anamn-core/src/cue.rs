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

/// Words that run the rest of the line as the command, with the options
/// of theirs that take an argument: `sudo -u bob make`, `time cargo test`,
/// `env -u X sh gate.sh`, `timeout 5 make` (whose duration is skipped too).
const WRAPPERS: &[(&str, &[&str])] = &[
    (
        "sudo",
        &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U"],
    ),
    (
        "env",
        &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
    ),
    ("time", &[]),
    ("nohup", &[]),
    ("exec", &["-a"]),
    ("command", &[]),
    ("nice", &["-n"]),
    ("timeout", &["-s", "-k", "--signal", "--kill-after"]),
];

/// Shells whose first argument is the script that runs: `sh x.sh` is
/// cued by `x.sh` as well as by `sh x.sh`.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash"];

/// `pattern` starts a segment of `command`, on a word boundary. Both sides
/// are read the same way, so a pattern written with `sudo` or `FOO=1`
/// matches like the command it names.
fn command_matches(pattern: &str, command: &str) -> bool {
    let pattern = segments(pattern)
        .into_iter()
        .next()
        .map(|words| program_words(&words).join(" "))
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| pattern.to_string());
    let pattern = pattern.trim_start_matches("./");
    segments(command).iter().any(|words| {
        let words = program_words(words);
        // The segment as run, and — for `sh script` — the script alone.
        let script = match words.as_slice() {
            [shell, script, ..] if SHELLS.contains(&shell.as_str()) && !script.starts_with('-') => {
                Some(words[1..].join(" "))
            }
            _ => None,
        };
        std::iter::once(words.join(" "))
            .chain(script)
            .any(|seg| starts_with_word(seg.trim_start_matches("./"), pattern))
    })
}

/// The words of a segment from its program on: leading `VAR=value`
/// assignments and wrappers (with their options) dropped, and a program
/// named by an absolute or `~` path reduced to its name.
fn program_words(words: &[String]) -> Vec<String> {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        if is_assignment(w) {
            i += 1;
            continue;
        }
        let Some((name, with_arg)) = WRAPPERS.iter().find(|(n, _)| *n == program_name(w)) else {
            break;
        };
        i += 1;
        while let Some(w) = words.get(i) {
            if w == "--" {
                i += 1;
                break;
            } else if with_arg.contains(&w.as_str()) {
                i += 2;
            } else if w.starts_with('-') || (*name == "env" && is_assignment(w)) {
                i += 1;
            } else {
                break;
            }
        }
        if *name == "timeout" {
            i += 1;
        }
    }
    let mut out: Vec<String> = words.get(i..).unwrap_or_default().to_vec();
    if let Some(first) = out.first_mut() {
        *first = program_name(first).to_string();
    }
    out
}

/// `/usr/bin/env` and `~/.cargo/bin/cargo` name `env` and `cargo`; a
/// relative path (`scripts/validate.sh`) is kept as written.
fn program_name(word: &str) -> &str {
    if word.starts_with('/') || word.starts_with('~') {
        word.rsplit('/').next().unwrap_or(word)
    } else {
        word
    }
}

/// Split a shell command into segments of words: on `;`, `|`, `&`, `(`,
/// `)`, a backtick or a newline, outside quotes. Quotes are removed from
/// the words they delimit, a backslash-newline joins lines, and the body of
/// a heredoc is skipped, so `git commit -m "x; cargo test"` holds one
/// segment and a heredoc line is never read as a command.
fn segments(command: &str) -> Vec<Vec<String>> {
    let chars: Vec<char> = command.chars().collect();
    let mut segs: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut heredocs: Vec<String> = Vec::new();
    let end_word = |words: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' && next.is_some() {
                word.push(chars[i + 1]);
                i += 1;
            } else {
                word.push(c);
            }
            i += 1;
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            '\\' => match next {
                Some('\n') => i += 1,
                Some(n) => {
                    word.push(n);
                    in_word = true;
                    i += 1;
                }
                None => {}
            },
            '<' if next == Some('<') && chars.get(i + 2) != Some(&'<') => {
                end_word(&mut words, &mut word, &mut in_word);
                // `<<WORD`, `<<-WORD`, `<<'WORD'`: the delimiter to skip to.
                let mut j = i + 2;
                if chars.get(j) == Some(&'-') {
                    j += 1;
                }
                while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
                    j += 1;
                }
                let mut delim = String::new();
                while let Some(&d) = chars.get(j) {
                    if d.is_alphanumeric() || d == '_' {
                        delim.push(d);
                    } else if d != '\'' && d != '"' {
                        break;
                    }
                    j += 1;
                }
                if !delim.is_empty() {
                    heredocs.push(delim);
                }
                i = j;
                continue;
            }
            '\n' => {
                end_word(&mut words, &mut word, &mut in_word);
                if !words.is_empty() {
                    segs.push(std::mem::take(&mut words));
                }
                let mut j = i + 1;
                for delim in heredocs.drain(..) {
                    while j < chars.len() {
                        let end = chars[j..]
                            .iter()
                            .position(|c| *c == '\n')
                            .map_or(chars.len(), |k| j + k);
                        let line: String = chars[j..end].iter().collect();
                        j = end + 1;
                        if line.trim() == delim {
                            break;
                        }
                    }
                }
                i = j;
                continue;
            }
            ';' | '|' | '&' | '(' | ')' | '`' => {
                end_word(&mut words, &mut word, &mut in_word);
                if !words.is_empty() {
                    segs.push(std::mem::take(&mut words));
                }
            }
            c if c.is_whitespace() => end_word(&mut words, &mut word, &mut in_word),
            c => {
                word.push(c);
                in_word = true;
            }
        }
        i += 1;
    }
    end_word(&mut words, &mut word, &mut in_word);
    if !words.is_empty() {
        segs.push(words);
    }
    segs
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// `text` starts with `prefix`, and a prefix ending in a letter or digit
/// does not run on into a longer word: `make test` matches `make test -j4`,
/// not `make testx`, `make test-unit`, `make test_x` or `make test.sh`.
fn starts_with_word(text: &str, prefix: &str) -> bool {
    let Some(rest) = text.strip_prefix(prefix) else {
        return false;
    };
    let open_end = prefix
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    !open_end
        || !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// `/a//b/./c` as `/a/b/c`: the path a tool names, without empty or `.`
/// components.
fn normalize_path(path: &str) -> String {
    let joined = path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    }
}

/// `pattern` matches `path` whole, or a suffix of it that starts after a
/// `/`: `Cargo.toml` matches `/repo/crates/x/Cargo.toml`. A pattern ending
/// in `/` names a directory and matches everything under it.
fn path_matches(pattern: &str, path: &str) -> bool {
    let path = normalize_path(path.trim());
    if path.is_empty() || path == "/" {
        return false;
    }
    let pattern = if pattern.ends_with('/') {
        format!("{pattern}**")
    } else {
        pattern.to_string()
    };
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
    fn common_command_forms_are_read_like_a_shell() {
        let c = cue("cmd:cargo test");
        for hit in [
            "FOO=\"a b\" cargo test",
            "env FOO='a b' cargo test --release",
            "/usr/bin/env cargo test",
            "~/.cargo/bin/cargo test",
            "sudo -u bob cargo test",
            "nice -n 10 cargo test",
            "time -p cargo test",
            "timeout 5 cargo test",
            "timeout -s KILL 5m cargo test",
            "cargo test \\\n  --release",
            "x=$(cargo test)",
        ] {
            assert!(c.matches(&cmd(hit)), "{hit}");
        }
        assert!(cue("cmd:cargo test --release").matches(&cmd("cargo test \\\n --release")));
        // A pattern is read the same way as the command.
        assert!(cue("cmd:sudo systemctl").matches(&cmd("sudo -u root systemctl restart x")));
        assert!(cue("cmd:FOO=1 make").matches(&cmd("make all")));
    }

    #[test]
    fn quoted_text_and_heredoc_bodies_are_not_commands() {
        let c = cue("cmd:cargo test");
        for miss in [
            "git commit -m \"fix; cargo test\"",
            "git commit -m 'one\ncargo test'",
            "cat <<EOF > notes.md\ncargo test\nEOF",
            "cat <<-'END'\n  cargo test\n  END\necho done",
        ] {
            assert!(!c.matches(&cmd(miss)), "{miss}");
        }
        // The line after the heredoc is a command again.
        assert!(c.matches(&cmd("cat <<EOF > x\nhi\nEOF\ncargo test")));
    }

    #[test]
    fn commands_match_on_word_boundaries_at_segment_starts() {
        for miss in [
            "make test-integration",
            "make test_x",
            "make test.sh",
            "make testx",
        ] {
            assert!(!cue("cmd:make test").matches(&cmd(miss)), "{miss}");
        }
        assert!(!cue("cmd:cargo").matches(&cmd("cargo-nextest run")));
        assert!(cue("cmd:make test").matches(&cmd("make test>log")));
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
        // A trailing `/` names a directory; `//` and `/./` are read away.
        assert!(cue("path:docs/").matches(&path("/r/docs/a/cli.md")));
        assert!(!cue("path:docs/").matches(&path("/r/docsx/a.md")));
        assert!(cue("path:crates/*/Cargo.toml").matches(&path("/r//crates/./x/Cargo.toml")));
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
