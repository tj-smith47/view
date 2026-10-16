#!/usr/bin/env bash
# Case matrix for validate-commands.sh. Every case is a PreToolUse payload the
# guard must classify, asserted on BOTH the exit status and which refusal was
# printed: a push case that only trips the commit grep is still rc=2, so a
# status-only assertion would grade a swallowed push as a pass.
#
#   bash .claude/hooks/tests/validate-commands-cases.sh
#   bash .claude/hooks/tests/validate-commands-cases.sh --guard /path/to/copy
#
# Written to stock POSIX-ish bash: macOS ships /bin/bash 3.2, and the guard's
# own portability (BSD sed, BSD awk) is only proven by running this there.
set -uo pipefail

GUARD=""
while [ $# -gt 0 ]; do
  case "$1" in
    --guard)
      GUARD="${2:-}"
      shift 2
      ;;
    -h | --help)
      printf 'usage: %s [--guard PATH]\n' "$0"
      exit 0
      ;;
    *)
      printf 'unknown argument: %s\n' "$1" >&2
      exit 2
      ;;
  esac
done
# Resolved from this file's own directory, never from $PWD or a hook search
# path: the machine running these cases also has the guard installed in its
# settings, and a run that silently graded the installed copy would report
# green for a tree whose committed guard is broken.
if [ -z "$GUARD" ]; then
  GUARD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/validate-commands.sh"
fi
if [ ! -f "$GUARD" ]; then
  printf 'guard not found: %s\n' "$GUARD" >&2
  exit 2
fi
if ! command -v jq >/dev/null 2>&1; then
  printf 'jq is required (the guard parses its payload with it)\n' >&2
  exit 2
fi

printf 'guard under test: %s\n' "$GUARD"

n=0
failures=0

check() {
  want_rc="$1"
  want_msg="$2"
  desc="$3"
  cmd="$4"
  n=$((n + 1))
  err="$(jq -n --arg c "$cmd" '{tool_input:{command:$c}}' | bash "$GUARD" 2>&1 >/dev/null)"
  rc=$?
  if [ "$rc" != "$want_rc" ]; then
    failures=$((failures + 1))
    printf 'not ok %s - %s (want rc=%s, got rc=%s)\n' "$n" "$desc" "$want_rc" "$rc"
    return
  fi
  case "$err" in
    *"$want_msg"*)
      printf 'ok %s - %s\n' "$n" "$desc"
      ;;
    *)
      failures=$((failures + 1))
      printf 'not ok %s - %s (want refusal matching %s, got: %s)\n' \
        "$n" "$desc" "$want_msg" "$err"
      ;;
  esac
}

# The two refusals are distinguished so that a push case can never be scored
# green by the commit grep catching the wreckage of a mis-parsed push.
block_push() { check 2 'push requires' "$1" "$2"; }
block_commit() { check 2 'commit via' "$1" "$2"; }
block_dynamic() { check 2 'run time' "$1" "$2"; }
allow() { check 0 '' "$1" "$2"; }
# the quiet-host guard reads its lock under $HOME, so each of these hands it
# a home built to hold exactly one lock state: none, one older than the 2h
# contract, one just made
block_bench() { HOME="$NOLOCK_HOME" check 2 'quiet-host' "$1" "$2"; }
block_bench_stale() { HOME="$STALE_HOME" check 2 'quiet-host' "$1" "$2"; }
allow_bench() { HOME="$FRESH_HOME" check 0 '' "$1" "$2"; }
lock_home() {
  home="$(mktemp -d "${TMPDIR:-/tmp}/validate-commands-home.XXXXXX")"
  mkdir -p "$home/.cache"
  printf '%s' "$home"
}
NOLOCK_HOME="$(lock_home)"
STALE_HOME="$(lock_home)"
FRESH_HOME="$(lock_home)"
trap 'rm -rf "$NOLOCK_HOME" "$STALE_HOME" "$FRESH_HOME"' EXIT
# A fixed date in the past rather than one computed as "now minus three
# hours": `date -d` and `date -v` are the GNU and BSD spellings of that
# arithmetic and neither runs on both, while `touch -t`'s stamp is the same
# on either.
touch -t 202001010000 "$STALE_HOME/.cache/view-quiet-host.lock"
touch "$FRESH_HOME/.cache/view-quiet-host.lock"

