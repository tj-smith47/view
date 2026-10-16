#!/usr/bin/env bash
set -euo pipefail
INPUT=$(cat)
COMMAND=$(printf %s "$INPUT" | jq -r '.tool_input.command // empty' 2>/dev/null)
[[ -z "$COMMAND" ]] && exit 0
# A singular, deliberate push is not refused here: it falls through to the
# permission layer, whose ask-rule surfaces the exact command for interactive
# approval. Only the standalone form qualifies -- the RAW command, one line,
# literally starting `git push`, with no chaining, substitution, redirection,
# expansion or escapes in its arguments -- so a push can never ride in on the
# tail of a compound command, hide behind quoting, or smuggle a second command
# past the approval prompt.
#
# Matched with `[[ =~ ]]` rather than a pipe into `grep -q`, here and below:
# a quiet grep exits at its first match and SIGPIPEs what feeds it, which
# `pipefail` turns into a failed pipeline -- a refusal read as a pass, in
# the one place that reads as an approval nobody gave. The expressions spell
# their word boundaries as character classes: `\b`, `\s` and `\w` are
# glibc-only, match nothing on macOS, and a check written with one fails OPEN
# there -- the one direction a guard must never fail in.
STANDALONE='^git push([[:space:]]+[^;&|<>`$\\]*)?$'
case "$COMMAND" in
  *$'\n'*) : ;;
  *)
    if [[ $COMMAND =~ $STANDALONE ]]; then
      exit 0
    fi
    ;;
