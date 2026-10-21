//! Text surgery for one TOML shape (#426): a table holding a key whose value
//! is an array of strings, grok's `[permission]` `allow = [..]`.
//!
//! Like the JSON and YAML splices, nothing here rewrites or reformats a file:
//! an insert is one byte range and its exact text, so the record can take it
//! back verbatim. The `toml` crate parses the file before and after to
//! validate it; the edit itself is made by hand on the text, because a
//! parse-and-serialise round trip would drop the owner's comments and layout.
//!
//! Only this shape is understood. A dotted key (`permission.allow = [..]`),
//! an inline table (`permission = { .. }`), a `[[permission]]` array of
//! tables, or an `allow` that is not an array of strings is refused with the
//! reason, and so is a file that does not parse.

use super::splice::{Insert, Refuse};

/// What a line-by-line scan of the file found, by byte offset.
enum Item {
    /// A `[table]` or `[[array]]` header.
    Header {
        path: Vec<String>,
        array: bool,
        line_end: usize,
        next: usize,
    },
    /// A `key = value` line, its value possibly spanning lines.
    Pair {
        key: Vec<String>,
        line_start: usize,
        value: usize,
        next: usize,
    },
}

/// Where the target list stands in the file.
enum Located {
    /// No `[table]` header: the table is appended.
    NoTable,
    /// The header is there, the key is not: the key goes under the header.
    NoKey { line_end: usize, next: usize },
    /// The key holds an array of strings.
    List(List),
}

struct List {
    /// The key's line starts here; its indent is the layout's.
    line_start: usize,
    /// Where the `[` is, and where the `]` is.
    open: usize,
    close: usize,
    /// The `(start, end)` of each element.
    elements: Vec<(usize, usize)>,
    /// The line after the whole `key = [..]` statement.
    next: usize,
}

/// The decoded string a TOML string literal holds.
fn string_value(raw: &str) -> Option<String> {
    let table: toml::Table = format!("v = {raw}").parse().ok()?;
    table.get("v")?.as_str().map(str::to_string)
}

