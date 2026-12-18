# shellcheck shell=sh
# WHY: shared by the tape scripts that record what a terminal showing
# pictures draws. vhs records through xterm.js, which shows no terminal
# pictures, so a picture or a video tile records as coloured blocks there.
# These tapes run view in kitty on an Xvfb display and grab the display
# with ffmpeg, so the gif holds the pixels a person sees in kitty.
#
# Sourced after lib.sh, never executed, by a tape that defines no SOCKET,
# since no tmux runs here. The trap armed at the bottom replaces lib.sh's
# own and calls its cleanup, so a caller never arms one.
#
# The shape of a tape mirrors record_gif's: the editor starts, the driver
# waits for it to settle, and only then does the grab start, so the first
# frame is the settled editor. The keys follow the grab.

# WHY: a display whose lock file was removed while its server still runs
# answers on its abstract socket, and an X client handed that number talks
# to the wrong server, so a number is taken only when neither the lock,
# the socket file nor the abstract socket is there. Usage: free_display
free_display() {
  num=300
  while [ -e "/tmp/.X$num-lock" ] || [ -e "/tmp/.X11-unix/X$num" ] ||
    grep -q "@/tmp/.X11-unix/X$num\$" /proc/net/unix 2>/dev/null; do
    num=$((num + 1))
  done
  printf '%s' "$num"
}

# WHY: kitty answers remote control on a socket of its own, which is how
# the driver reads the screen and types into it. The window fills the
# canvas tape_canvas gives a 220 by 50 session, so these gifs match the
# width of the vhs ones beside them on the README.
# Usage: start_pixel_session -- CMD [ARG...]
start_pixel_session() {
  [ "${1:-}" = -- ] || {
    echo "start_pixel_session: usage: start_pixel_session -- CMD..." >&2
    return 2
  }
  shift
  for tool in Xvfb kitty kitten ffmpeg; do
    command -v "$tool" >/dev/null 2>&1 || {
      echo "start_pixel_session: $tool is not on PATH" >&2
      return 2
    }
  done
  font=$(tape_font start_pixel_session) || return 2
  tape_canvas 220 50
  pixeldir="${XDG_CACHE_HOME:-$HOME/.cache}/view-dogfood-tapes"
  mkdir -p -- "$pixeldir"
  PIXEL_DIR=$(mktemp -d "$pixeldir/pixels-XXXXXX")
  num=$(free_display)
  Xvfb ":$num" -screen 0 "${CANVAS_WIDTH}x${CANVAS_HEIGHT}x24" -dpi 96 \
    -nolisten tcp >"$PIXEL_DIR/xvfb.log" 2>&1 &
  XVFB_PID=$!
  PIXEL_DISPLAY=:$num
  tenths=0
  until [ -e "/tmp/.X11-unix/X$num" ]; do
    tenths=$((tenths + 1))
    if [ "$tenths" -gt 100 ]; then
      echo "start_pixel_session: Xvfb never opened display :$num" \
        "($PIXEL_DIR/xvfb.log)" >&2
      return 2
    fi
    sleep 0.1
  done
  KITTY_TO="unix:$PIXEL_DIR/kitty.sock"
  # the person's kitty.conf stays out, so the gif shows view's own look
  # and nothing a config draws around it
  DISPLAY=$PIXEL_DISPLAY kitty --config NONE \
    -o linux_display_server=x11 \
    -o font_family="$font" -o font_size=10.5 \
    -o allow_remote_control=yes --listen-on "$KITTY_TO" \
    -o cursor_blink_interval=0 -o cursor_trail=0 \
    -o remember_window_size=no -o placement_strategy=top-left \
    -o initial_window_width="$CANVAS_WIDTH" \
    -o initial_window_height="$CANVAS_HEIGHT" \
    -o window_padding_width=0 -o shell_integration=disabled \
    -o confirm_os_window_close=0 -o enable_audio_bell=no \
    -o update_check_interval=0 \
    "$@" >"$PIXEL_DIR/kitty.log" 2>&1 &
  KITTY_PID=$!
  tenths=0
  until kitten @ --to "$KITTY_TO" ls >/dev/null 2>&1; do
    tenths=$((tenths + 1))
    if [ "$tenths" -gt 200 ]; then
      echo "start_pixel_session: kitty never answered on $KITTY_TO" \
        "($PIXEL_DIR/kitty.log)" >&2
      return 2
    fi
    sleep 0.1
  done
}

# WHY: the screen reader settle_on and close_tree_on in lib.sh take, for
# the kitty window. send-text reads Python escapes, so `\r` is the Enter
# that ends the command line.
# Usage: kitty_screen plain|styled|command TEXT
kitty_screen() {
  case "$1" in
    (plain) kitten @ --to "$KITTY_TO" get-text --extent screen ;;
    (styled) kitten @ --to "$KITTY_TO" get-text --extent screen --ansi ;;
    (command) kitten @ --to "$KITTY_TO" send-text -- "$2\r" ;;
  esac
}

# Usage: pixel_close_config_tree
pixel_close_config_tree() {
  close_tree_on kitty_screen
}

