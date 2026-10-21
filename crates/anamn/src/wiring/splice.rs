//! Text surgery for the harness config formats anamn wires (#256).
//!
//! Every function here answers one question: *which byte range would we
//! insert, and what is its exact text*? Nothing rewrites or reformats a file.
//! That is what makes `--uninstall` exact: the record stores the inserted
//! text, and removal is that text and nothing else, so a config that only
//! anamn touched comes back byte-identical.
//!
//! Two formats are handled, each conservatively:
//!
//! * **JSON / JSONC** — parsed with `serde_json` (comments stripped first) so
//!   a file that does not parse, a duplicate key, or a target key that is not
//!   a list of strings is refused with a reason rather than guessed at.
//! * **YAML** — no YAML parser is in the dependency tree and none is added,
//!   so only the block shape anamn understands is spliced: `key:` with
//!   children at one indent, block list items or mapping members, and
//!   nothing inline at the key anamn adds to. A tab
//!   indent, a flow collection (`[a, b]`), a duplicate key, or a child indent
//!   that changes mid-block is refused.
//!
//! Insertions are a pure function of (file bytes, target, item), which is
//! what makes two installs of the same harness produce the same bytes.

/// The text an install would insert, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insert {
    /// Byte offset in the original file the text goes at.
    pub at: usize,
    /// The exact text inserted. Recorded verbatim, and removed verbatim on
    /// uninstall.
    pub text: String,
}

impl Insert {
    /// Apply the insertion.
    pub fn apply(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() + self.text.len());
        out.push_str(&text[..self.at]);
        out.push_str(&self.text);
        out.push_str(&text[self.at..]);
        out
    }
}

/// What the target key holds, which decides the shape of the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry<'a> {
    /// A mapping key holding a list of mappings, e.g. Hermes'
    /// `hooks:\n  pre_llm_call:\n    - command: "…"`.
    NestedList { key: &'a str, nested: &'a str },
    /// A mapping member named after the marker under a top-level key, e.g.
    /// Hermes' `mcp_servers:\n  anamn:\n    command: anamn`. The item is the
    /// member's whole block at relative indent, lines joined by `\n`.
    Member { key: &'a str },
}

/// A refusal carries the reason a human needs: what was found in the config
/// and why anamn will not touch it.
pub type Refuse = String;

// ---------------------------------------------------------------- JSON/JSONC

/// Where a top-level member sits in a JSON object.
#[derive(Clone, Copy)]
struct Member {
    start: usize,
    value_start: usize,
}

/// Insert `item` (a `"name": value` member, already serialised) into the
/// object at `path` — `["mcpServers"]`, or `["mcp", "servers"]` one level
/// further down — creating whichever objects on the way are absent.
///
/// The foreign check is the duplicate-name check: a member already named
/// after `marker`, or one whose `command` runs it under another name, means
/// the harness would load the same server twice, so it is refused. It looks
/// in every object along the path below the root, not just the last, since a
/// harness may still load an older shape (opencode reads servers straight
/// under `mcp` as well as under `mcp.servers`). An argument naming `marker`
/// does not count — a server rooted in a checkout of that name is not
/// running it.
pub fn json_member_insert(
    text: &str,
    path: &[&str],
    item: &str,
    marker: &str,
) -> Result<Insert, Refuse> {
    still_json(text, member_insert(text, path, item, marker)?)
}

/// Refuse a config that already holds anamn's server anywhere along `path` —
/// by name or by what it runs — when anamn adds its member to another file
/// the harness reads as well. The harness reads its configs more leniently than anamn parses them, so one
/// that does not parse here but names `marker` is refused as well.
pub fn json_member_foreign(text: &str, path: &[&str], marker: &str) -> Result<(), Refuse> {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(text)) else {
        if text.to_lowercase().contains(marker) {
            return Err(format!(
                "it names {marker} but does not parse as JSON, so anamn cannot tell \
                 whether it holds a server of ours; fix or remove that entry"
            ));
        }
        return Ok(());
    };
    for (depth, key) in path.iter().enumerate() {
        let Some(serde_json::Value::Object(map)) = value.get_mut(*key).map(serde_json::Value::take)
        else {
            return Ok(());
        };
        let next = path.get(depth + 1).copied();
        foreign_member(&map, next, &path[..=depth].join("."), marker)?;
        value = serde_json::Value::Object(map);
    }
    Ok(())
}

/// Take the member `key` out of the object at `path` (`[]` for the top level)
/// with the comma that joined it to a neighbour, and nothing else: the
/// members around it keep their bytes, and an object it was alone in is left
/// as `{}`. Used where the harness rewrote the text install inserted (#378),
/// so there is no exact text to take back.
pub fn json_member_remove(text: &str, path: &[&str], key: &str) -> Result<String, Refuse> {
    let not_object = || "the config's top level is not a JSON object".to_string();
    let mut open = first_structural(text, b'{').ok_or_else(not_object)?;
    let mut close = matching(text, open, b'{', b'}').ok_or_else(not_object)?;
    for (depth, step) in path.iter().enumerate() {
        let label = path[..=depth].join(".");
        let span = Span {
            open,
            close,
            empty: false,
        };
        let m = member_named(text, span, step, &label)?
            .ok_or_else(|| format!("`{label}` is not in the config"))?;
        if !text[m.value_start..].starts_with('{') {
            return Err(format!("`{label}` does not hold a JSON object"));
        }
        open = m.value_start;
        close = matching(text, open, b'{', b'}')
            .ok_or_else(|| format!("the `{label}` object is not closed"))?;
    }
    let label = path
        .iter()
        .chain(std::iter::once(&key))
        .copied()
        .collect::<Vec<_>>()
        .join(".");
    let members = json_members(text, open, close)?;
    let ours: Vec<usize> = (0..members.len())
        .filter(|&i| json_key(text, members[i].start).as_deref() == Some(key))
        .collect();
    let at = match ours[..] {
        [at] => at,
        [] => return Err(format!("`{label}` is not in the config")),
        _ => return Err(format!("`{label}` appears {} times", ours.len())),
    };
    let end = |m: &Member| skip_value(text, m.value_start);
    let (from, to) = if at > 0 {
        // `, "key": value` after the member before it.
        (end(&members[at - 1])?, end(&members[at])?)
    } else if let Some(next) = members.get(1) {
        // `"key": value, ` up to the member after it.
        (members[at].start, next.start)
    } else {
        (open + 1, close)
    };
    let out = format!("{}{}", &text[..from], &text[to..]);
    serde_json::from_str::<serde_json::Value>(&strip_jsonc(&out))
        .map_err(|e| format!("taking `{label}` out would leave it unparseable ({e})"))?;
    Ok(out)
}

/// Append `item` (a JSON value, already serialised) to the list at
/// `key.nested` — cursor's `hooks.<event>` (#401) — creating the object and
/// the list when they are absent. A list item already naming `marker` is
/// refused, never merged: the harness would run anamn twice.
pub fn json_list_insert(
    text: &str,
    key: &str,
    nested: &str,
    item: &str,
    marker: &str,
) -> Result<Insert, Refuse> {
    still_json(text, list_insert(text, key, nested, item, marker)?)
}

fn list_insert(
    text: &str,
    key: &str,
    nested: &str,
    item: &str,
    marker: &str,
) -> Result<Insert, Refuse> {
    let root = json_root(text, key)?;
    let Some(m) = root.found else {
        return Ok(new_member(
            text,
            root.span,
            &[key, nested],
            ('[', ']'),
            item,
        ));
    };
    let Some(serde_json::Value::Object(inner)) = root.map.get(key) else {
        return Err(format!(
            "`{key}` is not a JSON object (anamn only adds a list to one)"
        ));
    };
    if !text[m.value_start..].starts_with('{') {
        return Err(format!("`{key}` does not hold a JSON object"));
    }
    let close = matching(text, m.value_start, b'{', b'}')
        .ok_or_else(|| format!("the `{key}` object is not closed"))?;
    let span = Span {
        open: m.value_start,
        close,
        empty: inner.is_empty(),
    };
    let label = format!("{key}.{nested}");
    let Some(n) = member_named(text, span, nested, &label)? else {
        return Ok(new_member(text, span, &[nested], ('[', ']'), item));
    };
    let Some(serde_json::Value::Array(items)) = inner.get(nested) else {
        return Err(format!("`{label}` is not a JSON list anamn can add to"));
    };
    if !text[n.value_start..].starts_with('[') {
        return Err(format!("`{label}` does not hold a JSON list"));
    }
    if let Some(found) = items.iter().find(|i| runs_marker(i, marker)) {
        return Err(format!(
            "`{label}` already holds an anamn entry anamn did not write ({found}); \
             remove it or keep it and skip wiring"
        ));
    }
    let lclose = matching(text, n.value_start, b'[', b']')
        .ok_or_else(|| format!("the `{label}` list is not closed"))?;
    let nl = newline_of(text);
    let indent = format!("{}  ", line_prefix(text, lclose));
    if items.is_empty() {
        return Ok(Insert {
            at: n.value_start + 1,
            text: format!("{nl}{indent}{item}{nl}{}", line_prefix(text, n.value_start)),
        });
    }
    Ok(Insert {
        at: last_item_end(text, lclose),
        text: format!(",{nl}{indent}{item}"),
    })
}

/// Append `item` (a JSON value, already serialised) to the list at `path` —
/// dsh's `dsh.profile.bundles` (#401) — creating whichever objects and the
/// list are absent. An item already equal to it is refused, never merged:
/// the harness would load it twice.
pub fn json_value_list_insert(text: &str, path: &[&str], item: &str) -> Result<Insert, Refuse> {
    still_json(text, value_list_insert(text, path, item)?)
}

