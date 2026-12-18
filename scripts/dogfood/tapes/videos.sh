#!/bin/sh
# WHY: the moment README's "Video and audio beside your code" paragraph
# promises: a video opened while a script is on screen plays in a tile
# beside the code, `<Esc>` goes back to the code, and a line typed there
# appears while the video keeps playing. The player floats by default, so
# the tape runs it windowed (`VIEW_UI_SURFACES_MEDIA_PLACEMENT=windowed`,
# docs/config.md), and its sound goes nowhere
# (`VIEW_MEDIA_AUDIO_OUTPUT=null`). The video, drawn with ffmpeg into the
# tape cache, moves for the whole recording, so the gif shows it playing.
# The tile needs mpv with libmpv.
#
# A video shows sharp only on a terminal that draws pictures, so this tape
# records kitty through pixels.sh. It needs an X server binary (Xvfb),
# kitty and ffmpeg, and runs on Linux.
#
# Usage: scripts/dogfood/tapes/videos.sh [outfile]
set -eu

HERE=$(cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(cd -- "$HERE/../../.." && pwd)
OUT="${1:-$ROOT/assets/tapes/videos.gif}"

. "$HERE/../lib.sh"
. "$HERE/../pixels.sh"

BIN=$(absolute_path "${VIEW_BIN:-$(newest_build "$ROOT" view)}")
[ -n "$BIN" ] || { echo "videos.sh: no view binary; build one or set VIEW_BIN" >&2; exit 2; }
command -v ffmpeg >/dev/null 2>&1 || { echo "videos.sh: ffmpeg is not on PATH" >&2; exit 2; }

cachedir="${XDG_CACHE_HOME:-$HOME/.cache}/view-dogfood-tapes"
mkdir -p -- "$cachedir"
VIDEO="$cachedir/sky.mp4"
if [ ! -f "$VIDEO" ]; then
  # a sun crossing a still evening sky under a running clock: the sky holds
  # from frame to frame, so the gif stores the sun and the clock alone, and
  # the low crf keeps the decoder from speckling the still sky
  clockfont=$(fc-match -f '%{file}' "$(tape_font videos.sh):style=Bold")
  ffmpeg -nostdin -v error \
    -f lavfi -i "color=c=black:s=640x360:r=30,format=rgb24,geq=r='11+244*pow(Y/H,1.6)':g='18+141*pow(Y/H,1.6)':b='54+44*pow(Y/H,1.6)'" \
    -f lavfi -i "color=c=black@0:s=96x96:r=30,format=rgba,geq=r=255:g=241:b=201:a='255*lte(hypot(X-48,Y-48),44)'" \
    -f lavfi -i sine=frequency=440 \
    -filter_complex "[0][1]overlay=x='-96+(W+96)*mod(t,20)/20':y='H*0.78-170*sin(PI*mod(t,20)/20)',drawtext=fontfile='$clockfont':text='%{pts\\:hms}':fontsize=34:fontcolor=white:x=24:y=20[v]" \
    -map '[v]' -map 2:a -t 60 -c:v libx264 -crf 12 -pix_fmt yuv420p -c:a aac "$VIDEO"
fi
# the command line shows the path as a person types it
SHOWN=$(printf '%s' "$VIDEO" | sed "s|^$HOME/|~/|")

recording_state_home

cd -- "$ROOT"
start_pixel_session -- env VIEW_UI_SURFACES_MEDIA_PLACEMENT=windowed \
  VIEW_MEDIA_AUDIO_OUTPUT=null \
  "$BIN" scripts/dogfood/lib.sh --cmd "$QUIET_LAZY" --cmd "$NO_CMP"
pixel_close_config_tree
pixel_show_when_settled lib.sh
start_pixel_recording 13
sleep 0.5
pixel_keys ":e $SHOWN"
sleep 1
pixel_press enter
sleep 3
# back to the code, and the keys after it wait until focus is there
pixel_press_until_refocus escape
sleep 1
# a comment line of its own below line 33, the brace closing cleanup() in
# lib.sh, so the language server finds nothing to mark
pixel_keys 33Go
pixel_press enter
pixel_type '# typed while the video keeps playing'
pixel_press escape
sleep 2.5
finish_pixel_recording "$OUT"

echo "videos.sh: recorded $OUT" >&2