# WHY: the pixel tapes start their grab from the settled editor, the way
# record_gif shows from show_when_settled's mark.
# Usage: pixel_show_when_settled [TEXT]
pixel_show_when_settled() {
  if settle_on kitty_screen "${1:-}"; then
    return 0
  fi
  echo "pixel_show_when_settled: the kitty window did not hold still" \
    "${1:+with \"$1\" on it }for a second within" \
    "$((SETTLE_CEILING_TENTHS / 10)) s, so the tape has no settled editor" \
    "to show" >&2
  return 1
}

# WHY: TEXT goes to the editor as one write of plain characters. A key
# with a name of its own goes through pixel_press. Usage: pixel_keys TEXT
pixel_keys() {
  kitten @ --to "$KITTY_TO" send-text -- "$1"
}

# WHY: view asks kitty to report keys in kitty's own encoding, where a lone
# escape byte opens an escape sequence and the reader waits for the rest
# of it. So a named key goes as kitty encodes that key for the program,
# which is the Escape a person's keyboard sends. KEY is one of kitty's key
# names (escape, enter, ctrl+w). Usage: pixel_press KEY
pixel_press() {
  kitten @ --to "$KITTY_TO" send-key "$1"
}

# WHY: a key that moves focus between windows redraws the title row their
# frames carry, so a driver that types into the window it moved to waits
# for that row to change. A row that holds for five seconds means the key
# never moved focus, and the tape stops here, before it types into the
# window it meant to leave. Usage: pixel_press_until_refocus KEY
pixel_press_until_refocus() {
  before=$(kitty_screen styled | awk 'NF { print; exit }')
  pixel_press "$1"
  tenths=0
  until [ "$(kitty_screen styled | awk 'NF { print; exit }')" != "$before" ]; do
    tenths=$((tenths + 1))
    if [ "$tenths" -gt 50 ]; then
      echo "pixel_press_until_refocus: the title row held for five seconds" \
        "after $1, so focus never moved" >&2
      return 1
    fi
    sleep 0.1
  done
}

# WHY: one key at a time at a typing pace, so each character is seen
# landing. TEXT is sent as it is written, so it carries no backslash.
# Usage: pixel_type TEXT
pixel_type() {
  printf '%s\n' "$1" | fold -w1 | while IFS= read -r ch; do
    kitten @ --to "$KITTY_TO" send-text -- "$ch"
    sleep 0.07
  done
}

# WHY: x11grab draws the pointer into every frame unless told otherwise,
# and Xvfb parks it in the middle of the screen. The grab is lossless RGB,
# since a chroma-subsampled pass blurs coloured text before the gif is
# made. This returns once the first frame is written, so a key the driver
# sends next lands on a recorded frame.
# Usage: start_pixel_recording SECONDS
start_pixel_recording() {
  ffmpeg -nostdin -v error -y -f x11grab -draw_mouse 0 -framerate 10 \
    -video_size "${CANVAS_WIDTH}x${CANVAS_HEIGHT}" -i "$PIXEL_DISPLAY" \
    -t "$1" -c:v libx264rgb -preset ultrafast -qp 0 \
    -progress "$PIXEL_DIR/progress" "$PIXEL_DIR/grab.mkv" &
  GRAB_PID=$!
  tenths=0
  until grep -q '^frame=[1-9]' "$PIXEL_DIR/progress" 2>/dev/null; do
    tenths=$((tenths + 1))
    if [ "$tenths" -gt 100 ]; then
      echo "start_pixel_recording: ffmpeg wrote no frame of $PIXEL_DISPLAY" >&2
      return 2
    fi
    sleep 0.1
  done
}

# WHY: one palette is taken for the whole recording and each frame stores
# only the rectangle that changed, which keeps a gif whose code stands
# still beside a picture small. Dithering is off, since it speckles the
# code's flat background in every frame. Usage: finish_pixel_recording OUT
finish_pixel_recording() {
  wait "$GRAB_PID"
  GRAB_PID=
  mkdir -p -- "$(dirname -- "$1")"
  ffmpeg -nostdin -v error -y -i "$PIXEL_DIR/grab.mkv" -vf \
    'split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle' \
    "$1"
}

# WHY: the editor is quit before kitty is stopped, so view hands the
# terminal back and its engine exits as it would for a person, and the
# state copy lib.sh removes is no longer being written.
pixel_cleanup() {
  if [ -n "${GRAB_PID:-}" ]; then
    kill "$GRAB_PID" 2>/dev/null || true
    wait "$GRAB_PID" 2>/dev/null || true
  fi
  if [ -n "${KITTY_PID:-}" ]; then
    kitten @ --to "$KITTY_TO" send-key escape 2>/dev/null || true
    kitten @ --to "$KITTY_TO" send-text -- ':qa!\r' 2>/dev/null || true
    tenths=0
    while kill -0 "$KITTY_PID" 2>/dev/null && [ "$tenths" -lt 100 ]; do
      sleep 0.1
      tenths=$((tenths + 1))
    done
    kill "$KITTY_PID" 2>/dev/null || true
    wait "$KITTY_PID" 2>/dev/null || true
  fi
  if [ -n "${XVFB_PID:-}" ]; then
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
  fi
  if [ -n "${PIXEL_DIR:-}" ]; then
    rm -rf -- "$PIXEL_DIR"
  fi
  cleanup
}

trap pixel_cleanup EXIT INT TERM