/// Whether the list at `path` already holds an item equal to `item` (a JSON
/// value, serialised): the owner's own copy of a rule (#425), which install
/// counts as satisfied rather than adding a second. A config that does not
/// parse, or a path that is not a list, holds nothing; the insert reports
/// those.
pub fn json_list_holds(text: &str, path: &[&str], item: &str) -> bool {
    let Ok(ours) = serde_json::from_str::<serde_json::Value>(item) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&strip_jsonc(text))
        .ok()
        .and_then(|v| path.iter().try_fold(v, |v, key| v.get(*key).cloned()))
        .is_some_and(|v| v.as_array().is_some_and(|items| items.contains(&ours)))
}

fn value_list_insert(text: &str, path: &[&str], item: &str) -> Result<Insert, Refuse> {
    let ours: serde_json::Value =
        serde_json::from_str(item).map_err(|e| format!("the item is not JSON ({e})"))?;
    let (first, _) = path
        .split_first()
        .ok_or_else(|| "an empty list path".to_string())?;
    let root = json_root(text, first)?;
    let mut span = root.span;
    let mut held = serde_json::Value::Object(root.map);
    for (depth, key) in path.iter().enumerate() {
        let here = path[..=depth].join(".");
        let Some(m) = member_named(text, span, key, &here)? else {
            return Ok(new_member(text, span, &path[depth..], ('[', ']'), item));
        };
        held = held.get(*key).cloned().unwrap_or_default();
        if depth + 1 < path.len() {
            let Some(inner) = held.as_object() else {
                return Err(format!(
                    "`{here}` is not a JSON object (anamn only adds a list to one)"
                ));
            };
            if !text[m.value_start..].starts_with('{') {
                return Err(format!("`{here}` does not hold a JSON object"));
            }
            let close = matching(text, m.value_start, b'{', b'}')
                .ok_or_else(|| format!("the `{here}` object is not closed"))?;
            span = Span {
                open: m.value_start,
                close,
                empty: inner.is_empty(),
            };
            continue;
        }
        let Some(items) = held.as_array() else {
            return Err(format!("`{here}` is not a JSON list anamn can add to"));
        };
        if !text[m.value_start..].starts_with('[') {
            return Err(format!("`{here}` does not hold a JSON list"));
        }
        if items.contains(&ours) {
            return Err(format!(
                "`{here}` already holds {item}, which anamn did not write; \
                 remove it or keep it and skip wiring"
            ));
        }
        let lclose = matching(text, m.value_start, b'[', b']')
            .ok_or_else(|| format!("the `{here}` list is not closed"))?;
        let nl = newline_of(text);
        let indent = format!("{}  ", line_prefix(text, lclose));
        if items.is_empty() {
            return Ok(Insert {
                at: m.value_start + 1,
                text: format!("{nl}{indent}{item}{nl}{}", line_prefix(text, m.value_start)),
            });
        }
        return Ok(Insert {
            at: last_item_end(text, lclose),
            text: format!(",{nl}{indent}{item}"),
        });
    }
    Err("an empty list path".to_string())
}

/// Whether a hook item's `command` runs `marker` itself, or a script named
/// after it (`anamn-recall.sh`): a word whose file name is the marker or
/// starts with `marker-`. A path that merely passes through a directory of
/// that name (a checkout called `anamn`) does not count.
fn runs_marker(item: &serde_json::Value, marker: &str) -> bool {
    let Some(command) = item.get("command").and_then(serde_json::Value::as_str) else {
        return false;
    };
    command.split_whitespace().any(|word| {
        let word = word.trim_matches(['\'', '"']).to_lowercase();
        let name = word.rsplit('/').next().unwrap_or_default();
        name == marker || name.starts_with(&format!("{marker}-"))
    })
}

/// Take the one item equal to `value` out of the list at `path` with the
/// comma that joined it to a neighbour, and nothing else; a list it was
/// alone in is left as `[]`. Used where another tool rewrote a shared config
/// (cursor's `hooks.json`, #401), so there is no exact text to take back.
pub fn json_list_remove(
    text: &str,
    path: &[&str],
    value: &serde_json::Value,
) -> Result<String, Refuse> {
    let not_object = || "the config's top level is not a JSON object".to_string();
    let label = path.join(".");
    let (holder, parents) = path
        .split_last()
        .ok_or_else(|| "an empty list path".to_string())?;
    let mut open = first_structural(text, b'{').ok_or_else(not_object)?;
    let mut close = matching(text, open, b'{', b'}').ok_or_else(not_object)?;
    for (depth, step) in parents.iter().chain(std::iter::once(holder)).enumerate() {
        let here = path[..=depth].join(".");
        let span = Span {
            open,
            close,
            empty: false,
        };
        let m = member_named(text, span, step, &here)?
            .ok_or_else(|| format!("`{here}` is not in the config"))?;
        let (opener, closer) = if depth + 1 == path.len() {
            (b'[', b']')
        } else {
            (b'{', b'}')
        };
        if text.as_bytes().get(m.value_start) != Some(&opener) {
            return Err(format!("`{here}` does not hold the JSON it should"));
        }
        open = m.value_start;
        close = matching(text, open, opener, closer)
            .ok_or_else(|| format!("`{here}` is not closed"))?;
    }
    let items = json_elements(text, open, close)?;
    let ours: Vec<usize> = (0..items.len())
        .filter(|&i| {
            serde_json::from_str::<serde_json::Value>(&strip_jsonc(&text[items[i].0..items[i].1]))
                .is_ok_and(|v| &v == value)
        })
        .collect();
    let at = match ours[..] {
        [at] => at,
        [] => return Err(format!("our entry is not in `{label}`")),
        _ => {
            return Err(format!(
                "our entry appears {} times in `{label}`",
                ours.len()
            ));
        }
    };
    let (from, to) = if at > 0 {
        (items[at - 1].1, items[at].1)
    } else if let Some(next) = items.get(1) {
        (items[at].0, next.0)
    } else {
        (open + 1, close)
    };
    let out = format!("{}{}", &text[..from], &text[to..]);
    serde_json::from_str::<serde_json::Value>(&strip_jsonc(&out)).map_err(|e| {
        format!("taking our entry out of `{label}` would leave it unparseable ({e})")
    })?;
    Ok(out)
}

/// The `(start, end)` of each element of the list opened at `open` (a `[`).
fn json_elements(text: &str, open: usize, close: usize) -> Result<Vec<(usize, usize)>, Refuse> {
    let mut out = Vec::new();
    let mut i = open + 1;
    loop {
        i = skip_ws(text, i);
        if i >= close {
            break;
        }
        if text.as_bytes()[i] == b',' {
            i += 1;
            continue;
        }
        let end = skip_value(text, i)?;
        out.push((i, end));
        i = end;
    }
    Ok(out)
}

/// The insertion, only if the file still parses with it: a comma placed after
/// a trailing `// comment` would land inside it, and a config the harness can
/// no longer read is worse than a refusal.
fn still_json(text: &str, insert: Insert) -> Result<Insert, Refuse> {
    match serde_json::from_str::<serde_json::Value>(&strip_jsonc(&insert.apply(text))) {
        Ok(_) => Ok(insert),
        Err(_) => Err(
            "a comment after the last entry leaves no safe place to add ours; \
             move the comment, then run --install again"
                .to_string(),
        ),
    }
}

fn member_insert(text: &str, path: &[&str], item: &str, marker: &str) -> Result<Insert, Refuse> {
    let Some((first, _)) = path.split_first() else {
        return Err("an empty member path".to_string());
    };
    let root = json_root(text, first)?;
    let nl = newline_of(text);
    let mut span = root.span;
    let mut map = &root.map;
    let mut found = root.found;
    for (depth, key) in path.iter().enumerate() {
        let label = path[..=depth].join(".");
        let Some(m) = found else {
            return Ok(new_member(text, span, &path[depth..], ('{', '}'), item));
        };
        let Some(serde_json::Value::Object(inner)) = map.get(*key) else {
            return Err(format!(
                "`{label}` is not a JSON object (anamn only adds a member to one)"
            ));
        };
        if !text[m.value_start..].starts_with('{') {
            return Err(format!("`{label}` does not hold a JSON object"));
        }
        let close = matching(text, m.value_start, b'{', b'}')
            .ok_or_else(|| format!("the `{label}` object is not closed"))?;
        span = Span {
            open: m.value_start,
            close,
            empty: inner.is_empty(),
        };
        map = inner;
        let next = path.get(depth + 1).copied();
        foreign_member(map, next, &label, marker)?;
        found = match next {
            Some(next) => member_named(text, span, next, &format!("{label}.{next}"))?,
            None => None,
        };
    }
    // Members sit one level in from the brace's own line.
    let item_indent = format!("{}  ", line_prefix(text, span.close));
    if span.empty {
        let here = line_prefix(text, span.open);
        return Ok(Insert {
            at: span.open + 1,
            text: format!("{nl}{item_indent}{item}{nl}{here}"),
        });
    }
    Ok(Insert {
        at: last_item_end(text, span.close),
        text: format!(",{nl}{item_indent}{item}"),
    })
}