fn parse(text: &str) -> Result<toml::Table, Refuse> {
    text.parse::<toml::Table>().map_err(|e| {
        let why = e
            .message()
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        format!("the file does not parse as TOML ({why})")
    })
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Where the line holding `from` ends (before its newline), and where the
/// next one starts.
fn eol(text: &str, from: usize) -> (usize, usize) {
    match text[from..].find('\n') {
        Some(at) => {
            let nl = from + at;
            let end = if nl > from && text.as_bytes()[nl - 1] == b'\r' {
                nl - 1
            } else {
                nl
            };
            (end, nl + 1)
        }
        None => (text.len(), text.len()),
    }
}

fn line_start_of(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn skip_inline(text: &str, mut i: usize) -> usize {
    while matches!(text.as_bytes().get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    i
}

/// Past spaces, newlines and comments.
fn skip_trivia(text: &str, mut i: usize) -> usize {
    loop {
        match text.as_bytes().get(i) {
            Some(b' ' | b'\t' | b'\r' | b'\n') => i += 1,
            Some(b'#') => i = eol(text, i).0,
            _ => return i,
        }
    }
}

fn unscannable() -> Refuse {
    "the file is not laid out in a way anamn can edit safely".to_string()
}

/// The end of the quoted string that opens at `i`.
fn skip_string(text: &str, i: usize) -> Result<usize, Refuse> {
    let bytes = text.as_bytes();
    let quote = bytes[i];
    let multi = bytes.get(i + 1) == Some(&quote) && bytes.get(i + 2) == Some(&quote);
    let mut j = i + if multi { 3 } else { 1 };
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if quote == b'"' => j += 2,
            b'\n' if !multi => return Err(unscannable()),
            c if c == quote => {
                if !multi {
                    return Ok(j + 1);
                }
                let run = bytes[j..].iter().take_while(|&&b| b == quote).count();
                if run >= 3 {
                    // Up to two quotes may sit just inside the closing three.
                    return Ok(j + run.min(5));
                }
                j += run;
            }
            _ => j += 1,
        }
    }
    Err(unscannable())
}

/// The elements of the array opened at `open`, and where it closes.
fn array_elements(text: &str, open: usize) -> Result<(Vec<(usize, usize)>, usize), Refuse> {
    let mut elements = Vec::new();
    let mut i = open + 1;
    loop {
        i = skip_trivia(text, i);
        match text.as_bytes().get(i) {
            None => return Err(unscannable()),
            Some(b']') => return Ok((elements, i)),
            Some(b',') => i += 1,
            Some(_) => {
                let end = skip_value(text, i)?;
                elements.push((i, end));
                i = end;
            }
        }
    }
}

fn skip_value(text: &str, i: usize) -> Result<usize, Refuse> {
    match text.as_bytes().get(i) {
        Some(b'"' | b'\'') => skip_string(text, i),
        Some(b'[') => Ok(array_elements(text, i)?.1 + 1),
        Some(b'{') => {
            let mut j = i + 1;
            loop {
                j = skip_trivia(text, j);
                match text.as_bytes().get(j) {
                    None => return Err(unscannable()),
                    Some(b'}') => return Ok(j + 1),
                    Some(b',') => j += 1,
                    Some(_) => {
                        let (_, after) = parse_key(text, j)?;
                        let after = skip_trivia(text, after);
                        if text.as_bytes().get(after) != Some(&b'=') {
                            return Err(unscannable());
                        }
                        j = skip_value(text, skip_trivia(text, after + 1))?;
                    }
                }
            }
        }
        Some(_) => {
            let mut j = i;
            while !matches!(
                text.as_bytes().get(j),
                None | Some(b',' | b']' | b'}' | b'#' | b'\n' | b'\r')
            ) {
                j += 1;
            }
            while j > i && matches!(text.as_bytes()[j - 1], b' ' | b'\t') {
                j -= 1;
            }
            if j == i { Err(unscannable()) } else { Ok(j) }
        }
        None => Err(unscannable()),
    }
}

/// A possibly dotted key at `i`, decoded, and where it ends.
fn parse_key(text: &str, mut i: usize) -> Result<(Vec<String>, usize), Refuse> {
    let mut parts = Vec::new();
    loop {
        i = skip_inline(text, i);
        let part = match text.as_bytes().get(i) {
            Some(b'"' | b'\'') => {
                let end = skip_string(text, i)?;
                let part = string_value(&text[i..end]).ok_or_else(unscannable)?;
                i = end;
                part
            }
            _ => {
                let start = i;
                while matches!(text.as_bytes().get(i), Some(c) if c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
                {
                    i += 1;
                }
                if i == start {
                    return Err(unscannable());
                }
                text[start..i].to_string()
            }
        };
        parts.push(part);
        i = skip_inline(text, i);
        if text.as_bytes().get(i) == Some(&b'.') {
            i += 1;
        } else {
            return Ok((parts, i));
        }
    }
}

/// Past the spaces and the comment that may end a statement's line: where
/// its text ends and the next line starts.
fn rest_of_line(text: &str, i: usize) -> Result<(usize, usize), Refuse> {
    let j = skip_inline(text, i);
    match text.as_bytes().get(j) {
        None | Some(b'\n' | b'#') => Ok(eol(text, j)),
        Some(b'\r') if text.as_bytes().get(j + 1) == Some(&b'\n') => Ok(eol(text, j)),
        _ => Err(unscannable()),
    }
}

fn scan(text: &str) -> Result<Vec<Item>, Refuse> {
    let mut items = Vec::new();
    let mut line_start = 0;
    while line_start < text.len() {
        let j = skip_inline(text, line_start);
        match text.as_bytes().get(j) {
            None => break,
            Some(b'\n' | b'\r' | b'#') => line_start = eol(text, j).1,
            Some(b'[') => {
                let array = text[j..].starts_with("[[");
                let (path, after) = parse_key(text, j + if array { 2 } else { 1 })?;
                let close = if array { "]]" } else { "]" };
                if !text[after..].starts_with(close) {
                    return Err(unscannable());
                }
                let (line_end, next) = rest_of_line(text, after + close.len())?;
                items.push(Item::Header {
                    path,
                    array,
                    line_end,
                    next,
                });
                line_start = next;
            }
            Some(_) => {
                let (key, after) = parse_key(text, j)?;
                if text.as_bytes().get(after) != Some(&b'=') {
                    return Err(unscannable());
                }
                let value = skip_inline(text, after + 1);
                let value_end = skip_value(text, value)?;
                let (_, next) = rest_of_line(text, value_end)?;
                items.push(Item::Pair {
                    key,
                    line_start,
                    value,
                    next,
                });
                line_start = next;
            }
        }
    }
    Ok(items)
}

/// Validate the file against the shape and find the list in it.
fn locate(text: &str, path: &[&str]) -> Result<(toml::Table, Located), Refuse> {
    let [table, key] = path else {
        return Err("anamn adds only to a list directly under a TOML table".to_string());
    };
    let parsed = parse(text)?;
    let label = path.join(".");
    match parsed.get(*table) {
        None => {}
        Some(toml::Value::Table(t)) => match t.get(*key) {
            None => {}
            Some(toml::Value::Array(items)) if items.iter().all(toml::Value::is_str) => {}
            Some(_) => {
                return Err(format!(
                    "`{label}` is not a list of strings, which is all anamn adds to"
                ));
            }
        },
        Some(toml::Value::Array(_)) => {
            return Err(format!(
                "`{table}` is an array of tables ([[{table}]]), not a table anamn can add to"
            ));
        }
        Some(_) => return Err(format!("`{table}` is not a table")),
    }
    let mut at_root = true;
    let mut in_table = false;
    let mut header: Option<(usize, usize)> = None;
    let mut found: Option<List> = None;
    for item in scan(text)? {
        match item {
            Item::Header {
                path,
                array,
                line_end,
                next,
            } => {
                at_root = false;
                in_table = !array && path.len() == 1 && path[0] == *table;
                if in_table {
                    header = Some((line_end, next));
                }
            }
            Item::Pair {
                key: k,
                line_start,
                value,
                next,
            } => {
                if at_root && k[0] == *table {
                    return Err(if k.len() > 1 {
                        format!(
                            "`{table}` is set with a dotted key ({}); anamn adds to a \
                             `[{table}]` table only",
                            k.join(".")
                        )
                    } else {
                        format!(
                            "`{table}` is an inline table; anamn adds to a `[{table}]` table only"
                        )
                    });
                }
                if in_table && k[0] == *key {
                    if k.len() > 1 || text.as_bytes().get(value) != Some(&b'[') {
                        return Err(format!(
                            "`{label}` is set with a dotted key or is not a list of strings; \
                             anamn needs a plain `{key} = [..]`"
                        ));
                    }
                    let (elements, close) = array_elements(text, value)?;
                    found = Some(List {
                        line_start,
                        open: value,
                        close,
                        elements,
                        next,
                    });
                }
            }
        }
    }
    let located = match (found, header) {
        (Some(list), _) => Located::List(list),
        (None, Some((line_end, next))) => Located::NoKey { line_end, next },
        (None, None) => Located::NoTable,
    };
    Ok((parsed, located))
}

/// Append `item` (a TOML string, already quoted) to the array of strings at
/// `path` (a table and a key), creating whichever of the table and the key
/// is absent. The edit is one insertion; the result is parsed again and must
/// differ from the file only by our item.
pub fn toml_value_list_insert(text: &str, path: &[&str], item: &str) -> Result<Insert, Refuse> {
    let ours = string_value(item).ok_or_else(|| format!("the item {item} is not a TOML string"))?;
    let (mut want, located) = locate(text, path)?;
    let [table, key] = path else {
        unreachable!("locate checked the path")
    };
    let nl = newline_of(text);
    let insert = match located {
        Located::NoTable => {
            let body = format!("[{table}]{nl}{key} = [{item}]{nl}");
            let (at, lead) = if text.is_empty() {
                (0, String::new())
            } else if text.ends_with('\n') {
                (text.len(), nl.to_string())
            } else {
                (text.len(), format!("{nl}{nl}"))
            };
            Insert {
                at,
                text: format!("{lead}{body}"),
            }
        }
        Located::NoKey { line_end, next } if next == line_end => Insert {
            at: text.len(),
            text: format!("{nl}{key} = [{item}]"),
        },
        Located::NoKey { next, .. } => Insert {
            at: next,
            text: format!("{key} = [{item}]{nl}"),
        },
        Located::List(list) => list_insert(text, &list, item, nl),
    };
    // The file must parse with our item and nothing else added.
    let held = want
        .entry(table.to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let Some(list) = held
        .as_table_mut()
        .map(|t| {
            t.entry(key.to_string())
                .or_insert_with(|| toml::Value::Array(Vec::new()))
        })
        .and_then(toml::Value::as_array_mut)
    {
        list.push(toml::Value::String(ours));
    }
    match parse(&insert.apply(text)) {
        Ok(got) if got == want => Ok(insert),
        _ => Err(format!(
            "there is no safe place in this file to add {item} to `{}`; add it by hand",
            path.join(".")
        )),
    }
}

fn list_insert(text: &str, list: &List, item: &str, nl: &str) -> Insert {
    let multi = text[list.open..list.close].contains('\n');
    let key_indent = &text[list.line_start..skip_inline(text, list.line_start)];
    let new_indent = format!("{key_indent}  ");
    let Some(&(start, end)) = list.elements.last() else {
        if !multi {
            return Insert {
                at: list.open + 1,
                text: item.to_string(),
            };
        }
        let close_line = line_start_of(text, list.close);
        return if text[close_line..list.close].trim().is_empty() {
            Insert {
                at: close_line,
                text: format!("{new_indent}{item},{nl}"),
            }
        } else {
            Insert {
                at: list.open + 1,
                text: format!("{nl}{new_indent}{item},"),
            }
        };
    };
    if !multi {
        return Insert {
            at: end,
            text: format!(", {item}"),
        };
    }
    // One item per line, as the others: their indent, and a trailing comma
    // when they carry one.
    let line = line_start_of(text, start);
    let indent = if text[line..start].trim().is_empty() {
        text[line..start].to_string()
    } else {
        new_indent
    };
    let comma = skip_inline(text, end);
    if text.as_bytes().get(comma) != Some(&b',') {
        // A comment after the owner's last item stays on its line: ours goes
        // on the next, led by the comma TOML allows there.
        if text.as_bytes().get(comma) == Some(&b'#') {
            return Insert {
                at: eol(text, comma).0,
                text: format!("{nl}{indent}, {item}"),
            };
        }
        return Insert {
            at: end,
            text: format!(",{nl}{indent}{item}"),
        };
    }
    let rest = skip_inline(text, comma + 1);
    let at = match text.as_bytes().get(rest) {
        Some(b'#') => eol(text, rest).0,
        None | Some(b'\n' | b'\r') => rest,
        Some(_) => comma + 1,
    };
    Insert {
        at,
        text: format!("{nl}{indent}{item},"),
    }
}

/// Whether the array of strings at `path` already holds `item` (a TOML
/// string, quoted): the owner's own copy of a rule. A file that does not
/// parse, or a path that is not a list, holds nothing; the insert reports
/// those.
pub fn toml_list_holds(text: &str, path: &[&str], item: &str) -> bool {
    let (Some(ours), Ok(parsed), [table, key]) = (string_value(item), parse(text), path) else {
        return false;
    };
    parsed
        .get(*table)
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get(*key))
        .and_then(toml::Value::as_array)
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(ours.as_str())))
}

