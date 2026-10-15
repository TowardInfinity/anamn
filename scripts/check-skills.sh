#!/bin/sh
# Project skills (.agents/skills/<name>/SKILL.md) are loaded by clients that
# parse their frontmatter strictly, so a value YAML cannot read hides the whole
# skill (#285). No YAML parser is on hand here, so this accepts only the subset
# the skills use and refuses the rest: one `key: value` per line, nested keys
# only under a key with no value, plain values that stay strings, and quoted
# values walked to their closing quote. `description` must be a double-quoted
# string, and `name` must equal the directory name (AGENTS.md).
set -eu

cd "$(dirname "$0")/.."
status=0
for file in .agents/skills/*/SKILL.md; do
  dir="$(basename "$(dirname "$file")")"
  if ! awk -v dir="$dir" -v file="$file" '
    function fail(msg) { printf "%s:%d: %s\n", file, NR, msg; bad = 1 }
    # The quoted string at the start of v, walked to its closing quote: sets
    # rest to what follows it, or returns 0 for an unclosed or invalid one.
    function quoted(v, q,   i, c, n) {
      n = length(v)
      for (i = 2; i <= n; i++) {
        c = substr(v, i, 1)
        if (q == "\"" && c == "\\") {
          if (index("0abtnvfre \"/\\N_LP", substr(v, i + 1, 1)) == 0) return 0
          i++
        } else if (c == q) {
          if (q == "\047" && substr(v, i + 1, 1) == q) { i++; continue }
          rest = substr(v, i + 1)
          return 1
        }
      }
      return 0
    }
    { sub(/\r$/, "") }
    NR == 1 { if ($0 != "---") { fail("no frontmatter (first line is not ---)"); exit 1 } next }
    /^---[ \t]*$/ { closed = 1; exit }
    /^[ \t]*$/ || /^[ \t]*#/ { next }
    {
      line = $0
      if (match(line, /^[ \t]*[A-Za-z0-9_-]+:/) == 0) { fail("not a `key: value` line"); next }
      key = substr(line, 1, RLENGTH - 1); sub(/^[ \t]+/, "", key)
      value = substr(line, RLENGTH + 1)
      nested = (line ~ /^[ \t]/)
      if (nested && !open_parent) { fail("`" key "` is indented under a key that already has a value"); next }
      if (value != "" && substr(value, 1, 1) != " ") { fail("no space after `" key ":`"); next }
      sub(/^ +/, "", value); sub(/[ \t]+$/, "", value)
      if (!nested) open_parent = (value == "")
      first = substr(value, 1, 1)
      if (first == "\"" || first == "\047") {
        if (!quoted(value, first)) { fail("`" key "` has a quoted value that is unclosed or holds an invalid escape"); next }
        if (rest !~ /^([ \t]+#.*)?$/) { fail("`" key "` has text after its closing quote"); next }
        if (!nested && key == "name") name = substr(value, 2, length(value) - length(rest) - 2)
        if (!nested && key == "description" && first == "\"") described = 1
        next
      }
      if (!nested && key == "name") name = value
      if (!nested && key == "description") { fail("`description` must be a double-quoted string"); next }
      if (value == "") next
      if (first == "|" || first == ">") { fail("`" key "` is a block scalar; use a one-line quoted string"); next }
      if (index(value, ": ") || index(value, ":\t") || index(value, " #") || index(value, "\t#") || value ~ /:$/ || first ~ /[][{}&*!%@`,?#-]/) {
        fail("`" key "` needs quoting: its plain value is not a YAML string")
      }
    }
    END {
      if (!closed && !bad) fail("frontmatter is not closed with ---")
      if (name != dir) { printf "%s: name `%s` is not the directory name `%s`\n", file, name, dir; bad = 1 }
      if (!described && !bad) { printf "%s: no description\n", file; bad = 1 }
      exit bad
    }
  ' "$file"; then
    status=1
  fi
done
exit "$status"