/// Refuse a member of the object at `label` that is anamn's server under a
/// name or a shape anamn did not write. `skip` is the next key on the path:
/// the object that holds the servers, not a server.
pub fn foreign_member(
    members: &serde_json::Map<String, serde_json::Value>,
    skip: Option<&str>,
    label: &str,
    marker: &str,
) -> Result<(), Refuse> {
    for (name, value) in members
        .iter()
        .filter(|(name, _)| Some(name.as_str()) != skip)
    {
        if name.to_lowercase().contains(marker) {
            return Err(format!(
                "`{label}` already holds a server named {name:?} that anamn did not write; \
                 remove it or keep it and skip wiring"
            ));
        }
        // `command` is a string, or (in some clients) the whole argv.
        let argv: Vec<&str> = match value.get("command") {
            Some(serde_json::Value::String(c)) => c.split_whitespace().collect(),
            Some(serde_json::Value::Array(argv)) => {
                argv.iter().filter_map(|a| a.as_str()).collect()
            }
            _ => Vec::new(),
        };
        let command = argv.join(" ");
        if runs(&argv, marker) {
            return Err(format!(
                "`{label}` already runs anamn as {name:?} ({command:?}), which anamn did not \
                 write; remove it or keep it and skip wiring"
            ));
        }
    }
    Ok(())
}

/// Whether `argv` runs the program `marker`: its own name, or the one a
/// launcher such as `env` or `npx` runs. Only the program counts — an
/// argument that merely names `marker` (a script in a checkout of that name)
/// is not running it.
fn runs(argv: &[&str], marker: &str) -> bool {
    let name = |arg: &str| {
        arg.rsplit(['/', '\\'])
            .next()
            .unwrap_or(arg)
            .to_lowercase()
            .contains(marker)
    };
    match argv {
        [launcher, program, ..]
            if ["env", "npx", "bunx", "pnpx", "uvx"]
                .contains(&launcher.rsplit('/').next().unwrap_or(launcher)) =>
        {
            name(launcher) || name(program)
        }
        [program, ..] => name(program),
        [] => false,
    }
}

/// Where the member `key` sits in the object `span`, refusing a key that
/// appears more than once.
fn member_named(text: &str, span: Span, key: &str, label: &str) -> Result<Option<Member>, Refuse> {
    let found: Vec<Member> = json_members(text, span.open, span.close)?
        .into_iter()
        .filter(|m| json_key(text, m.start).as_deref() == Some(key))
        .collect();
    if found.len() > 1 {
        return Err(format!("`{label}` appears {} times", found.len()));
    }
    Ok(found.first().copied())
}

/// Where an object sits: its braces, and whether it has members.
#[derive(Clone, Copy)]
struct Span {
    open: usize,
    close: usize,
    empty: bool,
}

/// A config's root object, and where its member `key` sits.
struct Root {
    map: serde_json::Map<String, serde_json::Value>,
    span: Span,
    found: Option<Member>,
}

fn json_root(text: &str, key: &str) -> Result<Root, Refuse> {
    let bare = strip_jsonc(text);
    let parsed: serde_json::Value = serde_json::from_str(&bare)
        .map_err(|e| format!("the config does not parse as JSON: {e}"))?;
    let map = match parsed {
        serde_json::Value::Object(map) => map,
        _ => return Err("the config's top level is not a JSON object".to_string()),
    };
    let open = first_structural(text, b'{')
        .ok_or_else(|| "the config's top level is not a JSON object".to_string())?;
    let close = matching(text, open, b'{', b'}')
        .ok_or_else(|| "the config's top-level object is not closed".to_string())?;
    let members = json_members(text, open, close)?;
    let found: Vec<Member> = members
        .iter()
        .copied()
        .filter(|m| json_key(text, m.start).as_deref() == Some(key))
        .collect();
    if found.len() > 1 {
        return Err(format!(
            "`{key}` appears {} times at the top level",
            found.len()
        ));
    }
    Ok(Root {
        map,
        span: Span {
            open,
            close,
            empty: members.is_empty(),
        },
        found: found.first().copied(),
    })
}

/// A new member `"key": <open>item<close>` at the end of the object `span`,
/// one level in from its closing brace's line; with more than one key, each
/// one after the first is an object nested in the one before.
fn new_member(text: &str, span: Span, keys: &[&str], delims: (char, char), item: &str) -> Insert {
    let nl = newline_of(text);
    let member_indent = format!("{}  ", line_prefix(text, span.close));
    let member = nested(keys, delims, item, &member_indent, nl);
    if span.empty {
        Insert {
            at: span.open + 1,
            text: format!(
                "{nl}{member_indent}{member}{nl}{}",
                line_prefix(text, span.open)
            ),
        }
    } else {
        Insert {
            at: last_item_end(text, span.close),
            text: format!(",{nl}{member_indent}{member}"),
        }
    }
}

/// `"a": {` … `"b": <open>item<close>` … `}`, each level two spaces in.
fn nested(keys: &[&str], delims: (char, char), item: &str, indent: &str, nl: &str) -> String {
    let inner = format!("{indent}  ");
    let ((open, close), body) = match keys {
        [_] => (delims, item.to_string()),
        _ => (('{', '}'), nested(&keys[1..], delims, item, &inner, nl)),
    };
    let key = keys.first().copied().unwrap_or_default();
    format!("\"{key}\": {open}{nl}{inner}{body}{nl}{indent}{close}")
}

/// The offset just after the last non-whitespace byte before `end`, i.e. where
/// a comma belongs so it lands next to the previous element rather than after
/// the whitespace that precedes the closing bracket.
fn last_item_end(text: &str, end: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = end;
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    i
}

/// The top-level members of the object opened at `open` (a `{`).
fn json_members(text: &str, open: usize, close: usize) -> Result<Vec<Member>, Refuse> {
    let mut out = Vec::new();
    let mut i = open + 1;
    loop {
        i = skip_ws(text, i);
        if i >= close {
            break;
        }
        if text.as_bytes()[i] == b',' {
            i += 1;
            continue;
        }
        if text.as_bytes()[i] != b'"' {
            return Err(format!(
                "unexpected `{}` in the top-level object",
                text[i..].chars().next().unwrap_or('?')
            ));
        }
        let start = i;
        let after_key = skip_string(text, i)?;
        i = skip_ws(text, after_key);
        if text.as_bytes().get(i) != Some(&b':') {
            return Err("a top-level key is not followed by `:`".to_string());
        }
        i = skip_ws(text, i + 1);
        let value_start = i;
        let value_end = skip_value(text, i)?;
        out.push(Member { start, value_start });
        i = skip_ws(text, value_end);
    }
    Ok(out)
}

/// The decoded key of the member starting at `start` (a `"`).
fn json_key(text: &str, start: usize) -> Option<String> {
    let end = skip_string(text, start).ok()?;
    serde_json::from_str::<String>(&text[start..end]).ok()
}

/// Index of the first byte that is not whitespace and not a JSONC comment.
fn first_structural(text: &str, want: u8) -> Option<usize> {
    let i = skip_ws(text, 0);
    if text.as_bytes().get(i) == Some(&want) {
        Some(i)
    } else {
        None
    }
}

/// The index of the closer matching the opener at `open`.
fn matching(text: &str, open: usize, opener: u8, closer: u8) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_string(text, i).ok()?,
            b'/' => i = skip_comment(text, i)?,
            b if b == opener => {
                depth += 1;
                i += 1;
            }
            b if b == closer => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Skip over a JSON string starting at `i` (a `"`); returns the index after
/// the closing quote.
fn skip_string(text: &str, i: usize) -> Result<usize, Refuse> {
    let bytes = text.as_bytes();
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return Ok(j + 1),
            b'\n' => break,
            _ => j += 1,
        }
    }
    Err("a JSON string is not closed".to_string())
}

/// Skip over the value starting at `i`.
fn skip_value(text: &str, i: usize) -> Result<usize, Refuse> {
    let bytes = text.as_bytes();
    match bytes.get(i) {
        Some(b'"') => skip_string(text, i),
        Some(b'{') => matching(text, i, b'{', b'}')
            .map(|end| end + 1)
            .ok_or_else(|| "a JSON object is not closed".to_string()),
        Some(b'[') => matching(text, i, b'[', b']')
            .map(|end| end + 1)
            .ok_or_else(|| "a JSON array is not closed".to_string()),
        Some(_) => {
            let mut j = i;
            while j < bytes.len() && !matches!(bytes[j], b',' | b']' | b'}' | b'\n') {
                j += 1;
            }
            Ok(j)
        }
        None => Err("a JSON value is missing".to_string()),
    }
}

/// Whitespace and JSONC comments.
fn skip_ws(text: &str, mut i: usize) -> usize {
    let bytes = text.as_bytes();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'/' {
            match skip_comment(text, i) {
                Some(j) => i = j,
                None => return i,
            }
        } else {
            return i;
        }
    }
}

/// Skip one JSONC comment at `i` (a `/`), if there is one.
fn skip_comment(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    match bytes.get(i + 1) {
        Some(b'/') => {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                j += 1;
            }
            Some(j)
        }
        Some(b'*') => {
            let mut j = i + 2;
            while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                j += 1;
            }
            Some((j + 2).min(bytes.len()))
        }
        _ => None,
    }
}

