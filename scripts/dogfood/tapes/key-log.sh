#!/bin/sh
# WHY: the moment README's "See what a key just did" bullet promises: the
# key log opening on `<leader>fk` and listing each mapping as it fired, the
# key, whose mapping it is, and what it took over (docs/keymaps.md, The key
# log). A few mappings are fired first so the log has rows to show: `j` and
# `k` are the config's own remaps of the line motions, and `<leader>ff` is a
# mapping of the config's (telescope, "Fuzzy find files in cwd") on the key
# view binds to its own file picker. view's default wins that key, so the
# log row for it carries the "took it from" column naming the config's
# mapping, and no mapping is injected. The leader is typed as the Space the
# config sets. cap.sh writes a text capture and no gif, so this drives its
# own tmux session and hands it to record_gif in lib.sh.
#
# Usage: scripts/dogfood/tapes/key-log.sh [outfile]
set -eu

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(cd -- "$HERE/../../.." && pwd)
OUT="${1:-$ROOT/assets/tapes/key-log.gif}"

SOCKET=view-cap-keylog-$$
. "$HERE/../lib.sh"

BIN=$(absolute_path "${VIEW_BIN:-$(newest_build "$ROOT" view)}")
[ -n "$BIN" ] || { echo "key-log.sh: no view binary; build one or set VIEW_BIN" >&2; exit 2; }
command -v tmux >/dev/null 2>&1 || { echo "key-log.sh: tmux is not on PATH" >&2; exit 2; }

recording_state_home

cd -- "$ROOT"
new_cap_session "$SOCKET" 220 50 -- "$BIN" README.md --cmd "$QUIET_LAZY"
(
  wait_for_recorder "$SOCKET"
  close_config_tree "$SOCKET"
  show_when_settled "$SOCKET" README.md
  sleep 1
  for key in j j j j; do
    tmux -L "$SOCKET" send-keys -t cap "$key"
    sleep 0.3
  done
  sleep 0.5
  # view's picker on the key the config maps to telescope, opened and put
  # away again
  tmux -L "$SOCKET" send-keys -t cap Space f f
  sleep 2
  tmux -L "$SOCKET" send-keys -t cap Escape
  sleep 1
  tmux -L "$SOCKET" send-keys -t cap k k
  sleep 1
  tmux -L "$SOCKET" send-keys -t cap Space f k
  # the log rests on screen with its rows
  sleep 4
  tmux -L "$SOCKET" send-keys -t cap Space f k
  sleep 1
) &

BODY='Show
Sleep 12500ms'
record_gif "$SOCKET" "$OUT" 13 220 50 "$BODY"

echo "key-log.sh: recorded $OUT" >&2
