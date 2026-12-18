#!/bin/sh
# WHY: the moment README's "Your work survives a crash" bullet promises: a
# line typed and left unsaved, the hang banner, <F5> answering it, and
# README back in a fresh engine with the typed line in it. README says the
# unsaved line comes back when swap files are on, and a config may turn
# them off, so for this recording alone the editor and the one that
# replaces it turn swap files on once the config has loaded ($SWAP_ON
# below). The person's config is left as it is, and so is the file tree
# it opens: the config opens the tree again in the editor a restart
# starts, so a tree closed for the tape would come back mid-recording.
# cap.sh
# cannot pause the engine mid-session, so this script drives its own tmux
# session and SIGSTOPs the nvim child to stand in for a real wedge.
#
# The stopped engine is never resumed. The restart replaces it with a new
# process and ends the stopped one, so a CONT would show nothing a user
# ever sees.
#
# cap.sh's headless capture-pane produces a text snapshot, and README's tape
# table names a gif, so this hands the live session to record_gif in lib.sh,
# which attaches vhs to it for the whole sequence.
#
# Usage: scripts/dogfood/tapes/engine-restart.sh [outfile]
set -eu

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(cd -- "$HERE/../../.." && pwd)
OUT="${1:-$ROOT/assets/tapes/engine-restart.gif}"

SOCKET=view-cap-restart-$$
. "$HERE/../lib.sh"

BIN=$(absolute_path "${VIEW_BIN:-$(newest_build "$ROOT" view)}")
[ -n "$BIN" ] || { echo "engine-restart.sh: no view binary; build one or set VIEW_BIN" >&2; exit 2; }
command -v tmux >/dev/null 2>&1 || { echo "engine-restart.sh: tmux is not on PATH" >&2; exit 2; }

recording_state_home

# the config's init.lua has finished when this fires, ahead of the files
# named on the command line, so the setting outlasts a config that turns
# swap files off and every buffer opens with one, in the first editor and
# in the one a restart starts
SWAP_ON='lua vim.api.nvim_create_autocmd("SourcePost", { pattern = "*/init.lua", once = true, callback = function() vim.o.swapfile = true end })'

cd -- "$ROOT"
new_cap_session "$SOCKET" 220 50 -- "$BIN" README.md --cmd "$QUIET_LAZY" \
  --cmd "$SWAP_ON"
(
  wait_for_recorder "$SOCKET"
  show_when_settled "$SOCKET" README.md
  sleep 0.5
  tmux -L "$SOCKET" send-keys -t cap O 'A line typed before the engine hangs.' Escape
  # past the config's 'updatetime', so the swap file holds the line before
  # the engine stops
  sleep 3
  VIEW_PID=$(tmux -L "$SOCKET" list-panes -t cap -F '#{pane_pid}')
  NVIM_PID=$(pgrep -P "$VIEW_PID" -f nvim | head -1) || true
  if [ -n "$NVIM_PID" ]; then
    kill -STOP "$NVIM_PID"
    # the banner rises after the 10s wedge threshold plus up to one 2s probe,
    # so 12.5s after the stop it is up, and BODY below shows it from then
    # for 2.5s
    sleep 15
    tmux -L "$SOCKET" send-keys -t cap F5
  fi
) &

# the gif cuts the wedge threshold out: the banner's readout still counts
# the whole wait, and the restart plays out after <F5> in full
BODY='Show
Sleep 4s
Hide
Sleep 12s
Show
Sleep 5s'
record_gif "$SOCKET" "$OUT" 21 220 50 "$BODY"

echo "engine-restart.sh: recorded $OUT" >&2