/// `text` without its comments, for the parser that refuses them. Strings are
/// copied verbatim, so a `//` inside a value survives.
pub fn strip_jsonc(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let end = match skip_string(text, i) {
                    Ok(end) => end,
                    Err(_) => {
                        out.push_str(&text[i..]);
                        break;
                    }
                };
                out.push_str(&text[i..end]);
                i = end;
            }
            b'/' => match skip_comment(text, i) {
                Some(j) => {
                    // Keep the line ending so offsets stay on their line.
                    while i < j {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
                None => {
                    out.push('/');
                    i += 1;
                }
            },
            _ => {
                out.push(text[i..].chars().next().unwrap_or(' '));
                i += text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    out
}

// -------------------------------------------------------------------- YAML

/// Insert an item under the top-level `key` of a block-style YAML file.
///
/// For a list, `item` is the text that follows `- ` (`"<path>"` for a scalar
/// list, or `command: "<path>"` for a list of mappings). For a member, it is
/// the member's block (see [`Entry::Member`]). `marker` is the word that
/// marks anamn's own entries: an entry already under the key that names anamn
/// but is not this one is refused, never merged.
pub fn yaml_insert(
    text: &str,
    entry: Entry<'_>,
    item: &str,
    marker: &str,
) -> Result<Insert, Refuse> {
    let nl = newline_of(text);
    let lines = yaml_lines(text)?;
    let top: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.indent == 0 && l.key.is_some())
        .filter(|(_, l)| l.key.as_deref() == Some(entry_key(&entry)))
        .map(|(i, _)| i)
        .collect();
    if top.len() > 1 {
        return Err(format!(
            "`{}` appears {} times at the top level",
            entry_key(&entry),
            top.len()
        ));
    }
    let key = entry_key(&entry);
    match top.first() {
        None => {
            // A new top-level block, at the end of the file.
            let block = match entry {
                Entry::NestedList { nested, .. } => {
                    format!("{key}:{nl}  {nested}:{nl}    - {item}{nl}")
                }
                Entry::Member { .. } => format!("{key}:{nl}{}{nl}", indented(item, 2, nl)),
            };
            let blank_tail = text.is_empty()
                || text.ends_with("\n\n")
                || (nl == "\r\n" && text.ends_with("\n\r\n"));
            let lead = if blank_tail {
                String::new()
            } else if text.ends_with('\n') {
                nl.to_string()
            } else {
                format!("{nl}{nl}")
            };
            Ok(Insert {
                at: text.len(),
                text: format!("{lead}{block}"),
            })
        }
        Some(&line) => {
            if !lines[line].inline_value() {
                return Err(format!(
                    "`{key}` has an inline value (anamn only adds to a block list, never rewrites one)"
                ));
            }
            let (parent_end, child_indent) = key_block(&lines, line);
            let children = child_lines(&lines, line, parent_end, child_indent)?;
            let nested = match entry {
                Entry::NestedList { nested, .. } => nested,
                Entry::Member { .. } => {
                    return member_after(text, &lines, line, &children, child_indent, item, marker);
                }
            };
            for &c in &children {
                if lines[c].item {
                    return Err(format!(
                        "`{key}` is a list, not a mapping anamn can add `{nested}` to"
                    ));
                }
            }
            let nested_line = children
                .iter()
                .copied()
                .find(|&c| lines[c].key.as_deref() == Some(nested));
            let Some(nline) = nested_line else {
                return Ok(place(
                    text,
                    &lines,
                    children.last().copied().unwrap_or(line),
                    nl,
                    format!(
                        "{}{nested}:{nl}{}- {item}",
                        pad(child_indent),
                        pad(child_indent + 2)
                    ),
                ));
            };
            if !lines[nline].inline_value() {
                return Err(format!(
                    "`{nested}` has an inline value (anamn only adds to a block list)"
                ));
            }
            let (nend, item_indent) = key_block(&lines, nline);
            let items = child_lines(&lines, nline, nend, item_indent)?;
            for &c in &items {
                if lines[c].key.is_some() || !lines[c].item {
                    return Err(format!(
                        "`{nested}` is a mapping, not a block list anamn can add to"
                    ));
                }
                if lines[c].raw.to_lowercase().contains(marker) {
                    return Err(format!(
                        "`{nested}` already holds an anamn entry anamn did not write \
                                 ({}); remove it or keep it and skip wiring",
                        lines[c].raw.trim()
                    ));
                }
            }
            Ok(place(
                text,
                &lines,
                items.last().copied().unwrap_or(nline),
                nl,
                format!("{}- {item}", pad(item_indent)),
            ))
        }
    }
}

/// The lines that are *direct* children of `line`: same indent, each with its
/// own block skipped. A line indented past the first child's indent, or a
/// child indent that changes mid-block, is refused rather than guessed at.
fn child_lines(
    lines: &[Line],
    line: usize,
    end: usize,
    child_indent: usize,
) -> Result<Vec<usize>, Refuse> {
    let mut out = Vec::new();
    let mut i = line + 1;
    while i < end {
        if lines[i].blank || lines[i].comment {
            i += 1;
            continue;
        }
        if lines[i].indent < child_indent {
            return Err("the entries of a key are not at one indent".to_string());
        }
        if lines[i].indent > child_indent {
            return Err("a line is indented past the entries it belongs to".to_string());
        }
        out.push(i);
        i = entry_end(lines, i).max(i + 1);
    }
    Ok(out)
}

fn entry_key<'a>(entry: &Entry<'a>) -> &'a str {
    match entry {
        Entry::NestedList { key, .. } | Entry::Member { key } => key,
    }
}

/// Our member after the last of `children`, the members of the top-level key
/// at `line`, refusing a member that is anamn's server under a name or a
/// shape anamn did not write — the YAML twin of the JSON member check.
fn member_after(
    text: &str,
    lines: &[Line],
    line: usize,
    children: &[usize],
    child_indent: usize,
    item: &str,
    marker: &str,
) -> Result<Insert, Refuse> {
    let nl = newline_of(text);
    let key = lines[line].key.as_deref().unwrap_or_default();
    for &c in children {
        let Some(name) = lines[c].key.as_deref() else {
            return Err(format!(
                "`{key}` is a list, not a mapping anamn can add a server to"
            ));
        };
        if name.to_lowercase().contains(marker) {
            return Err(format!(
                "`{key}` already holds a server named {name:?} that anamn did not write; \
                 remove it or keep it and skip wiring"
            ));
        }
        // A flow mapping, an anchor or an alias has no block lines to read
        // what it runs from, so it is refused rather than passed as foreign.
        if lines[c].value.starts_with(['{', '[', '&', '*', '!']) {
            return Err(format!(
                "`{key}` holds a server {name:?} written inline ({}), so anamn cannot tell \
                 whether it runs anamn; write it as a block, then run --install again",
                lines[c].value
            ));
        }
        let argv = member_argv(lines, c);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        if runs(&argv, marker) {
            return Err(format!(
                "`{key}` already runs anamn as {name:?} ({:?}), which anamn did not \
                 write; remove it or keep it and skip wiring",
                argv.join(" ")
            ));
        }
    }
    Ok(place(
        text,
        lines,
        children.last().copied().unwrap_or(line),
        nl,
        indented(item, child_indent, nl),
    ))
}

/// What a YAML server member runs: its `command` split on whitespace, then
/// its `args` (a block list or a flow list of plain or quoted scalars).
fn member_argv(lines: &[Line], member: usize) -> Vec<String> {
    let end = entry_end(lines, member);
    let own = |k: &str| {
        (member + 1..end).find(|&i| {
            lines[i].key.as_deref() == Some(k)
                && !lines[i].item
                && lines[i].indent > lines[member].indent
        })
    };
    let mut argv: Vec<String> = own("command")
        .map(|i| scalar(&lines[i].value))
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if let Some(i) = own("args") {
        let flow = lines[i].value.trim();
        if let Some(inner) = flow.strip_prefix('[').and_then(|f| f.strip_suffix(']')) {
            argv.extend(inner.split(',').map(scalar).filter(|a| !a.is_empty()));
        } else {
            for l in &lines[i + 1..entry_end(lines, i)] {
                if l.item {
                    let raw = l.raw.trim_start_matches('-');
                    argv.push(scalar(strip_comment(raw)));
                }
            }
        }
    }
    argv
}

/// A plain or quoted YAML scalar's text, quotes removed.
fn scalar(raw: &str) -> String {
    let raw = raw.trim();
    for q in ['"', '\''] {
        if let Some(inner) = raw.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner.to_string();
        }
    }
    raw.to_string()
}

/// `block` (lines joined by `\n`) with every line indented by `by` spaces,
/// joined by `nl`.
fn indented(block: &str, by: usize, nl: &str) -> String {
    block
        .split('\n')
        .map(|l| format!("{}{l}", pad(by)))
        .collect::<Vec<_>>()
        .join(nl)
}

