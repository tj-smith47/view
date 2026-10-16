#!/bin/sh
# WHY: the moment README's "Rewind the session" bullet promises: lines
# typed into a file over a few seconds, `<leader>fv` (`:View dvr scrub`)
# freezing the screen on the last frame, `H` stepping the screen back
# through them, and `b` branching the editor from that earlier frame so
# the buffer is back as it was then. The recorder is off by default
# (docs/keymaps.md, Rewinding the screen), so the tape runs against a
# copy of the user's own view.toml with `[dvr] enabled = true` appended,
# handed over with --config the way agent-panel.sh hands its `[ai]` table.
# nvim-cmp is switched off by a --cmd below, since its popup
# would stand over the replayed frames as each word is typed. The
# user's file is left untouched and their nvim config stays in force.
#
# cap.sh writes a text capture and no gif, so this drives its own tmux
# session and hands it to record_gif in lib.sh.
#
# Usage: scripts/dogfood/tapes/session-rewind.sh [outfile]
set -eu

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(cd -- "$HERE/../../.." && pwd)
OUT="${1:-$ROOT/assets/tapes/session-rewind.gif}"

SOCKET=view-cap-rewind-$$
. "$HERE/../lib.sh"
# the body below waits for this mark by its text
REWOUND_MARK=view-tape-rewound

BIN=$(absolute_path "${VIEW_BIN:-$(newest_build "$ROOT" view)}")
[ -n "$BIN" ] || { echo "session-rewind.sh: no view binary; build one or set VIEW_BIN" >&2; exit 2; }
command -v tmux >/dev/null 2>&1 || { echo "session-rewind.sh: tmux is not on PATH" >&2; exit 2; }

recording_state_home

cachedir="${XDG_CACHE_HOME:-$HOME/.cache}/view-dogfood-tapes"
mkdir -p -- "$cachedir"
# one path for every run, so the first-run record keyed on it stays put
CFG="$cachedir/session-rewind-view.toml"
USER_CFG="${XDG_CONFIG_HOME:-$HOME/.config}/view/view.toml"
[ -f "$USER_CFG" ] && cat -- "$USER_CFG" >"$CFG" || : >"$CFG"
printf '\n[dvr]\nenabled = true\n' >>"$CFG"

# nvim-cmp is switched off once lazy.nvim has finished starting, so its
# completion popup never stands over a frame
NO_CMP='lua vim.api.nvim_create_autocmd("User", { pattern = "VeryLazy", once = true, callback = function() pcall(function() require("cmp").setup({ enabled = false }) end) end })'

cd -- "$ROOT"
new_cap_session "$SOCKET" 220 50 -- "$BIN" --config "$CFG" README.md --cmd "$QUIET_LAZY" --cmd "$NO_CMP"
(
  wait_for_recorder "$SOCKET"
  close_config_tree "$SOCKET"
  show_when_settled "$SOCKET" README.md
  sleep 1
  for line in 'First line typed into the file.' 'Second line, a moment later.' 'Third line, the last one.'; do
    tmux -L "$SOCKET" send-keys -t cap O
    printf '%s\n' "$line" | fold -w1 | while IFS= read -r ch; do
      tmux -L "$SOCKET" send-keys -t cap -l -- "$ch"
      sleep 0.05
    done
    tmux -L "$SOCKET" send-keys -t cap Escape
    sleep 1
  done
  tmux -L "$SOCKET" send-keys -t cap Space f v
  sleep 1.5
  # one second back at a time until the screen shows the file as it stood
  # after the second line, so the branch point is a settled frame and not
  # one in the middle of a word
  steps=0
  while [ "$steps" -lt 8 ]; do
    pane=$(tmux -L "$SOCKET" capture-pane -p -t cap)
    case "$pane" in
      (*"Third"*) ;;
      (*"Second line, a moment later."*) break ;;
    esac
    tmux -L "$SOCKET" send-keys -t cap H
    sleep 1
    steps=$((steps + 1))
  done
  sleep 1.5
  tmux -L "$SOCKET" send-keys -t cap b
  sleep 1.5
  tmux -L "$SOCKET" send-keys -t cap y
  sleep 6
  tmux -L "$SOCKET" display-message -d "$SETTLED_MARK_SHOWN_MS" "$REWOUND_MARK"
) &

# The recording runs through the branch: the frame it branches from stays
# up while the editor is replaced and the replay drains, so the frame after
# it is the replayed editor. It is hidden a little before the driver's
# mark, which tmux draws over the last row, and shown again once the mark
# has gone.
BODY='Show
Wait+Screen@60s /Branch from frame/
Sleep 7s
Hide
Wait+Screen@90s /view-tape-rewound/
Sleep 600ms
Show
Sleep 2s'
record_gif "$SOCKET" "$OUT" 24 220 50 "$BODY"

echo "session-rewind.sh: recorded $OUT" >&2