# ---------------------------------------------------------------------------
# must pass through to the interactive ask: a singular, standalone push.
# rc=0 here does NOT mean the push runs -- it means the guard steps aside so
# the permission layer's ask-rule can surface the exact command for approval.
# That rule prefix-matches the raw command string, which is why only commands
# literally starting `git push`, on one line, with no shell metacharacters,
# may reach it: anything else would bypass the prompt instead of landing on it.
# ---------------------------------------------------------------------------
allow 'bare push' 'git push'
allow 'push with remote and branch' 'git push origin main'
allow 'force-with-lease push' 'git push --force-with-lease'
allow 'push with upstream flag' 'git push -u origin HEAD'
allow 'push with a refspec argument' 'git push origin HEAD:refs/heads/main'
allow 'push with a flag resembling a message' 'git push -m x'
allow 'push with a quoted message-looking flag' 'git push -m "notes"'

# ---------------------------------------------------------------------------
# must block as a push
# ---------------------------------------------------------------------------
block_push 'push with repeated spaces' 'git   push'
block_push 'push chained after with &&' 'git push && echo done'
block_push 'push chained before a second command' 'git push; echo done'
block_push 'push with a command substitution' 'git push $(echo origin)'
block_push 'push with a backtick substitution' 'git push `echo origin`'
block_push 'push with a variable expansion' 'git push origin $BRANCH'
block_push 'push with output redirected' 'git push >log'
block_push 'push followed by a second line' $'git push\necho done'
block_push 'double-quoted subcommand' 'git "push"'
block_push 'single-quoted subcommand' "git 'push'"
block_push 'quoted subcommand and remote' 'git "push" "origin" "main"'
block_push 'continuation split between words' $'git \\\npush'
block_push 'continuation split inside the subcommand' $'git pu\\\nsh'
block_push 'push behind a leading env assignment' 'GIT_DIR=/x git push'
block_push 'push after a directory change' 'cd /repo && git push'
block_push 'push inside a nested shell' 'bash -c "git push"'
block_push 'push with output redirected through a pipe' 'git push 2>&1 | tee log'
block_push 'push after a gated commit' 'git commit -m x && git push'
block_push 'push after a commit with a quoted message' 'git commit -m "wip" && git push origin main'
block_push 'push after a stash push' 'git stash push && git push'
# `-C` takes a value, so the word after it is a directory and the one after
# that is the subcommand: a stash in /x, and a push in a directory named stash
allow 'a local stash push with a global option in between' 'git -C /x stash push'
block_push 'a push whose global option value is a directory named stash' 'git -C stash push'
block_push 'global config value containing a space' 'git -c user.name="a b" push'
block_push 'long message option before the subcommand' 'git --message=x push'
block_push 'global git-dir option before the subcommand' 'git --git-dir=/x push'
# The attached-value family: `-m` is the tail of a `-c key=value` token, not a
# flag, so nothing may be removed and the subcommand behind it must survive.
block_push 'attached config value ending in the short message flag' 'git -c foo=-m push'
block_push 'attached config value, dotted key, with arguments' 'git -c a.b=-m push origin main'
block_push 'attached config value on a real config key' 'git -c user.name=-m push'
block_push 'attached config value ending in the long message flag' 'git -c x=--message push'
block_push 'attached config value with a double-quoted subcommand' 'git -c a.b=-m "push"'
block_push 'attached config value with a single-quoted subcommand' "git -c a.b=-m 'push'"
# Unquoted message values end at a shell separator, not at the next space:
# consuming past one would swallow the command that follows it.
block_push 'unquoted message value abutting a semicolon' 'task commit -- -m fix;git push'
block_push 'unquoted message value abutting a pipe' 'task commit -- -m fix|git push'
block_push 'unquoted message value abutting an ampersand' 'task commit -- -m fix&git push'