/// Whether the top-level `key` of a YAML config holds a member named
/// `marker` — our server, edited rather than removed. A file the splicer
/// cannot read is an error, not a no: the server may still be in it.
pub fn yaml_member_named(text: &str, key: &str, marker: &str) -> Result<bool, Refuse> {
    let lines = yaml_lines(text)?;
    for (i, _) in lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.indent == 0 && l.key.as_deref() == Some(key))
    {
        let (end, indent) = key_block(&lines, i);
        if child_lines(&lines, i, end, indent)?
            .iter()
            .any(|&c| lines[c].key.as_deref() == Some(marker))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The item indent when the block has no children of its own: the indent the
/// next line uses, else two spaces (YAML's convention).
fn block_child_indent(lines: &[Line], line: usize, end: usize) -> usize {
    for l in &lines[line + 1..end] {
        if l.blank || l.comment {
            continue;
        }
        return l.indent;
    }
    let own = lines[line].indent;
    lines
        .iter()
        .skip(line + 1)
        .find(|l| !l.blank && !l.comment)
        .map(|l| if l.indent > own { l.indent - own } else { 2 })
        .unwrap_or(2)
        .max(1)
}

/// Insert `body` (one or more lines, without a final newline) as new lines
/// right after the last line of `line`'s own block that is neither blank nor
/// a comment, so they read as part of it.
///
/// After a terminated line the body goes in front of the next line and carries
/// its own trailing newline. After the file's last line when it has no
/// newline, the body goes at the end with the newline *in front* instead, so
/// it is never glued onto that line and the file still ends as it did.
/// Either way the inserted text is one contiguous run, which is what makes
/// uninstall's removal exact.
fn place(text: &str, lines: &[Line], line: usize, nl: &str, body: String) -> Insert {
    let end = entry_end(lines, line);
    let mut last = if end > line + 1 { end - 1 } else { line };
    while last > line && (lines[last].blank || lines[last].comment) {
        last -= 1;
    }
    let anchor = &lines[last];
    if anchor.term == 0 {
        Insert {
            at: text.len(),
            text: format!("{nl}{body}"),
        }
    } else {
        Insert {
            at: anchor.end + anchor.term,
            text: format!("{body}{nl}"),
        }
    }
}

fn pad(indent: usize) -> String {
    " ".repeat(indent)
}

/// The end of `key`'s block and the indent of its entries.
fn key_block(lines: &[Line], key: usize) -> (usize, usize) {
    match compact_list(lines, key) {
        Some(end) => (end, lines[key].indent),
        None => {
            let end = block_end(lines, key);
            (end, block_child_indent(lines, key, end))
        }
    }
}

/// The first index of the line after everything that belongs to `line`,
/// including a list written at its own indent.
fn entry_end(lines: &[Line], line: usize) -> usize {
    compact_list(lines, line).unwrap_or_else(|| block_end(lines, line))
}

/// YAML lets a list under a key sit at the key's own indent (`key:\n- a`), so
/// the indent alone does not end that key's block. For such a key, the first
/// index after its run of items; `None` for any other line.
fn compact_list(lines: &[Line], key: usize) -> Option<usize> {
    if !lines[key].inline_value() {
        return None;
    }
    let own = lines[key].indent;
    let mut end = None;
    let mut i = key + 1;
    while i < lines.len() {
        let l = &lines[i];
        if l.blank || l.comment {
            i += 1;
            continue;
        }
        if l.indent != own || !l.item {
            break;
        }
        i = block_end(lines, i).max(i + 1);
        end = Some(i);
    }
    end
}

/// The first index of the line after the child block of `line`. A comment
/// does not end a block whatever its indent (YAML ignores it), so a server
/// after `# note` at column 0 is still under its key.
fn block_end(lines: &[Line], line: usize) -> usize {
    let own = lines[line].indent;
    let mut end = line + 1;
    for (i, l) in lines.iter().enumerate().skip(line + 1) {
        if l.comment {
            continue;
        }
        if l.blank {
            end = i + 1;
            continue;
        }
        if l.indent <= own {
            break;
        }
        end = i + 1;
    }
    end
}

/// One line of a block-style YAML file.
struct Line {
    /// The byte offset where the line's content ends: before its `\n`, and
    /// before the `\r` of a `\r\n`.
    end: usize,
    /// The length of the line's terminator: 2 for `\r\n`, 1 for `\n`, and 0
    /// for a last line with no newline.
    term: usize,
    indent: usize,
    /// The line's text after its indent, with trailing whitespace trimmed.
    raw: String,
    key: Option<String>,
    /// The value written after `key:` on the same line, comments removed and
    /// trimmed. Empty for a block key (`key:` alone).
    value: String,
    item: bool,
    blank: bool,
    comment: bool,
}

impl Line {
    /// `key:` with nothing after it on the line (a block, not an inline value).
    fn inline_value(&self) -> bool {
        self.key.is_some() && self.value.is_empty()
    }
}

/// Classify every line, refusing anything the splicer cannot read.
fn yaml_lines(text: &str) -> Result<Vec<Line>, Refuse> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    loop {
        let end = text[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(bytes.len());
        let raw = &text[start..end];
        let (raw, content_end, term) = match raw.strip_suffix('\r') {
            Some(raw) if end < bytes.len() => (raw, end - 1, 2),
            _ if end < bytes.len() => (raw, end, 1),
            _ => (raw.strip_suffix('\r').unwrap_or(raw), end, 0),
        };
        let indent_run = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        let leading = &raw[..indent_run];
        if leading.contains('\t') {
            return Err(format!(
                "line {} indents with a tab, which YAML does not allow for indentation",
                out.len() + 1
            ));
        }
        let trimmed = raw[indent_run..].trim_end();
        let comment = trimmed.starts_with('#');
        let blank = trimmed.is_empty();
        let (key, value, item) = if blank || comment {
            (None, String::new(), false)
        } else if let Some(rest) = trimmed.strip_prefix('-') {
            if !rest.is_empty() && !rest.starts_with(' ') {
                return Err(format!(
                    "line {} is not a `key:` or `- item` line anamn can read",
                    out.len() + 1
                ));
            }
            (None, String::new(), true)
        } else {
            match key_of(trimmed) {
                Some((k, v)) => (Some(k), v, false),
                None => {
                    return Err(format!(
                        "line {} is not a `key:` or `- item` line anamn can read",
                        out.len() + 1
                    ));
                }
            }
        };
        out.push(Line {
            end: content_end,
            term,
            indent: indent_run,
            raw: trimmed.to_string(),
            key,
            value,
            item,
            blank,
            comment,
        });
        if end >= bytes.len() {
            break;
        }
        start = end + 1;
    }
    Ok(out)
}

/// The key of a `key:` / `key: value` line and its value, comments removed.
/// `None` when the line is not a key at all (`key:value`, a flow collection).
fn key_of(line: &str) -> Option<(String, String)> {
    let (key, rest) = line.split_once(':')?;
    let key = key.trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return None;
    }
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    Some((key.to_string(), strip_comment(rest).trim().to_string()))
}

/// A YAML comment runs from a `#` that starts a token, outside quotes.
fn strip_comment(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
                    return &rest[..i];
                }
            }
        }
        i += 1;
    }
    rest
}