/// Take one element equal to `value` (a JSON string) out of the array at
/// `path` (the first, when the owner added the same rule again), with the
/// comma that joined it to a neighbour or the line it sat alone on, and
/// nothing else; an array it was alone in is left as `[]`. Used where the
/// host rewrote the file (grok saves "Always allow" into it), so there is no
/// exact text to take back.
pub fn toml_list_remove(
    text: &str,
    path: &[&str],
    value: &serde_json::Value,
) -> Result<String, Refuse> {
    let ours = value
        .as_str()
        .ok_or_else(|| "the record's entry is not a string".to_string())?;
    let label = path.join(".");
    let (mut want, located) = locate(text, path)?;
    let Located::List(list) = located else {
        return Err(format!("our entry is not in `{label}`"));
    };
    let at = list
        .elements
        .iter()
        .position(|&(s, e)| string_value(&text[s..e]).as_deref() == Some(ours))
        .ok_or_else(|| format!("our entry is not in `{label}`"))?;
    let (start, end) = list.elements[at];
    let multi = text[list.open..list.close].contains('\n');
    let line = line_start_of(text, start);
    let after = skip_inline(text, end);
    let after = if text.as_bytes().get(after) == Some(&b',') {
        skip_inline(text, after + 1)
    } else {
        after
    };
    // A line of its own, or one led by the comma an insert after a comment
    // put there.
    let alone = multi
        && matches!(text[line..start].trim(), "" | ",")
        && matches!(
            text.as_bytes().get(after),
            None | Some(b'#' | b'\n' | b'\r')
        );
    let (from, to) = if alone {
        let next = eol(text, after).1;
        if list.elements.len() == 1
            && text[list.open + 1..line].trim().is_empty()
            && text[next..list.close].trim().is_empty()
        {
            (list.open + 1, list.close)
        } else {
            (line, next)
        }
    } else if at > 0 {
        (list.elements[at - 1].1, end)
    } else if let Some(next) = list.elements.get(1) {
        (start, next.0)
    } else {
        (list.open + 1, list.close)
    };
    let out = format!("{}{}", &text[..from], &text[to..]);
    if let Some(items) = want
        .get_mut(path[0])
        .and_then(toml::Value::as_table_mut)
        .and_then(|t| t.get_mut(path[1]))
        .and_then(toml::Value::as_array_mut)
    {
        items.remove(at);
    }
    match parse(&out) {
        Ok(got) if got == want => Ok(out),
        _ => Err(format!(
            "taking our entry out of `{label}` would change more than that entry"
        )),
    }
}

