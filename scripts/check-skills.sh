#!/bin/sh
# Project skills (.agents/skills/<name>/SKILL.md) are loaded by clients that
# parse their frontmatter strictly, so a value YAML cannot read hides the whole
# skill (#285). No YAML parser is on hand here, so this checks the subset the
# skills use: `key: value` lines, where a plain (unquoted) value must not hold
# what turns it into something else — `: `, ` #`, a leading indicator, or a
# trailing `:`. It also holds `name` to the directory name (AGENTS.md).
set -eu

cd "$(dirname "$0")/.."
status=0
for file in .agents/skills/*/SKILL.md; do
  dir="$(basename "$(dirname "$file")")"
  if ! awk -v dir="$dir" -v file="$file" '
    function fail(msg) { printf "%s:%d: %s\n", file, NR, msg; bad = 1 }
    NR == 1 { if ($0 != "---") { fail("no frontmatter (first line is not ---)"); exit 1 } next }
    /^---[ \t]*$/ { closed = 1; exit }
    /^[ \t]*$/ || /^[ \t]*#/ { next }
    {
      line = $0
      if (match(line, /^[ \t]*[A-Za-z0-9_-]+:/) == 0) { fail("not a `key: value` line"); next }
      key = substr(line, 1, RLENGTH - 1); sub(/^[ \t]+/, "", key)
      value = substr(line, RLENGTH + 1)
      if (value != "" && substr(value, 1, 1) != " ") { fail("no space after `" key ":`"); next }
      sub(/^ +/, "", value); sub(/[ \t]+$/, "", value)
      if (line !~ /^[ \t]/ && key == "name") { name = value }
      if (line !~ /^[ \t]/ && key == "description") { described = (value != "") }
      if (value == "") next
      first = substr(value, 1, 1)
      if (first == "\"" || first == "\047") {
        if (substr(value, length(value), 1) != first || length(value) < 2) fail("`" key "` opens a quote it does not close on the line")
        next
      }
      if (first == "|" || first == ">") next
      if (index(value, ": ") || index(value, " #") || value ~ /:$/ || first ~ /[][{}&*!%@`,?-]/) {
        fail("`" key "` needs quoting: its plain value is not a YAML string")
      }
    }
    END {
      if (!closed && !bad) fail("frontmatter is not closed with ---")
      if (name != dir) { printf "%s: name `%s` is not the directory name `%s`\n", file, name, dir; bad = 1 }
      if (!described) { printf "%s: no description\n", file; bad = 1 }
      exit bad
    }
  ' "$file"; then
    status=1
  fi
done
exit "$status"
