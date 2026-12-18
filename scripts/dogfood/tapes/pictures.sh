#!/bin/sh
# WHY: the moment README's "Pictures in the editor" paragraph promises: a
# picture opened while a script is on screen shows sharp in a tile of its
# own beside the code, and `q` closes it with the code left as it was. The
# picture viewer floats by default, so the tape runs it windowed
# (`VIEW_UI_SURFACES_IMAGE_PLACEMENT=windowed`, docs/config.md) to put it
# beside the code. The repository carries no picture worth showing at this
# size, so a sunset is drawn with magick into the tape cache.
#
# A picture shows only on a terminal that draws them, so this tape records
# kitty through pixels.sh. It needs an X server binary (Xvfb), kitty,
# ffmpeg and magick, and runs on Linux.
#
# Usage: scripts/dogfood/tapes/pictures.sh [outfile]
set -eu

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(cd -- "$HERE/../../.." && pwd)
OUT="${1:-$ROOT/assets/tapes/pictures.gif}"

. "$HERE/../lib.sh"
. "$HERE/../pixels.sh"

BIN=$(absolute_path "${VIEW_BIN:-$(newest_build "$ROOT" view)}")
[ -n "$BIN" ] || { echo "pictures.sh: no view binary; build one or set VIEW_BIN" >&2; exit 2; }
command -v magick >/dev/null 2>&1 || { echo "pictures.sh: magick is not on PATH" >&2; exit 2; }

# a mountain ridge of polygon points from a fixed hash of x, so every host
# draws the same picture. Usage: ridge BASE AMPLITUDE JAG SEED STEP
ridge() {
  awk -v base="$1" -v amp="$2" -v jag="$3" -v seed="$4" -v step="$5" 'BEGIN {
    printf "0,520 "
    for (x = 0; x <= 1200; x += step) {
      h = sin(x * 12.9898 + seed * 78.233) * 43758.5453
      h = h - int(h)
      if (h < 0) h = -h
      y = base + amp * sin(x / 160 + seed) + amp * 0.5 * sin(x / 61 + seed * 3) + jag * h
      printf "%d,%d ", x, y
    }
    printf "1200,520"
  }'
}

cachedir="${XDG_CACHE_HOME:-$HOME/.cache}/view-dogfood-tapes"
mkdir -p -- "$cachedir"
PICTURE="$cachedir/sunset.png"
if [ ! -f "$PICTURE" ]; then
  magick -size 1200x520 gradient:'#0b1236-#ff9f62' \
    \( -size 1200x520 xc:none -fill '#fff1c9' -draw 'circle 600,360 600,296' \
      \( +clone -blur 0x60 \) -compose screen -composite \) \
    -compose screen -composite -compose over \
    -fill '#7a4a86' -draw "polygon $(ridge 380 30 16 1 24)" \
    -fill '#46285c' -draw "polygon $(ridge 425 34 22 2 18)" \
    -fill '#1c1234' -draw "polygon $(ridge 470 24 30 3 14)" \
    +repage "$PICTURE.sky.png"
  # the lake below the ridge is the sky turned over and smeared sideways
  magick "$PICTURE.sky.png" \
    \( "$PICTURE.sky.png" -flip -crop 1200x280+0+0 +repage \
      -motion-blur 0x10+0 -modulate 62,95 \) -append \
    -attenuate 0.2 +noise Gaussian +repage -depth 8 "$PICTURE"
  rm -f -- "$PICTURE.sky.png"
fi
# the command line shows the path as a person types it
SHOWN=$(printf '%s' "$PICTURE" | sed "s|^$HOME/|~/|")

recording_state_home

cd -- "$ROOT"
start_pixel_session -- env VIEW_UI_SURFACES_IMAGE_PLACEMENT=windowed \
  "$BIN" scripts/dogfood/lib.sh --cmd "$QUIET_LAZY" --cmd "$NO_CMP"
pixel_close_config_tree
pixel_show_when_settled lib.sh
start_pixel_recording 10
sleep 0.5
pixel_keys ":e $SHOWN"
sleep 1
pixel_press enter
# the picture rests beside the code
sleep 4.5
pixel_keys q
finish_pixel_recording "$OUT"

echo "pictures.sh: recorded $OUT" >&2