/// Take the key `path` names out of its table, with its line, when it holds
/// an empty array: what is left of `allow = []` once our rule is out of a
/// list install itself made.
pub fn toml_key_remove(text: &str, path: &[&str]) -> Result<String, Refuse> {
    let label = path.join(".");
    let (mut want, located) = locate(text, path)?;
    let Located::List(list) = located else {
        return Err(format!("`{label}` is not in the config"));
    };
    if !list.elements.is_empty() {
        return Err(format!("`{label}` still holds entries"));
    }
    let out = format!("{}{}", &text[..list.line_start], &text[list.next..]);
    if let Some(t) = want.get_mut(path[0]).and_then(toml::Value::as_table_mut) {
        t.remove(path[1]);
    }
    match parse(&out) {
        Ok(got) if got == want => Ok(out),
        _ => Err(format!(
            "taking `{label}` out would change more than that key"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &[&str] = &["permission", "allow"];
    const ITEM: &str = "\"Bash(anamn *)\"";

    /// The insert, applied; checked to be byte-minimal (taking the inserted
    /// text back out restores the file) and to parse with our item added.
    fn add(text: &str) -> String {
        let insert =
            toml_value_list_insert(text, P, ITEM).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        let out = insert.apply(text);
        assert_eq!(out.replacen(&insert.text, "", 1), text, "byte-minimal");
        let parsed: toml::Table = out.parse().unwrap_or_else(|e| panic!("{out:?}: {e}"));
        let allow = parsed["permission"]["allow"].as_array().expect("array");
        assert_eq!(
            allow
                .iter()
                .filter(|v| v.as_str() == Some("Bash(anamn *)"))
                .count(),
            1,
            "{out:?}"
        );
        out
    }

    fn refused(text: &str) -> String {
        toml_value_list_insert(text, P, ITEM).expect_err(text)
    }

    /// The owner's comment on their last rule stays on that rule's line: ours
    /// goes on its own line after it, led by the comma, and taking ours back
    /// by value restores the file to the byte.
    #[test]
    fn a_comment_on_a_last_rule_without_a_comma_stays_with_that_rule() {
        let text = "[permission]\nallow = [\n  \"Bash(git *)\" # mine\n]\n";
        let out = add(text);
        assert_eq!(
            out,
            "[permission]\nallow = [\n  \"Bash(git *)\" # mine\n  , \"Bash(anamn *)\"\n]\n"
        );
        let back = toml_list_remove(&out, P, &serde_json::json!("Bash(anamn *)")).expect("remove");
        assert_eq!(back, text);
        let crlf = text.replace('\n', "\r\n");
        let back =
            toml_list_remove(&add(&crlf), P, &serde_json::json!("Bash(anamn *)")).expect("remove");
        assert_eq!(back, crlf);
    }

    #[test]
    fn no_file_gets_the_fresh_body() {
        assert_eq!(add(""), "[permission]\nallow = [\"Bash(anamn *)\"]\n");
    }

    #[test]
    fn a_file_without_the_table_gets_it_appended() {
        assert_eq!(
            add("model = \"grok-build\"\n"),
            "model = \"grok-build\"\n\n[permission]\nallow = [\"Bash(anamn *)\"]\n"
        );
        // No final newline: the last line is ended first.
        assert_eq!(
            add("model = \"grok-build\""),
            "model = \"grok-build\"\n\n[permission]\nallow = [\"Bash(anamn *)\"]\n"
        );
        // After tables and arrays of tables, a new top-level table is still valid.
        let out = add("[[hooks]]\nname = \"x\"\n\n[ui]\ntheme = \"dark\"\n");
        assert!(
            out.ends_with("\n\n[permission]\nallow = [\"Bash(anamn *)\"]\n"),
            "{out}"
        );
        // A different table that merely starts alike is not the table.
        let out = add("[permissions]\nallow = [\"x\"]\n");
        assert!(out.contains("[permission]\nallow"), "{out}");
        // CRLF files get CRLF lines.
        assert_eq!(
            add("model = 1\r\n"),
            "model = 1\r\n\r\n[permission]\r\nallow = [\"Bash(anamn *)\"]\r\n"
        );
    }

    #[test]
    fn a_table_without_allow_gets_the_line_after_its_header() {
        assert_eq!(
            add("[permission]\ndeny = [\"Bash(rm *)\"]\n\n[ui]\ntheme = 1\n"),
            "[permission]\nallow = [\"Bash(anamn *)\"]\ndeny = [\"Bash(rm *)\"]\n\n[ui]\ntheme = 1\n"
        );
        assert_eq!(
            add("[permission] # rules\ndeny = []\n"),
            "[permission] # rules\nallow = [\"Bash(anamn *)\"]\ndeny = []\n"
        );
        assert_eq!(
            add("[permission]"),
            "[permission]\nallow = [\"Bash(anamn *)\"]"
        );
        assert_eq!(
            add("[ permission ]\n"),
            "[ permission ]\nallow = [\"Bash(anamn *)\"]\n"
        );
        assert_eq!(
            add("[permission]\r\ndeny = []\r\n"),
            "[permission]\r\nallow = [\"Bash(anamn *)\"]\r\ndeny = []\r\n"
        );
    }

    #[test]
    fn a_single_line_array_takes_the_item_at_its_end() {
        assert_eq!(
            add("[permission]\nallow = [\"a\", \"b\"]\n"),
            "[permission]\nallow = [\"a\", \"b\", \"Bash(anamn *)\"]\n"
        );
        assert_eq!(
            add("[permission]\nallow = []\n"),
            "[permission]\nallow = [\"Bash(anamn *)\"]\n"
        );
        assert_eq!(
            add("[permission]\nallow = [ ]\n"),
            "[permission]\nallow = [\"Bash(anamn *)\" ]\n"
        );
        assert_eq!(
            add("[permission]\nallow = [\"a\",]\n"),
            "[permission]\nallow = [\"a\", \"Bash(anamn *)\",]\n"
        );
        assert_eq!(
            add("[permission]\nallow = [\"a\"] # keep\n"),
            "[permission]\nallow = [\"a\", \"Bash(anamn *)\"] # keep\n"
        );
    }

    #[test]
    fn a_multi_line_array_gets_one_item_per_line_in_its_layout() {
        // No trailing comma: the last one gets a comma, ours does not.
        assert_eq!(
            add("[permission]\nallow = [\n  \"a\",\n  \"b\"\n]\n"),
            "[permission]\nallow = [\n  \"a\",\n  \"b\",\n  \"Bash(anamn *)\"\n]\n"
        );
        // A trailing comma: ours has one too, after a comment on the last line.
        assert_eq!(
            add("[permission]\nallow = [\n    \"a\",\n    \"b\", # last\n]\n"),
            "[permission]\nallow = [\n    \"a\",\n    \"b\", # last\n    \"Bash(anamn *)\",\n]\n"
        );
        // Tabs.
        assert_eq!(
            add("[permission]\nallow = [\n\t\"a\",\n]\n"),
            "[permission]\nallow = [\n\t\"a\",\n\t\"Bash(anamn *)\",\n]\n"
        );
        // Empty, with the bracket on its own line.
        assert_eq!(
            add("[permission]\nallow = [\n]\n"),
            "[permission]\nallow = [\n  \"Bash(anamn *)\",\n]\n"
        );
        // Comments between items stay where they are.
        assert_eq!(
            add("[permission]\nallow = [\n  # git\n  \"a\",\n  # more\n]\n"),
            "[permission]\nallow = [\n  # git\n  \"a\",\n  \"Bash(anamn *)\",\n  # more\n]\n"
        );
        // The last element shares its line with the bracket.
        assert_eq!(
            add("[permission]\nallow = [\n  \"a\",\n  \"b\"]\n"),
            "[permission]\nallow = [\n  \"a\",\n  \"b\",\n  \"Bash(anamn *)\"]\n"
        );
        // CRLF.
        assert_eq!(
            add("[permission]\r\nallow = [\r\n  \"a\",\r\n]\r\n"),
            "[permission]\r\nallow = [\r\n  \"a\",\r\n  \"Bash(anamn *)\",\r\n]\r\n"
        );
        assert_eq!(
            add("[permission]\r\nallow = [\r\n  \"a\"\r\n]\r\n"),
            "[permission]\r\nallow = [\r\n  \"a\",\r\n  \"Bash(anamn *)\"\r\n]\r\n"
        );
    }

    #[test]
    fn brackets_hashes_and_quotes_inside_strings_do_not_confuse_it() {
        assert_eq!(
            add("[permission]\nallow = [\"a]#\", 'b[#]', \"c\\\"]\"] # tail ]\n"),
            "[permission]\nallow = [\"a]#\", 'b[#]', \"c\\\"]\", \"Bash(anamn *)\"] # tail ]\n"
        );
        // A header-looking line inside a multi-line string is not a header.
        let text =
            "note = \"\"\"\n[permission]\nallow = [\n\"\"\"\n\n[permission]\nallow = [\"a\"]\n";
        assert_eq!(
            add(text),
            "note = \"\"\"\n[permission]\nallow = [\n\"\"\"\n\n[permission]\nallow = [\"a\", \"Bash(anamn *)\"]\n"
        );
        // The same key in another table is not ours.
        assert_eq!(
            add(
                "[other]\nallow = [\"x\"]\n\n[permission]\nallow = [\"a\"]\n\n[third]\nallow = [\"y\"]\n"
            ),
            "[other]\nallow = [\"x\"]\n\n[permission]\nallow = [\"a\", \"Bash(anamn *)\"]\n\n[third]\nallow = [\"y\"]\n"
        );
        // Quoted keys, and an array of inline tables beside it.
        let text = "[permission]\nrules = [\n  { action = \"allow\", tool = \"bash\" },\n]\n\"allow\" = [\"a\"]\n";
        assert_eq!(
            add(text),
            "[permission]\nrules = [\n  { action = \"allow\", tool = \"bash\" },\n]\n\"allow\" = [\"a\", \"Bash(anamn *)\"]\n"
        );
    }

    #[test]
    fn a_table_after_a_subtable_is_found() {
        assert_eq!(
            add("[permission.extra]\nx = 1\n\n[permission]\nallow = [\"a\"]\n"),
            "[permission.extra]\nx = 1\n\n[permission]\nallow = [\"a\", \"Bash(anamn *)\"]\n"
        );
    }

    #[test]
    fn what_cannot_be_spliced_safely_is_refused() {
        for (text, why) in [
            ("permission.allow = [\"a\"]\n", "dotted"),
            ("permission = { allow = [\"a\"] }\n", "inline"),
            ("[[permission]]\nallow = [\"a\"]\n", "array of tables"),
            ("[permission]\nallow.extra = [\"a\"]\n", "allow"),
            ("[permission]\nallow = \"Bash(*)\"\n", "list of strings"),
            ("[permission]\nallow = [1, 2]\n", "list of strings"),
            ("[permission]\nallow = [\"a\", 2]\n", "list of strings"),
            ("permission = \"all\"\n", "not a table"),
            ("[permission\nallow = [\"a\"]\n", "TOML"),
            ("= nope\n", "TOML"),
            ("[permission]\nallow = [\"a\"]\nallow = []\n", "TOML"),
        ] {
            let err = refused(text);
            assert!(
                err.to_lowercase().contains(&why.to_lowercase()),
                "{text:?}: {err}"
            );
        }
        let err = refused("permission.deny = [\"a\"]\n\n[ui]\nx = 1\n");
        assert!(err.contains("dotted"), "{err}");
    }

    #[test]
    fn holds_finds_the_item_by_value() {
        assert!(toml_list_holds(
            "[permission]\nallow = [\"a\", 'Bash(anamn *)']\n",
            P,
            ITEM
        ));
        assert!(!toml_list_holds(
            "[permission]\nallow = [\"Bash(anamn)\"]\n",
            P,
            ITEM
        ));
        assert!(!toml_list_holds(
            "[other]\nallow = [\"Bash(anamn *)\"]\n",
            P,
            ITEM
        ));
        assert!(!toml_list_holds("not toml [", P, ITEM));
        assert!(!toml_list_holds(
            "[permission]\nallow = \"Bash(anamn *)\"\n",
            P,
            ITEM
        ));
    }

    fn ours() -> serde_json::Value {
        serde_json::json!("Bash(anamn *)")
    }

    fn take(text: &str) -> String {
        let out = toml_list_remove(text, P, &ours()).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        let _: toml::Table = out.parse().unwrap_or_else(|e| panic!("{out:?}: {e}"));
        out
    }

    #[test]
    fn remove_takes_only_our_item_whatever_the_layout() {
        assert_eq!(
            take("[permission]\nallow = [\"a\", \"Bash(anamn *)\", \"b\"]\n"),
            "[permission]\nallow = [\"a\", \"b\"]\n"
        );
        assert_eq!(
            take("[permission]\nallow = [\"Bash(anamn *)\", \"b\"]\n"),
            "[permission]\nallow = [\"b\"]\n"
        );
        assert_eq!(
            take("[permission]\nallow = [\"a\", \"Bash(anamn *)\"]\n"),
            "[permission]\nallow = [\"a\"]\n"
        );
        assert_eq!(
            take("[permission]\nallow = [\"Bash(anamn *)\"]\n"),
            "[permission]\nallow = []\n"
        );
        // Single quotes, as a host may write them.
        assert_eq!(
            take("[permission]\nallow = ['a', 'Bash(anamn *)']\n"),
            "[permission]\nallow = ['a']\n"
        );
        // One item per line: the line goes.
        assert_eq!(
            take("[permission]\nallow = [\n  \"a\",\n  \"Bash(anamn *)\",\n  \"b\",\n]\n"),
            "[permission]\nallow = [\n  \"a\",\n  \"b\",\n]\n"
        );
        assert_eq!(
            take("[permission]\nallow = [\n  \"a\",\n  \"Bash(anamn *)\"\n]\n"),
            "[permission]\nallow = [\n  \"a\",\n]\n"
        );
        assert_eq!(
            take("[permission]\nallow = [\n  \"Bash(anamn *)\", # ours\n  \"b\",\n]\n"),
            "[permission]\nallow = [\n  \"b\",\n]\n"
        );
        // Alone in a multi-line array: it collapses to the empty list.
        assert_eq!(
            take("[permission]\nallow = [\n  \"Bash(anamn *)\",\n]\n"),
            "[permission]\nallow = []\n"
        );
        // With a comment of the owner's in it, only the line goes.
        assert_eq!(
            take("[permission]\nallow = [\n  # mine\n  \"Bash(anamn *)\",\n]\n"),
            "[permission]\nallow = [\n  # mine\n]\n"
        );
        // CRLF.
        assert_eq!(
            take("[permission]\r\nallow = [\r\n  \"a\",\r\n  \"Bash(anamn *)\",\r\n]\r\n"),
            "[permission]\r\nallow = [\r\n  \"a\",\r\n]\r\n"
        );
    }

    #[test]
    fn remove_takes_one_copy_when_the_owner_added_another() {
        let out = take("[permission]\nallow = [\"Bash(anamn *)\", \"Bash(anamn *)\"]\n");
        assert_eq!(out, "[permission]\nallow = [\"Bash(anamn *)\"]\n");
    }

    #[test]
    fn remove_refuses_what_it_cannot_find() {
        for text in [
            "[permission]\nallow = [\"a\"]\n",
            "[other]\nallow = [\"Bash(anamn *)\"]\n",
            "model = 1\n",
            "permission.allow = [\"Bash(anamn *)\"]\n",
            "[permission\n",
        ] {
            assert!(toml_list_remove(text, P, &ours()).is_err(), "{text:?}");
        }
        assert!(
            toml_list_remove(
                "[permission]\nallow = [\"Bash(anamn *)\"]\n",
                P,
                &serde_json::json!(1)
            )
            .is_err()
        );
    }

    #[test]
    fn the_key_goes_with_its_line() {
        assert_eq!(
            toml_key_remove("[permission]\nallow = []\ndeny = [\"a\"]\n", P).unwrap(),
            "[permission]\ndeny = [\"a\"]\n"
        );
        assert_eq!(
            toml_key_remove("[permission]\r\nallow = []\r\n", P).unwrap(),
            "[permission]\r\n"
        );
        assert_eq!(
            toml_key_remove("[permission]\nallow = []", P).unwrap(),
            "[permission]\n"
        );
        assert!(toml_key_remove("[permission]\ndeny = []\n", P).is_err());
    }
}