esac
# The command is read the way the shell reads it: split into words with
# quotes, backslashes, heredoc bodies and comments honoured, one simple
# command at a time. A push or a commit is then a `git` word whose subcommand
# word is `push` or `commit`, after git's own value-taking options. Quoted
# text is data (`-m "git push"`, `grep 'git commit'`, a heredoc that mentions
# either) and never reaches the comparison; a quoted WORD is still a word
# (`git "push"`), because the quotes come off and `push` is left. The earlier
# flattening dropped every quote before grepping, so any prose naming a push
# read as one, and a carve-out per data flag (`-m`, `git stash push`) was never
# going to list them all.
#
# What runs as a command inside a word is scanned as one: `$(...)`, `<(...)`,
# backticks, and the string arguments of the wrappers that execute them
# (`bash -c`, `eval`, `ssh`, `xargs`, `tmux`, `winps.sh`). A subcommand that
# is only known at run time (`git $sub`) is refused, since the guard cannot
# read it.
#
# awk, because the guard has to run on the stock tools of macOS (bash 3.2,
# BSD awk and sed): only POSIX awk is used, no gawk extensions, and a `sub`
# builtin is never shadowed by a variable.
CLASSIFY='
function isws(c) { return c == " " || c == "\t" }
function nested(s, i, depth,    n, j, lvl, c, inner) {
  n = length(s)
  if (substr(s, i, 1) == "`") {
    j = i + 1
    while (j <= n && substr(s, j, 1) != "`") { if (substr(s, j, 1) == "\\") j++; j++ }
    inner = substr(s, i + 1, j - i - 1)
    scan(inner, depth + 1)
    return j + 1
  }
  j = i + 2; lvl = 1
  while (j <= n && lvl > 0) {
    c = substr(s, j, 1)
    if (c == "\\") { j += 2; continue }
    if (c == "(") lvl++
    else if (c == ")") lvl--
    j++
  }
  inner = substr(s, i + 2, j - i - 3)
  scan(inner, depth + 1)
  return j
}
function flush(toks, ntok, tok, started) {
  if (tok != "" || started) { toks[ntok + 1] = tok; return ntok + 1 }
  return ntok
}
function scan(s, depth,    i, n, c, c2, q, tok, ntok, toks, hd, hdstrip, nhd, j, k, line, dlm, eol, started) {
  if (depth > 6) return
  n = length(s); i = 1; q = ""; tok = ""; ntok = 0; nhd = 0; started = 0
  while (i <= n) {
    c = substr(s, i, 1); c2 = substr(s, i, 2)
    if (q == "\047") {
      if (c == "\047") q = ""; else tok = tok c
      i++; continue
    }
    if (q == "\"") {
      if (c == "\\") { tok = tok substr(s, i + 1, 1); i += 2; continue }
      if (c == "\"") { q = ""; i++; continue }
      if (c2 == "$(" || c == "`") { tok = tok "$("; i = nested(s, i, depth); continue }
      tok = tok c; i++; continue
    }
    if (c == "\\") {
      if (substr(s, i + 1, 1) == "\n") { i += 2; continue }
      tok = tok substr(s, i + 1, 1); started = 1; i += 2; continue
    }
    if (c == "\047" || c == "\"") { q = c; started = 1; i++; continue }
    if (c2 == "$(" || c2 == "<(" || c2 == ">(" || c == "`") { tok = tok "$("; started = 1; i = nested(s, i, depth); continue }
    if (c == "#" && tok == "" && !started) {
      while (i <= n && substr(s, i, 1) != "\n") i++
      continue
    }
    if (c2 == "<<") {
      j = i + 2
      if (substr(s, j, 1) == "<") { i = j + 1; continue }
      nhd++; hdstrip[nhd] = 0
      if (substr(s, j, 1) == "-") { hdstrip[nhd] = 1; j++ }
      while (isws(substr(s, j, 1))) j++
      dlm = ""
      c = substr(s, j, 1)
      if (c == "\047" || c == "\"") {
        k = c; j++
        while (j <= n && substr(s, j, 1) != k) { dlm = dlm substr(s, j, 1); j++ }
        j++
      } else {
        while (j <= n) {
          c = substr(s, j, 1)
          if (isws(c) || c == "\n" || c == ";" || c == "&" || c == "|") break
          if (c != "\\") dlm = dlm c
          j++
        }
      }
      hd[nhd] = dlm
      i = j; continue
    }
    if (c == "\n" || c == ";" || c == "&" || c == "|" || c == "(" || c == ")") {
      ntok = flush(toks, ntok, tok, started); tok = ""; started = 0
      check(toks, ntok, depth); ntok = 0
      i++
      if (c == "\n" && nhd > 0) {
        for (k = 1; k <= nhd; k++) {
          while (i <= n) {
            eol = index(substr(s, i), "\n")
            if (eol == 0) { line = substr(s, i); i = n + 1 } else { line = substr(s, i, eol - 1); i += eol }
            if (hdstrip[k]) sub(/^\t+/, "", line)
            if (line == hd[k]) break
          }
        }
        nhd = 0
      }
      continue
    }
    if (isws(c)) { ntok = flush(toks, ntok, tok, started); tok = ""; started = 0; i++; continue }
    tok = tok c; started = 1; i++
  }
  ntok = flush(toks, ntok, tok, started)
  check(toks, ntok, depth)
}
function valued(w) {
  return w == "-C" || w == "-c" || w == "--git-dir" || w == "--work-tree" || w == "--namespace" || w == "--exec-path" || w == "--super-prefix" || w == "--config-env" || w == "--list-cmds" || w == "--attr-source"
}
function shell(b) { return b == "sh" || b == "bash" || b == "zsh" || b == "dash" || b == "ksh" || b == "su" || b == "pwsh" || b == "powershell" }
function wrapper(b) { return b == "eval" || b == "ssh" || b == "xargs" || b == "tmux" || b == "screen" || b == "expect" || b == "winps.sh" }
function check(t, n, depth,    i, j, sc, w, base) {
  for (i = 1; i <= n; i++) {
    w = t[i]; base = w; sub(/.*\//, "", base)
    if (base == "git") {
      sc = ""
      for (j = i + 1; j <= n; j++) {
        if (valued(t[j])) { j++; continue }
        if (substr(t[j], 1, 1) == "-") continue
        sc = t[j]; break
      }
      if (sc == "push") print "PUSH"
      else if (sc == "commit") print "COMMIT"
      else if (sc ~ /[$`]/) print "DYNAMIC"
    }
    if (wrapper(base) || (shell(base) && i < n)) {
      for (j = i + 1; j <= n; j++) if (t[j] ~ /[ \t\n;&|]/) scan(t[j], depth + 1)
    }
  }
}
BEGIN { txt = "" }
{ txt = txt $0 "\n" }
END { scan(txt, 0) }
'
VERDICT=$(printf '%s\n' "$COMMAND" | awk "$CLASSIFY")
case "$VERDICT" in
  *PUSH*)
    echo "BLOCKED: git push requires interactive approval and must be a singular standalone command: git push <args>, nothing before or after it on the line." >&2
    exit 2
    ;;
  *DYNAMIC*)
    echo "BLOCKED: a git subcommand that is only known at run time cannot be checked; spell it out." >&2
    exit 2
    ;;
  *COMMIT*)
    echo "BLOCKED: commit via: task commit -- -m \"<msg>\" (runs the ci gate)." >&2
    exit 2
    ;;
esac
# A measurement on this shared host is only evidence if the other sessions
# on it were asked to hold their cargo work first. The lock is the receipt
# for that exchange: created by hand after the peer session (cfgd-*) says
# "go", removed when it is told "released". Its age caps a forgotten lock.
QUIET_LOCK="$HOME/.cache/view-quiet-host.lock"
# Line continuations are joined with awk rather than `sed -z`, a GNU extension
# BSD sed rejects outright: under `pipefail` that would abort the guard and
# fail it OPEN on macOS.
FLAT=$(printf %s "$COMMAND" |
  awk '{ if (sub(/\\$/, "")) printf "%s", $0; else print }' |
  tr '\n' ' ' |
  tr -d "\\\\'\"")
# A recursive rm whose operand is a .git directory deletes a repository's
# whole history, and a `cd X; rm -rf …` chain runs the rm in the caller's
# own directory when the cd fails: that pair deleted this tree's .git on
# 2026-10-16. Both shapes are refused outright; an export is set up with
# `&&` and a .git is never removed by a command this hook sees.
RM_GIT_DIR='(^|[^[:alnum:]_])rm[[:space:]]+(-[[:alnum:]]*[rR][[:alnum:]]*[[:space:]]+)+(-[[:alnum:]-]+[[:space:]]+)*([^[:space:]]*/)?\.git/?([[:space:]]|$)'
CD_THEN_RM='(^|[[:space:];&|])cd[[:space:]]+[^;]*;[[:space:]]*(.*[[:space:];&|])?rm[[:space:]]+-[[:alnum:]]*[rR]'
if [[ $FLAT =~ $RM_GIT_DIR ]]; then
  echo "BLOCKED: a recursive rm of a .git directory deletes a repository's history; nothing here removes one." >&2
  exit 2
fi
if [[ $FLAT =~ $CD_THEN_RM ]]; then
  echo "BLOCKED: a cd joined to a recursive rm with ';' runs the rm where the shell already is when the cd fails; join them with '&&'." >&2
  exit 2
fi
# anchored to the task name: a path such as crates/view-bench/... inside a
# `task commit PATHS=` list is not a measurement
MEASUREMENT='(^|[^[:alnum:]_])task[[:space:]]+(bench|bench-micro|perf-audit|heartbeat-ab)([[:space:]]|$)'
if [[ $FLAT =~ $MEASUREMENT ]]; then
  # The age comes from `find -mmin`, not `stat`, whose mtime format flag is
  # `-c` on GNU and `-f` on BSD: the wrong one errors, the arithmetic around
  # it fails under `set -e`, and the hook exits 1 -- which Claude Code reads
  # as non-blocking, so a stale lock would pass on the platform whose stat
  # it guessed wrong.
  if [[ ! -f "$QUIET_LOCK" ]] || [[ -n "$(find "$QUIET_LOCK" -mmin +120)" ]]; then
    echo "BLOCKED: quiet-host measurement without coordination. Message the peer session (ListAgents → cfgd-*) to hold heavy cargo work, wait for its \"go\", then \`touch $QUIET_LOCK\` and re-run; \`rm\` the lock and tell the peer \"released\" when done. A lock older than 2h is stale." >&2
    exit 2
  fi
fi
exit 0