# ---------------------------------------------------------------------------
# must block as a commit
# ---------------------------------------------------------------------------
block_commit 'bare commit' 'git commit'
block_commit 'commit with a quoted message' 'git commit -m "fix: something"'
block_commit 'commit with a single-quoted message' "git commit -m 'fix: something'"
block_commit 'commit with a combined flag cluster' 'git commit -am wip'
block_commit 'amend without an editor' 'git commit --amend --no-edit'
block_commit 'commit with an attached long message option' 'git commit --message=wip'
block_commit 'attached config value ending in the message flag, then commit' 'git -c x=-m commit'

# ---------------------------------------------------------------------------
# must allow
# ---------------------------------------------------------------------------
allow 'the gated commit target quoting this guard' 'task commit -- -m "fix: the git hook blocks push"'
allow 'the gated commit target, single-quoted' "task commit -- -m 'the push guard refuses its own documentation'"
allow 'a message describing the ship rule' 'task commit -- -m "docs: git push requires an explicit ship instruction"'
allow 'a message naming the commit target' 'task commit -- -m "chore: git commit goes through the task target"'
allow 'a message containing a shell separator' 'task commit -- -m "fix: a; git push is prose here"'
allow 'a bare single-word message value' 'task commit -- -m fix'
allow 'an attached long message option' 'task commit -- --message="fix: the push guard"'
allow 'a message across a line continuation' $'task commit -- \\\n  -m "feat: the push guard"'
allow 'a local stash push' 'git stash push'
allow 'a local stash push with a message' 'git stash push -m "wip on the push guard"'
allow 'a local stash push with a flag' 'git stash push --keep-index'
allow 'a stash pop' 'git stash pop'
allow 'status' 'git status'
allow 'log' 'git log --oneline -5'
allow 'diff' 'git diff HEAD'
allow 'staging' 'git add -A'
allow 'fetch' 'git fetch origin'
allow 'version' 'git --version'
allow 'a proxied read-only git call' 'rtk git status'
allow 'an unrelated command' 'cargo test --workspace'
allow 'the ci gate' 'task ci'
allow 'a commit naming a path under view-bench' 'task commit PATHS="crates/view-bench/baselines/gh-linux.headroom.toml" -- -m "fix: x"'
allow 'a quick commit naming a bench doc' 'task commit:quick PATHS="docs/bench-micro.md" -- -m "docs: x"'
block_bench 'a measurement without the quiet-host lock' 'task bench -- --scenario scroll'
block_bench 'a micro measurement without the lock' 'task bench-micro'
block_bench 'a perf audit chained after a build' 'task build && task perf-audit'
# The lock's age is the whole of what makes it a receipt: a forgotten one
# stands for a coordination that has since expired, and reading its mtime is
# the one place the guard touches a utility whose flags differ per platform.
block_bench_stale 'a measurement behind a lock older than the contract' 'task bench-micro'
allow_bench 'a measurement behind a lock just made' 'task bench-micro'

# ---------------------------------------------------------------------------
# word boundaries, both sides: the subcommand expressions must read `git` and
# `push` as whole words without `\b`, which is a glibc extension the platform
# regex engine behind `[[ =~ ]]` does not have everywhere
# ---------------------------------------------------------------------------
allow 'a command whose only git is a word tail' 'digit push origin'
allow 'a command whose only git is a word head' 'gitpush origin'
block_push 'a chained push carrying a trailing argument' 'cd /repo && git push origin'