/// The indentation (as a string) of the line `at` sits on.
fn line_prefix(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &text[start..];
    let ws = line.len() - line.trim_start_matches([' ', '\t']).len();
    if ws == 0 { "" } else { &line[..ws] }
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "anamn";

    const HOOKS: Entry<'static> = Entry::NestedList {
        key: "hooks",
        nested: "pre_llm_call",
    };

    fn yaml(text: &str, entry: Entry<'_>, item: &str) -> Result<Insert, Refuse> {
        yaml_insert(text, entry, item, MARKER)
    }

    const SERVER: &str = "\"anamn\": {\"command\": \"anamn\", \"args\": [\"mcp\"]}";

    #[test]
    fn json_reads_jsonc_with_comments() {
        let before =
            "{\"mcpServers\": {\n  // why\n  \"fs\": {\"command\": \"npx\"} /* here */\n}}";
        let after = member(before).unwrap().apply(before);
        assert!(
            after.contains(&format!("/* here */,\n  {SERVER}")),
            "{after}"
        );
    }

    /// Taking a member out (#378) leaves every other byte: first, between,
    /// last and alone, at the top level and one in.
    #[test]
    fn json_member_remove_takes_out_the_member_and_one_comma() {
        let remove = |text: &str, path: &[&str]| json_member_remove(text, path, MARKER).unwrap();
        let a = "\"a\": {\n    \"x\": 1\n  }";
        let b = "\"b\": [\n    2\n  ]";
        let ours = "\"anamn\": {\n    \"c\": \"}\"\n  }";
        for (before, after) in [
            (
                format!("{{\n  {ours},\n  {a},\n  {b}\n}}"),
                format!("{{\n  {a},\n  {b}\n}}"),
            ),
            (
                format!("{{\n  {a},\n  {ours},\n  {b}\n}}"),
                format!("{{\n  {a},\n  {b}\n}}"),
            ),
            (
                format!("{{\n  {a},\n  {b},\n  {ours}\n}}"),
                format!("{{\n  {a},\n  {b}\n}}"),
            ),
            (format!("{{\n  {ours}\n}}"), "{}".to_string()),
        ] {
            assert_eq!(remove(&before, &[]), after);
        }
        let nested =
            "{\n  \"mcpServers\": {\n    \"anamn\": {},\n    \"fs\": {}\n  },\n  \"anamn\": 1\n}";
        assert_eq!(
            remove(nested, &["mcpServers"]),
            "{\n  \"mcpServers\": {\n    \"fs\": {}\n  },\n  \"anamn\": 1\n}"
        );
    }

    const CURSOR_ITEM: &str = "{\"command\": \"/h/.cursor/hooks/anamn-recall.sh\"}";

    #[test]
    fn json_list_insert_appends_to_cursors_hooks_in_every_shape() {
        let ins = |text: &str| {
            let out = json_list_insert(text, "hooks", "stop", CURSOR_ITEM, MARKER)
                .unwrap()
                .apply(text);
            let v: serde_json::Value = serde_json::from_str(&out).expect(&out);
            (out, v)
        };
        let ours: serde_json::Value = serde_json::from_str(CURSOR_ITEM).unwrap();
        // No `hooks` at all, then no event, an empty list and a full one.
        let (out, v) = ins("{\n  \"version\": 1\n}\n");
        assert_eq!(v["hooks"]["stop"], serde_json::json!([ours]), "{out}");
        assert_eq!(v["version"], 1);
        let (out, v) = ins(
            "{\n  \"hooks\": {\n    \"afterAgentResponse\": [{\"command\": \"orca\"}]\n  }\n}\n",
        );
        assert_eq!(v["hooks"]["stop"], serde_json::json!([ours]), "{out}");
        assert_eq!(v["hooks"]["afterAgentResponse"][0]["command"], "orca");
        let (out, v) = ins("{\"hooks\": {\"stop\": []}}");
        assert_eq!(v["hooks"]["stop"], serde_json::json!([ours]), "{out}");
        let (out, v) = ins(
            "{\n  \"hooks\": {\n    \"stop\": [\n      {\n        \"command\": \"orca\",\n        \"timeout\": 10\n      }\n    ]\n  },\n  \"version\": 1\n}\n",
        );
        assert_eq!(v["hooks"]["stop"][1], ours, "{out}");
        assert_eq!(v["hooks"]["stop"][0]["timeout"], 10);
        assert!(out.contains("      },\n      {\"command\""), "{out}");

        // An anamn item already there, or a shape that is not a list, is refused.
        let err = json_list_insert(
            "{\"hooks\": {\"stop\": [{\"command\": \"anamn hook capture\"}]}}",
            "hooks",
            "stop",
            CURSOR_ITEM,
            MARKER,
        )
        .unwrap_err();
        assert!(err.contains("already holds an anamn entry"), "{err}");
        // Our own script under another home is ours twice; a hook that only
        // lives in a checkout named anamn is someone else's.
        assert!(
            json_list_insert(
                "{\"hooks\": {\"stop\": [{\"command\": \"'/old/home/.cursor/hooks/anamn-capture.sh'\"}]}}",
                "hooks",
                "stop",
                CURSOR_ITEM,
                MARKER,
            )
            .is_err()
        );
        let mine = "{\"hooks\": {\"stop\": [{\"command\": \"sh ~/Codes/Projects/anamn/scripts/notify.sh\"}]}}";
        assert!(json_list_insert(mine, "hooks", "stop", CURSOR_ITEM, MARKER).is_ok());
        for text in ["{\"hooks\": []}", "{\"hooks\": {\"stop\": {}}}"] {
            assert!(
                json_list_insert(text, "hooks", "stop", CURSOR_ITEM, MARKER).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn json_value_list_insert_appends_to_dsh_bundles_in_every_shape() {
        const BUNDLES: &[&str] = &["dsh", "profile", "bundles"];
        let ins = |text: &str| {
            let out = json_value_list_insert(text, BUNDLES, "\"anamn\"")
                .unwrap()
                .apply(text);
            let v: serde_json::Value = serde_json::from_str(&out).expect(&out);
            (out, v)
        };
        // No `dsh`, no `profile`, no `bundles`, an empty list, a full one.
        let (out, v) = ins("{\n  \"name\": \"p\"\n}\n");
        assert_eq!(
            v["dsh"]["profile"]["bundles"],
            serde_json::json!(["anamn"]),
            "{out}"
        );
        let (out, v) = ins("{\"dsh\": {\"other\": 1}}");
        assert_eq!(
            v["dsh"]["profile"]["bundles"],
            serde_json::json!(["anamn"]),
            "{out}"
        );
        assert_eq!(v["dsh"]["other"], 1);
        let (out, v) = ins("{\"dsh\": {\"profile\": {}}}");
        assert_eq!(
            v["dsh"]["profile"]["bundles"],
            serde_json::json!(["anamn"]),
            "{out}"
        );
        let (out, v) = ins("{\"dsh\": {\"profile\": {\"bundles\": []}}}");
        assert_eq!(
            v["dsh"]["profile"]["bundles"],
            serde_json::json!(["anamn"]),
            "{out}"
        );
        let (out, v) = ins(
            "{\n  \"dsh\": {\n    \"profile\": {\n      \"bundles\": [\n        \"@deepseek-ai/dsh-base\",\n        \"dsh-web-search-searxng\"\n      ]\n    }\n  }\n}\n",
        );
        assert_eq!(
            v["dsh"]["profile"]["bundles"],
            serde_json::json!(["@deepseek-ai/dsh-base", "dsh-web-search-searxng", "anamn"])
        );
        assert!(
            out.contains("\"dsh-web-search-searxng\",\n        \"anamn\"\n      ]"),
            "{out}"
        );

        // The value already there, or a shape that is not the path, is refused.
        let err = json_value_list_insert(
            "{\"dsh\": {\"profile\": {\"bundles\": [\"anamn\"]}}}",
            BUNDLES,
            "\"anamn\"",
        )
        .unwrap_err();
        assert!(err.contains("already holds \"anamn\""), "{err}");
        for text in [
            "{\"dsh\": []}",
            "{\"dsh\": {\"profile\": \"web\"}}",
            "{\"dsh\": {\"profile\": {\"bundles\": {}}}}",
            "[]",
        ] {
            assert!(
                json_value_list_insert(text, BUNDLES, "\"anamn\"").is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn json_list_holds_finds_the_owners_own_copy_of_a_rule() {
        let path = ["permissions", "allow"];
        let item = r#""Bash(anamn *)""#;
        let held = "{\"permissions\": {\"allow\": [\"a\", \"Bash(anamn *)\"]}}";
        assert!(json_list_holds(held, &path, item));
        // Comments are the owner's to write.
        let jsonc = "{\n// mine\n\"permissions\": {\"allow\": [\"Bash(anamn *)\"]}}";
        assert!(json_list_holds(jsonc, &path, item));
        for text in [
            "{}",
            "{\"permissions\": {\"allow\": [\"Bash(anamn)\"]}}",
            "{\"permissions\": {\"allow\": \"Bash(anamn *)\"}}",
            "{\"permissions\": {\"deny\": [\"Bash(anamn *)\"]}}",
            "not json",
        ] {
            assert!(!json_list_holds(text, &path, item), "{text}");
        }
    }

    #[test]
    fn json_list_remove_takes_only_our_item_whatever_the_layout() {
        let ours: serde_json::Value = serde_json::from_str(CURSOR_ITEM).unwrap();
        let rm = |text: &str| json_list_remove(text, &["hooks", "stop"], &ours);
        // Reflowed the way `JSON.stringify(_, null, 2)` writes it.
        let text = "{\n  \"hooks\": {\n    \"stop\": [\n      {\n        \"command\": \"orca\"\n      },\n      {\n        \"command\": \"/h/.cursor/hooks/anamn-recall.sh\"\n      }\n    ]\n  }\n}\n";
        let out = rm(text).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["hooks"]["stop"],
            serde_json::json!([{"command": "orca"}]),
            "{out}"
        );
        // First of two, and alone.
        let out = rm("{\"hooks\": {\"stop\": [{\"command\": \"/h/.cursor/hooks/anamn-recall.sh\"}, {\"command\": \"orca\"}]}}").unwrap();
        assert_eq!(out, "{\"hooks\": {\"stop\": [{\"command\": \"orca\"}]}}");
        let out =
            rm("{\"hooks\": {\"stop\": [ {\"command\":\"/h/.cursor/hooks/anamn-recall.sh\"} ]}}")
                .unwrap();
        assert_eq!(out, "{\"hooks\": {\"stop\": []}}");
        // Not there, twice, or an edited value: refused.
        assert!(rm("{\"hooks\": {\"stop\": [{\"command\": \"orca\"}]}}").is_err());
        assert!(
            rm(&format!(
                "{{\"hooks\": {{\"stop\": [{CURSOR_ITEM}, {CURSOR_ITEM}]}}}}"
            ))
            .is_err()
        );
        assert!(rm("{\"hooks\": {\"stop\": [{\"command\": \"/h/.cursor/hooks/anamn-recall.sh\", \"timeout\": 9}]}}").is_err());
    }

    #[test]
    fn json_member_remove_refuses_what_it_cannot_place() {
        let err = json_member_remove("{\"a\": 1}", &[], MARKER).unwrap_err();
        assert!(err.contains("not in the config"), "{err}");
        let err = json_member_remove("{\"anamn\": 1, \"anamn\": 2}", &[], MARKER).unwrap_err();
        assert!(err.contains("2 times"), "{err}");
        let err = json_member_remove("{\"mcpServers\": []}", &["mcpServers"], MARKER).unwrap_err();
        assert!(err.contains("does not hold a JSON object"), "{err}");
    }

    #[test]
    fn json_refuses_a_file_that_does_not_parse() {
        let err = member("{\n  \"mcpServers\": {,}\n}\n").unwrap_err();
        assert!(err.contains("does not parse"), "{err}");
    }

    /// A config the harness reads beside the one anamn wires: our server there,
    /// by name or by what it runs, at any depth on the path, is refused; a
    /// server of someone else's, or none, is not.
    #[test]
    fn json_member_foreign_finds_our_server_in_another_config() {
        let path = &["mcp", "servers"];
        for clean in [
            "{}",
            "{\"mcp\": {\"servers\": {\"fs\": {\"command\": [\"npx\", \"fs\"]}}}}",
            "{\"share\": \"disabled\"}",
            "{\"share\": ",
        ] {
            assert_eq!(json_member_foreign(clean, path, MARKER), Ok(()), "{clean}");
        }
        for (ours, why) in [
            (
                "{\"mcp\": {\"servers\": {\"anamn\": {\"command\": [\"anamn\", \"mcp\"]}}}}",
                "a server named \"anamn\"",
            ),
            (
                "{\"mcp\": {\"anamn\": {\"command\": [\"anamn\", \"mcp\"]}}}",
                "a server named \"anamn\"",
            ),
            (
                "{\"mcp\": {\"servers\": {\"m\": {\"command\": [\"anamn\", \"mcp\"]}}}}",
                "already runs anamn as \"m\"",
            ),
            (
                "{\"mcp\": {\"servers\": {\"anamn\": {\"command\": [\"anamn\"],},}}}",
                "does not parse",
            ),
        ] {
            let err = json_member_foreign(ours, path, MARKER).unwrap_err();
            assert!(err.contains(why), "{ours}: {err}");
        }
    }

    fn member(text: &str) -> Result<Insert, Refuse> {
        json_member_insert(text, &["mcpServers"], SERVER, MARKER)
    }

    #[test]
    fn json_adds_a_member_after_the_last_one() {
        let before =
            "{\n  \"mcpServers\": {\n    \"fs\": {\"command\": \"npx\"}\n  },\n  \"b\": 2\n}\n";
        let insert = member(before).unwrap();
        assert_eq!(insert.text, format!(",\n    {SERVER}"));
        let after = insert.apply(before);
        let parsed: serde_json::Value = serde_json::from_str(&after).unwrap();
        assert_eq!(parsed["mcpServers"]["anamn"]["args"][0], "mcp");
        assert_eq!(parsed["mcpServers"]["fs"]["command"], "npx");
        assert_eq!(after.replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn json_fills_an_empty_object_on_its_own_lines() {
        let before = "{\n  \"$schema\": \"x\",\n  \"mcpServers\": {}\n}\n";
        let after = member(before).unwrap().apply(before);
        assert_eq!(
            after,
            format!("{{\n  \"$schema\": \"x\",\n  \"mcpServers\": {{\n    {SERVER}\n  }}\n}}\n")
        );
    }

    #[test]
    fn json_creates_a_missing_object() {
        let before = "{\n  \"a\": 1\n}\n";
        let after = member(before).unwrap().apply(before);
        assert_eq!(
            after,
            format!("{{\n  \"a\": 1,\n  \"mcpServers\": {{\n    {SERVER}\n  }}\n}}\n")
        );
        let after = member("{}").unwrap().apply("{}");
        assert_eq!(
            after,
            format!("{{\n  \"mcpServers\": {{\n    {SERVER}\n  }}\n}}")
        );
    }

    #[test]
    fn json_refuses_an_anamn_member_it_did_not_write() {
        let err = member("{\"mcpServers\": {\"anamn\": {\"command\": \"x\"}}}").unwrap_err();
        assert!(err.contains("a server named \"anamn\""), "{err}");
        let err = member("{\"mcpServers\": {\"mem\": {\"command\": \"/bin/anamn\"}}}").unwrap_err();
        assert!(err.contains("already runs anamn as \"mem\""), "{err}");
        // An argument naming anamn is not a server running it: a filesystem
        // server rooted in an anamn checkout is fine.
        let argv = "{\"mcpServers\": {\"m\": {\"command\": [\"anamn\", \"mcp\"]}}}";
        assert!(
            member(argv)
                .unwrap_err()
                .contains("already runs anamn as \"m\"")
        );
        let fine = "{\"mcpServers\": {\"fs\": {\"command\": \"npx\", \"args\": [\"~/anamn\"]}}}";
        assert!(member(fine).is_ok());
        // Nor is an argument in the argv form, or a program that only lives
        // in a checkout of that name.
        let fine = "{\"mcpServers\": {\"n\": {\"command\": [\"node\", \"/p/anamn/notes.js\"]}}}";
        assert!(member(fine).is_ok());
        let fine = "{\"mcpServers\": {\"n\": {\"command\": \"/p/anamn/tools/run.sh\"}}}";
        assert!(member(fine).is_ok());
        // A launcher running it does count.
        let via = "{\"mcpServers\": {\"m\": {\"command\": [\"env\", \"anamn\", \"mcp\"]}}}";
        assert!(
            member(via)
                .unwrap_err()
                .contains("already runs anamn as \"m\"")
        );
    }

    #[test]
    fn json_refuses_rather_than_comma_a_trailing_line_comment() {
        let before = "{\"mcpServers\": {\n  \"fs\": {\"command\": \"npx\"} // note\n}}";
        let err = member(before).unwrap_err();
        assert!(err.contains("comment after the last entry"), "{err}");
    }

    fn nested_member(text: &str) -> Result<Insert, Refuse> {
        json_member_insert(text, &["mcp", "servers"], SERVER, MARKER)
    }

    #[test]
    fn json_creates_every_missing_object_on_a_member_path() {
        let before = "{\n  \"a\": 1\n}\n";
        let after = nested_member(before).unwrap().apply(before);
        assert_eq!(
            after,
            format!(
                "{{\n  \"a\": 1,\n  \"mcp\": {{\n    \"servers\": {{\n      {SERVER}\n    }}\n  }}\n}}\n"
            )
        );
        let before = "{\n  \"mcp\": {\n    \"fs\": {\"command\": [\"npx\"]}\n  }\n}\n";
        let insert = nested_member(before).unwrap();
        assert_eq!(
            insert.text,
            format!(",\n    \"servers\": {{\n      {SERVER}\n    }}")
        );
        assert_eq!(insert.apply(before).replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn json_adds_to_the_object_at_the_end_of_a_member_path() {
        let before = "{\n  \"mcp\": {\n    \"servers\": {\n      \"fs\": {}\n    }\n  }\n}\n";
        let insert = nested_member(before).unwrap();
        assert_eq!(insert.text, format!(",\n      {SERVER}"));
        let parsed: serde_json::Value = serde_json::from_str(&insert.apply(before)).unwrap();
        assert_eq!(parsed["mcp"]["servers"]["anamn"]["args"][0], "mcp");
    }

    #[test]
    fn json_refuses_our_server_anywhere_along_a_member_path() {
        // opencode still loads a server straight under `mcp`.
        let err = nested_member("{\"mcp\": {\"anamn\": {\"command\": [\"anamn\"]}}}").unwrap_err();
        assert!(
            err.contains("`mcp` already holds a server named \"anamn\""),
            "{err}"
        );
        let err = nested_member("{\"mcp\": {\"servers\": {\"m\": {\"command\": [\"anamn\"]}}}}")
            .unwrap_err();
        assert!(
            err.contains("`mcp.servers` already runs anamn as \"m\""),
            "{err}"
        );
        // The root is the harness's own settings, not a server list.
        assert!(nested_member("{\"anamn-notes\": true}").is_ok());
        let err = nested_member("{\"mcp\": {\"servers\": []}}").unwrap_err();
        assert!(err.contains("`mcp.servers` is not a JSON object"), "{err}");
    }

    #[test]
    fn json_refuses_a_key_that_is_not_an_object() {
        let err = member("{\"mcpServers\": []}").unwrap_err();
        assert!(err.contains("not a JSON object"), "{err}");
    }

    #[test]
    fn yaml_adds_a_new_top_level_key_at_the_end_of_the_file() {
        let before = "model:\n  default: x\n_config_version: 50\n";
        let insert = yaml(before, HOOKS, "command: \"/new\"").unwrap();
        assert_eq!(
            insert.apply(before),
            "model:\n  default: x\n_config_version: 50\n\nhooks:\n  pre_llm_call:\n    - command: \"/new\"\n"
        );
        let back = insert.apply(before).replacen(&insert.text, "", 1);
        assert_eq!(back, before);
    }

    #[test]
    fn yaml_adds_a_nested_key_to_an_existing_mapping() {
        let before = "hooks:\n  post_tool_call:\n    - command: \"~/bin/n.sh\"\nmodel: x\n";
        let insert = yaml(
            before,
            Entry::NestedList {
                key: "hooks",
                nested: "pre_llm_call",
            },
            "command: \"/tmp/anamn-recall.py\"",
        )
        .unwrap();
        assert_eq!(
            insert.apply(before),
            "hooks:\n  post_tool_call:\n    - command: \"~/bin/n.sh\"\n  pre_llm_call:\n    - command: \"/tmp/anamn-recall.py\"\nmodel: x\n"
        );
    }

    #[test]
    fn yaml_appends_to_an_existing_nested_list() {
        let before = "hooks:\n  pre_llm_call:\n    - command: \"/old\"\n  other: 1\n";
        let insert = yaml(
            before,
            Entry::NestedList {
                key: "hooks",
                nested: "pre_llm_call",
            },
            "command: \"/new\"",
        )
        .unwrap();
        assert_eq!(
            insert.apply(before),
            "hooks:\n  pre_llm_call:\n    - command: \"/old\"\n    - command: \"/new\"\n  other: 1\n"
        );
    }

    #[test]
    fn yaml_refuses_a_tab_indent() {
        let err = yaml("model:\n\tdefault: x\n", HOOKS, "command: \"/new\"").unwrap_err();
        assert!(err.contains("tab"), "{err}");
    }

    #[test]
    fn yaml_refuses_a_flow_list() {
        for before in ["hooks: [a, b]\n", "hooks:\n  pre_llm_call: [a, b]\n"] {
            let err = yaml(before, HOOKS, "command: \"/new\"").unwrap_err();
            assert!(err.contains("inline value"), "{before:?}: {err}");
        }
    }

    #[test]
    fn yaml_refuses_a_duplicate_key() {
        let err = yaml(
            "hooks:\n  a: 1\nhooks:\n  b: 2\n",
            HOOKS,
            "command: \"/new\"",
        )
        .unwrap_err();
        assert!(err.contains("appears 2 times"), "{err}");
    }

    #[test]
    fn yaml_refuses_a_mapping_where_a_list_is_expected() {
        let err = yaml(
            "hooks:\n  pre_llm_call:\n    key: value\n",
            HOOKS,
            "command: \"/new\"",
        )
        .unwrap_err();
        assert!(err.contains("is a mapping, not a block list"), "{err}");
    }

    #[test]
    fn yaml_adds_a_nested_key_after_a_last_line_with_no_newline() {
        let before = "hooks:\n  post_tool_call:\n    - command: \"/n\"";
        let insert = yaml(
            before,
            Entry::NestedList {
                key: "hooks",
                nested: "pre_llm_call",
            },
            "command: \"/new\"",
        )
        .unwrap();
        let after = insert.apply(before);
        assert_eq!(
            after,
            "hooks:\n  post_tool_call:\n    - command: \"/n\"\n  pre_llm_call:\n    - command: \"/new\""
        );
        assert_eq!(after.replacen(&insert.text, "", 1), before);
    }

    /// CRLF: the item goes after the whole `\r\n`, never between its two bytes,
    /// and uses the file's own line ending.
    #[test]
    fn yaml_appends_to_a_crlf_list() {
        let before = "v: 2\r\nhooks:\r\n  pre_llm_call:\r\n    - command: \"/old\"\r\nmodel: x\r\n";
        let insert = yaml(before, HOOKS, "command: \"/new\"").unwrap();
        let after = insert.apply(before);
        assert_eq!(
            after,
            "v: 2\r\nhooks:\r\n  pre_llm_call:\r\n    - command: \"/old\"\r\n    - command: \"/new\"\r\nmodel: x\r\n"
        );
        assert_eq!(after.replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn yaml_appends_to_a_crlf_list_with_no_final_newline() {
        let before = "hooks:\r\n  pre_llm_call:\r\n    - command: \"/old\"";
        let insert = yaml(before, HOOKS, "command: \"/new\"").unwrap();
        let after = insert.apply(before);
        assert_eq!(
            after,
            "hooks:\r\n  pre_llm_call:\r\n    - command: \"/old\"\r\n    - command: \"/new\""
        );
        assert_eq!(after.replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn yaml_appends_to_a_nested_list_at_its_keys_own_indent() {
        let before = "hooks:\n  pre_llm_call:\n  - command: \"/old\"\n  other: 1\n";
        let insert = yaml(
            before,
            Entry::NestedList {
                key: "hooks",
                nested: "pre_llm_call",
            },
            "command: \"/new\"",
        )
        .unwrap();
        assert_eq!(
            insert.apply(before),
            "hooks:\n  pre_llm_call:\n  - command: \"/old\"\n  - command: \"/new\"\n  other: 1\n"
        );
    }

    #[test]
    fn yaml_adds_a_nested_key_after_a_sibling_list_at_its_keys_own_indent() {
        let before = "hooks:\n  post_tool_call:\n  - command: \"/n\"\nmodel: x\n";
        let insert = yaml(
            before,
            Entry::NestedList {
                key: "hooks",
                nested: "pre_llm_call",
            },
            "command: \"/new\"",
        )
        .unwrap();
        assert_eq!(
            insert.apply(before),
            "hooks:\n  post_tool_call:\n  - command: \"/n\"\n  pre_llm_call:\n    - command: \"/new\"\nmodel: x\n"
        );
    }

    #[test]
    fn yaml_refuses_a_list_at_its_keys_own_indent_where_a_mapping_is_expected() {
        let before = "hooks:\n- a\n";
        let entry = Entry::NestedList {
            key: "hooks",
            nested: "pre_llm_call",
        };
        assert!(yaml(before, entry, "command: \"/new\"").is_err());
    }

    const SERVERS: Entry<'static> = Entry::Member { key: "mcp_servers" };

    /// The member as `item_text` writes it: relative indent, `\n` between
    /// lines, no final newline.
    const OURS: &str = "anamn:\n  command: anamn\n  args:\n    - mcp";

    #[test]
    fn yaml_member_adds_a_new_top_level_key_at_the_end_of_the_file() {
        let before = "model:\n  default: x\n";
        let insert = yaml(before, SERVERS, OURS).unwrap();
        assert_eq!(
            insert.apply(before),
            "model:\n  default: x\n\nmcp_servers:\n  anamn:\n    command: anamn\n    args:\n      - mcp\n"
        );
        assert_eq!(insert.apply(before).replacen(&insert.text, "", 1), before);
        let fresh = yaml("", SERVERS, OURS).unwrap();
        assert_eq!(
            fresh.text,
            "mcp_servers:\n  anamn:\n    command: anamn\n    args:\n      - mcp\n"
        );
    }

    #[test]
    fn yaml_member_goes_after_the_last_server_at_its_indent() {
        let before = "mcp_servers:\n    scarf:\n        command: /x/scarf   # theirs\n        args:\n          - '--home'\n\nhooks: {}\n";
        let insert = yaml(before, SERVERS, OURS).unwrap();
        assert_eq!(
            insert.apply(before),
            "mcp_servers:\n    scarf:\n        command: /x/scarf   # theirs\n        args:\n          - '--home'\n    anamn:\n      command: anamn\n      args:\n        - mcp\n\nhooks: {}\n"
        );
        assert_eq!(insert.apply(before).replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn yaml_member_fills_an_empty_block_key_and_keeps_crlf() {
        let before = "mcp_servers:\r\nmodel: x\r\n";
        let insert = yaml(before, SERVERS, OURS).unwrap();
        assert_eq!(
            insert.apply(before),
            "mcp_servers:\r\n  anamn:\r\n    command: anamn\r\n    args:\r\n      - mcp\r\nmodel: x\r\n"
        );
    }

    #[test]
    fn yaml_member_refuses_our_server_under_its_name_or_another() {
        let named = "mcp_servers:\n  anamn:\n    command: /me/anamn-dev\n";
        let err = yaml(named, SERVERS, OURS).unwrap_err();
        assert!(err.contains("a server named \"anamn\""), "{err}");
        for runs in [
            "mcp_servers:\n  memory:\n    command: \"/opt/homebrew/bin/anamn\"\n",
            "mcp_servers:\n  memory:\n    command: env\n    args:\n      - ANAMN_HARNESS=x\n      - anamn\n",
            "mcp_servers:\n  memory:\n    command: npx\n    args: [anamn, mcp]\n",
        ] {
            let err = yaml(runs, SERVERS, OURS).unwrap_err();
            assert!(
                err.contains("already runs anamn as \"memory\""),
                "{runs}: {err}"
            );
        }
        // An argument naming anamn is not running it.
        let checkout =
            "mcp_servers:\n  docs:\n    command: node\n    args:\n      - /src/anamn/docs.js\n";
        assert!(yaml(checkout, SERVERS, OURS).is_ok());
    }

    #[test]
    fn yaml_member_refuses_shapes_it_cannot_add_to() {
        for (text, why) in [
            ("mcp_servers: {}\n", "inline value"),
            ("mcp_servers:\n  - name: x\n", "is a list"),
            (
                "mcp_servers:\n  a: 1\nmcp_servers:\n  b: 2\n",
                "appears 2 times",
            ),
        ] {
            let err = yaml(text, SERVERS, OURS).unwrap_err();
            assert!(err.contains(why), "{text:?}: {err}");
        }
    }

    #[test]
    fn yaml_member_named_finds_our_server_only_under_its_key() {
        let named = |text: &str| yaml_member_named(text, "mcp_servers", MARKER);
        assert_eq!(named("mcp_servers:\n  anamn:\n    command: x\n"), Ok(true));
        assert_eq!(
            named("mcp_servers:\n  other:\n    command: anamn\n"),
            Ok(false)
        );
        assert_eq!(named("hooks:\n  anamn:\n    x: 1\n"), Ok(false));
        assert_eq!(
            named("mcp_servers:\n  other:\n    anamn:\n      x: 1\n"),
            Ok(false)
        );
        // Past a comment at the key's own indent, still under the key.
        assert_eq!(
            named("mcp_servers:\n  a:\n    command: x\n# note\n  anamn:\n    command: y\n"),
            Ok(true)
        );
        // What the splicer cannot read is not an answer of no (#304 review).
        assert!(named("mcp_servers:\n  a:\n    command: x\n anamn:\n").is_err());
        assert!(named("mcp_servers:\n\tanamn:\n").is_err());
    }

    #[test]
    fn yaml_member_sees_servers_past_a_comment_at_the_keys_indent() {
        let before = "mcp_servers:\n  a:\n    command: x\n# note\n  b:\n    command: /bin/anamn\n";
        let err = yaml(before, SERVERS, OURS).unwrap_err();
        assert!(err.contains("already runs anamn as \"b\""), "{err}");
        // And it goes after the last server, before a trailing comment.
        let before =
            "mcp_servers:\n  a:\n    command: x\n# note\n  b:\n    command: y\n# end\n\nmodel: x\n";
        let insert = yaml(before, SERVERS, OURS).unwrap();
        assert_eq!(
            insert.apply(before),
            "mcp_servers:\n  a:\n    command: x\n# note\n  b:\n    command: y\n  anamn:\n    command: anamn\n    args:\n      - mcp\n# end\n\nmodel: x\n"
        );
        assert_eq!(insert.apply(before).replacen(&insert.text, "", 1), before);
    }

    #[test]
    fn yaml_member_refuses_a_server_written_inline() {
        for text in [
            "mcp_servers:\n  mem: {command: \"/opt/bin/anamn\", args: [mcp]}\n",
            "mcp_servers:\n  mem: *shared\n",
            "mcp_servers:\n  mem: &shared\n    command: x\n",
        ] {
            let err = yaml(text, SERVERS, OURS).unwrap_err();
            assert!(err.contains("written inline"), "{text:?}: {err}");
        }
    }
}