# ---------------------------------------------------------------------------
# quoted text is data: the words are read the way the shell reads them, so
# prose naming a push or a commit inside quotes or a heredoc body is never a
# command, while a quoted word is still a word
# ---------------------------------------------------------------------------
allow 'a grep for the push phrase' "grep -rn 'git push' .claude/hooks/"
allow 'an echo of the commit phrase' 'echo "git commit -m x"'
allow 'a heredoc body naming a push and a commit' $'python3 - <<\'EOF\'\nif "git push" in t or "git commit" in t: pass\nEOF'
allow 'an unquoted heredoc body naming a push' $'cat <<EOF\ngit push origin main\nEOF'
allow 'a tab-stripped heredoc body naming a push' $'cat <<-EOF\n\tgit push\n\tEOF'
allow 'two heredocs on one line, both naming a push' $'cat <<A <<B\ngit push\nA\ngit push\nB'
allow 'a comment naming a push' $'# git push comes later\ntask ci'
allow 'a commit message file written with printf' "printf '%s\\n' 'fix: git push is refused' > /tmp/msg"
allow 'a quick commit whose paths mention git' 'task commit:quick PATHS="docs/github.md crates/view-native/src/tree/git.rs" -- -F /tmp/msg'
allow 'a sed script naming a commit' "sed -i 's/git commit/task commit/' README.md"
allow 'a message body with nested quotes' 'task commit -- -m "fix: x" -m "the \"git push\" guard"'
allow 'a git-dir option with a separate value' 'git --git-dir /x status'
allow 'a substitution that only reads git' 'h=$(git rev-parse HEAD) && task commit -- -m "fix: $h"'
allow 'a commit to another host that is not a git commit' "ssh mbp 'zsh -lc \"cargo test --offline\"'"
block_push 'a push hidden in a command substitution inside a string' 'echo "$(git push)"'
block_push 'a push hidden in a backtick substitution inside a string' 'echo "`git push`"'
block_push 'a push hidden in a process substitution' 'cat <(git push)'
block_push 'a push run through eval' "eval 'git push origin main'"
block_push 'a push on another host' "ssh mbp 'cd repo && git push'"
block_push 'a push on another host, unquoted' 'ssh mbp git push'
block_push 'a push through a login shell on another host' "ssh mbp 'zsh -lc \"git push\"'"
block_push 'a push typed into a tmux pane' "tmux send-keys 'git push' Enter"
block_push 'a push through xargs' "echo origin | xargs -I{} git push {}"
block_push 'a push through a nested shell with a login flag' 'bash -lc "git push"'
block_push 'a push after a heredoc on the same command' $'cat <<EOF; git push\nbody\nEOF'
block_push 'a push on the line after a heredoc ends' $'cat <<EOF\nbody\nEOF\ngit push'
block_push 'a push whose git is an absolute path' '/usr/bin/git push'
block_push 'a push under a wrapper that passes arguments through' 'nice -n 15 git push'
block_push 'a push under env' 'env GIT_TRACE=1 git push'
block_dynamic 'a subcommand read from a variable' 'git $sub'
block_dynamic 'a subcommand produced by a substitution' 'git $(echo push)'
block_dynamic 'a subcommand produced by a backtick substitution' 'git `echo push`'
block_push 'a push after a global option taking a separate value' 'git -C /repo push'
block_push 'a push after a config-env option' 'git --config-env=a=B push'
block_commit 'a commit through a nested shell' 'bash -c "git commit -am wip"'
block_commit 'a commit on another host' "ssh winserver 'git commit -m x'"
block_commit 'a commit whose git is a path' './bin/git commit'

block_rm_git() { check 2 'deletes a repository' "$1" "$2"; }
block_cd_rm() { check 2 "join them with" "$1" "$2"; }
block_rm_git 'a recursive rm of .git' 'rm -rf .git'
block_rm_git 'a recursive rm of a nested .git' 'rm -rf ~/.cache/export/.git'
block_rm_git 'a recursive rm of .git with a trailing slash' 'rm -r .git/'
block_rm_git 'a recursive rm of .git after a cd joined with &&' 'cd ~/x && rm -rf .git'
block_rm_git 'a recursive rm of .git on another host' "ssh mbp 'rm -rf ~/repos/view/.git'"
block_cd_rm 'a cd joined to a recursive rm with a semicolon' 'cd ~/.cache/export; rm -rf target; ls'
block_cd_rm 'a cd joined to a recursive rm two commands later' 'ls; cd /tmp/x; echo a; rm -r build'
allow 'a cd joined to a recursive rm with &&' 'cd ~/.cache/export && rm -rf target'
allow 'a recursive rm of a target directory' 'rm -rf ~/.cache/export/target'
allow 'a non-recursive rm of a file named .gitignore' 'rm .gitignore'
allow 'a recursive rm of a directory whose name starts with .git' 'rm -rf .github-cache'
allow 'a cd followed by a non-recursive rm' 'cd /tmp/x; rm file'

printf '\n%s cases, %s failures\n' "$n" "$failures"
[ "$failures" -eq 0 ]
